//! ct-probe: replays cases from standard input, as conformance/ops.py writes them.

use std::io::Read as _;

fn main() {
    let mut cases = String::new();
    if let Err(e) = std::io::stdin().read_to_string(&mut cases) {
        eprintln!("{e}");
        std::process::exit(2);
    }
    let (n, wrong) = ct_conformance::replay(&cases);
    for w in wrong.iter().take(8) {
        println!("{w}\n");
    }
    println!("{n} cases, {} differ", wrong.len());
    std::process::exit(i32::from(!wrong.is_empty()));
}
