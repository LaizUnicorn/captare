//! Screenshots of monitors in HDR mode. GDI gives those with the wrong brightness: Windows
//! shows ordinary programs brighter there ("SDR content brightness") and GDI doesn't take that
//! back. Desktop Duplication gives the real light values, from which the colors the programs
//! drew are worked out again. Only used while a monitor is in HDR mode.

use anyhow::{Context, Result, anyhow, bail};
use captare_core::Rect;
use image::RgbaImage;
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO, DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
    DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SDR_WHITE_LEVEL, DISPLAYCONFIG_SOURCE_DEVICE_NAME, DisplayConfigGetDeviceInfo,
    GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
};
use windows::Win32::Foundation::{HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_ROTATE90, DXGI_MODE_ROTATION_ROTATE180, DXGI_MODE_ROTATION_ROTATE270,
};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_OUTDUPL_FRAME_INFO, IDXGIAdapter, IDXGIFactory1, IDXGIOutput, IDXGIOutput5, IDXGIOutputDuplication, IDXGIResource};
use windows::core::Interface;

/// A monitor in HDR mode.
struct Hdr {
    /// Its name, as `\\.\DISPLAY1`.
    name: [u16; 32],
    /// The light of an ordinary program's white, 1.0 being 80 nits.
    white: f32,
}

fn header<T>(kind: windows::Win32::Devices::Display::DISPLAYCONFIG_DEVICE_INFO_TYPE, adapter: LUID, id: u32) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
    DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: kind, size: std::mem::size_of::<T>() as u32, adapterId: adapter, id }
}

fn monitors() -> Vec<Hdr> {
    // SAFETY: the buffers have the sizes Windows gave; each request's header tells its size.
    unsafe {
        let (mut np, mut nm) = (0, 0);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm).is_err() {
            return Vec::new();
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None).is_err() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for p in &paths[..(np as usize).min(paths.len())] {
            let (adapter, target) = (p.targetInfo.adapterId, p.targetInfo.id);
            let mut color = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO { header: header::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>(DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO, adapter, target), ..Default::default() };
            // The second bit: advanced color is on.
            if DisplayConfigGetDeviceInfo(&mut color.header) != 0 || color.Anonymous.value & 2 == 0 {
                continue;
            }
            let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL { header: header::<DISPLAYCONFIG_SDR_WHITE_LEVEL>(DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, adapter, target), ..Default::default() };
            let level = if DisplayConfigGetDeviceInfo(&mut white.header) == 0 { white.SDRWhiteLevel } else { 0 };
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME { header: header::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>(DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, p.sourceInfo.adapterId, p.sourceInfo.id), ..Default::default() };
            if DisplayConfigGetDeviceInfo(&mut source.header) == 0 {
                out.push(Hdr { name: source.viewGdiDeviceName, white: if level > 0 { level as f32 / 1000.0 } else { 1.0 } });
            }
        }
        out
    }
}

/// Replace the parts of `img` (the screen's area `r`) that are on monitors in HDR mode. What
/// can't be had stays as it is.
pub(super) fn correct(img: &mut RgbaImage, r: Rect) {
    let hdr = monitors();
    if hdr.is_empty() {
        return;
    }
    // SAFETY: plain DXGI enumeration.
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return };
        for adapter in (0..).map_while(|i| factory.EnumAdapters1(i).ok()) {
            for output in (0..).map_while(|i| adapter.EnumOutputs(i).ok()) {
                let Ok(d) = output.GetDesc() else { continue };
                let Some(h) = hdr.iter().find(|h| h.name == d.DeviceName) else { continue };
                let screen = super::to_rect(&d.DesktopCoordinates);
                let Some(part) = screen.intersect(&r) else { continue };
                let t = std::time::Instant::now();
                let Ok(adapter) = adapter.cast::<IDXGIAdapter>() else { continue };
                match grab(&adapter, &output, h.white, d.Rotation) {
                    Ok(all) if (all.width() as i32, all.height() as i32) == (screen.w, screen.h) => {
                        let cut = image::imageops::crop_imm(&all, (part.x - screen.x) as u32, (part.y - screen.y) as u32, part.w as u32, part.h as u32).to_image();
                        image::imageops::replace(img, &cut, (part.x - r.x) as i64, (part.y - r.y) as i64);
                        log::debug!("HDR monitor: white at {:.0} nits, {} ms", h.white * 80.0, t.elapsed().as_millis());
                    }
                    Ok(all) => log::warn!("HDR monitor: a picture of {}×{} for a screen of {}×{}", all.width(), all.height(), screen.w, screen.h),
                    Err(e) => log::warn!("HDR monitor: the colors of this capture may be off: {e:#}"),
                }
            }
        }
    }
}

