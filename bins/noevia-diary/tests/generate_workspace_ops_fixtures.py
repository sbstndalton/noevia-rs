"""Records POST /api/workspace-ops (app.py `api_workspace_ops` over workspace_ops.py) over one
synthetic managed QA tenant, for tests/workspace_ops.rs (queue row 31).

Run with CPython 3.12 and the frozen noevia-services checkout (read-only):

    python3.12 -I tests/generate_workspace_ops_fixtures.py <services>/diary tests/workspace-ops-fixtures.json

The real app is called through FastAPI's TestClient (no lifespan) with the bearer token, one
request after another against the same tenant, so each case starts from the state the earlier
ones left. `time.time` and `uuid.uuid4` inside workspace_ops are replaced by a fixed clock (one
value per case) and a counter, and the fixture records both, so the Rust side replays the same
clock and ids. The tenant before the first case is recorded as rows (hex bytes). Recorded per case: the request, the status, the reply text and its Cache-Control,
and the managed database afterwards (files with bytes, directories, the index outbox as it stood
before the app transferred it, and the generation / due / snapshot_time bookkeeping).
Synthetic text only.
"""
import hashlib
import json
import os
import sqlite3
import sys
import tempfile
import types
import uuid as uuid_module
from pathlib import Path

if sys.version_info[:2] != (3, 12):
    sys.exit("record with CPython 3.12")
diary = Path(sys.argv[1]).resolve()
out = Path(sys.argv[2]).resolve()
SOURCES = ["agent/app.py", "agent/workspace_ops.py", "agent/workspace_files.py", "agent/workspace_trash.py",
           "agent/workspace_import.py", "agent/managed_storage.py", "agent/corpus_store.py"]
UID = "5d1f0c2a-7b64-4e19-9a3c-0f2e8b6d4a71"
TOKEN = "qa-service-token-ws-ops"
scratch = Path(tempfile.mkdtemp(prefix="qa-workspace-ops-"))
state_dir = scratch / "state"
state_dir.mkdir()
CONFIG = (
    "llm:\n  base_url: http://127.0.0.1:9/v1\n  chat_model: qa-chat\n  embed_model: qa-embed\n  timeout_s: 20\n  max_retries: 1\n"
    "  aux:\n    base_url: http://127.0.0.1:9/v1\n    model: qa-aux\n"
    "corpus:\n  backend: local\n  root: ''\n  monthly_prefix: ''\n  entry_layout: daily\n  entries_prefix: Entries\n"
    "  index_enabled: false\n  month_file_template: '{year}-{month02}.md'\n  index_file: INDEX.md\n"
    f"  local:\n    root: {scratch / 'default'}\n"
    f"retrieval:\n  db_path: {state_dir / 'index.db'}\n  top_k: 4\n"
    f"ui:\n  auth_token: {TOKEN}\n"
)
(scratch / "config.yaml").write_text(CONFIG, encoding="utf-8")
os.environ.clear()
os.environ.update({"PATH": "/usr/bin:/bin", "HOME": str(scratch / "home"), "TZ": "UTC",
                   "DIARY_CONFIG": str(scratch / "config.yaml"), "DIARY_ALLOW_OPEN": "1"})
os.chdir(scratch)
sys.path.insert(0, str(diary))
import sqlite_vec  # noqa: E402
_plain_load = sqlite_vec.load


def _load(conn):
    conn.enable_load_extension(True)
    try:
        return _plain_load(conn)
    finally:
        conn.enable_load_extension(False)


sqlite_vec.load = _load
from fastapi.testclient import TestClient  # noqa: E402
from agent import app as appmod  # noqa: E402
from agent import tenant_writer, workspace_import, workspace_ops  # noqa: E402
from agent.managed_storage import ManagedCorpusBackend  # noqa: E402

