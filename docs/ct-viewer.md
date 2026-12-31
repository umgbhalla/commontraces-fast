# ct viewer: design

The list and the reader are the first things the owner will use. They read local files and write only ct's own cache.

Measured on the test laptop (M-series, 16 GB, 10 cores, 2026-12-31), on a few thousand real sessions, the largest about 1 GB.

## Two levels
Global (all sessions): a compact catalog, one small record each: agent, path or db#id, folder, size, mtime, inode, first message, counts. Saved in ct's cache and loaded at start, so the first paint uses the last known list; a scan then corrects it. Sorting and filtering work on the catalog and never open a session. Rows fill in this order: visible, next screens in the scroll direction, then the rest at low priority. File events update only the records they name, with a slow rescan as a backstop.

Local (one open session): a rolling window. Never load the file whole.
- An offset index: byte start and length of each line, kept as fixed-size records. Built in the background from both ends: the tail first, so the newest screen shows at once, then the rest.
- Only the visible rows and about two screens each side are parsed, wrapped and styled. Parsed and wrapped rows sit in LRU caches with a byte budget, not a row count, because one line can be tens of MB.
- A huge line shows a preview read from its head; expanding it streams in chunks. Base64 pictures show as type and size and are never decoded for the list.
- Wrapping is cached by (row, width). Resizing re-wraps only the window and keeps the same row at the top.
- Position is a row id plus a line in it, not a global line number, so jumping needs no full layout. Until indexing ends, show the position as approximate.
- Follow: on append, index only the new bytes, holding back an incomplete last line. If the reader is at the end, stay there; if not, hold still and show "N new". A changed inode or a shrunken file means reindex.
- SQLite sources page by key instead of byte offset behind the same row-window trait. Open them read-only.
- Search runs over raw bytes in the background, newest first, streams hits, and can be cancelled. It must also match text that is JSON-escaped in the file.

The reader uses its own light per-row event parser. The exact converters are for cleaning and stay unchanged. The cleaned view runs the real pipeline, says it is working, and refuses rather than showing uncleaned text as cleaned.

## Screen
Wide terminals show list and reader side by side; narrow ones show one at a time. Separate areas with space and dim rules, not boxes.

  1,234 sessions   live   filter: codex parser                       raw, on this Mac
  now  claude  ~/hub/atlas      fix the release gate          you    12:04
  3m   codex   ~/hub/search     why does search miss            Fix the parser so empty input...
  2h   claude  ~/hub/sensors    decode the flash dump         claude 12:04
                                                                The guard runs before the check...
                                                                > Bash  cargo test -p parser    ok 2.1s
                                                                > Edit  src/parse.rs            +4 -1
                                                              3 new below

- One line per tool call with name, main argument, result and duration when recorded. Enter expands. Pair a call with its result by id.
- Reasoning collapsed by default. Markdown, code and diffs get light styling. Four roles, few colours, readable on light and dark, honours NO_COLOR.
- Keys: arrows or j k, space and b by page, g G ends, [ ] previous and next user message, / search, n N hits, f follow, enter expand, c cleaned view, tab switch area, ? keys, q back. Mouse wheel works.
- The label "raw, on this Mac" stays visible on uncleaned text. Escape control characters from session text so it cannot drive the terminal.

## Targets (report measured values, not these)
- Start to first list paint under 50 ms with a saved catalog. Filter keystroke under 16 ms over 10,000 rows.
- Open the end of a 1 GB session under 100 ms. Scroll frames p99 under 16 ms. Append to screen under 150 ms.
- Resident memory under 150 MB with a 1 GB session open. Idle CPU near zero.

## Tests
- Generated corpora: 10,000 sessions; a 1 GB session; one 50 MB line; a file being appended, truncated and replaced; a torn UTF-8 character at the end; Unicode widths. Delete large files afterwards.
- A windowed read of any range equals the same range of a full read (property test).
- Terminal snapshots at 80x24, 120x40 and 200x60. Record timing and memory with a bench command that is part of the repo.
