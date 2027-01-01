//! HEIF, HEIC and AVIF: ISO base media files that hold pictures as "items".
//!
//! Items are found by their byte offset in the file, so nothing may move: private data is
//! blanked where it is. What stays is what the picture items point at; every other byte of
//! the picture data is zeroed, and boxes that hold something else become empty `free` boxes.
//! Files with a movie part (image sequences, animations) are refused: their data is found
//! through tables this doesn't read.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use super::{Block, Cut, DAMAGED, Fill, JPEG_INSIDE};

/// The brands of still pictures and image sequences.
const BRANDS: &[[u8; 4]] = &[*b"mif1", *b"mif2", *b"mif3", *b"msf1", *b"heic", *b"heix", *b"heim", *b"heis", *b"hevc", *b"hevx", *b"avif", *b"avis"];

/// Item types that are picture data, or say how pictures are put together.
const PICTURES: &[[u8; 4]] = &[
    *b"hvc1", *b"hev1", *b"hvc2", *b"hvt1", *b"lhv1", *b"av01", *b"avc1", *b"vvc1", *b"evc1", *b"j2k1", *b"unci", *b"jpeg", *b"mski", *b"grid", *b"iovl", *b"iden", *b"tmap",
];

/// More boxes to change than any picture has.
const MAX_BOXES: usize = 100_000;

/// The `uuid` box type Adobe defines for XMP.
const XMP_UUID: [u8; 16] = [0xBE, 0x7A, 0xCF, 0xCB, 0x97, 0xA9, 0x42, 0xE8, 0x9C, 0x71, 0x99, 0x94, 0x91, 0xE3, 0xAF, 0xAC];

/// Whether the file starts with the type box of a HEIF or AVIF picture.
pub(super) fn is_heif(b: &[u8]) -> bool {
    if b.get(4..8) != Some(b"ftyp") {
        return false;
    }
    let size = b.get(..4).map_or(0, |s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as usize);
    let brands = b.get(8..size.min(b.len())).unwrap_or_default();
    // Major brand, a version number, then the compatible brands.
    brands.chunks_exact(4).enumerate().any(|(i, c)| i != 1 && BRANDS.iter().any(|x| x == c))
}

#[derive(Debug, Clone, Copy)]
struct Boxed {
    kind: [u8; 4],
    start: usize,
    body: usize,
    end: usize,
}

/// The box at `at`, which must end by `end`.
fn box_at(b: &[u8], at: usize, end: usize) -> Option<Boxed> {
    let mut r = Reader { b: b.get(..end)?, at };
    let size = r.uint(4)?;
    let kind = r.kind()?;
    let size = match size {
        0 => (end - at) as u64,
        1 => r.uint(8)?,
        n => n,
    };
    let box_end = at.checked_add(usize::try_from(size).ok()?)?;
    (box_end >= r.at && box_end <= end).then_some(Boxed { kind, start: at, body: r.at, end: box_end })
}

/// All boxes in `range`, which they must fill.
fn boxes(b: &[u8], mut at: usize, end: usize) -> Option<Vec<Boxed>> {
    let mut out = Vec::new();
    while at < end {
        let x = box_at(b, at, end)?;
        at = x.end;
        out.push(x);
        if out.len() > 100_000 {
            return None;
        }
    }
    Some(out)
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn bytes(&mut self, n: usize) -> Option<&[u8]> {
        let s = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(s)
    }

    /// A big-endian number of 0 to 8 bytes.
    fn uint(&mut self, n: usize) -> Option<u64> {
        (n <= 8).then_some(())?;
        Some(self.bytes(n)?.iter().fold(0, |v, x| v << 8 | *x as u64))
    }

    fn kind(&mut self) -> Option<[u8; 4]> {
        self.bytes(4)?.try_into().ok()
    }

    /// A zero-terminated string.
    fn string(&mut self) -> Option<&[u8]> {
        let rest = self.b.get(self.at..)?;
        let n = rest.iter().position(|x| *x == 0)?;
        self.at += n + 1;
        Some(&rest[..n])
    }
}

