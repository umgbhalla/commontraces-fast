# ct viewer: design (v2)

ct lists every coding-agent session on a machine and opens any of them in a live reader. It reads local files, never changes them, and writes only to its own cache folder. There is no cap on sessions. A wrong or stale screen is a bug.

**Number tags.** **[L]** measured on the test laptop (M5, 4P+6E, 16 GB, real tree, light read-only checks). **[H]** measured on the build Mac (M4 Max, 64 GB, APFS, warm unless stated, synthetic data). **[T]** target. Report measured values, not targets.

Corpus [L]: a few thousand real sessions, the largest about 1 GB.

## 1. Global: the list

**Catalog.** One file in the cache, replaced by temp + fsync + rename and never edited in place. Writers take `flock`; last writer wins.
- Header: magic, version, row count, section table, checksum.
- Fixed little-endian records, newest first: mtime_ns, size, inode, dev, agent, flags, counts, arena offsets.
- Lowercased key arena: `agent folder title\n` per row. Fold Unicode case at build time and replace newlines in titles.
- `key_starts` u32 column, display arena, and a directory section (path, dev, mtime as read before its readdir).
- SQLite sessions use `db path#id`.
- Load with `read()` into one buffer up to 16 MB; use mmap above that. Verify the checksum before paint and bounds-check every offset. A bad file means no catalog.
- Validity is (dev, inode, mtime_ns, size).
- Live changes go to an in-memory overlay. Display order is the catalog merged with the overlay by the active sort, not arena order.
- No-decode load [H]: 1.94 ms whole process at 10k–100k rows, against a 1.91 ms empty process. Decode-everything formats: 3.3 ms at 10k, 125 ms at 1M.

**Start.**
1. Load the catalog.
2. On 4 threads with std `read_dir`/`lstat` (no unsafe FFI): stat every known directory, readdir those whose mtime changed or is within 2 s of the catalog save, and lstat every known path. Skip non-session directories by name.
3. Paint, already verified, with no marker.
4. If step 2 misses a 25 ms deadline [T] (cold cache, huge catalog): lstat the ~500 newest rows, paint with "checking" in the header, and swap when the check lands.

- Selection is by session identity, so late rows never move the cursor.
- First run: plain 4-thread walk, rows streaming in.
- SQLite: stat the db and `-wal`, and relist by read-only query when either changed.
- No terminal query is awaited before paint; size comes from `TIOCGWINSZ`.
- Full check [H]: 4.4–5 ms warm on 4 threads.
- Full walk of a realistic 16k-file tree [H]: 9.2–9.7 ms on 4 threads, slower on 8. Cold on a disk image: 50–55 ms.
- Single-thread Python scandir+stat of the real tree [L]: 26.7 ms warm.
- Target: first paint under 50 ms [T].

**Row fill.** Title and folder come from a head read on UTILITY workers, in order: visible rows, next screens in the scroll direction, then the rest.
- The scan is block-aware. 97% of user-type lines are tool results [L, 40 sessions], and the top-level `type` key sits past 600 bytes on 31% of lines (p99 27.8 KB).
- Follow each line to its end in chunks up to a cap. On reaching the cap, show "no title yet"; never guess from a cut line.
- Counts appear only when computed for the file's current (dev, inode, mtime_ns, size); otherwise show a placeholder.

**Filter.**
- Split the query into lowercased terms.
- Run one `memmem` sweep of the longest term over the arena, map hits to rows through `key_starts`, and check the other terms on that row.
- Apply the same matcher to overlay rows.
- Rerun on every keystroke and on every catalog change. Keep no incremental state.
- Sort with (u64 key, u32 row) pairs.
- [H]: 30–54 µs at 10k rows; 2.3–8 ms on one thread at 1M, 0.5–1.2 ms on 8 (parallelise above 100k).
- Target: under 16 ms [T].

