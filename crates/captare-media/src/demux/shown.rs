//! What FFmpeg says of the pictures of an MP4 or MOV: how long each lasts and, where a joined
//! file's times go back, the time it takes instead.
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE: `guess_correct_pts` of
//! libavcodec/decode.c, `mov_estimate_video_delay` of libavformat/mov.c, `video_duration_estimate` of fftools/ffmpeg_dec.c.

use super::any::Demuxer;
use crate::types::Codec;

/// A picture in the file, in its track's time base.
#[derive(Debug, Clone, Copy)]
pub struct Stored {
    pub pts: i64,
    pub dts: i64,
    pub duration: i64,
    pub keyframe: bool,
    /// Outside the edit list: decoded, not shown.
    pub hidden: bool,
}

struct Shown {
    pts: i64,
    keyframe: bool,
    duration: i64,
    /// The decoding time of the packet FFmpeg's decoder takes in when it gives this picture;
    /// none at the end of the file.
    dts: Option<i64>,
}

/// The shown pictures of a file, followed one by one.
pub struct Pictures {
    all: Vec<Shown>,
    at: usize,
    /// Whether a wrong time is set right (H.264's decoder gives one picture a packet, so that the
    /// packet is known).
    guess: bool,
    tick: i64,
    last_pts: i64,
    last_dts: i64,
    faulty_pts: u32,
    faulty_dts: u32,
    last: Option<i64>,
    /// Pictures the file's header does not have.
    unknown: u32,
    /// A file that says no order to show its pictures in but the one they are stored in, though
    /// the stream has another (copied from an AVI), or says the same time of several (copied from
    /// an MPEG stream that lacks some): with the first picture since the start or a seek, which is
    /// stored at `.0`, how many came.
    unordered: Option<(usize, usize)>,
    /// Its first pictures after the key frame it begins with that are shown before that, and can't
    /// be decoded. Their places are taken all the same. (Then at its other key frames as many.)
    lost: usize,
    /// As stored, and how many the decoder holds back.
    stored: Vec<Stored>,
    delay: usize,
    /// Where in that the packet stands with which the key frame after the start or a seek comes out.
    out: usize,
}

impl Pictures {
    /// The file's first video track; none for other containers.
    pub fn open(path: &std::path::Path) -> Option<Pictures> {
        let mut d = Demuxer::open(path).ok()??;
        let (i, t) = d.tracks().iter().enumerate().find(|(_, t)| t.is_video())?;
        let stored = d.stored_pictures(i)?;
        let ms = t.time_base.den / (1000 * t.time_base.num.max(1));
        let delay = crate::remux::video_delay(t);
        let mut p = Pictures::new(&stored, (t.codec == Codec::H264).then_some(delay), ms.max(1));
        if p.unordered.is_some() && stored.iter().any(|s| s.pts != s.dts) {
            let (sets, mut begun) = (t.extradata.clone(), false);
            while p.lost < 17
                && let Ok(Some((b, _))) = d.next()
            {
                if b.track == i {
                    let open = if begun { crate::avc::is_b(&sets, &b.data) } else { b.keyframe && !crate::avc::is_idr(&sets, &b.data) };
                    if !open {
                        break;
                    }
                    p.lost += begun as usize;
                    begun = true;
                }
            }
        }
        Some(p)
    }

    /// `h264`: how many pictures an H.264 stream says its decoder holds back.
    fn new(stored: &[Stored], h264: Option<usize>, tick: i64) -> Pictures {
        let delay = h264.unwrap_or(0).max(held_back(stored));
        let order = in_order(stored);
        let unordered = h264.filter(|d| *d > 0 && stored.iter().all(|s| s.pts == s.dts) || order.windows(2).any(|w| w[0].pts == w[1].pts)).map(|_| (0, 0));
        let all = order.iter().enumerate().filter(|(_, s)| !s.hidden).map(|(n, s)| Shown { pts: s.pts, keyframe: s.keyframe, duration: s.duration, dts: stored.get(n + delay).map(|s| s.dts) }).collect();
        Pictures { all, at: 0, guess: h264.is_some(), tick, last_pts: i64::MIN, last_dts: i64::MIN, faulty_pts: 0, faulty_dts: 0, last: None, unknown: 0, unordered, lost: 0, stored: if unordered.is_some() { stored.to_vec() } else { Vec::new() }, delay, out: 0 }
    }

