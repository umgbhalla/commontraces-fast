# Where traces live, and how ct reads them

As seen on 2026-12-31. Structure only. Names with a number in them (state_5.sqlite) change between versions: take the highest number, and check the columns before using them.

## Codex, ~/.codex

| What | Where | Use it for |
|---|---|---|
| Thread list | state_5.sqlite, table threads | id, title, name, cwd, model, effort, tokens_used, git branch, archived, created, updated and recency, source, thread_source (user, subagent and a few others; empty in older ones), agent_nickname, agent_role, agent_path, first_user_message |
| Who started whom | state_5.sqlite, thread_spawn_edges | parent_thread_id, child_thread_id. For some threads only the source column names the parent |
| Turns | thread_history_1.sqlite, thread_turns | status, start, end, duration, error. One that is inProgress can be long dead |
| Items, ready to draw | thread_history_1.sqlite, thread_items | item_json by item_type, indexed on (thread_id, rollout_ordinal). rollout_ordinal is the ordinal of the line in the rollout. The last 200 of any thread: 2 to 9 ms |
| Raw log | sessions/Y/M/D/rollout-*.jsonl and .jsonl.zst, archived_sessions/ | the source of every step |
| Who is there | thread-writer-locks/ID.lock | held (flock) by the program that has the thread open. fcntl F_GETLK sees that on macOS without taking it, on Linux not |
| The rest | session_index.jsonl (names, all of them in threads.name too), history.jsonl, goals_1.sqlite, memories_1.sqlite, generated_images/ | names only without the database |

- **Most rollouts are only there as .jsonl.zst**, while threads.rollout_path says .jsonl. A few are not in the database, and some of those are empty files.
- **The database is not complete.** Many threads have no items. In the others what was only a call and its output is missing: every command and patch from before April 2026, and in code mode a script that ran nothing with an item of its own. The database never has harness context either. So steps are read from the rollout, and the database gives the end of a large packed one and stands in when the rollout is gone.
- A rollout says most things twice: response_item is the model's record (message, reasoning, function_call and custom_tool_call with their outputs, agent_message), event_msg/item_completed the finished item. Old rollouts have item_completed too, it seems because Codex rewrote them, for messages and reasoning. An item has the id of its call, except in code mode: there the call is a script (custom_tool_call exec) and the items in it have ids of their own.
- item-7 is an id only within its turn. A reasoning item from before August 2026 comes many times under one id, each time with more in it; the database keeps the place of the first and the text of the last.
- A fork's rollout begins with the turns it was given from its parent. They are the ones whose turn id (a UUID with its time) is older than the thread's own; the database leaves them out.
- Newer versions encrypt what an agent is told: the text is encrypted_content, and first_user_message is empty. Its task is then only known by the name in agent_path.
- At work now means: the lock is held and the rollout's last turn mark is task_started. A held lock alone is not enough: the app holds threads that have been idle for days.
- Reading a whole rollout, unpacking included: a few ms for most, under a second for hundreds of MB packed.
- Item types: reasoning, commandExecution (command, commandActions, cwd, aggregatedOutput, exitCode, durationMs), agentMessage (may carry questions), subAgentActivity (agentThreadId, agentPath, kind), imageView, collabAgentToolCall (only wait), fileChange (changes; for an added or deleted file diff is its content), mcpToolCall, userMessage, webSearch, functionCallOutput, sleep, contextCompaction, imageGeneration (result is base64), enteredReviewMode and exitedReviewMode, plan, hookPrompt, dynamicToolCall. In the rollout they start with a capital, their fields are written like_this, and webSearch, sleep and imageGeneration can be an Extension with a kind.

## Claude Code, ~/.claude (no database of sessions: files only)

| What | Where |
|---|---|
| Session | projects/FOLDER/SESSION.jsonl |
| Its subagents | projects/FOLDER/SESSION/subagents/agent-ID.jsonl, with agent-ID.meta.json (agentType, description, toolUseId, spawnDepth; any may be absent) |
| Its workflow agents | .../subagents/workflows/RUN/agent-ID.jsonl and journal.jsonl (started and result, with label and phase) |
| An older layout | projects/FOLDER/agent-ID.jsonl and workflow-agent-ID.jsonl beside the sessions. Their rows carry sessionId and agentId |
| Tool output too long for the row | SESSION/tool-results/ (toolUseResult.persistedOutputPath names it) |
| Names | SESSION/custom-title.json, and rows custom-title, ai-title, agent-name |
| Running now | sessions/PID.json: sessionId, status, name, updatedAt. The .key files beside it are secret |
| Earlier versions of edited files | file-history/, named by rows file-history-snapshot and file-history-delta |
| Prompts typed | history.jsonl |

