//! Times the row parsers on a session file: every row, then only the last screens of it.

use std::time::Instant;

use ct_core::view::Format;

fn main() -> std::io::Result<()> {
    let path = std::env::args().nth(1).unwrap_or_default();
    let text = std::fs::read(path)?;
    let lines: Vec<&[u8]> = text.split(|b| *b == b'\n').filter(|l| !l.is_empty()).collect();
    let Some(format) = lines.iter().take(50).filter_map(|l| Format::of_line(l)).min() else { return Ok(()) };
    let mb = text.len() as f64 / 1e6;
    for (what, rows, most) in [
        ("every row, whole text", &lines[..], usize::MAX >> 1),
        ("every row, 4 KB of each text", &lines[..], 4096),
        ("the last 100 rows, 4 KB", &lines[lines.len().saturating_sub(100)..], 4096),
    ] {
        let t = Instant::now();
        let events: usize = rows.iter().map(|r| format.events(r, "", most).len()).sum();
        println!("{format:?}, {mb:.0} MB, {what}: {events} events from {} rows in {:?}", rows.len(), t.elapsed());
    }
    Ok(())
}
