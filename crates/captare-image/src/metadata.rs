//! Finding and removing private metadata (EXIF, GPS, XMP, comments) in image files.
//!
//! Stripping is lossless for JPEG, PNG and WebP: metadata segments/chunks are dropped
//! and the compressed image data is copied byte for byte. Whatever follows the picture in
//! the file (a second picture, a motion photo's video) is dropped too. The EXIF orientation
//! is kept (as a minimal EXIF block holding only that tag) so the photo isn't shown
//! rotated afterwards. Every parser here works on untrusted input and is bounds-checked.

/// What kind of private information a file carries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Report {
    /// GPS coordinates (where the photo was taken).
    pub gps: bool,
    /// Camera / phone make, model or serial number.
    pub camera: bool,
    /// Date and time the photo was taken.
    pub date: bool,
    /// Author, owner or copyright names.
    pub author: bool,
    /// Anything else: other EXIF fields, XMP, IPTC, comments, text chunks, data after the picture.
    pub other: bool,
}

impl Report {
    pub fn any(&self) -> bool {
        self.gps || self.camera || self.date || self.author || self.other
    }

    /// Human-readable list, most sensitive first, e.g. "GPS location, camera details".
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.gps {
            parts.push("GPS location");
        }
        if self.camera {
            parts.push("camera details");
        }
        if self.date {
            parts.push("date taken");
        }
        if self.author {
            parts.push("author names");
        }
        // "Other" only matters when nothing more specific was found.
        if parts.is_empty() && self.other {
            parts.push("other metadata");
        }
        parts.join(", ")
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Format {
    Jpeg,
    Png,
    Webp,
}

fn format_of(b: &[u8]) -> Option<Format> {
    if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(Format::Jpeg)
    } else if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(Format::Png)
    } else if b.len() >= 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some(Format::Webp)
    } else {
        None
    }
}

/// Whether [`strip`] can clean this file losslessly.
pub fn can_strip(bytes: &[u8]) -> bool {
    format_of(bytes).is_some()
}

/// What a metadata block holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Block {
    Exif,
    Xmp,
    /// Photoshop / IPTC fields.
    Iptc,
    /// A JPEG comment.
    Comment,
    /// A PNG text chunk.
    Text,
    Other,
    /// Data behind the picture: a second picture, a motion photo's video, …
    AfterPicture,
}

/// The metadata blocks of a file and the bytes of each. Unknown formats have none.
pub fn blocks(b: &[u8]) -> Vec<(Block, &[u8])> {
    let Some(fmt) = format_of(b) else { return Vec::new() };
    let mut out = Vec::new();
    let end = match fmt {
        Format::Jpeg => {
            let (segs, end) = jpeg_segments(b);
            for s in segs.iter().filter(|s| is_jpeg_metadata(b, s)) {
                let data = &b[s.data.0..s.data.1];
                let kind = match s.marker {
                    0xE1 if data.starts_with(b"Exif\0") => Block::Exif,
                    0xE1 if data.starts_with(b"http://ns.adobe.com/") => Block::Xmp,
                    0xED if data.starts_with(b"Photoshop") => Block::Iptc,
                    0xFE => Block::Comment,
                    _ => Block::Other,
                };
                out.push((kind, data));
            }
            match end {
                JpegEnd::Picture(end) => Some(end),
                JpegEnd::CutOff | JpegEnd::Malformed => None,
            }
        }
        Format::Png => png_chunks(b).and_then(|chunks| {
            for c in chunks.iter().filter(|c| PNG_METADATA.contains(&c.kind)) {
                let kind = match &c.kind {
                    b"eXIf" => Block::Exif,
                    b"tIME" => Block::Other,
                    _ => Block::Text,
                };
                out.push((kind, &b[c.start + 8..c.end - 4]));
            }
            chunks.last().map(|c| c.end)
        }),
        Format::Webp => webp_chunks(b).map(|chunks| {
            for c in chunks.iter().filter(|c| WEBP_METADATA.contains(&c.kind)) {
                out.push((if &c.kind == b"EXIF" { Block::Exif } else { Block::Xmp }, &b[c.start + 8..c.end]));
            }
            chunks.last().map_or(12, |c| c.end)
        }),
    };
    // Padding says nothing about anyone.
    if let Some(rest) = end.and_then(|e| b.get(e..))
        && rest.iter().any(|x| !matches!(x, 0 | 0xFF))
    {
        out.push((Block::AfterPicture, rest));
    }
    out
}

