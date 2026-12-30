//! Desktop Duplication: one output of the first graphics adapter, cropped to a rectangle, with
//! the mouse pointer drawn in, as FFmpeg's `ddagrab` filter (libavfilter/vsrc_ddagrab.c) gives
//! it: frames stay on the graphics card until something needs them in memory.

use anyhow::{Context, Result, anyhow, bail};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO, IDXGIAdapter, IDXGIAdapter1,
    IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::core::Interface;

/// A rectangle in an output's own pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

/// The pointer as Desktop Duplication last described it.
#[derive(Default)]
struct Pointer {
    visible: bool,
    /// Top left of the shape, in the output's pixels.
    x: i32,
    y: i32,
    shape: Vec<u8>,
    info: DXGI_OUTDUPL_POINTER_SHAPE_INFO,
}

/// What [`Dda::acquire`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Acquired {
    /// The screen (or the pointer) changed.
    New,
    /// Nothing changed before the timeout: the last picture still holds.
    Same,
}

pub struct Dda {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    output: IDXGIOutput1,
    dup: Option<IDXGIOutputDuplication>,
    area: Area,
    draw_mouse: bool,
    /// The area of the last desktop picture (BGRA, on the graphics card).
    frame: ID3D11Texture2D,
    /// For reading [`Dda::frame`] back.
    staging: ID3D11Texture2D,
    /// [`Dda::frame`] in memory, read when it changed.
    cpu: Vec<u8>,
    cpu_fresh: bool,
    have_frame: bool,
    pointer: Pointer,
}

/// The first graphics adapter (as `ddagrab` uses the default device) and its output `index`.
fn adapter_output(index: u32) -> Result<(IDXGIAdapter1, IDXGIOutput1)> {
    // SAFETY: plain DXGI calls; the interfaces are released when dropped.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().context("DXGI")?;
        let adapter = factory.EnumAdapters1(0).context("no graphics adapter")?;
        let output = adapter.EnumOutputs(index).with_context(|| format!("no output {index} on the first graphics adapter"))?;
        Ok((adapter, output.cast::<IDXGIOutput1>()?))
    }
}

/// The Windows name of output `index` of the first adapter (`\\.\DISPLAY1`).
pub fn output_name(index: u32) -> Result<[u16; 32]> {
    let (_, output) = adapter_output(index)?;
    // SAFETY: a valid output.
    Ok(unsafe { output.GetDesc() }?.DeviceName)
}

/// The number the output named `name` has now.
pub fn output_named(name: &[u16; 32]) -> Option<u32> {
    (0..).map_while(|i| output_name(i).ok().map(|n| (i, n))).find(|(_, n)| n == name).map(|(i, _)| i)
}

/// A Direct3D 11 device on `adapter` that can also run the video processor and hardware
/// encoders.
pub fn device(adapter: &IDXGIAdapter) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let levels: [D3D_FEATURE_LEVEL; 3] = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_0];
    let (mut dev, mut ctx) = (None, None);
    // SAFETY: valid adapter and out pointers.
    unsafe {
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )
        .context("creating a Direct3D 11 device")?;
    }
    Ok((dev.ok_or_else(|| anyhow!("no device"))?, ctx.ok_or_else(|| anyhow!("no device context"))?))
}

pub fn texture(device: &ID3D11Device, w: u32, h: u32, staging: bool) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: if staging { D3D11_USAGE_STAGING } else { D3D11_USAGE_DEFAULT },
        BindFlags: if staging { 0 } else { (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32 },
        CPUAccessFlags: if staging { D3D11_CPU_ACCESS_READ.0 as u32 } else { 0 },
        MiscFlags: 0,
    };
    let mut t = None;
    // SAFETY: valid description and out pointer.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut t)) }.context("creating a texture")?;
    t.ok_or_else(|| anyhow!("no texture"))
}

impl Dda {
    /// Duplicate output `index` of the first adapter, keeping `area` (inside the output).
    pub fn new(index: u32, area: Area, draw_mouse: bool) -> Result<Dda> {
        let (adapter, output) = adapter_output(index)?;
        let (device, context) = device(&adapter.cast()?)?;
        // SAFETY: valid output and device.
        let desc = unsafe { output.GetDesc() }?;
        let (ow, oh) = ((desc.DesktopCoordinates.right - desc.DesktopCoordinates.left) as i64, (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top) as i64);
        if area.w == 0 || area.h == 0 || area.x < 0 || area.y < 0 || area.x as i64 + area.w as i64 > ow || area.y as i64 + area.h as i64 > oh {
            bail!("the area {area:?} is not inside output {index} ({ow}x{oh})");
        }
        // SAFETY: valid output and device.
        let dup = unsafe { output.DuplicateOutput(&device) }.context("starting Desktop Duplication")?;
        let frame = texture(&device, area.w, area.h, false)?;
        let staging = texture(&device, area.w, area.h, true)?;
        Ok(Dda {
            device,
            context,
            output,
            dup: Some(dup),
            area,
            draw_mouse,
            frame,
            staging,
            cpu: vec![0; area.w as usize * area.h as usize * 4],
            cpu_fresh: false,
            have_frame: false,
            pointer: Pointer::default(),
        })
    }