    /// The decoder's next picture, `pts` by its own time: the time FFmpeg gives it and how long
    /// it lasts, when known.
    pub fn next(&mut self, pts: i64) -> (i64, Option<i64>) {
        let near = |s: &Shown| (s.pts - pts).abs() <= self.tick;
        let Some(i) = self.all[self.at..].iter().position(near).map(|i| i + self.at).or_else(|| self.all.iter().position(near)) else {
            self.unknown += 1;
            if self.unknown > 100 {
                self.all.clear();
                self.at = 0;
            }
            return (pts, None);
        };
        self.at = i + 1;
        let s = &self.all[i];
        let mut now = s.pts;
        let mut dts = s.dts;
        // (What the system says of pictures that have the same time is not always theirs.)
        let mut doubt = false;
        if let Some((first, came)) = &mut self.unordered {
            // Further from the last than they are ever moved: a seek.
            if *came == 0 || i.abs_diff(*first + *came) > 2 * 16 {
                // (When the key frame is hidden, as after a cut, it is the first one shown, which
                // may be stored behind others.)
                (*first, *came) = (if s.keyframe || i > 16 { i } else { 0 }, 0);
                let key = self.stored.iter().position(|k| s.keyframe && k.keyframe && k.pts == s.pts).filter(|_| self.lost > 0);
                self.out = key.map_or(0, |k| k + self.lost + self.delay);
            }
            *came += 1;
            dts = self.all.get(*first + *came - 1).and_then(|s| s.dts);
            if self.out > 0 {
                dts = self.stored.get(self.out + *came - 1).map(|s| s.dts);
                doubt = *came > 1 && dts.is_some_and(|d| d != s.pts);
            }
        }
        if self.guess {
            if let Some(dts) = dts {
                self.faulty_dts += (dts <= self.last_dts) as u32;
                self.last_dts = dts;
            } else {
                self.last_dts = s.pts;
            }
            self.faulty_pts += (s.pts <= self.last_pts) as u32;
            self.last_pts = s.pts;
            if (doubt || self.faulty_pts > self.faulty_dts)
                && let Some(dts) = dts
            {
                now = dts;
            }
        }
        let step = self.last.map_or(-1, |l| now - l);
        self.last = Some(now);
        let lasts = match s.duration {
            1 if step > 2 => Some(step),
            d => (d > 0).then_some(d),
        };
        (now, lasts)
    }
}

/// The pictures in the order a decoder gives them.
fn in_order(stored: &[Stored]) -> Vec<Stored> {
    let mut order: Vec<Stored> = Vec::with_capacity(stored.len());
    let mut from = 0;
    while from < stored.len() {
        // Up to the next key frame no earlier picture comes after.
        let mut to = from + 1;
        while to < stored.len() {
            let after = stored[to + 1..].iter().take_while(|s| !s.keyframe);
            if stored[to].keyframe && after.clone().all(|s| s.pts >= stored[to].pts) {
                break;
            }
            to += 1;
        }
        let first = order.len();
        order.extend_from_slice(&stored[from..to]);
        order[first..].sort_by_key(|s| s.pts);
        from = to;
    }
    order
}

/// Times that only go forward for the pictures of a joined file whose times go back: GStreamer
/// changes others on the way.
#[cfg(any(target_os = "linux", test))]
pub struct Forward {
    /// By the decoding time of its packet, what each picture is given.
    given: std::collections::HashMap<i64, i64>,
    /// What each was, by that.
    was: std::collections::HashMap<i64, i64>,
}

#[cfg(any(target_os = "linux", test))]
impl Forward {
    /// `None` where no time goes back.
    pub fn new(stored: &[Stored]) -> Option<Forward> {
        let order = in_order(stored);
        if order.windows(2).all(|w| w[0].pts < w[1].pts) {
            return None;
        }
        let (mut given, mut was) = (std::collections::HashMap::new(), std::collections::HashMap::new());
        let mut last = i64::MIN;
        for s in &order {
            last = s.pts.max(last.saturating_add(1));
            if given.insert(s.dts, last).is_some() {
                return None; // which packet it is can't be told
            }
            was.insert(last, s.pts);
        }
        Some(Forward { given, was })
    }

    /// What the picture of the packet decoded at `dts` and shown at `pts` is given.
    pub fn give(&self, dts: i64, pts: i64) -> i64 {
        self.given.get(&dts).copied().unwrap_or(pts)
    }

