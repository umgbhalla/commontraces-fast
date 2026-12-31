//! Small helpers for records whose fields may be missing or of another type than expected.

use std::hash::{DefaultHasher, Hash, Hasher};

use serde_json::Value;

/// A text field, or "".
pub fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// The first of these fields that is a text and not empty.
pub fn any<'a>(v: &'a Value, keys: &[&str]) -> &'a str {
    keys.iter().map(|k| s(v, k)).find(|t| !t.is_empty()).unwrap_or("")
}

/// A number, also when it was written as a text.
pub fn n(v: &Value, key: &str) -> Option<u64> {
    let v = v.get(key)?;
    v.as_u64()
        .or_else(|| v.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64))
        .or_else(|| v.as_str()?.trim().parse().ok())
}

pub fn yes(v: &Value, key: &str) -> bool {
    v.get(key).is_some_and(|v| v == true || v == "true")
}

pub fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// A uuid as a number, so that many of them are cheap to keep.
pub fn key(id: &str) -> u64 {
    let mut h = DefaultHasher::new();
    id.hash(&mut h);
    h.finish()
}

/// 2026-01-02T03:04:05.678Z in Unix seconds.
pub fn time(t: &str) -> Option<f64> {
    let num = |a: usize, b: usize| t.get(a..b)?.parse::<i64>().ok();
    let (y, m, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let secs = num(11, 13)? * 3600 + num(14, 16)? * 60 + num(17, 19)?;
    let rest: f64 = t.get(19..)?.trim_end_matches('Z').parse().unwrap_or(0.0);
    // days since 1970, with the year starting in March
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let of_era = y - era * 400;
    let of_year = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468;
    Some((days * 86_400 + secs) as f64 + rest)
}

/// What is between <tag> and </tag>, the first time.
pub fn tagged<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let from = text.find(&open)? + open.len();
    let end = text[from..].find(&format!("</{tag}>")).map_or(text.len(), |n| from + n);
    Some(text[from..end].trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_tags() {
        assert_eq!(time("1970-01-02T00:00:01.500Z"), Some(86_401.5));
        assert_eq!(time("2024-02-29T12:00:00Z"), Some(1_709_208_000.0));
        assert_eq!(time("yesterday"), None);
        assert_eq!(tagged("a <x>\n b </x>", "x"), Some("b"));
        assert_eq!(tagged("a <x>b", "y"), None);
    }
}
