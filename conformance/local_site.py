"""The site itself, on 127.0.0.1 with a data folder of its own, for tests.

  CP_DATA_DIR=DIR python3 conformance/local_site.py

It prints its address, then answers one line of JSON for each on stdin, and ends when stdin does:

  ["user", name]           make an account; gives a token for it
  ["approve", code, name]  let the machine with that code in, and ["deny", code]
  ["items"]                every trace, with its file
  ["bucket"]               from now on files go to a bucket, which this process plays too
  ["lose", n]              the next n drafts are saved, and the answer is a 500
  ["refuse", n]            the next n drafts are answered with a 503, and not saved
  ["asked"]                the requests since this was last asked, with their User-Agent
"""
import itertools
import json
import os
import pathlib
import secrets
import socket
import sys
import threading

assert os.environ["CP_DATA_DIR"]
os.environ["COMMONTRACES_GITLEAKS"] = "off"
REPO = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO / "server"))
sys.stdout, out = sys.stderr, sys.stdout  # what the server prints isn't an answer
import app as A  # noqa: E402
import db as D  # noqa: E402
import uvicorn  # noqa: E402
from fastapi import Request  # noqa: E402
from fastapi.responses import JSONResponse, Response  # noqa: E402

# Two sites that are asked the same say the same.
_n = itertools.count(1)
D.new_pid = lambda: f"t{next(_n):09d}"
A.ct._secrets.token_hex = lambda n: "ab" * n
plan, asked, bucket = {"lose": 0, "refuse": 0}, [], {}


@A.app.middleware("http")
async def watch(request: Request, go):
    path = request.url.path
    asked.append([request.method, path, request.headers.get("user-agent"), bool(request.headers.get("authorization"))])
    if path == "/api/draft" and plan["refuse"]:
        plan["refuse"] -= 1
        return JSONResponse({"error": "not now"}, status_code=503)
    said = await go(request)
    if path == "/api/draft" and plan["lose"] and said.status_code == 200:
        plan["lose"] -= 1
        return JSONResponse({"error": "lost it"}, status_code=500)
    return said


@A.app.put("/bucket/{key:path}")
async def put(key: str, request: Request):
    if request.headers.get("content-type") != A.UPLOAD_TYPE or request.headers.get("authorization"):
        return Response(status_code=403)
    bucket[key] = await request.body()
    return Response()


def do(what, *args):
    if what == "user":
        A._hits.clear()
        with A.db() as c:
            uid = c.execute("insert into users(name, pw, created, is_admin) values(?,?,?,0) returning id",
                            (args[0], "x", A.time.time())).fetchone()["id"]
            return A.new_token(c, uid, "test")
    if what in ("approve", "deny"):
        with A.db() as c:
            if what == "deny":
                return c.execute("update devices set denied=1 where user_code=?", (args[0],)).rowcount
            uid = c.execute("select id from users where name=?", (args[1],)).fetchone()["id"]
            return c.execute("update devices set user_id=? where user_code=?", (uid, args[0])).rowcount
    if what == "items":
        with A.db() as c:
            rows = [dict(r) for r in c.execute("select * from items order by id").fetchall()]
        keep = ("pid", "user_id", "kind", "title", "notes", "outcome", "harness", "model", "bytes", "n_msgs", "n_tools", "sha",
                "anonymous", "n_images", "prompts", "auto", "n_turns", "n_tokens")
        return [{**{k: r[k] for k in keep}, "published": r["published"] is not None,
                 "file": A.storage.get_text(A.store, r["blob_key"])} for r in rows]
    if what == "bucket":
        here = address

        class Bucket(type(A.store)):
            def presign_put(self, key, n, kind):
                return f"{here}/bucket/{key}"

            def size(self, key):
                return len(bucket[key])

            def get(self, key):
                return bucket[key] if key in bucket else super().get(key)

            def delete(self, key):
                if bucket.pop(key, None) is None:
                    super().delete(key)
        A.store.__class__ = Bucket
        return True
    if what in plan:
        plan[what] = args[0]
        return True
    if what == "asked":
        said = asked[:]
        asked.clear()
        return said
    raise ValueError(what)


def listen():
    for line in sys.stdin:
        print(json.dumps(do(*json.loads(line))), file=out, flush=True)
    os._exit(0)


s = socket.socket()
s.bind(("127.0.0.1", 0))
address = f"http://127.0.0.1:{s.getsockname()[1]}"
server = uvicorn.Server(uvicorn.Config(A.app, log_level="warning"))
threading.Thread(target=listen, daemon=True).start()
s.listen()
print(json.dumps(address), file=out, flush=True)
server.run(sockets=[s])
