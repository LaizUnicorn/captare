//! Mixing several audio streams into one: libavfilter's `amix` with `duration=longest`.
//!
//! Follows FFmpeg's libavfilter/af_amix.c (`calculate_scales`, `output_frame`,
//! `request_samples`, `activate`, the frame list of the first input) and the FMA3
//! `vector_fmac_scalar` of libavutil/x86/float_dsp.asm that the x86 build mixes with.
//! Weights are all 1 and `dropout_transition` is 2 seconds, the defaults.
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use std::collections::VecDeque;

use anyhow::{Result, ensure};

const DROPOUT_TRANSITION: f32 = 2.0;

/// Mixes interleaved float streams of the same rate and channel count.
#[derive(Debug, Clone)]
pub struct Amix {
    channels: usize,
    sample_rate: u32,
    normalize: bool,
    fifos: Vec<VecDeque<f32>>,
    on: Vec<bool>,
    eof: Vec<bool>,
    weights: Vec<f32>,
    weight_sum: f32,
    scale_norm: Vec<f32>,
    input_scale: Vec<f32>,
    /// Sizes of the first input's frames not yet mixed (`FrameList`).
    frame_list: VecDeque<usize>,
    done: bool,
    out: Vec<f32>,
}

impl Amix {
    /// `amix=inputs=N:duration=longest:normalize=0|1`.
    pub fn new(inputs: usize, channels: usize, sample_rate: u32, normalize: bool) -> Result<Amix> {
        ensure!(inputs >= 1, "amix needs at least one input");
        ensure!(channels >= 1 && sample_rate > 0, "invalid audio format");
        let weights = vec![1f32; inputs];
        let mut weight_sum = 0f32;
        for w in &weights {
            weight_sum += w.abs();
        }
        let scale_norm = weights.iter().map(|w| weight_sum / w.abs()).collect();
        let mut m = Amix {
            channels,
            sample_rate,
            normalize,
            fifos: vec![VecDeque::new(); inputs],
            on: vec![true; inputs],
            eof: vec![false; inputs],
            weights,
            weight_sum,
            scale_norm,
            input_scale: vec![0f32; inputs],
            frame_list: VecDeque::new(),
            done: false,
            out: Vec::new(),
        };
        m.calculate_scales(0);
        Ok(m)
    }

    /// Feeds one frame of interleaved samples to `input`. Frame sizes of input 0 set the
    /// output frame sizes, as in ffmpeg.
    pub fn push(&mut self, input: usize, samples: &[f32]) {
        if self.done || self.eof[input] || samples.is_empty() {
            return;
        }
        let n = samples.len() / self.channels;
        if input == 0 {
            self.frame_list.push_back(n);
        }
        self.fifos[input].extend(&samples[..n * self.channels]);
        self.output_frame();
        self.activate();
    }

    /// No more input on `input`.
    pub fn end_input(&mut self, input: usize) {
        self.eof[input] = true;
        self.activate();
    }

    /// Mixed interleaved samples produced so far.
    pub fn pull(&mut self) -> Vec<f32> {
        std::mem::take(&mut self.out)
    }

    /// Ends every input and returns the rest of the output.
    pub fn finish(&mut self) -> Vec<f32> {
        for i in 0..self.fifos.len() {
            if !self.eof[i] {
                self.eof[i] = true;
            }
        }
        self.activate();
        self.pull()
    }

    pub fn is_done(&self) -> bool {
        self.done
    }

    fn fifo_frames(&self, i: usize) -> usize {
        self.fifos[i].len() / self.channels
    }

