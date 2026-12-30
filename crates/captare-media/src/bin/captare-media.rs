//! The captare-media program: Captare runs it for what needs the system's decoders or the
//! C codec libraries (playback, thumbnails, recording, conversion), so Captare itself stays
//! small and a crash in a codec never takes it down.
//!
//! Every command reads only the files named on its command line and writes only the output
//! named there, or standard output. Messages go to standard error.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use anyhow::{Context, Result, bail};

const USAGE: &str = "captare-media - Captare's media helper

Usage:
  captare-media pictures --from SECS --size WxH --fps F INPUT   BGRA pictures to stdout
  captare-media picture --at SECS --width W INPUT               one RGBA picture to stdout (8-byte size header)
  captare-media still --max-pixels N INPUT                      an AVIF/HEIF/JPEG XL picture as BGRA to stdout (8-byte size header)
  captare-media probe INPUT                                     key=value lines: duration, width, height, fps, codec, audio
  captare-media sound --from SECS INPUT                         48 kHz stereo s16le to stdout
                       Linux: --play 1 plays it on the default output instead
  captare-media record --source dda|gdi|window|blank [--output-index N] [--window HANDLE] --rect X,Y,W,H --fps F --cursor 0|1
                       --encoder x264|x265|vp9|nvidia|amd|intel --codec h264|hevc --quality Q
                       --format mp4|mp4-faststart|mkv|webm|lossless [--scale 1-4] [--scale-filter sharp|smooth] OUTPUT
                                                                stops on q or the end of stdin
                       Linux: --source x11 [--display D] --rect X,Y,W,H, or --source pipewire
                       --pipewire-fd N --pipewire-node N --frame WxH [--rect X,Y,W,H]; encoders
                       x264|x265|vp9; [--sound-system RAW] [--sound-mic RAW]: f32le 48 kHz stereo; [--sound-system-device NAME]
                       [--sound-system-volume 0-4] [--sound-system-off 1], the same for --sound-mic-;
                       --source blank records the sound with black pictures
  captare-media animate --format gif|apng|webp --fps F [--scale 1-4] [--scale-filter sharp|smooth] --output OUTPUT INPUT
                                                                a lossless recording to an animation
  captare-media encode --output OUTPUT.mp4 INPUT                  a lossless recording to an H.264 MP4
  captare-media convert --preset mp4-h264|mp4-h265|webm-vp9|webm-av1|gif|webp|apng|mp3|opus|wav
                        --quality Q [--fps F] [--width W] [--start S] [--end E] --output OUTPUT -- INPUT
                                                                a video or sound converted; progress on stdout
                                                                as ffmpeg's -progress pipe:1 (out_time_us=, progress=)
  captare-media mux-sound --video V --track PATH:f32le|f64le|s16le|s24le|s32le:RATE:CHANNELS [--track ...]
                          --sound aac|opus [--faststart 1] [--sound-only 1] --output OUTPUT   a recording with its raw sound tracks added
  captare-media sounds                                          Linux: a line for each sound device: output or input, ID, name (tabs)
  captare-media cameras                                         a line for each webcam: ID, a tab, its name
  captare-media camera [--device ID] --width W                  its pictures to stdout: width, height (4 bytes each), BGRA;
                                                                stops on q or the end of stdin
  captare-media test-encoder --encoder nvidia|amd|intel --codec h264|hevc
  captare-media version
";

/// `--name value` pairs and the one positional argument.
struct Args {
    opts: Vec<(String, String)>,
    input: Option<PathBuf>,
}

