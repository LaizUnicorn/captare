//! Files of every kind, cut, joined to others and converted at random, against the reference
//! ffmpeg. Run by hand:
//!
//! `CAPTARE_RANDOM=<seed>:<cases> cargo test --release -p captare-media --features worker --lib -- --ignored random_files --no-capture`
//!
//! `CAPTARE_RANDOM=<seed>` alone runs the one case a run reported, and says more about it; its
//! files are copied to the folder `CAPTARE_RANDOM_KEEP`.
//! `CAPTARE_RANDOM_KIND=libx265,.vob` keeps to cases with one of those words, and
//! `CAPTARE_RANDOM_KNOWN=1` shows the known differences too.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::*;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ z >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ z >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ z >> 31
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn of<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())]
    }
    /// One time in `n`.
    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
    /// To the millisecond.
    fn secs(&mut self, from: f64, to: f64) -> f64 {
        let (a, b) = ((from * 1000.0) as usize, (to * 1000.0) as usize);
        (a + self.below(b - a + 1)) as f64 / 1000.0
    }
}

/// The source's pictures are 160x96 here.
const SIZE: (usize, usize) = (160, 96);

struct Made {
    /// What was done, as command lines.
    how: Vec<String>,
    /// All pictures of the source and its sound (48 kHz, mono).
    pictures: Vec<u8>,
    sound: Vec<f32>,
    rate: f64,
    file: String,
    /// What it was cut from.
    first: String,
    preset: Preset,
    from: Option<f64>,
    to: Option<f64>,
    play: f64,
}

/// `None` when FFmpeg itself can't make the file.
fn make(ff: &RefFfmpeg, seed: u64) -> Option<Made> {
    let mut r = Rng(seed);
    let (codec, ends): (&str, &[&str]) = r.of(&[
        ("h264", &["mkv", "mp4", "mov", "ts", "vob", "mpg", "avi", "flv"][..]),
        ("h264", &["mkv", "mp4", "mov", "ts"]),
        ("hevc", &["mkv", "mp4", "mov", "ts"]),
        ("hevc", &["mkv", "mp4"]),
        ("hevc10", &["mkv", "mp4", "ts"]),
        ("mpeg2", &["mkv", "ts", "vob", "mpg", "avi"]),
        ("mpeg2", &["vob", "mpg"]),
        ("mpeg1", &["mkv", "mpg", "avi"]),
        ("mpeg4", &["avi", "mkv", "mp4", "ts", "vob", "mov"]),
        ("vp8", &["webm", "mkv"]),
        ("vp9", &["webm", "mkv", "mp4"]),
        ("av1", &["mp4", "mkv", "webm"]),
    ]);
    let end = r.of(ends);
    let sounds: &[&str] = match end {
        "mp4" => &["aac", "aac", "mp3", "ac3", "opus", ""],
        "mov" => &["aac", "pcm", "mp3", ""],
        "mkv" => &["aac", "opus", "vorbis", "flac", "mp3", "ac3", "pcm", "mp2", ""],
        "webm" => &["opus", "vorbis", ""],
        "ts" => &["aac", "ac3", "mp2", "mp3", ""],
        "vob" | "mpg" => &["mp2", "ac3", ""],
        "avi" => &["mp3", "ac3", "pcm", "mp2", ""],
        _ => &["aac", "mp3", ""],
    };
    let audio = r.of(sounds);
    let rates: &[&str] = if codec.starts_with("mpeg") { &["24000/1001", "24", "25", "30000/1001", "30", "50"] } else { &["24000/1001", "24", "25", "30000/1001", "30", "50", "60", "15"] };
    let rate = r.of(rates);
    let secs = r.of(&["3", "4", "6"]);
    let gap = r.of(&["6", "12", "15", "24", "30", "60", "250"]);
    let back = r.of(&["0", "1", "2", "3", "4"]);
    let open = !r.one_in(3);
    let mut how = Vec::new();
    let mut file = encode(ff, &Source { codec, rate, secs, gap, back, open, audio, end }, &mut how)?;
    let first = file.clone();
    let mut left: f64 = secs.parse::<f64>().unwrap();
    for n in 1..=r.of(&[0usize, 1, 1, 1, 2, 2, 3]) {
        if left < 1.5 {
            break;
        }
        let to = if r.one_in(3) { r.of(ends) } else { end };
        let out = ff.path(&format!("{n}.{to}"));
        let from = r.secs(0.0, left - 1.2);
        let kept = if r.one_in(4) { r.secs(1.1, left - from) } else { 0.0 };
        // Captare's own cut, now and then.
        if r.one_in(5) && matches!(to, "mp4" | "mkv" | "mov" | "webm") {
            let until = if kept > 0.0 { from + kept } else { left };
            how.push(format!("trim {} {from} {until} {n}.{to}", Path::new(&file).file_name()?.to_string_lossy()));
            if crate::remux::trim(Path::new(&file), Path::new(&out), from, until, &AtomicBool::new(false)).is_err() {
                return None;
            }
        } else {
            cut(ff, &file, &out, from, kept, &mut how)?;
        }
        left = if kept > 0.0 { kept } else { left - from };
        file = out;
    }
    let preset = r.of(&[Preset::Mp4H264, Preset::Mp4H264, Preset::Mp4H264, Preset::Mp4H264, Preset::WebmVp9, Preset::Gif, Preset::Wav]);
    let from = r.one_in(3).then(|| r.secs(0.05, left - 0.5));
    let to = r.one_in(4).then(|| r.secs(from.unwrap_or(0.0) + 0.3, left));
    let play = if r.one_in(3) { 0.0 } else { r.secs(0.05, left - 0.5) };
    Some(Made { how, pictures: gray(ff, &first), sound: heard(ff, &first).0, rate: number(rate), file, first, preset, from, to, play })
}

fn number(rate: &str) -> f64 {
    rate.split_once('/').map_or_else(|| rate.parse::<f64>().unwrap(), |(a, b)| a.parse::<f64>().unwrap() / b.parse::<f64>().unwrap())
}

/// What a file is made of. `gap`: from key frame to key frame; `back`: B-pictures in a row.
struct Source<'a> {
    codec: &'a str,
    rate: &'a str,
    secs: &'a str,
    gap: &'a str,
    back: &'a str,
    open: bool,
    audio: &'a str,
    end: &'a str,
}

/// Runs FFmpeg, and notes the command.
fn run(ff: &RefFfmpeg, a: &[&str], how: &mut Vec<String>) -> Option<()> {
    how.push(format!("ffmpeg {}", a.iter().map(|s| if s.contains(['\'', ' ', '(']) { format!("\"{s}\"") } else { s.replace(&ff.path(""), "") }).collect::<Vec<_>>().join(" ")));
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ff.run(a))).ok().map(|_| ())
}

fn encode(ff: &RefFfmpeg, s: &Source, how: &mut Vec<String>) -> Option<String> {
    let Source { codec, rate, secs, gap, back, open, audio, end } = *s;
    let source = ["-v", "error", "-f", "lavfi", "-i", &format!("testsrc2=size={}x{}:rate={rate}:duration={secs},noise=alls=3:allf=t", SIZE.0, SIZE.1), "-f", "lavfi", "-i", &format!("aevalsrc='0.3*sin(4100*t*(1+t))':s=48000:d={secs}")].map(str::to_string);
    // (With the least gap the same as the most, x265 hardly leaves a group open.)
    let x265 = format!("log-level=error:keyint={gap}:{}:bframes={back}", if open { "open-gop=1".into() } else { format!("min-keyint={gap}:open-gop=0") });
    let x264 = format!("open-gop={}{}{}", open as u8, if crate::decode::by_openh264() { ":partitions=none" } else { "" }, crate::x264_banner::asm(SIZE.0 as u32).map_or(String::new(), |a| format!(":asm={a}")));
    // (Thread counts as fixed numbers: the encoders' files depend on them, and by default on how
    // many cores the computer has. These give what a 12-core one does by default.)
    let mut args: Vec<&str> = match codec {
        "h264" => vec!["-c:v", "libx264", "-threads", "3", "-preset", "veryfast", "-bf", back, "-g", gap, "-x264-params", &x264, "-pix_fmt", "yuv420p"],
        "hevc" => vec!["-c:v", "libx265", "-threads", "4", "-preset", "veryfast", "-x265-params", &x265, "-pix_fmt", "yuv420p"],
        "hevc10" => vec!["-c:v", "libx265", "-threads", "4", "-preset", "veryfast", "-x265-params", &x265, "-pix_fmt", "yuv420p10le"],
        "mpeg2" => vec!["-c:v", "mpeg2video", "-threads", "16", "-b:v", "1500k", "-bf", back, "-g", gap],
        "mpeg1" => vec!["-c:v", "mpeg1video", "-threads", "16", "-b:v", "1500k", "-bf", back, "-g", gap],
        "mpeg4" => vec!["-c:v", "mpeg4", "-threads", "16", "-b:v", "1500k", "-bf", back, "-g", gap],
        "vp8" => vec!["-c:v", "libvpx", "-deadline", "realtime", "-cpu-used", "8", "-b:v", "800k", "-g", gap],
        "vp9" => vec!["-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8", "-b:v", "800k", "-g", gap],
        _ => vec!["-c:v", "libaom-av1", "-cpu-used", "8", "-crf", "35", "-g", gap],
    };
    if end == "mp4" && codec.starts_with("hevc") {
        args.extend(["-tag:v", "hvc1"]);
    }
    args.extend(match audio {
        "aac" => &["-c:a", "aac"][..],
        "mp3" => &["-c:a", "libmp3lame"],
        "ac3" => &["-c:a", "ac3"],
        "opus" => &["-c:a", "libopus"],
        "vorbis" => &["-c:a", "libvorbis"],
        "flac" => &["-c:a", "flac"],
        "pcm" => &["-c:a", "pcm_s16le"],
        "mp2" => &["-c:a", "mp2"],
        _ => &["-an"],
    });
    let file = ff.path(&format!("0.{end}"));
    run(ff, &[&source.iter().map(String::as_str).collect::<Vec<_>>()[..], &args, &[&file]].concat(), how)?;
    Some(file)
}

/// `kept`: how many seconds, 0 for all.
fn cut(ff: &RefFfmpeg, file: &str, out: &str, from: f64, kept: f64, how: &mut Vec<String>) -> Option<()> {
    let (from, kept) = (from.to_string(), kept.to_string());
    let mut a = vec!["-v", "error", "-ss", &from, "-i", file];
    if kept != "0" {
        a.extend(["-t", &kept]);
    }
    a.extend(["-map", "0", "-c", "copy", out]);
    run(ff, &a, how)
}

/// The pictures as small gray ones.
fn gray(ff: &RefFfmpeg, f: &str) -> Vec<u8> {
    ff.run(&["-v", "fatal", "-i", f, "-map", "0:v:0", "-fps_mode", "passthrough", "-vf", &format!("scale={}:{}:flags=area,format=gray", SIZE.0 / 2, SIZE.1 / 2), "-f", "rawvideo", "-"])
}

/// The sound, by the file's own times, with silence where the file has a hole, and when it starts.
fn heard(ff: &RefFfmpeg, f: &str) -> (Vec<f32>, Option<f64>) {
    let Ok(out) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ff.run(&["-v", "fatal", "-i", f, "-map", "0:a:0", "-ac", "1", "-ar", "48000", "-f", "f32le", "-"]))) else { return (Vec::new(), None) };
    let out: Vec<f32> = out.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
    let text = String::from_utf8(ff.run(&["-v", "fatal", "-copyts", "-i", f, "-map", "0:a:0", "-ac", "1", "-ar", "48000", "-c:a", "pcm_f32le", "-f", "framecrc", "-"])).unwrap();
    let (mut all, mut at, mut start) = (Vec::with_capacity(out.len()), 0, None);
    for l in text.lines().filter(|l| !l.starts_with('#')) {
        let mut n = l.split(',').skip(2).map(|n| n.trim().parse::<i64>().unwrap());
        let (pts, samples) = (n.next().unwrap(), n.next().unwrap() as usize);
        let hole = pts - *start.get_or_insert(pts) - all.len() as i64;
        if (240..480_000).contains(&hole) {
            all.resize(all.len() + hole as usize, 0.0);
        }
        // (FFmpeg stamps a frame of an .mpg's sound late now and then, and the next ones go back.)
        let back = if hole <= -240 { (-hole as usize).min(all.len()) } else { 0 };
        let part = &out[at.min(out.len())..(at + samples).min(out.len())];
        let over = back.min(part.len());
        let from = all.len() - back;
        all[from..from + over].copy_from_slice(&part[..over]);
        all.extend_from_slice(&part[over..]);
        at += samples;
    }
    (all, start.map(|s| s as f64 / 48000.0))
}

/// What a converted file shows and plays.
struct Seen {
    times: Vec<f64>,
    gray: Vec<u8>,
    sound: Vec<f32>,
    start: Option<f64>,
}

const SMALL: usize = SIZE.0 / 2 * (SIZE.1 / 2);

