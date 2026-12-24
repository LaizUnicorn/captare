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

/// One line of recognized text, and where it is in the picture.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub text: String,
    /// x, y, width and height in pixels.
    pub area: [f32; 4],
    /// It starts a new paragraph.
    pub paragraph: bool,
}

/// The text of `lines`, as [`recognize`] gives it.
pub fn text_of<'a>(lines: impl IntoIterator<Item = &'a Line>, single_line: bool) -> String {
    let mut out = String::new();
    for l in lines {
        if !out.is_empty() {
            out.push_str(if single_line { " " } else if l.paragraph { "\n\n" } else { "\n" });
        }
        out.push_str(&l.text);
    }
    out
}

/// The smallest area around both.
pub(crate) fn around(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let (x, y) = (a[0].min(b[0]), a[1].min(b[1]));
    [x, y, (a[0] + a[2]).max(b[0] + b[2]) - x, (a[1] + a[3]).max(b[1] + b[3]) - y]
}

/// As [`recognize`], line by line with the places in the picture.
pub fn read(img: &image::RgbaImage, settings: &captare_core::config::OcrSettings) -> Result<Vec<Line>> {
    let start = std::time::Instant::now();
    let engine = resolve(settings.engine);
    log::debug!("text recognition of {}×{} with {engine:?} (setting {:?})", img.width(), img.height(), settings.engine);
    let lines = match engine {
        captare_core::config::OcrEngine::Windows => crate::ocr_windows::read(img, &settings.windows_language),
        _ => {
            let mut png = Vec::new();
            image::DynamicImage::ImageRgba8(img.clone()).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)?;
            tesseract(&png, &settings.languages, settings.single_line, Some("tsv")).map(|t| table(&t))
        }
    }?;
    log::info!("text recognition: {} lines found ({} ms)", lines.len(), start.elapsed().as_millis());
    Ok(lines)
}

/// Tesseract's table of words (level, page, block, paragraph, line, word, left, top, width,
/// height, confidence, text) as lines.
fn table(tsv: &str) -> Vec<Line> {
    let mut lines: Vec<Line> = Vec::new();
    let (mut last, mut last_paragraph) = ([""; 4], [""; 3]);
    for row in tsv.lines() {
        let c: Vec<&str> = row.trim_end_matches('\r').splitn(12, '\t').collect();
        let [level, page, block, par, line, _, x, y, w, h, _, text] = c[..] else { continue };
        let text = text.trim();
        let n = |s: &str| s.parse::<f32>().ok();
        let (Some(x), Some(y), Some(w), Some(h)) = (n(x), n(y), n(w), n(h)) else { continue };
        if level != "5" || text.is_empty() {
            continue;
        }
        let (at, paragraph) = ([page, block, par, line], [page, block, par]);
        match lines.last_mut().filter(|_| at == last) {
            Some(l) => {
                l.text.push(' ');
                l.text.push_str(text);
                l.area = around(l.area, [x, y, w, h]);
            }
            None => lines.push(Line { text: text.into(), area: [x, y, w, h], paragraph: paragraph != last_paragraph }),
        }
        (last, last_paragraph) = (at, paragraph);
    }
    lines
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

/// Recognise text in a PNG.
pub fn recognize_png(png: &[u8], languages: &str, single_line: bool) -> Result<String> {
    let text = tesseract(png, languages, single_line, None)?;
    // Normalise: trim trailing whitespace on lines, drop form feeds and trailing blank lines.
    let cleaned: Vec<&str> = text.split('\n').map(|l| l.trim_end_matches(['\r', ' ', '\x0c'])).collect();
    Ok(cleaned.join("\n").trim_matches('\n').to_string())
}

/// What Tesseract writes about a PNG. The image is piped through stdin, nothing touches disk.
fn tesseract(png: &[u8], languages: &str, single_line: bool, output: Option<&str>) -> Result<String> {
    if !valid_languages(languages) {
        bail!("invalid OCR language string {languages:?}");
    }
    if !png.starts_with(b"\x89PNG\r\n\x1a\n") {
        bail!("OCR input is not a PNG image");
    }
    let exe = proc::find_executable("tesseract").ok_or_else(|| anyhow::anyhow!("tesseract is not installed"))?;
    let mut c = proc::tool_command(exe);
    c.args(["stdin", "stdout", "-l", languages, "--psm", if single_line { "7" } else { "3" }]);
    c.args(output);
    let out = proc::run(c, Some(png.to_vec()), Duration::from_secs(60), None, None)?;
    if !out.status.success() {
        bail!("tesseract failed: {}", out.stderr_tail());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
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
    fn words_become_lines() {
        let t = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\r\n\
                 4\t1\t1\t1\t1\t0\t10\t20\t90\t12\t-1\t\r\n\
                 5\t1\t1\t1\t1\t1\t10\t20\t40\t10\t96.1\tHello\r\n\
                 5\t1\t1\t1\t1\t2\t60\t18\t40\t14\t90\tworld\r\n\
                 5\t1\t1\t1\t2\t1\t10\t40\t30\t10\t90\tnext\r\n\
                 5\t1\t2\t1\t1\t1\t10\t90\t30\t10\t90\tnew\r\n\
                 5\t1\t2\t1\t1\t2\t50\t90\t30\t10\t10\t \r\n";
        let l = table(t);
        assert_eq!(l[0], Line { text: "Hello world".into(), area: [10.0, 18.0, 90.0, 14.0], paragraph: true });
        assert_eq!(text_of(&l, false), "Hello world\nnext\n\nnew");
        assert_eq!(text_of(&l, true), "Hello world next new");
        assert!(table("").is_empty());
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
