"""What ct runs inside the privacy model's own Python: it reads texts and says what the model tags in each.

In, on stdin, one JSON document: {"model", "plan": {"kind", "file", "revision"}, "texts": [...]}.
Out, on stdout: [{"field", "start", "end", "label", "score"}], places counted in characters of that text.
On stderr, "@progress done total" as it goes. The reading is the Python cli's, line for line (model_spans, onnx_spans).
"""
import json
import os
import re
import sys

PACKED = re.compile(r"([A-Za-z0-9+/=_-]{512,})")
ONNX_CUTOFF, ONNX_FLOOR = 0.5, 0.2
_PAIRS = {")": "(", "]": "[", "}": "{", ">": "<"}
_OPENERS = {v: k for k, v in _PAIRS.items()}
_GLUE = (" ", "-", ".", "_", "@", "/", ":", "+", ",")


def tighten(text, a, b):
    while a < b:
        first, last = text[a], text[b - 1]
        if first.isspace() or (first in "\"'`" and text.count(first, a, b) % 2) or (
                first in _OPENERS and text.count(first, a, b) > text.count(_OPENERS[first], a, b)):
            a += 1
        elif last.isspace() or last in ".,;:!?" or (last in "\"'`" and text.count(last, a, b) % 2) or (
                last in _PAIRS and text.count(last, a, b) > text.count(_PAIRS[last], a, b)):
            b -= 1
        else:
            break
    return a, b


def join_tags(tokens):
    spans, cur = [], None
    for t in tokens:
        tag, _, name = t["entity"].partition("-")
        if not name:
            continue
        if cur and cur["label"] == name and tag in ("I", "E") and t["index"] == cur["last"] + 1:
            cur["end"], cur["last"] = t["end"], t["index"]
            cur["scores"].append(float(t["score"]))
        else:
            if cur:
                spans.append(cur)
            cur = {"start": t["start"], "end": t["end"], "label": name, "last": t["index"], "scores": [float(t["score"])]}
        if tag in ("E", "S"):
            spans.append(cur)
            cur = None
    if cur:
        spans.append(cur)
    return [{"start": s["start"], "end": s["end"], "label": s["label"], "score": sum(s["scores"]) / len(s["scores"])}
            for s in spans]


class Torch:
    def __init__(self, name):
        from transformers import pipeline
        device = os.environ.get("COMMONTRACES_DEVICE")
        if not device:
            try:
                import torch
                device = 0 if torch.cuda.is_available() else "cpu"
            except Exception:
                device = "cpu"
        self.read = pipeline("token-classification", model=name, aggregation_strategy="none", device=device)

    def spans(self, text, progress, chunk=6000, margin=200):
        out = []
        blank = PACKED.sub(lambda m: " " * len(m.group(0)), text)
        for i in range(0, len(text), chunk):
            lo = max(0, i - margin)
            part = blank[lo:i + chunk + margin]
            for s in join_tags(self.read(part) if part.strip() else []):
                a, b = tighten(text, lo + s["start"], lo + s["end"])
                if a < b and i <= a < i + chunk:
                    out.append({"start": a, "end": b, "label": s["label"], "score": s["score"]})
            progress(min(i + chunk, len(text)))
        return out