impl Seen {
    fn of(ff: &RefFfmpeg, f: &str, preset: Preset) -> Seen {
        let (mut times, mut pictures) = (Vec::new(), Vec::new());
        if preset.video() {
            // (FFmpeg may have written the sound alone.)
            let text = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ff.run(&["-v", "fatal", "-copyts", "-i", f, "-map", "0:v:0", "-fps_mode", "passthrough", "-c:v", "rawvideo", "-f", "framecrc", "-"])));
            let Ok(text) = text.map(|t| String::from_utf8(t).unwrap()) else {
                let (sound, start) = heard(ff, f);
                return Seen { times, gray: pictures, sound, start };
            };
            let base = text.lines().find_map(|l| l.strip_prefix("#tb 0: ")).and_then(|t| t.split_once('/')).map_or(1.0, |(a, b)| a.parse::<f64>().unwrap() / b.parse::<f64>().unwrap());
            times = text.lines().filter(|l| !l.starts_with('#')).map(|l| l.split(',').nth(2).unwrap().trim().parse::<f64>().unwrap() * base).collect();
            times.sort_by(f64::total_cmp);
            pictures = gray(ff, f);
        }
        let (sound, start) = if preset == Preset::Gif { (Vec::new(), None) } else { heard(ff, f) };
        Seen { times, gray: pictures, sound, start }
    }

    fn picture(&self, i: usize) -> &[u8] {
        self.gray.get(i * SMALL..(i + 1) * SMALL).unwrap_or_default()
    }

    /// Which of the source's pictures the `i`th is, and how far from it.
    fn which(&self, i: usize, source: &[u8]) -> (usize, f64) {
        let p = self.picture(i);
        source.as_chunks::<SMALL>().0.iter().map(|q| apart(p, q)).enumerate().min_by(|a, b| a.1.total_cmp(&b.1)).unwrap_or((0, 255.0))
    }

    /// The source's second that is heard at `at`, looked for around `near`.
    fn plays(&self, at: f64, near: f64, source: &[f32]) -> Option<f64> {
        let a = ((at - self.start?) * 48000.0) as usize;
        let piece = self.sound.get(a..a + 2048)?;
        let from = ((near - 0.4) * 48000.0).max(0.0) as usize;
        let to = (((near + 0.4) * 48000.0).max(0.0) as usize).min(source.len().saturating_sub(piece.len()));
        let fit = |o: usize| piece.iter().zip(&source[o..]).map(|(a, b)| a * b).sum::<f32>() / source[o..o + piece.len()].iter().map(|b| b * b).sum::<f32>().sqrt().max(1e-3);
        let best = (from..to).max_by(|a, b| fit(*a).total_cmp(&fit(*b)))?;
        Some(best as f64 / 48000.0)
    }

    /// How much later the sound is than the pictures, in ms, half way through.
    fn late(&self, m: &Made) -> Option<f64> {
        let i = self.times.len() / 2;
        let t = *self.times.get(i)?;
        let shown = self.which(i, &m.pictures).0 as f64 / m.rate;
        Some((shown - self.plays(t, shown, &m.sound)?) * 1000.0)
    }

    /// Whether the sound is the source's from its beginning on, with nothing left out.
    fn unbroken(&self, m: &Made) -> bool {
        let Some(start) = self.start else { return false };
        let i = self.times.len() / 2;
        let Some(t) = self.times.get(i) else { return false };
        // (The first packets of some codecs fade in.)
        let shown = self.which(i, &m.pictures).0 as f64 / m.rate - t;
        match (self.plays(*t, shown + t, &m.sound), self.plays(start + 0.03, shown + start + 0.03, &m.sound)) {
            (Some(a), Some(b)) => (a - t - (b - start - 0.03)).abs() < 0.002,
            _ => false,
        }
    }

    /// Between the pictures shown soonest and latest against the source's even row, in seconds,
    /// where they are in the middle, and how many different ones there are. `None` when one is
    /// none of the source's.
    fn row(&self, m: &Made) -> Option<(f64, f64, usize)> {
        let which: Vec<(usize, f64)> = (0..self.times.len()).map(|i| self.which(i, &m.pictures)).collect();
        if which.is_empty() || which.iter().any(|w| w.1 > 14.0) {
            return None;
        }
        let mut off: Vec<f64> = which.iter().zip(&self.times).map(|(w, t)| t - w.0 as f64 / m.rate).collect();
        off.sort_by(f64::total_cmp);
        let mut all: Vec<usize> = which.iter().map(|w| w.0).collect();
        all.dedup();
        Some((off[off.len() - 1] - off[0], off[off.len() / 2], all.len()))
    }

    fn text(&self, m: &Made) -> String {
        let which: Vec<String> = (0..self.times.len()).filter(|i| *i < 4 || i + 2 >= self.times.len()).map(|i| { let w = self.which(i, &m.pictures); format!("#{}{}@{:.3}", w.0, if w.1 > 14.0 { format!("(off {:.0})", w.1) } else { String::new() }, self.times[i]) }).collect();
        format!("{} pictures [{}], {:.3} s of sound from {}, late {}", self.times.len(), which.join(" "), self.sound.len() as f64 / 48000.0, self.start.map_or("-".into(), |s| format!("{s:.4}")), self.late(m).map_or("-".into(), |l| format!("{l:.1} ms")))
    }
}

fn apart(a: &[u8], b: &[u8]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 255.0;
    }
    a.iter().zip(b).map(|(a, b)| a.abs_diff(*b) as u32).sum::<u32>() as f64 / a.len() as f64
}

/// What differs, `None` when nothing does.
fn differ(want: &Seen, got: &Seen) -> Option<String> {
    let mut all = Vec::new();
    if want.times.len() != got.times.len() {
        all.push("count".to_string());
    } else if let Some(i) = (0..want.times.len()).find(|i| (want.times[*i] - got.times[*i]).abs() > 0.0021) {
        all.push(format!("time {i}"));
    } else if let Some(i) = (0..want.times.len()).find(|i| apart(want.picture(*i), got.picture(*i)) > 8.0) {
        all.push(format!("picture {i}"));
    }
    match (want.start, got.start) {
        (Some(a), Some(b)) if (a - b).abs() > 0.004 => all.push("sound start".into()),
        (None, Some(_)) | (Some(_), None) => all.push("sound".into()),
        _ => {}
    }
    if want.start.is_some() && got.start.is_some() && (want.sound.len() as f64 - got.sound.len() as f64).abs() > 48.0 * 30.0 {
        all.push("sound length".into());
    }
    (!all.is_empty()).then(|| all.join(", "))
}

