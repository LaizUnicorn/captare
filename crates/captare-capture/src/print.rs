//! Printing a picture with Captare's own page layout: margins, turned and scaled to the
//! paper, centered.

use image::RgbaImage;

/// How a picture is put on the page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    pub margin_mm: f32,
    /// Turn it when it fits the paper better that way.
    pub rotate: bool,
    /// Shrink it to fit between the margins.
    pub shrink: bool,
    /// Enlarge a small one until it fills them.
    pub enlarge: bool,
    /// In the middle of the page, else at its top left.
    pub center: bool,
}

/// The paper, in the printer's dots.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Paper {
    pub width: i32,
    pub height: i32,
    /// Dots per inch, across and down.
    pub dpi: (i32, i32),
    /// The edge the printer can't reach, left and top.
    pub edge: (i32, i32),
    /// What it can print on.
    pub printable: (i32, i32),
}

/// Where a picture goes, in printable dots, and whether it is turned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placed {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub turned: bool,
}

/// The size a pixel is printed at when the picture isn't scaled: a screen's 96 to an inch.
const SCREEN_DPI: f64 = 96.0;

/// Put a picture of `w` × `h` pixels on `paper`.
pub fn place(w: u32, h: u32, paper: &Paper, l: &Layout) -> Placed {
    let (dx, dy) = (f64::from(paper.dpi.0.max(1)), f64::from(paper.dpi.1.max(1)));
    // The margins, at least as wide as the printer's own; the page keeps half its size.
    let margin = f64::from(l.margin_mm.max(0.0)) / 25.4;
    let side = |m: f64, edge: i32, printable: i32, full: i32| {
        let near = (m - f64::from(edge)).clamp(0.0, f64::from(printable) / 4.0);
        let far = (m - f64::from(full - edge - printable)).clamp(0.0, f64::from(printable) / 4.0);
        (near, (f64::from(printable) - near - far).max(1.0))
    };
    let (left, room_w) = side(margin * dx, paper.edge.0, paper.printable.0, paper.width);
    let (top, room_h) = side(margin * dy, paper.edge.1, paper.printable.1, paper.height);
    // In inches, as dots needn't be square.
    let (area_w, area_h) = (room_w / dx, room_h / dy);
    let turned = l.rotate && (w > h) != (area_w > area_h) && w != h;
    let (w, h) = if turned { (h, w) } else { (w, h) };
    let (w, h) = (f64::from(w.max(1)) / SCREEN_DPI, f64::from(h.max(1)) / SCREEN_DPI);
    let fit = (area_w / w).min(area_h / h);
    let scale = if (fit < 1.0 && l.shrink) || (fit > 1.0 && l.enlarge) { fit } else { 1.0 };
    let (pw, ph) = (w * scale * dx, h * scale * dy);
    let at = |start: f64, room: f64, size: f64| if l.center { start + (room - size) / 2.0 } else { start };
    let dots = |v: f64| v.round() as i32;
    Placed { x: dots(at(left, room_w, pw)), y: dots(at(top, room_h, ph)), w: dots(pw).max(1), h: dots(ph).max(1), turned }
}

/// The options that make CUPS' `lp` lay a picture out like [`place`]. CUPS turns a picture
/// to fit the paper by itself.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn lp_options(l: &Layout, landscape: bool) -> Vec<String> {
    let margin = (l.margin_mm.max(0.0) * 72.0 / 25.4).round();
    let mut v: Vec<String> = ["left", "right", "top", "bottom"].iter().map(|s| format!("page-{s}={margin}")).collect();
    v.push(format!("print-scaling={}", if l.enlarge { "fit" } else if l.shrink { "auto-fit" } else { "none" }));
    if !l.enlarge && !l.shrink {
        v.push(format!("ppi={SCREEN_DPI}"));
    }
    v.push(format!("position={}", if l.center { "center" } else { "top-left" }));
    // 3 is upright, 4 a quarter turn.
    v.push(format!("orientation-requested={}", if l.rotate && landscape { 4 } else { 3 }));
    v
}

/// Print `img`, on the printer chosen in the system's dialog (`ask`) or the default one.
/// `Ok(false)`: the dialog was cancelled.
#[cfg(windows)]
pub fn print(img: &RgbaImage, l: &Layout, ask: bool, name: &str) -> anyhow::Result<bool> {
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    // A thread of its own: the dialog wants a single-threaded apartment.
    std::thread::scope(|s| {
        let work = || {
            // SAFETY: COM is started and ended on this thread, around the dialog.
            let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
            let r = print_here(img, l, ask, name);
            if com {
                // SAFETY: balances the CoInitializeEx above.
                unsafe { CoUninitialize() };
            }
            r
        };
        s.spawn(work).join().map_err(|_| anyhow::anyhow!("printing crashed"))?
    })
}