struct Item {
    id: u32,
    kind: [u8; 4],
    xmp: bool,
}

struct Location {
    /// Offsets count from the `idat` box, not from the start of the file.
    in_idat: bool,
    extents: Vec<(u64, u64)>,
}

/// Turn a box into an empty `free` box of the same size.
fn free(cuts: &mut Vec<Cut>, x: Boxed, kind: Block) {
    cuts.push(Cut::new(x.start + 4..x.end, kind, Fill::Free(x.body - x.start - 4)));
}

/// What has to change for the file to carry no private data.
pub(super) fn plan(b: &[u8]) -> Result<Vec<Cut>, &'static str> {
    let mut cuts = Vec::new();
    // The boxes holding item data: `mdat` bodies, and the `idat` inside `meta`.
    let mut data = Vec::new();
    let mut idat = None;
    let mut meta = None;
    let mut at = 0;
    while at < b.len() {
        // Something a phone or an editor put behind the picture, such as a second file. The
        // picture items are checked below to lie before it.
        let Some(x) = box_at(b, at, b.len()).filter(|x| at == 0 || &x.kind != b"ftyp") else {
            cuts.push(Cut::new(at..b.len(), Block::AfterPicture, Fill::Drop));
            break;
        };
        at = x.end;
        if cuts.len() > MAX_BOXES {
            return Err(DAMAGED);
        }
        match &x.kind {
            b"ftyp" => {}
            b"meta" if meta.is_none() => meta = Some(x),
            // One or two in a real file; each is compared with every item.
            b"mdat" if data.len() < 100 => data.push(x.body..x.end),
            b"mdat" => return Err(DAMAGED),
            b"free" | b"skip" => cuts.push(Cut::new(x.body..x.end, Block::Other, Fill::Zero)),
            b"moov" | b"moof" => return Err("it holds a movie or an animation, whose metadata can't be removed safely"),
            b"uuid" if b.get(x.body..).is_some_and(|r| r.starts_with(&XMP_UUID)) => free(&mut cuts, x, Block::Xmp),
            _ => free(&mut cuts, x, Block::Other),
        }
    }

    let meta = meta.ok_or(DAMAGED)?;
    // Version 0 and no flags.
    if b.get(meta.body..meta.body + 4) != Some(&[0; 4]) {
        return Err(DAMAGED);
    }
    let (mut items, mut locations, mut primary) = (Vec::new(), HashMap::new(), None);
    // Items that are shown, or that pictures are made from.
    let mut needed = Vec::new();
    for x in boxes(b, meta.body + 4, meta.end).ok_or(DAMAGED)? {
        match &x.kind {
            b"hdlr" | b"dinf" | b"grpl" => {}
            b"pitm" => primary = Some(read_primary(b, x).ok_or(DAMAGED)?),
            b"iinf" => items = read_items(b, x).ok_or(DAMAGED)?,
            b"iloc" => locations = read_locations(b, x)?,
            b"iref" => needed = read_references(b, x).ok_or(DAMAGED)?,
            b"idat" => idat = Some(x.body..x.end),
            b"iprp" => read_properties(b, x, &mut cuts)?,
            b"ipro" => return Err("it is protected"),
            b"free" | b"skip" => cuts.push(Cut::new(x.body..x.end, Block::Other, Fill::Zero)),
            _ => free(&mut cuts, x, Block::Other),
        }
    }
    needed.push(primary.ok_or(DAMAGED)?);
    let shown: HashSet<u32> = items.iter().filter(|i: &&Item| PICTURES.contains(&i.kind)).map(|i| i.id).collect();
    if needed.iter().any(|id| !shown.contains(id)) {
        return Err("it holds a kind of picture that isn't understood");
    }

    // Where each item's data is, as ranges of the file.
    let mut pictures = Vec::new();
    let mut others: Vec<(Range<usize>, Block)> = Vec::new();
    // Bounds what a hostile file can make this do: the parts of all items, and how much
    // JPEG data is looked through.
    let (mut parts, mut jpeg) = (0, 0usize);
    for item in &items {
        let Some(l) = locations.get(&item.id) else { continue };
        parts += l.extents.len();
        if parts > 1_000_000 {
            return Err(DAMAGED);
        }
        for &(offset, len) in &l.extents {
            let base = if l.in_idat { idat.as_ref().ok_or(DAMAGED)?.start } else { 0 };
            let start = usize::try_from(offset).ok().and_then(|o| o.checked_add(base)).ok_or(DAMAGED)?;
            let end = usize::try_from(len).ok().and_then(|n| start.checked_add(n)).ok_or(DAMAGED)?;
            let held = |r: &Range<usize>| start >= r.start && end <= r.end;
            // Length 0 stands for "all of it", which no camera writes.
            let inside = if l.in_idat { idat.as_ref().is_some_and(held) } else { data.iter().any(held) };
            if len == 0 || !inside {
                return Err(DAMAGED);
            }
            if PICTURES.contains(&item.kind) {
                if &item.kind == b"jpeg" {
                    // In pieces, its metadata could not be looked for.
                    if l.extents.len() != 1 {
                        return Err(DAMAGED);
                    }
                    jpeg = jpeg.saturating_add(end - start);
                    if jpeg > b.len() {
                        return Err(DAMAGED);
                    }
                    if super::jpeg_has_metadata(&b[start..end]) {
                        return Err(JPEG_INSIDE);
                    }
                }
                pictures.push(start..end);
            } else {
                let kind = if &item.kind == b"Exif" { Block::Exif } else if item.xmp { Block::Xmp } else { Block::Other };
                others.push((start..end, kind));
            }
        }
    }

    let pictures = super::merged(pictures);
    others.sort_by_key(|r| r.0.start);
    let in_a_picture = |r: &Range<usize>| pictures.get(pictures.partition_point(|p| p.end <= r.start)).is_some_and(|p| p.start < r.end);
    if others.windows(2).any(|w| w[1].0.start < w[0].0.end) || others.iter().any(|o| in_a_picture(&o.0)) {
        return Err(DAMAGED);
    }
    let mut exif_seen = false;
    for (r, kind) in &others {
        let fill = match kind {
            // Which way up the picture is stays, as in the other formats.
            Block::Exif if !std::mem::replace(&mut exif_seen, true) => Fill::Exif(super::turned_in_exif(&b[r.clone()])),
            Block::Xmp => Fill::Space,
            _ => Fill::Zero,
        };
        cuts.push(Cut::new(r.clone(), *kind, fill));
    }
    // Whatever in the data no item is made of: left-overs of earlier edits, hidden data.
    let used = pictures.into_iter().chain(others.into_iter().map(|o| o.0)).collect();
    let used = super::merged(used);
    for space in data.into_iter().chain(idat) {
        for gap in super::gaps(space, &used) {
            cuts.push(Cut::new(gap, Block::Other, Fill::Zero));
        }
    }
    Ok(cuts)
}

