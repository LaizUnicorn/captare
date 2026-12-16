//! Decoding sound packets with Windows' own audio decoders (Media Foundation
//! transforms), to 32-bit float. The packets come from captare-media's demuxers so that the
//! trimming and timing follow FFmpeg's (see `crate::decode::AudioTrim`).

use std::mem::ManuallyDrop;

use anyhow::{Context, Result, anyhow, bail};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::core::GUID;

use super::mft::startup;
use crate::types::Codec;

/// The float sound a decoder offers, or else whole numbers and how many bits they have.
unsafe fn pick(mft: &IMFTransform) -> Result<(IMFMediaType, Option<u32>)> {
    let mut whole = None;
    for i in 0.. {
        // SAFETY: valid decoder and types.
        unsafe {
            let Ok(o) = mft.GetOutputAvailableType(0, i) else { break };
            let kind = o.GetGUID(&MF_MT_SUBTYPE).ok();
            if kind == Some(MFAudioFormat_Float) {
                return Ok((o, None));
            }
            if kind == Some(MFAudioFormat_PCM)
                && let Ok(bits @ (16 | 24 | 32)) = o.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE)
            {
                whole.get_or_insert((o, Some(bits)));
            }
        }
    }
    whole.ok_or_else(|| anyhow!("no sound of a known kind"))
}

pub struct MfAudioDecoder {
    mft: IMFTransform,
    provides_samples: bool,
    out_size: u32,
    /// Samples (of all channels) to put in front of the next output: Windows' MP3 decoder leaves
    /// out its own delay at the start, where FFmpeg's gives it.
    delay: usize,
    start_delay: usize,
    /// What it gives: float, or whole numbers of this many bits.
    bits: Option<u32>,
    /// It makes two channels of one.
    doubled: bool,
    /// Packets so far.
    fed: i64,
}

/// The MP3 decoder's delay: what Windows leaves out at the start.
pub const MP3_DELAY: usize = 528;

// SAFETY: used from one thread at a time; MF objects live in the MTA.
unsafe impl Send for MfAudioDecoder {}

/// Whether Windows has a decoder for `codec` (FFmpeg's name) that takes it: one that is only
/// listed doesn't count.
#[cfg(test)]
pub(crate) fn has_decoder(codec: &str) -> bool {
    let (kind, major, sub) = match codec {
        "mpeg1video" => (MFT_CATEGORY_VIDEO_DECODER, MFMediaType_Video, MFVideoFormat_MPG1),
        "mpeg2video" => (MFT_CATEGORY_VIDEO_DECODER, MFMediaType_Video, MFVideoFormat_MPEG2),
        "vorbis" => (MFT_CATEGORY_AUDIO_DECODER, MFMediaType_Audio, MFAudioFormat_Vorbis),
        _ => panic!("{codec}"),
    };
    startup().unwrap();
    // SAFETY: MF enumerates and creates the decoders; every result is checked.
    unsafe {
        let input = MFT_REGISTER_TYPE_INFO { guidMajorType: major, guidSubtype: sub };
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut n = 0u32;
        MFTEnumEx(kind, MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER, Some(&input), None, &mut list, &mut n).unwrap();
        let all: Vec<_> = (0..n as usize).filter_map(|i| (*list.add(i)).take()).collect();
        CoTaskMemFree(Some(list as *const _));
        all.iter().any(|a| {
            let Ok(mft) = a.ActivateObject::<IMFTransform>() else { return false };
            if codec == "vorbis" {
                return true;
            }
            let t = MFCreateMediaType().unwrap();
            t.SetGUID(&MF_MT_MAJOR_TYPE, &major).unwrap();
            t.SetGUID(&MF_MT_SUBTYPE, &sub).unwrap();
            t.SetUINT64(&MF_MT_FRAME_SIZE, 160 << 32 | 96).unwrap();
            t.SetUINT64(&MF_MT_FRAME_RATE, 25 << 32 | 1).unwrap();
            mft.SetInputType(0, &t, 0).is_ok()
        })
    }
}

