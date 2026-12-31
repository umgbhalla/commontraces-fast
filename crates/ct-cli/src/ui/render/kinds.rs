//! Each kind of step.

use ct_trace::text::one_line;
use ct_trace::{Body, ChangeKind, FileChange, Link, Picture, Question, Status, Step, What, Who};

use super::code::{colours, paint};
use super::numbers::{commas, many, size};
use super::page::{MUST, Page, Right, WHAT, WIDE, came_to, columns, missing, right, start};
use super::{Line, Look, diff, json, markdown, output};
use crate::viewer::text::{Style, Text, lines};

/// What is shown of a closed step.
const PROMPT: usize = 20;
const MESSAGE: usize = 10;
const DIFF: usize = 12;
const FILES: usize = 12;
const PLAN: usize = 8;
/// The most rows that are made of one text.
const ROWS: usize = 3000;

const QUIET: Style = Style::DIM;
const DID: Style = Style::BLUE;
const CHANGED: Style = Style::CODE;
const OTHERS: Style = Style::PURPLE;

pub fn draw(step: &Step, look: &Look) -> Vec<Line> {
    let mut page = Page::new(look);
    let p = &mut page;
    match &step.what {
        What::Said { who, text, pictures } => said(p, step, *who, text, pictures),
        What::Thought { text } if text.is_empty() => {
            words(p, step, "thought", "", &"(the harness kept it to itself)".into());
        }
        What::Thought { text } => words(p, step, "thought", "", text),
        What::Ran { .. } => ran(p, step),
        What::Edited { files, said } => edited(p, step, files, said),
        What::Read { .. } => read(p, step),
        What::Searched { query, place, found, text } => searched(p, step, query, place, *found, text),
        What::Web { query, results, text } => web(p, step, query, results, text),
        What::Asked { questions } => asked(p, step, questions),
        What::Agent { .. } => agent(p, step),
        What::Workflow { name, run, script, result, agents } => workflow(p, step, (name, run), script, result, *agents),
        What::Heading { text, more } => {
            let mut t = Text::of(Style::BOLD, text);
            t.add(QUIET, "  ").add(QUIET, more);
            p.wrapped(2, t);
        }
        What::Plan { items, text } => plan(p, step, items, text),
        What::Tool { .. } => tool(p, step),
        What::Context { kind, text } => words(p, step, "context", kind, text),
        What::Compacted { text } => words(p, step, "compacted", "what came before was summed up", text),
        What::Note { kind, text } => words(p, step, if kind.is_empty() { "" } else { "note" }, kind, text),
        What::Bookkeeping { kind } => words(p, step, "internal", kind, &Body::default()),
        What::Unknown { kind, text } => words(p, step, "unknown", kind, text),
    }
    page.finish()
}

fn first_line(b: &Body) -> String {
    // the marks of markdown are only in the way on one line
    one_line(&b.head, 400).replace("**", "").replace('`', "").replace(" ## ", " ").replace(" ### ", " ")
}

/// A body as markdown, under the first line.
fn prose(p: &mut Page, indent: usize, style: Style, b: &Body) {
    for (part, last) in [(&b.head, false), (&b.tail, true)] {
        if last {
            p.gap(indent, b);
        }
        let (rows, left) = markdown::draw(p.look, part, p.width - indent, ROWS);
        for l in rows {
            let mut t = Text::of(Style::PLAIN, &" ".repeat(indent));
            t.append(&l.text);
            t.restyle(style);
            p.push(Line { text: t, ..l });
        }
        p.leave(left);
    }
}

/// Whatever it is: JSON laid out, markdown, or the lines as they are.
fn anything(p: &mut Page, indent: usize, style: Style, b: &Body) {
    if let Some(v) = json::parse(b) {
        json::lay(p, indent, &v);
    } else if b.head.lines().take(200).any(is_markdown) {
        prose(p, indent, style, b);
    } else {
        output::all(p, indent, style, b);
    }
}

