"""Sessions and strings made up from a seed, in every format the converters read. Nothing here is anybody's:
the keys only have the shape of keys."""
import base64
import json
import random
import string

ALNUM = string.ascii_letters + string.digits
PNG = b"\x89PNG\r\n\x1a\n"


def run(r, chars, lo, hi):
    return "".join(r.choice(chars) for _ in range(r.randint(lo, hi)))


def secret(r):
    """Something a rule may or may not take: lengths go either side of each limit."""
    b64 = ALNUM + "+/="
    tok = ALNUM + "_-"
    body = "\n".join(run(r, b64, 14, 64) for _ in range(r.randint(1, 5)))
    return r.choice([
        lambda: "AKIA" + run(r, string.ascii_uppercase + string.digits, 15, 17),
        lambda: "sk-ant-" + run(r, tok, 18, 40),
        lambda: r.choice(["sk-", "sk-proj-", "sk-svcacct-"]) + run(r, tok, 30, 50),
        lambda: r.choice(["ghp_", "gho_", "ghx_"]) + run(r, ALNUM, 34, 40),
        lambda: "github_pat_" + run(r, ALNUM + "_", 38, 60),
        lambda: "glpat-" + run(r, tok, 18, 24),
        lambda: r.choice(["xoxb-", "xoxz-"]) + run(r, ALNUM + "-", 8, 20),
        lambda: "https://hooks.slack.com/services/" + run(r, ALNUM + "/", 18, 44),
        lambda: "AIza" + run(r, tok, 33, 37),
        lambda: r.choice(["sk_live_", "rk_test_", "sk_prod_"]) + run(r, ALNUM, 18, 26),
        lambda: "hf_" + run(r, ALNUM, 28, 36),
        lambda: "npm_" + run(r, ALNUM, 35, 38),
        lambda: "eyJ" + run(r, tok, 8, 30) + ".eyJ" + run(r, tok, 8, 30) + "." + run(r, tok, 8, 30),
        lambda: r.choice(["Bearer", "bearer", "BEARER"]) + r.choice([" ", "\t", "\u00a0", "\x1c", ""]) + run(r, tok + ".~+/=", 18, 40),
        lambda: r.choice(["postgres", "https", "x"]) + "://" + run(r, ALNUM, 1, 8) + ":" + run(r, ALNUM + "!$", 2, 14) + "@db.internal",
        lambda: r.choice(["api_key", "API-KEY", "secret", "TOKEN", "password", "passwd", "ACCESS_KEY", "AUTH", "client_secret"])
        + r.choice(["=", ": ", '": "', '\\": \\"', " = '", "\u2003=\u2003"]) + run(r, tok + "./+=", 14, 40),
        lambda: "Set-Cookie: sid=" + run(r, ALNUM + "%\u00e9\u0661", 10, 30) + "; Path=/",
        lambda: "https://x.dev/a?X-Amz-Signature=" + run(r, "0123456789abcdef", 10, 64) + "&token=" + run(r, ALNUM, 10, 20),
        lambda: '<meta name="csrf-token" content="' + run(r, ALNUM, 10, 40) + '">',
        lambda: "-----BEGIN RSA PRIVATE KEY-----\n" + body + r.choice(["\n-----END RSA PRIVATE KEY-----", "", "\n-----BEGIN X-----"]),
        lambda: "-----BEGIN PRIVATE KEY-----\n" + "\n".join(f"{i:3d}  " + run(r, b64, 15, 40) for i in range(3)),
        lambda: run(r, ALNUM + "._%+-", 1, 10) + "@" + r.choice(["example.com", "acme.io", "mail.corp.co.uk", "x.y1", "Anthropic.COM"]),
        lambda: r.choice(["+1 ", "", "+44-"]) + r.choice(["(415) 555-0182", "415-555-0182", "415.555.0182", "\u0664\u0661\u0665 555 0182"]),
        lambda: r.choice(["123-45-6789", "4111 1111 1111 1111", "4111111111111111", "5500-0000-0000-0004", "1111111111111111", "378282246310005"]),
        lambda: ".".join(str(r.randint(0, 260)) for _ in range(4)),
        lambda: r.choice(["/Users/", "/home/", "C:\\Users\\", "c:\\\\Users\\\\"]) + r.choice(["maren", "ubuntu", "Shared", "j", "o.k-x_1"]) + "/src",
    ])()


