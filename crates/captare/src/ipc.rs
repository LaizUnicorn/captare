//! Single-instance control channel.
//!
//! The first Captare process listens on a local socket; later invocations
//! (`captare region`, desktop shortcuts, file-manager "Upload with Captare", the
//! scripted `captare capture …` commands) connect and send one JSON command.
//!
//! Protocol (one connection per command, newline-delimited):
//! 1. client → `{"token": …, "command": {…}, "wait": bool}`
//! 2. server → an acknowledgement line: `ok`, `closing <pid>` (the instance is quitting:
//!    start a new one once it has gone), `denied` (bad token), `invalid` (unparseable,
//!    e.g. a newer client talking to an older instance) or `busy`.
//! 3. only when `wait` was set and the ack was `ok`: one JSON [`Reply`] line once the
//!    command has finished (capture saved, upload done, overlay cancelled, …).
//!
//! Older clients only read the acknowledgement, so the first line stays exactly `ok`.
//!
//! Liveness: the instance holds an exclusive `fcntl` lock on `ipc.lock` for its whole
//! life. The kernel drops it when the process exits (even on a crash), so a client can
//! tell a live instance from a stale socket left by a crashed one, and `captare quit`
//! can wait until the old instance has really gone. It is taken before anything else is
//! started: of several `captare` started at once, one becomes the instance and the others
//! hand it their commands.
//!
//! Security:
//! * Unix: a socket *file* inside the private 0700 runtime directory. Abstract-namespace
//!   sockets are deliberately avoided because any local user could connect to them.
//! * Windows: a named pipe whose name is derived from the secret token, so other users
//!   (who cannot read the 0600 token file) cannot predict and squat it to capture the
//!   token or the commands sent by `captare <action>`.
//! * Everywhere: every message carries a random 256-bit token stored in a 0600 file in
//!   the same private directory, compared in constant time. Requests and replies are
//!   size-capped, and only a bounded number of connections may wait for a reply.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use interprocess::local_socket::{ListenerOptions, Stream, prelude::*};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

use crate::command::{Command, Commands, Reply, Responder};

/// Largest request accepted by the instance (`captare upload` may name thousands of files).
const MAX_MESSAGE: u64 = 4 * 1024 * 1024;
/// Largest reply accepted by the client (OCR text, QR codes, paths, URLs).
const MAX_REPLY: u64 = 1024 * 1024;
/// Connections waiting for a reply at the same time.
const MAX_WAITERS: usize = 32;
/// How long a starting `captare` waits for one that is still starting or quitting. Both can
/// take many seconds on a busy computer, and an update starts the new version while the old
/// one still closes: giving up too early would leave none running.
pub const START_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Serialize, Deserialize)]
struct Envelope {
    token: String,
    command: Command,
    /// Keep the connection open and send a [`Reply`] when the command has finished.
    #[serde(default)]
    wait: bool,
    /// `XDG_ACTIVATION_TOKEN` of the sending `captare` (set when the desktop launched it,
    /// e.g. from a custom shortcut), so the window the command opens may take the focus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    activation: Option<String>,
}

/// Set once the instance starts quitting: new connections are told `closing`.
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
static WAITERS: AtomicUsize = AtomicUsize::new(0);

fn dir() -> PathBuf {
    captare_core::paths::runtime_dir()
}

fn token_path() -> PathBuf {
    dir().join("ipc.token")
}

#[cfg(unix)]
fn socket_path() -> PathBuf {
    dir().join("ipc.sock")
}

fn lock_path() -> PathBuf {
    dir().join("ipc.lock")
}

/// Per-connection read/write deadline, so a client that connects and stalls cannot
/// block the single-threaded accept loop.
const IO_TIMEOUT: Duration = Duration::from_secs(2);

#[cfg(unix)]
fn socket_name(_token: &str) -> std::io::Result<interprocess::local_socket::Name<'static>> {
    use interprocess::local_socket::GenericFilePath;
    socket_path().to_fs_name::<GenericFilePath>().map(|n| n.into_owned())
}

#[cfg(windows)]
fn socket_name(token: &str) -> std::io::Result<interprocess::local_socket::Name<'static>> {
    use interprocess::local_socket::GenericNamespaced;
    let id = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, format!("captare-ipc:{token}").as_bytes()).simple();
    format!("captare-{id}.sock").to_ns_name::<GenericNamespaced>().map(|n| n.into_owned())
}

