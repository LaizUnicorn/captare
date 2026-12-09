//! Two clicks on the same file: quick enough to be a double click (the system's double-click
//! time) opens it in its default program; a slower second click shows or hides the side panel.

use std::time::{Duration, Instant};

/// The longest wait between the two clicks of a slow double click.
const SLOW: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Click {
    Single,
    /// Quick enough for the system to call it a double click.
    Double,
    /// A second plain click on the same item, slower than a double click.
    Slow,
}

/// The last plain click, to tell a slow double click.
#[derive(Debug, Default)]
pub struct Clicks {
    last: Option<(i64, Instant)>,
}

impl Clicks {
    /// What a click on item `id` is: `count` as the system counted it, `plain`: without
    /// Ctrl, Shift or the like.
    pub fn classify(&mut self, id: i64, count: usize, plain: bool, now: Instant) -> Click {
        if count == 2 {
            self.last = None;
            log::debug!("double click on item {id}: open it in its program");
            return Click::Double;
        }
        let slow = count == 1 && plain && self.last.is_some_and(|(i, at)| i == id && now.saturating_duration_since(at) <= SLOW);
        self.last = (count == 1 && plain && !slow).then_some((id, now));
        if slow {
            log::debug!("slow second click on item {id}: show or hide the side panel");
            Click::Slow
        } else {
            Click::Single
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_opens_slower_toggles() {
        let t = Instant::now();
        let ms = |n| t + Duration::from_millis(n);
        let mut c = Clicks::default();
        // A double click: the first click selects, the second opens.
        assert_eq!((c.classify(1, 1, true, t), c.classify(1, 2, true, ms(200))), (Click::Single, Click::Double));
        // Slower: the panel; a third click starts over.
        assert_eq!((c.classify(1, 1, true, ms(3000)), c.classify(1, 1, true, ms(3700)), c.classify(1, 1, true, ms(4000))), (Click::Single, Click::Slow, Click::Single));
        // Another item, too long a wait, Ctrl, or a triple click: no.
        assert_eq!((c.classify(2, 1, true, ms(6000)), c.classify(3, 1, true, ms(6300))), (Click::Single, Click::Single));
        assert_eq!(c.classify(3, 1, true, ms(9000)), Click::Single);
        assert_eq!((c.classify(4, 1, false, ms(12000)), c.classify(4, 1, false, ms(12500))), (Click::Single, Click::Single));
        assert_eq!(c.classify(4, 3, true, ms(12600)), Click::Single);
    }
}
