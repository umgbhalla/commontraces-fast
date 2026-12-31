//! Real steps of this machine as the reader draws them, to look at. Nothing is written.
//!
//! look KIND [WIDTH] [HOW MANY] [open]   some steps of a kind: ran, edited, web, asked, ...
//! look all [WIDTH]                      draw everything in a sample of the sessions, and count what goes wrong

use std::collections::BTreeMap;
use std::time::Instant;

use ct_cli::env::Env;
use ct_cli::ui::render::{Look, step};
use ct_trace::{Part, Step};

fn kind(s: &Step) -> String {
    let all = format!("{:?}", s.what);
    all.split([' ', '{']).next().unwrap_or_default().to_lowercase()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let wanted = args.first().map_or("all", String::as_str);
    let width: usize = args.get(1).and_then(|w| w.parse().ok()).unwrap_or(100);
    let many: usize = args.get(2).and_then(|w| w.parse().ok()).unwrap_or(8);
    let open = args.iter().any(|a| a == "open");
    let env = Env::from_system();
    let homes = ct_cli::ui::homes(&env);
    let mut all = ct_trace::claude::list(&homes).sessions;
    all.extend(ct_trace::codex::list(&homes).sessions);
    let every = (all.len() / 700).max(1);
    let mut sums: BTreeMap<String, (usize, f64, f64, usize, usize)> = BTreeMap::new();
    let mut shown = 0;
    for info in all.iter().step_by(every) {
        let Ok(mut trace) = ct_trace::open(&homes, info) else { continue };
        let mut steps = vec![];
        let _ = trace.read(&mut |part| {
            if let Part::All { steps: s, .. } = part {
                steps = s;
            }
            true
        });
        let mut here = 0;
        for s in &steps {
            let k = kind(s);
            let look = |open| Look { width, open, folder: &info.folder, home: &env.home, now: 0.0 };
            if wanted == "all" {
                for open in [false, true] {
                    let began = Instant::now();
                    let drawn = std::panic::catch_unwind(|| step(s, &look(open)));
                    let ms = began.elapsed().as_secs_f64() * 1000.0;
                    let sum = sums.entry(k.clone()).or_default();
                    sum.0 += 1;
                    sum.1 += ms;
                    sum.2 = sum.2.max(ms);
                    match drawn {
                        Ok(lines) => sum.3 += lines.into_iter().filter(|l| l.text.clone().width() > width).count(),
                        Err(_) => sum.4 += 1,
                    }
                }
            } else if k == wanted && here < 2 {
                here += 1;
                shown += 1;
                step(s, &look(open)).iter().take(60).for_each(|l| println!("{}", l.text.as_str().trim_end()));
                println!();
                if shown == many {
                    return;
                }
            }
        }
    }
    for (k, (n, ms, most, wide, bugs)) in sums {
        println!(
            "{k:>12} {n:>8}  {:>7.3} ms each  {most:>7.1} ms at most  {wide} too wide  {bugs} bugs",
            ms / n as f64
        );
    }
}