/// The whole output, in the colors of an ordinary screen, without the pointer.
fn grab(adapter: &IDXGIAdapter, output: &IDXGIOutput, white: f32, rotation: DXGI_MODE_ROTATION) -> Result<RgbaImage> {
    // SAFETY: valid interfaces and out pointers; the mapping is read within its pitch.
    unsafe {
        let (mut dev, mut ctx) = (None, None);
        D3D11CreateDevice(adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx))
            .context("creating a Direct3D 11 device")?;
        let (dev, ctx) = (dev.ok_or_else(|| anyhow!("no device"))?, ctx.ok_or_else(|| anyhow!("no device context"))?);
        let dup: IDXGIOutputDuplication = output.cast::<IDXGIOutput5>()?.DuplicateOutput1(&dev, 0, &[DXGI_FORMAT_R16G16B16A16_FLOAT]).context("starting Desktop Duplication")?;
        for _ in 0..10 {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            dup.AcquireNextFrame(200, &mut info, &mut res).context("waiting for the screen's picture")?;
            let Some(res) = res.filter(|_| info.LastPresentTime != 0) else {
                // Only the pointer moved.
                dup.ReleaseFrame()?;
                continue;
            };
            let tex: ID3D11Texture2D = match res.cast() {
                Ok(t) => t,
                Err(e) => {
                    let _ = dup.ReleaseFrame();
                    return Err(e.into());
                }
            };
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut desc);
            if desc.Format != DXGI_FORMAT_R16G16B16A16_FLOAT {
                let _ = dup.ReleaseFrame();
                bail!("unexpected pixel format {:?}", desc.Format);
            }
            let staging = D3D11_TEXTURE2D_DESC { Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, MiscFlags: 0, MipLevels: 1, ArraySize: 1, ..desc };
            let mut copy = None;
            dev.CreateTexture2D(&staging, None, Some(&mut copy)).context("creating a texture")?;
            let copy = copy.ok_or_else(|| anyhow!("no texture"))?;
            ctx.CopyResource(&copy, &tex);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut m)).context("reading the screen's picture")?;
            let (w, h) = (desc.Width as usize, desc.Height as usize);
            let to = ToSdr::new(white);
            let mut out = Vec::with_capacity(w * h * 4);
            for y in 0..h {
                let row = std::slice::from_raw_parts(m.pData.cast::<u8>().add(y * m.RowPitch as usize).cast::<[u16; 4]>(), w);
                out.extend(row.iter().flat_map(|p| to.pixel([p[0], p[1], p[2]])));
            }
            ctx.Unmap(&copy, 0);
            let _ = dup.ReleaseFrame();
            let img = RgbaImage::from_raw(desc.Width, desc.Height, out).ok_or_else(|| anyhow!("bad picture size"))?;
            // The duplicated picture is as the panel has it, not as it is turned.
            return Ok(match rotation {
                DXGI_MODE_ROTATION_ROTATE90 => image::imageops::rotate90(&img),
                DXGI_MODE_ROTATION_ROTATE180 => image::imageops::rotate180(&img),
                DXGI_MODE_ROTATION_ROTATE270 => image::imageops::rotate270(&img),
                _ => img,
            });
        }
        bail!("no picture of the screen came")
    }
}

/// A 16-bit float.
fn half(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let (e, m) = ((h >> 10 & 31) as i32, (h & 1023) as f32);
    sign * match e {
        0 => m * 2f32.powi(-24),
        31 => 65504.0,
        _ => (1.0 + m / 1024.0) * 2f32.powi(e - 15),
    }
}

fn srgb(v: f32) -> u8 {
    let v = v.clamp(0.0, 1.0);
    let s = if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
    (s * 255.0).round() as u8
}

/// Light values into the colors of an ordinary screen.
struct ToSdr {
    /// For each 16-bit float.
    table: Vec<u8>,
    white: f32,
}

impl ToSdr {
    fn new(white: f32) -> ToSdr {
        let white = white.max(0.1);
        ToSdr { table: (0..=u16::MAX).map(|h| srgb(half(h) / white)).collect(), white }
    }

    fn pixel(&self, p: [u16; 3]) -> [u8; 4] {
        let v = p.map(|c| half(c) / self.white);
        let top = v[0].max(v[1]).max(v[2]);
        if top <= 1.002 {
            // What ordinary programs draw comes out exactly.
            let [r, g, b] = p.map(|c| self.table[c as usize]);
            return [r, g, b, 255];
        }
        // Brighter than that: keep the hue, and go towards white the brighter it is.
        let mix = 0.6 * (1.0 - 1.0 / top);
        let [r, g, b] = v.map(|c| srgb((c.max(0.0) / top) * (1.0 - mix) + mix));
        [r, g, b, 255]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_floats() {
        assert_eq!([0x0000, 0x3c00, 0x4000, 0xbc00, 0x3800].map(half), [0.0, 1.0, 2.0, -1.0, 0.5]);
    }

    #[test]
    fn ordinary_colors_come_back_and_bright_ones_keep_their_hue() {
        // White at 200 nits.
        let to = ToSdr::new(2.5);
        assert_eq!(to.pixel([0x4100; 3]), [255; 4]); // 2.5
        assert_eq!(to.pixel([0; 3]), [0, 0, 0, 255]);
        // 0.2140 of white is sRGB 127 or 128.
        let mid = to.pixel([0x3848; 3])[0]; // 0.535
        assert!((127..=128).contains(&mid), "{mid}");
        let [r, g, b, _] = to.pixel([0x4900, 0x3c00, 0x3c00]); // 10, 1, 1
        assert!(r == 255 && g == b && g < 255, "{r} {g} {b}");
    }
}