    /// Wait up to `timeout_ms` for a new desktop picture.
    pub fn acquire(&mut self, timeout_ms: u32) -> Result<Acquired> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut res: Option<IDXGIResource> = None;
        let dup = self.dup.as_ref().ok_or_else(|| anyhow!("Desktop Duplication is not active"))?;
        // SAFETY: valid duplication and out pointers.
        match unsafe { dup.AcquireNextFrame(timeout_ms, &mut info, &mut res) } {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(Acquired::Same),
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                // A mode change, a secure desktop, a full-screen switch: release the old
                // duplication before making a new one (Windows refuses two at once).
                log::debug!("Desktop Duplication lost access ({e}); starting it again");
                self.dup = None;
                // SAFETY: valid output and device.
                self.dup = Some(unsafe { self.output.DuplicateOutput(&self.device) }.context("restarting Desktop Duplication")?);
                return Ok(Acquired::Same);
            }
            Err(e) => return Err(e).context("Desktop Duplication"),
        }
        let r = self.take(&info, res);
        // SAFETY: a frame was acquired above.
        if let Some(dup) = &self.dup {
            let _ = unsafe { dup.ReleaseFrame() };
        }
        r
    }

    fn take(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO, res: Option<IDXGIResource>) -> Result<Acquired> {
        let mut changed = false;
        if info.LastMouseUpdateTime != 0 {
            self.pointer.visible = info.PointerPosition.Visible.as_bool();
            if self.pointer.visible {
                self.pointer.x = info.PointerPosition.Position.x;
                self.pointer.y = info.PointerPosition.Position.y;
            }
            changed = self.draw_mouse;
        }
        if info.PointerShapeBufferSize > 0 {
            let mut buf = vec![0u8; info.PointerShapeBufferSize as usize];
            let (mut needed, mut shape) = (0u32, DXGI_OUTDUPL_POINTER_SHAPE_INFO::default());
            // SAFETY: the buffer has the size given.
            if let Some(dup) = &self.dup
                && unsafe { dup.GetFramePointerShape(buf.len() as u32, buf.as_mut_ptr().cast(), &mut needed, &mut shape) }.is_ok()
            {
                self.pointer.shape = buf;
                self.pointer.info = shape;
                changed |= self.draw_mouse;
            }
        }
        if info.LastPresentTime != 0
            && let Some(res) = res
        {
            let tex: ID3D11Texture2D = res.cast()?;
            let a = self.area;
            let bx = D3D11_BOX { left: a.x as u32, top: a.y as u32, front: 0, right: a.x as u32 + a.w, bottom: a.y as u32 + a.h, back: 1 };
            // SAFETY: both textures are valid; the box is inside the source.
            unsafe { self.context.CopySubresourceRegion(&self.frame, 0, 0, 0, 0, &tex, 0, Some(&bx)) };
            self.have_frame = true;
            self.cpu_fresh = false;
            changed = true;
        }
        Ok(if changed { Acquired::New } else { Acquired::Same })
    }

    /// Whether a desktop picture has arrived yet.
    pub fn has_frame(&self) -> bool {
        self.have_frame
    }

    /// The current picture in memory (BGRA, opaque), pointer drawn when asked, into `out`
    /// (`w * h * 4` bytes, rows tightly packed).
    pub fn read(&mut self, out: &mut Vec<u8>) -> Result<()> {
        let (w, h) = (self.area.w as usize, self.area.h as usize);
        if !self.cpu_fresh && self.have_frame {
            // SAFETY: valid textures; the mapping is read within its pitch and unmapped.
            unsafe {
                self.context.CopyResource(&self.staging, &self.frame);
                let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                self.context.Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut m)).context("reading the screen picture")?;
                let src = std::slice::from_raw_parts(m.pData as *const u8, m.RowPitch as usize * (h - 1) + w * 4);
                for y in 0..h {
                    self.cpu[y * w * 4..(y + 1) * w * 4].copy_from_slice(&src[y * m.RowPitch as usize..y * m.RowPitch as usize + w * 4]);
                }
                self.context.Unmap(&self.staging, 0);
            }
            for px in self.cpu.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
            self.cpu_fresh = true;
        }
        out.clear();
        out.extend_from_slice(&self.cpu);
        if self.draw_mouse && self.pointer.visible && !self.pointer.shape.is_empty() {
            draw_pointer(out, w, h, self.pointer.x - self.area.x, self.pointer.y - self.area.y, &self.pointer.shape, &self.pointer.info);
        }
        Ok(())
    }
}

