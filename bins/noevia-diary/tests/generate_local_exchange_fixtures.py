"""Records the Diary's POST /api/local-exchange (app.py `local_exchange`, with `MemoryBackend` and
`reference_text` in workspace_files.py, `_run_exchange` and `exchange_stream`) over a deterministic
stub engine, for tests/local_exchange.rs.

Run with CPython 3.12 and the frozen noevia-services checkout (read-only):

    python3.12 -I tests/generate_local_exchange_fixtures.py <services>/diary tests/local-exchange-fixtures.json

One run per base configuration (a daily layout; a monthly layout with a named month template, a
monthly prefix, a corpus root and INDEX.md enabled, all of which a local exchange overrides), each
in its own process: the app is imported in a clean environment and called through FastAPI's
TestClient (no lifespan). The stub engine answers `/v1/models`, `/v1/embeddings` (counted: a local
exchange asks for none) and `/v1/chat/completions` by fixed rules; every chat request and its
reply are recorded, so the Rust side replays the replies by request and so checks that it sends
the same requests. Recorded per case: the request (large ones as a `$files` / `$message_chars`
rule both sides expand; the others also as `sent`, the exact bytes, which keep the key order), the headers rule, the status and the JSON reply, the text of a reply
that is no JSON, or the stream's events, and the chat requests. `native: false` marks what the
Rust side leaves to the child. Exchange ids (random UUIDs) are masked. Synthetic text only; no
real model, no tenant data.
"""
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

if sys.version_info[:2] != (3, 12):
    sys.exit("record with CPython 3.12")