/// Inspect a file's metadata. Unknown formats report nothing.
pub fn inspect(bytes: &[u8]) -> Report {
    let mut r = Report::default();
    if format_of(bytes).is_none() {
        return r;
    }
    // Structural pass: any metadata block at all.
    let blocks = blocks(bytes);
    r.other = !blocks.is_empty();
    // Field pass: classify EXIF contents.
    if let Ok(exif) = exif::Reader::new().read_from_container(&mut std::io::Cursor::new(bytes)) {
        use exif::Tag;
        for f in exif.fields() {
            match f.tag {
                Tag::GPSLatitude | Tag::GPSLongitude | Tag::GPSAltitude | Tag::GPSDestLatitude | Tag::GPSDestLongitude => r.gps = true,
                Tag::Make | Tag::Model | Tag::BodySerialNumber | Tag::LensMake | Tag::LensModel | Tag::LensSerialNumber => r.camera = true,
                Tag::DateTimeOriginal | Tag::DateTimeDigitized | Tag::DateTime | Tag::GPSDateStamp => r.date = true,
                Tag::Artist | Tag::Copyright | Tag::CameraOwnerName => r.author = true,
                _ => {}
            }
        }
    }
    // A lone orientation tag is not private and is kept by `strip`.
    if !r.gps && !r.camera && !r.date && !r.author && matches!(blocks[..], [(Block::Exif, _)]) && only_orientation(bytes) {
        r.other = false;
    }
    r
}

/// Remove metadata losslessly. `None` when the format isn't supported or the file is
/// malformed (callers then leave it alone or re-encode it).
pub fn strip(bytes: &[u8]) -> Option<Vec<u8>> {
    let Some(format) = format_of(bytes) else {
        log::debug!("metadata can't be removed from this format without encoding it again");
        return None;
    };
    let out = match format {
        Format::Jpeg => strip_jpeg(bytes),
        Format::Png => strip_png(bytes),
        Format::Webp => strip_webp(bytes),
    };
    match &out {
        Some(o) => log::debug!("metadata removed from a {format:?}: {} bytes became {}", bytes.len(), o.len()),
        None => log::warn!("metadata can't be removed: the {format:?} is malformed"),
    }
    out
}

// ---------------------------------------------------------------- JPEG

struct Segment {
    marker: u8,
    /// Byte range of the whole segment (marker included; a scan's compressed data too).
    start: usize,
    end: usize,
    /// Byte range of the payload (after the 2-byte length).
    data: (usize, usize),
}

/// Where the walk through a JPEG ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum JpegEnd {
    /// Behind the picture's end marker.
    Picture(usize),
    /// The file stops inside the compressed data.
    CutOff,
    Malformed,
}

/// The segments of the (first) picture, its scans included.
fn jpeg_segments(b: &[u8]) -> (Vec<Segment>, JpegEnd) {
    let mut out = Vec::new();
    let end = walk_jpeg(b, &mut out).unwrap_or(JpegEnd::Malformed);
    (out, end)
}

