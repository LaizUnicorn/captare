//! Small see-through windows drawn from memory: they let every click through and never take
//! the focus.

use anyhow::{Context, Result, bail};
use captare_core::Rect;
use windows::Win32::Foundation::{COLORREF, HWND, POINT, SIZE};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, SW_HIDE, SW_SHOWNOACTIVATE, ShowWindow, ULW_ALPHA, UpdateLayeredWindow, WINDOW_EX_STYLE, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

/// Belongs to the thread that made it, and goes away with this value.
pub(super) struct Layered(pub HWND);

impl Layered {
    pub fn new(topmost: bool) -> Result<Layered> {
        let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | if topmost { WS_EX_TOPMOST } else { WINDOW_EX_STYLE(0) };
        // SAFETY: a window of a system class, destroyed on drop.
        let hwnd = unsafe { CreateWindowExW(ex, windows::core::w!("STATIC"), windows::core::w!("Captare"), WS_POPUP, 0, 0, 1, 1, None, None, None, None) }.context("creating a see-through window")?;
        Ok(Layered(hwnd))
    }

    /// Show `pixels` (BGRA, the colors already multiplied by the alpha, rows tightly packed)
    /// at `r`, in the screen's pixels.
    pub fn show(&self, r: Rect, pixels: &[u8]) -> Result<()> {
        if r.is_empty() || pixels.len() != r.w as usize * r.h as usize * 4 {
            bail!("a picture of {} bytes doesn't fit {}", pixels.len(), crate::util::rect_text(&r));
        }
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: r.w,
                biHeight: -r.h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: the bitmap has exactly the size of `pixels`; every handle is released below.
        unsafe {
            let dc = CreateCompatibleDC(None);
            let mut bits = std::ptr::null_mut();
            let bmp = match CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(b) if !bits.is_null() => b,
                other => {
                    let _ = DeleteDC(dc);
                    other.context("creating a bitmap")?;
                    bail!("a bitmap without memory");
                }
            };
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u8>(), pixels.len());
            let old = SelectObject(dc, bmp.into());
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
            let (at, size, from) = (POINT { x: r.x, y: r.y }, SIZE { cx: r.w, cy: r.h }, POINT::default());
            let done = UpdateLayeredWindow(self.0, None, Some(&at), Some(&size), Some(dc), Some(&from), COLORREF(0), Some(&blend), ULW_ALPHA);
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
            done.context("drawing a see-through window")?;
            let _ = ShowWindow(self.0, SW_SHOWNOACTIVATE);
        }
        Ok(())
    }

    pub fn hide(&self) {
        // SAFETY: our own window.
        let _ = unsafe { ShowWindow(self.0, SW_HIDE) };
    }
}

impl Drop for Layered {
    fn drop(&mut self) {
        // SAFETY: made on this thread (the handle can't leave it).
        let _ = unsafe { DestroyWindow(self.0) };
    }
}