    /// The parts of `activate()` after consuming a frame, repeated while they make progress
    /// (ffmpeg schedules the filter again while output is wanted).
    fn activate(&mut self) {
        loop {
            if self.done {
                return;
            }
            for i in 0..self.fifos.len() {
                if self.eof[i] && self.fifo_frames(i) == 0 && self.on[i] {
                    self.on[i] = false;
                    if self.fifos.len() == 1 {
                        self.done = true;
                        return;
                    }
                }
            }
            // duration=longest: done when no input is left.
            if !self.on.iter().any(|&o| o) {
                self.done = true;
                return;
            }
            let before = self.out.len();
            if !self.on[0] {
                if !self.request_samples(1) {
                    return;
                }
            } else {
                if self.frame_list.is_empty() {
                    return; // wants a frame of input 0
                }
                let wanted = self.frame_list[0];
                if !self.request_samples(wanted) {
                    return;
                }
            }
            if self.out.len() == before && !self.state_may_change() {
                return;
            }
        }
    }

    /// Whether another pass could change something (an input about to switch off).
    fn state_may_change(&self) -> bool {
        (0..self.fifos.len()).any(|i| self.on[i] && self.eof[i] && self.fifo_frames(i) == 0)
    }

    /// `request_samples()`: false when it would have to wait for more input.
    fn request_samples(&mut self, min_samples: usize) -> bool {
        if self.fifos.len() > 1 {
            for i in 1..self.fifos.len() {
                if !self.on[i] || self.eof[i] {
                    continue;
                }
                if self.fifo_frames(i) >= min_samples {
                    continue;
                }
                return false;
            }
        }
        self.output_frame();
        true
    }

    fn calculate_scales(&mut self, nb_samples: usize) {
        let n = self.fifos.len();
        let mut weight_sum = 0f32;
        for i in 0..n {
            if self.on[i] {
                weight_sum += self.weights[i].abs();
            }
        }
        for i in 0..n {
            if self.on[i] {
                let wa = self.weights[i].abs();
                if self.scale_norm[i] > weight_sum / wa {
                    // Same evaluation order and types as the C expression.
                    let step = ((self.weight_sum / wa) / n as f32) * nb_samples as f32
                        / (DROPOUT_TRANSITION * self.sample_rate as f32);
                    self.scale_norm[i] -= step;
                    self.scale_norm[i] = self.scale_norm[i].max(weight_sum / wa);
                }
            }
        }
        for i in 0..n {
            self.input_scale[i] = if self.on[i] {
                if !self.normalize {
                    self.weights[i].abs()
                } else {
                    1.0f32 / self.scale_norm[i] * self.weights[i].signum()
                }
            } else {
                0.0
            };
        }
    }