/// What is known of a difference, where Captare means to differ.
fn meant(ff: &RefFfmpeg, m: &Made, what: &str, want: Option<&Seen>, got: Option<&Seen>) -> Option<&'static str> {
    // H.264 in an MPEG stream whose first pictures, after a cut, have no stamp but a decoding time
    // from before it: FFmpeg shows them from there, at the start, and then jumps to the stream's
    // stamps; Captare shows them by the stamps, the same pictures as far apart as in the source.
    if let (Some(w), Some(g)) = (want, got)
        && early_unstamped(m, w, g)
        && what.split(", ").all(|x| x.starts_with("time ") || x == "sound start" || x == "sound length")
    {
        return Some("H.264 in an MPEG stream, first pictures unstamped: FFmpeg shows them from the start, Captare by the stamps");
    }
    // FLAC in an AVI on a clock of bytes: FFmpeg's times count three bytes as a sample, and its
    // seek lands that much off; Captare's go by the blocks, and it plays from the place asked for
    // to the end (all FFmpeg decodes of the file, less what is before the place).
    if let (Some(w), Some(g), Some(from)) = (want, got, m.from)
        && m.to.is_none() && flac_by_bytes(&m.file) && what.split(", ").all(|w| w == "sound length" || w == "sound start")
        && w.start.zip(g.start).is_some_and(|(a, b)| (a - b).abs() < 0.001)
        && let Some(all) = ff_sound_secs(ff, &m.file)
        && (g.sound.len() as f64 / 48000.0 - (all - from)).abs() < 0.03
    {
        return Some("AVI: FLAC on a clock of bytes: FFmpeg's seek goes by bytes, Captare's by the blocks");
    }
    if what.starts_with("fails: no pictures in the chosen part") && want?.times.is_empty() {
        return Some("no key frame: FFmpeg writes only the sound");
    }
    // FFmpeg shows those without a stamp as soon as the file begins. (`got` is then the whole file.)
    if what.starts_with("fails: no pictures in the chosen part") && streamed(&m.file) {
        let all = &got?.times;
        return (!all.is_empty() && !all.iter().any(|t| *t >= m.from.unwrap_or(0.0) && m.to.is_none_or(|to| *t < to))).then_some("FFmpeg shows pictures without a stamp too early");
    }
    let (want, got) = (want?, got?);
    // FFmpeg's seek passed over all pictures, or its file could not be read again.
    if want.times.is_empty() && !got.times.is_empty() && got.row(m).is_some_and(|b| b.0 <= 1.5 / m.rate + 0.011) {
        return Some("FFmpeg loses all pictures");
    }
    // How much later the sound is in the first file. (FFmpeg shows an AVI's B-pictures late, and
    // can't tell.)
    let first = || if m.first.ends_with(".avi") || m.first == m.file { Some(0.0) } else { Seen::of(ff, &m.first, Preset::Mp4H264).late(m) };
    let only = |all: &[&str]| what.split(", ").all(|w| all.contains(&w));
    // Pictures stamped with the same time (H.264 of an MPEG stream, copied on through MOV and
    // Matroska): FFmpeg keeps one of each such pair, Captare both; every time of FFmpeg's is one
    // of Captare's.
    // MPEG-1 and MPEG-2 in an MPEG stream are timed by the rate their sequence header says, which
    // is the rate they were made at; FFmpeg guesses one from the stamps, which a copy through an
    // AVI rounded (23.917 for 23.976), and its times wander from the source's by up to half a
    // picture. The same pictures. (The sound may also be cut within a frame, as below: more of it,
    // to the same end.)
    let sound_more = || {
        let (Some(a), Some(b)) = (want.start, got.start) else { return false };
        let (x, y) = (want.sound.len() as f64 / 48000.0, got.sound.len() as f64 / 48000.0);
        b <= a + 0.001 && a - b < 0.25 && (a + x - b - y).abs() < 0.055
    };
    if streamed(&m.file) && (m.how[0].contains("-c:v mpeg2video") || m.how[0].contains("-c:v mpeg1video")) && m.how.len() > 1
        && what.split(", ").all(|w| w.starts_with("time ") || (w == "sound start" || w == "sound length") && sound_more()) && what.split(", ").any(|w| w.starts_with("time "))
        && want.times.len() == got.times.len() && !got.times.is_empty()
        && got.times.iter().all(|t| { let k = (t - got.times[0]) * m.rate; (k - k.round()).abs() * 1000.0 / m.rate < 1.0 })
        && want.times.iter().zip(&got.times).all(|(a, b)| (a - b).abs() <= 0.5 / m.rate)
        && let (Some(a), Some(b)) = (want.row(m), got.row(m)) && a.2 == b.2
        && let (Some(x), Some(y), Some(f)) = (want.late(m), got.late(m), first()) && (y - f).abs() <= (x - f).abs() + 500.0 / m.rate {
        return Some("MPEG-1/2: the rate its header says; FFmpeg's guess from the stamps wanders");
    }
    // (Or stamped a tick apart, which the output's clock can't tell apart either: one of each
    // pair goes elsewhere, a few pictures away, and FFmpeg's elsewhere than Captare's.)
    // The sound may also end a frame early for FFmpeg, which loses one of those stamped twice
    // before the start, where Captare's reaches the end asked for.
    let sound_to_end = || {
        let (Some(to), Some(a), Some(b)) = (m.to, want.start, got.start) else { return false };
        let (x, y) = (want.sound.len() as f64 / 48000.0, got.sound.len() as f64 / 48000.0);
        (a - b).abs() < 0.001 && (b + y - (to - m.from.unwrap_or(0.0))).abs() < 0.002 && y > x && y - x <= 0.033
    };
    if what.split(", ").all(|w| w == "count" || w.starts_with("time ") || w == "sound length" && sound_to_end())
        && what.split(", ").any(|w| w == "count" || w.starts_with("time ")) && !(m.how[0].contains("libx264") && streamed(&m.file) && some_unstamped(&m.file)) && same_stamps(&m.file) {
        let more = got.times.len() > want.times.len() && got.times.len() <= want.times.len() + 3 && want.times.iter().all(|t| got.times.iter().any(|u| (t - u).abs() < 0.002));
        let moved = got.times.len() == want.times.len() && {
            // (A GIF counts in hundredths.)
            let near = if m.preset == Preset::Gif { 0.0101 } else { 0.002 };
            let off: Vec<f64> = want.times.iter().zip(&got.times).map(|(a, b)| (a - b).abs()).filter(|d| *d >= near).collect();
            off.len() <= 3 && off.iter().all(|d| *d <= 4.0 / m.rate + 0.003)
        };
        if more || moved {
            return Some("pictures stamped alike: FFmpeg keeps one of each, Captare both or the other");
        }
    }
    // Broken frames where the sound was cut: how many of them are kept moves its start by some, and
    // Sound frames copied into an MP4 or MOV with their stamps squeezed together before the
    // place the edit list starts at (a frame one tick long): Captare starts where the stamps
    // say, as every picture and the frames after the squeeze are, FFmpeg counts the samples from
    // the first and is that much early. The same sound otherwise.
    if only(&["sound start", "sound length"]) && let Some(squeezed) = squeezed_sound(&m.file) && let (Some(a), Some(b)) = (want.start, got.start) && (a - b).abs() < 0.001 {
        let cut = want.sound.len().checked_sub(got.sound.len()).filter(|n| n.abs_diff(squeezed) <= 2);
        if let Some(n) = cut && got.sound.iter().zip(&want.sound[n..]).all(|(x, y)| (x - y).abs() < 0.02) {
            return Some("sound stamped over itself before the edit: Captare goes by the stamps, FFmpeg counts samples");
        }
    }
    // without pictures nothing tells which is nearer. (Cut twice, ten MP2 frames may be broken.)
    // (Also in a file copied out of such a stream, with the torn frame in it, where the sound is
    // as far from the pictures for both, or there are none.)
    let torn = || !streamed(&m.file) && m.how.len() > 2 && m.how[1..m.how.len() - 1].iter().any(|h| streamed(h)) && want.late(m).zip(got.late(m)).map_or(want.times.is_empty() && got.times.is_empty(), |(x, y)| (x - y).abs() < 1.0);
    if only(&["sound start", "sound length"]) && (streamed(&m.file) || m.file.ends_with(".avi") || torn()) && m.how.len() > 1 && let (Some(a), Some(b)) = (want.start, got.start) && b <= a + 0.001 && a - b < 0.25 {
        let (x, y) = (want.sound.len() as f64 / 48000.0, got.sound.len() as f64 / 48000.0);
        if (a + x - b - y).abs() < 0.055 || (m.preset == Preset::Wav && y > x) {
            return Some("sound cut within a frame: more of it");
        }
    }
    // The sound's place against the pictures, compared with the file everything was cut from.
    if only(&["sound start", "sound length"]) && m.preset.video() && let (Some(first), Some(a), Some(b)) = (first(), want.late(m), got.late(m)) {
        let (a, b) = (a - first, b - first);
        // (In a .vob cut twice the stamps themselves are off; FFmpeg is then a frame off them.)
        let much = if streamed(&m.file) && got.sound.len() > want.sound.len() { f64::max(a.abs() + 1.5, 24.5) } else { a.abs() + 1.5 };
        if got.unbroken(m) && b.abs() <= much {
            return Some(if streamed(&m.file) { "sound cut within a frame: nearer to the source's place, or with more of it" } else { "sound cut within a frame: nearer to the source's place" });
        }
    }
    // FFmpeg guessed another rate from an AVI's uneven times (23.976 for 24), and rounds to it.
    if m.file.ends_with(".avi") && what.starts_with("time ") && want.times.len() == got.times.len() && want.times.iter().zip(&got.times).all(|(a, b)| (a - b).abs() < 0.002 + b * 0.0011)
        && (!what.contains("sound") || want.late(m).zip(got.late(m)).is_some_and(|(a, b)| b.abs() <= a.abs())) {
        return Some("AVI: another rate guessed");
    }
    // (A GIF counts in hundredths, which FFmpeg's lateness shifts.)
    if m.preset == Preset::Gif && m.file.ends_with(".avi") && what.starts_with("time ") && !what.contains(", ") && want.times.len() == got.times.len() && want.times.iter().zip(&got.times).all(|(a, b)| (a - b).abs() < 0.0101) {
        return Some("AVI: pictures not shown late");
    }
    // (Without sound: FFmpeg shows the first picture until its decoder gives the next, then all
    // the others that much late, up to its whole delay; Captare's are as far apart as in the
    // source, but for the last, which both may show in place of one left out.)
    if m.file.ends_with(".avi") && what.starts_with("time ") && !what.contains(", ") && want.sound.is_empty() && got.sound.is_empty() && want.times.len() == got.times.len() && want.times.len() > 2
        && (want.times[0] - got.times[0]).abs() < 0.0101 && {
            let d = want.times[1] - got.times[1];
            d > 0.0 && d < 6.5 / m.rate + 0.0101 && want.times[1..].iter().zip(&got.times[1..]).all(|(a, b)| (a - b - d).abs() < 0.0101)
                && (0..got.times.len()).all(|i| got.which(i, &m.pictures).0 == want.which(i, &m.pictures).0)
                && got.times[..got.times.len() - 1].windows(2).zip(1..).all(|(w, i)| {
                    let step = (got.which(i, &m.pictures).0 as f64 - got.which(i - 1, &m.pictures).0 as f64) / m.rate;
                    (w[1] - w[0] - step).abs() < 0.0101 + 0.5 / m.rate
                })
        } {
        return Some("AVI: pictures not shown late");
    }
    // FFmpeg's seek in an AVI with Vorbis loses the sound.
    if m.file.ends_with(".avi") && m.from.is_some() && want.start.is_none() && got.start.is_some() && m.how[0].contains("libvorbis") && what.split(", ").all(|w| w == "sound" || w.starts_with("time ")) && let (Some(a), Some(b)) = (want.row(m), got.row(m)) && b.0 <= a.0 + 0.004 && a.2 == b.2 && (a.1 - b.1).abs() <= 1.0 / m.rate {
        return Some("AVI: Vorbis, which FFmpeg's seek loses");
    }
    // The pictures before the first stamp: FFmpeg's decoder gives them the times of those after it,
    // and its output drops the ones that come twice. Ours are all there, evenly apart.
    if streamed(&m.file) && what == "count" && got.times.len() > want.times.len() && got.times.len() <= want.times.len() + 6 && unstamped(&m.file)
        && got.times.windows(2).all(|w| (w[1] - w[0] - 1.0 / m.rate).abs() < 0.0021)
        && want.times.iter().zip(&got.times).all(|(a, b)| (a - b).abs() < 0.0021) {
        return Some("pictures before the first stamp: FFmpeg's decoder times them twice and drops some");
    }
    // An AVI with Vorbis: FFmpeg reads each packet of it as lasting a few samples and loses nearly
    // all of the sound. Ours has it all, within a picture of where the file it was copied from has
    // it, and the same pictures.
    if m.file.ends_with(".avi") && m.how[0].contains("libvorbis") && what.split(", ").all(|w| ["sound", "sound length", "sound start", "count"].contains(&w) || w.starts_with("time "))
        && want.sound.len() * 4 < got.sound.len() && got.unbroken(m) && let (Some(a), Some(b)) = (want.row(m), got.row(m)) && a.2.abs_diff(b.2) <= 1 && (a.1 - b.1).abs() <= 1.0 / m.rate + 0.003
        && got.late(m).zip(first()).is_some_and(|(l, f)| (l - f).abs() <= 1000.0 / m.rate + 4.0) {
        return Some("AVI: Vorbis, which FFmpeg loses");
    }
    // H.264 in an MPEG stream stamped one picture in three, whose stamps leave a picture's room
    // empty: both guess the times between, and put the hole a picture apart. The same pictures,
    // ending at the same time.
    if streamed(&m.file) && m.how[0].contains("-c:v libx264") && what.split(", ").all(|w| w.starts_with("time ")) && want.times.len() == got.times.len() && some_unstamped(&m.file)
        && want.times.last() == got.times.last() && want.times.iter().zip(&got.times).all(|(a, b)| (a - b).abs() <= 1.0 / m.rate + 0.003)
        && let (Some(a), Some(b)) = (want.row(m), got.row(m)) && a.2 == b.2 && b.0 <= a.0 + 0.003 {
        return Some("H.264 stamped one picture in three: both guess the times between, a picture apart");
    }
    // (From a place asked for, one guess puts the picture before it at the place and the other
    // before it: Captare's has one more at the start, the rest a picture apart, the same end.)
    if streamed(&m.file) && m.from.is_some() && m.how[0].contains("-c:v libx264") && what.split(", ").all(|w| w == "count" || w.starts_with("time ")) && some_unstamped(&m.file)
        && got.times.len() == want.times.len() + 1 && want.times.len() > 2 && got.which(0, &m.pictures).0 + 1 == want.which(0, &m.pictures).0
        && (0..want.times.len()).all(|i| want.which(i, &m.pictures).0 == got.which(i + 1, &m.pictures).0 && (want.times[i] - got.times[i + 1]).abs() <= 1.0 / m.rate + 0.003) {
        return Some("H.264 stamped one picture in three: both guess the times between, a picture apart");
    }
    // Neither knows when to show the pictures, and both guess from the order they are decoded in,
    // up to a picture apart; the sound as near to where the first file has it (a GIF has none).
    let sound_as_near = || match (want.late(m), got.late(m)) {
        (Some(x), Some(y)) => Seen::of(ff, &m.first, Preset::Mp4H264).late(m).is_some_and(|f| (y - f).abs() <= (x - f).abs() + 1000.0 / m.rate + 0.5),
        (None, None) => want.sound.is_empty() && got.sound.is_empty(),
        _ => false,
    };
    if what.split(", ").all(|w| w.starts_with("time ") || w == "sound start") && want.times.len() == got.times.len() && order_unknown(m)
        && want.times.iter().zip(&got.times).all(|(a, b)| (a - b).abs() <= 1.0 / m.rate + if m.preset == Preset::Gif { 0.0101 } else { 0.003 }) && sound_as_near() {
        return Some("no times to show the pictures at: both guess, a picture apart");
    }
    // An AVI's times copied on into an MP4 or MOV, those its pictures are stored at: Captare shows
    // them in order, as it does the AVI's, where they are in the source, with the sound where it
    // was (late 0 there: the source's picture and sound begin together); FFmpeg's decoder makes
    // up times that leave some out and others late. How far each picture is from its time in the
    // source, counted from the first, and how far the sound is.
    let off = |s: &Seen| -> f64 {
        let first = s.which(0, &m.pictures).0 as f64 / m.rate - s.times[0];
        (0..s.times.len()).map(|i| (s.which(i, &m.pictures).0 as f64 / m.rate - first - s.times[i]).abs()).sum()
    };
    let in_sync = || match (want.late(m), got.late(m)) {
        (Some(x), Some(y)) => y.abs() <= x.abs(),
        (None, None) => want.sound.is_empty() && got.sound.is_empty(),
        _ => false,
    };
    if what.split(", ").all(|w| w == "count" || w.starts_with("time ") || w == "sound start") && want.times.len().abs_diff(got.times.len()) <= 2 && !want.times.is_empty() && !got.times.is_empty()
        && order_unknown(m) && off(got) <= off(want) + 1e-9 && in_sync() {
        return Some("AVI's stored times copied on: pictures not shown late, as in the AVI");
    }
    // Copied through an AVI, which has no times to show pictures at, several have the same: where
    // those go depends on the rate, which is a guess between 24 and 23.976.
    if m.file.ends_with(".vob") && m.how.iter().any(|h| h.ends_with(".avi")) && m.how[0].contains("-c:v mpeg4") && what == "count" && want.times.len().abs_diff(got.times.len()) <= 1 && want.times.iter().zip(&got.times).all(|(a, b)| (a - b).abs() < 1.0 / m.rate + 0.003) {
        return Some("several pictures with one stamp");
    }
    // The pictures' times, compared with the even ones they were made with.
    if m.preset.video() && what.split(", ").all(|w| ["count", "sound start", "sound length"].contains(&w) || w.starts_with("time ") || w.starts_with("picture ")) {
        let (a, b) = (want.row(m), got.row(m)?);
        let sound = match (want.late(m), got.late(m)) {
            (Some(x), Some(y)) => {
                let first = first()?;
                (y - first).abs() <= (x - first).abs() + if m.file.ends_with(".avi") { 12.0 } else if streamed(&m.file) && m.how.len() > 1 { 33.0 } else { 1.5 }
            }
            (None, None) => true,
            _ => false,
        };
        let even = 0.5 / m.rate + 0.011;
        // (In milliseconds, as `late` has it.)
        let frame = 1000.0 / m.rate;
        let apart = || Some((got.late(m)?.abs().min((got.late(m)? - first()?).abs()), want.late(m)? - got.late(m)?));
        // (Only H.264 has more than one picture held back.)
        let held = frame * if m.how[0].contains("-c:v libx264") && b.0 <= even { 6.0 } else { 1.0 };
        // One made out of another file may count from when its first picture is decoded or is shown,
        // which nothing in it tells; Captare takes the usual. The difference is how many pictures the
        // decoder holds back. (AAC there is late by what its encoder begins with, for both.)
        // (A recording cut twice may have the sound off already, as far for FFmpeg.)
        let base = want.late(m).zip(first()).map_or(0.0, |(x, f)| x.abs().min((x - f).abs()));
        if m.file.ends_with(".avi") && !m.first.ends_with(".avi") && b.0 <= even + 1.0 / m.rate && a.is_some_and(|a| a.2 == b.2 || m.to.is_some() && a.2.abs_diff(b.2) as f64 * frame <= held) && apart().is_some_and(|(off, by)| off <= held + 16.0 + base && by.abs() <= held + 8.0) {
            return Some("AVI: made out of another file, the decoder's delay apart");
        }
        // Broken stamps: FFmpeg drops what is stamped out of order.
        if b.0 <= even + 2.0 / m.rate && a.is_some_and(|a| b.2 * 2 >= a.2 * 3) && apart().is_none_or(|(off, _)| off <= frame + 8.0) {
            return Some("FFmpeg leaves out pictures with broken stamps");
        }
        if sound && b.0 <= even && a.is_none_or(|a| a.0 > b.0 + 0.004 && a.2 <= b.2) {
            return Some("the source's even times, FFmpeg's are not");
        }
        if sound && b.0 <= a.map_or(0.0, |a| a.0 + 0.003) && a.is_some_and(|a| b.2 > a.2 && (a.1 - b.1).abs() <= 0.5 / m.rate) {
            return Some("the same, and pictures FFmpeg leaves out");
        }
        // The last ones' times are the same for FFmpeg, where one is missing between them.
        if sound && b.0 <= even && a.is_some_and(|a| a.2 < b.2 && a.2 + 2 >= b.2) && want.times.iter().zip(&got.times).all(|(a, b)| (a - b).abs() < 0.0021) {
            return Some("the same, and pictures FFmpeg leaves out");
        }
        // (Where the last ones are missing, how long the one before stays is a guess.)
        if sound && b.0 <= 3.5 / m.rate && a.is_some_and(|a| a.0 > 4.0 * b.0 && a.2 == b.2 && (a.1 - b.1).abs() < 0.004) {
            return Some("the source's even times, FFmpeg's are not");
        }
        // Pictures before the first stamp: FFmpeg's clock begins at that, ours at the first picture.
        if sound && streamed(&m.file) && m.from.is_some() && m.how.len() > 1 && b.0 <= even && a.is_some_and(|a| a.2 < b.2 && b.1 > a.1 && b.1 - a.1 < 4.5 / m.rate) && unstamped(&m.file) {
            return Some("pictures before the first stamp: FFmpeg's clock begins after them");
        }
        // The one before the place asked for, late by one.
        if m.file.ends_with(".avi") && m.from.is_some() && b.0 <= even && a.is_some_and(|a| a.2 == b.2 + 1 && (a.1 - b.1).abs() <= 1.0 / m.rate + 0.003) {
            return Some("AVI: pictures not shown late");
        }
        // An AVI's pictures are numbered in the order they are stored in; FFmpeg shows them when
        // the decoder gives them, which is up to its whole delay late.
        let late = |a: (f64, f64, usize)| a.1 - b.1 > 0.004 && a.1 - b.1 < 4.5 / m.rate && b.0 <= a.0 + even + 0.5 / m.rate;
        if sound && m.file.ends_with(".avi") && a.is_some_and(late) {
            return Some("AVI: pictures not shown late");
        }
        // (A picture missing from the source makes both uneven alike.)
        if sound && got.late(m).is_some() && a.is_some_and(|a| b.0 <= even.max(a.0 + 0.003) && a.2 <= b.2 && (a.1 - b.1).abs() > 0.004) {
            return Some("pictures nearer to their sound");
        }
    }
    None
}

