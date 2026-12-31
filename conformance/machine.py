"""A made-up machine: a home folder with sessions from every harness, and what the Python finds and reads there.

  HOME=DIR TZ=America/New_York python3 conformance/machine.py SEED COUNT [clean]    DIR is a new, empty folder

With "clean" nothing in the databases is damaged.

fixtures/machine.jsonl is seed 7 with a count of 4.

It prints JSON lines. First come the files, with enough to make them again somewhere else (a database as SQL),
then what the Python answered. A path starts with ~ for the home folder.
"""
import hashlib
import json
import os
import pathlib
import random
import sqlite3
import sys

os.environ["COMMONTRACES_GITLEAKS"] = "off"  # conformance/gitleaks.py is about that
import generate as g
from ops import ct

HOME = pathlib.Path(ct.HOME)
CLEAN = sys.argv[3:] == ["clean"]
OPENCODE_1 = """create table session (id text primary key, parent_id text, title text, time_updated integer, directory text);
create table message (id text primary key, session_id text, time_created integer, data text);
create table part (id text primary key, message_id text, session_id text, data text);"""
OPENCODE_2 = """create table session_v2 (id text primary key, parent_id text, title text, time_updated integer, directory text);
create table session_message (id text primary key, session_id text, type text, seq integer, data text);
create table session_part (message_id text, session_id text, ordinal integer, data text);"""
GOOSE = """create table sessions (id text primary key, name text, session_type text, working_dir text, updated_at timestamp, model_config_json text);
create table messages (id integer primary key autoincrement, session_id text, role text, content_json text, created_timestamp integer, metadata_json text);"""
AGY = """create table trajectory_meta (trajectory_id text primary key, cascade_id text);
create table steps (idx integer primary key, step_type integer, status integer, step_payload blob);
create table gen_metadata (idx integer primary key, data blob, size integer);
create table executor_metadata (idx integer primary key, data blob);
create table parent_references (idx integer primary key, data blob);
create table trajectory_metadata_blob (id text primary key, data blob);"""


def out(line):
    print(json.dumps(line))


def tilde(p):
    return "~" + str(p)[len(str(HOME)):]


def stamp(r, p):
    t = 1_790_000_000 + r.randint(0, 9_000_000)
    os.utime(p, (t, t))
    return t


def put(r, path, body):
    p = HOME / path
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(body, encoding="utf-8", newline="")
    out({"file": tilde(p), "text": body, "mtime": stamp(r, p)})


def database(r, path, schema, rows):
    p = HOME / path
    p.parent.mkdir(parents=True, exist_ok=True)
    db = sqlite3.connect(p)
    db.executescript(schema)
    for table, *values in rows:
        db.execute(f"insert into {table} values ({','.join('?' * len(values))})", values)
    db.commit()
    sql = "\n".join(db.iterdump())
    db.close()
    out({"file": tilde(p), "sql": sql, "mtime": stamp(r, p)})


def js(r, doc, bad=0.12):
    """A document as a column holds it, sometimes with something wrong in it."""
    while r.random() < bad and not CLEAN:
        doc = g.damage(r, doc)
    s = json.dumps(doc, ensure_ascii=r.random() < 0.5)
    return s[:-2] if r.random() < 0.01 and not CLEAN else s


def when(r):
    return r.choice([1766100000000 + r.randint(0, 10 ** 9), 1766100000 + r.randint(0, 10 ** 6), 1766100000.25, None])


def folder(r):
    return r.choice(["/home/maren/oss/tool", "/home/maren/work", "/home/maren/oss/x", "", None, "/x y/\u00e9"])


def title(r):
    return r.choice(["Fix tests", "", None, g.text(r, 3)])


def state(r):
    status = r.choice(["completed", "completed", "error", "running", None])
    s = {"status": status, "input": g.args(r)}
    if r.random() < 0.6:
        s["output"] = r.choice([g.text(r), None, 3])
    else:
        s["content"] = g.content(r)
    if r.random() < 0.3:
        s["attachments"] = [dict(zip(("mime", "url"), ("image/png", "data:image/png;base64," + g.picture(r)[1])), type="file")]
    s["error"] = r.choice([g.text(r, 2), {"message": g.text(r, 2)}, None, {}])
    return s