fn reader(b: &[u8], x: Boxed) -> Option<(Reader<'_>, u8)> {
    let mut r = Reader { b: &b[..x.end], at: x.body };
    let version = r.uint(1)? as u8;
    r.uint(3)?;
    Some((r, version))
}

/// Properties describe the pixels (`ipco`) and say which item has which (`ipma`). Text
/// about the picture, private extensions and left-overs among them are removed.
fn read_properties(b: &[u8], x: Boxed, cuts: &mut Vec<Cut>) -> Result<(), &'static str> {
    let empty = |cuts: &mut Vec<Cut>, x: Boxed| cuts.push(Cut::new(x.body..x.end, Block::Other, Fill::Zero));
    for c in boxes(b, x.body, x.end).ok_or(DAMAGED)? {
        match &c.kind {
            b"ipma" => {}
            b"ipco" => {
                for p in boxes(b, c.body, c.end).ok_or(DAMAGED)? {
                    match &p.kind {
                        b"free" | b"skip" => empty(cuts, p),
                        // Description, alternative text, creation and change times,
                        // capture time stamp, and private extensions.
                        b"udes" | b"altt" | b"crtt" | b"mdft" | b"itai" | b"uuid" | b"xml " | b"bxml" => free(cuts, p, Block::Other),
                        _ => {}
                    }
                }
            }
            b"free" | b"skip" => empty(cuts, c),
            _ => free(cuts, c, Block::Other),
        }
        if cuts.len() > MAX_BOXES {
            return Err(DAMAGED);
        }
    }
    Ok(())
}