fn walk_jpeg(b: &[u8], out: &mut Vec<Segment>) -> Option<JpegEnd> {
    let mut i = 2; // after SOI
    loop {
        // Skip fill bytes.
        while *b.get(i)? == 0xFF && *b.get(i + 1)? == 0xFF {
            i += 1;
        }
        if *b.get(i)? != 0xFF {
            return None;
        }
        let marker = *b.get(i + 1)?;
        match marker {
            0xD9 => return out.iter().any(|s| s.marker == 0xDA).then_some(JpegEnd::Picture(i + 2)),
            0xD0..=0xD7 | 0x01 => {
                i += 2;
                continue;
            }
            // Not a segment: a stuffed byte, a second start, or a reserved marker.
            0x00 | 0x02..=0xBF | 0xD8 | 0xFF => return None,
            _ => {}
        }
        let len = u16::from_be_bytes([*b.get(i + 2)?, *b.get(i + 3)?]) as usize;
        if len < 2 {
            return None;
        }
        let data_end = i.checked_add(2 + len)?;
        if data_end > b.len() {
            return None;
        }
        let end = if marker == 0xDA { scan_end(b, data_end) } else { Some(data_end) };
        out.push(Segment { marker, start: i, end: end.unwrap_or(b.len()), data: (i + 4, data_end) });
        let Some(end) = end else { return Some(JpegEnd::CutOff) };
        i = end;
        if out.len() > 10_000 {
            return None;
        }
    }
}

/// Where the compressed data starting at `i` ends: at the next marker that isn't part of it
/// (stuffed zeros and restart markers are). `None` when the file ends first.
fn scan_end(b: &[u8], mut i: usize) -> Option<usize> {
    loop {
        let at = i + b.get(i..)?.iter().position(|x| *x == 0xFF)?;
        let next = at + b[at..].iter().position(|x| *x != 0xFF)?;
        match b.get(next)? {
            0x00 | 0xD0..=0xD7 => i = next + 1,
            _ => return Some(at),
        }
    }
}

fn is_jpeg_metadata(b: &[u8], s: &Segment) -> bool {
    let data = &b[s.data.0..s.data.1];
    match s.marker {
        // APP1 (EXIF, XMP), APP3-APP13 (Meta, IPTC/Photoshop, …), APP15, comments.
        0xE1 | 0xE3..=0xED | 0xEF | 0xFE => true,
        // APP2 carries the ICC color profile (kept) but also FlashPix / MPF data.
        0xE2 => !data.starts_with(b"ICC_PROFILE\0"),
        _ => false,
    }
}

/// EXIF orientation (1-8), if present.
fn orientation_of(b: &[u8]) -> Option<u16> {
    let exif = exif::Reader::new().read_from_container(&mut std::io::Cursor::new(b)).ok()?;
    let f = exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY)?;
    let v = f.value.get_uint(0)? as u16;
    (1..=8).contains(&v).then_some(v)
}

/// The orientation to write back: none when the picture is stored upright.
fn turned(b: &[u8]) -> Option<u16> {
    orientation_of(b).filter(|o| *o != 1)
}

/// An EXIF block (TIFF) containing only the orientation tag.
fn orientation_tiff(o: u16) -> Vec<u8> {
    let mut tiff = Vec::with_capacity(26);
    tiff.extend_from_slice(b"MM\0\x2a\0\0\0\x08"); // big endian, IFD0 at offset 8
    tiff.extend_from_slice(&1u16.to_be_bytes()); // one entry
    tiff.extend_from_slice(&0x0112u16.to_be_bytes()); // Orientation
    tiff.extend_from_slice(&3u16.to_be_bytes()); // SHORT
    tiff.extend_from_slice(&1u32.to_be_bytes()); // count
    tiff.extend_from_slice(&o.to_be_bytes());
    tiff.extend_from_slice(&[0, 0]);
    tiff.extend_from_slice(&0u32.to_be_bytes()); // no next IFD
    tiff
}

/// A minimal APP1 EXIF segment containing only the orientation tag.
pub(crate) fn orientation_segment(o: u16) -> Vec<u8> {
    let tiff = orientation_tiff(o);
    let payload_len = 6 + tiff.len();
    let mut seg = vec![0xFF, 0xE1];
    seg.extend_from_slice(&((payload_len + 2) as u16).to_be_bytes());
    seg.extend_from_slice(b"Exif\0\0");
    seg.extend_from_slice(&tiff);
    seg
}