GLUE = ["", " ", "\n", "\t", ".", "-", "_", "/", "a", "Z", "9", "\u00e9", "\u4e2d", "\u0301", "\u0967", "\u00b2", "\u200d", "\u2028", "\x1f",
        "\u00a0", "\\n", '"', "'", "(", ")", "[", "]", "{", "}", "<", ">", "=", ":", ",", ";", "\U0001f600", "\u2160", "\u203f", "@"]
WORDS = ["fix", "the", "parser", "Ann", "Maren Halvorsen", "Annotate", "[EMAIL_1]", "[SECRET_12]", "/home/[USER_", "R_3]", "[A_B",
         "[image 1]", "[image 2]", "\ue000", "<system-reminder>", "</system-reminder>", "<INSTRUCTIONS>x</INSTRUCTIONS>  y",
         "<environment_context>", "Bash", "user", "token", "secret", "key", "[image left out: x]", "\u00df", "\u0130", "it's", '{"a": 1}', "null"]


def text(r, most=8):
    out = []
    for _ in range(r.randint(0, most)):
        out.append(secret(r) if r.random() < 0.25 else r.choice(WORDS) if r.random() < 0.7 else run(r, ALNUM, 1, 12))
        out.append(r.choice(GLUE) if r.random() < 0.5 else " ")
    if r.random() < 0.01:
        out.append(run(r, ALNUM + "+/", 510, 530))
    return "".join(out)


def scalar(r):
    return r.choice([None, True, False, 0, -1, 7, 1.0, 1.5, 1e16, 1e-7, 123456789012345678901234567890, "", "x", float("inf"), 0.1, -0.0])


def value(r, depth=0):
    k = r.random()
    if depth > 2 or k < 0.5:
        return text(r, 4) if r.random() < 0.6 else scalar(r)
    if k < 0.75:
        return [value(r, depth + 1) for _ in range(r.randint(0, 3))]
    return {r.choice(["api_key", "path", "command", "name", "id", "type", "data", "mimeType", text(r, 1)]): value(r, depth + 1)
            for _ in range(r.randint(0, 4))}


def args(r):
    a = {r.choice(["command", "file_path", "query", "password"]): text(r, 4), "n": scalar(r)}
    k = r.random()
    return a if k < 0.5 else json.dumps(a, ensure_ascii=k < 0.75, separators=r.choice([None, (",", ":")])) if k < 0.9 else text(r, 3)


def picture(r):
    k = r.random()
    raw = r.choice([PNG, b"\xff\xd8\xff", b"GIF89a", b"RIFFxxxxWEBP", b"%PDF-1.4", b""]) + r.randbytes(r.randint(0, 20))
    b = base64.b64encode(raw).decode()
    if k < 0.1:
        b = r.choice(["", "!!!", b[:-1], b + "=", b[:4] + "\n" + b[4:], "AB==CD", "\u00e9", "AAAB", "AB=="])
    mime = r.choice(["image/png", "image/jpeg", "application/pdf", "", "png"])
    return mime, b


def block_picture(r):
    mime, b = picture(r)
    return r.choice([
        {"type": "image", "source": {"type": "base64", "media_type": mime, "data": b}},
        {"type": "input_image", "image_url": f"data:{mime};base64,{b}"},
        {"type": "image_url", "image_url": {"url": f"data:{mime};base64,{b}"}},
        {"type": "image", "data": b, "mimeType": mime},
        {"inlineData": {"mimeType": mime, "data": b}},
        {"type": "image", "source": {"type": "url", "url": "https://x.dev/a.png"}},
        {"type": "file", "filename": "a.pdf", "data": b, "mime": mime},
        {"type": "image", "image": {"__type": "Uint8Array", "hex": r.choice(["89504e47", "8950 4e47", "zz", "895"])}},
    ])


def content(r):
    k = r.random()
    if k < 0.4:
        return text(r)
    if k < 0.45:
        return r.choice([None, "", [], {}, 3, {"text": text(r)}, {"content": [text(r)]}])
    out = []
    for _ in range(r.randint(0, 4)):
        k = r.random()
        out.append({"type": r.choice(["text", "input_text", "output_text"]), "text": text(r)} if k < 0.6 else block_picture(r) if k < 0.85 else
                   text(r, 3) if k < 0.9 else {"type": "x", "content": [{"type": "text", "text": text(r, 3)}]} if k < 0.95 else {"output": text(r, 3)})
    return out


MODELS = ["claude-opus-5-6", "gpt-6", None, "", "gemini-4"]


