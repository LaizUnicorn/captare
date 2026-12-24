//! Network monitor: how fast the internet answers, and when it was gone. Checks only while
//! its window is open and not paused.

use std::collections::VecDeque;
use std::io::Write as _;
use std::time::{Duration, Instant};

use captare_tools::ping::{CLOUDFLARE, GOOGLE, QUAD9, fastest};
use gpui::{ClickEvent, PathBuilder, SharedString};

use super::*;
use crate::theme::with_alpha;
use crate::ui::tools::options::{Network, Options};
use crate::ui::widgets::*;

/// A server that hasn't answered by then is gone.
const TIMEOUT: Duration = Duration::from_secs(2);
/// One lost answer is no outage: asked again after this long.
const ASK_AGAIN: Duration = Duration::from_secs(1);
/// Older answers are forgotten.
const KEEP: Duration = Duration::from_secs(24 * 3600);
/// As many entries of the log as are shown.
const SHOWN: usize = 1000;
const TIME: &str = "%Y-%m-%d %H:%M:%S";

struct Sample {
    at: Instant,
    /// Milliseconds; `None`: no answer.
    took: Option<f32>,
}

struct Event {
    time: String,
    up: bool,
}

struct NetworkView {
    o: Network,
    samples: VecDeque<Sample>,
    /// Newest first.
    events: VecDeque<Event>,
    up: Option<bool>,
    running: bool,
    /// Counts starts: a check begun before the last one is dropped.
    run: u64,
    status: String,
}

pub(super) fn open(cx: &mut App) {
    let opts = window_options(tr("Network Monitor"), 760.0, 700.0, (520.0, 460.0), cx);
    let res = crate::ui::window::open(cx, opts, |_, cx| {
        cx.new(|cx| {
            let mut v =
                NetworkView { o: Options::load().network, samples: VecDeque::new(), events: VecDeque::new(), up: None, running: false, run: 0, status: String::new() };
            v.read_log(cx);
            v.start(cx);
            v
        })
    });
    if let Err(e) = res {
        log::error!("cannot open the network monitor: {e:#}");
    }
}

fn log_file() -> PathBuf {
    captare_core::paths::data_dir().join("network-monitor.log")
}

/// A line of the log, in English whatever the language, so it can be read back.
fn line(e: &Event) -> String {
    format!("{} {}", e.time, if e.up { "Connected" } else { "Disconnected" })
}

fn parse(line: &str) -> Option<Event> {
    let (time, what) = line.trim().rsplit_once(' ')?;
    chrono::NaiveDateTime::parse_from_str(time, TIME).ok()?;
    match what {
        "Connected" => Some(Event { time: time.into(), up: true }),
        "Disconnected" => Some(Event { time: time.into(), up: false }),
        _ => None,
    }
}

/// Average milliseconds, and the share of answered checks.
fn summary<'a>(samples: impl Iterator<Item = &'a Sample>) -> Option<(Option<f32>, f32)> {
    let (mut all, mut answered, mut sum) = (0u32, 0u32, 0.0f32);
    for s in samples {
        all += 1;
        if let Some(ms) = s.took {
            answered += 1;
            sum += ms;
        }
    }
    (all > 0).then_some(((answered > 0).then_some(sum / answered as f32), answered as f32 * 100.0 / all as f32))
}

/// The slowest answer in each of `columns` equal parts of `span`, and whether one is missing
/// there: a day of checks draws as fast as a minute of them.
fn columns(samples: &[(f32, Option<f32>)], span: f32, columns: usize) -> Vec<(Option<f32>, bool)> {
    let mut out = vec![(None, false); columns];
    for (age, took) in samples {
        let x = ((1.0 - age / span) * columns as f32) as usize;
        let c = &mut out[x.min(columns - 1)];
        match took {
            Some(ms) => c.0 = Some(c.0.unwrap_or(0.0f32).max(*ms)),
            None => c.1 = true,
        }
    }
    out
}

/// The top of the scale: a round number no answer reaches past.
fn scale(max: f32) -> f32 {
    [10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1000.0].into_iter().find(|s| max <= *s).unwrap_or(2000.0)
}

fn ms(v: Option<f32>) -> String {
    v.map_or_else(|| "–".into(), |v| trf!("{ms} ms", ms = if v > 0.0 && v < 10.0 { format!("{v:.1}") } else { format!("{v:.0}") }))
}

