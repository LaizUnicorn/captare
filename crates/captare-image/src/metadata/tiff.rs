//! TIFF: a chain of directories (one per page) whose entries point into the file.
//!
//! Only what the pictures need stays: the directory entries that describe the pixels, their
//! values and the pixel data, each where it was. Every other byte is zeroed, which takes
//! the camera, date and GPS directories, XMP, IPTC and left-overs of earlier edits with it.
//! Camera raw files and other layouts that need more than these entries are refused.

use std::ops::Range;

use super::{Block, Cut, DAMAGED, Fill, JPEG_INSIDE};

const RAW: &str = "it is a camera raw or other special TIFF, whose metadata can't be removed safely";

const WIDTH: u16 = 256;
const HEIGHT: u16 = 257;
const COMPRESSION: u16 = 259;
const PHOTOMETRIC: u16 = 262;
const STRIP_OFFSETS: u16 = 273;
const STRIP_LENGTHS: u16 = 279;
const TILE_OFFSETS: u16 = 324;
const TILE_LENGTHS: u16 = 325;

/// The entries that describe the pixels; all others are removed.
#[rustfmt::skip]
const PIXELS: &[u16] = &[
    254, 255, WIDTH, HEIGHT, 258, COMPRESSION, PHOTOMETRIC, 263, 264, 265, 266, STRIP_OFFSETS,
    274, 277, 278, STRIP_LENGTHS, 280, 281, 282, 283, 284, 292, 293, 296, 297, 301, 317, 318, 319,
    320, 321, 322, 323, TILE_OFFSETS, TILE_LENGTHS, 332, 334, 336, 338, 339, 340, 341, 342, 346,
    347, 529, 530, 531, 532, 34675,
];

/// Whether the file starts like a TIFF (BigTIFF included, to say it can't be cleaned).
pub(super) fn is_tiff(b: &[u8]) -> bool {
    matches!(b.get(..4), Some(b"II*\0" | b"MM\0*" | b"II+\0" | b"MM\0+"))
}

#[derive(Clone, Copy)]
struct Tiff<'a> {
    b: &'a [u8],
    big_endian: bool,
}

struct Entry {
    tag: u16,
    /// Position of the 12-byte entry.
    at: usize,
    kind: u16,
    /// Where the value is: inside the entry, or elsewhere in the file. `None` for a type
    /// or place that isn't understood.
    value: Option<Range<usize>>,
}

impl Tiff<'_> {
    fn short(&self, at: usize) -> Option<u16> {
        let x = self.b.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if self.big_endian { u16::from_be_bytes(x) } else { u16::from_le_bytes(x) })
    }

    fn long(&self, at: usize) -> Option<u32> {
        let x = self.b.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if self.big_endian { u32::from_be_bytes(x) } else { u32::from_le_bytes(x) })
    }

    fn entry(&self, at: usize) -> Option<Entry> {
        let (tag, kind, count) = (self.short(at)?, self.short(at + 2)?, self.long(at + 4)? as usize);
        let size: Option<usize> = match kind {
            1 | 2 | 6 | 7 => Some(1),
            3 | 8 => Some(2),
            4 | 9 | 11 | 13 => Some(4),
            5 | 10 | 12 => Some(8),
            _ => None,
        };
        let value = size.and_then(|size| {
            let len = count.checked_mul(size)?;
            let start = if len <= 4 { at + 8 } else { self.long(at + 8)? as usize };
            let value = start..start.checked_add(len)?;
            (value.end <= self.b.len()).then_some(value)
        });
        Some(Entry { tag, at, kind, value })
    }

    /// The numbers of a SHORT or LONG entry.
    fn numbers(&self, e: &Entry) -> Option<impl ExactSizeIterator<Item = usize>> {
        let step = match e.kind {
            3 => 2,
            4 => 4,
            _ => return None,
        };
        // The value lies within the file, so every number can be read.
        Some(e.value.clone()?.step_by(step).map(move |at| if step == 2 { self.short(at).map_or(0, usize::from) } else { self.long(at).map_or(0, |v| v as usize) }))
    }
}

