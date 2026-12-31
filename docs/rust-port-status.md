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
| Cleaning a session: conversion, the rules, gitleaks and fetching it, the privacy model and installing it | crates/ct-cli: prep, gitleaks, model, model_worker.py | conformance/tests/machine.rs, on every made-up file and database, with gitleaks off; the gitleaks pass has its own test above. The model: crates/ct-cli/tests/commands.rs, against the Python with the real one where CT_MODEL_HOME names a home folder with it, and with a stand-in for every way it can fail |
| `ct list` with --live, `check`, `prep`, `redact`, `folders`, `include`, `exclude`, `model`, `gitleaks`, `log`, `logout` | crates/ct-cli: args, commands, listing, prepare, out | crates/ct-cli/tests/commands.rs: both programs run in one made-up home folder, and their output, exit codes, cleaned files, review files and pictures are compared. What the Python keeps, its hooks and the sessions are byte for byte the same after every command |
| `login`, `whoami`, `upload`, `publish`, `delete`, `remind`, `auto`, `update`, `mcp` | crates/ct-cli: site, upload, remind, auto, mcp, mcp_tools.json | crates/ct-cli/tests/site.rs: both programs against the real server from server/ on 127.0.0.1, each with a site of its own (conformance/local_site.py), and at a pty with typed answers (conformance/keys.py). What they say is compared, and what both sites hold afterwards |
| Large sessions in `ct list`: a file over 64 MB is read row by row, with only the ends of its long texts kept | crates/ct-core/src/slim.rs | conformance/tests/slim.rs: the same counts, sizes and first message as from the whole session |
| The viewer, all five stages of docs/ct-viewer.md: `ct` lists every session, reads and searches any or all of them, and shows one cleaned. `ct bench` times it | crates/ct-cli/src/viewer | crates/ct-cli/tests/viewer.rs: ct on a pty, its screen read by a terminal emulator; crates/ct-cli/tests/oracle.rs: after each of 220 random keys, a terminal emulator's screen against the rows that were meant, at five sizes and settings, and snapshots at three sizes; unit tests beside the code |

## Not there yet
- Linux is only checked by the compiler, for aarch64. No test has run there.
- Choosing sessions in the viewer, reviewing them and uploading them. `ct upload` without a session opens the viewer, where that can't be done yet.

## Running the tests
- `cargo test --workspace` needs python3 for the tests that make up new sessions. `CT_NO_PYTHON=1` leaves those out; the recorded fixtures still run.
- `CT_SEED`, `CT_CASES` and `CT_MACHINE` choose the seed and how much is made up.
- `CT_MODEL_HOME=DIR` runs the test with the real privacy model. `HOME=DIR ct model install` makes such a folder, about 230 MB.
- `CT_SITE_PYTHON` names a Python that has server/requirements.txt, for the tests against the server. Without it python3 is tried. Where that hasn't got them, those tests are left out, and say so.
- conformance/tests/gitleaks.rs runs where gitleaks 8.30.1 is on PATH or `CT_GITLEAKS` names it. Elsewhere it is left out, and says so.
- Record the fixtures with Python 3.14: `uv run --no-project --python 3.14 --with pytest python conformance/record.py`, and conformance/machine.py as its first lines say. Which characters are letters changes between Python versions.

