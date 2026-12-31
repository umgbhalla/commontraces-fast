//! Times discovery, and reading every session's folder, in the home folder that HOME names.

use std::time::Instant;

use ct_cli::env::Env;
use ct_cli::sources::{discover, session_folder};

fn main() {
    let env = Env::from_system();
    for _ in 0..5 {
        let t = Instant::now();
        let found = discover(&env, false, true);
        let took = t.elapsed();
        let t = Instant::now();
        let with_folder = found.sessions.iter().filter(|s| session_folder(&s.path).is_some()).count();
        let (n, skipped) = (found.sessions.len(), found.skipped.len());
        println!("{n} sessions in {took:?}, {skipped} skipped; {with_folder} folders in {:?}", t.elapsed());
    }
}
