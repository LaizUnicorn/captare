//! Video encoders behind one interface, set up as Captare's ffmpeg commands set them up:
//!
//! * `-c:v libx264 -crf Q -preset P -g G -pix_fmt yuv420p` ([`Kind::X264`]);
//! * `-c:v libx265 -crf Q -preset P -x265-params log-level=error -g G` ([`Kind::X265`]);
//! * `-c:v libvpx-vp9 -b:v 0 -crf Q -deadline D -cpu-used C -row-mt 1` ([`Kind::Vp9`]);
//! * the graphics card's H.264 / HEVC encoder through Media Foundation ([`Kind::Hardware`]),
//!   in place of h264_nvenc / h264_amf / h264_qsv;
//! * `-c:v libx264 -qp 0 -preset ultrafast` for the near-lossless intermediate is replaced by
//!   [`crate::lossless`] (exactly lossless, cheaper), so it is not here.
//!
//! Packets come out as the muxers take them: H.264 / HEVC length-prefixed (4 bytes), with the
//! decoder configuration (avcC / hvcC) built the way libavformat builds it from the encoder's
//! global header (libavformat/avc.c, hevc.c; movenc.c and matroskaenc.c).
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use anyhow::{Result, bail};

use crate::types::{Codec, Packet, Rational, annexb_to_lengths};

/// Which encoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    X264,
    X265,
    Vp9,
    #[cfg(windows)]
    Hardware(crate::win::mft::Vendor),
}

/// Where the packets go: avcC / hvcC differ between containers (movenc writes an hvcC with
/// array_completeness set for `hvc1`, matroskaenc without).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Container {
    Mp4,
    Matroska,
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub kind: Kind,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// 0 (best) - 51 for H.264 / HEVC; VP9 takes 0 - 63.
    pub quality: u32,
    /// x264 / x265 preset ("veryfast", "medium"...).
    pub preset: String,
    /// libvpx: realtime rather than good deadline, and its cpu-used.
    pub realtime: bool,
    pub cpu_used: i32,
    /// `-g`: keyframe distance in frames, None for the encoder's default.
    pub gop: Option<u32>,
    pub container: Container,
}

enum Inner {
    X264(captare_codecs::x264::Encoder),
    X265(captare_codecs::x265::Encoder),
    Vp9(captare_codecs::vpx::Encoder),
    #[cfg(windows)]
    Hardware(crate::win::mft::HwEncoder),
}

/// A video encoder taking I420 (software) or NV12 (hardware) pictures with pts in 1/fps.
pub struct Encoder {
    inner: Inner,
    s: Settings,
    /// The decoder configuration, once known (the hardware encoders give it with their
    /// first packet).
    extradata: Option<Vec<u8>>,
    /// Packets that came before the configuration was known.
    out: Vec<Packet>,
    /// Hardware: the times (100 ns) of the pictures sent, to give packets back in 1/fps.
    #[cfg(windows)]
    sent: std::collections::VecDeque<i64>,
}

