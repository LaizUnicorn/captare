//! Cuts an H.264, MPEG-1 or MPEG-2 stream into its pictures. A packet of a container may hold
//! several of them or a part of one, and the decoders want one at a time; GStreamer's parsers,
//! which do this too, are in a package many systems lack.

use std::collections::VecDeque;

/// The most of a stream kept while no picture begins.
const MOST: usize = 64 << 20;

pub struct Cutter {
    h264: bool,
    buf: Vec<u8>,
    /// Where in `buf` which time applies from: to the first picture beginning there or later.
    marks: VecDeque<(usize, f64)>,
    /// Looked through up to here.
    at: usize,
    /// Where the current picture (or the headers before it) begins, and its time.
    start: Option<usize>,
    time: Option<f64>,
    /// Whether the current picture itself has begun, and in MPEG-1 and 2 its number.
    begun: bool,
    number: Option<u16>,
}

impl Cutter {
    /// `None` for codecs it doesn't know.
    pub fn new(codec: &str) -> Option<Cutter> {
        let h264 = match codec {
            "h264" => true,
            "mpeg1video" | "mpeg2video" => false,
            _ => return None,
        };
        Some(Cutter { h264, buf: Vec::new(), marks: VecDeque::new(), at: 0, start: None, time: None, begun: false, number: None })
    }

    /// After a seek.
    pub fn clear(&mut self) {
        self.buf.clear();
        self.marks.clear();
        (self.at, self.start, self.time, self.begun, self.number) = (0, None, None, false, None);
    }

    /// More of the stream: the first picture that begins in it is shown at `time`.
    pub fn push(&mut self, data: &[u8], time: f64) {
        if self.buf.len() > MOST {
            self.clear();
        }
        self.marks.push_back((self.buf.len(), time));
        self.buf.extend_from_slice(data);
    }

    /// The next whole picture, with its time where the container gives it one; `None` until
    /// there is more. `ended`: nothing more comes.
    pub fn next(&mut self, ended: bool) -> Option<(Vec<u8>, Option<f64>)> {
        while let Some(n) = self.buf[self.at..].windows(3).position(|w| w == [0, 0, 1]) {
            let p = self.at + n;
            let Some(&[code, a, b]) = self.buf.get(p + 3..p + 6).and_then(|h| h.as_array()) else {
                if ended {
                    break;
                }
                self.at = p;
                return None;
            };
            // Whether a new picture begins here, and whether this is picture data already.
            let (new, data) = if self.h264 {
                match code & 31 {
                    // A slice; its first bit says that it starts with the first block.
                    1 | 2 | 5 => (a & 0x80 != 0, true),
                    6..=9 | 14..=18 => (true, false),
                    _ => (false, false),
                }
            } else {
                match code {
                    0 => {
                        // The second field of a picture has the number of the first.
                        let number = Some((a as u16) << 2 | b as u16 >> 6);
                        let new = !self.begun || number != self.number;
                        self.number = number;
                        (new, true)
                    }
                    0xB3 | 0xB8 => (true, false),
                    _ => (false, false),
                }
            };
            self.at = p + 3;
            if !new {
                continue;
            }
            // A zero in front belongs to the start: GStreamer's parser would give this picture
            // the time of the one before with it.
            let q = if p > 0 && self.buf[p - 1] == 0 { p - 1 } else { p };
            let done = self.start.filter(|_| self.begun).map(|s| (self.buf[s..q].to_vec(), self.time));
            if done.is_some() || self.start.is_none() {
                self.buf.drain(..q);
                self.marks.iter_mut().for_each(|m| m.0 = m.0.saturating_sub(q));
                (self.at, self.start, self.time) = (p - q + 3, Some(0), None);
                while self.marks.front().is_some_and(|m| m.0 <= p - q) {
                    self.time = self.marks.pop_front().map(|m| m.1);
                }
            }
            self.begun = data;
            if done.is_some() {
                return done;
            }
        }
        if ended {
            let mut last = self.start.filter(|_| self.begun).map(|s| (self.buf[s..].to_vec(), self.time));
            // Without the code that ends a sequence, GStreamer's mpeg2dec keeps the last two.
            if let Some((b, _)) = last.as_mut().filter(|_| !self.h264) {
                b.extend([0, 0, 1, 0xB7]);
            }
            self.clear();
            return last;
        }
        self.at = self.at.max(self.buf.len().saturating_sub(2));
        None
    }
}