fn is_markdown(line: &str) -> bool {
    let l = line.trim_start();
    let heading = l.trim_start_matches('#');
    line.starts_with('#') && l.len() - heading.len() <= 4 && heading.starts_with(' ')
        || l.starts_with("```")
        || l.starts_with("|--")
        || l.starts_with("| --")
        || l.contains("**") && l.matches("**").count().is_multiple_of(2)
}

/// Code with its colours and, from a number on, its line numbers.
fn code(p: &mut Page, what: &str, b: &Body, from: Option<usize>) {
    let all: Vec<&str> = lines(b.head.strip_suffix('\n').unwrap_or(&b.head)).map(|l| l.0).collect();
    let tail: Vec<&str> = lines(b.tail.strip_suffix('\n').unwrap_or(&b.tail)).map(|l| l.0).collect();
    let last = from.unwrap_or(0).saturating_add(all.len() + b.cut_lines + tail.len());
    let digits = if from.is_some() { last.to_string().len().max(3) } else { 0 };
    let after = from.map(|n| n.saturating_add(b.head.matches('\n').count() + b.cut_lines));
    part(p, what, &all, from, digits);
    p.gap(WIDE, b);
    if !b.tail.is_empty() {
        part(p, what, &tail, after, digits);
    }
}

fn part(p: &mut Page, what: &str, all: &[&str], from: Option<usize>, digits: usize) {
    let ink = colours(what, all.iter().map(|l| (' ', *l)));
    let gutter = if from.is_some() { digits + 2 } else { 0 };
    for (i, l) in all.iter().enumerate() {
        if p.full() {
            return p.leave(all.len() - i);
        }
        let text = paint(l, ink.as_ref().and_then(|c| c.get(i)), Style::PLAIN, &[], Style::PLAIN);
        for (y, row) in text.split(p.width.saturating_sub(WIDE + gutter)).into_iter().enumerate() {
            let mut t = Text::of(Style::PLAIN, &" ".repeat(WIDE));
            match from.filter(|_| y == 0) {
                Some(n) => t.add(Style::DIM, &format!("{:>digits$}  ", n.saturating_add(i))),
                None => t.pad(Style::PLAIN, WIDE + gutter),
            };
            t.append(&row);
            p.push(Line { text: t, waits: ink.is_none() });
        }
    }
}

/// known is the file that the step already named.
fn pictures(p: &mut Page, all: &[Picture], known: &str) {
    for one in all {
        let mut t = Text::of(OTHERS, "picture");
        let place = match one.path.as_deref() {
            None => "in the record".into(),
            Some(s) if s == known => "".into(),
            Some(s) => p.short(s),
        };
        let bytes = one.bytes.map(size).unwrap_or_default();
        for s in [&*one.kind, &*bytes, &*place].into_iter().filter(|s| !s.is_empty()) {
            t.add(Style::DIM, "  ").add(Style::PLAIN, s);
        }
        p.wrapped(WHAT, t);
    }
}

/// What a step gave when it failed, closed: some lines in the colour of failure.
fn failure(p: &mut Page, step: &Step, b: &Body) {
    if step.status == Status::Failed && !b.is_empty() {
        p.first_words(WHAT, Style::BAD, b, 4);
    }
}