impl Args {
    fn parse(rest: impl Iterator<Item = std::ffi::OsString>) -> Result<Args> {
        let mut it = rest.peekable();
        let (mut opts, mut input) = (Vec::new(), None);
        while let Some(a) = it.next() {
            let s = a.to_string_lossy().into_owned();
            if let Some(name) = s.strip_prefix("--") {
                if name.is_empty() {
                    // Everything after `--` is the input, even a name starting with `-`.
                    input = it.next().map(PathBuf::from);
                    break;
                }
                let v = it.next().with_context(|| format!("--{name} needs a value"))?;
                opts.push((name.to_string(), v.to_string_lossy().into_owned()));
            } else if input.is_none() {
                input = Some(PathBuf::from(a));
            } else {
                bail!("unexpected argument {s}");
            }
        }
        Ok(Args { opts, input })
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.opts.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    fn num(&self, name: &str, default: f64) -> Result<f64> {
        match self.get(name) {
            Some(v) => v.parse::<f64>().ok().filter(|x| x.is_finite()).with_context(|| format!("--{name}: {v} is not a number")),
            None => Ok(default),
        }
    }

    fn input(&self) -> Result<&PathBuf> {
        let p = self.input.as_ref().context("no input file")?;
        if !p.is_file() {
            bail!("{} does not exist", p.display());
        }
        Ok(p)
    }
}

fn size(s: &str) -> Result<(u32, u32)> {
    let (w, h) = s.split_once('x').with_context(|| format!("--size {s}: want WxH"))?;
    let (w, h): (u32, u32) = (w.parse()?, h.parse()?);
    if !(1..=16384).contains(&w) || !(1..=16384).contains(&h) {
        bail!("--size {s}: out of range");
    }
    Ok((w, h))
}

/// The reader of our output went away (the player stopped): not an error.
fn gone(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.downcast_ref::<std::io::Error>().is_some_and(|io| io.kind() == std::io::ErrorKind::BrokenPipe))
}

