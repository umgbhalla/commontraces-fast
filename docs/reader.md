# The reader

`ct` shows every Claude Code and Codex session on the machine and opens any of them. It only reads the harnesses' files (docs/trace-model.md). What it keeps itself is a list of names in its cache folder, and marks and notes in `notes/` of its config folder.

## Code

- `crates/ct-trace`: the model that both harnesses share (sessions, turns, steps) and a source for each: `claude/`, `codex/`. `combine.rs` makes one diff of many changes to a file. It knows nothing of the screen.
- `crates/ct-cli/src/ui`: the screens. `app.rs` has all state and what each key does, `list.rs` and `page.rs` one screen each, `load.rs` the threads that read, `review.rs` the page that sums a session up, `notes.rs` marks and notes, `render/` a step as lines, `doctor.rs` `ct doctor` and `ct show`.
- One thread draws and reads no files. Two list the sessions, one for each harness. Each open session has a thread of its own, which follows it while it is on the screen. Two colour code: what is on the screen first, then what is near it. When no key waits, the drawing thread draws two screens ahead and behind, and where e, f and [ ] lead, in slices of 1.5 ms. A page waits at most 8 ms for its colours, so it is painted once. One keeps the marks and notes, and writes what is left before ct ends.
- A step is found again by its id, so marks, and what is open or picked, stay when a session grows.
- Nine or more like steps in a row (tool calls of one server, reads, what the model was told) show the first three and one line for the rest. Enter unfolds them. Failed, marked and open steps are never folded, and nothing is while there is a filter or a search.
- Only files with a picture's ending are given to the system to open.
- Text from a trace reaches the terminal only through `viewer::text::Text::add`, which makes it safe.
- A bug in drawing a step costs that step, and one in reading a session costs that session (`guard::safely`).

## Commands

- `ct doctor [--all] [--json]`: how many sessions there are, how many open, and which records ct doesn't know. Counts only.
- `ct show ID [--open] [--width N]`: a session as text.
- `?` shows the keys. `CT_VIEWER=old` starts the viewer from before, which also has other agents' sessions and cleaning.

## Looking at real steps

`cargo run --release -p ct-cli --example look -- edited 120 10 open` shows some steps of a kind from this machine's sessions, `look all` draws a sample of everything and counts what goes wrong, and `look speed` times the largest sessions.
