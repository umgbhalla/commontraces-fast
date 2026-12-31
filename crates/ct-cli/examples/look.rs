//! Real steps of this machine as the reader draws them, to look at. Nothing is written.
//!
//! look KIND [WIDTH] [HOW MANY] [open]   some steps of a kind: ran, edited, web, asked, ...
//! look speed                            how long the largest sessions take to open, and a key to be answered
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
    if wanted == "speed" {
        return speed(&homes, all);
    }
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

/// The largest sessions of each harness, as the screen's thread sees them.
fn speed(homes: &ct_trace::Homes, all: Vec<ct_trace::SessionInfo>) {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use ct_cli::ui::app::App;
    use ct_cli::ui::load::Msg;
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
    let key = |c| Msg::Input(Event::Key(KeyEvent::new(c, KeyModifiers::NONE)));
    {
        let mut app = App::new(
            homes.clone(),
            std::sync::mpsc::channel().0,
            "",
            std::sync::mpsc::channel().0,
            (120, 40),
            true.into(),
        );
        let took = Instant::now();
        app.handle(Msg::Listed(
            ct_trace::Harness::Codex,
            ct_trace::Listed { sessions: all.clone(), trouble: vec![] },
            true,
        ));
        let _ = app.frame(0.0);
        print!("the list: taken in {:.1} ms", ms(took));
        for (c, name) in [('j', "down"), ('a', "all"), ('/', "filter"), ('m', "a letter"), ('a', "another")] {
            let took = Instant::now();
            app.handle(key(KeyCode::Char(c)));
            let _ = app.frame(0.0);
            print!(", {name} {:.1} ms", ms(took));
        }
        println!();
    }
    for harness in [ct_trace::Harness::Claude, ct_trace::Harness::Codex] {
        let mut some: Vec<_> = all.iter().filter(|s| s.harness == Some(harness)).cloned().collect();
        some.sort_by_key(|s| std::cmp::Reverse(s.bytes));
        for info in some.into_iter().take(4) {
            let (to, from) = std::sync::mpsc::channel();
            let mut app = App::new(homes.clone(), std::sync::mpsc::channel().0, "", to, (120, 40), true.into());
            let mb = info.bytes >> 20;
            let sessions = vec![ct_trace::SessionInfo { parent: None, agent: None, ..info }];
            app.handle(Msg::Listed(harness, ct_trace::Listed { sessions, trouble: vec![] }, true));
            let _ = app.frame(0.0);
            let began = Instant::now();
            app.handle(key(KeyCode::Enter));
            let (mut first, mut handled) = (None, 0.0f64);
            while !app.is_whole() && began.elapsed().as_secs() < 20 {
                if let Ok(m) = from.recv_timeout(std::time::Duration::from_secs(1)) {
                    let took = Instant::now();
                    app.handle(m);
                    let _ = app.frame(0.0);
                    handled = handled.max(ms(took));
                    first = first.or_else(|| app.open_page().filter(|p| p.at().1 > 0).map(|_| ms(began)));
                }
            }
            let whole = ms(began);
            let keys = "Gkkkkbbbbb]]]]]eeeeefffffaaaggjjjjjj    [[1230470oojjG";
            let mut each: Vec<(f64, char)> = vec![];
            for c in keys.chars().chain(std::iter::repeat_n('n', 3)) {
                let took = Instant::now();
                app.handle(key(KeyCode::Char(c)));
                let _ = app.frame(0.0);
                each.push((ms(took), c));
            }
            each.sort_by(|a, b| a.0.total_cmp(&b.0));
            let took = Instant::now();
            for c in [KeyCode::Char('/'), KeyCode::Char('z'), KeyCode::Char('q'), KeyCode::Char('x'), KeyCode::Enter] {
                app.handle(key(c));
            }
            let find = ms(took);
            let most = each.last().map_or((0.0, ' '), |e| *e);
            println!(
                "{:>7} {mb:>5} MB  {:>6} steps  first {:>6.1} ms  whole {whole:>7.1} ms  taken in {handled:>5.1} ms  \
                 key {:.2} ms, most {:.1} ms ({})  search {find:.1} ms",
                harness.name(),
                app.open_page().map_or(0, |p| p.steps.len()),
                first.unwrap_or(0.0),
                each[each.len() / 2].0,
                most.0,
                most.1
            );
        }
    }
}
