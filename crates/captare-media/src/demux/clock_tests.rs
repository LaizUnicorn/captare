use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use super::{KNOWN, Known, odd, ps, ts};
use super::super::es::{Format, Frames};
use super::super::mpeg_video::MpegVideo;
use crate::filter::reftool::{RefFfmpeg, ffmpeg};

/// Joined recordings and DVD parts: every stamped piece is where FFmpeg has it.
#[test]
fn joined_recordings_have_ffmpegs_times() {
    let Some(ff) = ffmpeg() else { return };
    let h264 = ["-c:v", "libx264", "-g", "25"];
    let part = |name: &str, rate: &str, secs: &str, sound: &str, args: &[&str]| {
        let f = ff.path(name);
        let (v, a) = (format!("testsrc2=size=160x96:rate={rate}:duration={secs}"), format!("aevalsrc='0.4*sin(900*t*(1+t))|0.3*sin(2000*t)':s=48000:d={sound}"));
        ff.run(&[&["-v", "error", "-f", "lavfi", "-i", &v, "-f", "lavfi", "-i", &a, "-pix_fmt", "yuv420p"][..], args, &[&f]].concat());
        std::fs::read(&f).unwrap()
    };
    let mut sets: Vec<(&str, Vec<Vec<u8>>)> = Vec::new();
    for (ext, args) in [
        ("h264.ts", &[&h264[..], &["-bf", "2", "-c:a", "aac"]].concat()[..]),
        ("ntsc.ts", &[&h264[..], &["-bf", "0", "-c:a", "ac3"]].concat()),
        ("mpeg2.ts", &["-c:v", "mpeg2video", "-bf", "2", "-c:a", "mp2", "-f", "mpegts"]),
        ("dvd.vob", &["-c:v", "mpeg2video", "-bf", "2", "-b:v", "3M", "-c:a", "ac3"]),
        ("ps.mpg", &["-c:v", "mpeg2video", "-bf", "0", "-c:a", "mp2", "-f", "vob"]),
        ("one.mpg", &["-c:v", "mpeg1video", "-bf", "2", "-c:a", "mp2", "-f", "mpeg"]),
        ("h264.vob", &[&h264[..], &["-bf", "2", "-c:a", "ac3", "-f", "vob"]].concat()),
    ] {
        let rate = if ext == "ntsc.ts" { "30000/1001" } else { "25" };
        sets.push((ext, [("a", "3", "3"), ("b", "2", "2.3"), ("c", "3", "2.4"), ("late", "2", "2")].iter().map(|(n, v, a)| {
            let name = format!("{n}.{ext}");
            part(&name, rate, v, a, &[args, if *n == "late" { &["-output_ts_offset", "30"] } else { &[] }].concat())
        }).collect()));
    }
    for (ext, parts) in &sets {
        for order in [&[0, 1][..], &[2, 1], &[0, 1, 2], &[1, 1, 1, 1], &[0, 3], &[3, 0], &[2, 3, 0]] {
            let name = format!("{}-{ext}", order.iter().map(|i| i.to_string()).collect::<String>());
            let f = ff.path(&name);
            std::fs::write(&f, order.iter().flat_map(|i| parts[*i].clone()).collect::<Vec<u8>>()).unwrap();
            check(&ff, &f, &name);
        }
    }
}

