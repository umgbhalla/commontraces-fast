//! Texts that may be long, and the small things both harnesses need.

/// The most of a text that is kept, half of it from each end. All of it is read again when somebody asks.
pub const KEPT: usize = 16 * 1024;

/// A text, with its middle left out when it is long.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Body {
    pub head: String,
    /// What comes after the part that was left out. "" when nothing was.
    pub tail: String,
    /// How many bytes and lines were left out between the two.
    pub cut: usize,
    pub cut_lines: usize,
}

impl Body {
    /// Keep at most this many bytes. A line is cut only where it is very long itself.
    #[must_use]
    pub fn new(text: &str, most: usize) -> Body {
        if text.len() <= most {
            return Body { head: text.into(), ..Body::default() };
        }
        let half = most / 2;
        let near = |at: usize| (0..=at).rev().find(|i| text.is_char_boundary(*i)).unwrap_or(0);
        let mut a = near(half);
        if let Some(n) = text[..a].rfind('\n').filter(|n| *n >= half / 2) {
            a = n + 1;
        }
        let mut b = near(text.len() - half);
        if let Some(n) = text[b..].find('\n').filter(|n| *n <= half / 2) {
            b += n + 1;
        }
        let middle = &text[a..b];
        let cut_lines = memchr::memchr_iter(b'\n', middle.as_bytes()).count();
        Body { head: text[..a].into(), tail: text[b..].into(), cut: middle.len(), cut_lines }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.head.is_empty() && self.tail.is_empty()
    }

    /// How long the whole text is, in bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.head.len() + self.cut + self.tail.len()
    }
}

impl From<&str> for Body {
    fn from(text: &str) -> Body {
        Body::new(text, KEPT)
    }
}

/// All of it on one line, with every run of spaces as one, and at most this many characters.
#[must_use]
pub fn one_line(text: &str, most: usize) -> String {
    let mut out = String::new();
    let mut n = 0;
    for word in text.split_whitespace() {
        for c in (!out.is_empty()).then_some(' ').into_iter().chain(word.chars()) {
            if n == most {
                return out;
            }
            out.push(c);
            n += 1;
        }
    }
    out
}

/// Whether a text has these words in it, in upper or lower case. The words are in lower case.
#[must_use]
pub fn has(text: &str, words: &str) -> bool {
    let (t, w) = (text.as_bytes(), words.as_bytes());
    let Some(first) = w.first() else { return true };
    if !words.is_ascii() {
        return text.to_lowercase().contains(words);
    }
    let (low, up) = (first.to_ascii_lowercase(), first.to_ascii_uppercase());
    memchr::memchr2_iter(low, up, t).any(|i| t.get(i..i + w.len()).is_some_and(|p| p.eq_ignore_ascii_case(w)))
}

/// The hunks of a unified diff. What comes before the first @@ is left out.
#[must_use]
pub fn hunks(diff: &str) -> Vec<crate::Hunk> {
    let mut out: Vec<crate::Hunk> = vec![];
    for line in diff.lines() {
        if let Some(at) = line.strip_prefix("@@") {
            let start = |sign: char| {
                let n = at.split([' ', ',']).find_map(|w| w.strip_prefix(sign))?;
                n.parse().ok()
            };
            out.push(crate::Hunk { old: start('-'), new: start('+'), lines: vec![] });
        } else if let Some(h) = out.last_mut() {
            let mut c = line.chars();
            match c.next() {
                Some(sign @ (' ' | '-' | '+')) => h.lines.push((sign, c.as_str().into())),
                None => h.lines.push((' ', String::new())),
                // "\ No newline at end of file"
                Some(_) => {}
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_text_keeps_its_ends_and_whole_lines() {
        let text: String = (0..1000).map(|i| format!("line {i} é\n")).collect();
        let b = Body::new(&text, 200);
        assert!(b.head.ends_with('\n') && b.tail.starts_with("line ") && b.tail.ends_with("line 999 é\n"));
        assert_eq!(b.len(), text.len());
        assert_eq!(b.head.lines().count() + b.cut_lines + b.tail.lines().count(), 1000);
        assert_eq!(Body::new(&"é".repeat(500), 101).len(), 1000);
        assert_eq!(one_line("  a\n b  c", 4), "a b ");
    }

    #[test]
    fn words_in_a_text() {
        assert!(has("Run the GATE", "the gate") && !has("the gat", "gate") && has("", "") && has("ÉTÉ", "é"));
    }

    #[test]
    fn a_diff_in_hunks() {
        let h = hunks(
            "--- a\n+++ b\n@@ -3,2 +4,3 @@ fn x\n a\n-b\n+c\n+\n@@ -9 +11 @@\n-z\n\\ No newline at end of file\n",
        );
        assert_eq!((h.len(), h[0].old, h[0].new, h[1].old, h[1].new), (2, Some(3), Some(4), Some(9), Some(11)));
        assert_eq!(h[0].lines, [(' ', "a".into()), ('-', "b".into()), ('+', "c".into()), ('+', String::new())]);
        assert_eq!(h[1].lines.len(), 1);
    }
}