impl NetworkView {
    fn read_log(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let old = cx
                .background_spawn(async move {
                    let text = std::fs::read(log_file()).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
                    text.lines().rev().filter_map(parse).take(SHOWN).collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.events.extend(old);
                cx.notify();
            });
        })
        .detach();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.run += 1;
        self.running = true;
        let run = self.run;
        // Ends with the window: `this` is gone then.
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(Some((servers, every, was_up))) = this.read_with(cx, |v, _| (v.running && v.run == run).then(|| (v.servers(), v.every(), v.up != Some(false)))) else {
                    return;
                };
                let mut took = cx.background_spawn(async move { fastest(servers, TIMEOUT) }).await;
                if took.is_none() && was_up {
                    cx.background_executor().timer(ASK_AGAIN).await;
                    took = cx.background_spawn(async move { fastest(servers, TIMEOUT) }).await;
                }
                let going = this.update(cx, |v, cx| {
                    let going = v.running && v.run == run;
                    if going {
                        v.add(took, cx);
                    }
                    going
                });
                if !going.unwrap_or(false) {
                    return;
                }
                cx.background_executor().timer(every).await;
            }
        })
        .detach();
        cx.notify();
    }

    fn servers(&self) -> &'static [std::net::Ipv4Addr] {
        match self.o.server {
            1 => &[CLOUDFLARE],
            2 => &[GOOGLE],
            3 => &[QUAD9],
            _ => &[CLOUDFLARE, GOOGLE, QUAD9],
        }
    }

    fn every(&self) -> Duration {
        Duration::from_secs(self.o.every.clamp(1, 3600))
    }

    fn add(&mut self, took: Option<Duration>, cx: &mut Context<Self>) {
        let now = Instant::now();
        while self.samples.front().is_some_and(|s| now - s.at > KEEP) {
            self.samples.pop_front();
        }
        self.samples.push_back(Sample { at: now, took: took.map(|t| t.as_secs_f32() * 1000.0) });
        let up = took.is_some();
        if self.up != Some(up) {
            self.up = Some(up);
            let e = Event { time: chrono::Local::now().format(TIME).to_string(), up };
            let text = line(&e) + "\n";
            self.events.push_front(e);
            self.events.truncate(SHOWN);
            cx.background_spawn(async move {
                let r = std::fs::OpenOptions::new().create(true).append(true).open(log_file()).and_then(|mut f| f.write_all(text.as_bytes()));
                if let Err(e) = r {
                    log::warn!("the network monitor's log can't be written: {e}");
                }
            })
            .detach();
        }
        cx.notify();
    }

    fn set(&mut self, change: impl FnOnce(&mut Network), cx: &mut Context<Self>) {
        let old = self.o.clone();
        change(&mut self.o);
        if self.o == old {
            return;
        }
        let new = self.o.clone();
        // The next check uses them at once.
        if self.running && (new.server, new.every) != (old.server, old.every) {
            self.start(cx);
        }
        cx.background_spawn(async move { Options::keep(|o| o.network = new) }).detach();
        cx.notify();
    }

    /// The span of the graph: the chosen one, or since the first check.
    fn span(&self) -> Duration {
        match self.o.minutes {
            0 => self.samples.front().map_or(Duration::ZERO, |s| s.at.elapsed()).max(Duration::from_secs(60)),
            m => Duration::from_secs(m * 60),
        }
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { captare_core::fsutil::replace(&log_file(), b"") }).await;
            let _ = this.update(cx, |v, cx| {
                match r {
                    Ok(_) => v.events.clear(),
                    Err(e) => v.status = trf!("Failed: {error}", error = format!("{e:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn graph(&self, t: &Theme) -> impl IntoElement + use<> {
        let span = self.span();
        let samples: Vec<_> = self.samples.iter().map(|s| (s.at.elapsed(), s.took)).filter(|(a, _)| *a <= span).map(|(a, took)| (a.as_secs_f32(), took)).collect();
        let top = scale(samples.iter().filter_map(|s| s.1).fold(0.0, f32::max));
        let (accent, lost, grid) = (t.accent, with_alpha(t.danger, 0.55), t.border);
        let seconds = span.as_secs_f32();
        // Checks further apart than this are not joined: the monitor was paused.
        let gap = self.every().as_secs_f32() * 3.0 + 10.0;
        let label = |s: String| div().text_xs().text_color(t.text_muted).child(s);
        div()
            .flex()
            .gap_2()
            .h(px(190.0))
            .flex_none()
            .child(div().w(px(52.0)).flex().flex_col().justify_between().items_end().children([1.0, 0.5, 0.0].map(|f| label(ms(Some(top * f))))))
            .child(
                canvas(
                    |_, _, _| {},
                    move |b, _, window, _| {
                        for f in [0.0, 0.5, 1.0] {
                            let y = b.origin.y + b.size.height * f;
                            window.paint_quad(fill(Bounds::new(point(b.origin.x, y), size(b.size.width, px(1.0))), grid));
                        }
                        let wide = f32::from(b.size.width);
                        // Two pixels each, so a lost answer can be seen.
                        let n = ((wide / 2.0) as usize).max(1);
                        let cols = columns(&samples, seconds, n);
                        let step = wide / n as f32;
                        let far = ((gap / seconds) * n as f32).max(1.0) as usize;
                        let mut path: Option<(PathBuilder, usize)> = None;
                        let mut done = Vec::new();
                        for (i, (took, missing)) in cols.into_iter().enumerate() {
                            let x = b.origin.x + px(step * (i as f32 + 0.5));
                            if missing {
                                window.paint_quad(fill(Bounds::new(point(x - px(step / 2.0), b.origin.y), size(px(step.max(2.0)), b.size.height)), lost));
                                done.extend(path.take().map(|p| p.0));
                            }
                            let Some(v) = took else { continue };
                            let at = point(x, b.origin.y + b.size.height * (1.0 - (v / top).min(1.0)));
                            if path.as_ref().is_some_and(|(_, last)| i - last > far) {
                                done.extend(path.take().map(|p| p.0));
                            }
                            match &mut path {
                                Some((p, last)) => {
                                    p.line_to(at);
                                    *last = i;
                                }
                                None => {
                                    let mut p = PathBuilder::stroke(px(1.5));
                                    p.move_to(at);
                                    // A single answer is a dot.
                                    p.line_to(at + point(px(1.5), px(0.0)));
                                    path = Some((p, i));
                                }
                            }
                        }
                        done.extend(path.map(|p| p.0));
                        for p in done {
                            if let Ok(p) = p.build() {
                                window.paint_path(p, accent);
                            }
                        }
                    },
                )
                .flex_1()
                .h_full(),
            )
    }
}

impl Render for NetworkView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = self.render_root(cx);
        crate::ui::csd::frame(root, window, cx)
    }
}

impl NetworkView {
    fn render_root(&mut self, cx: &mut Context<Self>) -> impl IntoElement + gpui::Styled + use<> {
        let t = Theme::get(cx).clone();
        let span = self.span();
        let shown = summary(self.samples.iter().filter(|s| s.at.elapsed() <= span));
        let now = self.samples.back().and_then(|s| s.took);
        let outages = self.events.iter().filter(|e| !e.up).count();
        let (word, color) = match self.up {
            _ if !self.running => (tr("Paused"), t.text_muted),
            Some(true) => (tr("Connected"), t.success),
            Some(false) => (tr("Disconnected"), t.danger),
            None => (tr("Checking…"), t.text_muted),
        };
        let number = |label: &'static str, value: String| {
            div().flex_1().min_w(px(110.0)).p_3().rounded(px(t.radius)).bg(t.surface).child(div().text_xs().text_color(t.text_muted).child(label)).child(div().text_lg().font_weight(gpui::FontWeight::SEMIBOLD).child(value))
        };
        let ent = cx.entity();
        let server = {
            let ent = ent.clone();
            move |to: u8, cx: &mut App| ent.update(cx, |v, cx| v.set(|o| o.server = to, cx))
        };
        let every = {
            let ent = ent.clone();
            move |to: u64, cx: &mut App| ent.update(cx, |v, cx| v.set(|o| o.every = to, cx))
        };
        let minutes = move |to: u64, cx: &mut App| ent.update(cx, |v, cx| v.set(|o| o.minutes = to, cx));
        let mut log = div().id("net-log").size_full().flex().flex_col().p_1();
        for (i, e) in self.events.iter().enumerate() {
            log = log.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .when(i % 2 == 1, |d| d.bg(t.bg_alt))
                    .child(div().size(px(8.0)).rounded_full().bg(if e.up { t.success } else { t.danger }))
                    .child(div().w(px(160.0)).text_sm().text_color(t.text_muted).child(SharedString::from(e.time.clone())))
                    .child(div().text_sm().child(if e.up { tr("Connected") } else { tr("Disconnected") })),
            );
        }
        if self.events.is_empty() {
            log = log.child(div().p_2().child(muted(tr("Nothing yet"), &t)));
        }
        let have = !self.events.is_empty();
        let copy = cx.listener(|v: &mut Self, _: &ClickEvent, _, cx| {
            let text = v.events.iter().rev().map(line).collect::<Vec<_>>().join("\n");
            cx.background_spawn(async move { crate::trail::failed("cannot copy the text", captare_capture::clipboard::set_text(text)) }).detach();
        });
        let toggle = cx.listener(|v: &mut Self, _: &ClickEvent, _, cx| {
            if v.running {
                v.running = false;
                cx.notify();
            } else {
                v.start(cx);
            }
        });
        window_root(&t)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap_3()
                            .child(div().size(px(12.0)).rounded_full().bg(color))
                            .child(div().text_lg().font_weight(gpui::FontWeight::SEMIBOLD).child(word))
                            .child(div().flex_1())
                            .child(
                                icon_text_button("net-run", if self.running { "pause" } else { "play" }, if self.running { tr("Pause") } else { tr("Start") }, ButtonKind::Normal, &t)
                                    .on_click(toggle),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .flex_wrap()
                            .gap_2()
                            .child(number(tr("Now"), ms(now)))
                            .child(number(tr("Average"), ms(shown.and_then(|s| s.0))))
                            .child(number(tr("Available"), shown.map_or_else(|| "–".into(), |s| format!("{:.1} %", s.1))))
                            .child(number(tr("Disconnected"), outages.to_string())),
                    )
                    .child(self.graph(&t))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(segmented("net-span", &[(5, tr("5 Min")), (15, tr("15 Min")), (60, tr("1 Hour")), (360, tr("6 Hours")), (0, tr("All"))], &self.o.minutes, minutes, &t))
                            .child(segmented("net-every", &[(1, "1 s"), (2, "2 s"), (5, "5 s"), (10, "10 s"), (30, "30 s")], &self.o.every, every, &t))
                            .child(segmented("net-server", &[(0, tr("Automatic")), (1, "Cloudflare"), (2, "Google"), (3, "Quad9")], &self.o.server, server, &t)),
                    )
                    .child(muted(tr("Pings public name servers while this window is open. Automatic asks all three and takes the fastest answer"), &t).flex_none())
                    .child(div().flex_1().min_h(px(60.0)).rounded(px(t.radius)).border_1().border_color(t.border).child(crate::ui::scroll::scrolls("net-bar", log)))
                    .when(have, |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_none()
                                .gap_2()
                                .child(icon_text_button("net-copy", "copy", tr("Copy All"), ButtonKind::Normal, &t).on_click(copy))
                                .child(icon_text_button("net-open", "open", tr("Open Log File"), ButtonKind::Normal, &t).on_click(|_, _, cx| {
                                    cx.background_spawn(async { crate::trail::failed("cannot open the log", captare_capture::portal::open_path(&log_file())) }).detach();
                                }))
                                .child(icon_text_button("net-clear", "trash", tr("Clear Log"), ButtonKind::Normal, &t).on_click(cx.listener(|v, _, _, cx| v.clear(cx)))),
                        )
                    }),
            )
            .children(status_bar(&self.status, false, &t))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_reads_back() {
        let e = Event { time: "2026-01-02 03:04:05".into(), up: false };
        let back = parse(&line(&e)).unwrap();
        assert_eq!((back.time.as_str(), back.up), ("2026-01-02 03:04:05", false));
        assert!(parse("something else Connected").is_none() && parse("").is_none());
    }

    #[test]
    fn numbers_of_the_checks() {
        let at = Instant::now();
        let s = [Some(10.0), None, Some(30.0), Some(20.0)].map(|took| Sample { at, took });
        assert_eq!(summary(s.iter()), Some((Some(20.0), 75.0)));
        assert_eq!(summary(s[1..2].iter()), Some((None, 0.0)));
        assert_eq!(summary([].iter()), None);
        assert_eq!((scale(0.0), scale(51.0), scale(5000.0)), (10.0, 100.0, 2000.0));
    }

    #[test]
    fn the_slowest_answer_of_a_column_counts() {
        let c = columns(&[(0.0, Some(5.0)), (0.1, Some(9.0)), (9.9, None), (5.1, Some(1.0))], 10.0, 4);
        assert_eq!(c, [(None, true), (Some(1.0), false), (None, false), (Some(9.0), false)]);
    }
}