def claude(r):
    rows = [{"type": "summary", "summary": "x"}]
    mid = 0
    for i in range(r.randint(1, 8)):
        k = r.random()
        if k < 0.4:
            rows.append({"type": "user", "sessionId": "s", "uuid": str(i), "cwd": "/Users/maren/x", "message": {"role": "user", "content": content(r)}})
        elif k < 0.55:
            rows.append({"type": "user", "uuid": str(i), "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": f"t{i - 1}", "content": content(r)}] + ([{"type": "text", "text": text(r)}] if r.random() < 0.3 else [])}})
        elif k < 0.62:
            rows.append({"type": "user", "isMeta": True, "uuid": str(i), "message": {"content": [block_picture(r), {"type": "text", "text": "meta"}]}})
        else:
            mid += r.random() < 0.5
            b = r.choice([{"type": "text", "text": text(r)}, {"type": "thinking", "thinking": text(r)}, {"type": "redacted_thinking", "data": "x"},
                          {"type": "tool_use", "id": f"t{i}", "name": r.choice(["Bash", "Read"]), "input": args(r)}])
            rows.append({"type": "assistant", "uuid": str(i), "message": {"id": f"m{mid}", "role": "assistant", "model": r.choice(MODELS), "content": [b]}})
    return rows


def codex(r):
    rows = [{"type": "session_meta", "payload": {"cwd": "/home/maren/x"}}, {"type": "turn_context", "payload": {"model": r.choice(MODELS)}}]
    for i in range(r.randint(1, 8)):
        p = r.choice([
            lambda: {"type": "message", "role": r.choice(["user", "assistant", "developer", "system"]), "content": content(r)},
            lambda: {"type": "reasoning", "summary": r.choice([[], [{"type": "summary_text", "text": text(r)}]]), "encrypted_content": "x"},
            lambda: {"type": "function_call", "call_id": f"c{i}", "name": "shell", "arguments": args(r)},
            lambda: {"type": "custom_tool_call", "call_id": f"c{i}", "name": "apply_patch", "input": text(r)},
            lambda: {"type": "local_shell_call", "id": f"c{i}", "action": {"command": ["ls", text(r, 2)]}},
            lambda: {"type": "function_call_output", "call_id": f"c{i}", "output": r.choice([text(r), {"content": content(r)}, content(r)])},
            lambda: {"type": "image_generation_call", "result": picture(r)[1]},
        ])()
        row = {"type": "response_item", "payload": p}
        if r.random() < 0.1:
            row["images"] = [1]
        rows.append(row)
        if r.random() < 0.2:
            rows.append({"type": "event_msg", "payload": {"type": "agent_message", "message": "x"}})
    return rows


def copilot(r):
    rows = [{"type": "session.start", "data": {"x": 1}}]
    if r.random() < 0.4:
        mime, b = picture(r)
        rows.append({"type": "session.binary_asset", "data": {"assetId": "a1", "data": b, "mimeType": mime}})
    for i in range(r.randint(1, 7)):
        rows.append(r.choice([
            lambda: {"type": "user.message", "data": {"content": text(r), "attachments": r.choice([None, [{"type": "image", "assetId": "a1"}], [block_picture(r)]])}},
            lambda: {"type": "assistant.message", "data": {"content": text(r), "model": r.choice(MODELS), "reasoningText": r.choice([None, text(r)]),
                                                           "toolRequests": [{"toolCallId": f"c{i}", "name": "bash", "arguments": args(r)}][:r.randint(0, 1)]}},
            lambda: {"type": "tool.execution_complete", "data": {"toolCallId": f"c{i}", "result": r.choice([{"content": text(r)}, {"contents": [block_picture(r)] * 2}, None, text(r)]),
                                                                 "error": r.choice([None, {"message": "no"}])}},
        ])())
    return rows


def parts(r):
    out = []
    for _ in range(r.randint(0, 4)):
        out.append(r.choice([
            lambda: {"text": text(r)}, lambda: {"text": text(r), "thought": True}, lambda: block_picture(r),
            lambda: {"functionCall": {"id": "f", "name": "run", "args": args(r)}},
            lambda: {"functionResponse": {"id": "f", "response": r.choice([{"output": text(r)}, {"output": args(r)}, {"error": "x"}, text(r), None]),
                                          "parts": r.choice([None, [block_picture(r)]])}},
        ])())
    return out


def qwen(r):
    return [{"type": r.choice(["user", "assistant", "tool_result", "system"]), "model": r.choice(MODELS), "subtype": r.choice([None, None, "mid_turn_user_message", "x"]),
             "message": {"role": r.choice(["user", "model"]), "parts": parts(r)}, **({"isSidechain": True} if r.random() < 0.1 else {})} for _ in range(r.randint(1, 7))]


