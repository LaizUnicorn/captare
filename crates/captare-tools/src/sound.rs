//! Fire-and-forget notification sounds using the platform's own sounds.
//!
//! * Linux: freedesktop sound theme files (Ocean on Plasma, then freedesktop) played
//!   with `pw-play` / `paplay`, falling back to `canberra-gtk-play -i <event-id>`.
//! * macOS: `/usr/bin/afplay` with sounds from `/System/Library/Sounds`.
//! * Windows: `PlaySoundW` with system event aliases.
//!
//! Every failure is silent: a missing sound must never break a capture.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Sound {
    Shutter,
    TaskCompleted,
    Error,
    RecordStart,
    RecordStop,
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

    pub fn play(s: Sound) {
        let mut cmd = match (find_file(s), crate::proc::find_executable("pw-play").or_else(|| crate::proc::find_executable("paplay"))) {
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
                    return;
                }
            },
        };
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        super::spawn_and_reap(cmd);
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::Sound;
    use std::path::Path;
    use std::process::{Command, Stdio};

    pub fn play(s: Sound) {
        let screen_capture = "/System/Library/Components/CoreAudio.component/Contents/SharedSupport/SystemSounds/system/Screen Capture.aif";
        let file = match s {
            Sound::Shutter if Path::new(screen_capture).is_file() => screen_capture.to_string(),
            Sound::Shutter => "/System/Library/Sounds/Tink.aiff".into(),
            Sound::TaskCompleted => "/System/Library/Sounds/Glass.aiff".into(),
            Sound::Error => "/System/Library/Sounds/Basso.aiff".into(),
            Sound::RecordStart => "/System/Library/Sounds/Pop.aiff".into(),
            Sound::RecordStop => "/System/Library/Sounds/Bottle.aiff".into(),
        };
        if !Path::new(&file).is_file() || !Path::new("/usr/bin/afplay").is_file() {
            log::debug!("no {s:?} sound: {file} or afplay is missing");
            return;
        }
        let mut c = Command::new("/usr/bin/afplay");
        c.arg(file).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        super::spawn_and_reap(c);
    }
}

#[cfg(windows)]
mod imp {
    use super::Sound;
    use windows::core::PCWSTR;
    use windows::Win32::Media::Audio::{PlaySoundW, SND_ALIAS, SND_NODEFAULT, SND_SYNC};

    /// One sound at a time, each to its end: an asynchronous PlaySound stops the sound
    /// already playing, which cut the shutter off with the "completed" sound a few
    /// milliseconds later. Each sound plays on a short-lived thread, in turn.
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

    pub fn play(s: Sound) {
        let alias = match s {
            Sound::Shutter => "SystemNotification",
            Sound::TaskCompleted => "SystemAsterisk",
            Sound::Error => "SystemHand",
            Sound::RecordStart => "DeviceConnect",
            Sound::RecordStop => "DeviceDisconnect",
        };
        let wide: Vec<u16> = alias.encode_utf16().chain(std::iter::once(0)).collect();
        let started = std::thread::Builder::new().name("captare-sound".into()).spawn(move || {
            let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
            // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the
            // (synchronous) call.
            let played = unsafe { PlaySoundW(PCWSTR(wide.as_ptr()), None, SND_ALIAS | SND_SYNC | SND_NODEFAULT) };
            if !played.as_bool() {
                log::debug!("the {s:?} sound wasn't played: the Windows sound {alias} isn't set, or there is no sound output");
            }
        });
        if let Err(e) = started {
            log::debug!("the {s:?} sound wasn't played: {e}");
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
    imp::play(s);
}