**Watching.** Staleness bound: a list row lags its file by at most the 2 s sweep interval.
- Stat sweep (same code as start, step 2): every 2 s while the list is on screen, focused or not, because ct usually sits unfocused beside the agent. Also on focus-in and on wake. Stop it only when the list is hidden.
- kqueue hot set: the open session, visible rows, and files the sweep saw change recently. Use `O_EVTONLY`, `EVFILT_VNODE`, `EV_CLEAR`, and `NOTE_WRITE|EXTEND|ATTRIB|DELETE|RENAME`. Truncation raises only `NOTE_ATTRIB` [H].
- On any event: fstat the descriptor and stat the path. On delete, rename or link count 0: reopen by path and re-arm, with a retry for unlink-then-create.
- FSEvents per root: a hint that triggers a stat (creates, and writers that close after each append). It delivers nothing while a writer holds the file open [H: 40 of 40 appends]. Codex holds its files open [H]; Claude Code does not [L: 15 processes, none held a `.jsonl`].
- Linux: inotify per directory (`IN_MODIFY|ATTRIB|CREATE|MOVED_TO|DELETE`), falling back to the sweep on `ENOSPC`.
- kqueue append-to-wake [H]: 28 µs median, 53 µs p99.

## 2. Local: the open session

Four independent pieces; none waits on another. All access is `pread` into owned buffers. Never mmap a session: it is no faster, shows 959 MB resident against 5–26 MB [H], and truncation raises SIGBUS.

**Tail-first paint.**
- `open`, `fstat`, one `pread` of the last 256 KiB, forward `memchr`, parse from the end until the screen is full.
- If there is no newline, walk back in 1 MiB chunks and show the head of the huge line.
- [H]: 20 µs p50 warm, 116 µs first uncached call. Target: under 100 ms on a 1 GB file [T].
- The preview pane preloads the selected row's tail, cached by (dev, inode, mtime_ns, size) and revalidated on Enter. Neighbours get one 256 KiB window. Preloads cancel when the selection moves.

**Line index.**
- Built in memory per open session, tail segment first. One thread below 16 MB; otherwise up to 4, each with its own fd and a 1 MiB buffer.
- `memchr` collects absolute u64 offsets.
- [H]: 15.7 ms/GB on 4 threads warm; 152–170 ms/GB cold on one thread (single samples).
- No sidecar is saved.

**Positions.** A position is a line-start byte offset plus a sub-row. The scroll indicator is offset ÷ size, exact from the first frame, and switches to row fraction when the index completes. Counts show only then. `g` and `G` read head or tail directly.

**Pairing hints.** Collected in the index pass.
- `memmem` for `"tool_use_id"`, `"id":"toolu_` (Claude) and `"call_id"` (Codex), with a 256-byte overlap across chunks and thread segments.
- Store every (id hash, offset) in a multimap, because ids repeat: 290 of 2,696 results [L].
- Verify exactly at the hinted offset when a row is shown, not through the 64 KB-bounded parse.
- Show "pairing" until the pass has covered the file; never show "no result yet" before that.
- [H]: 22.6 ms/GB on 4 threads.

**Row parser.**
- Single-pass tokenizer. The first read is 64 KB; a skip pass (`memchr2` on quote and backslash) continues to find `type`, ids and `is_error` wherever they sit.
- Displayed strings decode in full. The 512-byte capture is only for collapsed previews.
- Huge lines show type and size; expanding streams in 1 MiB chunks. Base64 is never decoded for the list.
- Parse the visible rows plus two screens each side.
- Cache wrapped and encoded output in a 32 MB byte-budget LRU.
- Budget 0.5 ms per screen. Decode + sanitize + wrap of 60 rows [H]: 415 µs p50.

**Follow.**
- Use the watch above on the open fd, plus a 1 s backstop.
- Every wake and tick: fstat the fd and stat the path.
- Reindex from scratch if any of these holds:
  - dev or inode differ;
  - link count is 0;
  - size is below the committed offset;
  - a write arrived with no growth;
  - the hash of the 64 bytes before the committed offset changed.
- Otherwise pread from the committed offset and commit to the last newline.
- A final line with no newline is held back. If it parses as complete JSON and the file is quiet for 1 s, show it marked "unterminated".
- At the end, stay there; otherwise hold still and show "N new".
- Repaint at most once per 8 ms.
- Append to indexed [H]: 52–56 µs p50, 90–94 µs p99. Target: under 150 ms to screen [T].

