//! Cuts an H.264 stream into its pictures. A packet of a container may hold
//! several of them or a part of one, and the decoders want one at a time; GStreamer's parsers,
//! which do this too, are in a package many systems lack. (So that each picture also gets its own
//! time, or is known to have none.)

use std::collections::VecDeque;

/// The most of a stream kept while no picture begins.
const MOST: usize = 64 << 20;

#[derive(Default)]
pub struct Cutter {
    buf: Vec<u8>,
    /// Where in `buf` which time applies from: to the first picture beginning there or later.
    marks: VecDeque<(usize, f64)>,
    /// Looked through up to here.
    at: usize,
    /// Where the current picture (or the headers before it) begins, and its time.
    start: Option<usize>,
    time: Option<f64>,
    /// Whether the current picture itself has begun.
    begun: bool,
}

impl Cutter {
    /// After a seek.
    pub fn clear(&mut self) {
        self.buf.clear();
        self.marks.clear();
        (self.at, self.start, self.time, self.begun) = (0, None, None, false);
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
            let Some(&[code, a]) = self.buf.get(p + 3..p + 5).and_then(|h| h.as_array()) else {
                if ended {
                    break;
                }
                self.at = p;
                return None;
            };
            // Whether a new picture begins here, and whether this is picture data already.
            let (new, data) = match code & 31 {
                // A slice; its first bit says that it starts with the first block.
                1 | 2 | 5 => (a & 0x80 != 0, true),
                6..=9 | 14..=18 => (true, false),
                _ => (false, false),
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
            let last = self.start.filter(|_| self.begun).map(|s| (self.buf[s..].to_vec(), self.time));
            self.clear();
            return last;
        }
        self.at = self.at.max(self.buf.len().saturating_sub(2));
        None
    }
}

/// Whether an H.264 stream's piece `b` starts a sequence that needs nothing before it, or says
/// that decoding can begin there (a recovery point, as an open group of pictures has).
pub fn h264_key(b: &[u8]) -> bool {
    b.windows(4).enumerate().filter(|(_, w)| w[..3] == [0, 0, 1]).any(|(at, w)| match w[3] & 31 {
        5 | 7 => true,
        6 => recovers(&b[at + 4..]),
        _ => false,
    })
}

/// Whether one of the messages of an SEI unit is a recovery point.
fn recovers(b: &[u8]) -> bool {
    let mut b = &b[..b.windows(3).position(|w| w == [0, 0, 1]).unwrap_or(b.len())];
    let number = |b: &mut &[u8]| {
        let more = b.iter().take_while(|b| **b == 0xFF).count();
        let n = more * 255 + *b.get(more)? as usize;
        *b = &b[more + 1..];
        Some(n)
    };
    // (After the last one comes 0x80.)
    while b.len() > 2
        && let (Some(kind), Some(size)) = (number(&mut b), number(&mut b))
    {
        if kind == 6 {
            return true;
        }
        b = b.get(size..).unwrap_or_default();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cut(pieces: &[(&[u8], f64)]) -> Vec<(Vec<u8>, Option<f64>)> {
        let mut c = Cutter::default();
        let mut out = Vec::new();
        for (b, t) in pieces {
            c.push(b, *t);
            while let Some(p) = c.next(false) {
                out.push(p);
            }
        }
        out.extend(c.next(true));
        assert!(c.next(true).is_none());
        out
    }

    /// However the stream is cut into packets, the same pictures come out; a time goes to the
    /// first one that begins in the packet.
    #[test]
    fn pictures_are_cut_apart() {
        // Parameter sets and a picture of two slices; one that begins with a delimiter; one
        // without anything before it. What comes before the first is dropped.
        let d = [0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 3, 0, 0, 1, 0x65, 0x88, 1, 0, 0, 1, 0x65, 0x48, 1];
        let e = [0, 0, 1, 9, 0xF0, 0, 0, 1, 0x41, 0x9A, 1];
        let f = [0, 0, 1, 0x01, 0x9E, 1, 1];
        let all = [&[7, 7, 0, 0, 1, 0x41, 0x11, 1], &d[..], &e, &f].concat();
        for n in 1..=all.len() {
            let pieces: Vec<_> = all.chunks(n).enumerate().map(|(i, c)| (c, i as f64)).collect();
            let got = cut(&pieces);
            assert_eq!(got.iter().map(|g| g.0.clone()).collect::<Vec<_>>(), [d.to_vec(), e.to_vec(), f.to_vec()], "in pieces of {n}");
            // The piece each picture begins in (with the zero in front) or a later one it alone
            // begins in.
            let begins = [8, 8 + d.len(), 8 + d.len() + e.len()];
            for (g, at) in got.iter().zip(begins) {
                assert!(g.1.is_none_or(|t| t <= (at / n) as f64), "in pieces of {n}: {:?}", g.1);
            }
            assert_eq!(got[0].1, Some((8 / n) as f64), "in pieces of {n}");
        }
    }
}