CORPUS = {
    "notes/a.md": "# A\n", "notes/sub/b.md": "# B\n", "notes/sub/deeper/c.md": "# C\n",
    "notes/café — ünï.md": "# Unicode name\n", "notes/image.bin": "\u0000bin",
    "solo/only.md": "# only\n", "pair/one.md": "# one\n", "pair/two.md": "# two\n",
    "AI Memory/profile.md": "# memory\n", "Entries/2026/September/September 14, 2026.md": "raw\n",
    "INDEX.md": "# index\n", "capture.md": "text <!-- xid:1234abcd-0000 -->\n",
    "finder-upload.md": "# not a month file\n", "2026-09.md": "# a real month file\n",
    "Upper.MD": "# upper\n", "copyme/x.md": "# x\n", "moveme/y.md": "# y\n", "moveme/z.md": "# z\n",
    "target/old.md": "# old\n", "target/keep.md": "# keep\n",
}
for n in range(501):
    CORPUS[f"bulk/f{n:03d}.md"] = f"# {n}\n"
DIRECTORIES = ["emptydir", "notes/emptydir", "target/subdir"]
root = state_dir / "users" / UID
managed = ManagedCorpusBackend(root, UID)
with tenant_writer.hold(UID):
    managed.activate({p: t.encode() for p, t in CORPUS.items()},
                     {"entry_layout": "daily", "month_file_template": "{year}-{month02}.md", "index_enabled": False},
                     DIRECTORIES)
managed.close()
db_path = root / "managed-diary.db"

# One clock value per case and an id counter; both recorded.
clock = {"now": 0.0, "ids": []}


counter = [0]


def fake_uuid4():
    counter[0] += 1
    value = uuid_module.UUID(int=0x5eed0000_0000_4000_8000_000000000000 | counter[0])
    clock["ids"].append(str(value))
    return value


workspace_ops.time = types.SimpleNamespace(time=lambda: clock["now"], strftime=__import__("time").strftime,
                                            gmtime=__import__("time").gmtime)
workspace_ops.uuid = types.SimpleNamespace(uuid4=fake_uuid4)

# The app transfers the index outbox after each operation; record it as it stood before.
seen_outbox = []
_drain = workspace_import.drain_index_outbox


def recording_drain(backend, journal):
    with backend.db() as db:
        seen_outbox.append(sorted(r[0] for r in db.execute("SELECT path FROM workspace_index_outbox")))
    return _drain(backend, journal)


workspace_import.drain_index_outbox = recording_drain
client = TestClient(appmod.app, raise_server_exceptions=False)
HEADERS = {"Authorization": f"Bearer {TOKEN}", "X-Cowork-User-ID": UID}


def snapshot(outbox):
    db = sqlite3.connect(db_path)
    try:
        files = [[p, bytes(d).hex(), v, u]
                 for p, d, v, u in db.execute("SELECT path,data,version,updated FROM files ORDER BY path")]
        dirs = [r[0] for r in db.execute("SELECT path FROM directories ORDER BY path")]
        meta = {k: v for k, v in db.execute("SELECT key,value FROM meta WHERE key IN ('generation','due','snapshot_time')")}
    finally:
        db.close()
    # bulk/ (501 files, only ever refused) is left out of the snapshots to keep the fixture small.
    files = [f for f in files if not f[0].startswith("bulk/")]
    return {"files": [f for f in files if not f[0].startswith(".noevia-trash/")],
            "trash": [f for f in files if f[0].startswith(".noevia-trash/")],
            "directories": dirs, "outbox": outbox, "meta": meta}


_db = sqlite3.connect(db_path)
before = {"files": [[p, bytes(d).hex(), v, u] for p, d, v, u in _db.execute("SELECT path,data,version,updated FROM files ORDER BY path")
                    if not p.startswith("bulk/")],
          "directories": [r[0] for r in _db.execute("SELECT path FROM directories ORDER BY path")],
          "meta": {k: v for k, v in _db.execute("SELECT key,value FROM meta")}}
_db.close()
sha = lambda text: hashlib.sha256(text.encode()).hexdigest()
records = []
step = 0