def gemini_messages(r):
    out = []
    for i in range(r.randint(1, 6)):
        if r.random() < 0.4:
            out.append({"id": f"g{i}", "type": "user", "content": content(r)})
        else:
            out.append({"id": f"g{i}", "type": "gemini", "model": r.choice(MODELS), "content": content(r),
                        "thoughts": r.choice([None, [{"subject": text(r, 2), "description": r.choice([text(r, 2), None, 3])}]]),
                        "toolCalls": [{"id": f"c{i}", "name": "ls", "args": args(r), "result": r.choice([
                            None, text(r), [{"functionResponse": {"response": {"output": text(r)}, "parts": [block_picture(r)]}}, {"text": "x"}, 3]])}][:r.randint(0, 1)]})
    return out


def gemini_log(r):
    rows = [{"sessionId": "x", "projectHash": "h"}] + gemini_messages(r)
    if r.random() < 0.5:
        rows.append({"$patch": {"updates": [{"id": "g0", "content": text(r), "x": 1}], "removeIds": r.choice([[], ["g1"]])}})
        rows.append({"id": "g1", "type": "user", "content": text(r)})
    return rows


def pi(r):
    rows, last = [{"type": "session", "id": "s", "cwd": "/home/maren"}], None
    for i in range(r.randint(1, 9)):
        role = r.choice(["user", "assistant", "toolResult", "assistant"])
        k = r.random()
        c = content(r)
        if role == "assistant" and isinstance(c, list):
            c += [{"type": "thinking", "thinking": text(r)}, {"type": "toolCall", "id": f"c{i}", "name": "bash", "arguments": args(r)}][:r.randint(0, 2)]
        row = {"type": "message", "id": f"r{i}", "parentId": last if r.random() < 0.85 else r.choice([None, "r0"]),
               "message": {"role": role, "content": c, "model": r.choice(MODELS), "toolCallId": f"c{i - 1}"}}
        if k < 0.1:
            row = {"type": r.choice(["compaction", "branch_summary"]), "id": f"r{i}", "parentId": last, "summary": text(r)}
        rows.append(row)
        last = f"r{i}"
    return rows


def sts(r):
    rows = [{"type": "session", "harness": r.choice(["codex", "", None, "claude-code"]), "id": "x", "name": text(r, 2), "model": r.choice(MODELS)}]
    n = 0
    for i in range(r.randint(1, 8)):
        role = r.choice(["user", "assistant", "tool", "system"])
        m = {"role": role, "content": text(r)}
        if r.random() < 0.3:
            m["attachments"] = [{"type": t, "data": b} for t, b in (picture(r) for _ in range(r.randint(1, 3)))]
            for _ in m["attachments"]:
                n += 1
                m["content"] += f" [image {n}]"
        if role == "assistant":
            m["reasoningContent"] = r.choice(["", text(r), "[reasoning]"])
            m["toolCalls"] = [{"id": f"c{i}", "function": {"name": "Bash", "arguments": json.dumps(args(r))}}][:r.randint(0, 1)]
        rows.append({"type": "message", "message": m})
    return rows


def openai(r):
    return [{"role": r.choice(["user", "assistant", "system", "tool", "function", "developer"]), "content": content(r),
             "reasoning_content": r.choice([None, text(r)]), "tool_call_id": r.choice([None, "c"]),
             "tool_calls": r.choice([None, [{"id": "c", "function": {"name": "f", "arguments": args(r)}}, {"id": "d"}]])} for _ in range(r.randint(1, 6))]


def cont(r):
    return {"chatModelTitle": r.choice(MODELS), "history": [
        r.choice([None, {"message": {"role": r.choice(["user", "assistant", "tool", "thinking"]), "content": content(r), "toolCallId": "c",
                                     "toolCalls": r.choice([None, [{"id": "c", "function": {"name": "f", "arguments": args(r)}}]])}}]) for _ in range(r.randint(1, 6))]}


