//! Tools that need no app: QR codes, OCR, checksums, metadata and image operations.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use anyhow::{Context, anyhow, bail};
use captare_core::config::ImageFormat;
use image::RgbaImage;
use serde_json::json;

use super::run::load_config;
use super::{FilterArg, FormatArg, HashArgs, ImageCmd, MetadataCmd, OcrArgs, Out, QrCmd, is_dash, path_text, read_stdin, usage};
use crate::headless;

/// Largest image file read (decoding has its own pixel limits).
const MAX_IMAGE_FILE: u64 = 512 * 1024 * 1024;

/// Read a file (`-`: standard input), bounded.
fn read_input(p: &Path) -> anyhow::Result<Vec<u8>> {
    use std::io::Read;
    if is_dash(p) {
        return read_stdin(MAX_IMAGE_FILE);
    }
    let f = std::fs::File::open(p).with_context(|| format!("opening {}", p.display()))?;
    let mut buf = Vec::new();
    f.take(MAX_IMAGE_FILE + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX_IMAGE_FILE {
        bail!("{} is too large", p.display());
    }
    Ok(buf)
}

fn read_image(p: &Path) -> anyhow::Result<RgbaImage> {
    let bytes = read_input(p)?;
    captare_image::encode::decode(&bytes).with_context(|| format!("reading the image {}", p.display()))
}

/// The format for an output: `--format`, else the extension, else PNG.
fn output_format(output: &Path, format: Option<FormatArg>) -> anyhow::Result<ImageFormat> {
    if let Some(f) = format {
        return Ok(f.format());
    }
    if is_dash(output) {
        return Ok(ImageFormat::Png);
    }
    match output.extension() {
        Some(e) => headless::format_for_ext(&e.to_string_lossy()).ok_or_else(|| usage(format!("unknown image extension `.{}`; add --format", e.to_string_lossy()))),
        None => Ok(ImageFormat::Png),
    }
}

/// Write bytes to a file or standard output.
fn write_to(output: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    if is_dash(output) { super::write_binary_stdout(bytes) } else { headless::write_output(output, bytes) }
}

fn save_image(img: &RgbaImage, output: &Path, format: Option<FormatArg>, quality: Option<u8>, out: Out) -> anyhow::Result<()> {
    let mut config = load_config()?;
    if let Some(q) = quality {
        config.output.jpeg_quality = q;
    }
    let f = output_format(output, format)?;
    let bytes = headless::encode_as(img, &config, f)?;
    write_to(output, &bytes)?;
    if !is_dash(output) {
        if out.json {
            out.json(&json!({ "file": path_text(&std::path::absolute(output)?), "width": img.width(), "height": img.height(), "format": f.extension() }));
        } else {
            out.info(format!("Wrote {} ({}×{})", output.display(), img.width(), img.height()));
        }
    }
    Ok(())
}

pub fn qr(cmd: &QrCmd, out: Out) -> anyhow::Result<()> {
    match cmd {
        QrCmd::Encode { text, output, size, format } => {
            let text =
                if text == "-" { String::from_utf8(read_stdin(8 * 1024)?).context("QR text must be UTF-8")?.trim_end_matches(['\n', '\r']).to_string() } else { text.clone() };
            let img = captare_tools::qr::encode(&text, *size, [0, 0, 0, 255], [255, 255, 255, 255])?;
            let f = output_format(output, *format)?;
            let bytes = captare_image::encode::encode(&img, &captare_image::encode::EncodeOptions { format: f, ..Default::default() })?;
            write_to(output, &bytes)?;
            if out.json && !is_dash(output) {
                out.json(&json!({ "file": path_text(&std::path::absolute(output)?), "width": img.width(), "height": img.height() }));
            }
            Ok(())
        }
        QrCmd::Decode { file } => print_codes(captare_tools::qr::decode(&read_image(file)?), out),
        QrCmd::Scan => {
            let shots = grab_screen()?;
            print_codes(shots.iter().flat_map(|s| captare_tools::qr::decode(&s.image)).collect(), out)
        }
    }
}

fn print_codes(codes: Vec<String>, out: Out) -> anyhow::Result<()> {
    log::debug!("{} QR code(s) found", codes.len());
    if out.json {
        out.json(&codes);
    } else {
        for c in &codes {
            out.line(c);
        }
    }
    if codes.is_empty() {
        bail!("no QR code found");
    }
    Ok(())
}

/// Every monitor, with the configured backend (no app needed).
fn grab_screen() -> anyhow::Result<Vec<captare_capture::MonitorShot>> {
    let config = load_config()?;
    let c = captare_capture::Capturer::new(config.capture.backend).context("starting the capture backend")?;
    c.capture_monitors(false)
}

pub fn ocr(a: &OcrArgs, out: Out) -> anyhow::Result<()> {
    let config = load_config()?;
    if !captare_tools::ocr::engine_available(config.ocr.engine) {
        bail!("no text recognizer: install tesseract, or on Windows add an OCR language (Settings > Time & language)");
    }
    let img = match (&a.file, a.screen) {
        (Some(f), _) => read_image(f)?,
        (None, true) => captare_capture::stitch_all(&grab_screen()?),
        // Options without a file: nothing is piped in, so waiting for standard input would
        // only look stuck.
        (None, false) if std::io::IsTerminal::is_terminal(&std::io::stdin()) => {
            return Err(usage("give an image file, `-` for standard input, or --screen (`captare ocr` alone selects a region in the app)"));
        }
        (None, false) => read_image(Path::new("-"))?,
    };
    let langs = a.lang.clone().unwrap_or(config.ocr.languages.clone());
    if !captare_tools::ocr::valid_languages(&langs) {
        return Err(usage(format!("invalid language list `{langs}` (e.g. eng or eng+deu)")));
    }
    let text = captare_tools::ocr::recognize(&img, &config.ocr, &langs, a.single_line || config.ocr.single_line)?;
    log::info!("text recognized in {}×{}: {} characters", img.width(), img.height(), text.chars().count());
    if out.json {
        let windows = captare_tools::ocr::resolve(config.ocr.engine) == captare_core::config::OcrEngine::Windows;
        let (engine, languages) = if windows { ("windows", config.ocr.windows_language.clone()) } else { ("tesseract", langs) };
        out.json(&json!({ "text": text, "engine": engine, "languages": languages }));
    } else if !text.is_empty() {
        out.line(text);
    }
    Ok(())
}

pub fn hash(a: &HashArgs, out: Out) -> anyhow::Result<()> {
    let alg = a.algorithm.algorithm();
    let cancel = AtomicBool::new(false);
    let mut results = Vec::new();
    let mut mismatch = false;
    for f in &a.files {
        if !std::fs::metadata(f).is_ok_and(|m| m.is_file()) {
            bail!("{} is not a file", f.display());
        }
        let h = captare_tools::hash::hash_file(alg, f, &|_, _| {}, &cancel).with_context(|| format!("hashing {}", f.display()))?;
        let matches = a.check.as_deref().map(|c| captare_tools::hash::compare(c, &h));
        mismatch |= matches == Some(false);
        results.push((f, h, matches));
    }
    if out.json {
        let v: Vec<serde_json::Value> = results.iter().map(|(f, h, m)| json!({ "file": path_text(f), "algorithm": alg.name(), "hash": h, "matches": m })).collect();
        out.json(&v);
    } else {
        for (f, h, m) in &results {
            match m {
                None => out.line(format!("{h}  {}", f.display())),
                Some(true) => out.line(format!("{}: OK", f.display())),
                Some(false) => out.line(format!("{}: FAILED", f.display())),
            }
        }
    }
    if mismatch {
        bail!("checksum mismatch");
    }
    Ok(())
}

pub fn metadata(cmd: &MetadataCmd, out: Out) -> anyhow::Result<()> {
    use captare_image::metadata;
    match cmd {
        MetadataCmd::Show { file } => {
            let bytes = read_input(file)?;
            if !metadata::can_strip(&bytes) {
                bail!("{}: not a JPEG, PNG, WebP, HEIC, AVIF or TIFF image", file.display());
            }
            let r = metadata::inspect(&bytes);
            if out.json {
                out.json(&json!({ "file": path_text(file), "gps": r.gps, "camera": r.camera, "date": r.date, "author": r.author, "other": r.other, "unchecked": r.unchecked, "any": r.any() }));
            } else if r.any() {
                out.line(format!("{}: {}", file.display(), r.summary()));
            } else {
                out.line(format!("{}: no private metadata", file.display()));
            }
            Ok(())
        }
        MetadataCmd::Strip { file, output, in_place } => {
            let bytes = read_input(file)?;
            if !metadata::can_strip(&bytes) {
                bail!("{}: not a JPEG, PNG, WebP, HEIC, AVIF or TIFF image", file.display());
            }
            let had = metadata::inspect(&bytes);
            let clean = metadata::try_strip(&bytes).map_err(|e| anyhow!("{}: {e}", file.display()))?;
            let target = if *in_place {
                if is_dash(file) {
                    return Err(usage("--in-place needs a file, not standard input"));
                }
                file.clone()
            } else {
                output.clone().ok_or_else(|| usage("give -o FILE or --in-place"))?
            };
            if *in_place {
                // Keep the file's permissions.
                let mode = file_mode(file);
                captare_core::fsutil::atomic_write(file, &clean, mode)?;
                log::info!("{} replaced by a copy without metadata", file.display());
            } else {
                write_to(&target, &clean)?;
            }
            if out.json && !is_dash(&target) {
                out.json(&json!({ "file": path_text(&std::path::absolute(&target)?), "removed": had.any(), "summary": had.summary() }));
            } else if !is_dash(&target) {
                out.info(if had.any() { format!("Removed {} → {}", had.summary(), target.display()) } else { format!("No private metadata; wrote {}", target.display()) });
            }
            Ok(())
        }
    }
}

fn file_mode(p: &Path) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).map(|m| m.permissions().mode() & 0o777).unwrap_or(0o644)
    }
    #[cfg(not(unix))]
    {
        let _ = p;
        0o644
    }
}

