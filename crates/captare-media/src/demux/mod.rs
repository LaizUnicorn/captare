//! demux (filled in by the ports).
pub mod mp4;
mod ogg;
#[cfg(feature = "platform")]
pub(crate) use ogg::video_codec as ogg_video_codec;
pub mod ebml;
pub mod mkv;
pub mod any;
pub mod es;
pub mod cut;
#[cfg(feature = "worker")]
pub mod clips;
#[cfg(feature = "platform")]
pub mod shown;
#[cfg(feature = "platform")]
pub mod rate;
#[cfg(all(any(windows, target_os = "linux"), feature = "worker"))]
pub mod mpeg_video;
#[cfg(all(any(windows, target_os = "linux"), feature = "worker"))]
pub(crate) mod clock;
pub mod start;

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use super::{any::Demuxer, es};
    use crate::filter::reftool::ffmpeg;

    /// Files that once broke a reader (`fuzz/found`): the fuzz tests run them too, but not for
    /// every change.
    #[test]
    fn found_files_are_harmless() {
        let dir = tempfile::tempdir().unwrap();
        for target in ["demux", "streams", "pictures"] {
            let Ok(files) = std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/found").join(target)) else { continue };
            for f in files {
                read(&f.unwrap().path(), &dir.path().join("out.mp4"));
            }
        }
    }

    /// Everything that reads files, by itself or for a cut or a join.
    fn read(path: &Path, out: &Path) {
        let go = AtomicBool::new(false);
        let _ = crate::remux::can_copy(path);
        let _ = crate::remux::probe(path);
        let _ = crate::remux::playable(path);
        let _ = crate::remux::contents(path, true, &go);
        let _ = crate::remux::trim(path, out, 0.3, 1.1, &go);
        let _ = crate::remux::join(&[path.to_path_buf(), path.to_path_buf()], out, &go);
        if let Ok(mut d) = Demuxer::open_known(path) {
            for secs in [0.7, 0.0, 99.0] {
                let _ = d.seek(secs);
                for _ in 0..5 {
                    let _ = d.next();
                }
            }
            for i in 0..d.tracks().len() {
                let _ = crate::colour::container_colour(&d, i);
                let _ = crate::colour::container_tags(&d, i);
            }
        }
        let _ = super::start::start(path);
        let _ = es::video_start(path);
        let _ = es::sound_codec(path);
        let _ = es::Keys::default().before(path, 0.9);
        for f in [es::Frames::open(path), es::Frames::open_video(path)] {
            if let Ok(Some(mut f)) = f {
                while let Ok(Some(_)) = f.next() {}
                let _ = f.seek(0.8);
                let _ = f.next();
            }
        }
    }

    /// Damaged files of every container: errors at worst, no crash and no endless reading. Some
    /// of this runs in Captare itself, not in its helper. `CAPTARE_TEST_ROUNDS` runs more.
    #[test]
    fn damaged_files_are_harmless() {
        let Some(ff) = ffmpeg() else { return };
        let video = &["-c:v", "libx264", "-g", "12", "-c:a", "aac"][..];
        let mpeg = &["-c:v", "mpeg2video", "-g", "12", "-c:a", "mp2"][..];
        let files: [(&str, &[&str]); 20] = [
            ("a.mp4", video),
            ("b.mov", &["-c:v", "libx265", "-x265-params", "log-level=error", "-c:a", "pcm_s16le", "-movflags", "+faststart"]),
            ("c.mp4", &["-c:v", "libx264", "-c:a", "aac", "-movflags", "+frag_keyframe+empty_moov", "-g", "12"]),
            ("d.mkv", video),
            ("e.webm", &["-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8", "-c:a", "libopus", "-cluster_time_limit", "200"]),
            ("f.mkv", &["-c:v", "libx265", "-x265-params", "log-level=error", "-c:a", "ac3", "-cluster_time_limit", "100"]),
            ("g.ts", video),
            ("h.ts", &["-c:v", "libx265", "-x265-params", "log-level=error", "-c:a", "eac3"]),
            ("i.m2ts", mpeg),
            ("j.mpg", mpeg),
            ("k.vob", &["-c:v", "mpeg2video", "-g", "12", "-c:a", "ac3"]),
            ("l.flv", video),
            ("m.avi", &["-c:v", "mpeg4", "-vtag", "xvid", "-c:a", "libmp3lame"]),
            ("n.avi", &["-c:v", "libx264", "-bf", "0", "-c:a", "ac3"]),
            ("o.wmv", &["-c:v", "wmv2", "-c:a", "wmav2"]),
            ("p.mka", &["-vn", "-c:a", "flac"]),
            ("q.wav", &["-vn", "-c:a", "ac3"]),
            ("r.eac3", &["-vn", "-c:a", "eac3"]),
            ("s.mp3", &["-vn", "-c:a", "libmp3lame"]),
            ("t.aac", &["-vn", "-c:a", "aac"]),
        ];
        let mut seed = std::env::var("CAPTARE_TEST_SEED").ok().and_then(|v| v.parse().ok()).unwrap_or(0x1234_5678u64) | 1;
        let mut rand = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 16) as usize % n.max(1)
        };
        let rounds = std::env::var("CAPTARE_TEST_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(1) * 60;
        let good: Vec<(&str, Vec<u8>)> = files
            .iter()
            .map(|(name, codecs)| {
                let f = ff.path(name);
                ff.run(&[&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=96x64:rate=25:duration=1.5", "-f", "lavfi", "-i", "sine=duration=1.5:sample_rate=48000", "-pix_fmt", "yuv420p"][..], codecs, &[&f]].concat());
                (*name, std::fs::read(&f).unwrap())
            })
            .collect();
        // Recordings joined end to end, whose clock starts again.
        let twice = |of: &str| good.iter().find(|g| g.0 == of).map(|g| [&g.1[..], &g.1].concat()).unwrap();
        let joined = [("gg.ts", twice("g.ts")), ("jj.mpg", twice("j.mpg")), ("kk.vob", twice("k.vob"))];
        let good: Vec<(&str, Vec<u8>)> = good.into_iter().chain(joined).collect();
        let mut failed = Vec::new();
        for round in 0..rounds {
            for (name, good) in &good {
                let mut b = good.clone();
                for _ in 0..1 + rand(12) {
                    // The headers at the beginning and the end more often than chance has it.
                    let reach = b.len().min(2500);
                    let at = match rand(4) {
                        0 | 1 => rand(reach),
                        2 => b.len() - reach + rand(reach),
                        _ => rand(b.len()),
                    };
                    match rand(12) {
                        0 => b.truncate(at),
                        1 => drop(b.drain(at..(at + rand(300)).min(good.len()).min(b.len()).max(at))),
                        2 => {
                            let from = rand(b.len());
                            let piece = b[from..(from + rand(400)).min(b.len())].to_vec();
                            b.splice(at..at, piece);
                        }
                        3 | 4 => {
                            let (n, v) = (1 + rand(12), [0, 0xFF][rand(2)]);
                            b.iter_mut().skip(at).take(n).for_each(|x| *x = v);
                        }
                        5..8 => b.iter_mut().skip(at).take(1).for_each(|x| *x ^= 1 << rand(8)),
                        _ => {
                            let v = rand(256) as u8;
                            b.iter_mut().skip(at).take(1).for_each(|x| *x = v);
                        }
                    }
                    if b.is_empty() {
                        break;
                    }
                }
                let bad = PathBuf::from(ff.path(&format!("bad-{name}")));
                std::fs::write(&bad, &b).unwrap();
                let (done, finished) = std::sync::mpsc::channel();
                let (path, out) = (bad.clone(), PathBuf::from(ff.path(&format!("out-{name}"))));
                std::thread::spawn(move || {
                    read(&path, &out);
                    let _ = done.send(());
                });
                if finished.recv_timeout(Duration::from_secs(30)).is_err() {
                    let kept = std::env::temp_dir().join(format!("captare-damaged-{round}-{name}"));
                    let _ = std::fs::write(&kept, &b);
                    failed.push(format!("round {round}: a crash or endless reading, see {}", kept.display()));
                }
            }
        }
        assert!(failed.is_empty(), "{failed:#?}");
    }
}
