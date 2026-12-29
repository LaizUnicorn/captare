//! Calls into the system's decoders that sometimes never return.
//!
//! GStreamer's `decodebin` can lock itself up while it is started or stopped (its state change
//! and a streaming thread that adds a pad each wait for the other), and Media Foundation's
//! source reader can miss an event it waits for. Both are rare, and nothing in the process can
//! free them: such a call is made on a thread of its own, which is given up on ([`within`]).
//! On Windows every picture is such a call. Only those after a seek, where it happens, are made
//! that way; the helper program watches all of them and ends with an error ([`watch`]).

pub use on_a_thread::within;
#[cfg(windows)]
pub use watched::{call, watch};

mod on_a_thread {
    use std::sync::mpsc::{RecvTimeoutError, sync_channel};
    use std::time::Duration;

    use anyhow::{Context, Result, bail};

    /// What `f` gives, or an error when it takes longer than `limit`: its thread is then left
    /// behind, with all that it holds.
    pub fn within<T: Send + 'static>(limit: Duration, what: &str, f: impl FnOnce() -> T + Send + 'static) -> Result<T> {
        let (tx, rx) = sync_channel(1);
        std::thread::Builder::new().name("system decoder".into()).spawn(move || tx.send(f())).context("starting a thread")?;
        match rx.recv_timeout(limit) {
            Ok(r) => Ok(r),
            Err(RecvTimeoutError::Timeout) => {
                log::warn!("the system's decoder is stuck while {what}");
                bail!("the system's decoder stopped answering while {what}")
            }
            Err(RecvTimeoutError::Disconnected) => bail!("the system's decoder failed while {what}"),
        }
    }
}

#[cfg(windows)]
mod watched {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, Once, PoisonError};
    use std::time::Duration;

    /// How often the calls are looked at, and how many times one is found still going on before
    /// it counts as stuck: a minute. Looks are counted, not time, so that a computer that slept
    /// in the middle of a call doesn't end it.
    const LOOK: Duration = Duration::from_secs(5);
    const LOOKS: u32 = 12;

    struct Going {
        id: u64,
        what: &'static str,
        looks: u32,
    }

    /// The calls going on now.
    struct Calls(Mutex<(u64, Vec<Going>)>);

    impl Calls {
        const fn new() -> Calls {
            Calls(Mutex::new((0, Vec::new())))
        }

        fn begin(&self, what: &'static str) -> u64 {
            let mut c = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            c.0 += 1;
            let id = c.0;
            c.1.push(Going { id, what, looks: 0 });
            id
        }

        fn end(&self, id: u64) {
            self.0.lock().unwrap_or_else(PoisonError::into_inner).1.retain(|g| g.id != id);
        }

        /// One look: a call that has been going on for `most` of them.
        fn look(&self, most: u32) -> Option<&'static str> {
            let mut c = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            c.1.iter_mut().find_map(|g| {
                g.looks += 1;
                (g.looks > most).then_some(g.what)
            })
        }
    }

    static CALLS: Calls = Calls::new();
    static WATCHED: AtomicBool = AtomicBool::new(false);

    /// End this program when a call never returns: for the helper program only.
    pub fn watch() {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            let looking = std::thread::Builder::new().name("stuck decoders".into()).spawn(|| {
                loop {
                    std::thread::sleep(LOOK);
                    if let Some(what) = CALLS.look(LOOKS) {
                        give_up(what);
                    }
                }
            });
            WATCHED.store(looking.is_ok(), Ordering::Relaxed);
        });
    }

    fn give_up(what: &str) -> ! {
        use std::io::Write;
        use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        let _ = writeln!(std::io::stderr(), "captare-media: Windows' video decoder stopped answering while {what}");
        // SAFETY: this process. (Its usual end could wait for the stuck decoder's threads.)
        let _ = unsafe { TerminateProcess(GetCurrentProcess(), 1) };
        std::process::abort()
    }

    /// A call that goes on until this is dropped.
    pub struct Call(Option<u64>);

    pub fn call(what: &'static str) -> Call {
        // (A test that gets stuck ends too, and says so.)
        #[cfg(test)]
        watch();
        Call(WATCHED.load(Ordering::Relaxed).then(|| CALLS.begin(what)))
    }

    impl Drop for Call {
        fn drop(&mut self) {
            if let Some(id) = self.0 {
                CALLS.end(id);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn only_a_call_that_never_ends_is_stuck() {
            let calls = Calls::new();
            assert_eq!(calls.look(2), None);
            let stuck = calls.begin("reading");
            for _ in 0..2 {
                // Others come and go meanwhile.
                let other = calls.begin("seeking");
                assert_eq!(calls.look(2), None);
                calls.end(other);
            }
            assert_eq!(calls.look(2), Some("reading"));
            calls.end(stuck);
            assert_eq!(calls.look(0), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::within;

    #[test]
    fn a_call_that_never_returns_is_given_up_on() {
        assert_eq!(within(Duration::from_secs(60), "counting", || 7).unwrap(), 7);
        let (hold, held) = std::sync::mpsc::channel::<()>();
        let e = within(Duration::from_millis(50), "waiting", move || held.recv().is_ok()).unwrap_err();
        assert_eq!(e.to_string(), "the system's decoder stopped answering while waiting");
        drop(hold);
        assert!(within(Duration::from_secs(60), "failing", || std::panic::resume_unwind(Box::new(()))).map(|()| ()).is_err());
    }
}