## Different from docs/ct-viewer.md
- What nobody asked for is drawn at most twice in 16 ms, not once in 8 ms: one write is heard of twice, for the list and for the reader, and the second would wait. The average is the same.
- After the Mac wakes, the list is right within the 2 s of the next check. Nothing tells ct of the wake itself.
- Results are tied to calls by id for Claude Code, Codex, pi, Copilot, OpenAI-style and Cline-style files, and for databases. For the other formats a call without a result beside it says nothing about it.
- kqueue and thread priorities need unsafe code. It is in a crate of its own, ct-sys, and the rest of the workspace still forbids it.
- A session in a database is read a row at a time by key, for OpenCode, Goose and Cursor. Cursor's cli and Antigravity keep theirs in one small database each, which is read whole.
- When a database changes, the keys of the open session are listed again. In a session of 100,000 rows that is most of the time a change takes to show.
- A database's log is written before the commit in it can be seen. One that was written to in the last quarter of a second is looked at again, or the last change could be missed.
- A search looks at each text by itself: words that run from one message into the next aren't found. A capital letter in the words makes capitals matter.
- The cleaned view is a copy made when c is pressed, and doesn't follow the session. It says how many values were taken out, whether the privacy model took names out too, and how many rows may still have a secret. If gitleaks can't run, it says why and shows none of the text. With COMMONTRACES_GITLEAKS=off it shows the text and says in red that gitleaks is off.
- The first cleaning fetches gitleaks, 8 MB from github.com, unless COMMONTRACES_OFFLINE is set. It is checked against its hash and kept in ct's cache folder.
- A session in a file over 256 MB isn't cleaned for the view. It would take some eight times that in memory, and a trace can be 25 MB.
- s in the list looks for words in every session. Only the ones that have them stay listed, the newest first, and opening one goes to the place. Sessions that change are looked at again while the search is on.
- The sessions of an OpenCode or Goose database are searched in one pass over its rows, in 16 parts. Opening them one by one took minutes for 3,000. This reads through SQLite, so a database does go through the system's cache.
- Rows are moved with scroll regions only where one area fills the screen, under 100 columns. CT_SCROLL_REGIONS=off turns that off. In Rex 1.0.1 at 80 columns the screen was the same with and without them after each of 82 keys.
- After a character that terminals disagree about, the cells it may have covered are made blank. At the end of a title in the list that isn't done, because the reader is beside it.
- On Linux, when the system has no more inotify watches to give, the check every 2 s for the list and every second for the open session does the work.
- A catalog over 16 MB is read, not mapped: mapping a file needs unsafe code, which this workspace forbids. That is about 45,000 sessions.
- A session whose file has only grown keeps its title on the screen while the title is read again. Without that, the row of a running session would flicker.

## Different from the Python, on purpose
- Damaged data. Where a harness's file or database has something else in the place of text, the Python may hand it on as it is. ct refuses the session and says so.
- JSON nested more than 900 deep, and whole numbers of more than 4300 digits, are refused.
- The reminder counts messages properly. The Python counts too many when one has U+2028 in it.
- gitleaks that crashes, hangs, stops reading, or gives no report is an error, and will block the upload. The Python cleans on without it, and takes an empty report for "nothing found". gitleaks also runs without its own settings from the environment or the current folder.
- A login is copied from the Python once, on the first run. After `ct logout` it isn't copied again.
- The include and exclude folders of both configs count. A folder that either one excludes is excluded. If either file is there and can't be read, nothing is uploaded.
- `ct check` of a session that can't be read is an error. The Python says that nothing is replaced in it. When gitleaks can't run, check says so.
- `ct list` can't count the messages of a file over 64 MB that is one JSON document, and marks it too big. Such a file with a row on each line is counted.
- Nothing is uploaded when gitleaks couldn't read it, when either config is there and can't be read, or when the title or the notes have a secret in them. The Python looks at the text alone.
- An automatic draft isn't saved when the privacy model is installed and stops with an error.
- ct tells the site it is `ct/0.1.0`, which counts it apart from the Python cli.
- ct never updates itself. `ct update` says how to.
- The hooks run `ct hook`, and have a name of their own where a file has names, so either program's `remind off` leaves the other's hook. `ct log`, the reminder and automatic drafts each keep their own notes, apart from the Python's.
- `ct publish` and `ct delete` refuse what can't be an id before anything is asked of the site. A trace's own id always has a letter in it, because digits alone can pass for a card number.
- `ct list` says on stderr which databases it couldn't read. Control characters in what a session says are shown as �.
- `ct list --live` prints the list, then a line for each session that is new or changes, at most every 5 s for each. With --json every line is one object.
- `ct log` shows what ct uploaded, not what the Python did.
- The privacy model runs in a Python of its own in ct's cache folder, which `ct model install` makes with uv, or with python3 where there is no uv. It gets the text through a pipe, and no file with it is written. If it is installed and stops with an error, prep and the viewer say so and that names may be left; with --model that is an error, and nothing is written.
- A cleaned file is written in one step, so an interrupted run leaves the old one.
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