/// Whether the pictures begin before the first stamp.
fn unstamped(file: &str) -> bool {
    let Ok(Some(mut f)) = crate::demux::es::Frames::open_video(Path::new(file)) else { return false };
    matches!(f.pes(), Ok(Some(p)) if p.pts.is_none())
}

/// The samples (at 48 kHz) by which an MP4's sound frames are stamped over one another, frames
/// stamped closer than their length; `None` when there are none.
fn squeezed_sound(file: &str) -> Option<usize> {
    let mut d = crate::demux::any::Demuxer::open(Path::new(file)).ok()??;
    let a = d.tracks().iter().position(|t| t.is_audio())?;
    let tb = d.tracks()[a].time_base;
    let mut all = Vec::new();
    while let Ok(Some((p, _))) = d.next() {
        if p.track == a {
            all.push((p.dts, p.duration));
        }
    }
    let mut steps: Vec<i64> = all.windows(2).map(|w| w[1].0 - w[0].0).collect();
    steps.sort_unstable();
    let usual = *steps.get(steps.len() / 2)?;
    let over: i64 = all.windows(2).map(|w| (usual - (w[1].0 - w[0].0)).max(0)).sum();
    let samples = (over as f64 * tb.num as f64 / tb.den as f64 * 48000.0).round() as usize;
    (samples > 0).then_some(samples)
}

/// Whether two of a file's pictures are stamped to be shown at the same time.
/// (A tick or two apart: the output's clock can't tell them apart either. An AVI that FFmpeg
/// wrote with a fine clock places a picture a tick after the one before where its times were
/// squeezed.)
fn same_stamps(file: &str) -> bool {
    let mut all = Vec::new();
    match crate::demux::any::Demuxer::open(Path::new(file)) {
        Ok(Some(mut d)) => {
            let Some(v) = d.tracks().iter().position(|t| t.is_video()) else { return false };
            while let Ok(Some((p, _))) = d.next() {
                if p.track == v {
                    all.push(p.pts);
                }
            }
        }
        // (Other files as FFmpeg reads them: its times of the packets as stored.)
        _ => {
            let Some(ff) = ffmpeg() else { return false };
            let Ok(out) = std::panic::catch_unwind(|| ff.run(&["-v", "error", "-i", file, "-map", "0:v:0", "-c", "copy", "-f", "framecrc", "-"])) else { return false };
            all = String::from_utf8_lossy(&out).lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split(',').nth(1)?.trim().parse().ok()).collect();
        }
    }
    all.sort_unstable();
    all.windows(2).any(|w| w[1] - w[0] <= 2)
}

/// Whether some of the first pictures of an MPEG stream have no time of their own.
fn some_unstamped(file: &str) -> bool {
    let Ok(Some(mut f)) = crate::demux::es::Frames::open_video(Path::new(file)) else { return false };
    (0..30).map_while(|_| f.pes().ok().flatten()).any(|p| p.pts.is_none())
}

/// For [`meant`]: H.264 in an MPEG stream whose first packet, after a cut, has a decoding time from
/// before it and no stamp: FFmpeg's first pictures begin far earlier than Captare's, and then
/// jump; Captare's are the same pictures, as far apart as the source's, and as late as the stamps
/// say. (The same number of each.)
fn early_unstamped(m: &Made, w: &Seen, g: &Seen) -> bool {
    if !streamed(&m.file) || !m.how[0].contains("-c:v libx264") || w.times.len() != g.times.len() || w.times.len() < 2 || w.times[0] > g.times[0] - 0.3 {
        return false;
    }
    let Ok(Some(mut f)) = crate::demux::es::Frames::open_video(Path::new(&m.file)) else { return false };
    let Some(first) = f.pes().ok().flatten() else { return false };
    let even = (1..g.times.len()).all(|i| (g.times[i] - g.times[i - 1] - (g.which(i, &m.pictures).0 as f64 - g.which(i - 1, &m.pictures).0 as f64) / m.rate).abs() < 0.5 / m.rate + 0.003);
    first.pts.is_none() && even && (0..w.times.len()).all(|i| w.which(i, &m.pictures).0.abs_diff(g.which(i, &m.pictures).0) <= 8)
}

/// The same for what the player shows, 25 pictures a second.
fn meant_player(m: &Made, converted: Option<(f64, &Seen)>, want: &[u8], got: &[u8], frame: usize, more: bool) -> Option<&'static str> {
    // (As for what is converted: a picture more for each pair stamped alike, 25 a second.)
    if same_stamps(&m.file) && got.len() > want.len() && got.len() <= want.len() + 3 * frame * (25.0 / m.rate).ceil() as usize
        && want.chunks_exact(frame).zip(got.chunks_exact(frame)).take_while(|(a, b)| apart(a, b) <= 8.0).count() * frame * 2 >= want.len() {
        return Some("player: pictures stamped alike: FFmpeg keeps one of each, Captare both or the other");
    }
    let seen = |b: &[u8]| {
        let all = Seen {
            times: (0..b.len() / frame).map(|i| i as f64 / 25.0).collect(),
            gray: b.as_chunks::<4>().0.iter().map(|p| ((p[0] as u32 * 29 + p[1] as u32 * 150 + p[2] as u32 * 77) >> 8) as u8).collect(),
            sound: Vec::new(),
            start: None,
        };
        // Each from when it is shown on; the first is there before its time.
        let which: Vec<usize> = (0..all.times.len()).map(|i| all.which(i, &m.pictures).0).collect();
        let first = which.iter().take_while(|w| **w == which[0]).count();
        let keep: Vec<usize> = (0..which.len()).filter(|i| *i + 1 == first || *i >= first && which[*i] != which[*i - 1]).collect();
        Seen { times: keep.iter().map(|i| all.times[*i]).collect(), gray: keep.iter().flat_map(|i| all.picture(*i).to_vec()).collect(), ..all }
    };
    let (a, b) = (seen(want).row(m), seen(got).row(m)?);
    if more {
        println!("    player rows {a:?}, {b:?}");
    }
    if want.is_empty() {
        return Some("player: FFmpeg shows nothing");
    }
    // (As converting: both guess from the decoding order.)
    if a.is_some_and(|a| a.2.abs_diff(b.2) <= 1 && (a.1 - b.1).abs() <= 1.0 / m.rate + 0.003 && (a.0 - b.0).abs() <= 0.003) && order_unknown(m) {
        return Some("player: no times to show the pictures at: both guess, a picture apart");
    }
    // How long the last picture stays is not known where some before it are missing: FFmpeg's player
    // filter may then leave it out altogether.
    let shown = want.len() / frame;
    // (As long as the longest of the others, it guesses.)
    let (mut longest, mut run) = (5, 0);
    for w in want.chunks_exact(frame).collect::<Vec<_>>().windows(2) {
        run = if apart(w[0], w[1]) < 8.0 { run + 1 } else { 0 };
        longest = longest.max(run + 1);
    }
    if got.len() > want.len() && got.len() <= want.len() + longest * frame && want.chunks_exact(frame).zip(got.chunks_exact(frame)).all(|(a, b)| apart(a, b) < 8.0)
        && got.chunks_exact(frame).skip(shown + 1).all(|p| apart(p, &got[shown * frame..][..frame]) < 8.0) {
        return Some("player: the last picture, which FFmpeg leaves out");
    }
    let even = 1.0 / m.rate + 0.041;
    if a.is_some_and(|a| a.2 == 1) && converted.is_some_and(|c| c.1.times.len() == 1) {
        return Some("player: a single picture, for how long is a guess");
    }
    if m.file.ends_with(".avi") && a.is_some_and(|a| a.2 == 1) && b.0 <= even && b.2 > 10 {
        return Some("player: AVI: FFmpeg loses all but the last picture");
    }
    // It lands on a key frame and can't show those before it, which are stored after it.
    if m.how[0].contains("libx265") && b.0 <= a.map_or(0.0, |a| a.0) + 0.014 && a.is_some_and(|a| a.2 < b.2 && a.2 + 5 > b.2 && (a.1 - b.1).abs() < 0.021) {
        return Some("player: FFmpeg leaves out the pictures before an open GOP's key frame");
    }
    // Before the first picture the player shows, FFmpeg may show one from before the place asked for.
    if m.file.ends_with(".avi") && a.is_some_and(|a| a.1 == b.1 && b.0 <= a.0 && b.2 + 1 == a.2) {
        return Some("player: AVI: FFmpeg shows a picture from before");
    }
    if m.file.ends_with(".avi") && a.is_some_and(|a| a.1 - b.1 > 0.0 && a.1 - b.1 < 6.5 / m.rate + 0.04 && b.0 <= a.0 + even) {
        return Some("player: AVI: pictures not shown late");
    }
    // (As converting: H.264 in an MPEG stream stamped one picture in three, both guessing, a
    // picture apart; Captare's goes on to the last picture it converts, which FFmpeg's leaves out.)
    if streamed(&m.file) && m.how[0].contains("-c:v libx264") && some_unstamped(&m.file) && a.is_some_and(|a| b.2 >= a.2 && b.2 <= a.2 + 3 && (a.1 - b.1).abs() <= 1.0 / m.rate + 0.003)
        && converted.and_then(|c| Some((c.1.which(c.1.times.len().checked_sub(1)?, &m.pictures).0, seen(got)))).is_some_and(|(last, s)| s.times.len() > 1 && s.which(s.times.len() - 1, &m.pictures).0 == last) {
        return Some("player: H.264 stamped one picture in three: both guess, a picture apart, and FFmpeg leaves out the last");
    }
    // (As converting: an AVI's times copied on. FFmpeg shows each up to its decoder's delay away.)
    if order_unknown(m) && a.is_some_and(|a| a.2.abs_diff(b.2) <= 2 && (a.1 - b.1).abs() < 4.5 / m.rate + 0.04) {
        return Some("player: AVI's stored times copied on: pictures not shown late, as in the AVI");
    }
    // FFmpeg drops or misplaces the pictures without a stamp; ours are where the converted file has them.
    // (In an AVI of MPEG-1 or MPEG-2 cut in a group, its decoder after a seek leaves out the
    // B-pictures whose later picture was cut away, which it shows reading from the start.)
    let mpeg_avi = m.file.ends_with(".avi") && (m.how[0].contains("mpeg1video") || m.how[0].contains("mpeg2video"));
    if (streamed(&m.file) || mpeg_avi) && b.0 <= a.map_or(even, |a| a.0.max(even)) && a.is_some_and(|a| a.2 <= b.2
        && (a.2 < b.2 && (a.1 - b.1).abs() <= even || converted.and_then(|c| c.1.row(m).map(|r| c.0 + r.1)).is_some_and(|c| (c - m.play - b.1).abs() <= even))) {
        return Some("player: as converted, FFmpeg leaves out pictures");
    }
    if let Some(r) = (b.0 <= even && a.is_none_or(|a| a.0 > even && a.2 <= b.2 && (a.1 - b.1).abs() <= even)).then_some("player: the source's even times, FFmpeg's are not") {
        return Some(r);
    }
    // (As converting: H.264 whose first pictures are unstamped after a cut. FFmpeg shows them from
    // the start and then holds the last of them until the stamps go on; Captare holds the first
    // until its stamp. After that, the same.)
    if converted.is_some_and(|c| c.1.times.len() > 1) && streamed(&m.file) && m.how[0].contains("-c:v libx264") && want.len() == got.len() && {
        let n = want.len() / frame;
        let (a, b): (Vec<&[u8]>, Vec<&[u8]>) = (want.chunks_exact(frame).collect(), got.chunks_exact(frame).collect());
        let same_from = (0..n).rev().take_while(|i| apart(a[*i], b[*i]) <= 8.0).last().unwrap_or(n);
        let held = (0..n).take_while(|i| apart(b[0], b[*i]) <= 8.0).count();
        same_from > 0 && same_from < n && held + 6 >= same_from && n - same_from >= n / 2
            && crate::demux::es::Frames::open_video(Path::new(&m.file)).ok().flatten().and_then(|mut f| f.pes().ok().flatten()).is_some_and(|p| p.pts.is_none())
    } {
        return Some("player: H.264 in an MPEG stream, first pictures unstamped: FFmpeg shows them from the start, Captare by the stamps");
    }
    None
}