def file_part(r):
    mime, b = g.picture(r)
    return r.choice([{"type": "file", "mime": mime, "filename": "a.png", "url": f"data:{mime};base64,{b}"},
                     {"type": "file", "mime": mime, "url": "file:///x/a.png"}, {"type": "file", "name": "n.txt", "uri": "file:///n.txt"}])


def opencode_1(r):
    rows = []
    for s in range(r.randint(1, 4)):
        sid = f"ses_{s}"
        rows.append(("session", sid, r.choice([None, None, "", "ses_0"]), title(r), when(r), folder(r)))
        for m in range(r.randint(0, 6)):
            mid = f"msg_{s}_{m}"
            rows.append(("message", mid, sid, r.randint(1, 5), js(r, {"role": r.choice(["user", "assistant", "assistant", "x"]), "modelID": r.choice(g.MODELS)})))
            for p in range(r.randint(0, 5)):
                part = r.choice([lambda: {"type": "text", "text": g.text(r), **({"ignored": True} if r.random() < 0.2 else {})}, lambda: file_part(r),
                                 lambda: {"type": "agent", "name": "helper"}, lambda: {"type": "subtask", "prompt": g.text(r)}, lambda: {"type": "step-start"},
                                 lambda: {"type": "reasoning", "text": g.text(r)}, lambda: {"type": "tool", "callID": f"c{p}", "tool": "bash", "state": state(r)}])()
                rows.append(("part", f"prt_{s}_{m}_{p}", mid, sid, js(r, part)))
    return OPENCODE_1, rows


def opencode_2(r):
    rows = []
    for s in range(r.randint(1, 3)):
        sid = f"ses_{s}"
        rows.append(("session_v2", sid, r.choice([None, None, "ses_0"]), title(r), when(r), folder(r)))
        for m in range(r.randint(0, 7)):
            kind = r.choice(["user", "user", "synthetic", "skill", "system", "shell", "assistant", "assistant", "assistant", "agent-switched"])
            blocks = [r.choice([lambda: {"type": "text", "text": g.text(r)}, lambda: {"type": "reasoning", "text": g.text(r)},
                                lambda: {"type": "tool", "id": f"c{m}", "name": "read", "state": state(r)}])() for _ in range(r.randint(0, 4))]
            d = {"text": g.text(r)}
            if kind == "user" and r.random() < 0.4:
                d["files"] = [file_part(r) for _ in range(r.randint(0, 2))]
            if kind == "shell":
                d = {"command": "ls", "output": r.choice([g.text(r), {"output": g.text(r)}, None])}
            if kind == "assistant":
                d = {"model": r.choice([{"id": "gpt-x"}, "gpt-y", None]), "content": blocks}
                if r.random() < 0.3:
                    d.pop("content")
                    rows += [("session_part", f"m_{s}_{m}", sid, i, js(r, b)) for i, b in enumerate(blocks)]
            rows.append(("session_message", f"m_{s}_{m}", sid, kind, m, js(r, d)))
    return OPENCODE_2, rows