/// Draw a Desktop Duplication pointer shape onto a BGRA picture with its top left at (px, py),
/// the way Windows draws each shape type.
pub fn draw_pointer(out: &mut [u8], w: usize, h: usize, px: i32, py: i32, shape: &[u8], info: &DXGI_OUTDUPL_POINTER_SHAPE_INFO) {
    const MONOCHROME: u32 = 1;
    const COLOR: u32 = 2;
    const MASKED_COLOR: u32 = 4;
    let sw = info.Width as i32;
    let pitch = info.Pitch as usize;
    let sh = if info.Type == MONOCHROME { info.Height as i32 / 2 } else { info.Height as i32 };
    for sy in 0..sh {
        let y = py + sy;
        if y < 0 || y >= h as i32 {
            continue;
        }
        for sx in 0..sw {
            let x = px + sx;
            if x < 0 || x >= w as i32 {
                continue;
            }
            let d = (y as usize * w + x as usize) * 4;
            match info.Type {
                MONOCHROME => {
                    let byte = sx as usize / 8;
                    let bit = 0x80 >> (sx % 8);
                    let and = shape.get(sy as usize * pitch + byte).is_some_and(|b| b & bit != 0);
                    let xor = shape.get((sy + sh) as usize * pitch + byte).is_some_and(|b| b & bit != 0);
                    for c in 0..3 {
                        let mut v = out[d + c];
                        if !and {
                            v = 0;
                        }
                        if xor {
                            v ^= 0xFF;
                        }
                        out[d + c] = v;
                    }
                }
                COLOR => {
                    let s = sy as usize * pitch + sx as usize * 4;
                    let Some(p) = shape.get(s..s + 4) else { continue };
                    let a = p[3] as u32;
                    for c in 0..3 {
                        out[d + c] = ((p[c] as u32 * a + out[d + c] as u32 * (255 - a) + 127) / 255) as u8;
                    }
                }
                MASKED_COLOR => {
                    let s = sy as usize * pitch + sx as usize * 4;
                    let Some(p) = shape.get(s..s + 4) else { continue };
                    if p[3] == 0 {
                        out[d..d + 3].copy_from_slice(&p[..3]);
                    } else {
                        for c in 0..3 {
                            out[d + c] ^= p[c];
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_shapes() {
        let mut pic = vec![100u8; 4 * 4 * 4];
        // Color: half-transparent white at (1,1).
        let info = DXGI_OUTDUPL_POINTER_SHAPE_INFO { Type: 2, Width: 1, Height: 1, Pitch: 4, ..Default::default() };
        draw_pointer(&mut pic, 4, 4, 1, 1, &[255, 255, 255, 128], &info);
        assert_eq!(pic[(4 + 1) * 4], ((255 * 128 + 100 * 127 + 127) / 255) as u8);
        // Monochrome: AND 0, XOR 1 = white... AND 1, XOR 1 = inverted.
        let mut pic = vec![100u8; 4 * 4 * 4];
        let info = DXGI_OUTDUPL_POINTER_SHAPE_INFO { Type: 1, Width: 8, Height: 2, Pitch: 1, ..Default::default() };
        draw_pointer(&mut pic, 4, 4, 0, 0, &[0b0100_0000, 0b1100_0000], &info);
        assert_eq!(&pic[0..3], &[255, 255, 255]);
        assert_eq!(&pic[4..7], &[155, 155, 155]);
        // Off the picture: nothing happens, nothing panics.
        draw_pointer(&mut pic, 4, 4, -10, 50, &[0xFF, 0xFF], &info);
    }

    /// Duplicates the primary output for real: only with CAPTARE_LIVE_CAPTURE_TESTS=1 (reads
    /// the screen, shows nothing).
    #[test]
    fn duplicates_the_screen() {
        if std::env::var("CAPTARE_LIVE_CAPTURE_TESTS").as_deref() != Ok("1") {
            return;
        }
        let mut d = Dda::new(0, Area { x: 0, y: 0, w: 320, h: 200 }, true).unwrap();
        let mut got = false;
        for _ in 0..20 {
            got |= d.acquire(100).unwrap() == Acquired::New && d.has_frame();
            if got {
                break;
            }
        }
        assert!(got, "no desktop picture in 2 s");
        let mut buf = Vec::new();
        d.read(&mut buf).unwrap();
        assert_eq!(buf.len(), 320 * 200 * 4);
        assert!(buf.chunks(4).all(|p| p[3] == 255));
    }
}