// ---------------------------------------------------------------------------------------
// Instance lock

#[cfg(unix)]
mod lock {
    use std::fs::{File, OpenOptions};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::Path;

    fn open(path: &Path) -> std::io::Result<File> {
        OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(path)
    }

    fn whole_file(kind: libc::c_short) -> libc::flock {
        // SAFETY: flock is a plain C struct; all-zero is a valid value.
        let mut fl: libc::flock = unsafe { std::mem::zeroed() };
        fl.l_type = kind;
        fl.l_whence = libc::SEEK_SET as libc::c_short;
        fl
    }

    /// Take the instance lock. `Ok(None)` when another process holds it. The returned
    /// file must stay open for as long as the lock should be held.
    pub fn acquire(path: &Path) -> std::io::Result<Option<File>> {
        let f = open(path)?;
        let fl = whole_file(libc::F_WRLCK as libc::c_short);
        // SAFETY: valid fd and a fully initialized flock struct.
        if unsafe { libc::fcntl(f.as_raw_fd(), libc::F_SETLK, &fl) } == 0 {
            return Ok(Some(f));
        }
        let e = std::io::Error::last_os_error();
        match e.raw_os_error() {
            Some(libc::EACCES) | Some(libc::EAGAIN) => Ok(None),
            _ => Err(e),
        }
    }

    /// Wait until the instance lock is free and take it. Used after `--replace` so this
    /// process claims ownership immediately when its predecessor exits without polling.
    pub fn acquire_blocking(path: &Path) -> std::io::Result<File> {
        let f = open(path)?;
        let fl = whole_file(libc::F_WRLCK as libc::c_short);
        loop {
            // SAFETY: valid fd and a fully initialized flock struct.
            if unsafe { libc::fcntl(f.as_raw_fd(), libc::F_SETLKW, &fl) } == 0 {
                return Ok(f);
            }
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::EINTR) {
                return Err(e);
            }
        }
    }

    /// Pid of the process holding the lock, if any (`None` when free or never created).
    pub fn holder(path: &Path) -> Option<u32> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        let f = open(path).ok()?;
        let mut fl = whole_file(libc::F_WRLCK as libc::c_short);
        // SAFETY: valid fd and a fully initialized flock struct the kernel fills in.
        if unsafe { libc::fcntl(f.as_raw_fd(), libc::F_GETLK, &mut fl) } != 0 {
            return None;
        }
        (fl.l_type != libc::F_UNLCK as libc::c_short).then_some(fl.l_pid as u32)
    }
}

/// Windows: an exclusive `LockFileEx` lock (std's `File::try_lock`) on `ipc.lock`, which
/// Windows releases when the holder exits. A locked file can't be read, so the holder's
/// pid goes in `ipc.pid` beside it.
#[cfg(windows)]
mod lock {
    use std::fs::{File, OpenOptions, TryLockError};
    use std::path::{Path, PathBuf};

    fn open(path: &Path) -> std::io::Result<File> {
        OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)
    }

    fn pid_path(path: &Path) -> PathBuf {
        path.with_extension("pid")
    }

    /// Take the instance lock. `Ok(None)` when another process holds it. The returned
    /// file must stay open for as long as the lock should be held.
    pub fn acquire(path: &Path) -> std::io::Result<Option<File>> {
        let f = open(path)?;
        match f.try_lock() {
            Ok(()) => {
                let _ = std::fs::write(pid_path(path), std::process::id().to_string());
                Ok(Some(f))
            }
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e),
        }
    }

    /// Wait until the instance lock is free and take it. Used after `--replace` so this
    /// process claims ownership immediately when its predecessor exits without polling.
    pub fn acquire_blocking(path: &Path) -> std::io::Result<File> {
        let f = open(path)?;
        f.lock()?;
        let _ = std::fs::write(pid_path(path), std::process::id().to_string());
        Ok(f)
    }

    /// Pid of the process holding the lock, if any (`None` when free or never created;
    /// `Some(0)` when it is held but the pid file is missing).
    pub fn holder(path: &Path) -> Option<u32> {
        if !std::fs::symlink_metadata(path).ok()?.is_file() {
            return None;
        }
        let f = open(path).ok()?;
        match f.try_lock() {
            // Free: dropping `f` releases the lock taken just now.
            Ok(()) => None,
            Err(TryLockError::WouldBlock) => Some(std::fs::read_to_string(pid_path(path)).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0)),
            Err(TryLockError::Error(_)) => None,
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod lock {
    use std::fs::File;
    use std::path::Path;

    pub fn acquire(_path: &Path) -> std::io::Result<Option<File>> {
        Ok(None)
    }

    pub fn acquire_blocking(_path: &Path) -> std::io::Result<File> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "instance locking unsupported"))
    }

    pub fn holder(_path: &Path) -> Option<u32> {
        None
    }
}

