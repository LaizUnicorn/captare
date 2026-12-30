//! Notices when the windows stop reacting, while it happens: a freeze leaves no trace of its
//! own, and one that ends with the user closing Captare from outside looks like nothing at
//! all afterwards.
//!
//! A thread asks the UI thread for an answer once a second, but only for a minute after
//! something was done ([`awake`]); it sleeps the rest of the time. No answer for
//! [`Times::notice`] goes into the log and into the run's session file, from which the next
//! start makes a report when Captare never came back.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use captare_core::logs;

/// Something the user did, for the log. A freeze that follows names it.
macro_rules! did {
    ($($t:tt)*) => {{
        log::info!("{}{}", crate::trail::current(), format_args!($($t)*));
        crate::stall::awake();
    }};
}

struct Times {
    /// Between two questions.
    every: Duration,
    /// An answer that takes this long is a freeze.
    notice: Duration,
    /// How long to keep asking after something was done.
    keep: Duration,
}

const TIMES: Times = Times { every: Duration::from_secs(1), notice: Duration::from_secs(2), keep: Duration::from_secs(60) };
/// Slower than this is worth a line, though no freeze.
const SLOW: Duration = Duration::from_millis(300);

struct Watch {
    until: Mutex<Option<Instant>>,
    wake: Condvar,
}

static WATCH: Watch = Watch::new();

impl Watch {
    const fn new() -> Watch {
        Watch { until: Mutex::new(None), wake: Condvar::new() }
    }

    fn lock(&self) -> MutexGuard<'_, Option<Instant>> {
        self.until.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn awake(&self, keep: Duration) {
        let sleeping = self.lock().replace(Instant::now() + keep).is_none();
        if sleeping {
            self.wake.notify_one();
        }
    }

    /// Wait (without using any processor time) until something is done.
    fn wait(&self) {
        let mut until = self.lock();
        if until.is_some_and(|u| u <= Instant::now()) {
            *until = None;
        }
        while until.is_none() {
            until = self.wake.wait(until).unwrap_or_else(|e| e.into_inner());
        }
    }
}

#[derive(Debug, PartialEq)]
enum Event {
    /// No answer for this long, and still none.
    Frozen(Duration),
    /// The answer came after a freeze of this length.
    Back(Duration),
    /// It took this long.
    Slow(Duration),
}

/// Something was done: watch for the next while.
pub fn awake() {
    WATCH.awake(TIMES.keep);
}

/// Start watching. Once, from the app.
pub fn start(cx: &mut gpui::App) {
    let (ask, mut asked) = futures::channel::mpsc::unbounded::<()>();
    let (answer, answers) = std::sync::mpsc::channel();
    cx.spawn(async move |_| {
        use futures::StreamExt as _;
        while asked.next().await.is_some() {
            if answer.send(()).is_err() {
                break;
            }
        }
    })
    .detach();
    let run = move || watch(&WATCH, &TIMES, || ask.unbounded_send(()).is_ok(), &answers, report);
    if let Err(e) = std::thread::Builder::new().name("freeze watch".into()).spawn(run) {
        log::warn!("freezes will not be noticed: {e}");
    }
    awake();
}

/// Ask and wait for answers until the app ends.
fn watch(on: &Watch, times: &Times, ask: impl Fn() -> bool, answers: &Receiver<()>, mut tell: impl FnMut(Event)) {
    loop {
        on.wait();
        if !ask() {
            return;
        }
        let mut asked = Instant::now();
        let mut next = times.notice;
        let mut frozen = false;
        loop {
            let from = Instant::now();
            let step = next.saturating_sub(asked.elapsed());
            match answers.recv_timeout(step) {
                Ok(()) => break,
                Err(RecvTimeoutError::Disconnected) => return,
                // This thread was held up as well: the computer slept, or was overloaded.
                Err(RecvTimeoutError::Timeout) if from.elapsed() > step + times.notice => asked = Instant::now(),
                Err(RecvTimeoutError::Timeout) => {
                    frozen = true;
                    tell(Event::Frozen(asked.elapsed()));
                    // 2 s, 6 s, 18 s, 54 s ... a long one doesn't fill the log.
                    next *= 3;
                }
            }
        }
        let took = asked.elapsed();
        if frozen {
            tell(Event::Back(took));
        } else if took >= SLOW {
            tell(Event::Slow(took));
        }
        std::thread::sleep(times.every);
    }
}

/// The last thing in the log that a user would recognize.
fn last_step() -> String {
    logs::entries().iter().rev().find(|e| e.level <= log::Level::Info && e.area != "Freeze").map(|e| format!("{} {}", e.at.format("%H:%M:%S"), e.text.lines().next().unwrap_or_default())).unwrap_or_else(|| "nothing yet".into())
}

fn report(e: Event) {
    match e {
        Event::Frozen(d) => {
            let text = format!("the windows have not reacted for {:.1} s; before that: {}", d.as_secs_f64(), last_step());
            // The session file first: the log could be what hangs.
            crate::crash::note(logs::STALL_MARK, &text);
            log::warn!("{text}");
            log::logger().flush();
        }
        Event::Back(d) => {
            let text = format!("the windows react again after {:.1} s", d.as_secs_f64());
            crate::crash::note(logs::REACTS_MARK, &text);
            log::warn!("{text}");
        }
        Event::Slow(d) => log::debug!("the windows took {} ms to react", d.as_millis()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUICK: Times = Times { every: Duration::from_millis(1), notice: Duration::from_millis(40), keep: Duration::from_secs(60) };

    /// What `watch` tells when the first answer comes only after `held` says so.
    fn events(answer_after: usize) -> Vec<Event> {
        let on = Watch::new();
        on.awake(QUICK.keep);
        let (tx, rx) = std::sync::mpsc::channel();
        let asked = std::cell::Cell::new(0);
        let mut told = Vec::new();
        let mut tx = Some(tx);
        if answer_after == 0 {
            tx.as_ref().unwrap().send(()).unwrap();
        }
        watch(
            &on,
            &QUICK,
            || {
                asked.set(asked.get() + 1);
                asked.get() == 1
            },
            &rx,
            |e| {
                told.push(e);
                if told.len() == answer_after {
                    let _ = tx.take().unwrap().send(());
                }
            },
        );
        told
    }

    #[test]
    fn a_freeze_is_told_while_it_lasts_and_when_it_ends() {
        let told = events(2);
        assert!(matches!(told[..], [Event::Frozen(_), Event::Frozen(_), Event::Back(_)]), "{told:?}");
    }

    #[test]
    fn a_quick_answer_is_not_told() {
        assert_eq!(events(0), []);
    }

    #[test]
    fn it_sleeps_until_something_is_done() {
        let on = std::sync::Arc::new(Watch::new());
        *on.lock() = Some(Instant::now());
        let (tx, rx) = std::sync::mpsc::channel();
        let other = on.clone();
        let t = std::thread::spawn(move || {
            other.wait();
            tx.send(()).unwrap();
        });
        assert_eq!(rx.recv_timeout(Duration::from_millis(50)), Err(RecvTimeoutError::Timeout), "its time is over");
        on.awake(Duration::from_secs(60));
        rx.recv_timeout(Duration::from_secs(20)).expect("woken");
        t.join().unwrap();
    }
}