impl Encoder {
    pub fn new(s: &Settings) -> Result<Encoder> {
        let q = s.quality.min(if s.kind == Kind::Vp9 { 63 } else { 51 });
        let (inner, extradata) = match s.kind {
            Kind::X264 => {
                let mut options = vec![("crf".to_string(), q.to_string())];
                if let Some(g) = s.gop {
                    options.push(("keyint".into(), g.to_string()));
                }
                #[cfg(test)]
                options.extend(crate::x264_banner::asm(s.width).map(|a| ("asm".to_string(), a.to_string())));
                let e = captare_codecs::x264::Encoder::new(&captare_codecs::x264::Settings {
                    width: s.width,
                    height: s.height,
                    csp: captare_codecs::x264::Csp::I420,
                    fps: (s.fps, 1),
                    time_base: (1, s.fps),
                    preset: s.preset.clone(),
                    tune: None,
                    options,
                })?;
                let x = crate::avc::avcc(e.headers())?;
                (Inner::X264(e), Some(x))
            }
            Kind::X265 => {
                let mut x = captare_codecs::x265::Settings::recording(s.width, s.height, s.fps, q as f32);
                x.preset = s.preset.clone();
                x.keyint = s.gop;
                let e = captare_codecs::x265::Encoder::new(&x)?;
                let h = crate::hevc::hvcc_from_annexb(e.headers(), s.container == Container::Mp4)?;
                (Inner::X265(e), Some(h))
            }
            Kind::Vp9 => {
                let e = captare_codecs::vpx::Encoder::new(&captare_codecs::vpx::Settings {
                    width: s.width,
                    height: s.height,
                    time_base: (1, s.fps),
                    fps: (s.fps, 1),
                    crf: q,
                    deadline: if s.realtime { captare_codecs::vpx::Deadline::Realtime } else { captare_codecs::vpx::Deadline::Good },
                    cpu_used: s.cpu_used,
                    row_mt: true,
                    keyint: s.gop,
                })?;
                // libvpxenc gives no extradata, and matroskaenc writes no CodecPrivate for VP9.
                let x = Vec::new();
                (Inner::Vp9(e), Some(x))
            }
            #[cfg(windows)]
            Kind::Hardware(vendor) => {
                let e = crate::win::mft::HwEncoder::new(&crate::win::mft::HwSettings {
                    vendor,
                    hevc: false,
                    width: s.width,
                    height: s.height,
                    fps: s.fps,
                    quality: q,
                    gop: s.gop.unwrap_or(s.fps * 2),
                })?;
                (Inner::Hardware(e), None)
            }
        };
        Ok(Encoder {
            inner,
            s: s.clone(),
            extradata,
            out: Vec::new(),
            #[cfg(windows)]
            sent: Default::default(),
        })
    }

    /// The same encoder for HEVC (x265 / the graphics card's HEVC encoder).
    pub fn new_hevc(s: &Settings) -> Result<Encoder> {
        match s.kind {
            #[cfg(windows)]
            Kind::Hardware(vendor) => {
                let q = s.quality.min(51);
                let e = crate::win::mft::HwEncoder::new(&crate::win::mft::HwSettings {
                    vendor,
                    hevc: true,
                    width: s.width,
                    height: s.height,
                    fps: s.fps,
                    quality: q,
                    gop: s.gop.unwrap_or(s.fps * 2),
                })?;
                Ok(Encoder { inner: Inner::Hardware(e), s: Settings { kind: s.kind, ..s.clone() }, extradata: None, out: Vec::new(), sent: Default::default() })
            }
            _ => Encoder::new(&Settings { kind: Kind::X265, ..s.clone() }),
        }
    }

    pub fn codec(&self) -> Codec {
        match &self.inner {
            Inner::X264(_) => Codec::H264,
            Inner::X265(_) => Codec::Hevc,
            Inner::Vp9(_) => Codec::Vp9,
            #[cfg(windows)]
            Inner::Hardware(e) => {
                if e.is_hevc() {
                    Codec::Hevc
                } else {
                    Codec::H264
                }
            }
        }
    }

    /// The picture layout it takes: NV12 for the hardware encoders, else I420.
    pub fn wants_nv12(&self) -> bool {
        #[cfg(windows)]
        return matches!(self.inner, Inner::Hardware(_));
        #[cfg(not(windows))]
        false
    }

    /// The decoder configuration (avcC / hvcC / vpcC), None until the first packet for the
    /// hardware encoders.
    pub fn extradata(&self) -> Option<&[u8]> {
        self.extradata.as_deref()
    }

    pub fn time_base(&self) -> Rational {
        Rational::new(1, self.s.fps as i64)
    }