def goose(r):
    rows, n = [], 0
    for s in range(r.randint(1, 4)):
        sid = f"20261219_{s}"
        rows.append(("sessions", sid, title(r), r.choice(["user", "user", "sub_agent", "hidden", None]), folder(r),
                     r.choice(["2026-12-19 10:00:00", "2026-12-19T10:00:00.25Z", "2026-12-19 10:00:00+05:30", "soon", None]), js(r, {"model_name": r.choice(g.MODELS)})))
        for _ in range(r.randint(0, 7)):
            n += 1
            blocks = [r.choice([
                lambda: {"type": "text", "text": g.text(r)}, lambda: {"type": "thinking", "thinking": g.text(r)}, lambda: {"type": "redactedThinking", "data": "x"},
                lambda: dict(zip(("type", "mimeType", "data"), ("image", *g.picture(r)))), lambda: {"type": "document", "name": r.choice(["a.pdf", None]), "mimeType": "application/pdf"},
                lambda: {"type": "toolRequest", "id": f"t{n}", "toolCall": {"status": r.choice(["success", "error"]), "value": {"name": "sh", "arguments": g.args(r)}}},
                lambda: {"type": "toolResponse", "id": f"t{n - 1}", "toolResult": r.choice([
                    {"status": "success", "value": {"content": g.content(r)}}, {"status": "success", "value": g.content(r)}, {"status": "error", "error": g.text(r, 3)}, g.text(r, 2)])},
            ])() for _ in range(r.randint(0, 4))]
            meta = r.choice(["{}", '{"agentVisible": true}', '{"agentVisible": false}', None, "[]"])
            rows.append(("messages", n, sid, r.choice(["user", "assistant", "assistant"]), js(r, blocks), r.randint(1, 4), meta))
    return GOOSE, rows


def cursor(r):
    rows = []
    for s in range(r.randint(1, 4)):
        bubbles = []
        for b in range(r.randint(0, 7)):
            d = {"bubbleId": f"b{b}", "type": r.choice([1, 2, 2, 2, 3]), "text": r.choice(["", g.text(r)])}
            if d["type"] == 2 and r.random() < 0.4:
                d["thinking"] = r.choice([{"text": g.text(r)}, g.text(r), None])
            if d["type"] == 2 and r.random() < 0.5:
                d["toolFormerData"] = {"name": r.choice(["read_file", ""]), "toolCallId": r.choice([f"tc{b}", None]), "status": r.choice(["completed", None]), "rawArgs": r.choice([None, g.args(r)]),
                                       "params": g.args(r), "result": r.choice([None, "", g.text(r), json.dumps({"contents": g.text(r)}), json.dumps(g.content(r)), "{x"])}
            if r.random() < 0.3:
                d["modelInfo"] = {"modelName": r.choice(g.MODELS)}
            bubbles.append(d)
        chat = {"name": title(r), "lastUpdatedAt": when(r), "createdAt": r.choice([None, 1766100000000, "2026-12-19T10:00:00Z"]), "modelConfig": r.choice([None, {"modelName": "claude-z"}])}
        if r.random() < 0.3:
            chat["conversation"] = bubbles
        else:
            chat["fullConversationHeadersOnly"] = [{"bubbleId": b["bubbleId"], "type": b["type"]} for b in bubbles]
            rows += [("cursorDiskKV", f"bubbleId:c{s}:{b['bubbleId']}", js(r, b).encode()) for b in bubbles]
        rows.append(("cursorDiskKV", f"composerData:c{s}", js(r, chat, 0.05)))
    return "create table cursorDiskKV (key text unique on conflict replace, value blob);", rows


def pb(*fields):
    """A protobuf message from (field number, value) pairs."""
    def varint(n):
        b = b""
        while n > 127:
            b, n = b + bytes([n & 127 | 128]), n >> 7
        return b + bytes([n])
    buf = b""
    for num, val in fields:
        if isinstance(val, int):
            buf += varint(num << 3) + varint(val)
        else:
            val = val.encode() if isinstance(val, str) else val
            buf += varint(num << 3 | 2) + varint(len(val)) + val
    return buf


