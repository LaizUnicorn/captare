//! Ways in for the fuzz tests (`fuzz/` at the top of the repository) to what is private here.
//! Not part of Captare.

use std::path::Path;

use crate::decode::OwnSound;
use crate::demux::any::Demuxer;
use crate::soft::{Dec, SoftPictures};
use crate::stream_sound::StreamSound;

/// Samples decoded of one input, for the same reason: a few bytes can ask for large pictures.
const SAMPLES: usize = 8 << 20;

/// Pictures or blocks of sound taken from one input: more only make a run slow.
const MOST: usize = 200;

/// Every picture of a file that Captare decodes itself, then some after seeks.
pub fn pictures(path: &Path) {
    let Ok(Some(mut p)) = SoftPictures::open(path) else { return };
    let large = (p.info.width as usize * p.info.height as usize) >> 16;
    for _ in 0..MOST / large.clamp(1, 50) {
        if !matches!(p.next(), Ok(Some(_))) {
            break;
        }
    }
    for at in [0.3, 0.0, 1e9] {
        let _ = p.seek(at);
        let _ = p.next();
    }
}

/// The sound of a file: of the containers recordings have, and of the others.
pub fn sound(path: &Path) {
    if let Ok(Some(mut s)) = StreamSound::open(path) {
        for _ in 0..MOST {
            match s.next() {
                Ok(Some((_, t))) => assert!(t.is_finite(), "a time that is no number"),
                _ => break,
            }
        }
        for at in [0.3, 0.0, 1e9] {
            let _ = s.seek(at);
            let _ = s.next();
        }
    }
    let Ok(Some(mut d)) = Demuxer::open(path) else { return };
    let Some(track) = d.tracks().iter().position(|t| t.is_audio()) else { return };
    let Ok(Some(mut dec)) = OwnSound::new(&d.tracks()[track]) else { return };
    let mut left = MOST;
    while let Ok(Some((p, _))) = d.next() {
        if p.track == track {
            let _ = dec.decode(&p.data);
            left -= 1;
            if left == 0 {
                break;
            }
        }
    }
}

/// Packets for one decoder. `codec` is FFmpeg's name, `tag` the file's own.
pub fn video(codec: &str, tag: &str, header: &[u8], packets: &[&[u8]]) {
    let Ok(Some(mut d)) = Dec::new(codec, tag, header) else { return };
    let (mut out, mut samples) = (Vec::new(), 0);
    d.start();
    for (i, p) in packets.iter().enumerate() {
        let _ = d.decode(p, i as i64, &mut out);
        samples += out.drain(..).flat_map(|p| p.planes).map(|p| p.len()).sum::<usize>();
        if samples > SAMPLES {
            return;
        }
    }
    let _ = d.finish(&mut out);
    d.start();
    if let Some(p) = packets.first() {
        let _ = d.decode(p, 0, &mut out);
    }
}

pub fn heif(file: &[u8]) {
    crate::still::heif_boxes(file);
}
