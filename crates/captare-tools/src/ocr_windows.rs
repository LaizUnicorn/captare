//! Text recognition with the OCR engine built into Windows 10 and 11
//! (`Windows.Media.Ocr`, what ShareX uses): nothing to install, languages follow the
//! Windows language packs. Other systems: [`available`] is false.

use anyhow::Result;
use image::RgbaImage;

/// Installed recognizer languages as (BCP-47 tag, display name).
pub fn languages() -> Vec<(String, String)> {
    #[cfg(windows)]
    {
        imp::languages().unwrap_or_else(|e| {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| log::warn!("Windows doesn't tell its text recognition languages: {e:#}"));
            Vec::new()
        })
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// `img` as BGRA laid over white, fully opaque. The image is straight (not premultiplied)
/// alpha, so handing it to Windows as premultiplied made see-through pixels read as
/// bright garbage; over white, transparent areas read as page and text keeps its edges.
#[cfg_attr(not(windows), allow(dead_code))]
fn opaque_bgra(img: RgbaImage) -> Vec<u8> {
    let mut px = img.into_raw();
    for p in px.as_chunks_mut::<4>().0 {
        let a = p[3] as u32;
        let over_white = |c: u8| ((c as u32 * a + 255 * (255 - a) + 127) / 255) as u8;
        *p = [over_white(p[2]), over_white(p[1]), over_white(p[0]), 255];
    }
    px
}

/// Whether Windows OCR can run here (Windows with at least one OCR language).
pub fn available() -> bool {
    !languages().is_empty()
}

/// Recognize text in `img` with `language` (a tag from [`languages`]; empty: the
/// languages of the user's profile). Lines are joined with newlines, or spaces for
/// `single_line`.
pub fn recognize(img: &RgbaImage, language: &str, single_line: bool) -> Result<String> {
    Ok(crate::ocr::text_of(&read(img, language)?, single_line))
}

/// The lines of text in `img`, with their places.
pub fn read(img: &RgbaImage, language: &str) -> Result<Vec<crate::ocr::Line>> {
    #[cfg(windows)]
    {
        imp::read(img, language)
    }
    #[cfg(not(windows))]
    {
        let _ = (img, language);
        anyhow::bail!("Windows OCR is only available on Windows")
    }
}

#[cfg(windows)]
mod imp {
    use crate::ocr::{Line, around};
    use anyhow::{Context, Result, bail};
    use image::RgbaImage;
    use windows::Globalization::Language;
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::DataWriter;
    use windows::core::HSTRING;

    /// WinRT needs the calling thread in an apartment; background threads may not be.
    fn init() {
        use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
        // SAFETY: initialising this thread's apartment; "already initialised" is fine.
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    }

    pub fn languages() -> Result<Vec<(String, String)>> {
        init();
        let mut out = Vec::new();
        for l in OcrEngine::AvailableRecognizerLanguages()? {
            out.push((l.LanguageTag()?.to_string(), l.DisplayName()?.to_string()));
        }
        Ok(out)
    }

    pub fn read(img: &RgbaImage, language: &str) -> Result<Vec<Line>> {
        init();
        let engine = if language.is_empty() {
            OcrEngine::TryCreateFromUserProfileLanguages().context("no Windows OCR language for your profile languages (add one in Settings > Time & language)")?
        } else {
            let lang = Language::CreateLanguage(&HSTRING::from(language)).with_context(|| format!("unknown language {language}"))?;
            if !OcrEngine::IsLanguageSupported(&lang)? {
                bail!("Windows OCR has no {language} language pack installed");
            }
            OcrEngine::TryCreateFromLanguage(&lang)?
        };
        // The engine refuses images larger than its limit: scale down to fit.
        let max = OcrEngine::MaxImageDimension()?.max(1);
        let full = img.width();
        let img = if img.width() > max || img.height() > max {
            let s = max as f32 / img.width().max(img.height()) as f32;
            let (w, h) = (((img.width() as f32 * s) as u32).max(1), ((img.height() as f32 * s) as u32).max(1));
            log::debug!("too large for Windows text recognition (at most {max} pixels a side): {}×{} scaled to {w}×{h}", img.width(), img.height());
            image::imageops::resize(img, w, h, image::imageops::FilterType::Triangle)
        } else {
            img.clone()
        };
        if img.width() == 0 || img.height() == 0 {
            return Ok(Vec::new());
        }
        let (w, h) = img.dimensions();
        run(&engine, &super::opaque_bgra(img), w, h, full as f32 / w as f32)
    }

    /// `scale`: the full picture's size to the one read.
    fn run(engine: &OcrEngine, bgra: &[u8], w: u32, h: u32, scale: f32) -> Result<Vec<Line>> {
        let writer = DataWriter::new()?;
        writer.WriteBytes(bgra)?;
        let buffer = writer.DetachBuffer()?;
        let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(&buffer, BitmapPixelFormat::Bgra8, w as i32, h as i32, BitmapAlphaMode::Ignore)?;
        let result = engine.RecognizeAsync(&bitmap)?.get()?;
        let mut lines = Vec::new();
        for line in result.Lines()? {
            let text = line.Text()?.to_string();
            if text.trim().is_empty() {
                continue;
            }
            let mut area: Option<[f32; 4]> = None;
            for word in line.Words()? {
                let r = word.BoundingRect()?;
                let r = [r.X, r.Y, r.Width, r.Height].map(|v| v * scale);
                area = Some(area.map_or(r, |a| around(a, r)));
            }
            lines.push(Line { text, area: area.unwrap_or_default(), paragraph: false });
        }
        Ok(lines)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn transparent_pixels_become_white() {
        let img = image::RgbaImage::from_raw(3, 1, vec![10, 20, 30, 255, 0, 0, 0, 0, 0, 0, 255, 128]).unwrap();
        // Opaque: only the channel order changes. Clear: white. Half: halfway to white.
        assert_eq!(super::opaque_bgra(img), vec![30, 20, 10, 255, 255, 255, 255, 255, 255, 127, 127, 255]);
    }
}