fn strip_jpeg(b: &[u8]) -> Option<Vec<u8>> {
    let (segs, end) = jpeg_segments(b);
    if end == JpegEnd::Malformed {
        return None;
    }
    let orientation = turned(b);
    let mut out = Vec::with_capacity(b.len());
    out.extend_from_slice(&b[..2]);
    let mut inserted = false;
    for s in &segs {
        if is_jpeg_metadata(b, s) {
            continue;
        }
        // The orientation block goes right after JFIF (APP0), or first.
        if !inserted && s.marker != 0xE0 {
            if let Some(o) = orientation {
                out.extend_from_slice(&orientation_segment(o));
            }
            inserted = true;
        }
        out.extend_from_slice(&b[s.start..s.end]);
    }
    if let JpegEnd::Picture(_) = end {
        out.extend_from_slice(&[0xFF, 0xD9]);
    }
    Some(out)
}

fn only_orientation(b: &[u8]) -> bool {
    match exif::Reader::new().read_from_container(&mut std::io::Cursor::new(b)) {
        Ok(e) => e.fields().all(|f| matches!(f.tag, exif::Tag::Orientation | exif::Tag::ExifIFDPointer | exif::Tag::ColorSpace | exif::Tag::PixelXDimension | exif::Tag::PixelYDimension | exif::Tag::XResolution | exif::Tag::YResolution | exif::Tag::ResolutionUnit)),
        Err(_) => false,
    }
}

// ---------------------------------------------------------------- PNG

struct Chunk {
    kind: [u8; 4],
    start: usize,
    end: usize,
}

const PNG_METADATA: &[[u8; 4]] = &[*b"eXIf", *b"tEXt", *b"zTXt", *b"iTXt", *b"tIME"];

fn png_chunks(b: &[u8]) -> Option<Vec<Chunk>> {
    let mut out = Vec::new();
    let mut i = 8;
    while i < b.len() {
        let len = u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?) as usize;
        let kind: [u8; 4] = b.get(i + 4..i + 8)?.try_into().ok()?;
        let end = i.checked_add(12)?.checked_add(len)?;
        if end > b.len() {
            return None;
        }
        out.push(Chunk { kind, start: i, end });
        i = end;
        if &kind == b"IEND" || out.len() > 100_000 {
            break;
        }
    }
    Some(out)
}

fn strip_png(b: &[u8]) -> Option<Vec<u8>> {
    let chunks = png_chunks(b)?;
    let mut out = Vec::with_capacity(b.len());
    out.extend_from_slice(&b[..8]);
    let mut orientation = turned(b);
    for c in &chunks {
        if &c.kind == b"eXIf"
            && let Some(o) = orientation.take()
        {
            out.extend_from_slice(&png_orientation(o));
        }
        if !PNG_METADATA.contains(&c.kind) {
            out.extend_from_slice(&b[c.start..c.end]);
        }
    }
    Some(out)
}

/// An eXIf chunk containing only the orientation tag.
fn png_orientation(o: u16) -> Vec<u8> {
    let tiff = orientation_tiff(o);
    let mut chunk = (tiff.len() as u32).to_be_bytes().to_vec();
    chunk.extend_from_slice(b"eXIf");
    chunk.extend_from_slice(&tiff);
    let mut crc = !0u32;
    for x in chunk.iter().skip(4) {
        crc ^= *x as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { 0xEDB8_8320 ^ (crc >> 1) } else { crc >> 1 };
        }
    }
    chunk.extend_from_slice(&(!crc).to_be_bytes());
    chunk
}

// ---------------------------------------------------------------- WebP

const WEBP_METADATA: &[[u8; 4]] = &[*b"EXIF", *b"XMP "];

