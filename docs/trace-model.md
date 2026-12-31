# Where traces live, and how ct reads them

Structure only. Names with a number in them (state_5.sqlite) change between versions: take the highest number, and check the columns before using them.

## Codex, ~/.codex

| What | Where | Use it for |
|---|---|---|
| Thread list | state_5.sqlite, table threads | id, title, name, cwd, model, effort, tokens_used, git branch, archived, created and updated, thread_source (user, subagent), first_user_message |
| Who started whom | state_5.sqlite, thread_spawn_edges | parent_thread_id, child_thread_id |
| Turns | thread_history_1.sqlite, thread_turns | status (completed, failed, interrupted, inProgress), start, end, duration, first and last item, byte offset in the rollout |
| Items, ready to draw | thread_history_1.sqlite, thread_items | item_json by item_type, indexed on (thread_id, rollout_ordinal). The last 100 of a very long thread: 4.2 ms |
| Raw log | sessions/Y/M/D/rollout-*.jsonl and .jsonl.zst, archived_sessions/ | the source. Needed where there are no items, for token counts, world state and compaction, and to follow a live thread before the database has it |
| The rest | session_index.jsonl (names), history.jsonl (prompts typed), goals_1.sqlite, memories_1.sqlite, generated_images/ | names, goals, pictures |

- **Most rollouts are only there as .jsonl.zst**, while threads.rollout_path still says .jsonl. ct reads none of them today.
- Unpacking: the median file 28 ms, the 95th percentile 15 ms (14.5 MB out), the largest (291 MB to 512 MB) 0.4 s. The zstd program, one run each.
- Item types, most first: reasoning, commandExecution (command, cwd, aggregatedOutput, exitCode, durationMs), agentMessage, subAgentActivity (agentThreadId), imageView, collabAgentToolCall (prompt, model, receiverThreadIds), fileChange (changes), mcpToolCall (server, tool, arguments, result, error, durationMs), userMessage, webSearch, functionCallOutput, sleep, contextCompaction, imageGeneration, enteredReviewMode and exitedReviewMode, dynamicToolCall.
- In the raw log the same items are event_msg/item_completed. view.rs skips every event_msg, so exit codes, durations, diffs and subagents are lost.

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
