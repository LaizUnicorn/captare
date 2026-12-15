//! Hardware H.264 / HEVC encoding through the Media Foundation encoders the graphics card
//! makers ship (NVIDIA NVENC, AMD AMF, Intel Quick Sync), in place of FFmpeg's `h264_nvenc`,
//! `h264_amf`, `h264_qsv` (and HEVC). Pictures go in as NV12 in memory; packets come out as
//! Annex B with their pts/dts.
//!
//! Captare's FFmpeg settings were: NVENC `-preset p4 -tune ll -rc vbr -cq Q -b:v 0`, AMF
//! `-usage transcoding -quality balanced -rc cqp -qp_i Q -qp_p Q [-qp_b Q]`, QSV `-preset
//! veryfast -global_quality Q`, all with `-g fps*2`. Through Media Foundation the closest each
//! encoder offers is used: constant quantizer Q for every frame type (quality mode), low
//! latency, no B-frames, a keyframe every `fps * 2` frames.

use std::collections::VecDeque;
use std::mem::ManuallyDrop;

use anyhow::{Context, Result, anyhow, bail};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
use windows::Win32::System::Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_UI4};
use windows::core::{GUID, Interface, PWSTR};

/// A graphics card maker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vendor {
    Nvidia,
    Amd,
    Intel,
}

impl Vendor {
    fn id(self) -> &'static str {
        match self {
            Vendor::Nvidia => "VEN_10DE",
            Vendor::Amd => "VEN_1002",
            Vendor::Intel => "VEN_8086",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Vendor::Nvidia => "NVIDIA NVENC",
            Vendor::Amd => "AMD AMF",
            Vendor::Intel => "Intel Quick Sync",
        }
    }
}

/// Media Foundation, started once per process (COM in the multithreaded apartment).
pub fn startup() -> Result<()> {
    static DONE: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    DONE.get_or_init(|| {
        // SAFETY: plain COM / MF start-up; never shut down (the process ends instead).
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_FULL).map_err(|e| format!("Media Foundation did not start: {e}"))
        }
    })
    .clone()
    .map_err(|e| anyhow!(e))
}

fn ui4(v: u32) -> VARIANT {
    VARIANT { Anonymous: VARIANT_0 { Anonymous: ManuallyDrop::new(VARIANT_0_0 { vt: VT_UI4, wReserved1: 0, wReserved2: 0, wReserved3: 0, Anonymous: VARIANT_0_0_0 { ulVal: v } }) } }
}

fn boolean(v: bool) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 { vt: VT_BOOL, wReserved1: 0, wReserved2: 0, wReserved3: 0, Anonymous: VARIANT_0_0_0 { boolVal: windows::Win32::Foundation::VARIANT_BOOL(if v { -1 } else { 0 }) } }),
        },
    }
}

/// The hardware encoders of `vendor` for `hevc` or H.264, best first.
fn activates(vendor: Vendor, hevc: bool) -> Result<Vec<IMFActivate>> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: if hevc { MFVideoFormat_HEVC } else { MFVideoFormat_H264 } };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut n = 0u32;
    // SAFETY: MF fills an array it allocates; each entry is taken over and the array freed.
    unsafe {
        MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER, Some(&input), Some(&output), &mut list, &mut n).context("listing hardware video encoders")?;
        let mut all = Vec::new();
        for i in 0..n as usize {
            if let Some(a) = (*list.add(i)).take() {
                all.push(a);
            }
        }
        CoTaskMemFree(Some(list as *const _));
        let mut mine = Vec::new();
        for a in all {
            let mut s = PWSTR::null();
            let mut len = 0;
            if a.GetAllocatedString(&MFT_ENUM_HARDWARE_VENDOR_ID_Attribute, &mut s, &mut len).is_ok() {
                let id = s.to_string().unwrap_or_default();
                CoTaskMemFree(Some(s.0 as *const _));
                if id.eq_ignore_ascii_case(vendor.id()) {
                    mine.push(a);
                }
            }
        }
        Ok(mine)
    }
}

