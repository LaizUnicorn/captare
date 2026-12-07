//! Following one task through the log: every capture, upload or recording gets a short
//! number, and the lines about it start with `task N: ` however many threads it crosses.

use std::cell::Cell;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::{Context, Poll};

static LAST: AtomicU64 = AtomicU64::new(0);
static IN_APP: AtomicBool = AtomicBool::new(false);

thread_local! {
    static CURRENT: Cell<u64> = const { Cell::new(0) };
}

/// A task's number (0: none).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Task(u64);

impl Task {
    /// A new task.
    pub fn start() -> Task {
        Task(LAST.fetch_add(1, Ordering::Relaxed) + 1)
    }

    /// The task this code runs for, else a new one.
    pub fn current_or_new() -> Task {
        match current() {
            Task(0) => Task::start(),
            t => t,
        }
    }

    /// Run `f` as part of this task.
    pub fn run<R>(self, f: impl FnOnce() -> R) -> R {
        struct Back(u64);
        impl Drop for Back {
            fn drop(&mut self) {
                CURRENT.set(self.0);
            }
        }
        let _back = Back(CURRENT.replace(self.0));
        f()
    }

    /// `cx.spawn` as part of this task.
    pub fn spawn<R: 'static>(self, cx: &gpui::App, f: impl AsyncFnOnce(&mut gpui::AsyncApp) -> R + 'static) -> gpui::Task<R> {
        cx.spawn(async move |cx| self.follow(f(cx)).await)
    }

    /// `fut` as part of this task, wherever it is polled.
    pub fn follow<F: Future>(self, fut: F) -> Follow<F> {
        Follow { task: self, fut: Box::pin(fut) }
    }
}

impl std::fmt::Display for Task {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0 == 0 { Ok(()) } else { write!(f, "task {}: ", self.0) }
    }
}

/// The task this code runs for; shows as the start of a log line.
pub fn current() -> Task {
    Task(CURRENT.get())
}

pub struct Follow<F> {
    task: Task,
    fut: Pin<Box<F>>,
}

impl<F: Future> Future for Follow<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let task = self.task;
        let fut = self.fut.as_mut();
        task.run(|| fut.poll(cx))
    }
}

/// This process is the app, not a scripted command.
pub fn is_app() {
    IN_APP.store(true, Ordering::Relaxed);
}

/// `level` in the app. Scripted commands show warnings and errors on standard error, which
/// has to stay as it is for scripts: there it is `info` at most, for the log file only.
pub fn level(level: log::Level) -> log::Level {
    if IN_APP.load(Ordering::Relaxed) { level } else { level.max(log::Level::Info) }
}

/// An error that a window shows itself (or nobody shows): into the log, once.
pub fn error(what: &str, e: &dyn std::fmt::Display) {
    let text = format!("{e:#}");
    let level = if text.ends_with("cancelled") { log::Level::Info } else { log::Level::Error };
    log::log!(level, "{}{what}: {text}", current());
}

/// [`error`] for work whose result nobody waits for.
pub fn failed<T>(what: &str, r: anyhow::Result<T>) {
    if let Err(e) = r {
        error(what, &e);
    }
}

/// Milliseconds since `t`.
pub fn ms(t: std::time::Instant) -> u128 {
    t.elapsed().as_millis()
}

/// ` (workflow NAME)`, or nothing.
pub fn workflow(name: Option<&str>) -> String {
    name.map(|n| format!(" (workflow {n})")).unwrap_or_default()
}

/// A link for the log: only its scheme and host (its path can be what keeps it private).
pub fn link(url: &str) -> String {
    let Some((scheme, rest)) = url.trim().split_once("://") else { return "a link".into() };
    let host = rest.split(['/', '?', '#', '\\']).next().unwrap_or_default();
    format!("{scheme}://{}/…", host.rsplit('@').next().unwrap_or_default())
}

/// `text` (an error) for the log, with only the host of each of `urls`.
pub fn without_links(mut text: String, urls: &[String]) -> String {
    let mut urls: Vec<&str> = urls.iter().map(String::as_str).collect();
    // A link can be the start of another one.
    urls.sort_by_key(|u| std::cmp::Reverse(u.len()));
    for u in urls {
        let host = link(u);
        text = text.replace(&format!("`{u}`"), &format!("`{host}`"));
        if crate::pipeline::url_like(u) {
            text = text.replace(u, &host);
            // Errors can have it without its query.
            let path = u.split(['?', '#']).next().unwrap_or_default();
            if path.splitn(4, '/').nth(3).is_some_and(|p| !p.is_empty()) {
                text = text.replace(path, &host);
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_task_keeps_its_number() {
        let (a, b) = (Task::start(), Task::start());
        assert_ne!(a, b);
        assert_eq!(current().to_string(), "");
        futures::executor::block_on(a.follow(async {
            assert_eq!(Task::current_or_new(), a);
            b.follow(async { assert_eq!(current(), b) }).await;
            assert_eq!(current(), a);
        }));
        assert_eq!(current(), Task(0));
    }

    #[test]
    fn links_lose_everything_private() {
        assert_eq!(link("https://me:pw@x.example/secret?k=1"), "https://x.example/…");
        assert_eq!(link("https://x.example?k=1"), "https://x.example/…");
        assert_eq!(link("mailto:me@x.example"), "a link");
    }

    #[test]
    fn errors_lose_the_links() {
        let urls = ["https://x.example/a".to_string(), "https://x.example/a/secret?k=1".into(), "typed secret".into()];
        let of = |s: &str| without_links(s.into(), &urls);
        assert_eq!(of("shortening https://x.example/a/secret?k=1 with isgd: refused"), "shortening https://x.example/… with isgd: refused");
        assert_eq!(of("no answer for https://x.example/a/secret"), "no answer for https://x.example/…");
        assert_eq!(of("`typed secret` is not an http(s) link"), "`a link` is not an http(s) link");
    }
}