/// A case's difference: what it was, and whether it is a known one.
fn case_of(ff: &RefFfmpeg, seed: u64, more: bool) -> Option<(String, Option<&'static str>)> {
    let kinds = std::env::var("CAPTARE_RANDOM_KIND").unwrap_or_default();
    let m = make(ff, seed)?;
    if !kinds.is_empty() && !kinds.split(',').any(|k| m.how.iter().any(|h| h.contains(k))) {
        return None;
    }
    check(ff, &m, &seed.to_string(), more)
}

/// How many cases were really converted: not every seed gives one.
static CHECKED: AtomicU64 = AtomicU64::new(0);

fn check(ff: &RefFfmpeg, m: &Made, seed: &str, more: bool) -> Option<(String, Option<&'static str>)> {
    CHECKED.fetch_add(1, Ordering::Relaxed);
    let mut o = Options::new(m.preset);
    (o.quality, o.start, o.end) = (18, m.from, m.to);
    let ext = match m.preset {
        Preset::Mp4H264 => "mp4",
        Preset::WebmVp9 => "webm",
        Preset::Gif => "gif",
        _ => "wav",
    };
    let (theirs, mine) = (ff.path(&format!("theirs.{ext}")), ff.path(&format!("mine.{ext}")));
    let _ = (std::fs::remove_file(&theirs), std::fs::remove_file(&mine));
    let mut args = captare_args(&m.file, &theirs, &o);
    if streamed(&m.file) && o.start.is_some() {
        args = unhurried(args);
        if m.preset == Preset::Gif && m.how[0].contains("-c:a") {
            // (As in `ff_frames`.)
            args.extend(["-map", "0:a", "-f", "null", "-"].map(String::from));
        }
    }
    // (With several threads FFmpeg's FLAC decoder loses a frame in 16 after an edit: each has its
    // own count of the samples to leave out. With one it may stop for good over other sound.)
    if m.how[0].contains("-c:a flac") {
        let input = args.iter().position(|x| x == "-i").unwrap();
        args.splice(input..input, ["-threads:a", "1"].map(String::from));
    }
    let want = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_ff(ff, &args))).is_ok().then(|| Seen::of(ff, &theirs, m.preset)).filter(|s| !s.times.is_empty() || s.start.is_some());
    let got = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ours(&m.file, &mine, &o))) {
        Ok(r) => r.map(|_| Seen::of(ff, &mine, m.preset)).map_err(|e| format!("{e:#}")),
        Err(_) => Err("PANIC".into()),
    };
    let mut seek_lost = false;
    let mut what = match (&want, &got) {
        (Some(w), Ok(g)) => differ(w, g),
        (None, Err(_)) => None,
        // (Its seek passed over all pictures.)
        (None, Ok(g)) if g.row(m).is_some_and(|b| b.0 <= 1.5 / m.rate + 0.011) => None,
        // (No sound is left there.)
        (None, Ok(g)) if g.times.is_empty() && g.sound.is_empty() => None,
        (None, Ok(_)) => Some("FFmpeg fails".into()),
        (Some(_), Err(e)) => Some(format!("fails: {e}")),
    };
    // Its seek may lose some or all of the sound (MP2 in a Matroska file, broken frames at its
    // start), or pictures: in an MP4 or MOV with B-pictures it goes by decoding time, which is
    // earlier than showing time, to the key frame after the place, and the B-pictures shown
    // before that key frame lean on what it passed over. Then what it gives when it reads the
    // file from the start and leaves out what comes before.
    // In an AVI of MPEG-1 or MPEG-2 that begins with B-pictures whose earlier picture was cut
    // away, its decoder after a seek shows the last of them, before the key frame; read from the
    // start it leaves them out, as Captare's does. The rest the same.
    let mut leading_b = false;
    if what.is_some() && o.start.is_some() && !streamed(&m.file) && let Ok(g) = &got && {
        let _ = std::fs::remove_file(&theirs);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_ff(ff, &unhurried(args.clone())))).is_ok() && {
            let again = Seen::of(ff, &theirs, m.preset);
            let mpeg_avi = m.file.ends_with(".avi") && (m.how[0].contains("mpeg1video") || m.how[0].contains("mpeg2video"));
            leading_b = mpeg_avi && again.times.len() == g.times.len() && want.as_ref().is_some_and(|w| {
                w.times.len() == g.times.len() + 1 && w.times[0] < g.times[0] && w.times[1..].iter().zip(&g.times).all(|(a, b)| (a - b).abs() < 0.002)
                    && (0..g.times.len()).all(|i| apart(w.picture(i + 1), g.picture(i)) <= 8.0)
            });
            leading_b || differ(&again, g).is_none()
        }
    } {
        (seek_lost, what) = (true, None);
    }
    let mut text = Vec::new();
    if more {
        let of = |s: Option<&Seen>| s.map(|s| (s.row(m), s.late(m)));
        println!("    rows {:?}, {:?}, first late {:?}", of(want.as_ref()), of(got.as_ref().ok()), Seen::of(ff, &m.first, Preset::Mp4H264).late(m));
    }
    // The player, from a place in the middle, and its thumbnail there.
    let (w, h) = (SIZE.0 as u32 / 2, SIZE.1 as u32 / 2);
    let shown = ff_frames(ff, &m.file, m.play, (w, h));
    let mut pictures = Vec::new();
    let mut take = |b: &[u8]| {
        pictures.extend_from_slice(b);
        true
    };
    let played = crate::play::pictures(Path::new(&m.file), m.play, (w, h), 25.0, &AtomicBool::new(false), &mut take);
    let frame = (w * h * 4) as usize;
    let mut known_player = None;
    // The whole file by ours, where the part asked for has nothing.
    let whole = got.is_err().then(|| {
        let (f, o) = (ff.path("whole.mp4"), Options::new(Preset::Mp4H264));
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ours(&m.file, &f, &o))).ok()?.ok()?;
        Some(Seen::of(ff, &f, Preset::Mp4H264))
    }).flatten();
    let player = match played {
        Err(e) if !shown.is_empty() => Some(format!("player fails: {e:#}")),
        Err(_) => None,
        Ok(_) if !same_length(&shown, &pictures, frame) => Some(format!("player: {} pictures, FFmpeg's {}", pictures.len() / frame, shown.len() / frame)),
        Ok(_) => shown.chunks_exact(frame).zip(pictures.chunks_exact(frame)).position(|(a, b)| apart(a, b) > 8.0).map(|i| format!("player: picture {i}")),
    };
    let converted = what.clone();
    if seek_lost {
        what = Some("FFmpeg's seek gives nothing".into());
    }
    if more {
        let gray = |b: &[u8]| Seen { times: Vec::new(), gray: b.as_chunks::<4>().0.iter().map(|p| ((p[0] as u32 * 29 + p[1] as u32 * 150 + p[2] as u32 * 77) >> 8) as u8).collect(), sound: Vec::new(), start: None };
        for (who, b) in [("ffmpeg", &shown), ("ours", &pictures)] {
            let s = gray(b);
            println!("    player {who:6} {}", (0..b.len() / frame).map(|i| s.which(i, &m.pictures).0.to_string()).collect::<Vec<_>>().join(" "));
        }
    }
    // The same for the player: FFmpeg reading from the start and leaving out what comes before.
    let player_seek = player.is_some() && m.play > 0.0 && !streamed(&m.file) && {
        let again = ff_frames_from_start(ff, &m.file, m.play, (w, h));
        same_length(&again, &pictures, frame) && again.chunks_exact(frame).zip(pictures.chunks_exact(frame)).all(|(a, b)| apart(a, b) <= 8.0)
    };
    if let Some(p) = player {
        known_player = if player_seek { Some("player: FFmpeg's seek lands on a later key frame; read from the start, the same") } else { meant_player(m, got.as_ref().ok().map(|g| (m.from.unwrap_or(0.0), g)).or(whole.as_ref().map(|w| (0.0, w))), &shown, &pictures, frame, more) };
        what = Some(what.map_or(p.clone(), |w| format!("{w}; {p}")));
    }
    if !shown.is_empty() && !matches!(crate::play::picture_at(Path::new(&m.file), m.play, 64), Ok(Some(_))) {
        what = Some(what.map_or("no thumbnail".into(), |w| format!("{w}; no thumbnail")));
    }
    if what.is_none() && !more {
        return None;
    }
    if more && let Some(to) = std::env::var_os("CAPTARE_RANDOM_KEEP") {
        for f in std::fs::read_dir(ff.dir.path()).unwrap().flatten() {
            std::fs::copy(f.path(), Path::new(&to).join(f.file_name())).unwrap();
        }
    }
    text.push(format!("{seed}: {}", what.as_deref().unwrap_or("same")));
    text.extend(m.how.iter().map(|h| format!("    {h}")));
    text.push(format!("    {} start {:?} end {:?}, player from {}", m.preset.name(), m.from, m.to, m.play));
    text.push(format!("    ffmpeg {}", want.as_ref().map_or("nothing".into(), |s| s.text(m))));
    text.push(format!("    ours   {}", got.as_ref().map_or_else(|e| e.clone(), |s| s.text(m))));
    // An AVI with a single picture: FFmpeg gives it whatever time is asked for.
    let single = || {
        let s = Seen::of(ff, &m.file, m.preset);
        m.preset.video() && s.times.len() == 1 && m.from.is_some_and(|f| f > s.times[0]) && m.play > s.times[0]
    };
    let known = match (&converted, what.as_ref().is_some_and(|w| w.contains("player: ")), what.as_ref().is_some_and(|w| w.contains("no thumbnail"))) {
        (Some(c), _, _) if m.file.ends_with(".avi") && c.starts_with("fails: no pictures in the chosen part") && single() => Some("AVI: its only picture is from before"),
        (_, _, true) => None,
        (None, false, _) if seek_lost && leading_b => Some("AVI: FFmpeg's seek shows a B-picture whose earlier picture was cut away; read from the start, it leaves it out too"),
        (None, false, _) if seek_lost && m.preset == Preset::Wav => Some("FFmpeg's seek loses the sound; read from the start, the same"),
        (None, false, _) if seek_lost => Some("FFmpeg's seek lands on a later key frame; read from the start, the same"),
        (None, _, _) => known_player,
        (Some(c), player, _) => meant(ff, m, c, want.as_ref(), got.as_ref().ok().or(whole.as_ref())).filter(|_| !player || known_player.is_some()),
    };
    (what.is_some() || more).then_some((text.join("\n"), known))
}