/// Settings of [`HwEncoder::new`].
#[derive(Debug, Clone)]
pub struct HwSettings {
    pub vendor: Vendor,
    pub hevc: bool,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// 0 (best) - 51, as FFmpeg's cq / qp / global_quality.
    pub quality: u32,
    /// Keyframe distance in frames.
    pub gop: u32,
}

/// One encoded picture.
#[derive(Debug, Clone)]
pub struct HwPacket {
    /// Annex B.
    pub data: Vec<u8>,
    /// In 100 ns units.
    pub pts: i64,
    pub dts: i64,
    pub keyframe: bool,
}

pub struct HwEncoder {
    mft: IMFTransform,
    events: Option<IMFMediaEventGenerator>,
    codec: Option<ICodecAPI>,
    s: HwSettings,
    /// Inputs the encoder asked for and has not got yet (asynchronous encoders).
    need_input: u32,
    provides_samples: bool,
    out_size: u32,
    packets: VecDeque<HwPacket>,
    draining: bool,
    drained: bool,
    pub name: String,
}

// SAFETY: the encoder is used from one thread at a time (&mut self); Media Foundation objects
// live in the multithreaded apartment.
unsafe impl Send for HwEncoder {}

impl HwEncoder {
    pub fn new(s: &HwSettings) -> Result<HwEncoder> {
        startup()?;
        let list = activates(s.vendor, s.hevc)?;
        if list.is_empty() {
            bail!("no {} {} encoder on this computer", s.vendor.name(), if s.hevc { "HEVC" } else { "H.264" });
        }
        let mut last = anyhow!("no encoder");
        for a in list {
            match Self::open(&a, s) {
                Ok(e) => return Ok(e),
                Err(e) => {
                    // SAFETY: the activation object is valid.
                    let _ = unsafe { a.ShutdownObject() };
                    last = e;
                }
            }
        }
        Err(last)
    }