    pub fn back(&self, given: i64) -> Option<i64> {
        self.was.get(&given).copied()
    }
}

/// `mov_estimate_video_delay`: the most pictures stored before one that come after it.
fn held_back(stored: &[Stored]) -> usize {
    let (mut last, mut most) = (Vec::with_capacity(18), 0);
    for s in stored {
        let at = last.partition_point(|l| *l <= s.pts);
        most = most.max(last.len() - at);
        last.insert(at, s.pts);
        if last.len() > 16 {
            last.remove(0);
        }
    }
    most
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(all: &[(i64, i64, bool, bool)]) -> Vec<Stored> {
        all.iter().map(|&(dts, pts, keyframe, hidden)| Stored { pts, dts, duration: 10, keyframe, hidden }).collect()
    }

    #[test]
    fn a_hole_does_not_make_the_picture_before_it_longer() {
        // I P B B P, cut before the last two B-pictures.
        let all = stored(&[(-20, 0, true, false), (-10, 30, false, false), (0, 10, false, false), (10, 20, false, false), (20, 60, false, false)]);
        let mut p = Pictures::new(&all, Some(0), 1);
        let got: Vec<_> = [0, 10, 20, 30, 60].map(|t| p.next(t)).to_vec();
        assert_eq!(got, [(0, Some(10)), (10, Some(10)), (20, Some(10)), (30, Some(10)), (60, Some(10))]);
        assert_eq!(p.next(500), (500, None));
    }

    /// Copied from an AVI, where only the stream itself says that the third comes second.
    #[test]
    fn pictures_stored_without_their_order_go_forward() {
        let all = stored(&[(0, 0, true, false), (10, 10, false, false), (20, 20, false, false), (30, 30, false, false), (40, 40, false, false), (50, 50, false, false)]);
        let mut p = Pictures::new(&all, Some(1), 1);
        let got: Vec<_> = [0, 20, 10, 40, 30, 50].map(|t| p.next(t).0).to_vec();
        assert_eq!(got, [0, 20, 30, 40, 50, 50]);
    }

    /// The same, cut after the first two: the first shown is stored behind the second.
    #[test]
    fn pictures_stored_without_their_order_go_forward_after_a_cut() {
        let all = stored(&[(-20, -20, true, true), (-10, -10, false, true), (0, 0, false, false), (10, 10, false, false), (20, 20, false, false), (30, 30, false, false), (40, 40, false, false)]);
        let mut p = Pictures::new(&all, Some(1), 1);
        let got: Vec<_> = [10, 0, 30, 20].map(|t| p.next(t).0).to_vec();
        assert_eq!(got, [10, 20, 30, 40]);
    }

    #[test]
    fn times_that_go_back_give_way_to_the_decoding_times() {
        let all = stored(&[(0, 0, true, false), (10, 10, false, false), (20, 20, false, false), (21, 15, true, false), (22, 15, false, false), (30, 25, false, false), (40, 35, false, false)]);
        let mut p = Pictures::new(&all, Some(0), 1);
        let got: Vec<_> = [0, 10, 20, 15, 15, 25, 35].map(|t| p.next(t).0).to_vec();
        assert_eq!(got, [0, 10, 20, 22, 30, 40, 35]);
        let mut p = Pictures::new(&all, None, 1);
        assert_eq!([0, 10, 20, 15, 15].map(|t| p.next(t).0), [0, 10, 20, 15, 15]);
    }

    /// A joined file's times go back: the decoder is given others that do not, in the order the
    /// pictures are shown in, and each picture gets its own again.
    #[test]
    fn times_given_go_forward() {
        assert!(Forward::new(&stored(&[(0, 0, true, false), (10, 30, false, false), (20, 10, false, false), (30, 20, false, false)])).is_none());
        // The second clip begins (with a B-picture) where the first is not over yet.
        let all = [(0, 0, true, false), (10, 30, false, false), (20, 10, false, false), (21, 12, true, false), (22, 40, false, false), (23, 14, false, false)];
        let f = Forward::new(&stored(&all)).unwrap();
        let given: Vec<i64> = all.iter().map(|p| f.give(p.0, p.1)).collect();
        assert_eq!(given, [0, 30, 10, 31, 40, 32]);
        assert_eq!(given.iter().map(|g| f.back(*g).unwrap()).collect::<Vec<_>>(), all.map(|p| p.1));
    }
}