diary = Path(sys.argv[1]).resolve()
out = Path(sys.argv[2]).resolve()
RUNS = ["daily", "monthly"]
if len(sys.argv) < 4:
    # The parent: one child per base configuration, merged into one fixture.
    runs = []
    for layout in RUNS:
        done = subprocess.run([sys.executable, "-I", __file__, str(diary), str(out), layout],
                              capture_output=True, text=True, timeout=600)
        if done.returncode != 0:
            sys.exit(f"the {layout} run failed:\n{done.stdout}\n{done.stderr}")
        runs.append(json.loads(done.stdout.splitlines()[-1]))
    fixture = {**runs[0]["common"], "runs": [r["run"] for r in runs]}
    out.write_text(json.dumps(fixture, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
    print("recorded", sum(len(r["cases"]) for r in fixture["runs"]), "cases;",
          sum(len(c["chat"]) for r in fixture["runs"] for c in r["cases"]), "chat calls")
    sys.exit(0)

LAYOUT = sys.argv[3]
SOURCES = ["agent/app.py", "agent/workspace_files.py", "agent/streaming.py", "agent/pipeline.py", "agent/context.py",
           "agent/llm.py", "agent/corpus_store.py", "agent/retrieval.py", "agent/embedding.py",
           "config/prompts/logging.md", "config/prompts/system.md"]
UID = "3e7a1c94-52b6-4f08-9a1d-6c5b4e3f2a10"
TOKEN = "qa-service-token-local"
THINKING_HINT = ("Output must be the final answer only. Do not show reasoning; do not wrap the answer in "
                 "quotes or code fences.")
DIM = 16
scratch = Path(tempfile.mkdtemp(prefix="qa-local-exchange-"))


def vector(text):
    v = [0.0] * DIM
    for word in text.lower().split():
        h = hashlib.sha256(word.encode()).digest()
        for i in range(DIM):
            v[i] += (h[i] - 127.5) / 127.5
    norm = sum(x * x for x in v) ** 0.5 or 1.0
    return [x / norm for x in v]


CALLS = []
EMBEDDINGS = [0]


def chat_reply(payload):
    """(status, body) for one chat request, by fixed rules on its messages."""
    messages = payload.get("messages") or []
    system = messages[0].get("content", "") if messages else ""
    last = messages[-1].get("content", "") if messages else ""
    text = "\n".join(m.get("content", "") for m in messages if isinstance(m.get("content"), str))
    if system == THINKING_HINT:
        if "QA-AUXFAIL" in last:
            return 500, {"error": "synthetic aux failure"}
        if "Verdict (LOG or SKIP):" in last:
            content = "SKIP" if "QA-SKIP" in last else "LOG"
        elif "Assistant reply to convert:" in last:
            content = "The diary companion noted a synthetic QA exchange."
        else:
            content = "NO"
        return 200, {"choices": [{"message": {"content": content}, "finish_reason": "stop"}]}
    question = last
    if "QA-FAIL" in question:
        return 500, {"error": "synthetic engine failure"}
    if "QA-EMPTY" in question:
        content, finish = "", "stop"
    elif "QA-CAPPED" in question:
        content, finish = "", "length"
    elif "QA-TRUNC" in question:
        content, finish = "A partial synthetic QA answer that the cap cut off", "length"
    else:
        seen = "reference" if "QA reference" in text else "no reference"
        content, finish = f"A synthetic QA reply ({seen}, {len(messages)} messages).\n[LOG: ok]", "stop"
    return 200, {"choices": [{"message": {"content": content}, "finish_reason": finish}]}


class Engine(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def _send(self, status, body, content_type="application/json"):
        data = body.encode() if isinstance(body, str) else json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path.endswith("/models"):
            self._send(200, {"data": [{"id": "qa-chat"}, {"id": "qa-aux"},
                                      {"id": "qa-embed", "status": {"value": "loaded", "args": ["--embedding"]}}]})
        else:
            self._send(404, {"error": "not found"})

    def do_POST(self):
        payload = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"{}")
        if self.path.endswith("/embeddings"):
            EMBEDDINGS[0] += 1
            inputs = payload["input"] if isinstance(payload["input"], list) else [payload["input"]]
            self._send(200, {"data": [{"index": i, "embedding": vector(t)} for i, t in enumerate(inputs)]})
            return
        status, body = chat_reply(payload)
        if payload.get("stream") and status == 200:
            choice = body["choices"][0]
            chunks = [{"choices": [{"delta": {"content": choice["message"]["content"]}}]},
                      {"choices": [{"delta": {}, "finish_reason": choice["finish_reason"]}]}]
            text = "".join("data: " + json.dumps(c) + "\n\n" for c in chunks) + "data: [DONE]\n\n"
            CALLS.append({"request": payload, "status": 200, "reply": text, "stream": True})
            self._send(200, text, "text/event-stream")
            return
        CALLS.append({"request": payload, "status": status, "reply": json.dumps(body), "stream": False})
        self._send(status, body)


engine = ThreadingHTTPServer(("127.0.0.1", 0), Engine)
threading.Thread(target=engine.serve_forever, daemon=True).start()
base = f"http://127.0.0.1:{engine.server_address[1]}/v1"
state_dir = scratch / "state"
state_dir.mkdir()
CORPUS_CONFIG = {
    "daily": ("corpus:\n  backend: local\n  root: ''\n  monthly_prefix: ''\n  entry_layout: daily\n"
              "  entries_prefix: Entries\n  index_enabled: false\n  month_file_template: '{year}-{month02}.md'\n"
              "  index_file: INDEX.md\n"),
    "monthly": ("corpus:\n  backend: local\n  root: QA Root\n  monthly_prefix: Journal\n  entry_layout: monthly\n"
                "  entries_prefix: QA Entries\n  index_enabled: true\n"
                "  month_file_template: 'Diary - {month_name} {year}.md'\n  index_file: INDEX.md\n"),
}[LAYOUT]
# What the Rust process is given of the base corpus settings (the child's start-up config).
CORPUS_SETTINGS = {
    "daily": {"entry_layout": "daily", "entries_prefix": "Entries", "index_enabled": False,
              "month_file_template": "{year}-{month02}.md", "monthly_prefix": "", "index_file": "INDEX.md"},
    "monthly": {"entry_layout": "monthly", "entries_prefix": "QA Entries", "index_enabled": True,
                "month_file_template": "Diary - {month_name} {year}.md", "monthly_prefix": "Journal",
                "index_file": "INDEX.md"},
}[LAYOUT]
CONFIG = (
    "llm:\n"
    f"  base_url: {base}\n  chat_model: qa-chat\n  embed_model: qa-embed\n  timeout_s: 20\n  max_retries: 1\n"
    f"  aux:\n    base_url: {base}\n    model: qa-aux\n"
    + CORPUS_CONFIG +
    f"  local:\n    root: {scratch / 'default'}\n"
    f"retrieval:\n  db_path: {state_dir / 'index.db'}\n  top_k: 4\n  min_score: 0.0\n  max_context_tokens: 900\n"
    "context:\n  max_today_tokens: 600\n  max_standing_tokens: 300\n  direct_past_days: 3\n  max_direct_past_tokens: 400\n"
    f"ui:\n  auth_token: {TOKEN}\n"
)
(scratch / "config.yaml").write_text(CONFIG, encoding="utf-8")
os.environ.clear()
os.environ.update({"PATH": "/usr/bin:/bin", "HOME": str(scratch / "home"), "TZ": "UTC",
                   "DIARY_CONFIG": str(scratch / "config.yaml"), "DIARY_ALLOW_OPEN": "1",
                   "DIARY_CORPUS_WRITE_IMPL": "python"})
os.chdir(scratch)
sys.path.insert(0, str(diary))
# sqlite-vec 0.1.9 does not enable extension loading itself; allow it per connection only, as the
# Diary's tests/conftest.py does (retrieval is on, as in the image).
import sqlite_vec  # noqa: E402
_plain_load = sqlite_vec.load


def _load(conn):
    conn.enable_load_extension(True)
    try:
        return _plain_load(conn)
    finally:
        conn.enable_load_extension(False)


sqlite_vec.load = _load
import logging  # noqa: E402
logging.disable(logging.CRITICAL)
from fastapi.testclient import TestClient  # noqa: E402
from agent import app as appmod  # noqa: E402

client = TestClient(appmod.app, raise_server_exceptions=False)
WHEN = "2026-01-06T09:15:00+00:00"
DAILY = {
    "Entries/2026/January/January 2, 2026.md":
        "## Friday, January 2, 2026\n\n### 08:30 — Garden\n\n**Me:** Synthetic QA plan: plant beans by the canal wall.\n",
    "Entries/2026/January/January 4, 2026.md":
        "## Sunday, January 4, 2026\n\n### 18:00 — Kites\n\n**Me:** Flew the teal kite with Qa Orrin Vell at the quay.\n",
    "Entries/2026/January/January 6, 2026.md":
        "## Tuesday, January 6, 2026\n\n### 07:45 — Morning\n\n**Me:** Synthetic QA walk along the canal before work.\n",
    "AI Memory/notes.md": "QA memory: prefers short answers.\n",
}
MONTH = ("## Sunday, January 4, 2026\n\n### 18:00 — Kites\n\n**Me:** Flew the teal kite with Qa Orrin Vell at the quay.\n\n"
         "## Tuesday, January 6, 2026\n\n### 07:45 — Morning\n\n**Me:** Synthetic QA walk along the canal before work.\n")
# More than eight files, some holding the question's words (also beyond ASCII), in a fixed order.
MANY = {f"Notes/qa-{i:02}.md": text for i, text in enumerate([
    "Nothing of note in this synthetic QA file.\n",
    "The CANAL was calm. A kite flew.\n",
    "Der Café-Plan für QA: Straße fegen.\n",
    "ΣΟΦΟΣ wrote this synthetic line.\n",
    "canal canal canal\n",
    "A kite, a Canal and a café.\n",
    "σοφος and the STRASSE.\n",
    "Plain filler one.\n",
    "Plain filler two.\n",
    "kite_canal is one word here.\n",
    "The straße by the canal: kite weather.\n",
])}
MEMORY = {
    "memory.md": "QA root memory.\n",
    "Context.MD": "QA root context, upper-case name.\n",
    "notes.md": "QA root notes: not a memory file.\n",
    "AI Memory/b.md": "QA memory b.\n",
    "AI Memory/a.md": "QA memory a.\n",
    "AI Memory/empty.md": "",
    "AI Memory/deep/c.md": "QA memory in a folder: not read.\n",
    "memory/m.md": "QA lower memory.\n",
    "Memory/M.md": "QA upper memory.\n",
    "context/long.md": "QA long context. " + "q" * 5000,
}


def req(message, **extra):
    return {"message": message, "entryTime": WHEN, "files": DAILY, **extra}


# (label, request, headers rule, native)
COMMON = [
    ("plain", req("What did I write about the canal?"), {}, True),
    ("no-files", req("A first synthetic QA entry.", files={}), {}, True),
    ("skip", req("QA-SKIP is the diary formatted right?"), {}, True),
    ("history", req("With whom?", history=[
        {"role": "user", "content": "An unanswered QA question"},
        {"role": "user", "content": "Did I fly a kite?"},
        {"role": "assistant", "content": "Yes, the teal one."},
        "not a turn", {"role": "system", "content": "QA system turn"}, {"role": "user", "content": 7},
        {"role": "assistant", "content": "A QA reply with no question before the next."},
    ]), {}, True),
    ("history-long", req("And the last of them?", history=[
        {"role": "user" if i % 2 == 0 else "assistant", "content": f"QA turn {i}"} for i in range(22)]), {}, True),
    ("extra", req("Anything to add?", extrasEnabled=True, extraContext="QA reference: a synthetic note."), {}, True),
    ("extra-off", req("Anything to add, unasked?", extraContext="QA reference: not enabled."), {}, True),
    ("entry-day", req("What about the garden?", entryDay="2026-01-02"), {}, True),
    ("new-day", req("A synthetic QA entry for a day without a file.", entryDay="2026-01-05"), {}, True),
    ("reference-order", req("Where is the Café plan? ΣΟΦΟΣ straße, canal kite", files=MANY), {}, True),
    ("memory", req("What do you remember?", files=MEMORY), {}, True),
    ("truncated", req("QA-TRUNC tell me everything"), {}, True),
    ("empty", req("QA-EMPTY say nothing"), {}, True),
    ("capped", req("QA-CAPPED say nothing, at length"), {}, True),
    ("fail", req("QA-FAIL break"), {}, True),
    ("aux-fail", req("QA-AUXFAIL keep it anyway"), {}, True),
    ("upper-case-tenant", req("Does an upper-case tenant id work?"), {"uid": UID.upper()}, True),
    ("stream", req("Streamed: the kite?", stream=True), {}, True),
    ("stream-no-files", req("Streamed first QA entry.", stream=True, files={}), {}, True),
    ("stream-skip", req("QA-SKIP streamed formatting", stream=True), {}, True),
    ("stream-fail", req("QA-FAIL streamed", stream=True), {}, True),
    ("stream-empty", req("QA-EMPTY streamed", stream=True), {}, True),
    ("stream-capped", req("QA-CAPPED streamed", stream=True), {}, True),
    ("stream-truncated", req("QA-TRUNC streamed", stream=True), {}, True),
    ("stream-not-true", req("Stream asked with a 1?", stream=1), {}, True),
    # The refusals before the exchange.
    ("invalid-tenant", req("Whose is this?"), {"uid": "not-a-tenant"}, True),
    ("no-tenant", req("Whose is this?"), {"uid": ""}, True),
    ("files-missing", {"message": "No files at all", "entryTime": WHEN}, {}, True),
    ("files-list", req("Files as a list", files=["a.md"]), {}, True),
    ("files-null", req("Files null", files=None), {}, True),
    ("files-too-many", {"message": "Too many", "entryTime": WHEN, "$files": {"count": 501, "bytes": 1}}, {}, True),
    ("file-too-large", {"message": "Too large", "entryTime": WHEN, "$files": {"count": 1, "bytes": 524289}}, {}, True),
    ("files-total-too-large", {"message": "Too much", "entryTime": WHEN, "$files": {"count": 25, "bytes": 524288}},
     {}, True),
    ("file-not-text", req("A file that is a number", files={"a.md": 7}), {}, True),
    ("path-not-markdown", req("A text file", files={"a.txt": "QA"}), {}, True),
    ("path-dotted", req("A dotted folder", files={".obsidian/a.md": "QA"}), {}, True),
    ("path-parent", req("A parent path", files={"a/../b.md": "QA"}), {}, True),
    ("path-backslash", req("A backslash path", files={"a\\b.md": "QA"}), {}, True),
    ("path-before-text", req("The first bad entry wins", files={"ok.md": 7, "bad.txt": "QA"}), {}, True),
    ("message-missing", {"entryTime": WHEN, "files": DAILY}, {}, True),
    ("message-blank", req(" \t\n"), {}, True),
    ("message-not-text", req(["QA"]), {}, True),
    ("message-too-long", {"entryTime": WHEN, "files": DAILY, "$message_chars": 32001}, {}, True),
    ("bad-entry", {**req("Naive time?"), "entryTime": "2026-01-06T09:15:00"}, {}, True),
    ("future-day", req("A day ahead?", entryDay="2026-01-07"), {}, True),
    ("stream-bad-entry", {**req("Streamed naive", stream=True), "entryTime": "2026-01-06T09:15"}, {}, True),
    ("files-before-message", {"entryTime": WHEN, "files": {"a.txt": "QA"}}, {}, True),
    # The child's: credentials, and what the Rust side does not reproduce.
    ("unauthorized", req("No token"), {"auth": False}, False),
    ("wrong-token", req("A wrong token"), {"auth": "qa-wrong-token"}, False),
    ("body-list", {"$raw": "[1]"}, {}, False),
    ("body-not-json", {"$raw": "{\"message\": "}, {}, False),
    ("history-null", req("History null", history=None), {}, False),
    ("history-text", req("History as text", history="QA"), {}, False),
    ("entry-day-basic-form", req("A day in the basic form", entryDay="20260105"), {}, False),
]
MONTHLY = [
    ("month-existing", {"message": "What did I write about the canal?", "entryTime": WHEN,
                        "files": {"Diary - January 2026.md": MONTH, "INDEX.md": "# QA index\n",
                                  "AI Memory/notes.md": "QA memory: prefers short answers.\n"}}, {}, True),
    ("month-none", {"message": "A first synthetic QA month.", "entryTime": WHEN, "files": {}}, {}, True),
    ("month-under-prefix", {"message": "A month file under the base prefix is not listed.", "entryTime": WHEN,
                            "files": {"Journal/Diary - January 2026.md": MONTH}}, {}, True),
    ("month-other", {"message": "Another month exists already.", "entryTime": WHEN,
                     "files": {"Diary - December 2025.md": "## Monday, December 1, 2025\n\n### 08:00 — QA\n\n**Me:** Synthetic.\n"}},
     {}, True),
    ("month-seed-exists", {"message": "One seed file is there already.", "entryTime": WHEN,
                           "files": {"AI Memory/README.md": "QA's own readme.\n"}}, {}, True),
    ("month-stream", {"message": "Streamed into the month.", "entryTime": WHEN, "stream": True,
                      "files": {"Diary - January 2026.md": MONTH}}, {}, True),
]
CASES = COMMON if LAYOUT == "daily" else MONTHLY


def expand(request):
    """The request a case's rule stands for (tests/local_exchange.rs expands it the same way)."""
    request = dict(request)
    spec = request.pop("$files", None)
    if spec:
        request["files"] = {f"QA big/f{i:03}.md": "q" * spec["bytes"] for i in range(spec["count"])}
    chars = request.pop("$message_chars", None)
    if chars:
        request["message"] = "q" * chars
    return request


xids = {}


def mask(text):
    def sub(m):
        return xids.setdefault(m.group(0), f"XID-{len(xids) + 1}")
    return re.sub(r"[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}",
                  lambda m: m.group(0) if m.group(0) == UID else sub(m), text)


def masked(value):
    return json.loads(mask(json.dumps(value, ensure_ascii=False)))


def events(text):
    return [masked(json.loads(frame[len("data: "):])) for frame in text.split("\n\n") if frame.startswith("data: ")]


records = []
for label, request, rule, native in CASES:
    start, embedded = len(CALLS), EMBEDDINGS[0]
    headers = {"Content-Type": "application/json"}
    if rule.get("auth", True) is True:
        headers["Authorization"] = f"Bearer {TOKEN}"
    elif rule.get("auth"):
        headers["Authorization"] = f"Bearer {rule['auth']}"
    if rule.get("uid", UID):
        headers["X-Cowork-User-ID"] = rule.get("uid", UID)
    raw = request["$raw"] if "$raw" in request else json.dumps(expand(request))
    with client.stream("POST", "/api/local-exchange", content=raw.encode(), headers=headers) as r:
        text = r.read().decode()
        status = r.status_code
        kind = r.headers.get("content-type", "")
    if kind.startswith("text/event-stream"):
        reply = {"events": events(text)}
    else:
        try:
            reply = {"json": masked(json.loads(text))}
        except ValueError:
            reply = {"text": text}
    chat = [{"request": c["request"], "status": c["status"], "reply": c["reply"], "stream": c["stream"]}
            for c in CALLS[start:]]
    # The bytes as sent, for requests small enough to keep: a JSON object's key order (the order of
    # `files`) is part of the request, and a reader that sorts keys would lose it.
    sent = {} if any(k in request for k in ("$raw", "$files", "$message_chars")) else {"sent": raw}
    records.append({"case": label, "request": request, **sent, "headers": rule, "native": native, "status": status,
                    **reply, "chat": chat, "embeddings": EMBEDDINGS[0] - embedded})

# The base state as the exchanges used it: its embedding target, prompt, cap and config.
state = appmod.get_state()
target = state.retrieval.embedding.active()
cfg = state.cfg
templates = __import__("yaml").safe_load((diary / "config/prompts/logging.md").read_text(encoding="utf-8"))
print(json.dumps({
    "common": {
        "source": {p: hashlib.sha256((diary / p).read_bytes()).hexdigest() for p in SOURCES},
        "python": "%d.%d.%d" % sys.version_info[:3],
        "uid": UID,
        "token": TOKEN,
        "embedding_target": {"base_url": target.base_url, "model": target.model, "profile": target.profile},
        "settings": {
            "cfg": {"context": cfg.get("context") or {},
                    "retrieval": {**(cfg.get("retrieval") or {}), "db_path": "", "embedding_state_path": ""}},
            "max_answer_tokens": state.max_answer_tokens,
            "system_prompt": state.assembler._system_prompt(),
            "templates": templates,
        },
    },
    "run": {
        "layout": LAYOUT,
        "config_yaml": CONFIG.replace(base, "STUB").replace(str(scratch), "SCRATCH"),
        "corpus": CORPUS_SETTINGS,
        "sessions_left": sorted(k.split(":")[0] for k in appmod.SESSIONS),
        "cases": records,
    },
}, ensure_ascii=False))
engine.shutdown()