def case(label, body, *, native=True, method="POST", **kwargs):
    global step
    step += 1
    clock["now"] = 1_790_000_000.0 + step * 10.25
    clock["ids"] = []
    seen_outbox.clear()
    if method == "GET":
        r = client.get("/api/workspace-ops", headers=HEADERS)
    elif kwargs.get("headers") is not None:
        r = client.post("/api/workspace-ops", json=body, headers=kwargs["headers"])
    else:
        r = client.post("/api/workspace-ops", json=body, headers=HEADERS)
    records.append({"case": label, "method": method, "request": body, "native": native, "status": r.status_code,
                    "reply": r.text, "cache_control": r.headers.get("cache-control"), "now": clock["now"],
                    "ids": list(clock["ids"]), "after": snapshot(seen_outbox[0] if seen_outbox else [])})
    return r


def version_of(path):
    r = client.post("/api/workspace-ops", json={"op": "stat", "path": path}, headers=HEADERS)
    return r.json()["version"]


# stat: files, folders, refusals.
case("stat file", {"op": "stat", "path": "notes/a.md"})
case("stat folder with slashes", {"op": "stat", "path": "/notes/"})
case("stat nested folder", {"op": "stat", "path": "notes/sub"})
case("stat empty folder", {"op": "stat", "path": "emptydir"})
case("stat unicode file", {"op": "stat", "path": "notes/café — ünï.md"})
case("stat root", {"op": "stat", "path": ""}, )
case("stat slash root", {"op": "stat", "path": "/"})
case("stat missing", {"op": "stat", "path": "nothing/here.md"})
case("stat traversal", {"op": "stat", "path": "notes/../AI Memory"})
case("stat hidden", {"op": "stat", "path": ".noevia-trash"})
case("stat dot part", {"op": "stat", "path": "notes/./a.md"})
case("stat empty part", {"op": "stat", "path": "notes//a.md"})
case("stat backslash", {"op": "stat", "path": "notes\\a.md"})
case("stat nul", {"op": "stat", "path": "notes/a\u0000.md"})
case("stat long", {"op": "stat", "path": "x" * 501})
case("stat path number", {"op": "stat", "path": 7})
case("stat path missing", {"op": "stat"})
case("stat protected folder", {"op": "stat", "path": "AI Memory"})
case("stat bulk", {"op": "stat", "path": "bulk"})
# Bad operations.
case("op missing", {"path": "notes/a.md"})
case("op bogus", {"op": "rename", "path": "notes/a.md"})
case("op null", {"op": None, "path": "notes/a.md"})
case("op number", {"op": 5})
case("op list", {"op": ["stat"], "path": "notes/a.md"}, native=False)
case("body list", [1, 2], native=False)
case("wrong method", None, native=False, method="GET")
case("no auth", {"op": "stat", "path": "notes/a.md"}, native=False, headers={"X-Cowork-User-ID": UID})
# delete.
case("delete no version", {"op": "delete", "path": "solo/only.md"})
case("delete version null", {"op": "delete", "path": "solo/only.md", "version": None})
case("delete version number", {"op": "delete", "path": "solo/only.md", "version": 3})
case("delete stale", {"op": "delete", "path": "solo/only.md", "version": sha("stale")})
case("delete missing", {"op": "delete", "path": "solo/none.md", "version": sha("x")})
case("delete root", {"op": "delete", "path": "/", "version": sha("x")})
for label, path in [("AI Memory file", "AI Memory/profile.md"), ("AI Memory folder", "AI Memory"), ("Entries", "Entries"),
                    ("entry file", "Entries/2026/September/September 14, 2026.md"), ("index", "INDEX.md"),
                    ("month file", "2026-09.md")]:
    case(f"delete protected {label}", {"op": "delete", "path": path, "version": version_of(path)})