/// Stop when Captare sends `q` (as it did to ffmpeg) or closes standard input; a digit
/// switches the `sound` sources (system, microphone): bit 0 and bit 1 say which are on.
/// `s` and `m` switch both on and off: an app still running after a package update sends
/// them to the newer helper.
fn on_keys(stop: &'static AtomicBool, sound: Option<&'static [AtomicBool; 2]>) {
    std::thread::spawn(move || {
        use std::io::Read;
        let mut b = [0u8; 1];
        let mut input = std::io::stdin();
        loop {
            match input.read(&mut b) {
                Ok(1) if b[0] != b'q' => {
                    let bits = match b[0] {
                        b'0'..=b'3' => b[0] - b'0',
                        b's' => 3,
                        b'm' => 0,
                        _ => continue,
                    };
                    for (i, on) in sound.into_iter().flatten().enumerate() {
                        on.store(bits & (1 << i) != 0, std::sync::atomic::Ordering::SeqCst);
                    }
                }
                _ => break,
            }
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
    });
}

#[cfg(windows)]
fn vendor(name: &str) -> Result<captare_media::win::mft::Vendor> {
    use captare_media::win::mft::Vendor;
    Ok(match name {
        "nvidia" => Vendor::Nvidia,
        "amd" => Vendor::Amd,
        "intel" => Vendor::Intel,
        other => bail!("unknown hardware encoder {other}"),
    })
}

#[cfg(windows)]
fn record(args: &Args) -> Result<()> {
    use captare_media::capture::Source;
    use captare_media::encode::{Container, Encoder, Kind, Settings};
    use captare_media::record::{Format, Output, Upscale};
    let rect: Vec<i64> = args.get("rect").context("--rect is needed")?.split(',').map(|v| v.trim().parse::<i64>()).collect::<Result<_, _>>().context("--rect X,Y,W,H")?;
    let [x, y, w, h] = rect[..] else { bail!("--rect X,Y,W,H") };
    if !(2..=16384).contains(&w) || !(2..=16384).contains(&h) {
        bail!("--rect: bad size {w}x{h}");
    }
    let (x, y, w, h) = (x as i32, y as i32, w as u32, h as u32);
    let source = match args.get("source").unwrap_or("dda") {
        "dda" => Source::Dda { output: args.num("output-index", 0.0)? as u32, x, y, w, h },
        "gdi" => Source::Gdi { x, y, w, h },
        "window" => Source::Window { hwnd: args.get("window").and_then(|v| v.parse().ok()).context("--window is needed")?, w, h },
        "blank" => Source::Blank { w, h },
        other => bail!("unknown source {other}"),
    };
    let fps = args.num("fps", 30.0)?.round() as u32;
    if !(1..=240).contains(&fps) {
        bail!("--fps: must be between 1 and 240");
    }
    let quality = args.num("quality", 23.0)?.clamp(0.0, 63.0) as u32;
    let format = match args.get("format").unwrap_or("mp4") {
        "mp4" => Format::Mp4 { faststart: false },
        "mp4-faststart" => Format::Mp4 { faststart: true },
        "mkv" => Format::Matroska,
        "webm" => Format::WebM,
        "lossless" => Format::Lossless,
        other => bail!("unknown format {other}"),
    };
    let output = args.input.clone().context("no output file")?;
    let up = Upscale::parse(&|n| args.get(n).map(str::to_string))?;
    let (ow, oh) = up.video_size(w, h);
    let hevc = args.get("codec") == Some("hevc");
    let encoder = if format == Format::Lossless {
        None
    } else {
        let name = args.get("encoder").unwrap_or("x264");
        let kind = match name {
            "x264" | "x265" => if hevc { Kind::X265 } else { Kind::X264 },
            "vp9" => Kind::Vp9,
            hw => Kind::Hardware(vendor(hw)?),
        };
        if format == Format::WebM && kind != Kind::Vp9 {
            bail!("WebM takes VP9 only");
        }
        // Captare's settings: x264/x265 veryfast with a keyframe every two seconds; VP9
        // realtime at cpu-used 8 with libvpx's own keyframe distance.
        let s = Settings {
            kind,
            width: ow,
            height: oh,
            fps,
            quality,
            preset: "veryfast".into(),
            realtime: true,
            cpu_used: 8,
            gop: if kind == Kind::Vp9 { None } else { Some((fps * 2).max(2)) },
            container: Container::of(format),
        };
        Some(if hevc { Encoder::new_hevc(&s)? } else { Encoder::new(&s)? })
    };
    let out = Output::scaled(&output, format, w, h, up, fps, encoder)?;
    static STOP: AtomicBool = AtomicBool::new(false);
    on_keys(&STOP, None);
    // Captare lines the sound up with the first picture: its time on the clock every program
    // shares (std's `Instant` can't be passed on).
    let mut started = || {
        let mut now = 0i64;
        // SAFETY: `now` is written.
        let _ = unsafe { windows::Win32::System::Performance::QueryPerformanceCounter(&mut now) };
        let mut o = std::io::stdout();
        let _ = writeln!(o, "recording {now}").and_then(|()| o.flush());
    };
    let (n, failed) = captare_media::capture::record(&source, args.get("cursor") != Some("0"), out, &STOP, &mut started)?;
    // Told also before an error: after a pause, Captare makes this part's sound this long.
    eprintln!("captare-media: {n} pictures recorded");
    match failed {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

#[cfg(target_os = "linux")]
fn record(args: &Args) -> Result<()> {
    let cli = captare_media::linux::capture::Cli::parse(&|n| args.get(n).map(str::to_string))?;
    let output = args.input.clone().context("no output file")?;
    static STOP: AtomicBool = AtomicBool::new(false);
    static SOUND: [AtomicBool; 2] = [AtomicBool::new(true), AtomicBool::new(true)];
    for s in &cli.sound {
        SOUND[s.sound as usize].store(!s.off, std::sync::atomic::Ordering::SeqCst);
    }
    on_keys(&STOP, Some(&SOUND));
    let n = captare_media::linux::capture::record(&cli, &output, &STOP, &SOUND)?;
    eprintln!("captare-media: {n} pictures recorded");
    Ok(())
}

/// A lossless recording to an H.264 MP4 (x264, CRF 23, veryfast, a keyframe every two
/// seconds): what is kept when an animation can't be made from it.
fn encode_lossless(input: &std::path::Path, output: &std::path::Path) -> Result<u64> {
    use captare_media::encode::{Container, Encoder, Kind, Settings};
    use captare_media::lossless::LosslessReader;
    use captare_media::record::{Format, Output};
    let mut r = LosslessReader::open(input)?;
    let (w, h) = (r.width & !1, r.height & !1);
    if w < 2 || h < 2 {
        bail!("the recording is too small");
    }
    let fps = (r.rate.num as f64 / r.rate.den as f64).round().clamp(1.0, 240.0) as u32;
    let format = Format::Mp4 { faststart: true };
    let s = Settings {
        kind: Kind::X264,
        width: w,
        height: h,
        fps,
        quality: 23,
        preset: "veryfast".into(),
        realtime: false,
        cpu_used: 0,
        gop: Some((fps * 2).max(2)),
        container: Container::of(format),
    };
    let mut out = Output::new(output, format, w, h, fps, Some(Encoder::new(&s)?))?;
    let (sw, stride, full_height) = (r.width as usize * 4, w as usize * 4, r.height == h);
    let mut cropped = Vec::with_capacity(stride * h as usize);
    let result = (|| -> Result<u64> {
        while let Some((px, pts)) = r.next()? {
            let px = if sw == stride && full_height {
                px
            } else {
                cropped.clear();
                for row in px.chunks_exact(sw).take(h as usize) {
                    cropped.extend_from_slice(&row[..stride]);
                }
                &cropped[..]
            };
            out.write(px, pts)?;
        }
        out.finish()
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(output);
    }
    result
}

fn run() -> Result<()> {
    let mut argv = std::env::args_os().skip(1);
    let cmd = argv.next().map(|c| c.to_string_lossy().into_owned()).unwrap_or_default();
    let args = Args::parse(argv)?;
    let stop = AtomicBool::new(false);
    let stdout = std::io::stdout();
    match cmd.as_str() {
        "pictures" => {
            let size = size(args.get("size").context("--size is needed")?)?;
            let mut out = stdout.lock();
            captare_media::play::pictures(args.input()?, args.num("from", 0.0)?.max(0.0), size, args.num("fps", 25.0)?, &stop, &mut |px| out.write_all(px).is_ok())?;
            out.flush().ok();
        }
        "picture" => {
            let width = args.num("width", 512.0)?.clamp(16.0, 7680.0) as u32;
            let Some((w, h, px)) = captare_media::play::picture_at(args.input()?, args.num("at", 0.0)?.max(0.0), width)? else { bail!("no picture there") };
            let mut out = stdout.lock();
            out.write_all(&w.to_le_bytes())?;
            out.write_all(&h.to_le_bytes())?;
            out.write_all(&px)?;
            out.flush()?;
        }
        "still" => {
            let max = args.num("max-pixels", 0.0)?;
            if !(1.0..=(1u64 << 40) as f64).contains(&max) {
                bail!("--max-pixels is needed");
            }
            let (w, h, px) = captare_media::still::decode(args.input()?, max as u64)?;
            let mut out = stdout.lock();
            out.write_all(&w.to_le_bytes())?;
            out.write_all(&h.to_le_bytes())?;
            out.write_all(&px)?;
            out.flush()?;
        }
        "probe" => {
            // For the files our own demuxers don't read: the system's decoders.
            let r = captare_media::decode::Reader::open(args.input()?, true, true)?;
            let mut out = stdout.lock();
            writeln!(out, "duration={}", r.duration.unwrap_or(0.0))?;
            if let Some(v) = &r.video {
                let fps = v.fps.filter(|f| f.1 > 0).map(|(n, d)| n as f64 / d as f64).unwrap_or(0.0);
                writeln!(out, "width={}\nheight={}\nfps={fps}\ncodec={}", v.width, v.height, v.codec)?;
            } else if let Some(a) = &r.audio {
                writeln!(out, "codec={}", a.codec)?;
            }
            writeln!(out, "audio={}", u8::from(r.audio.is_some()))?;
        }
        #[cfg(target_os = "linux")]
        "sound" if args.num("play", 0.0)? != 0.0 => {
            let mut out = captare_media::linux::speaker::Speaker::open()?;
            captare_media::play::sound(args.input()?, args.num("from", 0.0)?.max(0.0), &stop, &mut out)?;
            out.finish()?;
        }
        "sound" => {
            let mut out = std::io::BufWriter::with_capacity(1 << 16, stdout.lock());
            match captare_media::play::sound(args.input()?, args.num("from", 0.0)?.max(0.0), &stop, &mut out) {
                Err(e) if !gone(&e) => return Err(e),
                _ => {}
            }
        }
        #[cfg(any(windows, target_os = "linux"))]
        "record" => record(&args)?,
        #[cfg(windows)]
        "test-encoder" => captare_media::capture::test_encoder(vendor(args.get("encoder").unwrap_or(""))?, args.get("codec") == Some("hevc"))?,
        "animate" => {
            use captare_media::animate::{Animation, animate};
            let kind = match args.get("format").unwrap_or("gif") {
                "gif" => Animation::Gif,
                "apng" => Animation::Apng,
                "webp" => Animation::Webp,
                other => bail!("unknown animation format {other}"),
            };
            let output = PathBuf::from(args.get("output").context("--output is needed")?);
            let up = captare_media::record::Upscale::parse(&|n| args.get(n).map(str::to_string))?;
            animate(args.input()?, &output, kind, args.num("fps", 10.0)?.round().clamp(1.0, 50.0) as u32, up)?;
        }
        "convert" => {
            use captare_media::convert::{Options, Preset, convert};
            let preset = args.get("preset").context("--preset is needed")?;
            let mut o = Options::new(Preset::from_name(preset).with_context(|| format!("unknown preset {preset}"))?);
            o.quality = args.num("quality", 23.0)?.clamp(0.0, 51.0) as u32;
            let opt = |name: &str| -> Result<Option<f64>> { args.get(name).map(|_| args.num(name, 0.0)).transpose() };
            o.fps = opt("fps")?.map(|f| f.round().clamp(0.0, 1000.0) as u32);
            o.width = opt("width")?.map(|w| w.round().clamp(0.0, 100_000.0) as u32);
            o.start = opt("start")?;
            o.end = opt("end")?;
            let output = PathBuf::from(args.get("output").context("--output is needed")?);
            // Captare sends q to stop, as it did to ffmpeg; a closed stdin is not a stop here.
            static CANCEL: AtomicBool = AtomicBool::new(false);
            std::thread::spawn(|| {
                use std::io::Read;
                let mut b = [0u8; 1];
                while let Ok(1) = std::io::stdin().read(&mut b) {
                    if b[0] == b'q' {
                        CANCEL.store(true, std::sync::atomic::Ordering::Relaxed);
                        break;
                    }
                }
            });
            // ffmpeg's -progress pipe:1 lines, at most every half second, then progress=end.
            let mut out = stdout.lock();
            let mut last = None::<std::time::Instant>;
            let mut report = |secs: f64| {
                if last.is_none_or(|t| t.elapsed() >= std::time::Duration::from_millis(500)) {
                    last = Some(std::time::Instant::now());
                    let _ = writeln!(out, "out_time_us={}\nprogress=continue", (secs.max(0.0) * 1e6).round() as i64);
                    let _ = out.flush();
                }
            };
            convert(args.input()?, &output, &o, &mut report, &CANCEL)?;
            let mut out = stdout.lock();
            let _ = writeln!(out, "progress=end");
            let _ = out.flush();
        }
        "encode" => {
            let output = PathBuf::from(args.get("output").context("--output is needed")?);
            let n = encode_lossless(args.input()?, &output)?;
            eprintln!("captare-media: {n} pictures encoded");
        }
        "mux-sound" => {
            use captare_media::soundmux::{RawTrack, SampleFormat, Sound, mux_sound};
            let video = PathBuf::from(args.get("video").context("--video is needed")?);
            let output = PathBuf::from(args.get("output").context("--output is needed")?);
            let mut tracks = Vec::new();
            for (_, t) in args.opts.iter().filter(|(n, _)| n == "track") {
                // PATH:fmt:rate:channels, split from the right (the path may hold colons)
                let mut it = t.rsplitn(4, ':');
                let (Some(ch), Some(rate), Some(f), Some(path)) = (it.next(), it.next(), it.next(), it.next()) else { bail!("--track {t}: want PATH:fmt:rate:channels") };
                let format = SampleFormat::from_name(f).with_context(|| format!("--track {t}: unknown sample format {f}"))?;
                tracks.push(RawTrack { path: PathBuf::from(path), format, rate: rate.parse().with_context(|| format!("--track {t}: bad rate"))?, channels: ch.parse().with_context(|| format!("--track {t}: bad channel count"))? });
            }
            let sound = match args.get("sound").unwrap_or("aac") {
                "aac" => Sound::Aac160k,
                "opus" => Sound::Opus128k,
                other => bail!("unknown sound codec {other}"),
            };
            mux_sound(&video, &tracks, &output, sound, args.get("faststart") == Some("1"), args.get("sound-only") == Some("1"), &stop)?;
        }
        #[cfg(target_os = "linux")]
        "sounds" => {
            let mut out = stdout.lock();
            let line = |s: &str| s.replace(['\t', '\r', '\n'], " ");
            for d in captare_media::linux::sounds::list()? {
                writeln!(out, "{}\t{}\t{}", if d.output { "output" } else { "input" }, line(&d.id), line(&d.name))?;
            }
        }
        #[cfg(any(windows, target_os = "linux"))]
        "cameras" => {
            let mut out = stdout.lock();
            let line = |s: &str| s.replace(['\t', '\r', '\n'], " ");
            for c in captare_media::camera::list()? {
                writeln!(out, "{}\t{}", line(&c.id), line(&c.name))?;
            }
        }
        #[cfg(any(windows, target_os = "linux"))]
        "camera" => {
            static STOP: AtomicBool = AtomicBool::new(false);
            on_keys(&STOP, None);
            let mut out = stdout.lock();
            let shown = captare_media::camera::run(args.get("device").unwrap_or(""), args.num("width", 640.0)?.clamp(16.0, 4096.0) as u32, &mut |w, h, px| {
                out.write_all(&w.to_le_bytes())?;
                out.write_all(&h.to_le_bytes())?;
                out.write_all(px)?;
                out.flush()?;
                Ok(!STOP.load(std::sync::atomic::Ordering::Relaxed))
            });
            match shown {
                Err(e) if !gone(&e) => return Err(e),
                _ => {}
            }
        }
        "version" => println!("captare-media {}", env!("CARGO_PKG_VERSION")),
        "" | "help" | "--help" | "-h" => print!("{USAGE}"),
        other => bail!("unknown command {other}\n\n{USAGE}"),
    }
    Ok(())
}

fn main() -> ExitCode {
    #[cfg(windows)]
    captare_media::stuck::watch();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("captare-media: {e:#}");
            // Nothing was found out about the encoder: the test is worth doing again.
            #[cfg(windows)]
            if e.is::<captare_media::win::mf::Unusable>() {
                return ExitCode::from(captare_media::win::mf::NO_MEDIA_FOUNDATION);
            }
            ExitCode::FAILURE
        }
    }
}