impl MfAudioDecoder {
    /// A decoder for `codec`: AAC and Vorbis with what their container says of them in
    /// `extradata`, MP3, or MP2 (which has no name of its own: `Codec::Other`).
    pub fn new(codec: Codec, rate: u32, channels: u16, extradata: &[u8]) -> Result<MfAudioDecoder> {
        startup()?;
        crate::decode::check_system_has(if codec == Codec::Other { "mp2" } else { codec.name() })?;
        let subtype = match codec {
            Codec::Aac => MFAudioFormat_AAC,
            Codec::Mp3 => MFAudioFormat_MP3,
            Codec::Other => MFAudioFormat_MPEG,
            Codec::Vorbis => MFAudioFormat_Vorbis,
            _ => bail!("Windows has no decoder used here for {}", codec.name()),
        };
        // SAFETY: MF enumerates and creates the decoder; every result is checked.
        unsafe {
            let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: subtype };
            let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut n = 0u32;
            MFTEnumEx(MFT_CATEGORY_AUDIO_DECODER, MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER, Some(&input), None, &mut list, &mut n).context("listing audio decoders")?;
            let mut all = Vec::new();
            for i in 0..n as usize {
                if let Some(a) = (*list.add(i)).take() {
                    all.push(a);
                }
            }
            CoTaskMemFree(Some(list as *const _));
            let mut last = anyhow!("Windows has no {} decoder", codec.name());
            for a in all {
                match a.ActivateObject::<IMFTransform>() {
                    Ok(mft) => match Self::configure(mft, subtype, codec, rate, channels, extradata) {
                        Ok(d) => return Ok(d),
                        Err(e) => last = e,
                    },
                    Err(e) => last = e.into(),
                }
            }
            Err(last)
        }
    }

    unsafe fn configure(mft: IMFTransform, subtype: GUID, codec: Codec, rate: u32, channels: u16, extradata: &[u8]) -> Result<MfAudioDecoder> {
        // SAFETY: media types made here and handed to the decoder.
        unsafe {
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            t.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
            t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
            t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels as u32)?;
            if codec == Codec::Aac {
                // Raw AAC; the user data is HEAACWAVEINFO after its WAVEFORMATEX: payload
                // type 0 (raw), profile 0xFE (unknown), then the AudioSpecificConfig.
                t.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
                let mut ud = vec![0u8, 0, 0xFE, 0, 0, 0, 0, 0, 0, 0, 0, 0];
                ud.extend_from_slice(extradata);
                t.SetBlob(&MF_MT_USER_DATA, &ud)?;
            }
            if codec == Codec::Vorbis {
                // VORBISFORMAT2, then the three headers.
                let h = crate::audio::vorbis::headers(extradata).ok_or_else(|| anyhow!("broken Vorbis headers"))?;
                let sizes = [channels as u32, rate, 32, h[0].len() as u32, h[1].len() as u32, h[2].len() as u32];
                let ud = [&sizes.iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<_>>()[..], h[0], h[1], h[2]].concat();
                t.SetBlob(&MF_MT_USER_DATA, &ud)?;
                t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 32)?;
            }
            mft.SetInputType(0, &t, 0).with_context(|| format!("the {} decoder refused the stream", codec.name()))?;
            let (o, bits) = pick(&mft).with_context(|| format!("the {} decoder", codec.name()))?;
            let doubled = channels == 1 && o.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS) == Ok(2);
            mft.SetOutputType(0, &o, 0)?;
            let info = mft.GetOutputStreamInfo(0)?;
            let provides_samples = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32) != 0;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            let start_delay = if codec == Codec::Mp3 { MP3_DELAY * channels as usize } else { 0 };
            Ok(MfAudioDecoder { delay: start_delay, start_delay, bits, doubled, fed: 0, mft, provides_samples, out_size: info.cbSize.max(8192 * 8 * 4) })
        }
    }

    /// Decode one packet: the float samples (interleaved) it gave, possibly none.
    pub fn decode(&mut self, data: &[u8]) -> Result<Vec<f32>> {
        // SAFETY: a sample with one memory buffer, handed to the decoder.
        unsafe {
            let buf = MFCreateMemoryBuffer(data.len().max(1) as u32)?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            buf.Unlock()?;
            buf.SetCurrentLength(data.len() as u32)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&buf)?;
            // The Vorbis decoder refuses a sample without times; nothing uses them.
            s.SetSampleTime(self.fed * 200_000)?;
            s.SetSampleDuration(200_000)?;
            self.fed += 1;
            let mut out = Vec::new();
            loop {
                match self.mft.ProcessInput(0, &s, 0) {
                    Ok(()) => break,
                    Err(e) if e.code() == MF_E_NOTACCEPTING => {
                        if !self.drain_into(&mut out)? {
                            bail!("the audio decoder takes nothing more");
                        }
                    }
                    Err(e) => return Err(e).context("decoding sound"),
                }
            }
            self.drain_into(&mut out)?;
            Ok(out)
        }
    }

    /// After the last packet: what the decoder still holds.
    pub fn flush(&mut self) -> Result<Vec<f32>> {
        // SAFETY: valid decoder.
        unsafe { self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)? };
        let mut out = Vec::new();
        self.drain_into(&mut out)?;
        Ok(out)
    }

    /// Forget everything inside (after seeking).
    pub fn reset(&mut self) -> Result<()> {
        // SAFETY: valid decoder.
        unsafe { self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)? };
        self.delay = self.start_delay;
        Ok(())
    }

    /// Take every output ready; whether any came.
    fn drain_into(&mut self, out: &mut Vec<f32>) -> Result<bool> {
        let (mut any, mut changes) = (false, 0);
        loop {
            // SAFETY: the output buffer and sample are valid for the call.
            unsafe {
                let sample = if self.provides_samples {
                    None
                } else {
                    let s = MFCreateSample()?;
                    s.AddBuffer(&MFCreateMemoryBuffer(self.out_size)?)?;
                    Some(s)
                };
                let mut b = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(sample), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
                let mut status = 0;
                let r = self.mft.ProcessOutput(0, &mut b, &mut status);
                let sample = ManuallyDrop::take(&mut b[0].pSample);
                drop(ManuallyDrop::take(&mut b[0].pEvents));
                match r {
                    Ok(()) => {}
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(any),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        changes += 1;
                        if changes > 8 {
                            bail!("the audio decoder keeps changing what it gives");
                        }
                        let (t, bits) = pick(&self.mft)?;
                        log::debug!("the decoder changes to {:?} Hz, {:?} channels, {bits:?} bits", t.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND), t.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS));
                        self.mft.SetOutputType(0, &t, 0)?;
                        self.bits = bits;
                        continue;
                    }
                    Err(e) => return Err(e).context("decoding sound"),
                }
                let Some(sample) = sample else { continue };
                let mb = sample.ConvertToContiguousBuffer()?;
                let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
                mb.Lock(&mut p, None, Some(&mut len))?;
                let bytes = std::slice::from_raw_parts(p, len as usize);
                if !bytes.is_empty() {
                    out.resize(out.len() + std::mem::take(&mut self.delay), 0.0);
                }
                let before = out.len();
                match self.bits {
                    None => out.extend(bytes.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c))),
                    Some(16) => out.extend(bytes.as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes(*c) as f32 / 32768.0)),
                    Some(24) => out.extend(bytes.as_chunks::<3>().0.iter().map(|c| (i32::from_le_bytes([0, c[0], c[1], c[2]]) as f64 / 2147483648.0) as f32)),
                    Some(_) => out.extend(bytes.as_chunks::<4>().0.iter().map(|c| (i32::from_le_bytes(*c) as f64 / 2147483648.0) as f32)),
                }
                mb.Unlock()?;
                if self.doubled {
                    let one: Vec<f32> = out[before..].iter().step_by(2).copied().collect();
                    out.truncate(before);
                    out.extend(one);
                }
                any = true;
            }
        }
    }
}

impl Drop for MfAudioDecoder {
    fn drop(&mut self) {
        // SAFETY: valid decoder.
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
    }
}
