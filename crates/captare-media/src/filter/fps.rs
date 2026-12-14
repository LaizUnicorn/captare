//! Constant frame rate from arbitrary timestamps: libavfilter's `fps` filter.
//!
//! Follows FFmpeg's libavfilter/vf_fps.c (`read_frame`, `write_frame`, `update_eof_pts`,
//! `activate`) with its defaults `round=near` and `eof_action=round`; `start_time` is
//! available through [`Fps::with_start_time`].
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use crate::types::{Rational, Round, VideoFrame, rescale_rnd};

/// `AV_NOPTS_VALUE`.
const NOPTS: i64 = i64::MIN;

/// What to do with the last frame (`eof_action`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EofAction {
    /// Round the end time like any other timestamp (the default).
    #[default]
    Round,
    /// Keep the last frame up to the end time, rounded up.
    Pass,
}

/// Drops and duplicates frames to reach a constant rate. `T` is the frame payload (a
/// [`VideoFrame`], an `Arc` of one, an index...); it is cloned for duplicates.
#[derive(Debug, Clone)]
pub struct Fps<T> {
    in_tb: Rational,
    out_tb: Rational,
    rounding: Round,
    eof_action: EofAction,
    start_time: Option<f64>,
    in_pts_off: i64,
    out_pts_off: i64,
    status: bool,
    status_pts: i64,
    last_in_pts: i64,
    last_frame_trimmed: bool,
    frames: Vec<(i64, T)>,
    next_pts: i64,
    cur_frame_out: u64,
    frames_out: u64,
    /// Statistics as vf_fps logs them.
    pub frames_in: u64,
    pub dup: u64,
    pub drop: u64,
}

/// `av_rescale_q_rnd(..., rnd | AV_ROUND_PASS_MINMAX)`.
fn rescale_q_pass(t: i64, from: Rational, to: Rational, rnd: Round) -> i64 {
    if t == i64::MIN || t == i64::MAX {
        return t;
    }
    rescale_rnd(t, from.num * to.den, from.den * to.num, rnd)
}

impl<T: Clone> Fps<T> {
    /// Frames come in with timestamps in `in_time_base`; they leave with consecutive
    /// timestamps in `1 / out_rate`.
    pub fn new(in_time_base: Rational, out_rate: Rational) -> Fps<T> {
        Fps {
            in_tb: in_time_base,
            out_tb: out_rate.inv(),
            rounding: Round::NearInf,
            eof_action: EofAction::Round,
            start_time: None,
            in_pts_off: 0,
            out_pts_off: 0,
            status: false,
            status_pts: NOPTS,
            last_in_pts: 0,
            last_frame_trimmed: false,
            frames: Vec::with_capacity(2),
            next_pts: NOPTS,
            cur_frame_out: 0,
            frames_out: 0,
            frames_in: 0,
            dup: 0,
            drop: 0,
        }
    }

    /// `round=` (default nearest, ties away from zero).
    pub fn with_rounding(mut self, rounding: Round) -> Fps<T> {
        self.rounding = rounding;
        self
    }

    pub fn with_eof_action(mut self, eof_action: EofAction) -> Fps<T> {
        self.eof_action = eof_action;
        self
    }

    /// `start_time=` in seconds: the first output timestamp.
    pub fn with_start_time(mut self, seconds: f64) -> Fps<T> {
        let first_pts = seconds * 1_000_000.0;
        let tb_us = Rational::new(1, 1_000_000);
        self.start_time = Some(seconds);
        self.in_pts_off = rescale_q_pass(first_pts as i64, tb_us, self.in_tb, self.rounding);
        self.out_pts_off = rescale_q_pass(first_pts as i64, tb_us, self.out_tb, self.rounding);
        self.next_pts = self.out_pts_off;
        self
    }

    /// The output time base (1 / rate).
    pub fn out_time_base(&self) -> Rational {
        self.out_tb
    }

