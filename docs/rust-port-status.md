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
| The viewer, stage 1 of docs/ct-viewer.md: `ct` lists every session and reads any of them | crates/ct-cli/src/viewer | crates/ct-cli/tests/viewer.rs: ct on a pty, its screen read by a terminal emulator; unit tests beside the code |

## Not there yet
- The viewer's stages 2 to 5. The list and the open session show what was there when they were read: nothing is watched yet.
- `ct list`, cleaning a file from the command line, fetching gitleaks, the privacy model, and every other command. `ct` without a command is the viewer, and the only thing it does.
- The test that a fake original install stays byte-identical for every command.

## Running the tests
- `cargo test --workspace` needs python3 for the tests that make up new sessions. `CT_NO_PYTHON=1` leaves those out; the recorded fixtures still run.
- `CT_SEED`, `CT_CASES` and `CT_MACHINE` choose the seed and how much is made up.
- conformance/tests/gitleaks.rs runs where gitleaks 8.30.1 is on PATH or `CT_GITLEAKS` names it. Elsewhere it is left out, and says so.
- Record the fixtures with Python 3.14: `uv run --no-project --python 3.14 --with pytest python conformance/record.py`, and conformance/machine.py as its first lines say. Which characters are letters changes between Python versions.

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

The viewer, on a pty of 120x40, from a key to the last byte of the screen that answers it. 10,002 sessions, one of 1 GB and one with a line of 50 MB, files in the disk cache.

| Viewer, stage 1 | Median | Worst |
|---|---|---|
| Start to first screen (15 starts; the first run of a new binary took 453 ms) | 24 ms | |
| Start to the end of the 1 GB session beside the list (once) | 26 ms | |
| Picking the 1 GB session or the 50 MB line, to its end on the screen | 2.1 ms | 29 ms |
| A page up in the 1 GB session | 0.9 ms | 1.1 ms |
| Start and end of it, g and G | 5.7 ms | 6.6 ms |
| A letter in the filter | 1.4 ms | 2.1 ms |
| Memory with the 1 GB session open; after reading around in it | 19 MB | 75 MB |

| What | Rust | Python |
|---|---|---|
| Finding some thousands of real sessions, files already in the disk cache | 9 ms | 22 ms |
| The folder of each of them, one at a time | 134 ms | 170 ms |
| Showing the last 100 rows of a 200 MB Claude Code session, rows already found | 0.9 ms | |
| Parsing every row of it for the reader | 0.6 s | |