def cline(r):
    return [{"role": "user", "content": content(r)}, {"role": "assistant", "content": [{"type": "tool_use", "id": "t", "name": "x", "input": args(r)}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t", "content": content(r)}, {"type": "text", "text": text(r)}]}]


def damage(r, doc):
    """Put something of another type somewhere, or take a key out."""
    spots = []

    def walk(o):
        if isinstance(o, dict):
            spots.extend((o, k) for k in o)
            for v in o.values():
                walk(v)
        elif isinstance(o, list):
            spots.extend((o, i) for i in range(len(o)))
            for v in o:
                walk(v)
    walk(doc)
    if spots:
        o, k = r.choice(spots)
        if isinstance(o, dict) and r.random() < 0.3:
            del o[k]
        else:
            o[k] = value(r)
    return doc


JSONL = [claude, codex, copilot, qwen, gemini_log, pi, sts, openai]
WHOLE = [lambda r: {"sessionId": "x", "messages": gemini_messages(r)}, lambda r: {"messages": openai(r)}, openai, cont, cline]


def session(r, bad=0.15):
    k = r.random()
    make = r.choice(JSONL) if k < 0.75 else r.choice(WHOLE)
    doc = make(r)
    while r.random() < bad:
        doc = damage(r, doc)
    ascii_ = r.random() < 0.5
    if k < 0.75:
        raw = "\n".join(json.dumps(x, ensure_ascii=ascii_) for x in doc) + r.choice(["\n", "", "\n\n"])
    else:
        raw = json.dumps(doc, ensure_ascii=ascii_, indent=r.choice([None, 1]))
    if r.random() < 0.05:
        raw = raw[:r.randint(0, len(raw))]
    if r.random() < 0.02:
        raw = raw.replace('"', '"\\ud83d', 9)
    return raw


def json_text(r):
    s = json.dumps(value(r), ensure_ascii=r.random() < 0.5)
    if r.random() < 0.5:
        for _ in range(r.randint(1, 3)):
            i = r.randint(0, len(s))
            s = s[:i] + r.choice(["", " ", "\\", "\\u", "\\ud83d", "\\ude00", "1", "0", "-", ".", "e5", '"', "NaN", "-Infinity", ",", "]", "\n", "\t", "\ufeff", "1" * 30]) + s[i + r.randint(0, 2):]
    return s


def cases(r, count):
    for i in range(count):
        yield "find", ["".join(r.choice([secret(r), r.choice(GLUE), r.choice(WORDS)]) for _ in range(r.randint(1, 9)))]
        yield "json", [json_text(r)]
        yield "apply_rules", [text(r), r.choice(["", "api_key=", "password=", "a="])]
        raw = session(r)
        yield "session", [raw]
        yield "convert", [raw, r.random() < 0.9]
        doc = "\n".join(json.dumps(x, ensure_ascii=False) for x in sts(r)) + "\n"
        names = r.sample(["Ann", "Maren Halvorsen", "parser", "fix", "it's", "Bash", "user", "\u4e2d", "key", "ab", "[EMAIL_1]", " the ", "Bash ran"], 4)
        yield "apply_values", [r.choice([doc, text(r)]), [[n, r.choice(["PERSON", "COMPANY"])] for n in names], r.random() < 0.3]
        yield "apply_secrets", [doc, r.sample(["parser", "fix", "token", "e", "", "Bash"], 3)]
        yield "scan_secrets", [r.choice([doc, text(r), json.dumps(value(r)), "\n".join(secret(r) for _ in range(25))])]
        yield "fields", [r.choice([doc, text(r)]), r.random() < 0.3]
        yield "drop_pictures", [doc, r.choice([None, [1], [2, 3], []])]
        yield "unsafe_value", [r.choice(WORDS) + r.choice(["", "\n", "x", "]", "\u0663"])]
        yield "how_big", [r.choice([r.randint(0, 999), r.randint(0, 10 ** 6), r.randint(10 ** 6, 10 ** 8), 50 * r.randint(0, 10 ** 5)])]
        yield "thanks", [[[r.randint(0, 3000), r.randint(0, 10 ** 6)] for _ in range(r.randint(0, 3))]]
        yield "placeholder_label", [r.choice(["private_person", "B-IP", "ip_addr", "zip", "ORG", "Email", "\u00e9t\u00e9 9x", "", "user_name", "surname", "x" * 30, "MISC"])]
        tags = [[r.choice(["Ann", "claude", "Bash", "x", "[EMAIL_1]", "Maren", "acme.io"]), r.choice(["private_person", "ORG", "MISC", "private_date", "secret", "URL"]),
                 r.choice([0.1, 0.125, 0.5, 0.849, 0.85, 0.995, 1.0])] for _ in range(6)]
        yield "model_findings", [doc, tags, r.choice([0.5, 0.85])]
        if i % 50 == 0:
            yield "not_a_session", [r.choice([run(r, ALNUM + "+/", 300, 400), run(r, ALNUM + "+/", 100, 190) + " ", text(r, 40) + " word"]), 700]
            yield "not_a_session", ["".join(run(r, ALNUM + "+/", 60, 90) + "\n" for _ in range(3000))]