    fn output_frame(&mut self) {
        let n = self.fifos.len();
        let nb_samples = if self.on[0] {
            let mut ns0 = self.frame_list.front().copied().unwrap_or(0);
            for i in 1..n {
                if self.on[i] {
                    let ns = self.fifo_frames(i);
                    if ns < ns0 {
                        if !self.eof[i] {
                            return;
                        }
                        ns0 = ns;
                    }
                }
            }
            ns0
        } else {
            let mut m = usize::MAX;
            for i in 1..n {
                if self.on[i] {
                    m = m.min(self.fifo_frames(i));
                }
            }
            if m == usize::MAX {
                self.done = true;
                return;
            }
            m
        };
        // frame_list_remove_samples.
        let mut rem = nb_samples;
        let total: usize = self.frame_list.iter().sum();
        if rem >= total {
            self.frame_list.clear();
        } else {
            while rem > 0 {
                let f = self.frame_list.front_mut().unwrap();
                if *f <= rem {
                    rem -= *f;
                    self.frame_list.pop_front();
                } else {
                    *f -= rem;
                    rem = 0;
                }
            }
        }
        self.calculate_scales(nb_samples);
        if nb_samples == 0 {
            return;
        }
        // The first input's fifo can hold less than its frame list says only when it
        // ended; it is then off, so every ON input has nb_samples here.
        let len = nb_samples * self.channels;
        let start = self.out.len();
        self.out.resize(start + len, 0.0);
        let dst = &mut self.out[start..];
        for i in 0..n {
            if !self.on[i] {
                continue;
            }
            let s = self.input_scale[i];
            let take = len.min(self.fifos[i].len());
            for (d, v) in dst.iter_mut().zip(self.fifos[i].drain(..take)) {
                // vector_fmac_scalar (FMA3): one rounding.
                *d = v.mul_add(s, *d);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::reftool;

    fn f32s(b: &[u8]) -> Vec<f32> {
        b.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
    }

    fn bytes(v: &[f32]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    /// Two raw inputs mixed by ffmpeg's amix and by us, fed in the frames ffmpeg's raw PCM
    /// demuxer makes (32 KiB: 4096 stereo float samples).
    #[test]
    fn amix_matches_ffmpeg() {
        const FRAME: usize = 4096;
        let Some(ff) = reftool::ffmpeg() else { return };
        let ch = 2usize;
        let rate = 48000u32;
        let gen_ = |src: &str, secs: &str| {
            let l = format!("{src}:r={rate}:d={secs}");
            f32s(&ff.run(&["-f", "lavfi", "-i", &l, "-f", "f32le", "-ac", "2", "-"]))
        };
        let cases = [
            ("anoisesrc=a=0.6:c=pink", "3.1", "sine=f=440", "1.3"),
            ("sine=f=300", "1.0", "anoisesrc=a=0.5", "2.6"),
            ("anoisesrc=a=0.9", "2.0", "anoisesrc=a=0.9:c=brown", "2.0"),
        ];
        for (sa, da, sb, db) in cases {
            let a = gen_(sa, da);
            let b = gen_(sb, db);
            let pa = ff.file("a.f32", &bytes(&a));
            let pb = ff.file("b.f32", &bytes(&b));
            for normalize in [false, true] {
                let fc = format!("amix=inputs=2:duration=longest:normalize={}", normalize as u8);
                let reference = || {
                    f32s(&ff.run(&[
                        "-f", "f32le", "-ar", "48000", "-ac", "2", "-i", &pa, "-f", "f32le", "-ar", "48000", "-ac", "2", "-i", &pb,
                        "-filter_complex", &fc, "-f", "f32le", "-",
                    ]))
                };
                let mut m = Amix::new(2, ch, rate, normalize).unwrap();
                let mut ours = Vec::new();
                let (fa, fb) = (a.len() / ch, b.len() / ch);
                let (mut ia, mut ib) = (0, 0);
                // Alternate inputs frame by frame, as ffmpeg's demuxers interleave them.
                while ia < fa || ib < fb {
                    if ia < fa {
                        let n = FRAME.min(fa - ia);
                        m.push(0, &a[ia * ch..(ia + n) * ch]);
                        ia += n;
                        if ia == fa {
                            m.end_input(0);
                        }
                    }
                    if ib < fb {
                        let n = FRAME.min(fb - ib);
                        m.push(1, &b[ib * ch..(ib + n) * ch]);
                        ib += n;
                        if ib == fb {
                            m.end_input(1);
                        }
                    }
                    ours.extend(m.pull());
                }
                ours.extend(m.finish());
                // With normalize=1 ffmpeg's own output varies from run to run: its input
                // threads report the end of the shorter input at different moments, and the
                // weights ramp from there. Ours has to equal one of its outputs (normalize=0,
                // what Captare uses, gives the same output every time).
                let tries = if normalize { 12 } else { 1 };
                let mut theirs = reference();
                for _ in 1..tries {
                    if ours.len() == theirs.len() && ours.iter().zip(&theirs).all(|(x, y)| (x - y).abs() <= 1e-6) {
                        break;
                    }
                    theirs = reference();
                }
                assert_eq!(ours.len(), theirs.len(), "{fc}: lengths");
                let mut max = 0f32;
                let mut diff_count = 0;
                for (x, y) in ours.iter().zip(&theirs) {
                    let e = (x - y).abs();
                    if e > 0.0 {
                        diff_count += 1;
                    }
                    max = max.max(e);
                }
                eprintln!(
                    "amix {sa} {da}s + {sb} {db}s normalize={}: {} samples, {} differ, max abs diff {:.3e}",
                    normalize as u8,
                    theirs.len(),
                    diff_count,
                    max
                );
                assert!(max <= 1e-6, "{fc}: max diff {max}");
            }
        }
    }
}