    /// Feeds a frame (`pts` in the input time base, `None` when it has none) and returns
    /// the frames that are now due, with their output timestamps.
    pub fn push(&mut self, pts: Option<i64>, frame: T) -> Vec<(i64, T)> {
        let mut out = Vec::new();
        if self.status {
            return out;
        }
        let in_pts = pts.unwrap_or(NOPTS);
        self.last_in_pts = in_pts;
        let p = rescale_q_pass(in_pts.wrapping_sub(if in_pts == NOPTS { 0 } else { self.in_pts_off }), self.in_tb, self.out_tb, self.rounding);
        let p = if p == NOPTS || p == i64::MAX { p } else { self.out_pts_off + p };
        self.frames.push((p, frame));
        self.frames_in += 1;
        while self.frames.len() == 2 {
            self.write_frame(&mut out);
        }
        out
    }

    /// End of input. `end_pts` (input time base) is where the stream ends: the last
    /// frame's pts plus its duration, as ffmpeg passes it with EOF.
    pub fn finish(&mut self, end_pts: i64) -> Vec<(i64, T)> {
        let mut out = Vec::new();
        if !self.status {
            self.status = true;
            let rnd = if self.eof_action == EofAction::Pass { Round::Up } else { self.rounding };
            self.last_frame_trimmed = self.start_time.is_some() && self.last_in_pts < self.in_pts_off && end_pts <= self.in_pts_off;
            self.status_pts = rescale_q_pass(end_pts, self.in_tb, self.out_tb, rnd);
        }
        while !self.frames.is_empty() {
            self.write_frame(&mut out);
        }
        self.frames_out += self.cur_frame_out;
        out
    }

    fn shift_frame(&mut self) {
        self.frames.remove(0);
        self.frames_out += self.cur_frame_out;
        if self.cur_frame_out > 1 {
            self.dup += self.cur_frame_out - 1;
        } else if self.cur_frame_out == 0 {
            self.drop += 1;
        }
        self.cur_frame_out = 0;
    }

    fn write_frame(&mut self, out: &mut Vec<(i64, T)>) {
        if self.next_pts == NOPTS {
            if self.frames[0].0 != NOPTS {
                self.next_pts = self.frames[0].0;
            } else {
                // Discarding initial frame(s) with no timestamp.
                self.shift_frame();
                return;
            }
        }
        let eof_before_or_at_next = self.status && self.status_pts <= self.next_pts;
        let first_output_due = self.frames_out == 0
            && self.cur_frame_out == 0
            && !self.last_frame_trimmed
            && self.frames[0].0 == self.next_pts
            && self.status_pts == self.next_pts;
        if (self.frames.len() == 2 && self.frames[1].0 <= self.next_pts) || (eof_before_or_at_next && !first_output_due) {
            self.shift_frame();
        } else {
            out.push((self.next_pts, self.frames[0].1.clone()));
            self.next_pts += 1;
            self.cur_frame_out += 1;
        }
    }
}

impl Fps<VideoFrame> {
    /// [`Fps::push`] for frames that carry their own `pts`; returned frames carry the
    /// output timestamp.
    pub fn push_frame(&mut self, frame: VideoFrame) -> Vec<VideoFrame> {
        let pts = frame.pts;
        Self::restamp(self.push(Some(pts), frame))
    }

    /// [`Fps::finish`] for [`VideoFrame`]s.
    pub fn finish_frames(&mut self, end_pts: i64) -> Vec<VideoFrame> {
        Self::restamp(self.finish(end_pts))
    }

