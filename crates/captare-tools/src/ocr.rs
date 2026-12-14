//! Text recognition via the `tesseract` CLI.

use std::time::Duration;

use anyhow::{bail, Result};

use crate::proc;

pub fn is_available() -> bool {
    proc::has("tesseract")
}

/// Installed language packs (`tesseract --list-langs`).
pub fn languages() -> Result<Vec<String>> {
    let mut c = proc::tool_command(proc::find_executable("tesseract").ok_or_else(|| anyhow::anyhow!("tesseract is not installed"))?);
    c.arg("--list-langs");
    let out = proc::run(c, None, Duration::from_secs(15), None, None)?;
    // Older versions print the list on stderr.
    let text = if out.stdout.is_empty() { out.stderr } else { out.stdout };
    let found: Vec<String> = String::from_utf8_lossy(&text)
        .lines()
        .skip_while(|l| l.starts_with("List of"))
        .map(str::trim)
        .filter(|l| !l.is_empty() && valid_languages(l))
        .map(str::to_string)
        .collect();
    log::debug!("Tesseract's languages: {}", found.join(", "));
    Ok(found)
}

/// Language strings may only contain `[a-z0-9_]` codes joined with `+` (e.g. `chi_sim+eng`).
pub fn valid_languages(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && s.split('+').all(|p| {
            !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        })
}

/// The recognizer `choice` stands for here: Auto takes Windows OCR when it has a
/// language, else Tesseract.
pub fn resolve(choice: captare_core::config::OcrEngine) -> captare_core::config::OcrEngine {
    use captare_core::config::OcrEngine as E;
    match choice {
        E::Auto if crate::ocr_windows::available() => E::Windows,
        E::Auto => E::Tesseract,
        e => e,
    }
}

/// Whether the recognizer `choice` stands for can run.
pub fn engine_available(choice: captare_core::config::OcrEngine) -> bool {
    match resolve(choice) {
        captare_core::config::OcrEngine::Windows => crate::ocr_windows::available(),
        _ => is_available(),
    }
}

/// Recognise text in `img` with the configured recognizer.
pub fn recognize(img: &image::RgbaImage, settings: &captare_core::config::OcrSettings, languages: &str, single_line: bool) -> Result<String> {
    let start = std::time::Instant::now();
    let engine = resolve(settings.engine);
    let language = if engine == captare_core::config::OcrEngine::Windows { &settings.windows_language } else { languages };
    log::debug!("text recognition of {}×{} with {engine:?} (setting {:?}), language {language:?}", img.width(), img.height(), settings.engine);
    let text = match engine {
        captare_core::config::OcrEngine::Windows => crate::ocr_windows::recognize(img, &settings.windows_language, single_line),
        _ => {
            let mut png = Vec::new();
            image::DynamicImage::ImageRgba8(img.clone()).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)?;
            recognize_png(&png, languages, single_line)
        }
    }?;
    log::info!("text recognition: {} characters found ({} ms)", text.chars().count(), start.elapsed().as_millis());
    Ok(text)
}

/// Recognise text in a PNG. The image is piped through stdin, nothing touches disk.
pub fn recognize_png(png: &[u8], languages: &str, single_line: bool) -> Result<String> {
    if !valid_languages(languages) {
        bail!("invalid OCR language string {languages:?}");
    }
    if !png.starts_with(b"\x89PNG\r\n\x1a\n") {
        bail!("OCR input is not a PNG image");
    }
    let exe = proc::find_executable("tesseract").ok_or_else(|| anyhow::anyhow!("tesseract is not installed"))?;
    let mut c = proc::tool_command(exe);
    c.args(["stdin", "stdout", "-l", languages, "--psm", if single_line { "7" } else { "3" }]);
    let out = proc::run(c, Some(png.to_vec()), Duration::from_secs(60), None, None)?;
    if !out.status.success() {
        bail!("tesseract failed: {}", out.stderr_tail());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    // Normalise: trim trailing whitespace on lines, drop form feeds and trailing blank lines.
    let cleaned: Vec<&str> = text.split('\n').map(|l| l.trim_end_matches(['\r', ' ', '\x0c'])).collect();
    Ok(cleaned.join("\n").trim_matches('\n').to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_validation() {
        assert!(valid_languages("eng"));
        assert!(valid_languages("eng+deu+chi_sim"));
        assert!(!valid_languages("eng; ls"));
        assert!(!valid_languages("../eng"));
        assert!(!valid_languages("eng+"));
        assert!(!valid_languages(""));
        assert!(!valid_languages("-l"));
    }

    #[test]
    fn live_recognize() {
        // The test picture is drawn by a reference ffmpeg (`CAPTARE_REF_FFMPEG`).
        let Some(ff) = std::env::var_os("CAPTARE_REF_FFMPEG").filter(|_| is_available()) else {
            eprintln!("tesseract or reference ffmpeg missing, skipping");
            return;
        };
        assert!(languages().unwrap().iter().any(|l| l == "eng"));
        let out = std::process::Command::new(ff)
            .args(["-hide_banner", "-v", "error", "-f", "lavfi", "-i", "color=white:s=700x120", "-vf",
                "drawtext=text='Hello Captare 2026':fontsize=56:fontcolor=black:x=20:y=30",
                "-frames:v", "1", "-f", "image2pipe", "-vcodec", "png", "pipe:1"])
            .output()
            .unwrap();
        if !out.status.success() {
            eprintln!("ffmpeg drawtext unavailable, skipping");
            return;
        }
        let text = recognize_png(&out.stdout, "eng", true).unwrap();
        assert_eq!(text, "Hello Captare 2026");
    }

    #[test]
    fn rejects_non_png() {
        assert!(recognize_png(b"GIF89a", "eng", false).is_err());
    }
}
