"""What the Python's gitleaks pass makes of generated sessions, as JSON lines.

  COMMONTRACES_GITLEAKS=/path/to/gitleaks python3 conformance/gitleaks.py SEED COUNT
"""
import base64
import json
import random
import sys

import generate as g
from ops import ct


def secret(r):
    """What the rules have no pattern for and gitleaks does."""
    word = g.run(r, g.ALNUM, 24, 32)
    return r.choice([
        lambda: f"curl -s -u '{r.choice(['deploy', '[USER_1]'])}:{g.run(r, g.ALNUM + '-', 4, 20)}' https://x.dev/api",
        lambda: f'curl -u "a:{g.run(r, g.ALNUM, 9, 20)}" https://x.dev', lambda: f"my_token := \"{word}\"", lambda: f"export DB_PASSWORD_HASH={word}",
        lambda: base64.b64encode(f'export STRIPE_SECRET="sk_live_{g.run(r, g.ALNUM, 24, 24)}"'.encode()).decode(), lambda: word, lambda: f"auth {word}, {word}",
        lambda: "shpat_" + g.run(r, "0123456789abcdef", 32, 32), lambda: "dop_v1_" + g.run(r, "0123456789abcdef", 64, 64), lambda: "\u00e9 token = " + word,
    ])()


def trace(r):
    texts = [r.choice([g.text(r, 5), secret(r), g.text(r, 3) + "\n" + secret(r) + " \u4e2d\n" + secret(r)]) for _ in range(r.randint(1, 6))]
    if r.random() < 0.15:
        return "\n".join(texts)  # not a trace: plain text
    rows = [{"type": "session", "harness": "codex", "id": "0"}]
    for t in texts:
        m = {"role": "user", "content": t}
        if r.random() < 0.4:
            m = {"role": "assistant", "content": t, "toolCalls": [{"id": "c", "function": {"name": "sh", "arguments": json.dumps(
                {"command": secret(r), r.choice(["api_key", "secret", "note"]): g.run(r, g.ALNUM, 20, 32)}, ensure_ascii=False)}}]}
        rows.append({"type": "message", "message": m})
    return "\n".join(json.dumps(x, ensure_ascii=False) for x in rows) + "\n"


if __name__ == "__main__":
    r = random.Random(int(sys.argv[1]))
    for _ in range(int(sys.argv[2])):
        text = trace(r)
        hits = sorted(ct.gitleaks_hits(text), key=lambda h: (h["line"], h["rule"], h["value"]))
        red = ct.Redactor()
        out, info = ct.gitleaks_step(red, text)
        print(json.dumps({"text": text, "hits": [[h["rule"], h["value"], h["line"], h["replace"]] for h in hits], "out": out,
                          "replaced": info["replaced"], "left": info["left"], "rules": info["rules"]}))