    fn restamp(v: Vec<(i64, VideoFrame)>) -> Vec<VideoFrame> {
        v.into_iter()
            .map(|(p, mut f)| {
                f.pts = p;
                f
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::reftool;

    /// Runs our filter over input timestamps; returns (input index, output pts) pairs.
    fn run(in_tb: Rational, rate: Rational, pts: &[i64], end: i64) -> Vec<(usize, i64)> {
        let mut f = Fps::new(in_tb, rate);
        let mut out = Vec::new();
        for (i, &p) in pts.iter().enumerate() {
            out.extend(f.push(Some(p), i).into_iter().map(|(p, i)| (i, p)));
        }
        out.extend(f.finish(end).into_iter().map(|(p, i)| (i, p)));
        out
    }

    #[test]
    fn duplicates_and_drops() {
        // 10 fps in, 25 fps out: frames repeat 2-3 times.
        let pts: Vec<i64> = (0..10).collect();
        let out = run(Rational::new(1, 10), Rational::new(25, 1), &pts, 10);
        assert_eq!(out.len(), 25);
        assert_eq!(out.iter().map(|o| o.1).collect::<Vec<_>>(), (0..25).collect::<Vec<_>>());
        // 50 fps in, 25 out: every other frame.
        let pts: Vec<i64> = (0..50).collect();
        let out = run(Rational::new(1, 50), Rational::new(25, 1), &pts, 50);
        assert_eq!(out.len(), 25);
    }

    /// Variable frame rate input through ffmpeg's fps filter; frame selection and output
    /// timestamps are compared from its debug log.
    #[test]
    fn matches_ffmpeg_vfr() {
        let Some(ff) = reftool::ffmpeg() else { return };
        let cases = [
            ("N*N*0.37+N*13", "1/1000", "30"),
            ("N*41+if(eq(mod(N,7),3),25,0)", "1/1000", "24"),
            ("N*N*3+N", "1/1000", "30000/1001"),
            ("floor(N*N*0.9)", "1/90", "60"),
            ("N*33+if(eq(mod(N,5),0),17,0)", "1/1000", "10"),
        ];
        for (expr, tb, rate) in cases {
            let filt = format!("settb={tb},setpts='{expr}',fps={rate}");
            let log = ff.run_log(&[
                "-v",
                "debug",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=32x32:r=25:d=4",
                "-vf",
                &filt,
                "-f",
                "null",
                "-",
            ]);
            let mut in_pts = Vec::new();
            let mut writes = Vec::new();
            let mut eof_out = None;
            for line in log.lines() {
                if !line.contains("Parsed_fps") {
                    continue;
                }
                if let Some(rest) = line.split("Read frame with in pts ").nth(1) {
                    let v: i64 = rest.split(',').next().unwrap().trim().parse().unwrap();
                    in_pts.push(v);
                } else if let Some(rest) = line.split("Writing frame with pts ").nth(1) {
                    let mut it = rest.split(" to pts ");
                    let a: i64 = it.next().unwrap().trim().parse().unwrap();
                    let b: i64 = it.next().unwrap().trim().parse().unwrap();
                    writes.push((a, b));
                } else if let Some(rest) = line.split("EOF is at pts ").nth(1) {
                    eof_out = Some(rest.trim().parse::<i64>().unwrap());
                }
            }
            assert!(!in_pts.is_empty(), "no fps debug lines for {expr}");
            let eof_out = eof_out.expect("EOF line");
            let parse = |s: &str| {
                let mut it = s.split('/');
                let n: i64 = it.next().unwrap().parse().unwrap();
                let d: i64 = it.next().map(|d| d.parse().unwrap()).unwrap_or(1);
                Rational::new(n, d)
            };
            let (in_tb, out_rate) = (parse(tb), parse(rate));
            // The input-side EOF time is not logged; take one that rounds to the logged one.
            let end = crate::types::rescale_q(eof_out, out_rate.inv(), in_tb);
            assert_eq!(crate::types::rescale_q(end, in_tb, out_rate.inv()), eof_out);
            let ours = run(in_tb, out_rate, &in_pts, end);
            // ffmpeg logs the frame's pts in the output time base; map ours the same way.
            let conv: Vec<i64> = in_pts.iter().map(|&p| rescale_q_pass(p, in_tb, out_rate.inv(), Round::NearInf)).collect();
            let ours_mapped: Vec<(i64, i64)> = ours.iter().map(|&(i, p)| (conv[i], p)).collect();
            assert_eq!(ours_mapped, writes, "fps={rate} setpts={expr}");
            eprintln!("fps {rate} setpts={expr}: {} in, {} out, identical", in_pts.len(), writes.len());
        }
    }
}
