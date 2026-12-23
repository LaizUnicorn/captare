//! Reads the text in new captures in the background, so a search finds it (off unless
//! turned on in Settings > History). One capture at a time, and only a few wait in memory:
//! the others are read back from their files.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use captare_core::config::OcrSettings;
use gpui::{App, AppContext as _};
use image::RgbaImage;

struct Waiting {
    id: i64,
    image: Option<Arc<RgbaImage>>,
    file: Option<PathBuf>,
    ocr: OcrSettings,
}

struct Queue {
    waiting: VecDeque<Waiting>,
    running: bool,
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue { waiting: VecDeque::new(), running: false });

/// How many pictures wait in memory; more are read from their files when their turn comes.
const IN_MEMORY: usize = 2;
/// The most that wait at all (captures made much faster than they can be read).
const MOST: usize = 200;

/// Read the text of the capture whose History entry is `id`.
pub fn later(id: i64, image: Arc<RgbaImage>, file: Option<PathBuf>, ocr: OcrSettings, cx: &mut App) {
    {
        let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if !q.add(Waiting { id, image: Some(image), file, ocr }) || std::mem::replace(&mut q.running, true) {
            return;
        }
    }
    cx.spawn(async move |cx| {
        while let Some(w) = next() {
            let id = w.id;
            match cx.background_spawn(async move { read(w) }).await {
                Ok(text) if text.trim().is_empty() => log::debug!("no text in the capture of history entry {id}"),
                Ok(text) => crate::pipeline::keep_recognized_text(id, text, cx).await,
                Err(e) => log::warn!("the text of history entry {id} was not read: {e:#}"),
            }
        }
    })
    .detach();
}

impl Queue {
    fn add(&mut self, mut w: Waiting) -> bool {
        let held = self.waiting.iter().filter(|w| w.image.is_some()).count();
        if held >= IN_MEMORY {
            w.image = None;
        }
        if self.waiting.len() >= MOST || (w.image.is_none() && w.file.is_none()) {
            log::warn!("the text of history entry {} is not read: too many captures are waiting", w.id);
            return false;
        }
        self.waiting.push_back(w);
        true
    }
}

/// The next capture; when there is none, the reading ends.
fn next() -> Option<Waiting> {
    let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let w = q.waiting.pop_front();
    q.running = w.is_some();
    w
}

fn read(w: Waiting) -> anyhow::Result<String> {
    let image = match (w.image, w.file) {
        (Some(i), _) => i,
        (None, Some(f)) => Arc::new(captare_image::encode::open(&f)?),
        (None, None) => return Ok(String::new()),
    };
    captare_tools::ocr::recognize(&image, &w.ocr, &w.ocr.languages, w.ocr.single_line)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a text recognizer (Windows with one of its languages, or Tesseract).
    #[test]
    #[ignore]
    fn the_text_of_a_picture_is_read() {
        let f = PathBuf::from(std::env::var_os("CAPTARE_TEST_PICTURE").expect("a picture with text on it"));
        let text = read(Waiting { id: 1, image: None, file: Some(f), ocr: OcrSettings::default() }).unwrap();
        println!("read: {text:?}");
        assert!(!text.trim().is_empty());
    }

    #[test]
    fn only_a_few_pictures_wait_in_memory() {
        let mut q = Queue { waiting: VecDeque::new(), running: false };
        let w = |id, file: Option<&str>| Waiting { id, image: Some(Arc::new(RgbaImage::new(1, 1))), file: file.map(PathBuf::from), ocr: OcrSettings::default() };
        for id in 0..5 {
            assert!(q.add(w(id, Some("a.png"))));
        }
        assert_eq!(q.waiting.iter().filter(|w| w.image.is_some()).count(), IN_MEMORY);
        // Without a file to read it from later, it can't wait.
        assert!(!q.add(w(9, None)));
        while q.waiting.len() < MOST {
            assert!(q.add(w(1, Some("a.png"))));
        }
        assert!(!q.add(w(1, Some("a.png"))));
    }
}
