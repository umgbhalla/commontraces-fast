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

/// Never empty.
#[must_use]
pub fn step(step: &Step, look: &Look) -> Vec<Line> {
    vec![Line { text: Text::of(Style::PLAIN, &format!("{:?}", step.what)).cut(look.width) }]
}
