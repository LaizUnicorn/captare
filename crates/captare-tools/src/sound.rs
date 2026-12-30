//! Fire-and-forget notification sounds.
//!
//! * Linux: freedesktop sound theme files (Ocean on Plasma, then freedesktop) played
//!   with `pw-play` / `paplay`; with no theme file, Captare's own shutter and "done"
//!   sounds, then `canberra-gtk-play -i <event-id>`.
//! * macOS: `/usr/bin/afplay` with sounds from `/System/Library/Sounds`.
//! * Windows: Captare's own shutter and "done" sounds (Windows' default scheme gives the
//!   events Captare used the same chime, so a capture sounded like one sound twice), and
//!   `PlaySoundW` with system event aliases for the others.
//!
//! Every failure is silent: a missing sound must never break a capture.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Sound {
    Shutter,
    TaskCompleted,
    /// Something else is done: a color copied, a text read.
    Action,
    Error,
    RecordStart,
    RecordStop,
}

/// The file types a sound of the user's own can have.
pub const OWN_TYPES: &[&str] = if cfg!(windows) {
    &["wav"]
} else if cfg!(target_os = "macos") {
    &["wav", "aiff", "aif", "mp3", "m4a"]
} else {
    &["wav", "oga", "ogg", "flac"]
};

/// Play the user's own file for `s`, or `s` when it isn't there. Off this thread: the file
/// can be on a drive that takes long to answer.
pub fn play_own(s: Sound, file: std::path::PathBuf) {
    let started = std::thread::Builder::new().name("captare-sound".into()).spawn(move || {
        if !file.is_file() {
            log::warn!("the {s:?} sound {} isn't there; playing Captare's", file.display());
            return imp::play(s);
        }
        imp::play_file(s, &file);
    });
    if let Err(e) = started {
        log::debug!("the {s:?} sound wasn't played: {e}");
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod imp {
    use super::Sound;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    fn event_ids(s: Sound) -> &'static [&'static str] {
        match s {
            Sound::Shutter => &["screen-capture", "camera-shutter"],
            Sound::TaskCompleted => &["complete", "message"],
            Sound::Action => &["dialog-information", "message"],
            Sound::Error => &["dialog-error", "dialog-warning"],
            Sound::RecordStart => &["service-login", "device-added"],
            Sound::RecordStop => &["service-logout", "device-removed"],
        }
    }

    fn find_file(s: Sound) -> Option<PathBuf> {
        let mut bases = Vec::new();
        if let Some(d) = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share"))) {
            bases.push(d.join("sounds"));
        }
        let data_dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
        bases.extend(data_dirs.split(':').filter(|d| d.starts_with('/')).map(|d| PathBuf::from(d).join("sounds")));
        for id in event_ids(s) {
            for base in &bases {
                for theme in ["ocean", "freedesktop"] {
                    for ext in ["oga", "ogg", "wav"] {
                        let p = base.join(theme).join("stereo").join(format!("{id}.{ext}"));
                        if p.is_file() {
                            return Some(p);
                        }
                    }
                }
            }
        }
        None
    }

    /// Captare's own sound written once a run to a file a player can open.
    fn own_file(s: Sound) -> Option<PathBuf> {
        use std::sync::OnceLock;
        static SHUTTER: OnceLock<Option<PathBuf>> = OnceLock::new();
        static DONE: OnceLock<Option<PathBuf>> = OnceLock::new();
        let (cell, name, wav) = match s {
            Sound::Shutter => (&SHUTTER, "shutter", super::own::shutter()),
            Sound::TaskCompleted => (&DONE, "done", super::own::done()),
            _ => return None,
        };
        cell.get_or_init(|| {
            let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
            let p = write_new(&dir, name, wav)?;
            sweep_stale(&dir, std::process::id(), &|pid| std::path::Path::new(&format!("/proc/{pid}")).exists());
            Some(p)
        })
        .clone()
    }

    /// Write `wav` to a new file of ours in `dir`. Never opens an existing name: the
    /// fallback dir is the shared temp folder, where someone else could have left a file
    /// or a link under the name we want (create_new refuses both, links included).
    fn write_new(dir: &std::path::Path, name: &str, wav: &[u8]) -> Option<PathBuf> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let pid = std::process::id();
        (0..8).find_map(|n| {
            let p = dir.join(if n == 0 { format!("captare-{name}-{pid}.wav") } else { format!("captare-{name}-{pid}-{n}.wav") });
            let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&p).ok()?;
            match f.write_all(wav) {
                Ok(()) => Some(p),
                Err(_) => {
                    let _ = std::fs::remove_file(&p);
                    None
                }
            }
        })
    }

    /// Remove the sound files earlier runs left behind (nothing removes them at exit):
    /// only regular files of ours, named by a process that is gone. `alive` is false for
    /// a process id that no longer runs; without /proc nothing is removed.
    fn sweep_stale(dir: &std::path::Path, own_pid: u32, alive: &dyn Fn(u32) -> bool) {
        use std::os::unix::fs::MetadataExt;
        if !std::path::Path::new("/proc/self").exists() {
            return;
        }
        // /proc/self is our own process directory, owned by our user.
        let Ok(uid) = std::fs::metadata("/proc/self").map(|m| m.uid()) else { return };
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for e in entries.flatten() {
            let name = e.file_name();
            let Some(pid) = name.to_str().and_then(stale_pid) else { continue };
            if pid == own_pid || alive(pid) {
                continue;
            }
            if e.metadata().is_ok_and(|m| m.file_type().is_file() && m.uid() == uid) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }

    /// The process id in one of our sound file names (`captare-shutter-123.wav`,
    /// `captare-done-123-2.wav`), or None for any other name.
    fn stale_pid(name: &str) -> Option<u32> {
        let rest = name.strip_prefix("captare-")?.strip_suffix(".wav")?;
        let rest = rest.strip_prefix("shutter-").or_else(|| rest.strip_prefix("done-"))?;
        let pid = rest.split_once('-').map_or(rest, |(pid, n)| if n.parse::<u8>().is_ok() { pid } else { "" });
        pid.parse().ok()
    }

    pub fn play_file(s: Sound, file: &std::path::Path) {
        let Some(player) = crate::proc::find_executable("pw-play").or_else(|| crate::proc::find_executable("paplay")) else {
            log::debug!("the {s:?} sound wasn't played: there is no pw-play or paplay");
            return;
        };
        let mut c = Command::new(player);
        // `./` keeps a name that starts with a dash from being an option.
        c.arg(if file.is_absolute() { file.to_path_buf() } else { std::path::Path::new(".").join(file) });
        c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        super::spawn_and_reap(c);
    }

    fn cmd_for(s: Sound) -> Option<Command> {
        let mut cmd = match (find_file(s).or_else(|| own_file(s)), crate::proc::find_executable("pw-play").or_else(|| crate::proc::find_executable("paplay"))) {
            (Some(file), Some(player)) => {
                let mut c = Command::new(player);
                c.arg(file);
                c
            }
            _ => match crate::proc::find_executable("canberra-gtk-play") {
                Some(p) => {
                    let mut c = Command::new(p);
                    c.args(["-i", event_ids(s)[0]]);
                    c
                }
                None => {
                    log::debug!("no {s:?} sound: there is no sound file with a player (pw-play, paplay) and no canberra-gtk-play");
                    return None;
                }
            },
        };
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        Some(cmd)
    }

    pub fn play(s: Sound) {
        if let Some(cmd) = cmd_for(s) {
            super::spawn_and_reap(cmd);
        }
    }

    /// Blocks until the sound finishes (capped at 3 s so a hung audio daemon cannot stall).
    pub fn play_blocking(s: Sound) {
        let Some(mut cmd) = cmd_for(s) else { return };
        let Ok(mut child) = cmd.spawn() else { return };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => break,
                Ok(None) if std::time::Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(25)),
            }
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn own_sound_files_written_once_and_swept() {
            assert_eq!(super::stale_pid("captare-shutter-123.wav"), Some(123));
            assert_eq!(super::stale_pid("captare-done-45-2.wav"), Some(45));
            for other in ["captare-done-x.wav", "captare-other-1.wav", "captare-done-1-x.wav", "captare-done-1.txt", "notes.wav"] {
                assert_eq!(super::stale_pid(other), None, "{other}");
            }
            let dir = tempfile::tempdir().unwrap();
            let first = super::write_new(dir.path(), "done", b"RIFF").unwrap();
            // The name is taken now: a second file gets its own name, never the first one.
            let second = super::write_new(dir.path(), "done", b"RIFF2").unwrap();
            assert_ne!(first, second);
            assert_eq!(std::fs::read(&first).unwrap(), b"RIFF");
            // A link planted under our name is not followed.
            let target = dir.path().join("target");
            std::fs::write(&target, b"keep").unwrap();
            let link = dir.path().join(format!("captare-shutter-{}.wav", std::process::id()));
            std::os::unix::fs::symlink(&target, &link).unwrap();
            let p = super::write_new(dir.path(), "shutter", b"RIFF").unwrap();
            assert_ne!(p, link);
            assert_eq!(std::fs::read(&target).unwrap(), b"keep");

            let gone = dir.path().join("captare-done-999999.wav");
            let running = dir.path().join("captare-done-1.wav");
            std::fs::write(&gone, b"x").unwrap();
            std::fs::write(&running, b"x").unwrap();
            super::sweep_stale(dir.path(), std::process::id(), &|pid| pid == 1);
            assert!(!gone.exists() && running.exists() && first.exists() && target.exists());
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::Sound;
    use std::path::Path;
    use std::process::{Command, Stdio};

    pub fn play_file(_: Sound, file: &Path) {
        let mut c = Command::new("/usr/bin/afplay");
        c.arg(std::path::absolute(file).unwrap_or_else(|_| file.to_path_buf())).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        super::spawn_and_reap(c);
    }

    fn cmd_for(s: Sound) -> Option<Command> {
        let screen_capture = "/System/Library/Components/CoreAudio.component/Contents/SharedSupport/SystemSounds/system/Screen Capture.aif";
        let file = match s {
            Sound::Shutter if Path::new(screen_capture).is_file() => screen_capture.to_string(),
            Sound::Shutter => "/System/Library/Sounds/Tink.aiff".into(),
            Sound::TaskCompleted => "/System/Library/Sounds/Glass.aiff".into(),
            Sound::Action => "/System/Library/Sounds/Purr.aiff".into(),
            Sound::Error => "/System/Library/Sounds/Basso.aiff".into(),
            Sound::RecordStart => "/System/Library/Sounds/Pop.aiff".into(),
            Sound::RecordStop => "/System/Library/Sounds/Bottle.aiff".into(),
        };
        if !Path::new(&file).is_file() || !Path::new("/usr/bin/afplay").is_file() {
            log::debug!("no {s:?} sound: {file} or afplay is missing");
            return None;
        }
        let mut c = Command::new("/usr/bin/afplay");
        c.arg(file).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        Some(c)
    }

    pub fn play(s: Sound) {
        if let Some(c) = cmd_for(s) {
            super::spawn_and_reap(c);
        }
    }

    /// Blocks until the sound finishes (capped at 3 s).
    pub fn play_blocking(s: Sound) {
        let Some(mut cmd) = cmd_for(s) else { return };
        let Ok(mut child) = cmd.spawn() else { return };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => break,
                Ok(None) if std::time::Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(25)),
            }
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::Sound;
    use windows::core::PCWSTR;
    use std::sync::{Condvar, Mutex};
    use std::time::{Duration, Instant};
    use windows::Win32::Media::Audio::{PlaySoundW, SND_ALIAS, SND_FILENAME, SND_FLAGS, SND_MEMORY, SND_NODEFAULT, SND_SYNC};

    /// One sound at a time, each to its end: an asynchronous PlaySound stops the sound
    /// already playing, which cut the shutter off with the "completed" sound a few
    /// milliseconds later. Each sound plays on a short-lived thread, in turn.
    ///
    /// The turn is the number of the sound playing, if any. A sound waits at most
    /// [`LONGEST`] for it: a PlaySound call that never returned (it happened with 0.1.26,
    /// with no error) used to keep every later sound waiting behind it, silently.
    static TURN: (Mutex<Turns>, Condvar) = (Mutex::new(Turns { next: 0, playing: None }), Condvar::new());
    /// When the last sound finished playing, used to tell whether the audio output is already awake.
    static LAST_SOUND_AT: Mutex<Option<Instant>> = Mutex::new(None);
    /// Recent-playback window during which an output device is assumed to still be awake.
    const AWAKE_WINDOW: Duration = Duration::from_secs(3);

    struct Turns {
        next: u64,
        playing: Option<u64>,
    }

    /// Far longer than any of the sounds (the shutter lasts 0.15 s, Windows' own ones a
    /// second or two).
    const LONGEST: Duration = Duration::from_secs(4);

    fn recently_played() -> bool {
        LAST_SOUND_AT.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|t| t.elapsed() < AWAKE_WINDOW)
    }

    fn note_played() {
        *LAST_SOUND_AT.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    }

    /// Play with `play` once the sound before has ended, or stop that one when it is
    /// stuck. Returns whether `play` said it played.
    fn in_turn(s: Sound, play: impl FnOnce() -> bool) -> bool {
        let (lock, ended) = &TURN;
        let turns = lock.lock().unwrap_or_else(|e| e.into_inner());
        let (mut turns, wait) = ended.wait_timeout_while(turns, LONGEST, |t| t.playing.is_some()).unwrap_or_else(|e| e.into_inner());
        if wait.timed_out() {
            log::warn!("the sound before {s:?} was still playing after {} s: stopped it", LONGEST.as_secs());
            // SAFETY: a null sound only stops the sound PlaySound is playing.
            let _ = unsafe { PlaySoundW(PCWSTR::null(), None, SND_FLAGS(0)) };
        }
        let mine = turns.next;
        turns.next += 1;
        turns.playing = Some(mine);
        drop(turns);
        let start = Instant::now();
        let played = play();
        let took = start.elapsed();
        if played {
            note_played();
        }
        if took > LONGEST {
            log::warn!("the {s:?} sound took {} s to play", took.as_secs());
        }
        let mut turns = lock.lock().unwrap_or_else(|e| e.into_inner());
        // A sound stopped for being stuck must not end the turn of the one after it.
        if turns.playing == Some(mine) {
            turns.playing = None;
            ended.notify_one();
        }
        played
    }

    /// Blocks until the sound has ended.
    pub fn play_file(s: Sound, file: &std::path::Path) {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = file.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the (synchronous) call.
        let played = in_turn(s, || unsafe { PlaySoundW(PCWSTR(wide.as_ptr()), None, SND_FILENAME | SND_SYNC | SND_NODEFAULT) }.as_bool());
        if !played {
            log::warn!("the {s:?} sound {} wasn't played: it isn't a WAV file Windows can play, or there is no sound output", file.display());
        }
    }

    /// The WAV of one of Captare's own sounds. Ask in the sound's turn, so that a sound it
    /// waited for counts as a recent one.
    fn captare_wav(s: Sound) -> &'static [u8] {
        match s {
            Sound::Shutter if recently_played() => super::own::shutter(),
            Sound::Shutter => {
                log::debug!("the shutter starts with silence: no sound has just ended");
                super::own::shutter_after_silence()
            }
            _ => super::own::done(),
        }
    }

    /// Play the shutter or the "completed" sound, Captare's own. Blocks until it has ended.
    fn play_captare(s: Sound) {
        let played = in_turn(s, || {
            let wav = captare_wav(s);
            // SAFETY: `wav` is a complete WAV file in static memory; SND_MEMORY reads it
            // in place for the (synchronous) call.
            unsafe { PlaySoundW(PCWSTR(wav.as_ptr().cast()), None, SND_MEMORY | SND_SYNC | SND_NODEFAULT) }.as_bool()
        });
        if !played {
            log::debug!("the {s:?} sound wasn't played: there is no sound output");
        }
    }

    pub fn play(s: Sound) {
        if matches!(s, Sound::Shutter | Sound::TaskCompleted) {
            let started = std::thread::Builder::new().name("captare-sound".into()).spawn(move || play_captare(s));
            if let Err(e) = started {
                log::debug!("the {s:?} sound wasn't played: {e}");
            }
            return;
        }
        let alias = match s {
            Sound::Shutter | Sound::TaskCompleted => unreachable!("Captare's own sounds"),
            Sound::Action => "SystemAsterisk",
            Sound::Error => "SystemHand",
            Sound::RecordStart => "DeviceConnect",
            Sound::RecordStop => "DeviceDisconnect",
        };
        let wide: Vec<u16> = alias.encode_utf16().chain(std::iter::once(0)).collect();
        let started = std::thread::Builder::new().name("captare-sound".into()).spawn(move || {
            // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the
            // (synchronous) call.
            let played = in_turn(s, || unsafe { PlaySoundW(PCWSTR(wide.as_ptr()), None, SND_ALIAS | SND_SYNC | SND_NODEFAULT) }.as_bool());
            if !played {
                log::debug!("the {s:?} sound wasn't played: the Windows sound {alias} isn't set, or there is no sound output");
            }
        });
        if let Err(e) = started {
            log::debug!("the {s:?} sound wasn't played: {e}");
        }
    }

    /// Blocks until the sound finishes (call from a background thread).
    pub fn play_blocking(s: Sound) {
        if matches!(s, Sound::Shutter | Sound::TaskCompleted) {
            return play_captare(s);
        }
        let alias = match s {
            Sound::Shutter | Sound::TaskCompleted => unreachable!("Captare's own sounds"),
            Sound::Action => "SystemAsterisk",
            Sound::Error => "SystemHand",
            Sound::RecordStart => "DeviceConnect",
            Sound::RecordStop => "DeviceDisconnect",
        };
        let wide: Vec<u16> = alias.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the (synchronous) call.
        let played = in_turn(s, || unsafe { PlaySoundW(PCWSTR(wide.as_ptr()), None, SND_ALIAS | SND_SYNC | SND_NODEFAULT) }.as_bool());
        if !played {
            log::debug!("the {s:?} sound wasn't played: the Windows sound {alias} isn't set, or there is no sound output");
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{captare_wav, in_turn, note_played, Sound};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        #[test]
        fn the_shutter_has_no_silence_just_after_a_sound() {
            note_played();
            assert_eq!(captare_wav(Sound::Shutter), super::super::own::shutter());
        }

        #[test]
        fn a_stuck_sound_does_not_hold_up_the_next() {
            let second_played = Arc::new(AtomicBool::new(false));
            let seen = second_played.clone();
            // A "sound" that only ends once the next one has played (at most 30 s).
            let stuck = std::thread::spawn(move || {
                in_turn(Sound::Shutter, || {
                    let start = Instant::now();
                    while !seen.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(30) {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    seen.load(Ordering::SeqCst)
                })
            });
            std::thread::sleep(Duration::from_millis(200));
            assert!(in_turn(Sound::TaskCompleted, || {
                second_played.store(true, Ordering::SeqCst);
                true
            }));
            assert!(stuck.join().unwrap(), "the next sound played while the stuck one still was");
            // The stuck sound ending late leaves the turn free for the one after.
            assert!(in_turn(Sound::Shutter, || true));
        }
    }
}

/// Captare's own sounds, made here rather than shipped as files: a triple-click shutter
/// and a soft two-note "done" chime, as distinct as ShareX's pair.
/// 16-bit mono PCM WAV at 44.1 kHz.
#[cfg_attr(target_os = "macos", allow(dead_code))]
mod own {
    use std::f32::consts::TAU;
    use std::sync::OnceLock;

    const RATE: u32 = 44_100;

    pub fn shutter() -> &'static [u8] {
        static WAV: OnceLock<Vec<u8>> = OnceLock::new();
        WAV.get_or_init(|| wav(&shutter_samples()))
    }

    /// The silence before the shutter when the output may be asleep: a headset waking up
    /// swallowed the first click.
    const SILENCE_MS: u32 = 120;

    /// The shutter after [`SILENCE_MS`] of silence.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn shutter_after_silence() -> &'static [u8] {
        static WAV: OnceLock<Vec<u8>> = OnceLock::new();
        WAV.get_or_init(|| {
            let mut samples = vec![0.0; (RATE * SILENCE_MS / 1000) as usize];
            samples.extend(shutter_samples());
            wav(&samples)
        })
    }

    pub fn done() -> &'static [u8] {
        static WAV: OnceLock<Vec<u8>> = OnceLock::new();
        WAV.get_or_init(|| wav(&done_samples()))
    }

    /// The shutter: a dry triple click.
    /// Band-passed noise only: a pitched tone under the clicks sounded wrong.
    pub(super) fn shutter_samples() -> Vec<f32> {
        let mut out = vec![0.0f32; (RATE as f32 * 0.15) as usize];
        let mut seed = 0x2545_f491_u32;
        // (start s, level, length s, decay s, bands: (centre Hz, Q, gain))
        type Click = (f32, f32, f32, f32, &'static [(f32, f32, f32)]);
        let clicks: [Click; 3] = [
            (0.0, 0.7, 0.03, 0.004, &[(2200.0, 1.6, 1.0)]),
            (0.03, 1.0, 0.04, 0.005, &[(2000.0, 1.5, 1.0), (4500.0, 1.2, 0.4)]),
            (0.09, 0.55, 0.03, 0.004, &[(2600.0, 1.6, 1.0)]),
        ];
        for (at, level, length, decay, bands) in clicks {
            let n = (RATE as f32 * length) as usize;
            let noise: Vec<f32> = (0..n)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    seed as f32 / u32::MAX as f32 * 2.0 - 1.0
                })
                .collect();
            let mut click = vec![0.0f32; n];
            for &(f0, q, gain) in bands {
                for (c, v) in click.iter_mut().zip(band_pass(&noise, f0, q)) {
                    *c += gain * v;
                }
            }
            let start = (at * RATE as f32) as usize;
            for (i, c) in click.into_iter().enumerate() {
                let t = i as f32 / RATE as f32;
                if let Some(o) = out.get_mut(start + i) {
                    *o += level * c * (t / 0.0004).min(1.0) * (-t / decay).exp();
                }
            }
        }
        normalize(&mut out, 0.7);
        out
    }

    /// A biquad band-pass filter (constant 0 dB peak gain).
    fn band_pass(x: &[f32], f0: f32, q: f32) -> Vec<f32> {
        let w = TAU * f0 / RATE as f32;
        let alpha = w.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        let (b0, b2, a1, a2) = (alpha / a0, -alpha / a0, -2.0 * w.cos() / a0, (1.0 - alpha) / a0);
        let (mut x1, mut x2, mut y1, mut y2) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
        x.iter()
            .map(|&v| {
                let y = b0 * v + b2 * x2 - a1 * y1 - a2 * y2;
                (x2, x1, y2, y1) = (x1, v, y1, y);
                y
            })
            .collect()
    }

    /// C6 then G6, overlapping, each with a soft start and a ringing fade.
    pub(super) fn done_samples() -> Vec<f32> {
        let n = (RATE as f32 * 0.45) as usize;
        let mut out = vec![0.0f32; n];
        for (at, freq) in [(0.0f32, 1046.5f32), (0.09, 1568.0)] {
            let start = (at * RATE as f32) as usize;
            for (i, o) in out.iter_mut().enumerate().skip(start) {
                let t = (i - start) as f32 / RATE as f32;
                let env = (t / 0.005).min(1.0) * (-t / 0.09).exp();
                *o += env * ((TAU * freq * t).sin() + 0.15 * (TAU * 2.0 * freq * t).sin());
            }
        }
        normalize(&mut out, 0.4);
        out
    }

    fn normalize(s: &mut [f32], peak: f32) {
        let max = s.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        if max > 0.0 {
            s.iter_mut().for_each(|v| *v *= peak / max);
        }
        // End on silence: no click when playback stops.
        let fade = s.len().min(RATE as usize / 200);
        let len = s.len();
        for (k, v) in s[len - fade..].iter_mut().enumerate() {
            *v *= 1.0 - (k + 1) as f32 / fade as f32;
        }
    }

    pub(super) fn wav(samples: &[f32]) -> Vec<u8> {
        let data = (samples.len() * 2) as u32;
        let mut w = Vec::with_capacity(44 + data as usize);
        w.extend_from_slice(b"RIFF");
        w.extend_from_slice(&(36 + data).to_le_bytes());
        w.extend_from_slice(b"WAVEfmt ");
        w.extend_from_slice(&16u32.to_le_bytes());
        w.extend_from_slice(&1u16.to_le_bytes()); // PCM
        w.extend_from_slice(&1u16.to_le_bytes()); // mono
        w.extend_from_slice(&RATE.to_le_bytes());
        w.extend_from_slice(&(RATE * 2).to_le_bytes());
        w.extend_from_slice(&2u16.to_le_bytes());
        w.extend_from_slice(&16u16.to_le_bytes());
        w.extend_from_slice(b"data");
        w.extend_from_slice(&data.to_le_bytes());
        for v in samples {
            w.extend_from_slice(&((v.clamp(-1.0, 1.0) * i16::MAX as f32) as i16).to_le_bytes());
        }
        w
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_two_sounds_are_short_distinct_wav_files() {
            for (wav, secs) in [(shutter(), 0.15), (done(), 0.45)] {
                assert_eq!(&wav[..4], b"RIFF");
                assert_eq!(&wav[8..16], b"WAVEfmt ");
                assert_eq!(u32::from_le_bytes(wav[4..8].try_into().unwrap()) as usize, wav.len() - 8);
                let data = u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize;
                assert_eq!(data, wav.len() - 44);
                assert_eq!(data / 2, (RATE as f32 * secs) as usize);
            }
            assert_ne!(shutter(), done());
            // To listen to them: CAPTARE_SOUND_DIR=<folder> cargo test -p captare-tools sound
            if let Some(dir) = std::env::var_os("CAPTARE_SOUND_DIR") {
                let dir = std::path::PathBuf::from(dir);
                std::fs::write(dir.join("captare-shutter.wav"), shutter()).unwrap();
                std::fs::write(dir.join("captare-done.wav"), done()).unwrap();
            }
        }

        #[test]
        fn they_neither_clip_nor_click_at_the_end() {
            for s in [shutter_samples(), done_samples()] {
                let peak = s.iter().fold(0.0f32, |m, v| m.max(v.abs()));
                assert!(peak > 0.3 && peak <= 0.71, "peak {peak}");
                assert!(s.last().unwrap().abs() < 1e-3);
            }
            // The shutter is mostly over after its second click; the chime rings on.
            let late = |s: &[f32]| s[s.len() * 3 / 4..].iter().fold(0.0f32, |m, v| m.max(v.abs()));
            assert!(late(&shutter_samples()) < 0.01);
            assert!(late(&done_samples()) > 0.01);
        }

        #[test]
        fn the_shutter_can_start_with_120_ms_of_silence() {
            let padded = shutter_after_silence();
            let silence = (RATE * 120 / 1000) as usize * 2;
            assert_eq!(padded.len(), shutter().len() + silence);
            assert_eq!(u32::from_le_bytes(padded[4..8].try_into().unwrap()) as usize, padded.len() - 8);
            assert_eq!(u32::from_le_bytes(padded[40..44].try_into().unwrap()) as usize, padded.len() - 44);
            assert!(padded[44..44 + silence].iter().all(|&b| b == 0));
            assert_eq!(&padded[44 + silence..], &shutter()[44..]);
        }
    }
}

