"""What the Python answers. Each op takes JSON arguments and gives a JSON answer; the Rust has the same ops
(conformance/src/lib.rs), and the two are compared.

  python3 conformance/ops.py generate SEED COUNT    cases made up from a seed, with the Python's answers, as JSONL
  python3 conformance/ops.py sessions SEED COUNT    undamaged sessions, each as a JSON string on a line
"""
import json
import os
import pathlib
import random
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "cli"))
sys.dont_write_bytecode = True
import commontraces as ct  # noqa: E402

ct._secrets.token_hex = lambda n: "0" * (2 * n)  # the only random part of an answer


def _red(red, out):
    return {"out": out, "findings": [[f["rule"], f["kind"], f["label"]] for f in red.findings],
            "replaced": [[r["placeholder"], r["value"], r["kind"], r["times"]] for r in red.replaced()]}


def op_json(text):
    v = json.loads(text)
    return [json.dumps(v, ensure_ascii=False), json.dumps(v), json.dumps(v, separators=(",", ":")),
            json.dumps(v, indent=1, sort_keys=True), str(v)]


def op_find(text):
    return [[a, b, v, r["id"]] for a, b, v, r in ct.find(text)]


def op_apply_rules(text, prefix=""):
    red = ct.Redactor()
    return _red(red, red.apply_rules(text, prefix))


def op_clean(text):
    red = ct.Redactor()
    return _red(red, red.apply_structured(text))


def op_apply_values(text, values, everywhere=False):
    red = ct.Redactor()
    return _red(red, red.apply_values(text, [tuple(v) for v in values], "privacy-filter", everywhere=everywhere))


def op_apply_secrets(text, values):
    red = ct.Redactor()
    return _red(red, red.apply_secrets(text, values, "gitleaks"))


def op_scan_secrets(text):
    return [[h["rule"], h["label"], h["line"]] for h in ct.scan_secrets(text)]


def op_fields(text, everywhere=False):
    return [[row, next((k for k in reversed(path) if isinstance(k, str)), ""), s]
            for row, path, s in ct._text_fields(text, everywhere)[1]]


def op_convert(raw, images=True):
    harness, model, msgs = ct.detect_and_convert(raw, images)
    return {"harness": harness, "model": model, "sts": ct.to_sts(harness, model, msgs, "a name"), "sha": ct.msgs_sha(msgs),
            "asked": ct.asked(msgs), "replies": [ct.has_reply(m) for m in msgs], "text": ct.session_text(msgs),
            "junk": ct.not_a_session(ct.session_text(msgs)), "pictures": len(ct.attachments(msgs))}


def op_session(raw):
    """The whole of cleaning, as the cli does it to a file: convert, redact, scan, hash."""
    harness, model, msgs = ct.detect_and_convert(raw)
    red = ct.Redactor()
    out = red.apply_structured(ct.to_sts(harness, model, msgs))
    again = ct.detect_and_convert(out)[2]
    return dict(_red(red, out), left=op_scan_secrets(out), sha=ct.msgs_sha(again))


def op_drop_pictures(text, numbers):
    return ct.drop_pictures(text, None if numbers is None else set(numbers))[0]


def op_not_a_session(text, times=1):
    return ct.not_a_session(text * times)


def op_how_big(n):
    return ct.how_big(n)


def op_thanks(done):
    return ct.thanks([{"uploaded": True, "turns": a, "tokens": b} for a, b in done])


def op_placeholder_label(name):
    return ct.placeholder_label(name)


def op_unsafe_value(value):
    return ct.Redactor.unsafe_value(value)


def op_model_kept(value, label, names, raw):
    return ct.model_kept(value, label, names, raw)


def op_model_findings(text, tags, threshold):
    sure, unsure = ct.model_findings(text, [{"text": t, "label": lab, "score": s} for t, lab, s in tags], threshold)
    return {"sure": [list(x) for x in sure], "unsure": unsure}


def op_rules():
    return ct.rules_json()


def op_chars(start, count):
    """How the characters from start on are taken: word, letter, digit, decimal, space and printable."""
    import re
    out = []
    for n in range(start, start + count):
        c = "?" if 0xD800 <= n <= 0xDFFF else chr(n)
        tests = (re.match(r"\w", c), c.isalpha(), c.isdigit(), re.match(r"\d", c), re.match(r"\s", c), c.isprintable(), c.isspace())
        out.append("".join("1" if t else "0" for t in tests))
    return out


OPS = {k[3:]: v for k, v in list(globals().items()) if k.startswith("op_")}


def answer(op, args):
    case = {"op": op, "args": args}
    try:
        case["ok"] = OPS[op](*args)
        json.dumps(case["ok"])
    except ValueError as e:
        case.pop("ok", None)
        case["err"] = str(e) if type(e) is ValueError and "JSON" in str(e) or "unrecognised" in str(e) else "!"
    except (TypeError, AttributeError, KeyError, IndexError, RecursionError):
        case.pop("ok", None)
        case["err"] = "!"
    return case


def write(cases, f):
    for c in cases:
        f.write(json.dumps(c) + "\n")


if __name__ == "__main__":
    import generate
    rnd = random.Random(int(sys.argv[2]))
    if sys.argv[1] == "sessions":
        for _ in range(int(sys.argv[3])):
            print(json.dumps(generate.session(rnd, 0)))
    if sys.argv[1] == "generate":
        write((answer(op, args) for op, args in generate.cases(rnd, int(sys.argv[3]))), sys.stdout)
        sys.stdout.flush()
        os._exit(0)
