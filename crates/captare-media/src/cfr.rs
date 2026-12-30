//! A recording's constant-rate clock, shared by Windows and Linux: one picture per tick from
//! the first one (ffmpeg's constant-rate output sync, VSYNC_CFR), so the file lasts as long
//! as the recording did. Also [`Reopening`], for a screen that can't be captured for a while.
//!
//! The clock follows fftools/ffmpeg_filter.c (`video_sync_process`).
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use std::io::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};

/// What the picture source has now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Latest {
    /// Nothing new: the last picture stays.
    Same,
    /// A new picture is in the buffer.
    New,
    /// The stream ended (the user stopped sharing).
    Ended,
}

/// A source of pictures for [`cfr`].
pub trait Pictures {
    /// Wait for the first picture and put it in `buf`.
    fn first(&mut self, buf: &mut Vec<u8>) -> Result<()>;
    /// The newest picture since the last call, into `buf`, without waiting.
    fn latest(&mut self, buf: &mut Vec<u8>) -> Result<Latest>;
}

/// The constant-rate clock: one picture per tick of `fps` from the first picture until
/// `stop`, the last one again for the ticks nothing new came for or the writer fell behind
/// on; `pts` is the tick. `on_start` gets the time of tick 0. Gives the number of pictures
/// written and the error that ended the recording early, from the source or from `write`, if
/// one did. An `Err` comes before anything is written.
pub fn cfr(src: &mut dyn Pictures, fps: u32, stop: &AtomicBool, on_start: &mut dyn FnMut(Instant), write: &mut dyn FnMut(&[u8], i64) -> Result<()>) -> Result<(u64, Option<anyhow::Error>)> {
    if fps == 0 || fps > 240 {
        bail!("{fps} frames a second is not possible");
    }
    let mut buf = Vec::new();
    src.first(&mut buf)?;
    let period = Duration::from_secs_f64(1.0 / fps as f64);
    let start = Instant::now();
    on_start(start);
    let mut k: u64 = 0;
    // The first picture is written even when the stop came while the source was starting.
    while k == 0 || !stop.load(Ordering::Relaxed) {
        let due = start + period.mul_f64(k as f64);
        let now = Instant::now();
        if due > now {
            std::thread::sleep(due - now);
        }
        if k > 0 {
            match src.latest(&mut buf) {
                Ok(Latest::Same | Latest::New) => {}
                Ok(Latest::Ended) => break,
                Err(e) => return Ok((k, Some(e.context("the screen stopped")))),
            }
        }
        // Ticks that went by while the last picture was being made get this one too.
        let behind = (Instant::now().saturating_duration_since(start).as_secs_f64() * fps as f64).floor() as u64;
        let upto = behind.max(k);
        for pts in k..=upto {
            if let Err(e) = write(&buf, pts as i64) {
                return Ok((pts, Some(e.context("writing the video failed"))));
            }
        }
        if upto > k {
            log::debug!("{} pictures repeated: the recorder fell behind", upto - k);
        }
        k = upto + 1;
    }
    Ok((k, None))
}

/// A screen that can fail for a while and is then opened again.
pub trait Screen {
    /// The picture now, into `buf`; `first`: wait for one. `buf` stays as it is on an error
    /// and while there is no new picture.
    fn grab(&mut self, buf: &mut Vec<u8>, first: bool) -> Result<()>;
}

/// How long a lost screen is left before the next try.
pub const TRY_AGAIN: Duration = Duration::from_millis(500);

/// [`Pictures`] from a screen that Windows takes away for a while: the lock screen,
/// Ctrl+Alt+Del, a UAC prompt, a change of display mode. A grab that fails after the first
/// picture ends nothing: the last picture stays, and the screen is opened again every `wait`
/// until it gives pictures. No error says for certain that it never will, so there is no
/// giving up. A first picture that fails is an error, so a way of recording that can't work
/// fails at once.
pub struct Reopening<S, F> {
    open: F,
    screen: Option<S>,
    wait: Duration,
    /// The last failure since the last picture.
    failed: Option<Instant>,
}