    fn open(a: &IMFActivate, s: &HwSettings) -> Result<HwEncoder> {
        // SAFETY: Media Foundation calls on objects created here; every out value is checked.
        unsafe {
            let mut name = PWSTR::null();
            let mut len = 0;
            let name = if a.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut name, &mut len).is_ok() {
                let n = name.to_string().unwrap_or_default();
                CoTaskMemFree(Some(name.0 as *const _));
                n
            } else {
                s.vendor.name().to_string()
            };
            let mft: IMFTransform = a.ActivateObject().context("starting the encoder")?;
            let attrs = mft.GetAttributes().ok();
            let is_async = attrs.as_ref().and_then(|at| at.GetUINT32(&MF_TRANSFORM_ASYNC).ok()).unwrap_or(0) != 0;
            if is_async && let Some(at) = &attrs {
                at.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1).context("unlocking the asynchronous encoder")?;
            }
            let events = if is_async { Some(mft.cast::<IMFMediaEventGenerator>()?) } else { None };
            let codec = mft.cast::<ICodecAPI>().ok();
            let mut e = HwEncoder { mft, events, codec, s: s.clone(), need_input: 0, provides_samples: false, out_size: 0, packets: VecDeque::new(), draining: false, drained: false, name };
            e.configure()?;
            Ok(e)
        }
    }

    fn set(&self, api: &GUID, v: VARIANT, what: &str) {
        if let Some(c) = &self.codec {
            // SAFETY: valid codec API and value.
            if let Err(e) = unsafe { c.SetValue(api, &v) } {
                log::debug!("{}: {what} not taken ({e})", self.name);
            }
        }
    }

    fn configure(&mut self) -> Result<()> {
        let s = self.s.clone();
        let q = s.quality.min(51);
        // Rate control first: some encoders fix it when the types are set.
        self.set(&CODECAPI_AVEncCommonRateControlMode, ui4(eAVEncCommonRateControlMode_Quality.0 as u32), "quality mode");
        self.set(&CODECAPI_AVEncVideoEncodeQP, ui4(q.max(1)), "QP");
        // I, P and B frame QPs packed in 16-bit fields.
        let packed = q.max(1) as u64 | (q.max(1) as u64) << 16 | (q.max(1) as u64) << 32;
        if let Some(c) = &self.codec {
            // SAFETY: valid codec API and value.
            let _ = unsafe { c.SetValue(&CODECAPI_AVEncVideoEncodeFrameTypeQP, &VARIANT::from(packed)) };
        }
        self.set(&CODECAPI_AVLowLatencyMode, boolean(true), "low latency");
        self.set(&CODECAPI_AVEncMPVGOPSize, ui4(s.gop.max(1)), "keyframe distance");
        self.set(&CODECAPI_AVEncMPVDefaultBPictureCount, ui4(0), "no B-frames");
        // SAFETY: media types made here, handed to the encoder.
        unsafe {
            let out = MFCreateMediaType()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out.SetGUID(&MF_MT_SUBTYPE, if s.hevc { &MFVideoFormat_HEVC } else { &MFVideoFormat_H264 })?;
            out.SetUINT64(&MF_MT_FRAME_SIZE, (s.width as u64) << 32 | s.height as u64)?;
            out.SetUINT64(&MF_MT_FRAME_RATE, (s.fps as u64) << 32 | 1)?;
            out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, 1 << 32 | 1)?;
            out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            // Required by some encoders even in quality mode; not used for rate control there.
            out.SetUINT32(&MF_MT_AVG_BITRATE, (s.width * s.height * s.fps / 4).max(1_000_000))?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, if s.hevc { 1 } else { eAVEncH264VProfile_High.0 as u32 })?;
            self.mft.SetOutputType(0, &out, 0).with_context(|| format!("{} refused {}x{} at {} fps", self.name, s.width, s.height, s.fps))?;
            let mut chosen = None;
            for i in 0.. {
                let Ok(t) = self.mft.GetInputAvailableType(0, i) else { break };
                if t.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFVideoFormat_NV12) {
                    chosen = Some(t);
                    break;
                }
            }
            let input = chosen.ok_or_else(|| anyhow!("{} takes no NV12 pictures", self.name))?;
            input.SetUINT64(&MF_MT_FRAME_SIZE, (s.width as u64) << 32 | s.height as u64)?;
            input.SetUINT64(&MF_MT_FRAME_RATE, (s.fps as u64) << 32 | 1)?;
            self.mft.SetInputType(0, &input, 0).context("setting the picture format")?;
            let info = self.mft.GetOutputStreamInfo(0)?;
            self.provides_samples = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32) != 0;
            self.out_size = info.cbSize.max(s.width * s.height * 3 / 2);
            self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        }
        Ok(())
    }

    /// Wait for the encoder's next event: true when it wants input.
    fn pump(&mut self, wait: bool) -> Result<bool> {
        let Some(ev) = self.events.clone() else { return Ok(true) };
        loop {
            // SAFETY: valid event generator.
            let e = match unsafe { ev.GetEvent(if wait { MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0) } else { MF_EVENT_FLAG_NO_WAIT }) } {
                Ok(e) => e,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(self.need_input > 0),
                Err(e) => return Err(e).context("encoder events"),
            };
            // SAFETY: valid event.
            let kind = unsafe { e.GetType() }?;
            match kind as i32 {
                k if k == METransformNeedInput.0 => {
                    self.need_input += 1;
                    return Ok(true);
                }
                k if k == METransformHaveOutput.0 => {
                    self.collect()?;
                    if !wait {
                        continue;
                    }
                    if self.need_input > 0 {
                        return Ok(true);
                    }
                }
                k if k == METransformDrainComplete.0 => {
                    self.drained = true;
                    return Ok(false);
                }
                _ => {}
            }
        }
    }

    /// Take one output from the encoder.
    fn collect(&mut self) -> Result<()> {
        // SAFETY: the output buffer and sample are valid for the call; MF's sample is taken over.
        unsafe {
            let sample = if self.provides_samples {
                None
            } else {
                let s = MFCreateSample()?;
                s.AddBuffer(&MFCreateMemoryBuffer(self.out_size)?)?;
                Some(s)
            };
            let mut buf = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(sample), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
            let mut status = 0u32;
            let r = self.mft.ProcessOutput(0, &mut buf, &mut status);
            let sample = ManuallyDrop::take(&mut buf[0].pSample);
            drop(ManuallyDrop::take(&mut buf[0].pEvents));
            match r {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // Take the encoder's new output type as it is.
                    if let Ok(t) = self.mft.GetOutputAvailableType(0, 0) {
                        self.mft.SetOutputType(0, &t, 0)?;
                    }
                    return Ok(());
                }
                Err(e) => return Err(e).context("encoding"),
            }
            let Some(sample) = sample else { return Ok(()) };
            let pts = sample.GetSampleTime().unwrap_or(0);
            let dts = sample.GetUINT64(&MFSampleExtension_DecodeTimestamp).map(|d| d as i64).unwrap_or(pts);
            let key = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            let mb = sample.ConvertToContiguousBuffer()?;
            let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
            mb.Lock(&mut p, None, Some(&mut len))?;
            let data = std::slice::from_raw_parts(p, len as usize).to_vec();
            mb.Unlock()?;
            self.packets.push_back(HwPacket { data, pts, dts, keyframe: key });
        }
        Ok(())
    }

    /// Encode one NV12 picture (`y` then interleaved `uv`, rows of `width` bytes) shown at
    /// `pts` (100 ns units) for `duration`.
    pub fn encode(&mut self, nv12: &[u8], pts: i64, duration: i64, force_key: bool) -> Result<()> {
        let (w, h) = (self.s.width as usize, self.s.height as usize);
        if nv12.len() < w * h * 3 / 2 {
            bail!("an NV12 picture of {}x{} needs {} bytes", w, h, w * h * 3 / 2);
        }
        if self.events.is_some() {
            while self.need_input == 0 {
                self.pump(true)?;
            }
        }
        if force_key {
            self.set(&CODECAPI_AVEncVideoForceKeyFrame, ui4(1), "keyframe");
        }
        // SAFETY: a sample with one memory buffer of the right size, handed to the encoder.
        unsafe {
            let size = (w * h * 3 / 2) as u32;
            let buf = MFCreateMemoryBuffer(size)?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None)?;
            std::ptr::copy_nonoverlapping(nv12.as_ptr(), p, size as usize);
            buf.Unlock()?;
            buf.SetCurrentLength(size)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buf)?;
            sample.SetSampleTime(pts)?;
            sample.SetSampleDuration(duration)?;
            match self.mft.ProcessInput(0, &sample, 0) {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_NOTACCEPTING && self.events.is_none() => {
                    self.collect()?;
                    self.mft.ProcessInput(0, &sample, 0).context("encoding a picture")?;
                }
                Err(e) => return Err(e).context("encoding a picture"),
            }
        }
        if self.events.is_some() {
            self.need_input -= 1;
            self.pump(false)?;
        } else {
            self.collect()?;
        }
        Ok(())
    }

    /// Packets ready so far.
    pub fn is_hevc(&self) -> bool {
        self.s.hevc
    }

    pub fn take(&mut self) -> Option<HwPacket> {
        self.packets.pop_front()
    }

    /// End of the stream: everything still inside the encoder comes out.
    pub fn finish(&mut self) -> Result<()> {
        if self.draining {
            return Ok(());
        }
        self.draining = true;
        // SAFETY: valid encoder.
        unsafe { self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)? };
        // SAFETY: valid encoder.
        unsafe { self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)? };
        if self.events.is_some() {
            let t = std::time::Instant::now();
            while !self.drained {
                if t.elapsed().as_secs() > 10 {
                    bail!("{} did not finish", self.name);
                }
                self.pump(true)?;
            }
        } else {
            loop {
                let before = self.packets.len();
                self.collect()?;
                if self.packets.len() == before {
                    break;
                }
            }
        }
        Ok(())
    }

    /// SPS/PPS (and VPS) from the first keyframe, Annex B, for avcC / hvcC.
    pub fn parameter_sets(data: &[u8], hevc: bool) -> Vec<u8> {
        let mut out = Vec::new();
        for nal in crate::types::annexb_nals(data) {
            let ps = if hevc { matches!((nal[0] >> 1) & 0x3f, 32..=34) } else { matches!(nal[0] & 0x1f, 7 | 8) };
            if ps {
                out.extend_from_slice(&[0, 0, 0, 1]);
                out.extend_from_slice(nal);
            }
        }
        out
    }
}

