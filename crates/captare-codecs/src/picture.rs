//! The pictures the decoders give.

use anyhow::{Result, bail};

/// shim/picture.h's `cpicture`.
#[repr(C)]
pub(crate) struct Raw {
    pub planes: [*const u8; 3],
    pub strides: [i64; 3],
    pub id: i64,
    pub width: i32,
    pub height: i32,
    pub hsub: i32,
    pub vsub: i32,
    pub gray: i32,
    pub depth: i32,
    pub rgb: i32,
}

impl Raw {
    pub fn new() -> Raw {
        Raw { planes: [std::ptr::null(); 3], strides: [0; 3], id: 0, width: 0, height: 0, hsub: 0, vsub: 0, gray: 0, depth: 0, rgb: 0 }
    }
}

/// A decoded picture: planar, its planes tightly packed.
#[derive(Debug, Clone, PartialEq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// How many times U and V are halved across and down.
    pub hsub: u8,
    pub vsub: u8,
    /// Bits a sample; above 8 each takes two bytes, little endian.
    pub depth: u8,
    /// The planes are G, B, R rather than Y, U, V.
    pub rgb: bool,
    /// Y, U, V; Y alone when the picture is gray.
    pub planes: Vec<Vec<u8>>,
    /// What was given with the packet the picture came from.
    pub id: i64,
    /// Two fields taken one after the other: whether the top one came first. (Only MPEG-1 and 2
    /// say it here.)
    pub interlaced: Option<bool>,
}

impl Picture {
    /// Copies a library's picture.
    ///
    /// # Safety
    /// Each plane has the rows its size and layout say, `strides` bytes apart.
    pub(crate) unsafe fn copy(r: &Raw) -> Result<Picture> {
        let (w, h) = (r.width as usize, r.height as usize);
        if r.width <= 0 || r.height <= 0 || !(8..=16).contains(&r.depth) || !(0..=1).contains(&r.hsub) || !(0..=1).contains(&r.vsub) {
            bail!("unsupported picture format ({}x{}, {} bits)", r.width, r.height, r.depth);
        }
        let unit = if r.depth > 8 { 2 } else { 1 };
        let mut planes = Vec::with_capacity(3);
        for p in 0..if r.gray != 0 { 1 } else { 3 } {
            let (sx, sy) = if p == 0 { (0, 0) } else { (r.hsub, r.vsub) };
            let (bytes, rows) = (w.div_ceil(1 << sx) * unit, h.div_ceil(1 << sy));
            if r.planes[p].is_null() || (r.strides[p].unsigned_abs() as usize) < bytes {
                bail!("a picture without its planes");
            }
            let mut v = Vec::with_capacity(bytes * rows);
            for y in 0..rows {
                // SAFETY: as the caller promises.
                v.extend_from_slice(unsafe { std::slice::from_raw_parts(r.planes[p].offset(y as isize * r.strides[p] as isize), bytes) });
            }
            planes.push(v);
        }
        Ok(Picture { width: r.width as u32, height: r.height as u32, hsub: r.hsub as u8, vsub: r.vsub as u8, depth: r.depth as u8, rgb: r.rgb != 0, planes, id: r.id, interlaced: None })
    }
}