fn webp_chunks(b: &[u8]) -> Option<Vec<Chunk>> {
    let riff_end = (u32::from_le_bytes(b.get(4..8)?.try_into().ok()?) as usize).checked_add(8)?.min(b.len());
    let mut out = Vec::new();
    let mut i = 12;
    while i + 8 <= riff_end {
        let kind: [u8; 4] = b.get(i..i + 4)?.try_into().ok()?;
        let len = u32::from_le_bytes(b.get(i + 4..i + 8)?.try_into().ok()?) as usize;
        let end = i.checked_add(8)?.checked_add(len)?.checked_add(len & 1)?;
        if end > riff_end {
            return None;
        }
        out.push(Chunk { kind, start: i, end });
        i = end;
        if out.len() > 100_000 {
            return None;
        }
    }
    Some(out)
}

fn strip_webp(b: &[u8]) -> Option<Vec<u8>> {
    let chunks = webp_chunks(b)?;
    let mut out = Vec::with_capacity(b.len());
    out.extend_from_slice(b"RIFF\0\0\0\0WEBP");
    let mut orientation = None;
    for c in chunks.iter().filter(|c| !WEBP_METADATA.contains(&c.kind)) {
        let at = out.len();
        out.extend_from_slice(&b[c.start..c.end]);
        // Clear the EXIF (0x08) and XMP (0x04) flags of the extended header; EXIF stays
        // announced when the orientation is written back.
        if &c.kind == b"VP8X" && out.len() > at + 8 {
            if out[at + 8] & 0x08 != 0 {
                orientation = turned(b);
            }
            out[at + 8] &= if orientation.is_some() { !0x04 } else { !0x0C };
        }
    }
    if let Some(o) = orientation {
        let tiff = orientation_tiff(o);
        out.extend_from_slice(b"EXIF");
        out.extend_from_slice(&(tiff.len() as u32).to_le_bytes());
        out.extend_from_slice(&tiff);
    }
    let size = u32::try_from(out.len() - 8).ok()?;
    out[4..8].copy_from_slice(&size.to_le_bytes());
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny real JPEG with an EXIF block holding GPS, Make and Orientation=6.
    fn jpeg_with_exif() -> Vec<u8> {
        let img = image::RgbImage::from_fn(8, 8, |x, y| image::Rgb([(x * 30) as u8, (y * 30) as u8, 90]));
        let mut plain = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut plain, 90).encode_image(&img).unwrap();
        // TIFF (big endian): IFD0 { Make, Orientation, GPS pointer } then GPS IFD { GPSLatitude }.
        let mut t: Vec<u8> = b"MM\0\x2a\0\0\0\x08".to_vec();
        let ifd0_entries = 3u16;
        let ifd0_size = 2 + 12 * ifd0_entries as usize + 4;
        let make_off = 8 + ifd0_size;
        let make = b"PhoneCo\0";
        let gps_off = make_off + make.len();
        t.extend_from_slice(&ifd0_entries.to_be_bytes());
        t.extend_from_slice(&[0x01, 0x0F, 0, 2]); // Make, ASCII
        t.extend_from_slice(&(make.len() as u32).to_be_bytes());
        t.extend_from_slice(&(make_off as u32).to_be_bytes());
        t.extend_from_slice(&[0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0, 0]); // Orientation = 6
        t.extend_from_slice(&[0x88, 0x25, 0, 4, 0, 0, 0, 1]); // GPS IFD pointer, LONG
        t.extend_from_slice(&(gps_off as u32).to_be_bytes());
        t.extend_from_slice(&0u32.to_be_bytes());
        t.extend_from_slice(make);
        let lat_off = gps_off + 2 + 12 + 4;
        t.extend_from_slice(&1u16.to_be_bytes());
        t.extend_from_slice(&[0x00, 0x02, 0, 5, 0, 0, 0, 3]); // GPSLatitude, RATIONAL×3
        t.extend_from_slice(&(lat_off as u32).to_be_bytes());
        t.extend_from_slice(&0u32.to_be_bytes());
        for v in [40u32, 1, 26, 1, 0, 1] {
            t.extend_from_slice(&v.to_be_bytes());
        }
        let mut app1 = vec![0xFF, 0xE1];
        app1.extend_from_slice(&((2 + 6 + t.len()) as u16).to_be_bytes());
        app1.extend_from_slice(b"Exif\0\0");
        app1.extend_from_slice(&t);
        let mut out = plain[..2].to_vec();
        out.extend_from_slice(&app1);
        out.extend_from_slice(&[0xFF, 0xFE, 0, 7, b'h', b'e', b'l', b'l', b'o']); // comment
        out.extend_from_slice(&plain[2..]);
        out
    }

    #[test]
    fn jpeg_is_reported_and_stripped_losslessly() {
        let src = jpeg_with_exif();
        let r = inspect(&src);
        assert!(r.gps && r.camera && r.other, "{r:?}");
        assert_eq!(r.summary(), "GPS location, camera details");
        let clean = strip(&src).unwrap();
        assert!(!inspect(&clean).any(), "{:?}", inspect(&clean));
        assert_eq!(orientation_of(&clean), Some(6), "orientation kept");
        // Pixels identical: the scan data was copied untouched.
        let a = image::load_from_memory(&src).unwrap().to_rgb8();
        let b = image::load_from_memory(&clean).unwrap().to_rgb8();
        assert_eq!(a, b);
        assert!(clean.len() < src.len());
    }

    #[test]
    fn png_text_chunks_are_removed() {
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([1, 2, 3, 255]));
        let mut png = Vec::new();
        image::ImageEncoder::write_image(image::codecs::png::PngEncoder::new(&mut png), img.as_raw(), 4, 4, image::ExtendedColorType::Rgba8).unwrap();
        assert!(!inspect(&png).any());
        // Insert a tEXt chunk before IEND.
        let iend = png.len() - 12;
        let data = b"Author\0Jane";
        let mut chunk = (data.len() as u32).to_be_bytes().to_vec();
        chunk.extend_from_slice(b"tEXt");
        chunk.extend_from_slice(data);
        chunk.extend_from_slice(&[0, 0, 0, 0]);
        png.splice(iend..iend, chunk);
        assert!(inspect(&png).other);
        let clean = strip(&png).unwrap();
        assert!(!inspect(&clean).any());
        assert_eq!(image::load_from_memory(&clean).unwrap().to_rgba8(), img);
    }

    #[test]
    fn webp_exif_chunk_is_removed() {
        let mut w = b"RIFF\0\0\0\0WEBP".to_vec();
        w.extend_from_slice(b"VP8X");
        w.extend_from_slice(&10u32.to_le_bytes());
        w.extend_from_slice(&[0x08, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        w.extend_from_slice(b"EXIF");
        w.extend_from_slice(&3u32.to_le_bytes());
        w.extend_from_slice(&[1, 2, 3, 0]); // odd length, padded
        let size = (w.len() - 8) as u32;
        w[4..8].copy_from_slice(&size.to_le_bytes());
        assert!(inspect(&w).other);
        let clean = strip(&w).unwrap();
        assert!(!inspect(&clean).other);
        assert_eq!(clean[20] & 0x08, 0, "EXIF flag cleared");
        assert_eq!(u32::from_le_bytes(clean[4..8].try_into().unwrap()) as usize, clean.len() - 8);
    }

    #[test]
    fn malformed_input_is_rejected_without_panicking() {
        let src = jpeg_with_exif();
        for cut in [3, 6, 20, 40, src.len() / 2] {
            let _ = inspect(&src[..cut]);
            let _ = strip(&src[..cut]);
        }
        assert_eq!(strip(b"not an image"), None);
        let mut bad = b"\xFF\xD8\xFF\xE1\xFF\xFF".to_vec();
        bad.extend_from_slice(&[0; 10]);
        assert_eq!(strip(&bad), None);
    }

    /// A 24×16 progressive JPEG (ten scans, Huffman tables between them).
    const PROGRESSIVE: &str = "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDABQODxIPDRQSEBIXFRQYHjIhHhwcHj0sLiQySUBMS0dARkVQWnNiUFVtVkVGZIhlbXd7gYKBTmCNl4x9lnN+gXz/2wBDARUXFx4aHjshITt8U0ZTfHx8fHx8fHx8fHx8fHx8fHx8fHx8fHx8fHx8fHx8fHx8fHx8fHx8fHx8fHx8fHx8fHz/wgARCAAQABgDASIAAhEBAxEB/8QAFwAAAwEAAAAAAAAAAAAAAAAAAAMEBf/EABcBAAMBAAAAAAAAAAAAAAAAAAACAwT/2gAMAwEAAhADEAAAAc5tL5pKaAbP/8QAFxAAAwEAAAAAAAAAAAAAAAAAAAECEv/aAAgBAQABBQJSKBQKRQZP/8QAFxEAAwEAAAAAAAAAAAAAAAAAAAIDIf/aAAgBAwEBPwFKi1w//8QAGBEBAQADAAAAAAAAAAAAAAAAAQACETH/2gAIAQIBAT8BHcuB2//EABQQAQAAAAAAAAAAAAAAAAAAACD/2gAIAQEABj8CX//EABcQAAMBAAAAAAAAAAAAAAAAAAABESD/2gAIAQEAAT8hyhyg/9oADAMBAAIAAwAAABB0P//EABYRAQEBAAAAAAAAAAAAAAAAAAABEf/aAAgBAwEBPxDNU//EABcRAAMBAAAAAAAAAAAAAAAAAAABESH/2gAIAQIBAT8QKwjaf//EABgQAQEBAQEAAAAAAAAAAAAAAABhAREh/9oACAEBAAE/EIoIooMfHO6//9k=";

    fn plain_jpeg() -> Vec<u8> {
        let img = image::RgbImage::from_fn(40, 24, |x, y| image::Rgb([(x * 6) as u8, (y * 10) as u8, (x * y) as u8]));
        let mut plain = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut plain, 90).encode_image(&img).unwrap();
        plain
    }

    fn progressive_jpeg() -> Vec<u8> {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.decode(PROGRESSIVE).unwrap()
    }

    fn has(b: &[u8], what: &[u8]) -> bool {
        b.windows(what.len()).any(|w| w == what)
    }

    #[test]
    fn nothing_after_the_jpeg_picture_is_kept() {
        for main in [plain_jpeg(), progressive_jpeg()] {
            assert!(!inspect(&main).any());
            assert_eq!(strip(&main).as_ref(), Some(&main), "nothing to remove");
            // A second picture with GPS, as phones append previews and gain maps; then a video.
            let mut src = main.clone();
            src.extend_from_slice(&jpeg_with_exif());
            src.extend_from_slice(b"\0\0\0\x18ftypmp42 and the rest of a motion photo");
            assert!(inspect(&src).any(), "reported");
            let clean = strip(&src).unwrap();
            assert_eq!(clean, main);
            assert!(!has(&clean, b"Exif") && !inspect(&clean).any());
            // Padding is dropped too, but is nothing to warn about.
            let mut padded = main.clone();
            padded.extend_from_slice(&[0; 64]);
            assert!(!inspect(&padded).any());
            assert_eq!(strip(&padded), Some(main));
        }
    }

    #[test]
    fn metadata_between_the_scans_is_removed() {
        let main = progressive_jpeg();
        // Before the Huffman table that follows the first scan.
        let first_scan = main.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
        let at = first_scan + 2 + main[first_scan + 2..].windows(2).position(|w| w == [0xFF, 0xC4]).unwrap();
        let mut src = main[..at].to_vec();
        src.extend_from_slice(b"\xFF\xFE\0\x08secret");
        src.extend_from_slice(&main[at..]);
        assert!(inspect(&src).other);
        let clean = strip(&src).unwrap();
        assert_eq!(clean, main);
        assert_eq!(image::load_from_memory(&clean).unwrap(), image::load_from_memory(&src).unwrap());
    }

    #[test]
    fn jpeg_structures_that_are_not_understood_are_refused() {
        let main = plain_jpeg();
        let scan = main.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
        // A marker that can't be inside a picture's data.
        let mut odd = main.clone();
        let at = scan + 30;
        odd[at..at + 2].copy_from_slice(&[0xFF, 0x4F]);
        assert_eq!(strip(&odd), None);
        // Cut off inside the data: there is nothing after it, so it stays as it is.
        let cut = &main[..main.len() - 10];
        assert_eq!(strip(cut).as_deref(), Some(cut));
        // No picture at all.
        assert_eq!(strip(b"\xFF\xD8\xFF\xD9"), None);
        for src in [main, progressive_jpeg()] {
            for n in 0..src.len() {
                let _ = (inspect(&src[..n]), strip(&src[..n]));
                let mut broken = src.clone();
                broken[n] = 0xFF;
                let _ = (inspect(&broken), strip(&broken));
            }
        }
    }

    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut c = (data.len() as u32).to_be_bytes().to_vec();
        c.extend_from_slice(kind);
        c.extend_from_slice(data);
        let crc = c[4..].iter().fold(!0u32, |c, &b| (0..8).fold(c ^ b as u32, |c, _| if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 }));
        c.extend_from_slice(&(!crc).to_be_bytes());
        c
    }

    #[test]
    fn png_and_webp_stay_upright() {
        // The EXIF block of the test JPEG (GPS, Make, Orientation = 6), without its header.
        let jpeg = jpeg_with_exif();
        let len = u16::from_be_bytes([jpeg[4], jpeg[5]]) as usize;
        let tiff = &jpeg[12..4 + len];
        let img = image::RgbaImage::from_fn(12, 6, |x, y| image::Rgba([(x * 20) as u8, (y * 40) as u8, 9, 255]));
        let encode = |format| crate::encode::encode(&img, &crate::encode::EncodeOptions { format, ..Default::default() }).unwrap();

        let plain = encode(captare_core::config::ImageFormat::Png);
        let mut png = plain[..33].to_vec();
        png.extend_from_slice(&png_chunk(b"eXIf", tiff));
        png.extend_from_slice(&plain[33..]);

        let plain = encode(captare_core::config::ImageFormat::Webp);
        let mut webp = b"RIFF\0\0\0\0WEBPVP8X\x0A\0\0\0\x08\0\0\0\x0B\0\0\x05\0\0".to_vec();
        webp.extend_from_slice(&plain[12..]);
        webp.extend_from_slice(b"EXIF");
        webp.extend_from_slice(&(tiff.len() as u32).to_le_bytes());
        webp.extend_from_slice(tiff);
        webp.extend_from_slice(&[0][..tiff.len() & 1]);
        let size = (webp.len() - 8) as u32;
        webp[4..8].copy_from_slice(&size.to_le_bytes());

        for src in [png, webp] {
            let shown = crate::encode::decode(&src).unwrap();
            assert_eq!(shown.dimensions(), (6, 12), "turned");
            assert!(inspect(&src).gps);
            let clean = strip(&src).unwrap();
            assert_eq!(crate::encode::decode(&clean).unwrap(), shown);
            assert!(!inspect(&clean).any(), "{:?}", inspect(&clean));
            assert!(!has(&clean, b"PhoneCo"));
            // Data behind the picture is reported and removed.
            let mut more = clean.clone();
            more.extend_from_slice(b"something else");
            assert!(inspect(&more).any());
            assert_eq!(strip(&more), Some(clean));
        }
    }
}
