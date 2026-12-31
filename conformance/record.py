"""Records the Python's answers into conformance/fixtures: the cases in the Python's own test suite, some chosen
by hand, and some made up from a seed.

  uv run --no-project --python 3.14 --with pytest python conformance/record.py

Use the Python that conformance/gen_unicode.py ran under: which characters are letters changes between versions.
"""
import functools
import json
import random
import sys

import generate
import ops
from ops import ROOT, answer, ct, write

FIXTURES = ROOT / "conformance/fixtures"


def harvest():
    """Every call the cli's test suite makes to something the Rust has too."""
    import pytest
    seen = {}

    def watch(name, op, fix):
        real = getattr(ct, name)

        @functools.wraps(real)
        def call(*a, **kw):
            try:
                args = fix(*a, **kw)
                key = json.dumps([op, args])
                if len(key) < 60_000:
                    seen.setdefault(key, (op, args))
            except (TypeError, ValueError):
                pass
            return real(*a, **kw)
        setattr(ct, name, call)
    watch("detect_and_convert", "session", lambda raw, images=True: [raw])
    watch("scan_secrets", "scan_secrets", lambda text: [text])
    watch("find", "find", lambda text, kinds=None: [text])
    watch("not_a_session", "not_a_session", lambda text: [text])
    watch("placeholder_label", "placeholder_label", lambda name: [name])
    watch("how_big", "how_big", lambda n: [n])
    watch("_text_fields", "fields", lambda text, everywhere=False: [text, everywhere])
    red = ct.Redactor
    for name in ("apply_values", "apply_secrets"):
        real = getattr(red, name)

        def call(self, text, values, source, everywhere=False, _real=real, _name=name):
            args = [text, [list(v) if isinstance(v, tuple) else v for v in values]] + ([everywhere] if _name == "apply_values" else [])
            seen.setdefault(json.dumps([_name, args]), (_name, args))
            return _real(self, text, values, source, everywhere) if _name == "apply_values" else _real(self, text, values, source)
        setattr(red, name, call)
    code = pytest.main(["-q", "-p", "no:cacheprovider", "--deselect", "x", str(ROOT / "cli/tests")])
    print("pytest:", code)
    return list(seen.values())


BY_HAND = [("rules", [])] + [("chars", [n, 0x400]) for n in (*range(0, 0x3400, 0x400), 0xD400, 0xE000, 0xFC00, 0x10000, 0x10400, 0x1D400, 0x1E800, 0x1F000, 0x1F800, 0x20000, 0xE0000, 0x10FC00)] + [
    ("find", [t]) for t in [
        "\u00e9AKIAABCDEFGHIJKLMNOP", "AKIAABCDEFGHIJKLMNOP\u00e9", "\u0301AKIAABCDEFGHIJKLMNOP", "AKIAABCDEFGHIJKLMNOP\u200d", "a\u00b2415-555-0182",
        ".a@b.co", "x.a@b.co", "x%a@b.co a@b.co,c@d.eu", "a@b.co\u00e9", "a@b.co1", "a@b.c.d.ef-", "-a@b.co", "415-555-0182 415-555-0183", "415-555-0182-",
        "4111 1111 1111 1111.", "4111 1111 1111 1111.5", "4111 1111 1111 1111", "\u0664\u0661\u0661\u0661 1111 1111 1111", "12.34.56.78 98.76.54.32",
        "Bearer \x1cabcdefghij0123456789xyz", "Bearer\u0085abcdefghij0123456789xyz", "sk-sk-" + "a1" * 20, "eyJ" + "a" * 5000 + "-eyJ" * 1000,
        "-----BEGIN PRIVATE KEY-----" * 50, "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY----------BEGIN PRIVATE KEY-----\n" + "A" * 64,
        "-----BEGIN PGP PRIVATE KEY BLOCK-----\nx\n-----END PGP PRIVATE KEY BLOCK-----", "/home/ab/home/cd", "a://b:ccc@d://e:fff@", "",
    ]] + [("json", [t]) for t in [
        "1" * 4300, "1" * 4301, "-0", "-0.0", "1e400", "1E5", "1.0", "1e16", "123456789012345680.0", "1e-5", "0.0001", "NaN", "-Infinity", "[1,]", "{\"a\":1,\"a\":2,\"b\":3}",
        '{"b":1,"a":2,"b":3}', '"\\ud83d\\ude00"', '"\\ud83d"', '"\\ude00\\ud83d"', '"\\ud83d\\n"', '"\x7f"', '"\\u007f\\u2028"', '"a\tb"', "01", "1.", ".5", "+1", "tru", "\ufeff1", "\x0c1", " 1 ",
        "5e-324", "1.7976931348623157e308", "0.1", "100000000000000000000.5", "9223372036854775807", "9223372036854775808", "-9223372036854775809",
    ]] + [("how_big", [n]) for n in (0, 9, 99, 100, 104, 105, 115, 994, 995, 999, 1000, 1499, 1500, 2500, 999499, 999500, 1000000, 1250000, 1350000, 123456789)] + [
    ("session", [""]), ("session", ["{}"]), ("session", ["[]"]), ("session", ["[{}]"]), ("session", ["nope"]), ("session", ["\ufeff{}"]), ("session", ['{"role":"user","content":"hi"}\n{"ro']),
    ("scan_secrets", [" \n "]), ("scan_secrets", ["x\ny\nghp_" + "a1" * 20]), ("not_a_session", ["ab ", 66666]), ("not_a_session", ["ab ", 66667]),
]


def save(name, cases):
    FIXTURES.mkdir(exist_ok=True)
    with open(FIXTURES / name, "w", encoding="ascii", newline="\n") as f:
        write((answer(op, args) for op, args in cases), f)
    print(name, len(cases))


if __name__ == "__main__":
    save("by_hand.jsonl", BY_HAND)
    save("generated.jsonl", list(generate.cases(random.Random(1), 60)))
    save("python_tests.jsonl", harvest())
    sys.exit(0)
