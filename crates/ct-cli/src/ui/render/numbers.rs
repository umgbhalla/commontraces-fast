//! Numbers for a person: how long, how large, how many, how much.

/// 0.4s, 8.2s, 42s, 2m 04s, 1h 12m, 3d 04h.
#[must_use]
pub fn took(seconds: f64) -> String {
    if seconds < 9.95 {
        return format!("{:.1}s", seconds.max(0.0));
    }
    let s = seconds.round() as u64;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m {:02}s", s / 60, s % 60),
        3600..86400 => format!("{}h {:02}m", s / 3600, s / 60 % 60),
        _ => format!("{}d {:02}h", s / 86400, s / 3600 % 24),
    }
}

/// 820 B, 12 KB, 1.2 MB.
#[must_use]
pub fn size(bytes: u64) -> String {
    let units = ["KB", "MB", "GB"];
    let (mut n, mut unit) = (bytes as f64, "B");
    for u in units {
        // what would be written as 1000 is 1 of the next
        if n < 999.5 {
            break;
        }
        (n, unit) = (n / 1000.0, u);
    }
    if unit != "B" && n < 9.95 { format!("{n:.1} {unit}") } else { format!("{n:.0} {unit}") }
}

/// 950, 1.2k, 12k, 1.2M.
#[must_use]
pub fn tokens(n: u64) -> String {
    let short = |n: f64, unit| if n < 9.95 { format!("{n:.1}{unit}") } else { format!("{n:.0}{unit}") };
    match n {
        0..1000 => n.to_string(),
        1000..999_500 => short(n as f64 / 1e3, "k"),
        999_500..999_500_000 => short(n as f64 / 1e6, "M"),
        _ => short(n as f64 / 1e9, "B"),
    }
}

/// $1.23, and <$0.01 for less than a cent.
#[must_use]
pub fn money(dollars: f64) -> String {
    if dollars > 0.0 && dollars < 0.01 {
        return "<$0.01".into();
    }
    let cents = (dollars.max(0.0) * 100.0).round() as u64;
    format!("${}.{:02}", commas(cents / 100), cents % 100)
}

/// 1,234,567.
#[must_use]
pub fn commas(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "1 line", "1,234 lines".
#[must_use]
pub fn many(n: usize, one: &str) -> String {
    let s = if n == 1 { "" } else { "s" };
    format!("{} {one}{s}", commas(n as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn for_a_person() {
        let t = [0.0, 0.44, 8.2, 9.96, 59.7, 124.0, 4320.0, 100_000.0, f64::NAN].map(took);
        assert_eq!(t, ["0.0s", "0.4s", "8.2s", "10s", "1m 00s", "2m 04s", "1h 12m", "1d 03h", "0s"]);
        assert_eq!([820, 12_300, 999_700, 1_234_567].map(size), ["820 B", "12 KB", "1.0 MB", "1.2 MB"]);
        assert_eq!([950, 1234, 12_345, 999_600, 1_200_000].map(tokens), ["950", "1.2k", "12k", "1.0M", "1.2M"]);
        assert_eq!([0.0, 0.002, 1.234, 1234.5].map(money), ["$0.00", "<$0.01", "$1.23", "$1,234.50"]);
        assert_eq!((many(1, "line"), many(1234, "line")), ("1 line".into(), "1,234 lines".into()));
    }
}