fn filter(f: FilterArg) -> captare_image::ops::ResizeFilter {
    use captare_image::ops::ResizeFilter as R;
    match f {
        FilterArg::Nearest => R::Nearest,
        FilterArg::Bilinear => R::Bilinear,
        FilterArg::Bicubic => R::Bicubic,
        FilterArg::Lanczos => R::Lanczos,
    }
}

pub fn image(cmd: &ImageCmd, out: Out) -> anyhow::Result<()> {
    match cmd {
        ImageCmd::Convert { input, output, format, quality } => save_image(&read_image(input)?, output, *format, *quality, out),
        ImageCmd::Resize { input, output, width, height, scale, stretch, filter: f, format } => {
            let img = read_image(input)?;
            let resized = match (scale, width, height) {
                (Some(p), _, _) => {
                    if !(1.0..=1000.0).contains(p) {
                        return Err(usage("--scale must be between 1 and 1000 percent"));
                    }
                    captare_image::ops::scale_image(&img, *p, filter(*f))
                }
                (None, None, None) => return Err(usage("give --width and/or --height, or --scale")),
                (None, w, h) => captare_image::ops::resize_image(&img, w.unwrap_or(0), h.unwrap_or(0), !stretch, captare_image::ops::AspectAnchor::LargestDimension, filter(*f)),
            };
            save_image(&resized, output, *format, None, out)
        }
        ImageCmd::Effects { input, output, preset, list, format } => {
            let config = load_config()?;
            if *list {
                if out.json {
                    let v: Vec<serde_json::Value> = config.effect_presets.iter().map(|p| json!({ "name": p.name, "effects": p.effects.len() })).collect();
                    out.json(&v);
                } else {
                    for p in &config.effect_presets {
                        out.line(&p.name);
                    }
                }
                return Ok(());
            }
            let (Some(input), Some(output)) = (input, output) else { return Err(usage("give an input image and -o FILE")) };
            let name = preset.clone().or(config.task.effects_preset.clone());
            let p = match &name {
                Some(n) => config.effect_preset(n).ok_or_else(|| usage(format!("no effects preset named \"{n}\" (see `captare image effects --list`)")))?,
                None => config.effect_presets.first().ok_or_else(|| anyhow!("no image effects presets: create one in the app"))?,
            };
            let img = captare_image::effects::apply(read_image(input)?, &p.active());
            save_image(&img, output, *format, None, out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_formats() {
        assert_eq!(output_format(Path::new("a.jpg"), None).unwrap(), ImageFormat::Jpeg);
        assert_eq!(output_format(Path::new("-"), None).unwrap(), ImageFormat::Png);
        assert_eq!(output_format(Path::new("a"), None).unwrap(), ImageFormat::Png);
        assert_eq!(output_format(Path::new("a.png"), Some(FormatArg::Webp)).unwrap(), ImageFormat::Webp);
        assert!(output_format(Path::new("a.exe"), None).is_err());
    }
}