/// Whether an H.264 stream's piece `b` starts a sequence that needs nothing before it.
pub fn h264_key(b: &[u8]) -> bool {
    b.windows(4).filter(|w| w[..3] == [0, 0, 1]).any(|w| matches!(w[3] & 31, 5 | 7))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cut(codec: &str, pieces: &[(&[u8], f64)]) -> Vec<(Vec<u8>, Option<f64>)> {
        let mut c = Cutter::new(codec).unwrap();
        let mut out = Vec::new();
        for (b, t) in pieces {
            c.push(b, *t);
            while let Some(p) = c.next(false) {
                out.push(p);
            }
        }
        out.extend(c.next(true).map(|(b, t)| (b.strip_suffix(&[0, 0, 1, 0xB7]).map(|b| b.to_vec()).unwrap_or(b), t)));
        assert!(c.next(true).is_none());
        out
    }

    /// However the stream is cut into packets, the same pictures come out; a time goes to the
    /// first one that begins in the packet.
    #[test]
    fn pictures_are_cut_apart() {
        // Sequence, group and picture 0 of two fields, a slice each; picture 2; picture 1.
        let a = [0, 0, 1, 0xB3, 1, 2, 0, 0, 1, 0xB8, 9, 9, 0, 0, 1, 0, 0, 0x08, 0, 0, 1, 1, 7, 0, 0, 1, 0, 0, 0x10, 0, 0, 1, 1, 8];
        let b = [0, 0, 1, 0, 0, 0x88, 0, 0, 1, 1, 5, 0, 0, 1, 2, 6];
        let c = [0, 0, 1, 0, 0, 0x48, 0, 0, 1, 1, 4];
        let all = [&a[..], &b, &c].concat();
        let want = [a.to_vec(), b.to_vec(), c.to_vec()];
        for n in 1..=all.len() {
            let pieces: Vec<_> = all.chunks(n).enumerate().map(|(i, c)| (c, i as f64)).collect();
            let got = cut("mpeg2video", &pieces);
            assert_eq!(got.iter().map(|g| g.0.clone()).collect::<Vec<_>>(), want, "in pieces of {n}");
            assert_eq!(got[0].1, Some(0.0));
            let (from, to) = ((a.len() / n) as f64, (b.len() + a.len()) / n);
            assert!(got[1].1.is_none_or(|t| t <= from) && got[2].1.is_none_or(|t| t <= to as f64), "in pieces of {n}");
        }
        assert_eq!(cut("mpeg1video", &[(&all, 3.0)]).iter().map(|g| g.1).collect::<Vec<_>>(), [Some(3.0), None, None]);
        // Parameter sets and a picture of two slices; one that begins with a delimiter; one
        // without anything before it. What comes before the first is dropped.
        let d = [0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 3, 0, 0, 1, 0x65, 0x88, 1, 0, 0, 1, 0x65, 0x48, 1];
        let e = [0, 0, 1, 9, 0xF0, 0, 0, 1, 0x41, 0x9A, 1];
        let f = [0, 0, 1, 0x01, 0x9E, 1, 1];
        let all = [&[7, 7, 0, 0, 1, 0x41, 0x11, 1], &d[..], &e, &f].concat();
        for n in 1..=all.len() {
            let pieces: Vec<_> = all.chunks(n).map(|c| (c, 0.0)).collect();
            assert_eq!(cut("h264", &pieces).into_iter().map(|g| g.0).collect::<Vec<_>>(), [d.to_vec(), e.to_vec(), f.to_vec()], "in pieces of {n}");
        }
    }
}