**Search in session.**
- `memmem` over 1 MiB preads, chunks newest first, scanning forward inside each (reverse search is 5x slower [H]). Up to 4 threads.
- Smart case: lowercase the buffer and needle unless the query has an uppercase letter.
- Prefilter on the longest run of query bytes with a single JSON encoding (no quote, backslash, slash, `<`, `>`, `&`, control or non-ASCII byte). If none exists, parse lines.
- Deduplicate candidates per line and skip known base64 payloads.
- A hit counts only after the decoded string matches; the match scope is one decoded string, stated in help.
- Stream hits, label the total "counting", and cancel per chunk.
- [H]: 59 ms/GB on one thread, 16.8 ms on 4.

**Search all sessions.** Same scanner, files newest first.
- Read with `F_NOCACHE` (`posix_fadvise DONTNEED` on Linux).
- 2–4 reader threads when cold: the cold read rate was flat at 6.5 GB/s from 2 to 16 threads [H].
- Show "N of M GB searched".
- Target: 2.5–5 s for a full cold pass on the laptop [T, extrapolated].
- Help states that needles with a quote, backslash or newline match to nesting depth 2.

**SQLite.** Read-only, paged by key behind the same row-window trait.

**Cleaned view.** The exact converters stay unchanged. The view runs the real pipeline, says it is working, and refuses rather than show uncleaned text as cleaned.

## 3. Screen

Wide terminals show list and reader side by side; narrow ones show one at a time. Separate areas with space and dim rules, not boxes.

```
  1,234 sessions   live   filter: codex parser                       raw, on this Mac
  now  claude  ~/hub/atlas      fix the release gate          you    12:04
  3m   codex   ~/hub/search     why does search miss            Fix the parser so empty input...
  2h   claude  ~/hub/sensors    decode the flash dump         claude 12:04
                                                                The guard runs before the check...
                                                                > Bash  cargo test -p parser    ok 2.1s
                                                                > Edit  src/parse.rs            +4 -1
                                                              3 new below
```

- One line per tool call: name, main argument, result, duration. Enter expands. Reasoning is collapsed.
- Light styling for markdown, code and diffs. Four roles, 16 ANSI colours, honours `NO_COLOR`.
- Keys: arrows or j k; space and b page; g G ends; [ ] previous and next real user message (block-aware); / search; n N hits; f follow; enter expand; c cleaned view; tab switch area; ? keys; q back. Mouse wheel works.
- "raw, on this Mac" stays in the header over uncleaned text.

**Text path:** decode, sanitize, expand tabs, wrap, encode. Wrap and encoder see the same text.
- The sanitizer is the only way a disk string (text, title, folder, path, hit) reaches the encoder.
- It works on decoded code points and replaces these with dim visible escapes: C0, DEL, C1 (U+0080–9F), bidi controls, U+2028/2029. Invalid UTF-8 becomes U+FFFD.
- Wrap units are logical lines, cut at 64 KB moved back to a cluster boundary and marked. Row starts are cached by (unit, width).
- ASCII fast path, property-tested equal to the grapheme path, including controls, CR LF and tabs. [H]: 547–660 MB/s.

**Renderer.** No ratatui. crossterm is used for raw mode and input only.
- A frame is a list of row segments of cached bytes. Compare with the last sent bytes by `memcmp`.
- For each changed slot: move the cursor, erase (`CSI K`, or `CSI n X` with n > 0), then draw. Rex erases the last character if `CSI K` follows a full-width row [H].
- Autowrap is off (`CSI ?7l`).
- Each frame is one buffer inside mode 2026, which Rex reports as supported [H].
- After any width-ambiguous cluster, erase the span and re-anchor with `CSI n G`.
- Frame build [H]: 1–2.5 µs against 231–350 µs for ratatui.
- Scroll frames p99 under 16 ms [T].