#[cfg(windows)]
fn print_here(img: &RgbaImage, l: &Layout, ask: bool, name: &str) -> anyhow::Result<bool> {
    use windows::Win32::Foundation::{GlobalFree, HWND};
    use windows::Win32::Graphics::Gdi::DeleteDC;
    use windows::Win32::UI::Controls::Dialogs::{CommDlgExtendedError, PD_HIDEPRINTTOFILE, PD_NOPAGENUMS, PD_NOSELECTION, PD_RETURNDC, PD_RETURNDEFAULT, PRINTDLGW, PrintDlgW};
    let flags = PD_RETURNDC | if ask { PD_NOPAGENUMS | PD_NOSELECTION | PD_HIDEPRINTTOFILE } else { PD_RETURNDEFAULT };
    let mut d = PRINTDLGW { lStructSize: std::mem::size_of::<PRINTDLGW>() as u32, Flags: flags, nCopies: 1, ..Default::default() };
    // In front of Captare's window when that is the one in use.
    let front = crate::foreground_window();
    if ask && crate::win::is_own_window(front) {
        d.hwndOwner = HWND(front as *mut _);
    }
    // SAFETY: the struct is filled in as documented and outlives the call; the two memory
    // blocks it hands out are freed once, and the printer's DC is deleted once.
    unsafe {
        let chosen = PrintDlgW(&mut d).as_bool();
        for m in [d.hDevMode, d.hDevNames] {
            if !m.is_invalid() {
                let _ = GlobalFree(Some(m));
            }
        }
        if !chosen {
            let code = CommDlgExtendedError().0;
            // 0x1008 is "no default printer".
            anyhow::ensure!(code == 0, "{}", if code == 0x1008 { "no printer is set up on this PC".into() } else { format!("the print dialog failed (error {code:#x})") });
            return Ok(false);
        }
        anyhow::ensure!(!d.hDC.is_invalid(), "the printer can't be used");
        let r = draw(d.hDC, img, l, name, None);
        let _ = DeleteDC(d.hDC);
        r.map(|()| true)
    }
}

/// Send `img` to the printer behind `dc` as one page; `file`: write there what would be
/// printed (for printers that make files).
#[cfg(windows)]
fn draw(dc: windows::Win32::Graphics::Gdi::HDC, img: &RgbaImage, l: &Layout, name: &str, file: Option<&std::path::Path>) -> anyhow::Result<()> {
    use anyhow::Context as _;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::Storage::Xps::{AbortDoc, DOCINFOW, EndDoc, EndPage, StartDocW, StartPage};
    use windows::core::PCWSTR;
    // SAFETY: only reads numbers of a valid DC.
    let cap = |c| unsafe { GetDeviceCaps(Some(dc), c) };
    let paper = Paper {
        width: cap(PHYSICALWIDTH),
        height: cap(PHYSICALHEIGHT),
        dpi: (cap(LOGPIXELSX), cap(LOGPIXELSY)),
        edge: (cap(PHYSICALOFFSETX), cap(PHYSICALOFFSETY)),
        printable: (cap(HORZRES), cap(VERTRES)),
    };
    let at = place(img.width(), img.height(), &paper, l);
    log::debug!("printing {}×{} at {at:?} on {paper:?}", img.width(), img.height());
    let turned = at.turned.then(|| image::imageops::rotate90(img));
    let img = turned.as_ref().unwrap_or(img);
    let (w, h) = img.dimensions();
    // Paper is white: what is see-through shows it.
    let mut rows = Vec::with_capacity(w as usize * h as usize * 4);
    for p in img.pixels() {
        let [r, g, b, a] = p.0.map(u32::from);
        let on_white = |c: u32| ((c * a + 255 * (255 - a) + 127) / 255) as u8;
        rows.extend_from_slice(&[on_white(b), on_white(g), on_white(r), 0]);
    }
    let info = BITMAPINFO {
        // A negative height: the rows go from the top down.
        bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w as i32, biHeight: -(h as i32), biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
        ..Default::default()
    };
    let wide = |s: &std::ffi::OsStr| std::os::windows::ffi::OsStrExt::encode_wide(s).chain(Some(0)).collect::<Vec<u16>>();
    let (title, out) = (wide(name.as_ref()), file.map(|f| wide(f.as_os_str())));
    let doc = DOCINFOW { cbSize: std::mem::size_of::<DOCINFOW>() as i32, lpszDocName: PCWSTR(title.as_ptr()), lpszOutput: out.as_ref().map_or(PCWSTR::null(), |o| PCWSTR(o.as_ptr())), ..Default::default() };
    // SAFETY: the DC is a printer's; the strings, the header and the pixels outlive the calls.
    unsafe {
        let job = StartDocW(dc, &doc);
        anyhow::ensure!(job > 0, "the printer did not take the job: {}", windows::core::Error::from_win32());
        let page = (|| {
            anyhow::ensure!(StartPage(dc) > 0, "the page could not be started");
            SetStretchBltMode(dc, HALFTONE);
            let lines = StretchDIBits(dc, at.x, at.y, at.w, at.h, 0, 0, w as i32, h as i32, Some(rows.as_ptr().cast()), &info, DIB_RGB_COLORS, SRCCOPY);
            anyhow::ensure!(lines != 0 && lines != GDI_ERROR, "the picture could not be drawn");
            anyhow::ensure!(EndPage(dc) > 0, "the page could not be finished");
            Ok(())
        })();
        if page.is_err() {
            AbortDoc(dc);
            return page.context("printing");
        }
        anyhow::ensure!(EndDoc(dc) > 0, "the printer did not finish the job");
    }
    Ok(())
}