fn said(p: &mut Page, step: &Step, who: Who, text: &Body, shown: &[Picture]) {
    let look = p.look;
    let width = p.width - WHAT;
    let most = match who {
        _ if look.open => ROWS,
        Who::Person => PROMPT,
        Who::Agent => ROWS,
        Who::Other => MESSAGE,
    };
    // the person's words as they were typed: a log that was pasted isn't markdown
    let (mut rows, mut left) =
        if who == Who::Person { typed(&text.head, width, most) } else { markdown::draw(look, &text.head, width, most) };
    if rows.len() > most + 1 {
        left += rows.len() - most;
        rows.truncate(most);
    }
    let whole = left == 0;
    if whole && text.cut > 0 {
        rows.push(Text::of(Style::DIM, &missing(text)).into());
        let (more, after) = if !look.open && who != Who::Agent {
            (vec![], 0)
        } else if who == Who::Person {
            typed(&text.tail, width, most)
        } else {
            markdown::draw(look, &text.tail, width, most)
        };
        rows.extend(more);
        left = after;
    } else if !whole {
        left += text.cut_lines + text.tail.lines().count();
    }
    if left > 0 {
        rows.push(Text::of(Style::DIM, &format!("… {}", many(left, "more line"))).into());
    }
    if rows.is_empty() && (shown.is_empty() || !text.is_empty()) {
        rows.push(Text::of(Style::DIM, "(nothing)").into());
    }
    let (verb, bar, ink) = match who {
        Who::Person => ((Style::ACCENT.and(Style::BOLD), "you"), "▌ ", Style::ACCENT),
        Who::Agent => ((Style::DIM, "said"), "", Style::PLAIN),
        Who::Other => ((OTHERS, "message"), "▌ ", OTHERS),
    };
    let before = |first: bool| {
        if bar.is_empty() || matches!(step.status, Status::Failed | Status::Interrupted | Status::Running) && first {
            return start(step.status, step.aside, if first { verb } else { (Style::PLAIN, "") });
        }
        let mut t = Text::of(ink, bar);
        t.add(verb.0, if first { verb.1 } else { "" }).pad(Style::PLAIN, WHAT);
        t
    };
    if rows.is_empty() {
        p.push(before(true));
    }
    for (i, l) in rows.into_iter().enumerate() {
        let mut t = before(i == 0);
        t.append(&l.text);
        p.push(Line { text: t, ..l });
    }
    pictures(p, shown, "");
    if !matches!(step.status, Status::Unknown | Status::Done) {
        let how: Vec<Right> = came_to(step, look.now);
        p.head(step, (QUIET, ""), Text::new(), how);
    }
}

/// Lines as they are, wrapped: the rows, and how many lines were left when there were enough.
fn typed(s: &str, width: usize, most: usize) -> (Vec<Line>, usize) {
    let s = s.trim_end().trim_start_matches(['\n', '\r']);
    let all = s.split('\n').count();
    let mut out: Vec<Line> = vec![];
    for (i, line) in s.split('\n').enumerate() {
        // one line more is no longer than saying that there is one
        if out.len() >= most && (i + 1 < all || out.len() > most) {
            return (out, all - i);
        }
        for (piece, _) in lines(line).filter(|_| !s.is_empty()) {
            let rows = Text::of(Style::ACCENT, &output::clean(piece)).split(width.min(super::page::PROSE));
            out.extend(rows.into_iter().map(Line::from));
        }
    }
    (out, 0)
}

/// One dim line with the first words of it, and all of it when it is open.
fn words(p: &mut Page, step: &Step, verb: &str, kind: &str, text: &Body) {
    let unknown = matches!(step.what, What::Unknown { .. });
    let mut how = came_to(step, p.look.now);
    // a note that it was interrupted says so once
    if kind == "interrupted" {
        how.retain(|r| r.is_time());
    }
    let bad = step.status == Status::Failed;
    let ink = if bad { Style::BAD } else { QUIET };
    let mut what = Text::of(if unknown { CHANGED } else { ink }, kind);
    let said = first_line(text);
    if !said.is_empty() && said != kind && !(p.look.open && kind.len() > 1) {
        what.add(QUIET, if kind.is_empty() { "" } else { "  " }).add(ink, &said);
    }
    if p.look.open && kind.is_empty() && how.is_empty() {
        let before = start(step.status, step.aside, (QUIET, verb));
        return p.beside(before, |p| anything(p, WHAT, ink, text));
    }
    p.head(step, (if unknown { CHANGED } else { QUIET }, verb), what, how);
    if p.look.open {
        anything(p, WHAT, QUIET, text);
    }
}