**Threads.**
- UI thread: owns state, does no file I/O, blocks on one channel, drains it, renders once. The only timer is the follow limit.
- Input, watch and writer threads run at `USER_INTERACTIVE`; workers (4 at most) at `UTILITY`, never `BACKGROUND`. On Linux, workers run at nice +10.
- The writer keeps one frame in flight, latest state wins, and frames are written whole. No `O_NONBLOCK` on stdout.
- Exit and panic wait for the writer before restoring the terminal.
- UI wake p99 under 16 busy workers [H]: 8 µs.
- Resident under 150 MB with a 1 GB session open; idle CPU near zero apart from the sweep [T].

## 4. Build order

1. **Usable viewer.** Walk, in-memory list, substring filter, tail-first reader, row parser, sanitizer, wrap, renderer, writer thread, keys, privacy label.
2. **Fast start.** Catalog, verified first paint with the deadline fallback, row fill, preview pane.
3. **Live.** Sweep, kqueue and FSEvents, follow, line index, pairing, `[ ]`, QoS.
4. **Search and sources.** In-session search, SQLite, cleaned view, Linux paths.
5. **Hardening.** All-session search, bench command, emulator oracle, then scroll regions (`DECSTBM`, full-width panes only, off switch).

## 5. Tests

- Generated corpora: 10,000 sessions; a 1 GB session; one 50 MB line; a torn UTF-8 tail; Unicode widths. Delete large files afterwards.
- A file being appended, truncated (`truncate`, `ftruncate`, `O_TRUNC`), replaced by rename, unlinked and recreated, and rewritten at the same size. Run for the list and the reader.
- Property: a windowed read of any range equals a full read.
- Property: the tokenizer agrees with `serde_json`.
- Property: the pairing hint set is a superset of an exact parse, with duplicate ids and ids past 64 KB.
- Property: raw search equals search over decoded text.
- Terminal snapshots at 80x24, 120x40 and 200x60.
- Oracle: `alacritty_terminal` grid compared with a cell grid computed from the row model. Scenarios: rows exactly at pane width, wide clusters, hostile bytes (title, modes and cursor unchanged), and later partial scroll regions and scroll down. Optional headless-Rex run of the same sequences.
- The deadline fallback has its own test.
- An in-repo bench command records timing, bytes per frame and memory.

## 6. Unproven, and how to test it

- **Everything on the laptop** (cold SSD rate, cold metadata walk, 4P scaling, memory pressure). Run the bench command there after stage 1.
- **Background digest** (counts for all rows, base64 byte ranges so the scan skips them). Measure head fill and one `F_NOCACHE` pass on the laptop. Resume needs head and tail 4 KB hashes, because Linux reuses inodes.
- **4-gram block index** (3.4% of corpus [H]). Build only if laptop search timings hurt. Gate it on index-equals-scan property tests with one shared base64 rule.
- **Real-shape row fill cost**, and whether visible-first ordering is needed.
- **The "unterminated" last-line rule.** Check Codex and OpenCode writers.
- **Rex on screen:** `CSI T`, focus events (mode 1004), real paint time.
- **Linux:** inotify, nice.
- **OpenCode:** list, tail, follow and search timing.

## 7. Rejected

- **Paint a stale list, then correct it.** Verification costs 5 ms [H].
- **Daemon; FSEvents history replay.** Start is already at the process floor; replay took 13–24 ms [H].
- **FSEvents as the only watcher; no polling when unfocused.** Both leave Codex rows stale.
- **`getattrlistbulk`.** Saves about 4 ms for unsafe FFI, and the measurements conflict.
- **Per-session sidecar index.** A rebuild is 15.7 ms/GB, and a saved index is the one way to show a stale screen.
- **mmap of sessions; indexing from both ends; exact full parse as the index; `FinderRev`.**
- **SQLite or JSON catalog; catalog index; incremental filter narrowing; fuzzy matching by default.**
- **ratatui; cell diff; row hashes; tick loop; tokio; `DECSLRM`; `BACKGROUND` QoS; syntect on the scroll path.**
- **aho-corasick for case-insensitive scans.** 1.3–5 GB/s against 10.8–13 GB/s per core [H].
- **Trigram blooms; a text shadow copy of the corpus.**