/// Whether the file says no time to show its pictures at, only when to decode them, though they
/// are not shown in that order: H.264 with B-pictures copied out of an AVI. FFmpeg and Captare
/// both take the times from the decoding order then, as late as the decoder holds pictures back.
fn order_unknown(m: &Made) -> bool {
    if !m.how[0].contains("-c:v libx264") || m.how[0].contains("-bf 0") || !m.how[1..].iter().any(|h| h.contains(".avi ")) || m.file.ends_with(".avi") {
        return false;
    }
    let Ok(Some(mut d)) = crate::demux::any::Demuxer::open(Path::new(&m.file)) else { return false };
    let Some(v) = d.tracks().iter().position(|t| t.is_video()) else { return false };
    let mut all = Vec::new();
    while let Ok(Some((p, _))) = d.next() {
        if p.track == v {
            all.push((p.pts, p.dts));
        }
    }
    all.len() > 2 && all.iter().all(|(p, d)| p == d)
}

/// FFmpeg looks for a place in these by halves, for a stamp and not for a key frame: it lands up
/// to a group of pictures late, and then has nothing to show until the next key frame
/// (`mpegts_get_dts` and `mpegps_read_dts` under `ff_seek_frame_binary`). What it should give it
/// does when it reads them from the start and leaves out what comes before.
fn streamed(f: &str) -> bool {
    [".ts", ".vob", ".mpg"].iter().any(|e| f.ends_with(e))
}

/// The arguments with the seek done that way.
fn unhurried(mut a: Vec<String>) -> Vec<String> {
    let i = a.iter().position(|x| x == "-ss").unwrap();
    let from = a[i + 1].clone();
    a.drain(i..i + 2);
    let (cut, sound) = (format!("trim=start={from},setpts=PTS-{from}/TB"), format!("atrim=start={from},asetpts=PTS-{from}/TB"));
    let (last, gif) = (a.len() - 1, a.iter().position(|x| x == "-filter_complex"));
    if let Some(g) = gif {
        a[g + 1] = a[g + 1].replacen("[0:v]", &format!("[0:v]{cut},"), 1);
        return a;
    }
    match a.iter().position(|x| x == "-vf") {
        Some(v) => a[v + 1] = format!("{cut},{}", a[v + 1]),
        None if !a.iter().any(|x| x == "-vn") => {
            a.splice(last..last, ["-vf".into(), cut]);
        }
        None => {}
    }
    if !a.iter().any(|x| x == "-an") {
        let last = a.len() - 1;
        a.splice(last..last, ["-af".into(), sound]);
    }
    a
}

/// How long the last picture stays is a guess, for FFmpeg too, when the one before it is missing
/// (as at the end of a cut): some more copies of it are no difference.
fn same_length(a: &[u8], b: &[u8], frame: usize) -> bool {
    let (short, long) = if a.len() < b.len() { (a, b) } else { (b, a) };
    let more = &long[short.len()..];
    more.len() <= 5 * frame && (more.is_empty() || !short.is_empty() && more.chunks_exact(frame).all(|p| apart(p, &short[short.len() - frame..]) < 8.0))
}

fn ff_frames(ff: &RefFfmpeg, f: &str, from: f64, size: (u32, u32)) -> Vec<u8> {
    ff_frames_how(ff, f, from, size, streamed(f))
}

/// [`ff_frames`], read from the start whatever the file.
fn ff_frames_from_start(ff: &RefFfmpeg, f: &str, from: f64, size: (u32, u32)) -> Vec<u8> {
    ff_frames_how(ff, f, from, size, true)
}

/// Whether an AVI's sound is FLAC on a clock of bytes (a sample size in its stream header).
fn flac_by_bytes(file: &str) -> bool {
    let Ok(b) = std::fs::read(file) else { return false };
    let le = |at: usize, n: usize| b.get(at..at + n).map(|x| x.iter().rev().fold(0u32, |v, y| v << 8 | *y as u32));
    let Some(at) = (0..b.len().min(1 << 16)).find(|i| b[*i..].starts_with(b"strh") && b.get(i + 8..i + 12) == Some(b"auds")) else { return false };
    let size = le(at + 4, 4).unwrap_or(0) as usize;
    le(at + 8 + 44, 4).is_some_and(|s| s > 0) && b.get(at + 8 + size..at + 8 + size + 4) == Some(b"strf") && le(at + 16 + size, 2) == Some(0xF1AC)
}

/// How long all the sound FFmpeg decodes of a file is.
fn ff_sound_secs(ff: &RefFfmpeg, file: &str) -> Option<f64> {
    let out = std::panic::catch_unwind(|| ff.run(&["-v", "error", "-i", file, "-map", "0:a:0", "-ac", "1", "-ar", "48000", "-f", "s16le", "-"])).ok()?;
    Some(out.len() as f64 / 2.0 / 48000.0)
}

fn ff_frames_how(ff: &RefFfmpeg, f: &str, from: f64, size: (u32, u32), from_start: bool) -> Vec<u8> {
    let (from, mut vf) = (format!("{from:.3}"), format!("fps=25.0000,scale={}:{}:flags=bicubic", size.0, size.1));
    let mut a = vec!["-v", "fatal"];
    if from_start && from != "0.000" {
        vf = format!("trim=start={from},setpts=PTS-{from}/TB,{vf}");
    } else if from != "0.000" {
        a.extend(["-ss", &from]);
    }
    // (Given no mode, FFmpeg leaves out the time before the first picture of a file with nothing
    // but pictures, and shows all of them that much early: VSYNC_VSCFR.)
    a.extend(["-i", f, "-map", "0:v:0", "-vf", &vf, "-fps_mode", "cfr", "-f", "rawvideo", "-pix_fmt", "bgra", "pipe:1"]);
    let run = |a: &[&str]| std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ff.run(a)));
    // With the sound in use: the times of these files start at the first stream that is, and the
    // pictures would no longer be where the sound is.
    if streamed(f)
        && let Ok(b) = run(&[&a[..], &["-map", "0:a", "-f", "null", "-"]].concat())
    {
        return b;
    }
    run(&a).unwrap_or_default()
}

/// What the log says of a single case.
struct Told;

impl log::Log for Told {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, r: &log::Record) {
        eprintln!("    log {}", r.args());
    }
    fn flush(&self) {}
}

#[test]
#[ignore = "by hand: CAPTARE_RANDOM=seed:cases"]
fn random_files_convert_as_ffmpeg() {
    let Some(_) = ffmpeg() else { panic!("needs FFmpeg") };
    let text = std::env::var("CAPTARE_RANDOM").unwrap_or_else(|_| "1:200".into());
    let (seed, cases) = text.split_once(':').unwrap_or((&text, "1"));
    let (seed, cases): (u64, u64) = (seed.parse().unwrap(), cases.parse().unwrap());
    if cases == 1 && log::set_logger(&Told).is_ok() {
        log::set_max_level(log::LevelFilter::Debug);
    }
    let (at, known, bad) = (AtomicU64::new(0), std::sync::Mutex::new(std::collections::BTreeMap::new()), AtomicU64::new(0));
    // (FFmpeg's failures are expected, and their panics only noise.)
    std::panic::set_hook(Box::new(|_| {}));
    std::thread::scope(|s| {
        for _ in 0..std::thread::available_parallelism().map_or(4, |n| n.get() / 2).clamp(1, 8) {
            s.spawn(|| {
                let ff = ffmpeg().unwrap();
                loop {
                    let n = at.fetch_add(1, Ordering::Relaxed);
                    if n >= cases {
                        break;
                    }
                    let case = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| case_of(&ff, seed + n, cases == 1)));
                    match case.unwrap_or_else(|e| Some((format!("{}: PANIC: {}", seed + n, e.downcast_ref::<String>().map(String::as_str).or(e.downcast_ref::<&str>().copied()).unwrap_or("?")), None))) {
                        Some((text, Some(why))) => {
                            *known.lock().unwrap().entry(why).or_insert(0) += 1;
                            if std::env::var_os("CAPTARE_RANDOM_KNOWN").is_some() {
                                eprintln!("{why}: {text}");
                            }
                        }
                        Some((text, None)) if text.lines().next().is_some_and(|l| l.ends_with(": same")) => eprintln!("{text}"),
                        Some((text, None)) => {
                            bad.fetch_add(1, Ordering::Relaxed);
                            eprintln!("{text}");
                        }
                        None => {}
                    }
                }
            });
        }
    });
    let _ = std::panic::take_hook();
    eprintln!("{} cases, {} differ; meant to: {:?}", CHECKED.load(Ordering::Relaxed), bad.load(Ordering::Relaxed), known.into_inner().unwrap());
    assert_eq!(bad.into_inner(), 0);
}

