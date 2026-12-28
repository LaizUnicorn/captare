//! The webcam: which there are, and their pictures for the small window Captare shows while
//! recording. A camera is only touched by the `cameras` and `camera` commands.

use anyhow::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Camera {
    /// What the system knows it by.
    pub id: String,
    pub name: String,
}

/// Takes a picture (width, height, BGRA rows without gaps); `false` ends the camera.
pub type Sink<'a> = dyn FnMut(u32, u32, &[u8]) -> Result<bool> + 'a;

#[cfg(target_os = "linux")]
pub use crate::linux::camera::{list, run};
#[cfg(windows)]
pub use crate::win::camera::{list, run};

/// Whether the mode `a` (width, height, frames per second) suits pictures `want` wide better
/// than `b`: smooth ones first, then the smallest that is wide enough.
pub fn better(a: (u32, u32, f64), b: (u32, u32, f64), want: u32) -> bool {
    let key = |(w, _, fps): (u32, u32, f64)| (fps < 14.0, w < want, if w < want { u32::MAX - w } else { w }, (fps - 30.0).abs() as u32);
    key(a) < key(b)
}

/// The rows of a picture without gaps, opaque; `stride` is negative when they go from the
/// bottom up. `None` when `data` is too short for it.
pub fn packed(data: &[u8], w: u32, h: u32, stride: i32) -> Option<Vec<u8>> {
    let (row, h) = (w as usize * 4, h as usize);
    let step = (stride.unsigned_abs() as usize).max(row);
    if row == 0 || h == 0 || data.len() < step * (h - 1) + row {
        return None;
    }
    let mut out = Vec::with_capacity(row * h);
    for y in 0..h {
        let at = if stride < 0 { h - 1 - y } else { y } * step;
        out.extend_from_slice(&data[at..at + row]);
    }
    // The fourth byte is unused in what cameras give.
    out.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mode_for_a_small_window() {
        let best = |modes: &[(u32, u32, f64)], want| *modes.iter().reduce(|b, a| if better(*a, *b, want) { a } else { b }).unwrap();
        let modes = [(1920, 1080, 30.0), (640, 480, 30.0), (320, 240, 30.0), (640, 480, 5.0), (1280, 720, 60.0), (640, 480, 60.0)];
        assert_eq!(best(&modes, 480), (640, 480, 30.0));
        assert_eq!(best(&modes, 640), (640, 480, 30.0));
        // None is wide enough: the widest. A slow one only when all are.
        assert_eq!(best(&modes, 4000), (1920, 1080, 30.0));
        assert_eq!(best(&[(1920, 1080, 5.0), (320, 240, 15.0)], 640), (320, 240, 15.0));
        assert_eq!(best(&[(1920, 1080, 5.0)], 640), (1920, 1080, 5.0));
    }

    #[test]
    fn rows_are_put_in_order() {
        // 1x2 with 4 bytes of padding a row.
        let data = [1, 2, 3, 0, 9, 9, 9, 9, 4, 5, 6, 0];
        assert_eq!(packed(&data, 1, 2, 8), Some(vec![1, 2, 3, 255, 4, 5, 6, 255]));
        assert_eq!(packed(&data, 1, 2, -8), Some(vec![4, 5, 6, 255, 1, 2, 3, 255]));
        assert_eq!(packed(&data, 1, 3, 8), None);
        assert_eq!(packed(&[], 0, 0, 0), None);
    }
}
