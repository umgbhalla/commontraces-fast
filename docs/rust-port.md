# Rust port: build spec

Branch `rust`. Nothing here is deployed, and the Python stays in the tree as the reference until parity is proven.

## Goal
1. `ct-server`: the site in Rust. Same routes, status codes, bodies, redirects, cookies, headers, database, bucket layout, hashes and error text as `server/`.
2. `ct`: the CLI in Rust. Same commands, flags and `--json` output as `cli/commontraces.py`, installed beside it.
3. Then a separate UI pass: same URLs, form fields and anchors; minimal, text-first, more polished.

Carnage (https://github.com/stefanpenner/carnage) is the dev loop and lint policy, not a runtime dependency. Plain `cargo build` and `cargo test` must always work without it.

## Layout
- `crates/ct-core`   no IO, clock or RNG: rules, scan, redact, Python-compatible JSON, converters, hashes
- `crates/ct-gitleaks` running pinned gitleaks 8.30.1; a crash or timeout is an error, never "clean"
- `crates/ct-server`  thin async handlers over concrete sync functions; SQLite and Postgres; local folder and S3
- `crates/ct-cli`     binary name `ct`
- `conformance/`      records answers from the Python and replays them against the Rust

## `ct` lives beside `commontraces`
- Writes only under `$XDG_CONFIG_HOME/commontraces-ct` and `$XDG_CACHE_HOME/commontraces-ct` (same base-directory rules as the Python, including Windows).
- Never writes, locks, renames or deletes anything under the original's `commontraces` config or cache folders, its uv tool, or its binary.
- Reads the original's config.json only for include/exclude folders. An exclusion in either config excludes the folder. If that file exists and can't be read or parsed, refuse to upload and say why.
- Does not copy the original's token. `ct login` makes its own device token.
- Never self-updates from `/commontraces.py` or `/api/cli`.
- `remind` and `auto` are off until turned on in `ct`. Hook edits recognise only `ct`'s own entries.
- The Python claims any hook whose command contains both `commontraces` and ` remind --for `, and any Codex config.toml containing ` remind --for codex`. So `ct` hooks run `ct hook --agent NAME`, never contain ` remind --for `, and use the key `ct` in Antigravity's hooks file. Test this against the real Python functions.
- A test snapshots a fake original install (config, cache, hooks), runs every `ct` command, and asserts that it is byte-identical afterwards.

## Compatibility rules (from an audit of the Python; confirm each with a recorded fixture)
- Rule boundaries follow Python `\b` (isalnum or "_"), not the regex crate's `\w`. A regex error is a refusal, never a pass.
- Hash and stored JSON follow Python `json.dumps`: separators, float text, big integers, NaN/Infinity, duplicate keys, sort_keys for the hash only.
- Lengths and cuts are in code points. strip() and \s include \x1c-\x1f. Rounding is half to even.
- Upload body limit is 25 MiB + 100000 bytes, answered with the existing 413 JSON.
- Local files stay under CP_DATA_DIR itself, not CP_DATA_DIR/blobs, when it is set.
- Postgres counters are int4 and ids int8. Every query is tested on both databases.
- SQLite: reads outside a transaction, BEGIN IMMEDIATE before a first write.
- An error rolls back; a returned error response (device denied) commits.
- Location headers are percent-encoded the way Starlette does it.
- Unknown URLs and 405s keep FastAPI's {"detail": ...}; endpoint errors keep {"error": ...} or the HTML page. 422 validation bodies match.
- Forms take urlencoded and multipart. HEAD runs GET. /browse/ redirects to /browse.
- scrypt n=16384 r=8 p=1, 64-byte output. zlib level 6 for the not_a_session threshold.
- S3 presigned URLs sign no extra checksum headers.

## Deliberate differences
- gitleaks failing blocks the upload instead of passing it.
- Notes and artifact titles are scanned for secrets like the rest.
- Malformed input that gave a 500 gives a 400.
- The rate-limit table drops old keys.

## Order and gates
1. Recorder and fixtures  2. ct-core  3. ct-cli  4. ct-server  5. speed  6. UI  7. review and side-by-side benchmark
A step is done when its fixtures pass and the Python suite's cases for it have a Rust counterpart. Report numbers only when measured.

## Baseline (M4 Max, SQLite, 2026-12-31)
Home 0.67 ms at c=1. /download-data p50 214 ms at c=16. Draft upload 1 MB 549 ms, 5 MB 1858 ms. scan_secrets on 9 MB 1037 ms; a prototype without exact boundaries took 23 ms. gitleaks start-up 187 ms.
