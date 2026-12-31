//! A step as lines for the screen.

use ct_trace::Step;

use crate::viewer::text::{Style, Text};

/// How a step is to be drawn.
#[derive(Clone, Copy, Debug)]
pub struct Look<'a> {
    /// How many columns there are.
    pub width: usize,
    /// Opened: all that is known of it is shown. Closed, a step is as short as it can be and still say what happened.
    pub open: bool,
    /// The folder the session ran in. Paths inside it are shown from there.
    pub folder: &'a str,
    pub home: &'a str,
    /// Which steps of the session are written with a time beside them is for the caller to say.
    pub now: f64,
}

/// One line. It never has more columns than were asked for.
#[derive(Clone, Debug, Default)]
pub struct Line {
    pub text: Text,
}

/// How long something took: 8.2s, 2m 04s, 1h 12m.
#[must_use]
pub fn took(seconds: f64) -> String {
    let s = seconds.max(0.0);
    if s < 1.0 {
        format!("{:.0}ms", s * 1000.0)
    } else if s < 60.0 {
        format!("{s:.1}s")
    } else if s < 3600.0 {
        format!("{}m {:02}s", s as u64 / 60, s as u64 % 60)
    } else if s < 86400.0 {
        format!("{}h {:02}m", s as u64 / 3600, s as u64 / 60 % 60)
    } else {
        format!("{}d {}h", s as u64 / 86400, s as u64 / 3600 % 24)
    }
}

/// 912, 12k, 1.2M
#[must_use]
pub fn count(n: u64) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..1_000_000 => format!("{}k", n / 1000),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

/// Never empty.
#[must_use]
pub fn step(step: &Step, look: &Look) -> Vec<Line> {
    vec![Line { text: Text::of(Style::PLAIN, &format!("{:?}", step.what)).cut(look.width) }]
}