/// Print `img` on the default printer with CUPS' `lp` (there is no dialog to ask with).
#[cfg(not(windows))]
pub fn print(img: &RgbaImage, l: &Layout, _ask: bool, name: &str) -> anyhow::Result<bool> {
    use std::io::Write as _;
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(img.clone()).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)?;
    let mut c = std::process::Command::new("lp");
    c.args(["-t", name]);
    for o in lp_options(l, img.width() > img.height()) {
        c.args(["-o", &o]);
    }
    let mut child = c
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| anyhow::anyhow!("printing needs CUPS (`lp`): {e}"))?;
    if let Some(mut i) = child.stdin.take() {
        // It may stop reading early; what it then says is the better error.
        let _ = i.write_all(&png);
    }
    let out = child.wait_with_output()?;
    anyhow::ensure!(out.status.success(), "lp failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: Layout = Layout { margin_mm: 25.4, rotate: true, shrink: true, enlarge: false, center: true };
    /// 8 × 11 inches at 100 dots, a quarter of an inch out of reach all around.
    const PAPER: Paper = Paper { width: 800, height: 1100, dpi: (100, 100), edge: (25, 25), printable: (750, 1050) };

    #[test]
    fn a_picture_is_put_between_the_margins() {
        // One inch of margin leaves 600 × 900, 75 dots in from where the printer starts.
        let p = place(9600, 9600, &PAPER, &ALL);
        assert_eq!(p, Placed { x: 75, y: 225, w: 600, h: 600, turned: false });
        // Wide on tall paper: turned; the shape stays.
        let p = place(9600, 4800, &PAPER, &ALL);
        assert_eq!((p.turned, p.w, p.h), (true, 450, 900));
        let p = place(9600, 4800, &PAPER, &Layout { rotate: false, center: false, ..ALL });
        assert_eq!(p, Placed { x: 75, y: 75, w: 600, h: 300, turned: false });
        // A small one keeps its size on screen, unless it may grow.
        assert_eq!((place(96, 192, &PAPER, &ALL).w, place(96, 192, &PAPER, &ALL).h), (100, 200));
        let p = place(96, 192, &PAPER, &Layout { enlarge: true, ..ALL });
        assert_eq!((p.w, p.h), (450, 900));
        // Not shrunk: its own size, running over the page.
        assert_eq!(place(9600, 9600, &PAPER, &Layout { shrink: false, ..ALL }).w, 10_000);
        // No margin: up to where the printer reaches; a silly one leaves half the page.
        assert_eq!(place(9600, 9600, &PAPER, &Layout { margin_mm: 0.0, ..ALL }).w, 750);
        assert_eq!(place(9600, 9600, &PAPER, &Layout { margin_mm: 900.0, ..ALL }).w, 375);
        // Dots that aren't square.
        let p = place(9600, 9600, &Paper { dpi: (200, 100), width: 1600, printable: (1500, 1050), edge: (50, 25), ..PAPER }, &ALL);
        assert_eq!((p.w, p.h), (1200, 600));
    }

    #[test]
    fn lp_gets_the_same_layout() {
        let o = lp_options(&ALL, true);
        assert!(o.contains(&"page-left=72".into()) && o.contains(&"print-scaling=auto-fit".into()) && o.contains(&"orientation-requested=4".into()), "{o:?}");
        let o = lp_options(&Layout { rotate: false, shrink: false, center: false, ..ALL }, true);
        assert!(o.contains(&"print-scaling=none".into()) && o.contains(&"position=top-left".into()) && o.contains(&"orientation-requested=3".into()), "{o:?}");
    }

    /// Prints to a file with Windows' own PDF printer; needs it, so only on request.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn a_page_comes_out_of_the_pdf_printer() {
        use windows::Win32::Graphics::Gdi::{CreateDCW, DeleteDC};
        use windows::core::{PCWSTR, w};
        let out = std::env::temp_dir().join("captare-print-test.pdf");
        let _ = std::fs::remove_file(&out);
        let img = RgbaImage::from_fn(800, 300, |x, y| image::Rgba([(x / 4) as u8, (y / 2) as u8, 90, if x < 100 { 0 } else { 255 }]));
        // SAFETY: constant strings; the DC is deleted once.
        unsafe {
            let dc = CreateDCW(w!("WINSPOOL"), w!("Microsoft Print to PDF"), PCWSTR::null(), None);
            assert!(!dc.is_invalid());
            draw(dc, &img, &ALL, "Captare test", Some(&out)).unwrap();
            let _ = DeleteDC(dc);
        }
        for _ in 0..100 {
            if std::fs::metadata(&out).is_ok_and(|m| m.len() > 1000) {
                return println!("{}", out.display());
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("no file");
    }
}