/// Files that were once converted or shown wrong, or where FFmpeg is: the source (codec, pictures
/// from key frame to key frame, B-pictures, whether a group may lean on the one before, pictures a
/// second, seconds, sound, container), the cuts (from, how long, container), what is made of it
/// and from when to when, where the player starts, and the difference there is, if any.
type Recipe = (&'static str, &'static [(f64, f64, &'static str)], Preset, Option<f64>, Option<f64>, f64, &'static str);
const RECIPES: &[Recipe] = &[
    // HEVC that begins at a key frame the next pictures lean back over: Windows' decoder loses
    // such pictures at every later key frame too.
    ("hevc 30 4 open 30 6 - mkv", &[(1.3, 0.0, "mp4")], Preset::Mp4H264, None, None, 1.4, ""),
    ("hevc 30 4 open 30 6 - mkv", &[(1.3, 0.0, "mkv")], Preset::Mp4H264, None, None, 0.0, ""),
    ("hevc 12 4 open 25 4 aac mkv", &[(0.7, 0.0, "mp4")], Preset::WebmVp9, Some(0.9), None, 0.8, ""),
    ("hevc 15 4 open 24 4 aac mp4", &[(1.1, 0.0, "mkv")], Preset::Mp4H264, Some(0.4), Some(2.2), 1.7, ""),
    ("hevc 24 4 open 30 4 aac mkv", &[(1.9, 0.0, "ts")], Preset::Mp4H264, None, None, 1.0, ""),
    ("hevc10 12 4 open 25 4 aac mkv", &[(0.7, 0.0, "mp4")], Preset::Mp4H264, None, None, 0.8, ""),
    // H.264 that begins so.
    ("h264 30 3 open 30 6 aac mkv", &[(1.3, 0.0, "mp4")], Preset::Mp4H264, None, None, 1.4, ""),
    ("h264 12 2 open 25 4 aac mkv", &[(0.7, 0.0, "mkv")], Preset::Mp4H264, Some(0.5), None, 1.1, ""),
    ("h264 15 3 open 25 4 aac mp4", &[(1.1, 0.0, "ts")], Preset::Mp4H264, None, None, 1.2, ""),
    // Vorbis' first packet after a cut gives no sound.
    ("vp8 30 0 - 25 3 vorbis webm", &[(0.309, 0.0, "webm")], Preset::WebmVp9, None, None, 0.0, "sound cut within a frame: nearer to the source's place"),
    // MPEG sound that begins in the middle of a frame, also twice over.
    ("mpeg2 12 2 - 25 3 mp2 vob", &[(0.233, 0.0, "vob")], Preset::Mp4H264, None, None, 0.0, "sound cut within a frame: more of it"),
    ("mpeg2 12 2 - 25 3 mp2 vob", &[(0.45, 0.0, "vob")], Preset::Mp4H264, None, None, 0.5, "sound cut within a frame: more of it"),
    ("mpeg2 12 2 - 25 4 mp2 vob", &[(0.444, 0.0, "vob"), (0.21, 0.0, "vob")], Preset::Mp4H264, None, None, 0.0, "sound cut within a frame: more of it"),
    // What it leaves over there looks like a frame of another rate, or like other sound.
    ("mpeg2 60 2 open 25 6 mp2 vob", &[(1.204, 3.144, "vob"), (0.357, 0.0, "vob")], Preset::Mp4H264, None, None, 0.0, "sound cut within a frame: more of it"),
    // And AC-3, as a WAV.
    ("mpeg2 6 3 open 25 3 ac3 mpg", &[(0.865, 0.0, "mpg"), (0.847, 0.0, "ts")], Preset::Wav, None, None, 0.057, ""),
    // A picture before the first that says its time, at a key frame that is looked for.
    ("h264 6 1 open 24 4 - mpg", &[(0.209, 0.0, "mpg")], Preset::Mp4H264, Some(1.558), Some(3.435), 0.366, ""),
    // Sound under another name: "AC-3" in capitals, MP2 called MP3.
    ("hevc 15 0 open 30 6 ac3 mp4", &[(3.396, 0.0, "ts"), (0.84, 0.0, "mov")], Preset::Mp4H264, Some(0.756), None, 0.623, ""),
    ("hevc 250 1 - 30 6 mp2 mkv", &[(2.757, 0.0, "mp4"), (0.618, 0.0, "mkv"), (0.299, 0.0, "mkv")], Preset::Mp4H264, Some(0.25), None, 0.0, ""),
    // A rate only many pictures tell: their times are in milliseconds.
    ("hevc 30 2 open 24 3 - mkv", &[(1.143, 0.0, "mkv"), (0.279, 0.0, "ts")], Preset::WebmVp9, None, None, 1.051, ""),
    ("h264 24 0 open 15 6 mp3 flv", &[(4.415, 0.0, "flv"), (0.037, 0.0, "flv")], Preset::Mp4H264, Some(1.048), None, 0.67, ""),
    ("h264 30 3 open 25 4 - flv", &[], Preset::Mp4H264, None, Some(2.076), 1.932, ""),
    ("hevc10 15 2 - 25 3 opus mkv", &[(1.263, 0.0, "mp4"), (0.348, 1.155, "ts")], Preset::Mp4H264, None, Some(0.873), 0.192, ""),
    ("hevc 30 2 open 25 4 opus mp4", &[(0.017, 3.024, "ts")], Preset::Mp4H264, None, Some(2.769), 0.723, ""),
    ("h264 15 2 open 25 3 mp3 mkv", &[(0.983, 0.0, "mkv"), (0.688, 1.329, "mkv")], Preset::Mp4H264, Some(0.602), Some(0.947), 0.0, ""),
    // FFmpeg's decoder loses one frame in 16 here, with several threads.
    ("hevc 250 3 open 15 3 flac mkv", &[(0.973, 0.0, "mkv"), (0.785, 0.0, "mp4")], Preset::WebmVp9, Some(0.651), None, 0.0, ""),
    // AVIs, which only count their pictures: made out of other files, cut, and whole.
    ("mpeg1 24 2 - 24 4 flac mkv", &[(1.2, 0.0, "mkv"), (0.1, 0.0, "avi")], Preset::Mp4H264, None, None, 0.6, ""),
    ("mpeg1 250 1 - 24000/1001 3 vorbis mkv", &[(1.725, 1.139, "avi")], Preset::Gif, Some(0.623), Some(1.046), 0.256, ""),
    ("mpeg2 15 3 - 24 3 mp3 avi", &[(0.309, 2.123, "avi")], Preset::Mp4H264, Some(0.692), None, 1.391, ""),
    ("mpeg1 12 3 - 30000/1001 4 mp2 avi", &[(1.092, 2.847, "avi")], Preset::Gif, Some(1.801), Some(2.112), 1.354, ""),
    ("mpeg4 6 0 - 24 4 ac3 vob", &[(1.467, 0.0, "mp4"), (0.145, 0.0, "avi")], Preset::Gif, None, None, 1.208, ""),
    ("mpeg4 15 2 - 24000/1001 3 mp3 avi", &[], Preset::Mp4H264, Some(0.228), None, 0.0, "AVI: pictures not shown late"),
    ("mpeg4 15 2 - 25 3 mp2 ts", &[(0.7, 0.0, "ts")], Preset::Mp4H264, None, None, 0.9, ""),
    ("mpeg4 12 2 - 25 3 ac3 vob", &[], Preset::WebmVp9, Some(0.8), None, 0.9, ""),
    ("mpeg4 12 2 - 25 3 aac mp4", &[(0.6, 0.0, "mkv")], Preset::Mp4H264, None, None, 0.9, ""),
    // MP2 where its name is MP3's, AC-3 in a MOV, pictures only from a stream, and an end that
    // comes while the sound is hidden.
    ("h264 24 2 open 25 4 mp2 mp4", &[(0.5, 0.0, "mov")], Preset::Mp4H264, None, Some(1.1), 0.4, ""),
    ("mpeg2 12 2 - 25 4 mp2 mkv", &[(0.5, 0.0, "mp4"), (0.2, 0.0, "avi")], Preset::Mp4H264, None, Some(1.1), 0.4, ""),
    ("hevc 24 2 open 25 4 ac3 mp4", &[(0.5, 0.0, "mov")], Preset::Mp4H264, Some(0.3), None, 0.4, ""),
    ("h264 24 2 open 25 4 aac ts", &[(0.5, 0.0, "ts")], Preset::Gif, None, None, 0.4, ""),
    ("mpeg2 12 2 - 25 4 ac3 vob", &[(0.5, 0.0, "vob")], Preset::Gif, Some(0.4), Some(1.9), 0.4, ""),
    // An AVI whose H.264 is written as in MP4, and begins at a recovery point.
    ("h264 30 4 open 25 3 aac mov", &[(1.383, 0.0, "mov"), (0.01, 0.0, "mov"), (0.171, 0.0, "avi")], Preset::Mp4H264, None, None, 0.0, "AVI: made out of another file, the decoder's delay apart"),
    // The first packet of the sound is what a cut left of a frame, without a header.
    ("mpeg4 60 2 - 30 3 mp2 vob", &[(1.093, 0.0, "mov")], Preset::Wav, None, None, 0.258, ""),
    // A stream without a single stamp.
    ("mpeg1 15 0 - 24000/1001 6 - mpg", &[(1.008, 0.0, "avi"), (2.398, 0.0, "mpg")], Preset::Gif, None, None, 0.0, ""),
    // An AVI cut where a picture is missing after the first, without B-pictures: the first stays
    // at its time.
    ("h264 250 0 - 30 4 mp3 avi", &[(0.237, 0.0, "avi")], Preset::Mp4H264, None, None, 0.0, ""),
    ("h264 48 0 - 15 4 mp3 avi", &[(0.0, 2.204, "avi")], Preset::WebmVp9, None, None, 0.0, ""),
    // Stored without the order to show them in, or with the same time twice.
    ("h264 250 1 open 50 3 ac3 avi", &[(0.859, 0.0, "mp4")], Preset::Mp4H264, None, Some(0.845), 1.088, "AVI's stored times copied on: pictures not shown late, as in the AVI"),
    ("h264 60 1 open 15 6 ac3 mpg", &[(0.84, 0.0, "mov")], Preset::Mp4H264, None, None, 0.541, if cfg!(target_os = "linux") { "player: pictures stamped alike: FFmpeg keeps one of each, Captare both or the other" } else { "" }),
    // The key frame a recording begins with has no stamp.
    ("h264 6 4 - 24 4 - vob", &[(0.939, 2.643, "vob")], Preset::Mp4H264, None, None, 0.0, "FFmpeg leaves out pictures with broken stamps"),
    ("h264 24 1 - 25 4 mp2 vob", &[(2.482, 0.0, "vob"), (0.31, 0.0, "vob")], Preset::Mp4H264, None, None, 0.279, "sound cut within a frame: more of it"),
    // What is left of a frame in front was counted for whole ones: the next stamp is right.
    ("mpeg2 12 3 - 30000/1001 6 mp2 vob", &[(2.966, 0.0, "vob")], Preset::Mp4H264, None, None, 0.0, "sound cut within a frame: more of it"),
    ("mpeg2 30 2 - 24000/1001 3 mp2 avi", &[(1.45, 0.0, "vob"), (0.211, 0.0, "avi")], Preset::WebmVp9, None, None, 0.177, "pictures nearer to their sound"),
    // Windows gives a picture after a seek no time, and shows one that can't be decoded.
    ("h264 6 0 - 15 3 - ts", &[(1.184, 1.345, "mkv")], Preset::WebmVp9, Some(0.063), None, 0.608, ""),
    ("h264 12 1 open 60 3 ac3 mp4", &[(1.77, 1.22, "mkv")], Preset::Mp4H264, None, None, 0.0, ""),
    // A picture before the first stamp.
    ("mpeg2 60 4 - 50 3 - avi", &[(1.23, 1.673, "mpg")], Preset::Mp4H264, None, None, 0.119, ""),
    // What is left of a frame in front looks like several: the clock doesn't start again.
    ("mpeg2 250 2 - 24000/1001 4 mp2 mpg", &[(0.907, 0.0, "mpg"), (0.31, 0.0, "mpg"), (0.714, 0.0, "mpg")], Preset::Mp4H264, None, None, 0.0, "sound cut within a frame: more of it"),
    ("mpeg2 24 3 - 50 6 mp2 mpg", &[(2.44, 1.526, "mpg")], Preset::Gif, None, None, 0.185, ""),
    // Sound that other files have under other names, and what is none in a .ts.
    ("h264 250 1 - 30000/1001 3 pcm mkv", &[(1.631, 0.0, "mp4")], Preset::Wav, None, None, 0.2, ""),
    ("h264 30 1 - 50 3 ac3 mp4", &[(0.67, 0.0, "flv")], Preset::Mp4H264, None, None, 0.0, ""),
    ("hevc10 30 2 open 60 4 vorbis mkv", &[(1.083, 0.0, "ts")], Preset::Mp4H264, None, None, 1.301, ""),
    ("mpeg4 12 0 - 30 6 mp2 vob", &[(2.323, 0.0, "vob"), (1.579, 0.0, "vob"), (0.831, 0.0, "ts")], Preset::Mp4H264, None, Some(0.87), 0.0, ""),    // H.264 in an MPEG stream with sound, as a GIF: pictures stored before the first stamp are
    // not before the start.
    ("h264 60 3 open 25 6 ac3 mpg", &[(2.246, 2.076, "mpg")], Preset::Gif, None, None, 0.456, "player: as converted, FFmpeg leaves out pictures"),
    // H.264 open GOP in MP4 and MOV: the B-pictures after the first key frame that can't be
    // decoded still take their places.
    ("h264 60 2 open 25 4 - mpg", &[(0.416, 0.0, "mp4")], Preset::Mp4H264, None, Some(1.583), 0.0, ""),
    ("h264 12 3 open 30000/1001 4 ac3 mpg", &[(0.616, 0.0, "mov")], Preset::Mp4H264, None, Some(1.317), 2.817, "sound cut within a frame: nearer to the source's place"),
    // HEVC at 60 a second in 1/16000: steps of 256 and 272 ticks are no joined clips.
    ("hevc10 24 3 open 60 4 pcm mkv", &[(1.619, 1.548, "mp4")], Preset::Mp4H264, Some(0.752), None, 0.329, ""),
    // Matroska's own rate kept as it is.
    ("h264 6 2 open 60 6 opus mkv", &[(2.619, 0.0, "mkv"), (0.178, 0.0, "mp4")], Preset::Mp4H264, None, None, 1.109, ""),
    // The last picture of an MPEG stream lasts one frame.
    ("mpeg2 24 3 - 24000/1001 6 - ts", &[(2.365, 1.884, "ts"), (0.126, 0.0, "mkv"), (0.128, 0.0, "ts")], Preset::Mp4H264, Some(0.286), Some(1.588), 0.0, ""),
    // The player past an AVI's last picture shows that picture, as FFmpeg's does.
    ("mpeg4 12 3 - 24000/1001 3 mp3 avi", &[(0.53, 1.861, "avi"), (0.01, 0.0, "avi"), (0.269, 0.0, "avi")], Preset::Mp4H264, None, Some(1.235), 0.275, ""),    // H.264 copied out of an MP4 into a .vob as it is stored there: without its parameter sets
    // and start codes, nothing decodes it; lengths in it that look like an MPEG sequence header or
    // a parameter set are none.
    ("h264 60 1 open 30000/1001 6 mp3 mp4", &[(2.841, 0.0, "vob")], Preset::Mp4H264, None, Some(1.087), 1.193, "no key frame: FFmpeg writes only the sound"),
    ("h264 24 3 - 24 4 ac3 mp4", &[(0.451, 2.7, "vob")], Preset::Mp4H264, None, None, 1.668, "no key frame: FFmpeg writes only the sound"),
    // HEVC whose first key frame's times came out of order through Matroska: the leading pictures
    // are counted by their kind, and the next key frame begins no other clip.
    ("hevc 30 4 open 24 6 - mkv", &[(2.183, 2.455, "mkv"), (0.756, 1.251, "mp4")], Preset::Mp4H264, None, None, 0.0, ""),
    // H.264 stamped one picture in three, cut twice: the stamps say it lasts 0.02 s, which doesn't
    // end it after a seek.
    ("h264 60 1 open 50 4 - mpg", &[(2.285, 0.0, "vob"), (0.411, 1.279, "mpg")], Preset::Mp4H264, Some(0.176), None, 0.0, ""),
    ("h264 15 4 - 25 6 - mpg", &[(1.198, 0.0, "mpg"), (1.628, 0.0, "mpg")], Preset::Gif, None, None, 1.582, if cfg!(windows) { "H.264 stamped one picture in three: both guess the times between, a picture apart" } else { "" }),
    // MPEG-4 copied into a .vob through an AVI: its rate from 5 s of stamps, as FFmpeg's, not
    // from 20 steps.
    ("mpeg4 6 2 - 30000/1001 3 ac3 vob", &[(0.779, 0.0, "avi"), (0.584, 0.0, "vob")], Preset::Mp4H264, None, None, 0.516, ""),
    // AC-3 torn by a cut into an .mpg, then copied into an .mkv.
    ("mpeg2 15 4 - 30 6 ac3 mpg", &[(4.003, 0.0, "mpg"), (0.46, 0.0, "mkv")], Preset::Mp4H264, None, None, 0.0, "sound cut within a frame: more of it"),
    ("h264 24 4 open 15 3 ac3 avi", &[(1.31, 1.51, "avi"), (0.165, 1.184, "mov")], Preset::Mp4H264, None, Some(0.635), 0.513, if cfg!(target_os = "linux") { "no times to show the pictures at: both guess, a picture apart" } else { "AVI's stored times copied on: pictures not shown late, as in the AVI" }),
    // MPEG-4 with B-pictures in a MOV: FFmpeg's seek goes by decoding time to the key frame after
    // the place and loses the B-pictures shown before it.
    ("mpeg4 12 4 - 24 6 mp3 mov", &[], Preset::WebmVp9, None, None, 5.093, "player: FFmpeg's seek lands on a later key frame; read from the start, the same"),
    ("mpeg4 6 4 - 24 6 pcm mov", &[], Preset::Mp4H264, None, None, 3.656, "player: FFmpeg's seek lands on a later key frame; read from the start, the same"),
    ("mpeg4 15 4 - 30000/1001 6 mp3 mov", &[], Preset::Gif, Some(0.39), None, 2.292, "FFmpeg's seek lands on a later key frame; read from the start, the same"),
    // MPEG-2 without sound copied out of an AVI into a .vob: its key frame has no stamp, the
    // pictures after it the AVI's decoding times; the player starts at the first picture.
    ("mpeg2 24 2 - 30000/1001 3 - avi", &[(0.653, 0.0, "avi"), (0.836, 0.0, "vob")], Preset::Wav, None, None, 0.0, ""),
    // H.264 copied from an MPEG stream on into a MOV and a Matroska file, some pictures stamped
    // alike.
    ("h264 12 2 - 15 6 - mpg", &[(1.468, 0.0, "mpg"), (2.933, 0.0, "mov"), (0.118, 0.0, "mkv")], Preset::Mp4H264, None, None, 0.0, "pictures stamped alike: FFmpeg keeps one of each, Captare both or the other"),
    ("h264 12 2 open 24000/1001 6 ac3 vob", &[(1.153, 0.0, "vob"), (1.658, 0.0, "mp4")], Preset::Mp4H264, None, Some(1.701), 0.311, "pictures stamped alike: FFmpeg keeps one of each, Captare both or the other"),
    // MPEG-2 through an AVI into an .mpg: timed by its header's rate, FFmpeg by its guess.
    ("mpeg2 15 3 - 24000/1001 4 ac3 ts", &[(2.251, 1.646, "avi"), (0.138, 1.353, "mpg")], Preset::Mp4H264, None, None, 0.839, "MPEG-1/2: the rate its header says; FFmpeg's guess from the stamps wanders"),
    // AC-3 copied from a .vob into a MOV, one frame stamped a tick long before the edit's start.
    ("mpeg4 24 3 - 25 4 ac3 vob", &[(2.293, 0.0, "mov")], Preset::Wav, None, None, 0.0, "sound stamped over itself before the edit: Captare goes by the stamps, FFmpeg counts samples"),
    // MPEG-4 through .vob files into an AVI with a fine clock, two pictures a tick apart.
    ("mpeg4 12 4 - 30000/1001 6 - vob", &[(0.637, 0.0, "vob"), (3.2, 1.357, "avi")], Preset::Gif, None, None, 0.266, "pictures stamped alike: FFmpeg keeps one of each, Captare both or the other"),
    // MPEG-4 from AVIs into a .vob, pairs of pictures with one stamp.
    ("mpeg4 250 3 - 30000/1001 6 mp2 avi", &[(3.158, 0.0, "avi"), (1.033, 1.277, "vob")], Preset::Mp4H264, None, None, 0.49, "pictures stamped alike: FFmpeg keeps one of each, Captare both or the other"),
    // MPEG-1 in an AVI that begins with B-pictures whose earlier picture was cut away.
    ("mpeg1 12 4 - 24000/1001 3 mp3 avi", &[(0.938, 1.877, "avi"), (0.325, 0.0, "avi")], Preset::WebmVp9, Some(0.178), None, 1.027, "AVI: FFmpeg's seek shows a B-picture whose earlier picture was cut away; read from the start, it leaves it out too"),
    // MP2 copied from an .mpg into an .mkv: torn pieces, then three frames with one stamp; the
    // sound keeps to the stamps after them, as FFmpeg's.
    // (On Linux GStreamer's decoder lays the frames end to end, the sound starting where the first
    // whole frame is.)
    ("mpeg1 30 0 - 30 6 mp2 mpg", &[(1.764, 2.441, "mkv")], Preset::Mp4H264, None, None, 1.086, if cfg!(target_os = "linux") { "sound cut within a frame: nearer to the source's place" } else { "" }),
    // AC-3 torn by cuts through a .vob, in an .mkv with no key frame left.
    ("mpeg2 250 2 - 50 4 ac3 ts", &[(1.08, 0.0, "vob"), (1.374, 0.0, "mkv")], Preset::Mp4H264, None, None, 0.0, "sound cut within a frame: more of it"),
    // H.264 from a .ts into an FLV, a key frame with its own parameter sets after a delimiter.
    ("h264 60 0 open 30000/1001 3 - ts", &[(1.798, 1.114, "flv")], Preset::Gif, None, None, 0.0, ""),
    // H.264 with B-pictures copied from an AVI into a MOV, with only the times they are stored at.
    ("h264 30 2 - 24 3 mp2 avi", &[(0.219, 0.0, "mov")], Preset::Gif, None, None, 1.155, "AVI's stored times copied on: pictures not shown late, as in the AVI"),
    ("h264 30 2 - 24 3 mp2 avi", &[(0.219, 0.0, "mov")], Preset::Mp4H264, None, None, 1.155, "AVI's stored times copied on: pictures not shown late, as in the AVI"),
    // MPEG-1 in an AVI without sound beginning with B-pictures whose earlier picture was cut away.
    ("mpeg1 24 4 - 24000/1001 6 - avi", &[(4.653, 1.254, "avi")], Preset::Gif, None, None, 0.668, "AVI: pictures not shown late"),
    // MPEG-2 cut three times through .mpg and .vob files, MP2 torn.
    ("mpeg2 12 4 - 30000/1001 4 mp2 mpg", &[(2.199, 0.0, "mpg"), (0.275, 0.0, "vob"), (0.009, 0.0, "mpg")], Preset::Mp4H264, None, None, 0.054, "MPEG-1/2: the rate its header says; FFmpeg's guess from the stamps wanders"),
    // H.264 in an .mpg stamped one picture in thirteen, from a place.
    ("h264 12 4 - 30000/1001 4 - mpg", &[(1.801, 1.408, "mpg")], Preset::Gif, Some(0.41), None, 0.754, "H.264 stamped one picture in three: both guess the times between, a picture apart"),
    // FLAC copied from an AVI into an AVI, which then has a clock of bytes.
    ("mpeg1 15 0 - 30 4 flac mkv", &[(1.869, 0.0, "avi"), (0.03, 0.0, "avi")], Preset::Wav, None, None, 0.0, ""),
    ("mpeg1 15 0 - 30 4 flac mkv", &[(1.869, 0.0, "avi"), (0.03, 0.0, "avi")], Preset::Wav, Some(1.289), None, 0.0, "AVI: FLAC on a clock of bytes: FFmpeg's seek goes by bytes, Captare's by the blocks"),
    // An AVI's stored times copied into an MP4 that hides its first pictures by its edit list.
    ("h264 30 4 open 60 4 mp2 avi", &[(0.977, 0.0, "mp4")], Preset::Gif, Some(1.909), None, 0.0, "AVI's stored times copied on: pictures not shown late, as in the AVI"),
    // Windows' reader of Matroska gives the first picture a millisecond early.
    ("h264 60 3 open 30000/1001 4 mp2 ts", &[(1.121, 0.0, "mkv")], Preset::Mp4H264, None, None, 0.0, ""),
    // H.264 in an .mpg whose first packet after a cut has a decoding time from before it.
    ("h264 12 4 open 60 4 mp2 mpg", &[(2.207, 0.0, "mpg")], Preset::Mp4H264, Some(0.068), Some(0.857), 0.0, "H.264 in an MPEG stream, first pictures unstamped: FFmpeg shows them from the start, Captare by the stamps"),
];

/// What is left of a recording cut after its last key frame may still say it has pictures, with
/// none stored: said in plain words also without the system's decoders, which are not asked then.
#[test]
fn nothing_left_of_the_pictures_is_said_plainly() {
    let Some(ff) = ffmpeg().map(RefFfmpeg::without_avx512) else { return };
    type Cuts<'a> = &'a [(f64, f64, &'a str)];
    let files: [(&str, Cuts); 2] = [("hevc10 250 2 open 24 6 ac3 ts", &[(0.945, 0.0, "ts"), (1.044, 0.0, "ts")]), ("h264 60 2 - 24 6 mp3 flv", &[(2.667, 2.089, "flv"), (0.063, 0.0, "flv")])];
    for (made, cuts) in files {
        let w: Vec<&str> = made.split(' ').collect();
        let source = Source { codec: w[0], gap: w[1], back: w[2], open: w[3] == "open", rate: w[4], secs: w[5], audio: w[6], end: w[7] };
        let mut how = Vec::new();
        let mut file = encode(&ff, &source, &mut how).unwrap_or_else(|| panic!("{how:?}"));
        for (i, (from, kept, end)) in cuts.iter().enumerate() {
            let out = ff.path(&format!("{}.{end}", i + 1));
            cut(&ff, &file, &out, *from, *kept, &mut how).unwrap_or_else(|| panic!("{how:?}"));
            file = out;
        }
        for hidden in ["", "vp9,hevc,av1,vp8,h264"] {
            let e = crate::decode::lacking::without(hidden, || convert(Path::new(&file), Path::new(&ff.path("o.mp4")), &Options::new(Preset::Mp4H264), &mut |_| {}, &AtomicBool::new(false)));
            let e = format!("{:#}", e.expect_err(&how.join("; ")));
            assert!(e.starts_with("no pictures in the chosen part of "), "{made}, hiding {hidden:?}: {e}");
        }
    }
}

/// A recording cut after its last key frame has nothing to show, which is said in plain words.
#[test]
fn no_key_frame_is_no_pictures() {
    let Some(ff) = ffmpeg().map(RefFfmpeg::without_avx512) else { return };
    for (codec, end) in [("h264", "ts"), ("hevc", "ts"), ("hevc10", "ts"), ("mpeg2", "ts"), ("mpeg4", "ts"), ("h264", "vob"), ("mpeg2", "vob")] {
        for audio in ["", "ac3"] {
            let mut how = Vec::new();
            let source = Source { codec, rate: "30", secs: "4", gap: "60", back: "2", open: true, audio, end };
            let file = encode(&ff, &source, &mut how).unwrap();
            let out = ff.path(&format!("late.{end}"));
            // (The last picture of all may be a key frame.)
            if audio.is_empty() {
                cut(&ff, &file, &out, 2.6, 0.9, &mut how).unwrap();
            } else {
                // A recording that begins there: a piece of the file.
                let all = std::fs::read(&file).unwrap();
                let pack = if end == "ts" { 188 } else { 2048 };
                let tables = if end == "ts" { 188 * 3 } else { 0 };
                std::fs::write(&out, [&all[..tables], &all[all.len() * 3 / 4 / pack * pack..all.len() * 7 / 8 / pack * pack]].concat()).unwrap();
            }
            let e = convert(Path::new(&out), Path::new(&ff.path("o.mp4")), &Options::new(Preset::Mp4H264), &mut |_| {}, &AtomicBool::new(false)).expect_err(&how.join("; "));
            let e = format!("{e:#}");
            assert!(e.starts_with("no pictures in the chosen part of "), "{codec} {audio} .{end}: {e}");
        }
    }
}

#[test]
fn cut_files_of_every_kind_are_as_meant() {
    let Some(ff) = ffmpeg().map(RefFfmpeg::without_avx512) else { return };
    let only = std::env::var("CAPTARE_CONVERT_CASE").unwrap_or_default();
    let mut bad = Vec::new();
    for (n, (made, cuts, preset, from, to, play, known)) in RECIPES.iter().enumerate() {
        if !only.is_empty() && only != n.to_string() {
            continue;
        }
        let w: Vec<&str> = made.split(' ').collect();
        let source = Source { codec: w[0], gap: w[1], back: w[2], open: w[3] == "open", rate: w[4], secs: w[5], audio: w[6], end: w[7] };
        let mut how = Vec::new();
        let first = encode(&ff, &source, &mut how).unwrap_or_else(|| panic!("{how:?}"));
        let mut file = first.clone();
        for (i, (from, kept, end)) in cuts.iter().enumerate() {
            let out = ff.path(&format!("{}.{end}", i + 1));
            cut(&ff, &file, &out, *from, *kept, &mut how).unwrap_or_else(|| panic!("{how:?}"));
            file = out;
        }
        let m = Made { how, pictures: gray(&ff, &first), sound: if w[6] == "-" { Vec::new() } else { heard(&ff, &first).0 }, rate: number(w[4]), file, first, preset: *preset, from: *from, to: *to, play: *play };
        match check(&ff, &m, &format!("{n} ({made})"), std::env::var("CAPTARE_RECIPE_MORE").is_ok()) {
            None if known.is_empty() => {}
            Some((_, Some(why))) if why == *known => {}
            None => bad.push(format!("{n} ({made}): the same, not \"{known}\"")),
            Some((text, why)) => bad.push(format!("{text}\n    known as {why:?}, meant to be \"{known}\"")),
        }
    }
    assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n"));
}