Found while the reader was written:

- **Sizes.** The logs together can be many GB, and one session near a GB. So a list can't read them whole. It doesn't have to: the harness repeats the names (custom-title, agent-name, ai-title) and cost-state over and over, and the last of them is within the last tens of KB.
- **Forks.** Some sessions begin with the same rows, copied with the same uuids. Hardly any is wholly inside another. The copied rows can keep the sessionId of the session they came from, so sessionId in a row isn't always the file's.
- **Rows twice.** Rows can be written a second time in one file with the same uuid and timestamp, some with another parentUuid. They are shown once.
- **Branches.** Nearly all rows with a sibling are results of calls made at the same time. Few branches are prompts that were taken back.
- **REPL.** Tools that a REPL script calls have rows of their own (isVirtual, turnCompanion), with an empty tool_result: only toolUseResult has the output. A REPL call can return "(dispatched #N)" (asyncDispatched, evalId); what came of it is an event, kind="repl-eval" eval="N", in the result of a later Poll or in a poll_events attachment.
- **bashEditDiff** has the files a command changed, with hunks like structuredPatch's.
- **Who said it.** origin.kind is human, peer, coordinator, task-notification or auto-continuation; turnOrigin has sdk, host_synthetic and scheduled too. Prompts typed while the agent was at work are only in queued_command attachments. Messages of other sessions are isMeta with origin peer.
- **Agents.** meta.json has finished: true when an agent has ended, enclosingToolUseId for the REPL call around it, and model. A run's journal.jsonl has a result row for each agent that has ended. An agent started by another agent (spawnDepth 2) lies in the same folder: only the log that has its toolUseId says whose it is.
- sessions/PID.json: status is busy or idle. nameSource says whether the person gave the name (user) or not (auto, derived).
- Not shown yet: SESSION/remote-control/*.jsonl, subagents/model-calls/*.jsonl.record, agent-ID.prefix.json.

Rows are a tree by uuid and parentUuid; compact_boundary goes on through logicalParentUuid. What matters in them:
- user and assistant: text, thinking, tool_use, tool_result, image.
- **toolUseResult**, beside a tool_result, is the result in parts. ct ignores it today. Bash: stdout, stderr, interrupted, returnCodeInterpretation, backgroundTaskId, bashEditDiff. Edit and Write: filePath, structuredPatch, originalFile. REPL: code, result, error. Agent: agentId, prompt, resolvedModel. Workflow: runId, transcriptDir. AskUserQuestion: questions, answers. WebSearch: results.
- system: turn_duration, compact_boundary, stop_hook_summary, away_summary, local_command. cost-state: cost, time, lines added and removed, usage by model.
- attachment: some 35 kinds of context the harness put in (queued_command, edited_text_file, hook_success, task_status, skills and so on). One dim line each, opened on demand.
- Bookkeeping, hidden unless asked for: api-request*, data-flow-*, session-owner, *-latch, mode, last-prompt, queue-operation, call-started.

## One model for both

    Project (folder)
      Session   id, harness, title, status, model, branch, start, end, tokens, cost, parent
        Turn    what was asked, status, duration, files changed, failures
          Step  said | thought | ran | edited | read | searched | asked an agent | tool | picture | context | compaction | other
                call and result together: status, exit code, duration, output, diff, child session
        Session (subagents, any depth)

- A step keeps its source (file and byte offset, or database, table and key), so the raw record is one key away.
- An unknown record becomes "other" with its type name. Nothing is dropped in silence.

## Access

- Read only, always. SQLite: mode=ro, a short busy timeout, short transactions, never immutable=1 on a live file. Never write, lock, checkpoint, move or unpack anything inside either folder.
- Which source wins: for Codex the databases for the list and for finished items, the rollout for whatever they don't have. If a database is missing, locked or has unknown columns, the rollouts alone must do. For Claude the files.
- Never open auth.json, *.key, .credentials.json, settings*.json, config.toml, .claude.json, or the logs databases.
- What ct keeps (catalog, unpacked copies if any, marks and notes) lives in ct's own cache and config folders, 0600.
- Nothing leaves the machine.