/// What has to change for the file to carry no private data.
pub(super) fn plan(b: &[u8]) -> Result<Vec<Cut>, &'static str> {
    if matches!(b.get(..4), Some(b"II+\0" | b"MM\0+")) {
        return Err("BigTIFF files can't be cleaned");
    }
    let t = Tiff { b, big_endian: b.starts_with(b"MM") };
    // What stays, the XMP and IPTC among what goes, and the directories to rewrite.
    let mut kept: Vec<Range<usize>> = std::iter::once(0..8.min(b.len())).collect();
    let mut removed: Vec<(Range<usize>, Block)> = Vec::new();
    let mut cuts = Vec::new();
    let mut next = t.long(4).ok_or(DAMAGED)? as usize;
    let mut seen = std::collections::HashSet::new();
    // Bounds what a hostile file can make this do: the entries and pieces of picture data,
    // and how much JPEG data is looked through.
    let (mut ranges, mut jpeg_bytes) = (0, 0usize);
    while next != 0 {
        let at = next;
        if at < 8 || !seen.insert(at) || seen.len() > 10_000 {
            return Err(DAMAGED);
        }
        let count = t.short(at).ok_or(DAMAGED)? as usize;
        let end = at + 2 + 12 * count + 4;
        next = t.long(end - 4).ok_or(DAMAGED)? as usize;
        let mut entries = Vec::new();
        for i in 0..count {
            entries.push(t.entry(at + 2 + 12 * i).ok_or(DAMAGED)?);
        }
        let find = |tag| entries.iter().find(|e| e.tag == tag);
        let first = |tag| find(tag).and_then(|e| t.numbers(e)).and_then(|mut v| v.next());
        // Sub-images (raw data), DNG, old-style JPEG and sensor mosaics need other entries.
        if find(330).is_some() || find(50706).is_some() || find(513).is_some() || first(COMPRESSION) == Some(6) || first(PHOTOMETRIC).is_some_and(|p| p > 10) {
            return Err(RAW);
        }
        let tiled = find(TILE_OFFSETS).is_some();
        let (offsets, lengths) = if tiled { (TILE_OFFSETS, TILE_LENGTHS) } else { (STRIP_OFFSETS, STRIP_LENGTHS) };
        let offsets = find(offsets).and_then(|e| t.numbers(e)).ok_or(DAMAGED)?;
        let lengths = find(lengths).and_then(|e| t.numbers(e)).ok_or(DAMAGED)?;
        ranges += offsets.len() + count;
        if find(WIDTH).is_none() || find(HEIGHT).is_none() || offsets.len() != lengths.len() || ranges > 1_000_000 {
            return Err(DAMAGED);
        }
        let jpeg = first(COMPRESSION) == Some(7);
        for (start, len) in offsets.zip(lengths) {
            let data = start.checked_add(len).and_then(|end| b.get(start..end)).ok_or(DAMAGED)?;
            if jpeg {
                jpeg_bytes = jpeg_bytes.saturating_add(len);
                if jpeg_bytes > b.len() {
                    return Err(DAMAGED);
                }
                if super::jpeg_has_metadata(data) {
                    return Err(JPEG_INSIDE);
                }
            }
            kept.push(start..start + len);
        }
        let mut new = Vec::with_capacity(end - at);
        let stay = entries.iter().filter(|e| PIXELS.contains(&e.tag)).count() as u16;
        new.extend_from_slice(&if t.big_endian { stay.to_be_bytes() } else { stay.to_le_bytes() });
        for e in &entries {
            if PIXELS.contains(&e.tag) {
                new.extend_from_slice(&b[e.at..e.at + 12]);
                kept.push(e.value.clone().ok_or(DAMAGED)?);
            } else if let Some(value) = e.value.clone() {
                match e.tag {
                    700 => removed.push((value, Block::Xmp)),
                    33723 | 34377 => removed.push((value, Block::Iptc)),
                    _ => {}
                }
            }
        }
        new.extend_from_slice(&b[end - 4..end]);
        new.resize(end - at, 0);
        cuts.push(Cut::new(at..end, Block::Exif, Fill::Bytes(new)));
        kept.push(at..end);
    }
    if seen.is_empty() {
        return Err(DAMAGED);
    }
    // XMP and IPTC get their own name, unless they lie in something that stays (values
    // within a directory, which is rewritten).
    let mut kept = super::merged(kept);
    removed.sort_by_key(|r| r.0.start);
    let mut named = Vec::new();
    let mut done = 0;
    for (r, kind) in removed {
        for gap in super::gaps(r.start.max(done)..r.end, &kept) {
            done = gap.end;
            named.push(gap.clone());
            cuts.push(Cut::new(gap, kind, Fill::Zero));
        }
    }
    kept.extend(named);
    let kept = super::merged(kept);
    // All else: the EXIF and GPS directories with their values, and left-overs.
    let end = kept.last().map_or(0, |r| r.end);
    for gap in super::gaps(0..end, &kept) {
        cuts.push(Cut::new(gap, Block::Exif, Fill::Zero));
    }
    if end < b.len() {
        cuts.push(Cut::new(end..b.len(), Block::AfterPicture, Fill::Drop));
    }
    Ok(cuts)
}