#[cfg(unix)]
fn spawn_and_reap(mut cmd: std::process::Command) {
    if let Ok(mut child) = cmd.spawn().inspect_err(|e| log::debug!("a sound wasn't played: {} didn't start: {e}", cmd.get_program().to_string_lossy())) {
        let _ = std::thread::Builder::new().name("captare-sound".into()).spawn(move || {
            // Bound playback so a hung player never lingers.
            let start = std::time::Instant::now();
            loop {
                match child.try_wait() {
                    Ok(Some(st)) => {
                        if !st.success() {
                            log::debug!("a sound wasn't played: its player ended with {st}");
                        }
                        break;
                    }
                    Err(_) => break,
                    Ok(None) if start.elapsed() > std::time::Duration::from_secs(10) => {
                        log::debug!("a sound's player was ended after 10 s");
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                    Ok(None) => std::thread::sleep(std::time::Duration::from_millis(50)),
                }
            }
        });
    }
}

/// Play a sound without blocking.
pub fn play(s: Sound) {
    // In the log, so a sound that wasn't heard shows whether it was asked for.
    log::debug!("playing the {s:?} sound");
    imp::play(s);
}

/// Play a sound and wait for it to finish (call from a background thread).
/// Used for `RecordStart` so the chime never bleeds into the recorded audio.
pub fn play_blocking(s: Sound) {
    log::debug!("playing the {s:?} sound before recording");
    imp::play_blocking(s);
}