fn read_primary(b: &[u8], x: Boxed) -> Option<u32> {
    let (mut r, version) = reader(b, x)?;
    Some(r.uint(if version == 0 { 2 } else { 4 })? as u32)
}

fn read_items(b: &[u8], x: Boxed) -> Option<Vec<Item>> {
    let (r, version) = reader(b, x)?;
    let first = r.at + if version == 0 { 2 } else { 4 };
    let (mut out, mut ids) = (Vec::new(), HashSet::new());
    for e in boxes(b, first, x.end)? {
        let (mut r, version) = reader(b, e)?;
        if &e.kind != b"infe" || !(version == 2 || version == 3) {
            return None;
        }
        let id = r.uint(if version == 2 { 2 } else { 4 })? as u32;
        let protection = r.uint(2)?;
        let kind = r.kind()?;
        r.string()?;
        let xmp = &kind == b"mime" && r.string()? == b"application/rdf+xml";
        if protection != 0 || !ids.insert(id) {
            return None;
        }
        out.push(Item { id, kind, xmp });
    }
    Some(out)
}

fn read_locations(b: &[u8], x: Boxed) -> Result<HashMap<u32, Location>, &'static str> {
    let elsewhere = "its data is stored in a way that isn't understood";
    let (mut r, version) = reader(b, x).ok_or(DAMAGED)?;
    let mut n = |len: usize| r.uint(len).ok_or(DAMAGED);
    if version > 2 {
        return Err(elsewhere);
    }
    let sizes = n(2)? as usize;
    let (offset, length, base) = (sizes >> 12, sizes >> 8 & 0xF, sizes >> 4 & 0xF);
    let index = if version == 0 { 0 } else { sizes & 0xF };
    // Without lengths an entry takes no room, and a small file could list billions.
    if length == 0 {
        return Err(elsewhere);
    }
    let count = n(if version == 2 { 4 } else { 2 })?;
    let mut out = HashMap::new();
    for _ in 0..count {
        let id = n(if version == 2 { 4 } else { 2 })? as u32;
        let method = if version == 0 { 0 } else { n(2)? & 0xF };
        let external = n(2)? != 0;
        let base = n(base)?;
        if method > 1 || external {
            return Err(elsewhere);
        }
        let mut extents = Vec::new();
        for _ in 0..n(2)? {
            n(index)?;
            let at = base.checked_add(n(offset)?).ok_or(DAMAGED)?;
            extents.push((at, n(length)?));
        }
        if out.insert(id, Location { in_idat: method == 1, extents }).is_some() {
            return Err(elsewhere);
        }
    }
    Ok(out)
}

/// The items that others are made from (`dimg`, `base`), and thumbnails and extra planes.
fn read_references(b: &[u8], x: Boxed) -> Option<Vec<u32>> {
    let (r, version) = reader(b, x)?;
    let len = if version == 0 { 2 } else { 4 };
    let mut out = Vec::new();
    for e in boxes(b, r.at, x.end)? {
        let mut r = Reader { b: &b[..e.end], at: e.body };
        let from = r.uint(len)? as u32;
        let to = (0..r.uint(2)?).map(|_| r.uint(len).map(|v| v as u32)).collect::<Option<Vec<_>>>()?;
        match &e.kind {
            b"dimg" | b"base" => out.extend(to),
            b"thmb" | b"auxl" => out.push(from),
            _ => {}
        }
    }
    Some(out)
}