impl Drop for HwEncoder {
    fn drop(&mut self) {
        // SAFETY: valid encoder; ending the stream is harmless when already ended.
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Some(e) = &self.events
                && let Ok(s) = e.cast::<IMFShutdown>()
            {
                let _ = s.Shutdown();
            }
        }
        // NVIDIA's asynchronous encoders can still have a work item queued after Shutdown; it
        // enters a lock the encoder's destructor frees (access violation in nvEncMFTH264x.dll /
        // nvEncMFThevcx.dll), and nothing says when it has run. So the object is never
        // destroyed: one reference stays until the process ends. Shutdown above has freed the
        // encoding session. Bounded by use: the helper makes one encoder per recording or
        // test encode, then exits.
        if self.events.is_some() {
            std::mem::forget(self.mft.clone());
        }
    }
}

/// Which makers' hardware encoders exist here (no test encode).
pub fn vendors(hevc: bool) -> Vec<Vendor> {
    if startup().is_err() {
        return Vec::new();
    }
    [Vendor::Nvidia, Vendor::Amd, Vendor::Intel].into_iter().filter(|v| activates(*v, hevc).is_ok_and(|l| !l.is_empty())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An asynchronous encoder outlives its `HwEncoder` (see `Drop`): destroying it while its
    /// last work item is queued crashed the process.
    #[test]
    fn asynchronous_encoders_are_not_destroyed() {
        for hevc in [false, true] {
            for v in vendors(hevc) {
                let Ok(e) = HwEncoder::new(&HwSettings { vendor: v, hevc, width: 256, height: 256, fps: 30, quality: 23, gop: 60 }) else { continue };
                if e.events.is_none() {
                    continue;
                }
                let mine = e.mft.clone();
                drop(e);
                // SAFETY: one reference taken and given back on a live object.
                let left = unsafe {
                    let unknown = mine.cast::<windows::core::IUnknown>().unwrap();
                    (unknown.vtable().AddRef)(unknown.as_raw());
                    (unknown.vtable().Release)(unknown.as_raw())
                };
                assert!(left >= 3, "{v:?} hevc={hevc}: only the test's own two references are left ({left})");
            }
        }
    }

    /// A short encode on this computer's hardware encoders, when there are any.
    #[test]
    fn encodes_with_the_hardware_present() {
        for hevc in [false, true] {
            for v in vendors(hevc) {
                let (w, h) = (256u32, 256u32);
                let mut e = match HwEncoder::new(&HwSettings { vendor: v, hevc, width: w, height: h, fps: 30, quality: 23, gop: 60 }) {
                    Ok(e) => e,
                    Err(err) => {
                        eprintln!("{v:?} hevc={hevc}: {err:#}");
                        continue;
                    }
                };
                let mut pic = vec![128u8; (w * h * 3 / 2) as usize];
                let mut got = Vec::new();
                for i in 0..30i64 {
                    pic[(i as usize * 1000) % (w * h) as usize] = 255;
                    e.encode(&pic, i * 333_333, 333_333, false).unwrap();
                    while let Some(p) = e.take() {
                        got.push(p);
                    }
                }
                e.finish().unwrap();
                while let Some(p) = e.take() {
                    got.push(p);
                }
                assert_eq!(got.len(), 30, "{} gave {} packets", e.name, got.len());
                assert!(got[0].keyframe, "first not a keyframe");
                assert!(!HwEncoder::parameter_sets(&got[0].data, hevc).is_empty(), "no parameter sets");
                eprintln!("{} ({v:?}, hevc {hevc}): {} packets, {} bytes", e.name, got.len(), got.iter().map(|p| p.data.len()).sum::<usize>());
            }
        }
    }
}
