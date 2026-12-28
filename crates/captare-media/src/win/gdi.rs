//! GDI screen capture of a rectangle of the virtual screen, with the pointer drawn in: what
//! FFmpeg's `gdigrab` device (libavdevice/gdigrab.c) does (BitBlt with CAPTUREBLT, the cursor
//! drawn with DrawIcon at its hot spot).

use anyhow::{Result, bail};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBITMAP, HDC,
    HGDIOBJ, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{CURSOR_SHOWING, CURSORINFO, DrawIcon, GetCursorInfo, GetIconInfo, GetWindowRect, ICONINFO, IsIconic, IsWindow};

/// The top left corner of a window as it is seen (without its invisible edges), in physical
/// pixels. `None` while it is closed or minimized.
pub fn window_place(hwnd: isize) -> Option<(i32, i32)> {
    let hwnd = HWND(hwnd as *mut _);
    // SAFETY: plain calls; a handle that is no window (any more) only makes them fail.
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        let mut r = RECT::default();
        DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, std::mem::size_of::<RECT>() as u32).or_else(|_| GetWindowRect(hwnd, &mut r)).ok()?;
        Some((r.left, r.top))
    }
}

pub struct Gdi {
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    draw_mouse: bool,
    screen: HDC,
    mem: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
}

// SAFETY: the DCs and bitmap are only used by the thread that owns the Gdi (&mut self).
unsafe impl Send for Gdi {}

impl Gdi {
    /// `x, y, w, h`: physical virtual-screen pixels.
    pub fn new(x: i32, y: i32, w: u32, h: u32, draw_mouse: bool) -> Result<Gdi> {
        if w == 0 || h == 0 {
            bail!("nothing to capture");
        }
        // SAFETY: plain GDI object creation; everything is released in Drop.
        unsafe {
            let screen = GetDC(None);
            if screen.is_invalid() {
                bail!("no screen device context");
            }
            let mem = CreateCompatibleDC(Some(screen));
            if mem.is_invalid() {
                ReleaseDC(None, screen);
                bail!("no device context for the screen picture");
            }
            let bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bmp = match CreateDIBSection(Some(mem), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(b) => b,
                Err(e) => {
                    let _ = DeleteDC(mem);
                    ReleaseDC(None, screen);
                    bail!("no bitmap for the screen picture: {e}");
                }
            };
            let old = SelectObject(mem, bmp.into());
            Ok(Gdi { x, y, w, h, draw_mouse, screen, mem, bmp, old, bits: bits.cast() })
        }
    }

    /// Grab the same size from `x, y` from now on.
    pub fn move_to(&mut self, x: i32, y: i32) {
        (self.x, self.y) = (x, y);
    }

    /// Grab the screen now into `out` (BGRA, opaque, rows tightly packed).
    pub fn grab(&mut self, out: &mut Vec<u8>) -> Result<()> {
        // SAFETY: the DCs and bitmap are valid; the DIB has w*h*4 bytes.
        unsafe {
            BitBlt(self.mem, 0, 0, self.w as i32, self.h as i32, Some(self.screen), self.x, self.y, SRCCOPY | CAPTUREBLT)?;
            if self.draw_mouse {
                self.cursor();
            }
            let n = self.w as usize * self.h as usize * 4;
            out.clear();
            out.extend_from_slice(std::slice::from_raw_parts(self.bits, n));
        }
        for px in out.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        Ok(())
    }

    /// gdigrab's paint_mouse_pointer: the icon at the pointer minus its hot spot.
    unsafe fn cursor(&self) {
        let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
        // SAFETY: valid structure; the icon info's bitmaps are deleted after use.
        unsafe {
            if GetCursorInfo(&mut ci).is_err() || ci.flags.0 & CURSOR_SHOWING.0 == 0 {
                return;
            }
            let mut ii = ICONINFO::default();
            let (mut hx, mut hy) = (0, 0);
            if GetIconInfo(ci.hCursor.into(), &mut ii).is_ok() {
                hx = ii.xHotspot as i32;
                hy = ii.yHotspot as i32;
                if !ii.hbmMask.is_invalid() {
                    let _ = DeleteObject(ii.hbmMask.into());
                }
                if !ii.hbmColor.is_invalid() {
                    let _ = DeleteObject(ii.hbmColor.into());
                }
            }
            let POINT { x, y } = ci.ptScreenPos;
            let _ = DrawIcon(self.mem, x - hx - self.x, y - hy - self.y, ci.hCursor.into());
        }
    }
}

impl Drop for Gdi {
    fn drop(&mut self) {
        // SAFETY: the objects were created in new() and are released once.
        unsafe {
            SelectObject(self.mem, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.mem);
            ReleaseDC(Some(HWND::default()), self.screen);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads the screen for real: only with CAPTARE_LIVE_CAPTURE_TESTS=1 (shows nothing).
    #[test]
    fn grabs_the_screen() {
        if std::env::var("CAPTARE_LIVE_CAPTURE_TESTS").as_deref() != Ok("1") {
            return;
        }
        let mut g = Gdi::new(0, 0, 33, 17, true).unwrap();
        let mut buf = Vec::new();
        g.grab(&mut buf).unwrap();
        assert_eq!(buf.len(), 33 * 17 * 4);
    }
}