impl<S: Screen, F: FnMut() -> Result<S>> Reopening<S, F> {
    pub fn new(open: F, wait: Duration) -> Self {
        Reopening { open, screen: None, wait, failed: None }
    }
}

impl<S: Screen, F: FnMut() -> Result<S>> Pictures for Reopening<S, F> {
    fn first(&mut self, buf: &mut Vec<u8>) -> Result<()> {
        let mut screen = (self.open)()?;
        screen.grab(buf, true)?;
        self.screen = Some(screen);
        Ok(())
    }

    fn latest(&mut self, buf: &mut Vec<u8>) -> Result<Latest> {
        if self.failed.is_some_and(|at| at.elapsed() < self.wait) {
            return Ok(Latest::Same);
        }
        // A screen that fails is dropped before the next one is opened: Windows refuses two
        // duplications of one output.
        let grabbed = match self.screen.take() {
            Some(s) => Ok(s),
            None => (self.open)(),
        }
        .and_then(|mut s| s.grab(buf, false).map(|()| s));
        match grabbed {
            Ok(s) => {
                self.screen = Some(s);
                if self.failed.take().is_some() {
                    say(format_args!("the screen is open again"));
                }
                Ok(Latest::New)
            }
            Err(e) => {
                if self.failed.replace(Instant::now()).is_none() {
                    say(format_args!("the screen can't be captured ({e:#}); the last picture stays until it can"));
                }
                Ok(Latest::Same)
            }
        }
    }
}

