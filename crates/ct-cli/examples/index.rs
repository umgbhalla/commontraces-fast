//! Times the pass over a whole session, at each priority.

use std::fs::File;
use std::time::Instant;

use ct_core::view::Format;
use ct_sys::{Matters, matters};

fn main() -> std::io::Result<()> {
    let path = std::env::args().nth(1).unwrap_or_default();
    let file = File::open(path)?;
    let size = file.metadata()?.len();
    for how in [Matters::Now, Matters::Later, Matters::Now, Matters::Later] {
        matters(how);
        for _ in 0..3 {
            let t = Instant::now();
            let rows =
                ct_cli::viewer::index::build(&file, Format::ClaudeCode, 0, size, &|| false).map(|i| i.starts.len());
            println!("{how:?}: {rows:?} rows of {size} bytes in {:?}", t.elapsed());
        }
    }
    Ok(())
}
