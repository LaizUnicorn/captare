//! The statistics as a picture to share, and what their year calendar shows.

use super::*;
use captare_image::Rgba;
use captare_image::sheet::Sheet;
use chrono::NaiveDate;

type Week = [Option<(NaiveDate, u64)>; 7];

/// Monday to Sunday of the week of `day`.
pub(super) fn weekdays(day: NaiveDate) -> [NaiveDate; 7] {
    let monday = day - chrono::Duration::days(day.weekday().num_days_from_monday().into());
    std::array::from_fn(|i| monday + chrono::Duration::days(i as i64))
}

/// 53 weeks up to the one of `today`, from Monday; the days to come are left out.
pub(super) fn weeks(by_day: &[(NaiveDate, u64)], today: NaiveDate) -> Vec<Week> {
    let first = weekdays(today)[0] - chrono::Duration::weeks(52);
    let from = by_day.partition_point(|(d, _)| *d < first);
    let counts: HashMap<NaiveDate, u64> = by_day[from..].iter().copied().collect();
    (0..53).map(|w| weekdays(first + chrono::Duration::weeks(w)).map(|d| (d <= today).then(|| (d, counts.get(&d).copied().unwrap_or(0))))).collect()
}

pub(super) fn most(weeks: &[Week]) -> u64 {
    weeks.iter().flatten().flatten().map(|(_, n)| *n).max().unwrap_or(0)
}

/// How strongly a day with `n` entries is colored: a day with few still shows beside one
/// with hundreds.
pub(super) fn strength(n: u64, most: u64) -> f32 {
    0.25 + 0.75 * (n as f32 / most.max(1) as f32).min(1.0).sqrt()
}

fn color(c: gpui::Rgba) -> Rgba {
    Rgba([c.red, c.green, c.blue, c.alpha].map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8))
}

/// Numbers and charts, in the colors of the theme. Names of programs, windows, files and
/// hosts are left out: a shared picture tells nobody what was captured.
fn draw(st: &HistoryStats, t: &Theme, today: NaiveDate) -> Option<captare_image::RgbaImage> {
    const W: f32 = 1200.0;
    const PAD: f32 = 40.0;
    let (text, muted, accent) = (color(t.text), color(t.text_muted), color(t.accent));
    let mut s = Sheet::new(W as u32, 780, color(t.bg))?;
    s.text(tr("Capture Statistics"), PAD, 28.0, 30.0, text, true);
    s.text(&format!("Captare · {}", today.format("%Y-%m-%d")), PAD, 70.0, 16.0, muted, false);
    let (streak, longest) = st.streaks(today);
    let numbers = [(st.total.to_string(), tr("Entries")), (human_size(st.total_size), tr("Total Size")), (streak.to_string(), tr("Days in a Row")), (longest.to_string(), tr("Most Days in a Row"))];
    for (i, (n, label)) in numbers.into_iter().enumerate() {
        let x = PAD + i as f32 * 280.0;
        s.text(&n, x, 112.0, 34.0, accent, true);
        s.text(label, x, 158.0, 16.0, muted, false);
    }
    let card = |s: &mut Sheet, x: f32, y: f32, w: f32, h: f32, title: &str| {
        s.fill(x, y, w, h, 10.0, color(t.bg_alt));
        s.text(title, x + 16.0, y + 12.0, 17.0, text, true);
    };
    // The year.
    card(&mut s, PAD, 205.0, W - 2.0 * PAD, 215.0, tr("Last 12 Months"));
    let weeks = weeks(&st.by_day, today);
    let (most, step) = (most(&weeks), (W - 2.0 * PAD - 32.0) / 53.0);
    for (w, day, (_, n)) in weeks.iter().enumerate().flat_map(|(w, week)| week.iter().enumerate().filter_map(move |(i, d)| d.map(|d| (w, i, d)))) {
        let c = if n > 0 { with_alpha(t.accent, strength(n, most)) } else { with_alpha(t.border, 0.4) };
        s.fill(PAD + 16.0 + w as f32 * step, 250.0 + day as f32 * 22.0, step - 3.0, 19.0, 3.0, color(c));
    }
    let columns = |s: &mut Sheet, x: f32, w: f32, bars: &[u64], labels: Vec<(usize, String)>| {
        let max = bars.iter().copied().max().unwrap_or(0).max(1) as f32;
        let step = (w - 32.0) / bars.len() as f32;
        for (i, n) in bars.iter().enumerate() {
            let h = (*n as f32 / max * 220.0).max(2.0);
            s.fill(x + 16.0 + i as f32 * step, 705.0 - h, step - 3.0, h, 3.0, if *n > 0 { accent } else { color(t.border) });
        }
        for (i, l) in labels {
            s.text(&l, x + 16.0 + i as f32 * step, 712.0, 14.0, muted, false);
        }
    };
    let half = (W - 2.0 * PAD - 20.0) / 2.0;
    card(&mut s, PAD, 440.0, half, 300.0, tr("By Hour"));
    columns(&mut s, PAD, half, &st.by_hour, [0, 6, 12, 18].map(|h| (h, format!("{h:02}:00"))).into());
    let right = PAD + half + 20.0;
    card(&mut s, right, 440.0, half, 300.0, tr("By Weekday"));
    columns(&mut s, right, half, &st.by_weekday, weekdays(today).iter().enumerate().map(|(i, d)| (i, d.format("%a").to_string())).collect());
    Some(s.finish())
}

impl HistoryWindow {
    /// Open the statistics as a picture in the editor, to copy, save or upload from there.
    pub(super) fn stats_picture(&mut self, cx: &mut Context<Self>) {
        let Some(Ok(st)) = self.stats.clone() else { return };
        let t = Theme::get(cx).clone();
        cx.spawn(async move |_, cx| {
            if let Some(img) = cx.background_spawn(async move { draw(&st, &t, Local::now().date_naive()) }).await {
                cx.update(|cx| drop(crate::ui::editor::open(img, crate::ui::editor::EditorMode::Untitled, cx)));
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_year_ends_today_and_starts_on_a_monday() {
        let day = |m, d| NaiveDate::from_ymd_opt(2026, m, d).unwrap();
        let today = day(12, 23);
        let w = weeks(&[(day(1, 1), 4), (day(12, 23), 9)], today);
        assert_eq!((w.len(), w[52][2], w[52][3]), (53, Some((today, 9)), None));
        assert_eq!(w[0][0].unwrap().0.weekday(), chrono::Weekday::Mon);
        assert_eq!((most(&w), most(&weeks(&[], today))), (9, 0));
        assert!(strength(1, 400) > 0.25 && strength(400, 400) == 1.0);
    }

    #[test]
    fn the_picture_is_drawn_with_and_without_entries() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 23).unwrap();
        let t = Theme::dark_default();
        let empty = draw(&HistoryStats::default(), &t, today).unwrap();
        let st = HistoryStats { total: 5, by_day: vec![(today, 5)], by_hour: std::array::from_fn(|h| h as u64), by_weekday: [1; 7], ..Default::default() };
        let full = draw(&st, &t, today).unwrap();
        assert_eq!(empty.dimensions(), (1200, 780));
        assert!(empty != full);
    }
}