/// A message on stderr that may be lost: Captare sends it to a file, and on a full disk
/// `eprintln!` would panic, with the video not finished yet.
fn say(message: std::fmt::Arguments) {
    let _ = writeln!(std::io::stderr(), "captare-media: {message}");
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    /// A screen with a new picture every other call, which stalls once as `slow` says.
    struct Fake {
        calls: u32,
        slow: Option<(u32, Duration)>,
    }

    impl Pictures for Fake {
        fn first(&mut self, buf: &mut Vec<u8>) -> Result<()> {
            buf.clear();
            buf.extend_from_slice(&0u32.to_le_bytes());
            Ok(())
        }

        fn latest(&mut self, buf: &mut Vec<u8>) -> Result<Latest> {
            self.calls += 1;
            if let Some((at, d)) = self.slow
                && at == self.calls
            {
                std::thread::sleep(d);
            }
            if self.calls.is_multiple_of(2) {
                return Ok(Latest::Same);
            }
            buf.clear();
            buf.extend_from_slice(&self.calls.to_le_bytes());
            Ok(Latest::New)
        }
    }

    fn run_fake(slow: Option<(u32, Duration)>, secs: f64) -> (Vec<(i64, u32)>, Duration) {
        let stop = AtomicBool::new(false);
        let mut got = Vec::new();
        let mut t0 = None;
        let (n, ended) = std::thread::scope(|threads| {
            threads.spawn(|| {
                std::thread::sleep(Duration::from_secs_f64(secs));
                stop.store(true, Ordering::SeqCst);
            });
            cfr(&mut Fake { calls: 0, slow }, 50, &stop, &mut |t| t0 = Some(t), &mut |px, pts| {
                got.push((pts, u32::from_le_bytes(px.try_into().unwrap())));
                Ok(())
            })
            .unwrap()
        });
        let took = t0.unwrap().elapsed();
        assert!(ended.is_none());
        assert_eq!(n as usize, got.len());
        (got, took)
    }

    #[test]
    fn constant_rate_with_repeats() {
        let (got, took) = run_fake(None, 1.0);
        // One picture per tick, numbered from 0 without gaps.
        assert!(got.iter().enumerate().all(|(i, p)| p.0 == i as i64));
        let want = took.as_secs_f64() * 50.0;
        assert!((got.len() as f64 - want).abs() <= 2.0, "{} pictures in {took:?}", got.len());
        // The ticks without a new picture repeat the last one. How many ticks a call fills
        // depends on how late the system wakes the loop, so only the order is exact: 0, 1, 3,
        // 5 and so on, each new one staying for at least the next call, which brings none.
        let runs: Vec<_> = got.chunk_by(|a, b| a.1 == b.1).collect();
        assert!(runs.len() > 2);
        assert!(runs.iter().enumerate().all(|(i, r)| r[0].1 == (2 * i as u32).saturating_sub(1)));
        assert!(runs[1..runs.len() - 1].iter().all(|r| r.len() >= 2));
        // A source that stalls for 300 ms: its ticks are filled, the length still matches.
        let (got, took) = run_fake(Some((10, Duration::from_millis(300))), 1.0);
        assert!(got.iter().enumerate().all(|(i, p)| p.0 == i as i64));
        let want = took.as_secs_f64() * 50.0;
        assert!((got.len() as f64 - want).abs() <= 2.0, "{} pictures in {took:?}", got.len());
        let repeated = got.windows(2).filter(|w| w[0].1 == w[1].1).count();
        assert!(repeated >= 14, "{repeated} repeats");
    }

    #[test]
    fn a_failed_write_is_told_with_the_pictures_written_before_it() {
        let stop = AtomicBool::new(false);
        for good in [0, 3] {
            let (n, ended) = cfr(&mut Fake { calls: 0, slow: None }, 240, &stop, &mut |_| {}, &mut |_, pts| if pts < good { Ok(()) } else { bail!("disk full") }).unwrap();
            assert_eq!(n, good as u64);
            assert_eq!(format!("{:#}", ended.unwrap()), "writing the video failed: disk full");
        }
        // Stopped before the first tick: it is written all the same.
        let stopped = AtomicBool::new(true);
        let (n, ended) = cfr(&mut Fake { calls: 0, slow: None }, 30, &stopped, &mut |_| {}, &mut |_, _| Ok(())).unwrap();
        assert!(n >= 1 && ended.is_none());
    }

    /// A screen whose grabs go as `steps` says, one letter each: `+` a new picture (its
    /// number), `=` nothing new, `x` a failure, `!` opening it fails.
    struct Script<'a> {
        steps: &'a [u8],
        at: &'a Cell<usize>,
    }

    impl Screen for Script<'_> {
        fn grab(&mut self, buf: &mut Vec<u8>, _first: bool) -> Result<()> {
            let at = self.at.get();
            self.at.set(at + 1);
            match self.steps[at] {
                b'+' => *buf = vec![at as u8],
                b'=' => {}
                _ => bail!("access denied"),
            }
            Ok(())
        }
    }

    #[test]
    fn a_lost_screen_is_opened_again_and_the_last_picture_stays() {
        let steps = b"++x!!x+=+";
        let (at, opened) = (Cell::new(0), Cell::new(0));
        let mut src = Reopening::new(
            || {
                opened.set(opened.get() + 1);
                if steps.get(at.get()) == Some(&b'!') {
                    at.set(at.get() + 1);
                    bail!("refused");
                }
                Ok(Script { steps, at: &at })
            },
            Duration::ZERO,
        );
        let mut buf = Vec::new();
        src.first(&mut buf).unwrap();
        let seen: Vec<u8> = (1..steps.len())
            .map(|_| {
                assert_ne!(src.latest(&mut buf).unwrap(), Latest::Ended);
                buf[0]
            })
            .collect();
        assert_eq!(seen, [1, 1, 1, 1, 1, 6, 6, 8]);
        // At the start, then after each of the two lost screens until one opens.
        assert_eq!(opened.get(), 5);
    }

    #[test]
    fn the_next_try_waits_and_a_first_picture_that_fails_is_an_error() {
        let (at, opened) = (Cell::new(0), Cell::new(0));
        let open = || {
            opened.set(opened.get() + 1);
            Ok(Script { steps: b"+x", at: &at })
        };
        let mut src = Reopening::new(open, Duration::from_secs(3600));
        let mut buf = Vec::new();
        src.first(&mut buf).unwrap();
        for _ in 0..100 {
            assert_eq!(src.latest(&mut buf).unwrap(), Latest::Same);
        }
        assert_eq!((opened.get(), at.get()), (1, 2));

        let at = Cell::new(0);
        let mut src = Reopening::new(|| Ok(Script { steps: b"x", at: &at }), Duration::ZERO);
        assert!(src.first(&mut buf).is_err());
    }
}