class Onnx:
    def __init__(self, name, plan):
        import numpy as np
        import onnxruntime as ort
        from tokenizers import Tokenizer
        folder = name
        if not os.path.isdir(name):
            os.environ.setdefault("HF_HUB_VERBOSITY", "error")
            from huggingface_hub import snapshot_download
            want, rev, folder = [plan["file"], "tokenizer.json", "config.json"], plan.get("revision"), None
            if rev:
                try:
                    folder = snapshot_download(name, revision=rev, allow_patterns=want, local_files_only=True)
                except Exception:
                    folder = None
                if folder and not all(os.path.exists(os.path.join(folder, f)) for f in want):
                    folder = None
            folder = folder or snapshot_download(name, revision=rev, allow_patterns=want)
        tok = Tokenizer.from_file(os.path.join(folder, "tokenizer.json"))
        if not hasattr(tok, "no_truncation"):
            raise RuntimeError("this needs tokenizers older than 1.0: `ct model install` puts it in")
        tok.no_truncation()
        tok.no_padding()
        with open(os.path.join(folder, "config.json"), encoding="utf-8") as f:
            cfg = json.load(f)
        self.labels = [re.sub(r"^[BIES]-", "", cfg["id2label"][str(i)]) for i in range(len(cfg["id2label"]))]
        opt = ort.SessionOptions()
        opt.intra_op_num_threads = int(os.environ.get("COMMONTRACES_THREADS") or min(8, os.cpu_count() or 4))
        opt.log_severity_level = 3
        self.sess = ort.InferenceSession(os.path.join(folder, plan["file"]), opt, providers=["CPUExecutionProvider"])
        bare, edged = tok.encode("a", add_special_tokens=False).ids, tok.encode("a").ids
        self.ends = (edged[0], edged[-1]) if len(edged) == len(bare) + 2 else None
        room = int(cfg.get("max_position_embeddings") or 512) - (4 if "roberta" in str(cfg.get("model_type")) else 2)
        pad = cfg.get("pad_token_id")
        if pad is None:
            pad = next((i for i in (tok.token_to_id("<pad>"), tok.token_to_id("[PAD]")) if i is not None), 0)
        self.np, self.tok, self.pad, self.window = np, tok, pad, max(16, min(510, room))
        self.o = self.labels.index("O") if "O" in self.labels else 0
        self.inputs = {i.name for i in self.sess.get_inputs()}

    def chances(self, text, progress):
        np, wide, lap = self.np, self.window, 64
        enc = self.tok.encode(text, add_special_tokens=False)
        ids, n = np.asarray(enc.ids, dtype=np.int64), len(enc.ids)
        if not n:
            return [], [], []
        probs = np.zeros((n, len(self.labels)), dtype=np.float32)
        starts = [0]
        while starts[-1] + wide < n:
            starts.append(min(starts[-1] + wide - lap, n - wide))
        edge = 1 if self.ends else 0

        def size(i):
            return min(wide, n - starts[i])
        order = sorted(range(len(starts)), key=lambda i: -size(i))
        # Eight windows at a time, the longest first, as the model was measured: a model stored in 8 bits answers a
        # little differently depending on what it's read beside.
        for b in range(0, len(order), 8):
            group = order[b:b + 8]
            length = max(size(i) for i in group) + 2 * edge
            x = np.full((len(group), length), self.pad, dtype=np.int64)
            mask = np.zeros((len(group), length), dtype=np.int64)
            for r, i in enumerate(group):
                seg = ids[starts[i]:starts[i] + wide]
                if edge:
                    x[r, 0], x[r, len(seg) + 1] = self.ends
                x[r, edge:len(seg) + edge] = seg
                mask[r, :len(seg) + 2 * edge] = 1
            feed = {"input_ids": x, "attention_mask": mask, "token_type_ids": np.zeros_like(x)}
            logits = self.sess.run(None, {k: v for k, v in feed.items() if k in self.inputs})[0]
            for r, i in enumerate(group):
                at, k = starts[i], size(i)
                z = logits[r, edge:k + edge]
                z = z - z.max(-1, keepdims=True)
                e = np.exp(z)
                e /= e.sum(-1, keepdims=True)
                lo = 0 if i == 0 else (starts[i - 1] + wide - at) // 2
                hi = k if i == len(starts) - 1 else k - (at + wide - starts[i + 1]) // 2
                probs[at + lo:at + hi] = e[lo:hi]
            progress(len(text) * min(len(order), b + 8) // len(order))
        private = 1.0 - probs[:, self.o]
        probs[:, self.o] = -1.0
        return enc.offsets, private.tolist(), [self.labels[k] for k in probs.argmax(-1).tolist()]

    @staticmethod
    def tags(text, places, private, labels, at):
        runs, cur = [], None
        for (a, b), chance, label in zip(places, private, labels):
            if chance < at or b <= a:
                continue
            while a < b and text[a].isspace():
                a += 1
            if cur and cur["label"] == label and (a <= cur["end"] or (a - cur["end"] <= 1 and text[cur["end"]:a] in _GLUE)):
                cur["end"], cur["score"] = max(cur["end"], b), max(cur["score"], chance)
            else:
                cur = {"start": a, "end": b, "label": label, "score": chance}
                runs.append(cur)
        out = []
        for r in runs:
            a, b, k = r["start"], r["end"], 0
            while a > 0 and text[a - 1].isalnum() and text[a].isalnum() and k < 256:
                a, k = a - 1, k + 1
            k = 0
            while b < len(text) and text[b].isalnum() and text[b - 1].isalnum() and k < 256:
                b, k = b + 1, k + 1
            if out and a <= out[-1]["end"] and (out[-1]["label"] == r["label"] or a < out[-1]["end"]):
                out[-1]["end"], out[-1]["score"] = max(out[-1]["end"], b), max(out[-1]["score"], r["score"])
            elif sum(c.isalnum() for c in text[a:b]) >= 2:
                out.append({"start": a, "end": b, "label": r["label"], "score": r["score"]})
        return out

    def spans(self, text, progress):
        blank = PACKED.sub(lambda m: " " * len(m.group(0)), text)
        places, private, labels = self.chances(blank, progress) if blank.strip() else ([], [], [])
        sure = self.tags(text, places, private, labels, ONNX_CUTOFF)
        taken = [(s["start"], s["end"]) for s in sure]
        maybe = [s for s in self.tags(text, places, private, labels, ONNX_FLOOR)
                 if not any(a < s["end"] and s["start"] < b for a, b in taken)]
        out = []
        for s in sorted(sure + maybe, key=lambda s: s["start"]):
            a, b = tighten(text, s["start"], s["end"])
            if a < b:
                out.append({"start": a, "end": b, "label": s["label"], "score": round(float(s["score"]), 4)})
        return out


def main():
    ask = json.load(sys.stdin)
    answer, sys.stdout = sys.stdout, sys.stderr  # what a library prints isn't the answer
    model = Onnx(ask["model"], ask["plan"]) if ask["plan"]["kind"] == "onnx" else Torch(ask["model"])
    # half of a pair of surrogates isn't text to any tokenizer
    texts = [re.sub("[\ud800-\udfff]", "?", t) for t in ask["texts"]]
    total, done, tags = sum(map(len, texts)), 0, []
    for i, text in enumerate(texts):
        def progress(n, base=done):
            print(f"@progress {base + n} {total}", file=sys.stderr, flush=True)
        if len(text.strip()) >= 3:  # nothing shorter is ever replaced
            tags += [dict(s, field=i) for s in model.spans(text, progress)]
        done += len(text)
    json.dump(tags, answer)


main()