case("delete capture record", {"op": "delete", "path": "capture.md", "version": sha(CORPUS["capture.md"])})
case("delete folder with other files", {"op": "delete", "path": "notes", "version": version_of("notes")})
case("delete too many entries", {"op": "delete", "path": "bulk", "version": version_of("bulk")})
case("delete file", {"op": "delete", "path": "solo/only.md", "version": sha(CORPUS["solo/only.md"])})
case("stat emptied folder", {"op": "stat", "path": "solo"})
case("delete replay", {"op": "delete", "path": "solo/only.md", "version": sha(CORPUS["solo/only.md"])})
case("delete folder", {"op": "delete", "path": "pair", "version": version_of("pair")})
case("delete empty folder", {"op": "delete", "path": "emptydir", "version": version_of("emptydir")})
case("delete upper case extension", {"op": "delete", "path": "Upper.MD", "version": sha(CORPUS["Upper.MD"])})
case("delete unicode file", {"op": "delete", "path": "notes/café — ünï.md", "version": sha(CORPUS["notes/café — ünï.md"])})
case("delete nested folder", {"op": "delete", "path": "notes/sub", "version": version_of("notes/sub")})
# preserve.
case("preserve ok", {"op": "preserve", "path": "finder-upload.md", "version": sha(CORPUS["finder-upload.md"])})
case("preserve no version", {"op": "preserve", "path": "finder-upload.md"})
case("preserve stale", {"op": "preserve", "path": "finder-upload.md", "version": sha("stale")})
case("preserve protected", {"op": "preserve", "path": "INDEX.md", "version": sha(CORPUS["INDEX.md"])})
case("preserve month file", {"op": "preserve", "path": "2026-09.md", "version": sha(CORPUS["2026-09.md"])})
case("preserve folder", {"op": "preserve", "path": "target", "version": version_of("target")})
case("preserve missing", {"op": "preserve", "path": "target/none.md", "version": sha("x")})
case("preserve capture record", {"op": "preserve", "path": "capture.md", "version": sha(CORPUS["capture.md"])})
case("preserve long name", {"op": "preserve", "path": "target/old.md", "version": sha(CORPUS["target/old.md"])})
# copy.
case("copy file", {"op": "copy", "path": "notes/a.md", "destination": "notes/a2.md"})
case("copy with version", {"op": "copy", "path": "notes/a.md", "destination": "notes/a3.md", "version": sha(CORPUS["notes/a.md"])})
case("copy stale version", {"op": "copy", "path": "notes/a.md", "destination": "notes/a4.md", "version": sha("stale")})
case("copy version null", {"op": "copy", "path": "notes/a.md", "destination": "notes/a4.md", "version": None})
case("copy missing parent", {"op": "copy", "path": "notes/a.md", "destination": "nowhere/a.md"})
case("copy under a file", {"op": "copy", "path": "notes/a.md", "destination": "notes/a.md/inside.md"})
case("copy into itself", {"op": "copy", "path": "notes", "destination": "notes/inner"})
case("copy onto itself", {"op": "copy", "path": "notes/a.md", "destination": "notes/a.md"})
case("copy protected destination", {"op": "copy", "path": "notes/a.md", "destination": "AI Memory/a.md"})
case("copy to index", {"op": "copy", "path": "notes/a.md", "destination": "INDEX.md", "overwrite": True})
case("copy to month file", {"op": "copy", "path": "notes/a.md", "destination": "2027-01.md"})
case("copy protected source is allowed", {"op": "copy", "path": "AI Memory/profile.md", "destination": "notes/profile.md"})
case("copy non-markdown name", {"op": "copy", "path": "notes/a.md", "destination": "notes/a.txt"})
case("copy exists no overwrite", {"op": "copy", "path": "notes/a.md", "destination": "target/old.md"})
case("copy overwrite string", {"op": "copy", "path": "notes/a.md", "destination": "target/old.md", "overwrite": "T"})
case("copy overwrite no etag", {"op": "copy", "path": "notes/a.md", "destination": "target/old.md", "overwrite": True})
case("copy overwrite stale etag", {"op": "copy", "path": "notes/a.md", "destination": "target/old.md", "overwrite": True, "destinationVersion": sha("stale")})
case("copy overwrite", {"op": "copy", "path": "notes/a.md", "destination": "target/old.md", "overwrite": True, "destinationVersion": sha(CORPUS["target/old.md"])})
case("copy folder onto file", {"op": "copy", "path": "copyme", "destination": "target/keep.md", "overwrite": True, "destinationVersion": sha("# keep\n")})
case("copy folder", {"op": "copy", "path": "copyme", "destination": "copied"})
case("copy folder over folder", {"op": "copy", "path": "copyme", "destination": "target", "overwrite": True})
case("copy folder with empty directory", {"op": "copy", "path": "target", "destination": "target-copy"})
case("copy too many entries", {"op": "copy", "path": "bulk", "destination": "bulk2"})
case("copy missing", {"op": "copy", "path": "none/x.md", "destination": "notes/x.md"})
case("copy unicode", {"op": "copy", "path": "notes/café — ünï.md", "destination": "notes/café copy.md"})
# move.
case("move no version", {"op": "move", "path": "moveme/y.md", "destination": "moveme/y2.md"})
case("move stale", {"op": "move", "path": "moveme/y.md", "destination": "moveme/y2.md", "version": sha("stale")})
case("move protected source", {"op": "move", "path": "INDEX.md", "destination": "moved-index.md", "version": sha(CORPUS["INDEX.md"])})
case("move to protected", {"op": "move", "path": "moveme/y.md", "destination": "Entries/y.md", "version": sha(CORPUS["moveme/y.md"])})
case("move folder to protected", {"op": "move", "path": "moveme", "destination": "AI Memory", "version": version_of("moveme")})
case("move into itself", {"op": "move", "path": "moveme", "destination": "moveme/inner", "version": version_of("moveme")})
case("move missing parent", {"op": "move", "path": "moveme/y.md", "destination": "nowhere/y.md", "version": sha(CORPUS["moveme/y.md"])})
case("move non-markdown", {"op": "move", "path": "moveme/y.md", "destination": "moveme/y.txt", "version": sha(CORPUS["moveme/y.md"])})
case("move onto existing", {"op": "move", "path": "moveme/y.md", "destination": "moveme/z.md", "version": sha(CORPUS["moveme/y.md"])})
case("move file", {"op": "move", "path": "moveme/y.md", "destination": "moveme/y2.md", "version": sha(CORPUS["moveme/y.md"])})
case("move overwrite", {"op": "move", "path": "moveme/y2.md", "destination": "moveme/z.md", "overwrite": True,
                         "version": sha(CORPUS["moveme/y.md"]), "destinationVersion": sha(CORPUS["moveme/z.md"])})