fn check(ff: &RefFfmpeg, f: &str, name: &str) {
    // The packets' times as FFmpeg's decoders and copies get them: the earliest at 0.
    let out = ff.run_log(&["-v", "info", "-debug_ts", "-i", f, "-map", "0:v:0", "-map", "0:a:0", "-fps_mode", "passthrough", "-f", "null", "-"]);
    let mut theirs: [Vec<f64>; 2] = Default::default();
    for l in out.lines().filter(|l| l.contains("demuxer+ffmpeg ->")) {
        let get = |k: &str| l.split(&format!("{k}:")).nth(1).and_then(|v| v.split_whitespace().next()).map(String::from).unwrap();
        theirs[(get("type") == "audio") as usize].push(get("pkt_pts_time").parse().unwrap_or(f64::NAN));
    }
    let mut ours: [Vec<f64>; 2] = Default::default();
    let mut s = Frames::open(Path::new(f)).unwrap().unwrap();
    let length = s.duration;
    while let Some((_, t)) = s.next().unwrap() {
        ours[1].push(t);
    }
    if let Some(mut v) = MpegVideo::open(Path::new(f)).unwrap() {
        while let Some((_, t)) = v.next().unwrap() {
            ours[0].push(t.pts.map_or(f64::NAN, |t| v.secs_of(t)));
        }
    } else {
        let mut v = Frames::open_video(Path::new(f)).unwrap().unwrap();
        while let Some((_, t)) = v.next().unwrap() {
            ours[0].push(t);
        }
    }
    for (kind, (o, t)) in ours.iter().zip(&theirs).enumerate() {
        let what = format!("{name} {}", ["pictures", "sound"][kind]);
        if kind == 0 && name.ends_with("h264.vob") || kind == 1 && s.format == Format::Mpeg(2) && cfg!(not(windows)) {
            // (FFmpeg finds the pictures in between too, but no time for them. GStreamer gets
            // MP2 as the stream has it, several frames at once.)
            let mut t = t.iter();
            let lost = o.iter().position(|o| !t.any(|t| (t - o).abs() < 0.0005));
            assert!(o.len() > 20 && lost.is_none(), "{what}: {lost:?} of {o:?}\n{:?}", theirs[kind]);
        } else {
            assert_eq!(o.len(), t.len(), "{what}");
            for (i, (o, t)) in o.iter().zip(t).enumerate() {
                assert!(t.is_nan() || (o - t).abs() < 0.0005, "{what} {i}: {o} for {t}");
            }
        }
    }
    let last = ours.concat().into_iter().filter(|t| !t.is_nan()).fold(0.0, f64::max);
    assert!((length.unwrap() - last).abs() < 0.2, "{name}: {length:?} for {last}");
    // From anywhere in it, with the same times.
    for to in (0..).map(|i| 0.4 + i as f64 * 0.7).take_while(|t| *t < last - 0.3) {
        s.seek(to).unwrap();
        let Some((_, t)) = s.next().unwrap() else { break };
        // (FFmpeg itself leaves gaps and goes back a little at some seams.)
        let Some(first) = ours[1].iter().position(|o| *o >= to - 0.2 - 1e-6) else { continue };
        let at = ours[1].iter().position(|o| (o - t).abs() < 1e-6).unwrap_or(usize::MAX);
        assert!(at.abs_diff(first) < 30, "{name}: sound from {t} for {to}");
        let near = |t: f64| {
            let last = ours[0].iter().rposition(|o| *o <= to + 1e-6).unwrap();
            let at = ours[0].iter().position(|o| (o - t).abs() < 1e-6).unwrap_or(usize::MAX);
            assert!(t <= to + 1e-6 && at <= last && last - at < 60, "{name}: pictures from {t} for {to}");
        };
        if let Some(mut v) = MpegVideo::open(Path::new(f)).unwrap() {
            v.seek(to).unwrap();
            let (_, t) = v.next().unwrap().unwrap();
            if let Some(t) = t.pts {
                near(v.secs_of(t));
            }
        } else {
            let mut v = Frames::open_video(Path::new(f)).unwrap().unwrap();
            v.seek(to).unwrap();
            let (_, t) = v.next().unwrap().unwrap();
            near(t);
        }
    }
}

/// Large files are only looked through when places spread over them say so, or when the clock
/// turns out to jump while reading.
#[test]
fn only_files_that_start_again_are_looked_through() {
    let Some(ff) = ffmpeg() else { return };
    for (ext, args) in [("ts", &["-c:v", "libx264", "-bf", "2", "-c:a", "aac"][..]), ("vob", &["-c:v", "mpeg2video", "-bf", "2", "-c:a", "ac3"])] {
        let part = |name: &str, secs: &str, more: &[&str]| {
            let f = ff.path(&format!("{name}.{ext}"));
            let v = format!("testsrc2=size=320x192:rate=25:duration={secs}");
            ff.run(&[&["-v", "error", "-f", "lavfi", "-i", &v, "-f", "lavfi", "-i", "sine=duration=60", "-shortest", "-pix_fmt", "yuv420p", "-b:v", "2M"][..], args, more, &[&f]].concat());
            f
        };
        let (long, short, late) = (part("long", "20", &[]), part("short", "8", &[]), part("late", "8", &["-output_ts_offset", "300"]));
        let look = |f: &str| odd(&mut BufReader::new(File::open(f).unwrap()), std::fs::metadata(f).unwrap().len(), if ext == "ts" { ts } else { ps }).unwrap();
        assert!(!look(&long) && !look(&short) && !look(&late), "{ext}: one recording");
        for parts in [[&long, &short], [&short, &long], [&short, &late]] {
            let f = ff.path(&format!("both.{ext}"));
            std::fs::write(&f, parts.iter().flat_map(|p| std::fs::read(p).unwrap()).collect::<Vec<u8>>()).unwrap();
            assert!(look(&f), "{ext}: two recordings");
            // Not noticed at first.
            *KNOWN.lock().unwrap() = None;
            let len = std::fs::metadata(&f).unwrap().len();
            let time = std::fs::metadata(&f).unwrap().modified().ok();
            let times = |known: bool| {
                if known {
                    *KNOWN.lock().unwrap() = Some(Known { path: f.clone().into(), len, time, streams: [true; 2], whole: false, found: None });
                }
                let mut s = Frames::open(Path::new(&f)).unwrap().unwrap();
                let mut all = Vec::new();
                while let Some((_, t)) = s.next().unwrap() {
                    all.push(t);
                }
                all
            };
            let (seen, late) = (times(false), times(true));
            assert!(seen == late && seen.windows(2).all(|w| w[1] > w[0] - 0.1 && w[1] < w[0] + 1.0), "{ext}");
        }
    }
}