def cursor_cli(r):
    blobs, ids, rows = [], [], []
    for i in range(r.randint(1, 7)):
        said = {"type": "text", "text": r.choice([g.text(r), f"<user_info>x</user_info>\n<user_query>\n{g.text(r)}\n</user_query> <user_query>b</user_query>"])}
        m = r.choice([
            lambda: {"role": "system", "content": "You are an agent"}, lambda: {"role": "user", "content": [said, g.block_picture(r)][:r.randint(1, 2)]}, lambda: {"role": "user", "content": g.text(r)},
            lambda: {"role": "assistant", "content": [{"type": "reasoning", "text": g.text(r)}, {"type": "redacted-reasoning"}, {"type": "text", "text": g.text(r)},
                                                      {"type": "tool-call", "toolCallId": f"x{i}", "toolName": "edit", r.choice(["args", "input"]): g.args(r)}][r.randint(0, 2):]},
            lambda: {"role": "tool", "content": [{"type": "tool-result", "toolCallId": f"x{i - 1}", r.choice(["result", "output"]): r.choice([g.text(r), {"value": g.text(r)}, g.content(r), None])}]},
        ])()
        if r.random() < 0.05:
            m["providerOptions"] = {"cursor": {"isSummary": True}}
        data = js(r, m).encode()
        ids.append(hashlib.sha256(data).digest())
        blobs.append((ids[-1].hex(), data))
    cut = r.randint(0, len(ids))
    roots = [ids[:cut], ids[cut // 2:]] + ([[b"x" * 32]] if r.random() < 0.2 else [])
    rows += [("blobs", h, d) for h, d in dict(blobs).items()]
    rows += [("blobs", f"r{i}", pb(*((1, h) for h in ids_), (26, 1766100000))) for i, ids_ in enumerate(roots)]
    rows.append(("blobs", "junk", b"\xff\xff\x01"))
    meta = json.dumps({"name": title(r), "lastUsedModel": r.choice(g.MODELS)}).encode().hex()
    rows.append(("meta", "0", meta if r.random() < 0.95 else "zz"))
    return "create table meta (key text primary key, value text); create table blobs (id text primary key, data blob);", rows


def antigravity(r, name):
    raw = g.PNG + r.randbytes(9)
    sha = hashlib.sha256(raw).hexdigest()
    cas = HOME / f".gemini/antigravity-cli/media_cas/cas/{sha[:2]}/{sha}.png"
    cas.parent.mkdir(parents=True, exist_ok=True)
    cas.write_bytes(raw)
    out({"file": tilde(cas), "bytes": raw.hex(), "mtime": stamp(r, cas)})

    def media():
        return r.choice([pb((1, "image/png"), (2, g.PNG + r.randbytes(5))), pb((1, "application/pdf"), (2, b"%PDF")), pb((1, "image/png"), (23, pb((1, sha.upper())))),
                         pb((1, "image/png"), (23, pb((1, "0" * 64))), (25, "/nonexistent/a.png")), pb((5, "/nonexistent/%41.png"))])

    def step(kind, body, call="", status=3, error=""):
        md = pb((1, pb((1, 1797753388))), (12, r.choice(["turn-1", "turn-2"]))) + (pb((4, pb((1, call), (2, "a_tool")))) if call else b"")
        return kind, status, pb((1, kind), (4, status), (5, md)) + body + (pb((31, pb((r.randint(1, 3), error)))) if error else b"")

    def some_media(k):
        return b"".join(pb((k, media())) for _ in range(r.choice([0, 0, 1, 2])))
    def note(r):
        return pb((3, r.choice(["the-parent", "kid"])), (4, r.choice(["", g.text(r)])))
    steps, parent = [], r.choice(["", "", "", "the-parent"])
    for i in range(r.randint(0, 8)):
        steps.append(r.choice([
            lambda: step(14, pb((19, pb(r.choice([(2, g.text(r)), (1, g.text(r)), (3, pb((1, g.text(r))))])) + some_media(9) + (pb((5, b"x")) if r.random() < 0.1 else b"")))),
            lambda: step(15, pb((20, pb((r.choice([1, 8]), g.text(r)), (r.choice([3, 16]), r.choice(["", g.text(r) + "\n"])), *([(5, r.choice([0, 1, b"sig"]))] if r.random() < 0.3 else []))
                                 + (pb((7, pb((1, f"c{i}"), (2, "ls"), (r.choice([3, 4]), json.dumps(g.args(r)))))) if r.random() < 0.6 else b"") + some_media(20)))),
            lambda: step(132, pb((140, pb((1, b"x"), (2, pb((1, g.text(r))) + some_media(4))))), f"c{i - 1}", r.choice([3, 6, 7, 12]), r.choice(["", "", g.text(r, 2)])),
            lambda: step(132, b"", f"c{i - 1}", r.choice([3, 6, 7, 12, 1])),
            lambda: step(23, pb((30, pb((5, r.choice(["", g.text(r)])), (10, "x"))))),
            lambda: step(101, pb((114, pb((1, "x"), (2, pb((1, r.choice(["", "Task done"])))), (4, note(r))) + some_media(6)))),
            lambda: (99, None, b"\x07\x07"), lambda: (15, 3, None),
        ])())
    where = r.choice(["file:///home/maren/my%20tool", "file:///home/maren/x", "/plain", ""])
    meta = pb((1, pb((1, where)))) + (pb((7, where)) if r.random() < 0.7 else b"") + (pb((5, parent), (17, 1)) if parent else b"")
    rows = [("trajectory_metadata_blob", "main", meta), ("trajectory_meta", "t", name)] + [("steps", i, *s) for i, s in enumerate(steps)]
    if r.random() < 0.7:
        rows.append(("executor_metadata", 0, pb((9, "turn-1"), (10, pb((1, pb((28, "gemini-x"))))))))
    if r.random() < 0.7:
        rows.append(("gen_metadata", 0, pb((1, pb((19, "gemini-y")))), 0))
    if r.random() < 0.1:
        rows.append(("parent_references", 0, b"x"))
    return AGY, rows


def files(r):
    """Text sessions where each harness keeps them, and some files that aren't sessions."""
    yield from ((p.format(i=i), m) for i in range(2) for p, m in [
        (".claude/projects/-home-maren-p{i}/s.jsonl", g.claude), (".claude/projects/-home-maren-p{i}/s/subagents/agent-1.jsonl", g.claude), (".claude/projects/.hidden/s{i}.jsonl", g.claude),
        (".codex/sessions/2026/12/0{i}/r.jsonl", g.codex), (".codex/archived_sessions/a{i}.jsonl", g.codex), (".qwen/projects/p/chats/{i}.jsonl", g.qwen), (".pi/agent/sessions/x/{i}.jsonl", g.pi),
        (".factory/sessions/{i}.jsonl", g.pi), (".copilot/session-state/a/{i}.jsonl", g.copilot), (".gemini/tmp/h/chats/{i}.jsonl", g.gemini_log),
        (".gemini/tmp/h/chats/{i}.json", lambda r: {"sessionId": "x", "messages": g.gemini_messages(r)}), (".gemini/tmp/h/deep/chats/{i}.json", g.claude), (".continue/sessions/{i}.json", g.cont),
        (".cline/data/tasks/{i}/api_conversation_history.json", g.cline), (".config/Code/User/globalStorage/kilocode.kilo-code/tasks/{i}/api_conversation_history.json", g.cline),
        (".claude/projects/-home-maren-p{i}/notes.txt", g.claude), (".claude/projects/.s{i}.jsonl", g.claude)])


def ask(op, args, f):
    case = {"op": op, "args": args}
    try:
        case["ok"] = f()
        json.dumps(case["ok"])
    except (ValueError, TypeError, AttributeError, KeyError, IndexError, sqlite3.Error):
        case.pop("ok", None)
        case["err"] = "!"
    out(case)


def read(ref):
    harness, model, msgs, name = ct.from_sqlite(ref)
    name = str(name)  # ct shows a title that is a number as text
    return {"harness": harness, "model": model, "title": name, "sts": ct.to_sts(harness, model, msgs, name), "sha": ct.msgs_sha(msgs)}


def prep(ref):
    try:
        text, red, harness = ct.prep(ref, False)
    except SystemExit as e:
        raise ValueError(str(e))
    head, _, rest = text.partition("\n")
    head = json.loads(head)
    head.pop("id")  # it is random
    taken = [[x["placeholder"], x["value"], x["kind"], x["times"]] for x in red.replaced()]
    return {"harness": harness, "head": json.dumps(head, ensure_ascii=False), "rows": rest, "taken": taken, "left": sorted({h["line"] for h in ct.scan_secrets(text)})}


def main(seed, count):
    r = random.Random(seed)
    for path, make in files(r):
        doc = make(r)
        put(r, path, "\n".join(json.dumps(x) for x in doc) if path.endswith("l") else json.dumps(doc))
    put(r, ".claude/projects/x/tiny.jsonl", "{}")
    put(r, ".cursor/chats/a/b/store.db", "not a database, but longer than two hundred characters " * 9)
    database(r, ".config/Cursor/User/globalStorage/state.vscdb", *cursor(r))
    for i in range(count):
        database(r, f".local/share/opencode/opencode-{i}.db", *r.choice([opencode_1, opencode_2])(r))
        database(r, f".cursor/chats/h{i}/c/store.db", *cursor_cli(r))
        database(r, f".gemini/antigravity-cli/conversations/c{i}.db", *antigravity(r, f"c{i}"))
        # Goose and Cursor have one database each, so the others are read without being found
        database(r, f"other/goose{i}.db", *goose(r))
        database(r, f"other/cursor{i}.db", *cursor(r))
    database(r, ".local/share/goose/sessions/sessions.db", *goose(r))
    for sub in (False, True):
        found = [[h, tilde(p), None if h in ("cursor-cli", "antigravity") else size, t] for h, p, size, t in ct.discover(sub, with_time=True)]
        out({"op": "discover", "args": [sub], "ok": sorted(found)})
    refs = [p for _, p, _, _ in ct.discover(True, with_time=True)]
    rows = "\r\n".join(json.dumps(x, ensure_ascii=False) for x in next(make for path, make in files(r) if path.startswith(".claude") and path.endswith("l"))(r))
    put(r, "other.crlf.jsonl", rows.replace(" ", "\r", 3) + "\r\n")
    raw = rows.encode().replace(b"e", b"\xe9\xff", 3)
    (HOME / "other.bytes.jsonl").write_bytes(raw)
    out({"file": "~/other.bytes.jsonl", "bytes": raw.hex(), "mtime": stamp(r, HOME / "other.bytes.jsonl")})
    refs += [str(HOME / "other.crlf.jsonl"), str(HOME / "other.bytes.jsonl")]
    for db in sorted((HOME / "other").iterdir()):
        listed = ct.SQLITE[ct.sqlite_harness(str(db))][0](str(db), True)
        out({"op": "listed", "args": [tilde(db)], "ok": [[t, i, str(name), size] for t, i, name, size in listed]})
        refs += [f"{db}#{x[1]}" for x in listed] + [str(db), f"{db}#nope"]
    for ref in refs:
        ask("folder", [tilde(ref)], lambda: (lambda f: f and f.replace(str(HOME), "~"))(ct.session_folder(ref)))
        if ct._is_sqlite(ref):
            ask("read", [tilde(ref)], lambda: read(ref))
        ask("prep", [tilde(ref)], lambda: prep(ref))
    names = ["~/oss", "~", "/home/maren", "/home/maren/", "/home/*/oss", "*tool", "/home/[a-m]*", "/home/[!m]*", "/home/[maren", "/home/maren/../maren/oss", "/", "", ".", "[]x]*", "*", "/home/maren/oss/t??l"]
    for f in ("/home/maren/oss/tool", str(HOME / "oss/x"), "/home/marenx", "/", "x", "]y/z", "/home/[maren/a"):
        for n in names:
            ask("folder_matches", [f.replace(str(HOME), "~"), n], lambda: ct.folder_matches(f, n))
    for n in ("claude", "Gemini ", "droid", "cli", "c", "", "code", "open"):
        ask("agent_matches", [n], lambda: [h for h in [*ct.SOURCES, *ct.SQLITE_SOURCES] if ct.agent_matches(h, n)])
    for s in ("2026-12-01", "2026-3-8", "2026-12-01 10:30", "2026-12-01T10:30:15.5", "2026-12-01T10:30:00Z", "2026-12-01T10:30:00+05:30", " 2026-11-01 "):
        for end in (False, True):
            ask("parse_when", [s, end], lambda: ct.parse_when(s, end))


if __name__ == "__main__":
    main(int(sys.argv[1]), int(sys.argv[2]))