    /// Encode one picture (pts in 1/fps). Planes: Y, U, V (I420) or Y, UV (NV12), each with
    /// its stride. Gives the packets now ready.
    pub fn encode(&mut self, planes: &[&[u8]], strides: &[usize], pts: i64) -> Result<Vec<Packet>> {
        match &mut self.inner {
            Inner::X264(e) => {
                if let Some(f) = e.encode(planes, strides, pts, false)? {
                    self.out.push(Packet { track: 0, pts: f.pts, dts: f.dts, duration: 0, keyframe: f.keyframe, data: annexb_to_lengths(&f.data) });
                }
            }
            Inner::X265(e) => {
                if let Some(f) = e.encode(planes, strides, pts, false)? {
                    self.out.push(Packet { track: 0, pts: f.pts, dts: f.dts, duration: 0, keyframe: f.keyframe, data: annexb_to_lengths(&f.data) });
                }
            }
            Inner::Vp9(e) => {
                for p in e.encode(planes, strides, pts, 0, false)? {
                    self.out.push(Packet { track: 0, pts: p.pts, dts: p.pts, duration: 1, keyframe: p.keyframe, data: p.data });
                }
            }
            #[cfg(windows)]
            Inner::Hardware(e) => {
                let (w, h) = (self.s.width as usize, self.s.height as usize);
                let mut nv12 = Vec::with_capacity(w * h * 3 / 2);
                for (i, (p, s)) in planes.iter().zip(strides).take(2).enumerate() {
                    for r in 0..if i == 0 { h } else { h / 2 } {
                        nv12.extend_from_slice(&p[r * s..r * s + w]);
                    }
                }
                let t = pts * 10_000_000 / self.s.fps as i64;
                self.sent.push_back(t);
                e.encode(&nv12, t, 10_000_000 / self.s.fps as i64, false)?;
                self.take_hw();
            }
        }
        Ok(self.ready())
    }

    #[cfg(windows)]
    fn take_hw(&mut self) {
        let Inner::Hardware(e) = &mut self.inner else { return };
        let hevc = e.is_hevc();
        let fps = self.s.fps as i64;
        while let Some(p) = e.take() {
            if self.extradata.is_none() {
                let ps = crate::win::mft::HwEncoder::parameter_sets(&p.data, hevc);
                let x = if hevc { crate::hevc::hvcc_from_annexb(&ps, self.s.container == Container::Mp4) } else { crate::avc::avcc(&ps) };
                match x {
                    Ok(x) => self.extradata = Some(x),
                    Err(e) => log::warn!("the encoder's first packet has no usable parameter sets: {e:#}"),
                }
            }
            // Back to 1/fps, rounded to the nearest picture.
            let to = |t: i64| (t * fps + 5_000_000) / 10_000_000;
            self.out.push(Packet { track: 0, pts: to(p.pts), dts: to(p.dts), duration: 0, keyframe: p.keyframe, data: annexb_to_lengths(&p.data) });
        }
    }

    /// The packets once the configuration is known (until then they wait).
    fn ready(&mut self) -> Vec<Packet> {
        if self.extradata.is_none() {
            return Vec::new();
        }
        std::mem::take(&mut self.out)
    }

    /// The packets the encoder still holds.
    pub fn finish(&mut self) -> Result<Vec<Packet>> {
        match &mut self.inner {
            Inner::X264(e) => {
                while let Some(f) = e.flush()? {
                    self.out.push(Packet { track: 0, pts: f.pts, dts: f.dts, duration: 0, keyframe: f.keyframe, data: annexb_to_lengths(&f.data) });
                }
            }
            Inner::X265(e) => {
                while let Some(f) = e.flush()? {
                    self.out.push(Packet { track: 0, pts: f.pts, dts: f.dts, duration: 0, keyframe: f.keyframe, data: annexb_to_lengths(&f.data) });
                }
            }
            Inner::Vp9(e) => {
                for p in e.flush()? {
                    self.out.push(Packet { track: 0, pts: p.pts, dts: p.pts, duration: 1, keyframe: p.keyframe, data: p.data });
                }
            }
            #[cfg(windows)]
            Inner::Hardware(e) => {
                e.finish()?;
                self.take_hw();
            }
        }
        if self.extradata.is_none() && !self.out.is_empty() {
            bail!("the encoder gave no parameter sets");
        }
        Ok(std::mem::take(&mut self.out))
    }
}