| Viewer, stage 4, a pty of 150x45 | Median | Worst |
|---|---|---|
| Search in the 1 GB session for words that are only at its start, to that place on the screen | 20 ms | 20 ms |
| The same for words that aren't in it: all of it looked through | 27 ms | 28 ms |
| The same for a common word: the nearest place | 1.7 ms | 1.7 ms |
| OpenCode session of 100,000 rows, 189 MB: start to its end on the screen (once) | 52 ms | |
| Its start and end, g and G | 0.8 ms | 0.9 ms |
| Search through all of it (once) | 230 ms | |
| A row of it that changes in place, to the screen | 129 ms | 283 ms |
| The same in a session of 5,000 rows | 14 ms | 20 ms |
| Memory after that: the 1 GB file, and the database of 189 MB | 98 MB, 334 MB | |

| Viewer, stage 5 | |
|---|---|
| Search in all 13,002 sessions, 2.4 GB with the database, for words that none has | 0.38 to 0.48 s |
| The same for words that are only in the 1 GB session, to its line in the list | 79 to 95 ms |
| The same for a common word, to the first session | 1 ms |
| Memory at most, in ct bench, after all of it | 129 MB |
| 220 random keys at 80x24: bytes sent with scroll regions, and without | 133 kB, 202 kB |
| One line up in a session at 90x45: bytes in the middle frame | 148 |

These files were in the disk cache. How fast it is from the disk isn't known yet: `ct bench` on a machine that hasn't read its sessions lately tells.

| Cleaning a Claude Code session, with gitleaks (once each) | Rust, from c to the screen | Python, prep() alone |
|---|---|---|
| 1 MB | 0.25 s | 0.42 s |
| 10 MB | 0.60 s | 4.0 s |
| 50 MB | 1.8 s, 432 MB of memory | 20 s |

Both took out the same number of values: 34, 356 and 1,782.

On the test laptop, with some thousands of real sessions, after stage 3: first screen with everything checked 36 ms; without a catalog 32 ms, live at 69 ms, all titles at 454 ms. Moving one down shows the preview in 2.4 ms median, 23 ms worst. Every live change showed in under 15 ms. 1.5% of a core when idle. After stage 4: a session of 3.5 MB cleaned in 0.37 s, and each of 96 OpenCode sessions opened in 4.9 ms median, 79 ms worst.

After stage 5, all real sessions: searching all of it took 4.6 s the first time, 3.8 GB/s, though not after a restart, and 3.5 s the second. In the viewer 2.5 to 3.8 s, with the first session for a common word after 40 to 50 ms. 91.5 MB of memory at most. On 250 real sessions and ten words it found as many sessions as an independent count did.

| From the command line, start to end | Rust | Python |
|---|---|---|
| `list --agent codex -n 30`, 13,002 sessions, nothing kept from before | 0.05 s | 0.72 s |
| The same again | 0.04 s | 0.81 s |
| Listing all 13,002 with their folders, `--no-read`, nothing kept (once) | 0.47 s | 1.95 s |
| Reading 30 sessions of the made-up OpenCode database, which has no index, nothing kept | 7.3 s | 17.8 s |
| `prep` of 1 MB with the rules and gitleaks | 0.28 s | 0.68 s |
| `prep` of 10 MB with the rules and gitleaks. gitleaks itself takes most of ct's | 2.2 s | 5.5 s |
| `prep` of 1 MB with the privacy model too (once). Nearly all of it is the model | 6.1 s, 718 MB | 6.7 s, 743 MB |
| Two sessions of 400 MB each, listed with their message counts, nothing kept (once) | 3.3 s, 0.7 GB | 4.8 s, 5.1 GB |
| What an agent's session start waits for with the reminder on, 15 runs, median | 4 ms | 87 ms |
| `mcp`: start, say hello and list the tools, 15 runs, median | 4 ms | 88 ms |

The cleaned text was the same in each case.

What made a first run slow: to tell which sessions of OpenCode and Goose are empty, the Python measures every message in their databases, and so did ct. On the 1.3 GB database that took 456 ms with the file cached. The viewer asks for one row of each session and takes its title and folder in the same question: 16 ms. `ct bench` prints the time each source takes on a machine.

| What | Rust | Python |
|---|---|---|
| Finding some thousands of real sessions, files already in the disk cache | 9 ms | 22 ms |
| The folder of each of them, one at a time | 134 ms | 170 ms |
| Showing the last 100 rows of a 200 MB Claude Code session, rows already found | 0.9 ms | |
| Parsing every row of it for the reader | 0.6 s | |
