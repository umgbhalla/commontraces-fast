# Rust port: status

What is done, what is missing, and where the Rust differs from the Python. The spec is docs/rust-port.md.

## Done
| Part | Where | Held to the Python by |
|---|---|---|
| Rules, redaction, JSON, converters, hashes, pictures, model findings | crates/ct-core | conformance/tests/python.rs: recorded fixtures, and new sessions from a seed |
| Finding sessions, folders, config, first login | crates/ct-cli: sources, folders, config, env | conformance/tests/machine.rs, crates/ct-cli/tests/config.rs |
| Reading Cursor, Cursor's cli, OpenCode, Goose and Antigravity | crates/ct-cli/src/sqlite.rs | conformance/tests/machine.rs |
| The gitleaks pass, and checking its release archive | crates/ct-gitleaks | conformance/tests/gitleaks.rs with the real gitleaks 8.30.1, crates/ct-gitleaks/tests/stand_in.rs for every way it can fail |
| Row parsers for the reader, one per agent | crates/ct-core/src/view.rs, scan.rs | conformance/tests/view.rs: against the converters |
| The viewer, stages 1 to 3 of docs/ct-viewer.md: `ct` lists every session and reads any of them | crates/ct-cli/src/viewer | crates/ct-cli/tests/viewer.rs: ct on a pty, its screen read by a terminal emulator; unit tests beside the code |

## Not there yet
- The viewer's stages 4 and 5: searching in a session and in all of them, databases read by page, the cleaned view, the bench command's bytes and memory, scroll regions.
- `ct list`, cleaning a file from the command line, fetching gitleaks, the privacy model, and every other command. `ct` without a command is the viewer, and the only thing it does.
- The test that a fake original install stays byte-identical for every command.

## Running the tests
- `cargo test --workspace` needs python3 for the tests that make up new sessions. `CT_NO_PYTHON=1` leaves those out; the recorded fixtures still run.
- `CT_SEED`, `CT_CASES` and `CT_MACHINE` choose the seed and how much is made up.
- conformance/tests/gitleaks.rs runs where gitleaks 8.30.1 is on PATH or `CT_GITLEAKS` names it. Elsewhere it is left out, and says so.
- Record the fixtures with Python 3.14: `uv run --no-project --python 3.14 --with pytest python conformance/record.py`, and conformance/machine.py as its first lines say. Which characters are letters changes between Python versions.

## Different from docs/ct-viewer.md
- What nobody asked for is drawn at most twice in 16 ms, not once in 8 ms: one write is heard of twice, for the list and for the reader, and the second would wait. The average is the same.
- After the Mac wakes, the list is right within the 2 s of the next check. Nothing tells ct of the wake itself.
- Results are tied to calls by id for Claude Code, Codex, pi, Copilot, OpenAI-style and Cline-style files, and for databases. For the other formats a call without a result beside it says nothing about it.
- kqueue and thread priorities need unsafe code. It is in a crate of its own, ct-sys, and the rest of the workspace still forbids it.
- Following a session in a database reads all of it again when the database changes, until stage 4.
- A catalog over 16 MB is read, not mapped: mapping a file needs unsafe code, which this workspace forbids. That is about 45,000 sessions.
- A session whose file has only grown keeps its title on the screen while the title is read again. Without that, the row of a running session would flicker.

## Different from the Python, on purpose
- Damaged data. Where a harness's file or database has something else in the place of text, the Python may hand it on as it is. ct refuses the session and says so.
- JSON nested more than 900 deep, and whole numbers of more than 4300 digits, are refused.
- The reminder counts messages properly. The Python counts too many when one has U+2028 in it.
- gitleaks that crashes, hangs, stops reading, or gives no report is an error, and will block the upload. The Python cleans on without it, and takes an empty report for "nothing found". gitleaks also runs without its own settings from the environment or the current folder.
- A login is copied from the Python once, on the first run. After `ct logout` it isn't copied again.
- The include and exclude folders of both configs count. A folder that either one excludes is excluded. If either file is there and can't be read, nothing is uploaded.
- A config.json that can't be read is never overwritten. The Python takes it for an empty one.
- A linked folder that leads back to a folder above it is looked in once.

## Measured
On the test Mac (10 cores), release build, generated data, 2026-12-31. Other work was running on the machine.

The viewer, on a pty of 120x40, from a key to the last byte of the screen that answers it. 13,002 sessions: 10,002 files, one of 1 GB and one with a line of 50 MB, and 3,000 in an OpenCode database of 1.3 GB. Files in the disk cache.

| Viewer, stage 2 | Median | Worst |
|---|---|---|
| First run, no catalog: first screen | 33 ms | 33 ms |
| First run: the sessions of every source in the list (the first of the 8 runs was the slowest) | 55 ms | 813 ms |
| Later starts: first screen, with every session checked | 9 ms | 19 ms |
| Later starts: the end of the 1 GB session beside the list (once) | 11 ms | |
| Picking the 1 GB session or the 50 MB line, to its end on the screen | 2.7 ms | 25 ms |
| A page up in the 1 GB session | 0.9 ms | 1.1 ms |
| Start and end of it, g and G | 5.7 ms | 8.6 ms |
| A letter in the filter | 2.0 ms | 3.3 ms |
| Memory with the 1 GB session open; after reading around in it | 15 MB | 69 MB |

| Viewer, stage 3 (live), a pty of 150x45, a writer that keeps the file open | Median | Worst |
|---|---|---|
| A row added to a small session, to its text on the screen | 0.8 ms | 1.0 ms |
| A row added to the 1 GB session, to its text on the screen | 1.8 ms | 2.3 ms |
| A new session, to its title in the list | 17 ms | 30 ms |
| The index of the 1 GB session: every row's start, and where results are | 24 ms | 37 ms |
| Start to the row count of the 1 GB session, of which 100 ms is waiting for the selection to settle (once) | 160 ms | |
| Processor use with nothing happening, 13,002 sessions checked every 2 s | 2 to 5% of one core | |

What made a first run slow: to tell which sessions of OpenCode and Goose are empty, the Python measures every message in their databases, and so did ct. On the 1.3 GB database that took 456 ms with the file cached. The viewer asks for one row of each session and takes its title and folder in the same question: 16 ms. `ct bench` prints the time each source takes on a machine.

| What | Rust | Python |
|---|---|---|
| Finding some thousands of real sessions, files already in the disk cache | 9 ms | 22 ms |
| The folder of each of them, one at a time | 134 ms | 170 ms |
| Showing the last 100 rows of a 200 MB Claude Code session, rows already found | 0.9 ms | |
| Parsing every row of it for the reader | 0.6 s | |