/// Pid of the running instance, if one holds the instance lock. On Windows it can be the
/// previous instance's for a moment after a new one took the lock.
pub fn running_pid() -> Option<u32> {
    lock::holder(&lock_path())
}

/// Wait (up to `timeout`) until no instance holds the lock. `true` once it is free.
pub fn wait_until_gone(timeout: Duration) -> bool {
    let end = Instant::now() + timeout;
    loop {
        if running_pid().is_none() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Become the instance: the lock is then held until this process ends (however it ends).
/// `false` when another process has it. `replace`: go on without it in that case.
pub fn claim(replace: bool) -> bool {
    if let Err(e) = captare_core::fsutil::ensure_private_dir(&dir()) {
        log::warn!("creating the runtime folder: {e}");
    }
    match lock::acquire(&lock_path()) {
        Ok(Some(f)) => {
            // Held for as long as the file is open.
            std::mem::forget(f);
            // Only now nobody else can be writing new ones.
            remove_stale();
            true
        }
        Ok(None) if replace => {
            log::warn!("taking over the control socket from the running instance");
            acquire_lock_when_free();
            true
        }
        Ok(None) => false,
        // Better two instances than none.
        Err(e) => {
            log::warn!("instance lock unavailable: {e}");
            acquire_lock_when_free();
            true
        }
    }
}

/// When an instance started without the lock (`--replace` or a temporary lock error),
/// wait on a blocking lock until the previous owner exits so `running_pid()` stays
/// accurate without polling or deleting our own live token or socket.
fn acquire_lock_when_free() {
    let path = lock_path();
    let _ = std::thread::Builder::new().name("captare-lock".into()).spawn(move || match lock::acquire_blocking(&path) {
        Ok(f) => {
            std::mem::forget(f);
            log::debug!("IPC: acquired instance lock after takeover");
        }
        Err(e) => {
            log::warn!("IPC: cannot wait for instance lock: {e}");
        }
    });
}

/// What a starting `captare` does: `send` its command to the running instance (`true` when
/// that took it), or `claim` the instance for itself. Both are tried until one works,
/// because another process may become the instance, or end, in between. `true`: this
/// process is the instance now.
pub fn hand_over_or_claim(mut send: impl FnMut() -> anyhow::Result<bool>, mut claim: impl FnMut() -> bool, timeout: Duration) -> anyhow::Result<bool> {
    let end = Instant::now() + timeout;
    loop {
        if send()? {
            return Ok(false);
        }
        if claim() {
            return Ok(true);
        }
        if Instant::now() >= end {
            bail!("another Captare instance is running but not answering (start with --replace to take over)");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

// ---------------------------------------------------------------------------------------
// Client

/// What happened to a command sent to the running instance.
#[derive(Debug)]
pub enum Delivery {
    /// Accepted; carries the reply when one was waited for.
    Delivered(Option<Reply>),
    /// No instance is running.
    NotRunning,
    /// The instance is quitting; start a new one once [`wait_until_gone`] says so.
    Closing,
}

/// Remove the socket and token of an instance that is no longer running. Only called by
/// the process that holds the instance lock.
fn remove_stale() {
    #[cfg(unix)]
    {
        let sock = socket_path();
        if std::fs::symlink_metadata(&sock).is_ok() {
            match std::fs::remove_file(&sock) {
                Ok(()) => log::info!("removed a stale control socket left by an instance that is no longer running"),
                Err(e) => log::warn!("cannot remove stale control socket {}: {e}", sock.display()),
            }
        }
    }
    let _ = std::fs::remove_file(token_path());
}

/// An instance holds the lock but has not written its token yet: it is starting up. One
/// that is quitting keeps its token until it has gone, so the two can be told apart.
pub fn starting() -> bool {
    running_pid().is_some() && !token_path().exists()
}

/// Deliver a command to the running instance. With `wait`, block until it has finished
/// and return its [`Reply`].
pub fn send(cmd: &Command, wait: bool) -> anyhow::Result<Delivery> {
    let Some(holder) = running_pid() else {
        return Ok(Delivery::NotRunning);
    };
    let token = match std::fs::read_to_string(token_path()) {
        Ok(t) => t.trim().to_string(),
        Err(_) => {
            // Starting up (lock taken, token not written yet) or quitting.
            log::trace!("IPC: instance {holder} has no token yet");
            return Ok(Delivery::Closing);
        }
    };
    let activation = std::env::var("XDG_ACTIVATION_TOKEN").ok().filter(|t| !t.is_empty());
    let name = socket_name(&token)?;
    let line = message(&Envelope { token, command: cmd.clone(), wait, activation })?;
    let mut conn = match Stream::connect(name) {
        Ok(c) => c,
        Err(e) => {
            // The instance removes its socket when it quits, and has none at first.
            if SocketGone::is(&e) {
                log::debug!("instance {holder} has no socket (quitting or starting?)");
                return Ok(Delivery::Closing);
            }
            bail!("Captare is running but does not accept commands: {e}");
        }
    };
    let _ = conn.set_recv_timeout(Some(Duration::from_secs(10)));
    let _ = conn.set_send_timeout(Some(Duration::from_secs(10)));
    log::debug!("IPC: sending to Captare (pid {holder}): {cmd}{}", if wait { ", waiting for its answer" } else { "" });
    let sent = Instant::now();
    conn.write_all(line.as_bytes()).context("sending the command to Captare")?;
    let mut reader = BufReader::new(conn);
    let mut ack = String::new();
    (&mut reader).take(256).read_line(&mut ack).context("waiting for Captare to accept the command")?;
    log::debug!("IPC: answered {:?} after {} ms", ack.trim(), sent.elapsed().as_millis());
    match ack.trim() {
        "ok" => {}
        a if a.starts_with("closing") => return Ok(Delivery::Closing),
        "" => bail!("Captare closed the connection without answering"),
        "invalid" => bail!("the running Captare did not understand the command (an older version still running? restart it with `captare quit`)"),
        "busy" => bail!("Captare is busy with too many waiting commands; try again"),
        a => bail!("running instance rejected the command: {a}"),
    }
    if !wait {
        return Ok(Delivery::Delivered(None));
    }
    // Interactive commands take as long as the user does.
    let _ = reader.get_mut().set_recv_timeout(None);
    let mut buf = String::new();
    (&mut reader).take(MAX_REPLY).read_line(&mut buf).context("waiting for Captare's answer")?;
    if buf.is_empty() {
        bail!("Captare exited before answering");
    }
    if !buf.ends_with('\n') {
        bail!("Captare's answer was too large or cut off");
    }
    let reply: Reply = serde_json::from_str(&buf).context("reading Captare's answer")?;
    log::debug!("IPC: finished after {} ms: {:?}", sent.elapsed().as_millis(), reply.status);
    Ok(Delivery::Delivered(Some(reply)))
}

/// The line sent for a request, unless it is longer than the instance accepts.
fn message(env: &Envelope) -> anyhow::Result<String> {
    let mut line = serde_json::to_string(env)?;
    line.push('\n');
    if line.len() as u64 > MAX_MESSAGE {
        bail!("too many files for one command; use several commands with fewer files each");
    }
    Ok(line)
}

/// Errors meaning "nothing listens at that path": no socket, or one left by a crashed
/// instance that the new one is about to replace.
struct SocketGone;
impl SocketGone {
    fn is(e: &std::io::Error) -> bool {
        matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused)
    }
}

/// Try to deliver a legacy (fire-and-forget) command. `Ok(true)` if delivered; when the
/// instance is quitting, waits for it to go (up to `patience`) and reports `Ok(false)` so
/// the caller starts a new one.
pub fn send_to_running(cmd: &Command, patience: Duration) -> anyhow::Result<bool> {
    let deadline = Instant::now() + patience;
    loop {
        match send(cmd, false)? {
            Delivery::Delivered(_) => return Ok(true),
            Delivery::NotRunning => return Ok(false),
            // Quitting (wait for it to go) or just starting (its socket appears soon).
            Delivery::Closing if running_pid().is_none() => return Ok(false),
            Delivery::Closing if Instant::now() >= deadline => {
                bail!("another Captare is starting or quitting and has not answered after {} s", patience.as_secs())
            }
            Delivery::Closing => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// Start a background instance (`captare --background`) detached from this process.
pub fn spawn_instance() -> anyhow::Result<std::process::Child> {
    let exe = captare_core::programs::current_exe().context("locating the captare executable")?;
    let mut c = std::process::Command::new(exe);
    c.arg("--background").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        // Its own process group: Ctrl+C in the terminal must not kill the service.
        use std::os::unix::process::CommandExt;
        c.process_group(0);
    }
    // Started for a browser, this program ends with the browser's job; Captare must not.
    #[cfg(windows)]
    let child = {
        use std::os::windows::process::CommandExt;
        c.creation_flags(windows::Win32::System::Threading::CREATE_BREAKAWAY_FROM_JOB.0);
        c.spawn().or_else(|_| c.creation_flags(0).spawn())
    };
    #[cfg(not(windows))]
    let child = c.spawn();
    let child = child.context("starting Captare")?;
    log::info!("Captare isn't running: started it in the background (pid {})", child.id());
    Ok(child)
}

/// Send a command, starting a background instance first when none runs. Used by the
/// scripted commands, which stay a client and wait for the result.
pub fn send_starting(cmd: &Command, wait: bool) -> anyhow::Result<Option<Reply>> {
    let mut child: Option<std::process::Child> = None;
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        match send(cmd, wait)? {
            Delivery::Delivered(r) => return Ok(r),
            // Quitting (a new instance is started once it has gone) or still starting.
            Delivery::Closing => {}
            Delivery::NotRunning if child.is_none() => child = Some(spawn_instance()?),
            Delivery::NotRunning => {}
        }
        if let Some(status) = child.as_mut().and_then(|c| c.try_wait().ok().flatten()) {
            if !status.success() {
                bail!("Captare could not start ({status}); run `captare` in a terminal to see why");
            }
            // Another process became the instance first: ours left it to that one.
            child = None;
        }
        if Instant::now() >= deadline {
            bail!("Captare did not answer within {} s (run `captare` in a terminal to see why)", START_TIMEOUT.as_secs());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

// ---------------------------------------------------------------------------------------
// Server

/// The user chose not to quit after all: accept commands again.
pub fn keep_running() {
    SHUTTING_DOWN.store(false, Ordering::SeqCst);
}

/// Mark the instance as quitting: new connections are answered `closing`, and the
/// socket file is removed (if it is still ours) so the next `captare` starts afresh.
pub fn begin_shutdown() {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
    #[cfg(unix)]
    if let Some(ours) = OUR_SOCKET.get() {
        use std::os::unix::fs::MetadataExt;
        let p = socket_path();
        if std::fs::symlink_metadata(&p).is_ok_and(|m| (m.dev(), m.ino()) == *ours) {
            let _ = std::fs::remove_file(&p);
        }
    }
}

static HELD: AtomicBool = AtomicBool::new(false);

/// Answer new connections `closing` while the instance that replaces this one is started.
/// Unlike [`begin_shutdown`] this can be taken back.
pub fn hold_commands(on: bool) {
    HELD.store(on, Ordering::SeqCst);
}

/// Device and inode of the socket this instance created (so quitting never removes a
/// socket that a newer instance put in its place).
#[cfg(unix)]
static OUR_SOCKET: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();

/// The acknowledgement line for a parsed request.
fn ack_for(env: Option<&Envelope>, token: &str) -> Result<(), &'static str> {
    match env {
        None => Err("invalid"),
        Some(e) if !bool::from(e.token.as_bytes().ct_eq(token.as_bytes())) => Err("denied"),
        Some(_) => Ok(()),
    }
}

/// Commands that make this instance quit.
fn is_quit(c: &Command) -> bool {
    matches!(c, Command::Quit | Command::Run { action: captare_core::HotkeyAction::Exit, .. })
}

/// Start listening on a background thread; incoming commands are forwarded to `commands`.
/// Only for the process that [`claim`]ed the instance.
pub fn serve(commands: Commands) -> anyhow::Result<()> {
    let d = dir();
    captare_core::fsutil::ensure_private_dir(&d).context("creating runtime dir")?;
    let commands = commands.from("the command line (IPC)");
    let mut bytes = [0u8; 32];
    rand::Rng::fill(&mut rand::rng(), &mut bytes[..]);
    let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    captare_core::fsutil::atomic_write(&token_path(), token.as_bytes(), 0o600)?;

    let listener = ListenerOptions::new()
        .name(socket_name(&token)?)
        // A stale socket from a crashed instance is replaced (the lock above proves
        // nobody else is serving it).
        .try_overwrite(true)
        .create_sync()
        .context("creating IPC socket")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let p = socket_path();
        let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
        if let Ok(m) = std::fs::symlink_metadata(&p) {
            let _ = OUR_SOCKET.set((m.dev(), m.ino()));
        }
    }

    std::thread::Builder::new().name("captare-ipc".into()).spawn(move || {
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;
        const MAX_CONNS: usize = 16;
        let active = Arc::new(AtomicUsize::new(0));
        for conn in listener.incoming() {
            let mut conn = match conn {
                Ok(c) => c,
                Err(e) => {
                    log::debug!("IPC: a connection failed: {e}");
                    continue;
                }
            };
            if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNS {
                active.fetch_sub(1, Ordering::SeqCst);
                log::warn!("IPC: refused connection, {MAX_CONNS} already active");
                let _ = conn.write_all(b"busy\n");
                continue;
            }
            struct ConnGuard(Arc<AtomicUsize>);
            impl Drop for ConnGuard {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::SeqCst);
                }
            }
            let _guard = ConnGuard(active.clone());
            let token = token.clone();
            let commands = commands.clone();
            if let Err(e) = std::thread::Builder::new().name("captare-ipc-conn".into()).spawn(move || {
                let _guard = _guard;
                let _ = conn.set_recv_timeout(Some(IO_TIMEOUT));
                let _ = conn.set_send_timeout(Some(IO_TIMEOUT));
                let mut reader = BufReader::new(conn);
                let mut line = String::new();
                let res = (&mut reader).take(MAX_MESSAGE).read_line(&mut line);
                // Not the parser's own words: they can quote the message (which has the token).
                let problem = res.as_ref().err().map(|e| e.to_string());
                let env = res.ok().and_then(|_| serde_json::from_str::<Envelope>(&line).ok());
                if let Err(reply) = ack_for(env.as_ref(), &token) {
                    if reply == "denied" {
                        log::warn!("IPC: rejected message with bad token");
                    } else {
                        log::warn!("IPC: a message of {} bytes was not understood ({})", line.len(), problem.as_deref().unwrap_or("from another version of Captare, or too long"));
                    }
                    let _ = reader.get_mut().write_all(format!("{reply}\n").as_bytes());
                    return;
                }
                let env = env.expect("checked by ack_for");
                #[cfg(target_os = "linux")]
                if let Some(t) = &env.activation {
                    captare_capture::hotkeys::set_activation_token(t.clone());
                }
                if SHUTTING_DOWN.load(Ordering::SeqCst) || HELD.load(Ordering::SeqCst) {
                    log::info!("IPC: not done, Captare is quitting: {}", env.command);
                    let _ = reader.get_mut().write_all(format!("closing {}\n", std::process::id()).as_bytes());
                    return;
                }
                // From now on, a new `captare` starts its own instance instead of handing its
                // command to this one (unless the user decides to stay). The socket stays until
                // then, to say so. Only once the command is taken: a quit refused as `busy`
                // left an instance that turned every command away without quitting.
                let quitting = is_quit(&env.command);
                if !env.wait {
                    if quitting {
                        SHUTTING_DOWN.store(true, Ordering::SeqCst);
                    }
                    commands.send(env.command);
                    let _ = reader.get_mut().write_all(b"ok\n");
                    return;
                }
                if WAITERS.fetch_add(1, Ordering::SeqCst) >= MAX_WAITERS {
                    WAITERS.fetch_sub(1, Ordering::SeqCst);
                    log::warn!("IPC: refused, {MAX_WAITERS} commands already wait for an answer: {}", env.command);
                    let _ = reader.get_mut().write_all(b"busy\n");
                    return;
                }
                if quitting {
                    SHUTTING_DOWN.store(true, Ordering::SeqCst);
                }
                let (responder, rx) = Responder::new();
                commands.send_with_reply(env.command, responder);
                let mut conn = reader.into_inner();
                if let Err(e) = conn.write_all(b"ok\n") {
                    log::debug!("IPC: the sender went away: {e}");
                    WAITERS.fetch_sub(1, Ordering::SeqCst);
                    return;
                }
                let spawned = std::thread::Builder::new().name("captare-ipc-reply".into()).spawn(move || {
                    let reply = futures::executor::block_on(rx).unwrap_or_else(|_| Reply::error("Captare dropped the command"));
                    let mut s = serde_json::to_string(&reply).unwrap_or_else(|_| "{\"status\":\"error\"}".into());
                    s.push('\n');
                    match conn.write_all(s.as_bytes()) {
                        Ok(()) => log::debug!("IPC: answered {:?}", reply.status),
                        Err(e) => log::debug!("IPC: the sender didn't wait for its answer ({:?}): {e}", reply.status),
                    }
                    WAITERS.fetch_sub(1, Ordering::SeqCst);
                });
                if let Err(e) = spawned {
                    log::warn!("IPC: cannot answer: {e}");
                    WAITERS.fetch_sub(1, Ordering::SeqCst);
                }
            }) {
                log::warn!("IPC: cannot spawn connection handler: {e}");
            }
        }
    })?;
    log::debug!("IPC: listening in {}", d.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_defaults_to_fire_and_forget() {
        // What older clients send: no `wait` field.
        let e: Envelope = serde_json::from_str(r#"{"token":"t","command":{"cmd":"quit"}}"#).unwrap();
        assert!(!e.wait);
        assert!(is_quit(&e.command));
        assert_eq!(ack_for(Some(&e), "t"), Ok(()));
        assert_eq!(ack_for(Some(&e), "u"), Err("denied"));
        assert_eq!(ack_for(None, "t"), Err("invalid"));
    }

    #[test]
    fn replies_round_trip() {
        for r in [Reply::ok(), Reply::cancelled(), Reply::error("boom"), Reply::data(serde_json::json!({"file": "/x.png"}))] {
            let s = serde_json::to_string(&r).unwrap();
            assert!(!s.contains('\n'));
            assert_eq!(serde_json::from_str::<Reply>(&s).unwrap(), r);
        }
    }

    #[test]
    fn thousands_of_files_fit_in_one_command() {
        let env = |n: usize| Envelope {
            token: "t".repeat(64),
            command: serde_json::from_value(serde_json::json!({ "cmd": "upload_paths", "paths": (0..n).map(|i| format!("/home/user/Pictures/Screenshots/2026-12/screenshot-{i:06}.png")).collect::<Vec<_>>() })).unwrap(),
            wait: false,
            activation: None,
        };
        let line = message(&env(2000)).unwrap();
        // What the instance reads of it.
        let mut read = String::new();
        BufReader::new(line.as_bytes()).take(MAX_MESSAGE).read_line(&mut read).unwrap();
        assert!(serde_json::from_str::<Envelope>(&read).is_ok(), "cut off after {} bytes", read.len());
        assert!(message(&env(100_000)).unwrap_err().to_string().contains("too many files"));
    }

    /// Windows locks belong to the handle, so threads stand for processes here.
    #[cfg(windows)]
    #[test]
    fn of_several_started_at_once_one_runs_and_the_others_hand_over() {
        use std::sync::{Arc, Barrier, Mutex};
        let dir = tempfile::tempdir().unwrap();
        // A crash leaves the file behind, but not the lock.
        std::fs::write(dir.path().join("ipc.lock"), b"").unwrap();
        for dies_first in [false, true] {
            let n = 8;
            let (gate, serving, received, lives) = (Arc::new(Barrier::new(n)), Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
            let dead = Arc::new(AtomicBool::new(!dies_first));
            let threads: Vec<_> = (0..n)
                .map(|_| {
                    let path = dir.path().join("ipc.lock");
                    let (gate, serving, received, lives, dead) = (gate.clone(), serving.clone(), received.clone(), lives.clone(), dead.clone());
                    std::thread::spawn(move || {
                        let held = Mutex::new(None);
                        gate.wait();
                        let send = || {
                            let up = serving.load(Ordering::SeqCst);
                            received.fetch_add(up as usize, Ordering::SeqCst);
                            Ok(up)
                        };
                        let claim = || {
                            let _ = lock::holder(&path);
                            *held.lock().unwrap() = lock::acquire(&path).unwrap();
                            held.lock().unwrap().is_some()
                        };
                        if !hand_over_or_claim(send, claim, Duration::from_secs(20)).unwrap() {
                            return None;
                        }
                        if !dead.swap(true, Ordering::SeqCst) {
                            // Ends before it listens: another one has to take its place.
                            return None;
                        }
                        lives.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(100));
                        serving.store(true, Ordering::SeqCst);
                        held.into_inner().unwrap()
                    })
                })
                .collect();
            let held: Vec<_> = threads.into_iter().filter_map(|t| t.join().unwrap()).collect();
            assert_eq!((held.len(), lives.load(Ordering::SeqCst)), (1, 1));
            assert_eq!(received.load(Ordering::SeqCst), n - 1 - dies_first as usize);
        }
    }

    #[test]
    fn an_instance_that_never_answers_is_reported() {
        let e = hand_over_or_claim(|| Ok(false), || false, Duration::from_millis(50)).unwrap_err();
        assert!(e.to_string().contains("--replace"));
    }

    #[cfg(windows)]
    #[test]
    fn lock_is_exclusive_until_released() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("ipc.lock");
        assert_eq!(lock::holder(&p), None);
        let held = lock::acquire(&p).unwrap().expect("free lock");
        // Windows locks belong to the handle, so a second handle sees it held, as
        // another instance would.
        assert_eq!(lock::holder(&p), Some(std::process::id()));
        assert!(lock::acquire(&p).unwrap().is_none(), "lock is held elsewhere");
        drop(held);
        assert_eq!(lock::holder(&p), None);
        assert!(lock::acquire(&p).unwrap().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn lock_reports_holder_until_it_exits() {
        use std::os::fd::AsRawFd;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("ipc.lock");
        assert_eq!(lock::holder(&p), None);
        // Our own locks are invisible to F_GETLK, so a forked child holds it. Everything
        // the child needs is prepared before the fork (no allocation after it).
        let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&p).unwrap();
        let (mut ready, mut release) = ([0i32; 2], [0i32; 2]);
        // SAFETY: plain pipe/fork/fcntl/read/write/_exit calls with valid arguments; the
        // child only makes async-signal-safe calls before `_exit`.
        unsafe {
            assert_eq!(libc::pipe(ready.as_mut_ptr()), 0);
            assert_eq!(libc::pipe(release.as_mut_ptr()), 0);
            let mut fl: libc::flock = std::mem::zeroed();
            fl.l_type = libc::F_WRLCK as libc::c_short;
            let pid = libc::fork();
            assert!(pid >= 0);
            if pid == 0 {
                libc::close(release[1]);
                let ok = libc::fcntl(f.as_raw_fd(), libc::F_SETLK, &fl) == 0;
                let b = [ok as u8];
                libc::write(ready[1], b.as_ptr().cast(), 1);
                let mut x = [0u8; 1];
                libc::read(release[0], x.as_mut_ptr().cast(), 1);
                libc::_exit(0);
            }
            libc::close(release[0]);
            let mut b = [0u8; 1];
            assert_eq!(libc::read(ready[0], b.as_mut_ptr().cast(), 1), 1);
            assert_eq!(b[0], 1, "child could not lock");
            assert_eq!(lock::holder(&p), Some(pid as u32));
            assert!(lock::acquire(&p).unwrap().is_none(), "lock is held elsewhere");
            libc::close(release[1]);
            let mut status = 0;
            libc::waitpid(pid, &mut status, 0);
        }
        // Released by the kernel when the holder exits.
        assert_eq!(lock::holder(&p), None);
        assert!(lock::acquire(&p).unwrap().is_some());
    }
}
