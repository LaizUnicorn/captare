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
//! can wait until the old instance has really gone.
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

/// Largest request accepted by the instance.
const MAX_MESSAGE: u64 = 64 * 1024;
/// Largest reply accepted by the client (OCR text, QR codes, paths, URLs).
const MAX_REPLY: u64 = 1024 * 1024;
/// Connections waiting for a reply at the same time.
const MAX_WAITERS: usize = 32;
/// How long `captare quit` (and a new instance) waits for a quitting one to exit.
pub const EXIT_TIMEOUT: Duration = Duration::from_secs(5);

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

    pub fn holder(_path: &Path) -> Option<u32> {
        None
    }
}

/// Pid of the running instance, if one holds the instance lock.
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

// ---------------------------------------------------------------------------------------
// Client

/// What happened to a command sent to the running instance.
#[derive(Debug)]
pub enum Delivery {
    /// Accepted; carries the reply when one was waited for.
    Delivered(Option<Reply>),
    /// No instance is running (a stale socket, if any, has been removed).
    NotRunning,
    /// The instance is quitting; start a new one once [`wait_until_gone`] says so.
    Closing,
}

/// Remove the socket and token of an instance that is no longer running. Only called
/// when nobody holds the instance lock.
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

/// Deliver a command to the running instance. With `wait`, block until it has finished
/// and return its [`Reply`].
pub fn send(cmd: &Command, wait: bool) -> anyhow::Result<Delivery> {
    let holder = running_pid();
    let token = match std::fs::read_to_string(token_path()) {
        Ok(t) => t.trim().to_string(),
        Err(_) => {
            return match holder {
                // Starting up (lock taken, token not written yet) or quitting.
                Some(pid) => {
                    log::trace!("IPC: instance {pid} has no token yet");
                    Ok(Delivery::Closing)
                }
                None => Ok(Delivery::NotRunning),
            };
        }
    };
    let mut conn = match Stream::connect(socket_name(&token)?) {
        Ok(c) => c,
        Err(e) => {
            return match holder {
                // The instance removes its socket when it starts quitting.
                Some(pid) if SocketGone::is(&e) => {
                    log::debug!("instance {pid} has no socket (quitting?)");
                    Ok(Delivery::Closing)
                }
                Some(pid) => bail!("Captare (pid {pid}) is running but does not accept commands: {e}"),
                None => {
                    remove_stale();
                    Ok(Delivery::NotRunning)
                }
            };
        }
    };
    let _ = conn.set_recv_timeout(Some(Duration::from_secs(10)));
    let _ = conn.set_send_timeout(Some(Duration::from_secs(10)));
    let activation = std::env::var("XDG_ACTIVATION_TOKEN").ok().filter(|t| !t.is_empty());
    let mut line = serde_json::to_string(&Envelope { token, command: cmd.clone(), wait, activation })?;
    line.push('\n');
    log::debug!("IPC: sending to Captare (pid {}): {cmd}{}", holder.unwrap_or(0), if wait { ", waiting for its answer" } else { "" });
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

/// Errors meaning "nothing listens at that path" (as opposed to a refused or hung peer).
struct SocketGone;
impl SocketGone {
    fn is(e: &std::io::Error) -> bool {
        e.kind() == std::io::ErrorKind::NotFound
    }
}

/// Try to deliver a legacy (fire-and-forget) command. `Ok(true)` if delivered; when the
/// instance is quitting, waits for it to go and reports `Ok(false)` so the caller starts
/// a new one.
pub fn send_to_running(cmd: &Command) -> anyhow::Result<bool> {
    let deadline = Instant::now() + EXIT_TIMEOUT;
    loop {
        match send(cmd, false)? {
            Delivery::Delivered(_) => return Ok(true),
            Delivery::NotRunning => return Ok(false),
            // Quitting (wait for it to go) or just starting (its socket appears soon).
            Delivery::Closing if running_pid().is_none() => return Ok(false),
            Delivery::Closing if Instant::now() >= deadline => {
                bail!("the running Captare is quitting but has not exited after {} s", EXIT_TIMEOUT.as_secs())
            }
            Delivery::Closing => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// Start a background instance (`captare --background`) detached from this process.
pub fn spawn_instance() -> anyhow::Result<std::process::Child> {
    let exe = std::env::current_exe().context("locating the captare executable")?;
    let mut c = std::process::Command::new(exe);
    c.arg("--background").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        // Its own process group: Ctrl+C in the terminal must not kill the service.
        use std::os::unix::process::CommandExt;
        c.process_group(0);
    }
    let child = c.spawn().context("starting Captare")?;
    log::info!("Captare isn't running: started it in the background (pid {})", child.id());
    Ok(child)
}

/// Send a command, starting a background instance first when none runs. Used by the
/// scripted commands, which stay a client and wait for the result.
pub fn send_starting(cmd: &Command, wait: bool) -> anyhow::Result<Option<Reply>> {
    let mut child: Option<std::process::Child> = None;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match send(cmd, wait)? {
            Delivery::Delivered(r) => return Ok(r),
            // Quitting (a new instance is started once it has gone) or still starting.
            Delivery::Closing => {}
            Delivery::NotRunning if child.is_none() => child = Some(spawn_instance()?),
            Delivery::NotRunning => {}
        }
        if let Some(status) = child.as_mut().and_then(|c| c.try_wait().ok().flatten()) {
            bail!("Captare could not start ({status}); run `captare` in a terminal to see why");
        }
        if Instant::now() >= deadline {
            bail!("Captare did not answer within 20 s (run `captare` in a terminal to see why)");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

// ---------------------------------------------------------------------------------------
// Server

/// Mark the instance as quitting: new connections are answered `closing`, and the
/// socket file is removed (if it is still ours) so the next `captare` starts afresh.
pub fn begin_shutdown() {
    if SHUTTING_DOWN.swap(true, Ordering::SeqCst) {
        return;
    }
    #[cfg(unix)]
    if let Some(ours) = OUR_SOCKET.get() {
        use std::os::unix::fs::MetadataExt;
        let p = socket_path();
        if std::fs::symlink_metadata(&p).is_ok_and(|m| (m.dev(), m.ino()) == *ours) {
            let _ = std::fs::remove_file(&p);
        }
    }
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
/// `replace`: take over even while another instance holds the lock.
pub fn serve(commands: Commands, replace: bool) -> anyhow::Result<()> {
    let d = dir();
    captare_core::fsutil::ensure_private_dir(&d).context("creating runtime dir")?;
    // Held (the file stays open) for the life of the process.
    match lock::acquire(&lock_path()) {
        Ok(Some(f)) => std::mem::forget(f),
        Ok(None) if replace => log::warn!("taking over the control socket from the running instance"),
        Ok(None) => bail!("another Captare instance (pid {}) is running", running_pid().map(|p| p.to_string()).unwrap_or_else(|| "?".into())),
        Err(e) => log::warn!("instance lock unavailable: {e}"),
    }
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
        for conn in listener.incoming() {
            let conn = match conn {
                Ok(c) => c,
                Err(e) => {
                    log::debug!("IPC: a connection failed: {e}");
                    continue;
                }
            };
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
                continue;
            }
            let env = env.expect("checked by ack_for");
            #[cfg(target_os = "linux")]
            if let Some(t) = &env.activation {
                captare_capture::hotkeys::set_activation_token(t.clone());
            }
            if SHUTTING_DOWN.load(Ordering::SeqCst) {
                log::info!("IPC: not done, Captare is quitting: {}", env.command);
                let _ = reader.get_mut().write_all(format!("closing {}\n", std::process::id()).as_bytes());
                continue;
            }
            if is_quit(&env.command) {
                // From now on, a new `captare` starts its own instance instead of
                // handing its command to this one.
                begin_shutdown();
            }
            if !env.wait {
                commands.send(env.command);
                let _ = reader.get_mut().write_all(b"ok\n");
                continue;
            }
            if WAITERS.fetch_add(1, Ordering::SeqCst) >= MAX_WAITERS {
                WAITERS.fetch_sub(1, Ordering::SeqCst);
                log::warn!("IPC: refused, {MAX_WAITERS} commands already wait for an answer: {}", env.command);
                let _ = reader.get_mut().write_all(b"busy\n");
                continue;
            }
            let (responder, rx) = Responder::new();
            commands.send_with_reply(env.command, responder);
            let mut conn = reader.into_inner();
            if let Err(e) = conn.write_all(b"ok\n") {
                log::debug!("IPC: the sender went away: {e}");
                WAITERS.fetch_sub(1, Ordering::SeqCst);
                continue;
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
