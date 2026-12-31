# Brief: the best way to read and review agent traces

**Goal.** The owner opens ct, sees every Claude Code and Codex session on the machine, opens one, and understands within seconds what was asked, what the agent did, what it changed, what failed and what its subagents did. docs/trace-model.md says where all of it is. Correct it where you find it wrong.

**This replaces every earlier brief.** Matching the Python is no longer a goal. Upload, login, publish, server, reminder and parity work stop: leave that code and its tests where they are, and don't extend them. You may change or replace anything else, including docs/ct-viewer.md, the event model in view.rs, the layout, the keys and the choice of libraries.

## What to build, in this order. Each one is usable by itself

1. **See everything.** All Codex threads, the .zst ones and the archived too, listed from state_5.sqlite, with title, model, tokens and status. Subagents sit under their parent, not in the main list. Opening any of them works, from thread_items or from the rollout.
2. **Render everything.** Steps, not JSON. A call and its result are one step.
   - Commands: the command, exit code, duration, the end of the output; stderr and failures stand out.
   - Edits: a real diff with line numbers and colour by language. Reads and searches: one line, open for more.
   - Markdown with headings, lists, tables and code. Questions with the answers chosen. Web and MCP calls by name with their arguments and result laid out.
   - Pictures: size and path, and a key to open them. Thinking, harness context and compaction: one dim line, opened on demand.
   - r on any step shows its raw record.
3. **Follow the agents.** A subagent is a step in its parent: name, task, model, status, duration. Enter goes in, back comes out, to any depth. Workflow runs show their agents by phase. Running sessions are marked and live.
4. **Review.** An outline of turns beside the trace. Keys to jump to the next prompt, edit, failure and agent. A summary of a session: what was asked, files changed with their combined diff, commands that failed, tokens, cost where known, time. Filters by kind of step. Marks and notes on a step, kept in ct's own folder. Search covers all of the above.

A rough shape, yours to improve:

    atlas / fix the release gate        claude opus   running   1h 12m   3 agents
    turns                       ran     cargo test -p gate               exit 101   8.2s
    1 fix the gate     12m              assertion failed: lease expired
    2 why did it fail   3m   >  edited  src/gate.rs                          +14 -3
    3 ship it           now       41  -     if lease.age() > MAX {
                                  41  +     if lease.expired(now) {
                                agent   check the lease code      opus   done   2m 04s

## How to work

- **Move fast.** Get stage 1 on the screen first, then improve it. Prefer the plain solution, and use good crates (zstd, syntect or tree-sitter, pulldown-cmark, similar, ratatui if it helps).
- **Work in parallel.** Settle the shared step model yourself first. Then use up to four Opus subagents in worktrees of their own, for example Codex source, Claude source, rendering, review screens. You merge.
- **Test what matters.** A few made-up samples per kind of record, and a snapshot per kind of step. While working, run only the tests of what you touched; the whole workspace once per stage. No fuzzing, loops of hundreds of runs, or comparisons with the Python.
- **Use real data.** This machine's own ~/.claude and ~/.codex are there to try things on, read only. Look at the screen yourself, at 80, 120 and 200 columns, and fix what reads badly. No real session text goes into the repository, its tests, commits or reports.
- Add `ct doctor`: for each harness, how many sessions it found and could open, and which record types it doesn't know, with counts. Counts only. It is how we both see that nothing is missing.
- Decide things yourself. Ask only if you are blocked.

## Limits

Only these: the access rules in docs/trace-model.md; text from a trace can never control the terminal; one bad session never takes down the list or the viewer; first screen under 100 ms and a key answered under 30 ms on real data; plain cargo works; commits stay local, nothing is pushed or uploaded.

## Handing over

First commit the crash fix in slim.rs as it stands, if it passes; one bad character must not cut through a string, and that is enough. Then, after each stage, commit and write the hash and a few lines on what to look at to .git/builder-stage1, 2, 3, 4, and go straight on. Each stage is installed on the test Mac as it lands, and what they say about it comes back to you.