case("move last child away", {"op": "move", "path": "moveme/z.md", "destination": "solo/z.md", "version": sha(CORPUS["moveme/y.md"])})
case("move folder", {"op": "move", "path": "target", "destination": "retargeted", "version": version_of("target")})
case("move nested folder", {"op": "move", "path": "notes/emptydir", "destination": "retargeted/emptydir", "version": version_of("notes/emptydir")})
case("move unicode", {"op": "move", "path": "notes/café copy.md", "destination": "notes/café moved.md", "version": sha(CORPUS["notes/café — ünï.md"])})
case("move folder onto folder", {"op": "move", "path": "copied", "destination": "retargeted", "overwrite": True, "version": version_of("copied")})
case("move upper case extension", {"op": "move", "path": "notes/a2.md", "destination": "notes/A2.MD", "version": sha(CORPUS["notes/a.md"])})
case("move long destination", {"op": "move", "path": "notes/a3.md", "destination": "notes/" + "n" * 495 + ".md", "version": sha(CORPUS["notes/a.md"])})
case("move too long destination", {"op": "move", "path": "notes/a.md", "destination": "notes/" + "n" * 496 + ".md", "version": sha(CORPUS["notes/a.md"])})

fixture = {
    "source": {p: hashlib.sha256((diary / p).read_bytes()).hexdigest() for p in SOURCES},
    "python": "%d.%d.%d" % sys.version_info[:3],
    "uid": UID,
    "layout": {"monthly_prefix": "", "entries_prefix": "Entries", "index_file": "INDEX.md",
               "month_file_template": "{year}-{month02}.md"},
    "before": before,
    "bulk": 501,
    "cases": records,
}
out.write_text(json.dumps(fixture, indent=0, ensure_ascii=False) + "\n", encoding="utf-8")
print("recorded", len(records), "cases")