/// A command without the step into the folder that the session is in anyway, and its first line that does something.
fn command_line<'a>(command: &'a str, folder: &str) -> (&'a str, usize, &'a str) {
    let mut s = command.trim();
    if let Some(rest) = s.strip_prefix("cd ").filter(|_| !folder.is_empty()) {
        let after = rest.trim_start_matches(['"', '\'']).strip_prefix(folder.trim_end_matches('/'));
        let after = after.map(|r| r.trim_start_matches(['"', '\'', '/', ' ', ';']));
        if let Some(cmd) = after.and_then(|r| r.strip_prefix("&&").or_else(|| r.strip_prefix('\n'))) {
            s = cmd.trim_start();
        }
    }
    let mut place = "";
    if let Some((to, cmd)) = s.strip_prefix("cd ").and_then(|r| r.split_once(" && ").or_else(|| r.split_once("; ")))
        && !to.contains(['\n', ';', '|', '&'])
        && !cmd.trim().is_empty()
    {
        (place, s) = (to.trim().trim_matches(['"', '\'']), cmd.trim_start());
    }
    let all = s.lines().filter(|l| !l.trim().is_empty()).count();
    let first = s.lines().find(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'));
    (first.or(s.lines().next()).unwrap_or(""), all.saturating_sub(1), place)
}

fn ran(p: &mut Page, step: &Step) {
    let What::Ran { command, folder, about, exit, output, errors, background } = &step.what else { return };
    let mut how = came_to(step, p.look.now);
    // what looks for something and finds nothing also ends with 1: that is no failure, unless the harness says so
    let nothing = *exit == Some(1) && output.is_empty() && errors.is_empty();
    let ends_badly = exit.is_some_and(|n| n != 0) && !nothing && step.status != Status::Interrupted;
    let failed = step.status == Status::Failed || ends_badly;
    if let Some(n) = exit.filter(|n| *n != 0) {
        how.retain(|r| !r.is("failed"));
        let ink = if failed { Style::BAD.and(Style::BOLD) } else { QUIET };
        how.insert(
            how.len().saturating_sub(usize::from(how.last().is_some_and(Right::is_time))),
            right(ink, format!("exit {n}"), MUST),
        );
    }
    if *background {
        how.insert(0, right(QUIET, "in the background", 4));
    }
    let as_failed = Step { status: Status::Failed, what: What::Bookkeeping { kind: String::new() }, ..step.clone() };
    let (first, more, place) = command_line(command, p.look.folder);
    let mut what = paint(first, shell(&[first]).0.as_ref().and_then(|c| c.first()), Style::PLAIN, &[], Style::PLAIN);
    let whole = more == 0 && first == command.trim() && what.width() + WHAT + 20 <= p.width;
    if more > 0 {
        what = what.cut(p.width.min(140).saturating_sub(WHAT + 34).max(20));
        what.add(QUIET, &format!("  +{}", many(more, "line")));
    }
    if !place.is_empty() {
        what.add(QUIET, &format!("  in {}", place.trim_end_matches('/').rsplit('/').next().unwrap_or(place)));
    }
    if !about.is_empty() && !p.look.open {
        what.add(QUIET, "  # ").add(QUIET, &one_line(about, 200));
    }
    p.head(if failed { &as_failed } else { step }, (DID, "ran"), what, how);
    if p.look.open {
        open_ran(p, (command, whole), (folder, about), output, errors);
    } else if failed {
        output::why(p, output, errors);
    } else {
        output::end_of(p, if output.is_empty() { errors } else { output });
    }
}

fn shell(all: &[&str]) -> (Option<super::code::Coloured>, bool) {
    let ink = colours("sh", all.iter().map(|l| (' ', *l)));
    let waits = ink.is_none();
    (ink, waits)
}

fn open_ran(p: &mut Page, (command, whole): (&str, bool), (folder, about): (&str, &str), output: &Body, errors: &Body) {
    if !about.is_empty() {
        p.prose(WHAT, Text::of(QUIET, about));
    }
    if !folder.is_empty() && p.short(folder) != "." {
        let s = format!("in {}", p.short(folder));
        p.note(WHAT, &s);
    }
    if !whole {
        let all: Vec<&str> = lines(command.trim_end()).map(|l| l.0).collect();
        let (ink, waits) = shell(&all);
        for (i, l) in all.iter().enumerate() {
            let text = paint(l, ink.as_ref().and_then(|c| c.get(i)), Style::PLAIN, &[], Style::PLAIN);
            for (y, row) in text.split(p.width - WIDE - 2).into_iter().enumerate() {
                let mut t = Text::of(QUIET, if i + y == 0 { "    $ " } else { "      " });
                t.append(&row);
                p.push(Line { text: t, waits });
            }
        }
        if !output.is_empty() || !errors.is_empty() {
            p.push(Text::new());
        }
    }
    output::all(p, WIDE, Style::PLAIN, output);
    if !errors.is_empty() {
        p.part("stderr", |p| output::all(p, WHAT, Style::BAD, errors));
    }
    if output.is_empty() && errors.is_empty() {
        p.note(WHAT, "(no output)");
    }
}

fn edited(p: &mut Page, step: &Step, files: &[FileChange], said: &Body) {
    if files.is_empty() {
        let what = Text::of(QUIET, "(no file is named)");
        p.head(step, (CHANGED, "edited"), what, came_to(step, p.look.now));
    }
    let shown = if p.look.open { files.len() } else { files.len().min(FILES) };
    let each = match files.len() {
        _ if p.look.open => None,
        0..2 => Some(DIFF),
        n @ 2..=4 => Some(DIFF / n),
        // so many files are a list
        _ => Some(0),
    };
    let has_lines =
        |f: &FileChange| each != Some(0) && !f.hunks.is_empty() && (each.is_none() || f.kind != ChangeKind::Deleted);
    for (i, f) in files[..shown].iter().enumerate() {
        if i > 0 && (has_lines(f) || has_lines(&files[i - 1])) {
            p.push(Text::new());
        }
        file_head(p, step, f, i == 0);
        if has_lines(f) || (f.cut && f.added + f.removed > 0) {
            diff::draw(p, f, each);
        }
    }
    if shown < files.len() {
        let rest = &files[shown..];
        let (a, r) = rest.iter().fold((0, 0), |n, f| (n.0 + f.added, n.1 + f.removed));
        let counts = if a + r > 0 { format!("  +{a} -{r}") } else { String::new() };
        p.note(WHAT, &format!("… {}{counts}", many(rest.len(), "more file")));
    }
    if p.look.open {
        output::all(p, WHAT, if step.status == Status::Failed { Style::BAD } else { QUIET }, said);
    } else {
        failure(p, step, said);
    }
}

fn file_head(p: &mut Page, step: &Step, f: &FileChange, first: bool) {
    let verb = match (f.kind, &f.moved) {
        (ChangeKind::Added, _) => "created",
        (ChangeKind::Deleted, _) => "deleted",
        (ChangeKind::Changed, Some(_)) => "moved",
        (ChangeKind::Changed, None) => "edited",
    };
    // how the step stands is said once, and so is how long it took
    let mut how = if first { came_to(step, p.look.now) } else { vec![] };
    let mut counts = Text::new();
    if f.added > 0 {
        counts.add(Style::GOOD, &format!("+{}", commas(f.added as u64)));
    }
    if f.removed > 0 {
        counts.add(Style::PLAIN, if f.added > 0 { " " } else { "" });
        counts.add(Style::BAD, &format!("-{}", commas(f.removed as u64)));
    }
    if !counts.is_empty() {
        how.push(counts.into());
    }
    let mut what = Text::of(Style::BOLD, &p.path(&f.path, &how));
    if let Some(to) = &f.moved {
        what.add(QUIET, " to ").add(Style::BOLD, &p.short(to));
    }
    p.head(step, (CHANGED, verb), what, how);
}

fn read(p: &mut Page, step: &Step) {
    let What::Read { paths, lines: part, text, pictures: shown } = &step.what else { return };
    let mut how = came_to(step, p.look.now);
    if let Some((from, n)) = part.filter(|l| l.1 > 0) {
        how.insert(0, right(QUIET, format!("lines {from}-{}", from.saturating_add(n - 1)), 5));
    } else if paths.len() < 2 && shown.is_empty() && !text.is_empty() && step.status != Status::Failed {
        let n = text.head.lines().count() + text.cut_lines + text.tail.lines().count();
        how.insert(0, right(QUIET, many(n, "line"), 3));
    }
    let first = paths.first().map_or("(no file is named)".into(), |f| p.path(f, &how));
    let mut what = Text::of(Style::PLAIN, &first);
    if paths.len() > 1 {
        what.add(QUIET, &format!(" and {} more", paths.len() - 1));
    }
    p.head(step, (QUIET, "read"), what, how);
    pictures(p, shown, paths.first().map_or("", String::as_str));
    if !p.look.open {
        return failure(p, step, text);
    }
    for f in paths.iter().skip(1) {
        let t = Text::of(Style::PLAIN, &p.short(f));
        p.row(WHAT, t);
    }
    if step.status == Status::Failed {
        return output::all(p, WHAT, Style::BAD, text);
    }
    if text.is_empty() {
        return;
    }
    match paths.as_slice() {
        [one] => match numbered(text) {
            Some((from, bare)) => code(p, one, &bare, Some(from)),
            None => code(p, one, text, Some(part.map_or(1, |l| l.0.max(1) as usize))),
        },
        _ => output::all(p, WIDE, Style::PLAIN, text),
    }
}

/// A text whose lines each have their number before them, without those: the first number and the bare text.
fn numbered(b: &Body) -> Option<(usize, Body)> {
    fn bare(l: &str) -> Option<(usize, &str)> {
        let (n, rest) = l.split_once(['→', '\t'])?;
        Some((n.trim_start().parse().ok()?, rest))
    }
    let (from, _) = bare(b.head.lines().next()?)?;
    let strip = |s: &str| -> String { s.split_inclusive('\n').map(|l| bare(l).map_or(l, |x| x.1)).collect() };
    let head = strip(&b.head);
    // every line must have one: else it is what the file says itself
    let all = b.head.lines().enumerate().all(|(i, l)| bare(l).is_some_and(|x| x.0 == from + i));
    all.then(|| (from, Body { head, tail: strip(&b.tail), ..b.clone() }))
}

fn searched(p: &mut Page, step: &Step, query: &str, place: &str, found: Option<u64>, text: &Body) {
    let mut how = came_to(step, p.look.now);
    if let Some(n) = found {
        how.insert(0, right(QUIET, if n == 0 { "nothing".into() } else { format!("{} found", commas(n)) }, 7));
    }
    let mut what = Text::of(Style::PLAIN, &one_line(query, 300));
    if !place.is_empty() && p.short(place) != "." {
        what.add(QUIET, if query.is_empty() { "" } else { "  in " }).add(QUIET, &p.short(place));
    }
    p.head(step, (QUIET, "searched"), what, how);
    if p.look.open {
        output::all(p, WIDE, if step.status == Status::Failed { Style::BAD } else { Style::PLAIN }, text);
    } else {
        failure(p, step, text);
    }
}

fn web(p: &mut Page, step: &Step, query: &str, results: &[Link], text: &Body) {
    let mut how = came_to(step, p.look.now);
    if !results.is_empty() {
        how.insert(0, right(QUIET, many(results.len(), "result"), 7));
    }
    p.head(step, (DID, "web"), Text::of(Style::PLAIN, &one_line(query, 300)), how);
    if !p.look.open {
        return failure(p, step, text);
    }
    for (i, l) in results.iter().enumerate() {
        if p.full() {
            return p.leave(results.len() - i);
        }
        let title = if l.title.is_empty() { &l.url } else { &l.title };
        p.prose(WHAT, Text::of(Style::BOLD, title));
        if !l.title.is_empty() && !l.url.is_empty() {
            p.wrapped(WHAT, Text::of(QUIET.and(Style::UNDER), &l.url));
        }
        if !l.text.is_empty() {
            p.prose(WHAT, Text::of(Style::PLAIN, &one_line(&l.text, 400)));
        }
        if i + 1 < results.len() || !text.is_empty() {
            p.push(Text::new());
        }
    }
    let ink = if step.status == Status::Failed { Style::BAD } else { Style::PLAIN };
    anything(p, WHAT, ink, text);
}

fn asked(p: &mut Page, step: &Step, questions: &[Question]) {
    if questions.is_empty() {
        p.head(
            step,
            (Style::ACCENT, "asked"),
            Text::of(QUIET, "(the question isn't known)"),
            came_to(step, p.look.now),
        );
    }
    for (i, q) in questions.iter().enumerate() {
        let mut how = if i == 0 { came_to(step, p.look.now) } else { vec![] };
        if q.answers.is_empty() && step.status != Status::Running {
            how.insert(0, right(QUIET, "no answer", 7));
        }
        let room = (p.width.min(super::page::PROSE + WHAT) - WHAT).saturating_sub(columns(&how)).max(12);
        if i > 0 {
            p.push(Text::new());
        }
        let mut rows = Text::of(Style::BOLD, q.text.trim()).split(room).into_iter();
        let verb = (Style::ACCENT, if i == 0 { "asked" } else { "" });
        p.head(step, verb, rows.next().unwrap_or_default(), how);
        rows.for_each(|r| p.row(WHAT, r));
        options(p, q);
    }
}

fn options(p: &mut Page, q: &Question) {
    let is = |a: &str, label: &str| a == label || a.split(", ").any(|part| part == label);
    for (label, about) in &q.options {
        let chosen = q.answers.iter().any(|a| is(a, label));
        let mut t = Text::of(if chosen { Style::ACCENT.and(Style::BOLD) } else { QUIET }, markdown::tick(chosen));
        t.add(if chosen { Style::ACCENT.and(Style::BOLD) } else { Style::PLAIN }, label);
        if !about.is_empty() {
            t.add(QUIET, "  ").add(QUIET, &one_line(about, 1000));
        }
        if p.look.open {
            let mut rows = t.split(p.width.min(super::page::PROSE + WHAT) - WHAT - 4).into_iter();
            p.row(WHAT, rows.next().unwrap_or_default());
            rows.for_each(|r| p.row(WHAT + 4, r));
        } else {
            p.row(WHAT, t);
        }
    }
    // what was typed instead of chosen
    for a in q.answers.iter().filter(|a| !q.options.iter().any(|o| is(a, &o.0))) {
        let ink = Style::ACCENT.and(Style::BOLD);
        for (i, r) in Text::of(ink, &one_line(a, 2000)).split(p.width - WHAT - 4).into_iter().enumerate() {
            let mut t = Text::of(ink, if i == 0 { markdown::tick(true) } else { "    " });
            t.append(&r);
            p.row(WHAT, t);
        }
    }
}

/// What came back.
fn given(p: &mut Page, step: &Step, b: &Body) {
    let ink = if step.status == Status::Failed { Style::BAD } else { Style::PLAIN };
    if !b.is_empty() {
        p.part("result", |p| anything(p, WHAT, ink, b));
    }
}

fn agent(p: &mut Page, step: &Step) {
    let What::Agent { verb, name, kind, task, model, sessions, result } = &step.what else { return };
    let mut how = came_to(step, p.look.now);
    if step.status == Status::Done && matches!(verb.as_str(), "started" | "") {
        let time = how.last().is_some_and(Right::is_time);
        how.insert(how.len() - usize::from(time), right(Style::GOOD, "done", 7));
    }
    if !model.is_empty() {
        how.insert(0, right(QUIET, &**model, 5));
    }
    if sessions.len() > 1 && !name.is_empty() {
        how.insert(0, right(QUIET, many(sessions.len(), "agent"), 6));
    }
    let mut what = Text::new();
    if !matches!(verb.as_str(), "started" | "") {
        let verb = match verb.as_str() {
            "waited" => "waited for",
            "reported" => "heard from",
            verb => verb,
        };
        what.add(OTHERS, verb).add(OTHERS, " ");
        if name.is_empty() {
            what.add(Style::PLAIN, &many(sessions.len().max(1), "agent"));
        }
    }
    what.add(Style::BOLD, name);
    if !kind.is_empty() && kind != name {
        what.add(QUIET, &if name.is_empty() { kind.clone() } else { format!(" ({kind})") });
    }
    let words = first_line(if task.is_empty() { result } else { task });
    if !words.is_empty() && !p.look.open {
        what.add(QUIET, "  ").add(if name.is_empty() { Style::PLAIN } else { QUIET }, &words);
    }
    p.head(step, (OTHERS, "agent"), what, how);
    if !p.look.open {
        return failure(p, step, result);
    }
    if !task.is_empty() {
        p.part("task", |p| prose(p, WHAT, Style::PLAIN, task));
    }
    if !task.is_empty() && !result.is_empty() {
        p.push(Text::new());
    }
    given(p, step, result);
}

fn workflow(
    p: &mut Page,
    step: &Step,
    (name, run): (&str, &str),
    script: &Body,
    result: &Body,
    (agents, at_work): (usize, usize),
) {
    let mut how = came_to(step, p.look.now);
    if agents > 0 {
        how.insert(0, right(QUIET, many(agents, "agent"), 6));
    }
    if at_work > 0 {
        how.insert(1, right(Style::GOOD, format!("{at_work} at work"), 6));
    }
    if step.status == Status::Done {
        let time = how.last().is_some_and(Right::is_time);
        how.insert(how.len() - usize::from(time), right(Style::GOOD, "done", 7));
    }
    let what = Text::of(Style::BOLD, if name.is_empty() { run } else { name });
    p.head(step, (OTHERS, "workflow"), what, how);
    if !p.look.open {
        return failure(p, step, result);
    }
    if !name.is_empty() && !run.is_empty() {
        p.note(WHAT, &format!("run {run}"));
    }
    if !script.is_empty() {
        p.part("script", |p| code(p, "js", script, None));
    }
    given(p, step, result);
}

fn plan(p: &mut Page, step: &Step, items: &[(Status, String)], text: &Body) {
    let done = items.iter().filter(|i| i.0 == Status::Done).count();
    let what = match items.len() {
        0 => Text::of(QUIET, "written"),
        n => Text::of(Style::PLAIN, &format!("{done} of {n} done")),
    };
    p.head(step, (DID, "plan"), what, came_to(step, p.look.now));
    // closed, the part around what is being done
    let at =
        items.iter().position(|i| i.0 == Status::Running).or_else(|| items.iter().position(|i| i.0 != Status::Done));
    let n = if p.look.open || items.len() <= PLAN + 1 { items.len() } else { PLAN };
    let from = at.unwrap_or(items.len()).saturating_sub(2).min(items.len() - n);
    if from > 0 {
        p.note(WHAT, &format!("… {} before", many(from, "item")));
    }
    for (status, item) in &items[from..from + n] {
        let (mark, look, ink) = match status {
            Status::Done => ("[x] ", Style::GOOD, QUIET),
            Status::Running => ("[>] ", Style::ACCENT.and(Style::BOLD), Style::BOLD),
            Status::Failed => ("[!] ", Style::BAD, Style::BAD),
            Status::Interrupted => ("[-] ", QUIET, QUIET),
            Status::Unknown => ("[ ] ", Style::PLAIN, Style::PLAIN),
        };
        let (text, room) = (Text::of(ink, &one_line(item, 1000)), p.width - WHAT - 4);
        let rows = if p.look.open { text.split(room) } else { vec![text.cut(room)] };
        for (i, r) in rows.iter().enumerate() {
            let mut t = Text::of(look, if i == 0 { mark } else { "    " });
            t.append(r);
            p.row(WHAT, t);
        }
    }
    if from + n < items.len() {
        p.note(WHAT, &format!("… {}", many(items.len() - from - n, "more item")));
    }
    if p.look.open || items.is_empty() {
        prose(p, WHAT, Style::PLAIN, text);
    }
}

fn tool(p: &mut Page, step: &Step) {
    let What::Tool { server, name, input, output, pictures: shown } = &step.what else { return };
    let mut what = Text::of(QUIET, server);
    what.add(QUIET, if server.is_empty() { "" } else { " " }).add(Style::BOLD, name);
    if !p.look.open {
        what.add(QUIET, "  ").append(&json::line(p, input));
    }
    p.head(step, (DID, "tool"), what, came_to(step, p.look.now));
    if !p.look.open {
        pictures(p, shown, "");
        return failure(p, step, output);
    }
    if !input.is_empty() && input.head.trim() != "{}" {
        anything(p, WHAT, Style::PLAIN, input);
    }
    given(p, step, output);
    pictures(p, shown, "");
    if output.is_empty() && shown.is_empty() {
        p.note(WHAT, "(no result)");
    }
}
