"""Record the frozen Python Diary corpus backends on synthetic tenants in temporary directories.

Sources (noevia-services diary/agent/): dedicated_storage.py (tenant_volume, check_volume),
local_storage.py (LocalCorpusBackend), storage.py (create_backend), diary_migration.py
(snapshot, corpus_settings, LegacyWriteGuard) and managed_storage.py (safe_key, used by snapshot).

  python3.12 tests/generate_fixtures.py --source <services>/diary/agent --out <file> [--check <committed>]

Runs in CI (.github/workflows/diary-corpus-backend.yml), never on MS02. Every tenant, file and
volume is synthetic and lives in a fresh temporary directory; no storage server, credential,
network or real Diary data is used. Absolute temporary paths are written as "$TMP", the
runner's uid as "$UID". `--check` exits 1 when the fresh recording differs from the committed one.
"""
from __future__ import annotations

import argparse
import ast
import base64
import hashlib
import importlib.util
import json
import os
import re
import shutil
import sys
import tempfile
import types
from pathlib import Path

SOURCES = ["dedicated_storage.py", "local_storage.py", "storage.py", "diary_migration.py", "managed_storage.py", "app.py"]
FIXED_NS = 1_731_600_000_123_456_789
UUID_A = "0f8e2d1c-3b4a-4c5d-9e6f-a1b2c3d4e5f6"
UUID_B = "1a2b3c4d-5e6f-4a7b-8c9d-0e1f2a3b4c5d"
UUID_C = "2b3c4d5e-6f7a-4b8c-9d0e-1f2a3b4c5d6e"


def load(agent: Path):
    """The shipped modules under a synthetic package; httpx/yaml are stubbed only to import them."""
    for name in ("httpx", "yaml"):
        sys.modules.setdefault(name, types.ModuleType(name))
    pkg = types.ModuleType("oracle")
    pkg.__path__ = [str(agent)]
    sys.modules["oracle"] = pkg
    closed = types.ModuleType("oracle.corpus_store")

    class StoreClosed(RuntimeError):
        pass

    closed.StoreClosed = StoreClosed
    sys.modules["oracle.corpus_store"] = closed  # local_storage imports only StoreClosed from it
    modules = {}
    for name in ("config", "tenant_writer", "dedicated_storage", "managed_storage", "local_storage",
                 "storage", "diary_migration"):
        spec = importlib.util.spec_from_file_location(f"oracle.{name}", agent / f"{name}.py")
        module = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = module
        spec.loader.exec_module(module)
        modules[name] = module
    return modules


class Recorder:
    def __init__(self, tmp: str):
        self.tmp = tmp

    def sub(self, value):
        if isinstance(value, str):
            return value.replace(self.tmp, "$TMP")
        if isinstance(value, list):
            return [self.sub(v) for v in value]
        if isinstance(value, dict):
            return {k: self.sub(v) for k, v in value.items()}
        return value

    def error(self, exc: BaseException) -> dict:
        out = {"type": type(exc).__name__, "message": self.sub(str(exc))}
        if isinstance(exc, OSError):
            out["errno"] = exc.errno
            out["filename"] = self.sub(exc.filename) if isinstance(exc.filename, str) else exc.filename
            out["filename2"] = self.sub(exc.filename2) if isinstance(exc.filename2, str) else exc.filename2
        cause = exc.__cause__
        if cause is not None:
            out["cause"] = type(cause).__name__
        return out


def expand(value, tmp):
    if isinstance(value, str):
        return value.replace("$TMP", tmp).replace("$UID", str(os.getuid()))
    if isinstance(value, list):
        return [expand(v, tmp) for v in value]
    if isinstance(value, dict):
        return {k: expand(v, tmp) for k, v in value.items()}
    return value


def setup(fs, tmp):
    """Synthetic filesystem steps, replayed identically by tests/differential.rs."""
    for step in fs:
        if "mkdir" in step:
            os.makedirs(os.path.join(tmp, step["mkdir"]), exist_ok=True)
        elif "write" in step:
            path = os.path.join(tmp, step["write"])
            os.makedirs(os.path.dirname(path), exist_ok=True)
            data = base64.b64decode(step["b64"]) if "b64" in step else step.get("text", "").encode()
            with open(path, "wb") as handle:
                handle.write(data)
        elif "symlink" in step:
            os.symlink(expand(step["target"], tmp), os.path.join(tmp, step["symlink"]))
        elif "chmod" in step:
            os.chmod(os.path.join(tmp, step["chmod"]), step["mode"])
        else:
            raise ValueError(step)


def touch_all(tmp):
    for base, dirs, files in os.walk(tmp):
        for name in dirs + files:
            os.utime(os.path.join(base, name), ns=(FIXED_NS, FIXED_NS), follow_symlinks=False)


def tree(tmp):
    rows = []
    for base, dirs, files in os.walk(tmp):
        dirs.sort()
        for name in sorted(dirs + files):
            path = os.path.join(base, name)
            rel = os.path.relpath(path, tmp)
            st = os.lstat(path)
            if os.path.islink(path):
                rows.append({"path": rel, "kind": "link", "target": Recorder(tmp).sub(os.readlink(path))})
            elif os.path.isdir(path):
                rows.append({"path": rel, "kind": "dir"})
            else:
                with open(path, "rb") as handle:
                    data = handle.read()
                rows.append({"path": rel, "kind": "file", "mode": st.st_mode & 0o7777,
                             "sha256": hashlib.sha256(data).hexdigest(), "size": len(data)})
    return rows


def volume_cases(mods):
    tv = mods["dedicated_storage"].tenant_volume
    marker = ".noevia-diary-volume"

    def vol(root, prefix="", **extra):
        return {"root": root, "prefix": prefix, **extra}

    good = [{"mkdir": "v/a"}, {"write": f"v/a/{marker}", "text": UUID_A + "\n"}]
    cases = [
        ("unset", [], None, UUID_A),
        ("empty", [], "", UUID_A),
        ("empty-object", [], "{}", UUID_A),
        ("array", [], "[]", UUID_A),
        ("not-json", [], "{nope", UUID_A),
        ("null-json", [], "null", UUID_A),
        ("found", good, {UUID_A: vol("$TMP/v/a", "diary")}, UUID_A),
        ("found-extra-keys", good, {UUID_A: vol("$TMP/v/a", "", reader_uid=1000, note="x")}, UUID_A),
        ("absent-user", good, {UUID_A: vol("$TMP/v/a")}, UUID_B),
        ("absent-user-unchecked-marker", [{"mkdir": "v/a"}], {UUID_A: vol("$TMP/v/a")}, UUID_B),
        ("uppercase-key", good, {UUID_A.upper(): vol("$TMP/v/a")}, UUID_A),
        ("braced-key", good, {"{" + UUID_A + "}": vol("$TMP/v/a")}, UUID_A),
        ("non-dict-volume", [], {UUID_A: "$TMP/v/a"}, UUID_A),
        ("missing-root", [], {UUID_A: {"prefix": ""}}, UUID_A),
        ("missing-prefix", good, {UUID_A: {"root": "$TMP/v/a"}}, UUID_A),
        ("relative-root", [], {UUID_A: vol("v/a")}, UUID_A),
        ("int-root", [], {UUID_A: vol(5)}, UUID_A),
        ("int-prefix", good, {UUID_A: vol("$TMP/v/a", 3)}, UUID_A),
        ("absolute-prefix", good, {UUID_A: vol("$TMP/v/a", "/diary")}, UUID_A),
        ("double-slash-prefix", good, {UUID_A: vol("$TMP/v/a", "a//b")}, UUID_A),
        ("dot-prefix", good, {UUID_A: vol("$TMP/v/a", "a/./b")}, UUID_A),
        ("dotdot-prefix", good, {UUID_A: vol("$TMP/v/a", "a/../b")}, UUID_A),
        ("trailing-slash-prefix", good, {UUID_A: vol("$TMP/v/a", "a/")}, UUID_A),
        ("backslash-prefix", good, {UUID_A: vol("$TMP/v/a", "a\\b")}, UUID_A),
        ("nested-prefix", good, {UUID_A: vol("$TMP/v/a", "a/b c/é")}, UUID_A),
        ("uid-bool", good, {UUID_A: vol("$TMP/v/a", reader_uid=True)}, UUID_A),
        ("uid-negative", good, {UUID_A: vol("$TMP/v/a", reader_uid=-1)}, UUID_A),
        ("uid-float", good, {UUID_A: vol("$TMP/v/a", reader_uid=1.0)}, UUID_A),
        ("uid-string", good, {UUID_A: vol("$TMP/v/a", reader_uid="1")}, UUID_A),
        ("uid-zero", good, {UUID_A: vol("$TMP/v/a", reader_uid=0)}, UUID_A),
        ("uid-null", good, {UUID_A: vol("$TMP/v/a", reader_uid=None)}, UUID_A),
        ("overlap-same", good + [{"mkdir": "v/b"}],
         {UUID_A: vol("$TMP/v/a"), UUID_B: vol("$TMP/v/a")}, UUID_A),
        ("overlap-nested", good + [{"mkdir": "v/a/inner"}],
         {UUID_A: vol("$TMP/v/a"), UUID_B: vol("$TMP/v/a/inner")}, UUID_A),
        ("overlap-parent", good + [{"mkdir": "v/a/inner"}],
         {UUID_B: vol("$TMP/v/a/inner"), UUID_A: vol("$TMP/v/a")}, UUID_A),
        ("overlap-via-symlink", good + [{"symlink": "v/alias", "target": "$TMP/v/a"}],
         {UUID_A: vol("$TMP/v/a"), UUID_B: vol("$TMP/v/alias")}, UUID_A),
        ("siblings-ok", good + [{"mkdir": "v/ab"}],
         {UUID_A: vol("$TMP/v/a"), UUID_B: vol("$TMP/v/ab")}, UUID_A),
        ("other-entry-invalid", good, {UUID_A: vol("$TMP/v/a"), UUID_B: vol("rel")}, UUID_A),
        ("marker-missing", [{"mkdir": "v/a"}], {UUID_A: vol("$TMP/v/a")}, UUID_A),
        ("marker-wrong", [{"mkdir": "v/a"}, {"write": f"v/a/{marker}", "text": UUID_B}],
         {UUID_A: vol("$TMP/v/a")}, UUID_A),
        ("marker-whitespace", [{"mkdir": "v/a"}, {"write": f"v/a/{marker}", "text": f" \t{UUID_A}\r\n　\x1f"}],
         {UUID_A: vol("$TMP/v/a")}, UUID_A),
        ("marker-inner-newline", [{"mkdir": "v/a"}, {"write": f"v/a/{marker}", "text": f"{UUID_A[:8]}\r{UUID_A[8:]}"}],
         {UUID_A: vol("$TMP/v/a")}, UUID_A),
        ("marker-symlink", [{"mkdir": "v/a"}, {"write": "v/real-marker", "text": UUID_A},
                            {"symlink": f"v/a/{marker}", "target": "$TMP/v/real-marker"}],
         {UUID_A: vol("$TMP/v/a")}, UUID_A),
        ("marker-dir", [{"mkdir": f"v/a/{marker}"}], {UUID_A: vol("$TMP/v/a")}, UUID_A),
        ("marker-bad-utf8", [{"mkdir": "v/a"}, {"write": f"v/a/{marker}", "b64": base64.b64encode(b"\xff" + UUID_A.encode()).decode()}],
         {UUID_A: vol("$TMP/v/a")}, UUID_A),
        ("root-missing", [], {UUID_A: vol("$TMP/v/none")}, UUID_A),
        ("root-is-file", [{"write": "v/file", "text": UUID_A}], {UUID_A: vol("$TMP/v/file")}, UUID_A),
        ("root-symlink", good + [{"symlink": "v/link", "target": "$TMP/v/a"}],
         {UUID_A: vol("$TMP/v/link", "p")}, UUID_A),
        ("root-dotdot", good + [{"mkdir": "v/x"}], {UUID_A: vol("$TMP/v/x/../a")}, UUID_A),
        ("root-loop", [{"mkdir": "v"}, {"symlink": "v/loop", "target": "$TMP/v/loop"}],
         {UUID_A: vol("$TMP/v/loop")}, UUID_A),
        ("root-nul", [], {UUID_A: vol("$TMP/v/a\u0000b")}, UUID_A),
        ("raw-duplicate-keys", good, '{"%s": {"root": "$TMP/v/none", "prefix": ""}, "%s": {"root": "$TMP/v/a", "prefix": "d"}}' % (UUID_A, UUID_A), UUID_A),
        ("raw-big-uid", good, '{"%s": {"root": "$TMP/v/a", "prefix": "", "reader_uid": 100000000000000000000000}}' % UUID_A, UUID_A),
    ]
    out = []
    for name, fs, env, user in cases:
        tmp = os.path.realpath(tempfile.mkdtemp(prefix="r17-vol-"))
        rec = Recorder(tmp)
        try:
            setup(fs, tmp)
            if env is None:
                raw = None
            elif isinstance(env, str):
                raw = expand(env, tmp)
            else:
                raw = json.dumps(expand(env, tmp))
            if raw is None:
                os.environ.pop("DIARY_LOCAL_VOLUMES", None)
            else:
                os.environ["DIARY_LOCAL_VOLUMES"] = raw
            try:
                expected = {"volume": rec.sub(tv(user))}
            except Exception as exc:  # noqa: BLE001 - the oracle's own exception is the record
                expected = {"error": rec.error(exc)}
            out.append({"name": name, "fs": fs, "env": rec.sub(raw) if raw is not None else None,
                        "user_id": user, "expected": expected})
        finally:
            os.environ.pop("DIARY_LOCAL_VOLUMES", None)
            shutil.rmtree(tmp, ignore_errors=True)
    return out


def b64(data):
    return base64.b64encode(data).decode()


def local_cases(mods):
    Local = mods["local_storage"].LocalCorpusBackend
    marker = ".noevia-diary-volume"
    put = lambda path, data, **kw: {"op": "put", "path": path, "b64": b64(data), **kw}  # noqa: E731
    get = lambda path: {"op": "get", "path": path}  # noqa: E731
    lst = lambda path: {"op": "list_dir", "path": path}  # noqa: E731
    cases = [
        ("fresh-root-created", [], {"root": "$TMP/t/corpus"}, [{"op": "tree"}, lst(""), get("2026/x.md")]),
        ("create-read-replace", [], {"root": "$TMP/c"}, [
            get("diary/2026-11.md"),
            put("diary/2026-11.md", b"# November\n"),
            get("diary/2026-11.md"),
            {"op": "get_text", "path": "diary/2026-11.md"},
            put("diary/2026-11.md", b"again"),
            put("diary/2026-11.md", b"stale", if_match='"sha256:00"'),
            put("diary/2026-11.md", b"# November\nmore\n",
                if_match='"sha256:%s"' % hashlib.sha256(b"# November\n").hexdigest()),
            put("diary/2026-11.md", b"overwrite", if_none_match=""),
            put("diary/new.md", b"made", if_none_match=""),
            put("diary/empty.md", b""),
            {"op": "tree"},
        ]),
        ("get-bounded", [{"write": "c/f.md", "text": "abcdef"}, {"write": "c/e.md", "text": ""}], {"root": "$TMP/c"}, [
            {"op": "get_bounded", "path": "f.md", "limit": 6},
            {"op": "get_bounded", "path": "f.md", "limit": 5},
            {"op": "get_bounded", "path": "f.md", "limit": 0},
            {"op": "get_bounded", "path": "e.md", "limit": 0},
            {"op": "get_bounded", "path": "e.md", "limit": -1},
            {"op": "get_bounded", "path": "f.md", "limit": -1},
            {"op": "get_bounded", "path": "f.md", "limit": -3},
            {"op": "get_bounded", "path": "missing.md", "limit": 4},
            {"op": "get_bounded", "path": "", "limit": 4},
        ]),
        ("text-replacement", [{"write": "c/bad.md", "b64": b64(b"a\xffb\xc3(\xe2\x82\xed\xa0\x80z\xf0\x9f\x98\xf4\x90\x80\x80!")}],
         {"root": "$TMP/c"}, [{"op": "get_text", "path": "bad.md"}, get("bad.md")]),
        ("nested-parents", [], {"root": "$TMP/c"}, [put("a/b/c/d.md", b"deep"), {"op": "tree"}, {"op": "touch_all"}, lst("a/b"), lst("/a/b/")]),
        ("paths", [{"mkdir": "c/in"}, {"mkdir": "out"}, {"write": "out/secret.md", "text": "no"},
                   {"symlink": "c/escape", "target": "$TMP/out"}, {"symlink": "c/inside", "target": "$TMP/c/in"}],
         {"root": "$TMP/c"}, [
            put("../x.md", b"x"),
            put("a/../../x.md", b"x"),
            put("/abs.md", b"slash"),
            put("//two.md", b"slashes"),
            put("a/./b.md", b"dot"),
            put("a/../c.md", b"back"),
            get("escape/secret.md"),
            put("escape/new.md", b"x"),
            put("inside/via.md", b"via link"),
            get("in/via.md"),
            {"op": "exists", "path": "escape/secret.md"},
            lst("escape"),
            {"op": "touch_all"},
            lst("inside"),
            get("a\u0000b.md"),
            put("é/ü ß.md", "Grüße".encode()),
            {"op": "tree"},
        ]),
        ("dir-and-file-conflicts", [{"mkdir": "c/dir"}, {"write": "c/file.md", "text": "f"}], {"root": "$TMP/c"}, [
            get("dir"),
            put("dir", b"x"),
            put("file.md/child.md", b"x"),
            put("file.md/deeper/child.md", b"x"),
            get("file.md/child.md"),
            {"op": "exists", "path": "file.md/child.md"},
            {"op": "create_directory", "path": "made"},
            {"op": "create_directory", "path": "made"},
            {"op": "create_directory", "path": "file.md"},
            {"op": "create_directory", "path": "no/parent"},
            {"op": "create_directory", "path": "file.md/sub"},
            {"op": "create_directory", "path": ""},
            {"op": "create_directory", "path": "../outside"},
            {"op": "tree"},
        ]),
        ("exists", [{"write": "c/f.md", "text": "f"}, {"mkdir": "c/d"}, {"symlink": "c/lf", "target": "$TMP/c/f.md"},
                    {"symlink": "c/broken", "target": "$TMP/c/nothing"}, {"symlink": "c/loop", "target": "$TMP/c/loop"}],
         {"root": "$TMP/c"}, [
            {"op": "exists", "path": p} for p in ("f.md", "d", "lf", "broken", "missing", "", "loop", "f.md/x")
        ]),
        ("listing", [{"write": "c/b.md", "text": "bb"}, {"write": "c/A.md", "text": "a"}, {"write": "c/a b.md", "text": "aaa"},
                     {"write": "c/C/x.md", "text": "x"}, {"write": "c/ä.md", "text": "u"}, {"write": "c/Z.md", "text": "z"},
                     {"write": "c/_.md", "text": "_"}, {"write": "c/.hidden", "text": "h"},
                     {"write": "outside.md", "text": "o"}, {"symlink": "c/out", "target": "$TMP/outside.md"},
                     {"symlink": "c/linkdir", "target": "$TMP/c/C"}, {"write": "c/f.md", "text": "f"}],
         {"root": "$TMP/c"}, [{"op": "touch_all"}, lst(""), lst("/"), lst("C"), lst("linkdir"), lst("f.md"), lst("missing"),
                              lst("missing/deeper")]),
        ("listing-broken-inside", [{"mkdir": "c"}, {"symlink": "c/broken", "target": "$TMP/c/none"}], {"root": "$TMP/c"},
         [{"op": "touch_all"}, lst("")]),
        ("listing-loop-child", [{"mkdir": "c"}, {"symlink": "c/loop", "target": "$TMP/c/loop"}], {"root": "$TMP/c"},
         [{"op": "touch_all"}, lst("")]),
        ("closed", [{"write": "c/f.md", "text": "f"}], {"root": "$TMP/c"}, [
            {"op": "close"}, get("f.md"), put("g.md", b"g"), put("deleted/tree.md", b"x"), {"op": "tree"}]),
        ("volume-ok", [{"mkdir": "v"}, {"write": f"v/{marker}", "text": UUID_A + "\n"}],
         {"root": "$TMP/v", "volume_identity": UUID_A}, [
            put("diary/x.md", b"x"), get("diary/x.md"), {"op": "touch_all"}, lst("diary"), {"op": "exists", "path": "diary/x.md"},
            {"op": "corrupt_marker"}, get("diary/x.md"), put("diary/y.md", b"y"), lst("diary"),
            {"op": "exists", "path": "diary/x.md"}, {"op": "create_directory", "path": "z"}]),
        ("volume-missing-root", [], {"root": "$TMP/v", "volume_identity": UUID_A}, [{"op": "tree"}]),
        ("volume-wrong", [{"mkdir": "v"}, {"write": f"v/{marker}", "text": UUID_B}], {"root": "$TMP/v", "volume_identity": UUID_A}, []),
        ("volume-empty-identity", [], {"root": "$TMP/v", "volume_identity": ""}, [{"op": "tree"}]),
        ("reader-uid", [], {"root": "$TMP/c", "reader_uid": "$UID"}, [put("x.md", b"owned"), {"op": "tree"}]),
        ("root-symlink", [{"mkdir": "real"}, {"symlink": "link", "target": "$TMP/real"}], {"root": "$TMP/link/sub"},
         [put("x.md", b"x"), {"op": "tree"}, {"op": "touch_all"}, lst("")]),
        ("root-dotdot", [{"mkdir": "a/b"}], {"root": "$TMP/a/b/../c"}, [put("x.md", b"x"), {"op": "tree"}]),
        ("root-under-file", [{"write": "f", "text": "f"}], {"root": "$TMP/f/c"}, []),
    ]
    out = []
    for name, fs, opened, steps in cases:
        tmp = os.path.realpath(tempfile.mkdtemp(prefix="r17-local-"))
        rec = Recorder(tmp)
        try:
            setup(fs, tmp)
            args = expand(opened, tmp)
            if isinstance(args.get("reader_uid"), str):
                args["reader_uid"] = int(args["reader_uid"])
            results = []
            try:
                backend = Local(args["root"], volume_identity=args.get("volume_identity"), reader_uid=args.get("reader_uid"))
                results.append({"op": "open", "expected": {"root": rec.sub(str(backend.root))}})
            except Exception as exc:  # noqa: BLE001
                results.append({"op": "open", "expected": {"error": rec.error(exc)}})
                backend = None
            for step in steps:
                if backend is None:
                    break
                op = step["op"]
                try:
                    if op == "tree":
                        value = tree(tmp)
                    elif op == "touch_all":
                        touch_all(tmp)
                        value = None
                    elif op == "corrupt_marker":
                        Path(args["root"], marker).write_text("someone-else")
                        value = None
                    elif op == "close":
                        value = backend.close()
                    elif op in ("get", "get_bounded"):
                        data, version = backend.get(step["path"]) if op == "get" else backend.get_bounded(step["path"], step["limit"])
                        value = {"b64": None if data is None else b64(data), "version": version}
                    elif op == "get_text":
                        text, version = backend.get_text(step["path"])
                        value = {"text": text, "version": version}
                    elif op == "put":
                        kwargs = {k: step[k] for k in ("if_match", "if_none_match") if k in step}
                        ok, version, status = backend.put(step["path"], base64.b64decode(step["b64"]), **kwargs)
                        value = {"ok": ok, "version": version, "status": status}
                    elif op == "create_directory":
                        value = backend.create_directory(step["path"])
                    elif op == "exists":
                        value = backend.exists(step["path"])
                    elif op == "list_dir":
                        value = backend.list_dir(step["path"])
                    else:
                        raise AssertionError(op)
                    expected = {"value": rec.sub(value)}
                except Exception as exc:  # noqa: BLE001
                    expected = {"error": rec.error(exc)}
                results.append({**step, "expected": expected})
            out.append({"name": name, "fs": fs, "open": opened, "steps": results})
        finally:
            for base, dirs, _ in os.walk(tmp):
                for d in dirs:
                    try:
                        os.chmod(os.path.join(base, d), 0o755)
                    except OSError:
                        pass
            shutil.rmtree(tmp, ignore_errors=True)
    return out


class Unsupported(Exception):
    pass


def factory_cases(mods):
    storage = mods["storage"]
    Config = mods["config"].Config
    seen = {}

    def fake(kind):
        class Fake:
            def __init__(self, *args, **kwargs):
                seen["value"] = {"kind": kind, "args": list(args), "kwargs": kwargs}
        return Fake

    fakes = {"local_storage": "LocalCorpusBackend", "webdav": "WebDAVCorpusBackend", "s3_storage": "S3CorpusBackend"}
    saved = {}
    for module, cls in fakes.items():
        name = f"oracle.{module}"
        saved[name] = sys.modules.get(name)
        stub = types.ModuleType(name)
        setattr(stub, cls, fake(module))
        sys.modules[name] = stub
    configs = [
        ("default", {}),
        ("local-explicit", {"corpus": {"backend": "local", "local": {"root": "/srv/diary", "volume_identity": UUID_A, "reader_uid": 99}}}),
        ("local-case-space", {"corpus": {"backend": "  LoCaL\n"}}),
        ("local-empty-root", {"corpus": {"backend": "local", "local": {"root": ""}}}),
        ("local-zero-root", {"corpus": {"backend": "local", "local": {"root": 0}}}),
        ("local-null-root", {"corpus": {"backend": "local", "local": {"root": None}}}),
        ("local-not-dict", {"corpus": {"backend": "local", "local": "x"}}),
        ("corpus-not-dict", {"corpus": "local"}),
        ("webdav-full", {"corpus": {"backend": "WebDAV", "webdav": {"base_url": "https://dav.example.invalid/remote.php/dav/files/qa", "username": "qa-user", "password": "qa-secret", "timeout_s": 15}}}),
        ("webdav-defaults", {"corpus": {"backend": "webdav"}}),
        ("webdav-timeout-string", {"corpus": {"backend": "webdav", "webdav": {"timeout_s": " 2.5 "}}}),
        ("webdav-timeout-float", {"corpus": {"backend": "webdav", "webdav": {"timeout_s": 0.25}}}),
        ("webdav-timeout-bool", {"corpus": {"backend": "webdav", "webdav": {"timeout_s": True}}}),
        ("webdav-timeout-null", {"corpus": {"backend": "webdav", "webdav": {"timeout_s": None}}}),
        ("webdav-timeout-bad", {"corpus": {"backend": "webdav", "webdav": {"timeout_s": "soon"}}}),
        ("webdav-username-null", {"corpus": {"backend": "webdav", "webdav": {"username": None, "password": 0}}}),
        ("s3-full", {"corpus": {"backend": "s3", "s3": {"endpoint_url": "https://s3.example.invalid", "bucket": "qa-bucket", "access_key": "qa-ak", "secret_key": "qa-sk", "session_token": "qa-st", "region": "eu-west-3", "prefix": "qa/diary", "timeout_s": "30"}}}),
        ("s3-defaults", {"corpus": {"backend": "s3"}}),
        ("s3-empty-region", {"corpus": {"backend": "s3", "s3": {"region": ""}}}),
        ("unsupported", {"corpus": {"backend": "ftp"}}),
        ("unsupported-null", {"corpus": {"backend": None}}),
        ("unsupported-bool", {"corpus": {"backend": True}}),
        ("unsupported-int", {"corpus": {"backend": 3}}),
        ("unsupported-quote", {"corpus": {"backend": "it's"}}),
        ("unsupported-unicode", {"corpus": {"backend": "lökal​"}}),
        ("managed-is-unsupported", {"corpus": {"backend": "managed"}}),
    ]
    out = []
    try:
        for name, data in configs:
            seen.clear()
            try:
                storage.create_backend(Config(data))
                expected = {"value": seen["value"]}
            except Exception as exc:  # noqa: BLE001
                expected = {"error": {"type": type(exc).__name__, "message": str(exc)}}
            out.append({"name": name, "config": data, "expected": expected})
    finally:
        for name, module in saved.items():
            if module is None:
                sys.modules.pop(name, None)
            else:
                sys.modules[name] = module
    return out


class MemoryBackend:
    """A listing-row and file-content oracle input; `bounded` adds get_bounded like the local backend."""

    def __init__(self, listings, files, bounded):
        self.listings, self.files, self.calls = listings, files, []
        if bounded:
            self.get_bounded = self._get_bounded

    def list_dir(self, path):
        self.calls.append(["list_dir", path])
        return [dict(row) for row in self.listings.get(path, [])]

    def get(self, path):
        self.calls.append(["get", path])
        data = self.files.get(path)
        return (None, None) if data is None else (data, '"e"')

    def _get_bounded(self, path, limit):
        self.calls.append(["get_bounded", path, limit])
        data = self.files.get(path)
        if data is None:
            return None, None
        if len(data) > limit:
            raise ValueError('Import file exceeds its safety limit')
        return data, '"e"'


def materialize(spec):
    """Listings and files from a compact spec; large synthetic shapes are described, not stored."""
    listings = {k: list(v) for k, v in spec.get("listings", {}).items()}
    files = {k: base64.b64decode(v) for k, v in spec.get("files", {}).items()}
    for k, v in spec.get("sized", {}).items():
        files[k] = bytes([v["byte"]]) * v["size"]
    wide = spec.get("wide_dirs")
    if wide:
        listings[wide["parent"]] = [{"name": f"d{i}", "path": f"{wide['parent']}/d{i}".lstrip("/"), "is_dir": True} for i in range(wide["count"])]
    many = spec.get("many_files")
    if many:
        rows = listings.setdefault(many["parent"], [])
        for i in range(many["count"]):
            path = f"{many['parent']}/f{i}.md".lstrip("/")
            rows.append({"name": f"f{i}.md", "path": path, "is_dir": False})
            files[path] = b"x"
    return listings, files


def row(name, path, is_dir=False, **extra):
    return {"name": name, "path": path, "is_dir": is_dir, **extra}


def snapshot_cases(mods):
    mig = mods["diary_migration"]
    MiB = 1024 * 1024
    t = lambda s: b64(s.encode())  # noqa: E731
    base = {
        "listings": {
            "diary": [row("2026", "diary/2026", True), row("index.md", "diary/index.md"), row("noevia-backups", "diary/noevia-backups", True),
                      row("Ünïcode 😀.md", "diary/Ünïcode 😀.md"), row("empty", "diary/empty", True)],
            "diary/2026": [row("11-November.md", "diary/2026/11-November.md"), row("noevia-backups", "diary/2026/noevia-backups", True)],
            "diary/2026/noevia-backups": [row("kept.md", "diary/2026/noevia-backups/kept.md")],
            "diary/empty": [],
        },
        "files": {"diary/2026/11-November.md": t("# November\n"), "diary/index.md": t("index\n"),
                  "diary/Ünïcode 😀.md": t("é\x00\"\\\n\t"), "diary/2026/noevia-backups/kept.md": t("kept")},
    }
    cases = [
        ("tree", base, "diary", False),
        ("tree-slashes", base, "/diary/", False),
        ("root-prefix", {"listings": {"": [row("a.md", "a.md"), row("noevia-backups", "noevia-backups", True), row("d", "d", True)],
                                      "d": [row("b.md", "d/b.md/")]},
                         "files": {"a.md": t("a"), "d/b.md": t("b")}}, "", False),
        ("empty", {"listings": {"diary": []}}, "diary", False),
        ("empty-allowed", {"listings": {"diary": [row("e", "diary/e", True)], "diary/e": []}}, "diary", True),
        ("only-backups", {"listings": {"diary": [row("noevia-backups", "diary/noevia-backups", True)]}}, "diary", False),
        ("name-empty", {"listings": {"diary": [row("", "diary/")]}}, "diary", False),
        ("name-slash", {"listings": {"diary": [row("a/b", "diary/a/b")]}}, "diary", False),
        ("name-dot", {"listings": {"diary": [row(".", "diary/.")]}}, "diary", False),
        ("name-dotdot", {"listings": {"diary": [row("..", "diary/..")]}}, "diary", False),
        ("name-backslash", {"listings": {"diary": [row("a\\b", "diary/a\\b")]}}, "diary", False),
        ("name-duplicate", {"listings": {"diary": [row("a.md", "diary/a.md"), row("a.md", "diary/a.md")]}, "files": {"diary/a.md": t("a")}}, "diary", False),
        ("name-missing", {"listings": {"diary": [{"path": "diary/x", "is_dir": False}]}}, "diary", False),
        ("name-nul", {"listings": {"diary": [row("a\x00b", "diary/a\x00b")]}, "files": {"diary/a\x00b": t("a")}}, "diary", False),
        ("path-escape", {"listings": {"diary": [row("a.md", "other/a.md")]}}, "diary", False),
        ("path-missing", {"listings": {"diary": [{"name": "a.md", "is_dir": False}]}}, "diary", False),
        ("path-trailing-slash-dir", {"listings": {"diary": [row("d", "diary/d//", True)], "diary/d": [row("x.md", "diary/d/x.md")]}, "files": {"diary/d/x.md": t("x")}}, "diary", False),
        ("is-dir-truthy", {"listings": {"diary": [row("d", "diary/d", 1), row("n", "diary/n", 0), row("s", "diary/s", "yes"), row("z", "diary/z", "")],
                                        "diary/d": [], "diary/s": []}, "files": {"diary/n": t("n"), "diary/z": t("z")}}, "diary", False),
        ("is-dir-missing", {"listings": {"diary": [{"name": "f", "path": "diary/f"}]}, "files": {"diary/f": t("f")}}, "diary", False),
        ("vanished", {"listings": {"diary": [row("a.md", "diary/a.md")]}}, "diary", False),
        ("backups-file-at-top", {"listings": {"diary": [row("noevia-backups", "diary/noevia-backups"), row("x", "diary/x")]}, "files": {"diary/x": t("x")}}, "diary", False),
        ("too-many-dirs", {"wide_dirs": {"parent": "diary", "count": 5001}, "listings": {"diary": []}}, "diary", True),
        ("dirs-at-limit", {"wide_dirs": {"parent": "diary", "count": 5000}, "listings": {"diary": []}}, "diary", True),
        ("too-many-files", {"many_files": {"parent": "diary", "count": 5001}}, "diary", False),
        ("files-at-limit", {"many_files": {"parent": "diary", "count": 5000}}, "diary", False),
        ("file-over-64", {"listings": {"diary": [row("big", "diary/big")]}, "sized": {"diary/big": {"size": 64 * MiB + 1, "byte": 97}}}, "diary", False),
        ("file-at-64", {"listings": {"diary": [row("big", "diary/big")]}, "sized": {"diary/big": {"size": 64 * MiB, "byte": 97}}}, "diary", False),
        ("total-over-256", {"listings": {"diary": [row(f"b{i}", f"diary/b{i}") for i in range(5)]},
                            "sized": {f"diary/b{i}": {"size": 52 * MiB, "byte": 98 + i} for i in range(5)}}, "diary", False),
    ]
    out = []
    for name, spec, prefix, allow_empty in cases:
        for bounded in (True, False):
            listings, files = materialize(spec)
            backend = MemoryBackend(listings, files, bounded)
            try:
                got, report = mig.snapshot(backend, prefix, allow_empty=allow_empty)
                expected = {"files": {k: {"size": len(v), "sha256": hashlib.sha256(v).hexdigest()} for k, v in got.items()},
                            "report": report}
            except Exception as exc:  # noqa: BLE001
                expected = {"error": {"type": type(exc).__name__, "message": str(exc)}}
            calls = backend.calls if len(backend.calls) <= 64 else {"count": len(backend.calls), "sha256": hashlib.sha256(json.dumps(backend.calls).encode()).hexdigest()}
            out.append({"name": name, "bounded": bounded, "spec": spec, "prefix": prefix, "allow_empty": allow_empty,
                        "expected": expected, "calls": calls})
    return out


def local_snapshot_cases(mods):
    Local = mods["local_storage"].LocalCorpusBackend
    mig = mods["diary_migration"]
    cases = [
        ("local-tree", [{"write": "c/diary/2026/11.md", "text": "n"}, {"write": "c/diary/index.md", "text": "i"},
                        {"write": "c/diary/noevia-backups/x.md", "text": "skip"}, {"mkdir": "c/diary/empty"},
                        {"write": "out.md", "text": "o"}, {"symlink": "c/diary/out.md", "target": "$TMP/out.md"},
                        {"symlink": "c/diary/alias", "target": "$TMP/c/diary/2026"}], "diary"),
        ("local-missing", [{"mkdir": "c"}], "diary"),
        ("local-root", [{"write": "c/a.md", "text": "a"}, {"write": "c/noevia-backups/b.md", "text": "b"}], ""),
    ]
    out = []
    for name, fs, prefix in cases:
        tmp = os.path.realpath(tempfile.mkdtemp(prefix="r17-snap-"))
        try:
            setup(fs, tmp)
            backend = Local(os.path.join(tmp, "c"))
            try:
                got, report = mig.snapshot(backend, prefix)
                expected = {"files": {k: {"size": len(v), "sha256": hashlib.sha256(v).hexdigest()} for k, v in got.items()},
                            "report": report}
            except Exception as exc:  # noqa: BLE001
                expected = {"error": {"type": type(exc).__name__, "message": str(exc)}}
            out.append({"name": name, "fs": fs, "prefix": prefix, "expected": expected})
        finally:
            shutil.rmtree(tmp, ignore_errors=True)
    return out


def settings_cases(mods):
    mig = mods["diary_migration"]
    Config = mods["config"].Config
    configs = [
        {},
        {"corpus": {"monthly_prefix": "Monthly", "entry_layout": "daily", "entries_prefix": "Entries", "index_file": "INDEX.md",
                    "month_file_template": "{year}-{month:02d}.md", "index_enabled": False, "root": "ignored", "backend": "local"}},
        {"corpus": {"monthly_prefix": None, "entry_layout": "", "index_enabled": 0}},
        {"corpus": {"index_enabled": True, "entries_prefix": ["x"]}},
    ]
    return [{"config": c, "expected": mig.corpus_settings(Config(c))} for c in configs]


def guard_cases(mods):
    Guard = mods["diary_migration"].LegacyWriteGuard

    class Managed:
        def __init__(self, active):
            self._active, self.events = active, []

        def active(self):
            self.events.append("active")
            return self._active

        def migration_lock(self):
            managed = self

            class Lock:
                def __enter__(self):
                    managed.events.append("lock")

                def __exit__(self, *exc):
                    managed.events.append("unlock")
                    return False
            return Lock()

    class Backend:
        def __init__(self, with_dir):
            self.events = []
            if with_dir:
                self.create_directory = lambda path: self.events.append(["create_directory", path]) or "made"

        def put(self, path, data, **kwargs):
            self.events.append(["put", path, b64(data), kwargs])
            return True, '"v"', 201

        def get(self, path):
            self.events.append(["get", path])
            return b"x", '"v"'

    out = []
    for active in (False, True):
        for with_dir in (False, True):
            for op in ("put", "create_directory", "write_transaction", "get"):
                managed, backend = Managed(active), Backend(with_dir)
                guard = Guard(backend, managed)
                try:
                    if op == "put":
                        value = list(guard.put("a.md", b"x", if_match='"v"'))
                    elif op == "create_directory":
                        value = guard.create_directory("d")
                    elif op == "write_transaction":
                        with guard.write_transaction():
                            managed.events.append("body")
                        value = None
                    else:
                        value = [b64(guard.get("a.md")[0]), guard.get("a.md")[1]]
                    expected = {"value": value}
                except Exception as exc:  # noqa: BLE001
                    expected = {"error": {"type": type(exc).__name__, "message": str(exc)}}
                out.append({"active": active, "backend_has_create_directory": with_dir, "op": op, "expected": expected,
                            "managed_events": managed.events, "backend_events": backend.events})
    return out


# Names the extracted app.py statements may use; anything else means the shipped code changed shape.
TENANT_NAMES = {"len", "user_id", "storage", "storage_header", "json", "base64", "volume", "_set_cfg", "cfg", "legacy_owner", "re",
                "region", "tenant_root", "fresh", "tenant_db", "local_root", "Path", "str", "any", "Exception"}


def tenant_choice(agent: Path):
    """app.py _build_tenant_state_locked's corpus choice, from `storage = None` to the second `fresh =`,
    compiled from the shipped source with _set_cfg (no FastAPI import, no managed activation)."""
    tree = ast.parse((agent / "app.py").read_text(encoding="utf-8"))
    funcs = {n.name: n for n in ast.walk(tree) if isinstance(n, ast.FunctionDef)}
    body = funcs["_build_tenant_state_locked"].body
    start = next(i for i, st in enumerate(body) if ast.unparse(st) == "storage = None")
    end = next(i for i, st in enumerate(body) if isinstance(st, ast.If) and ast.unparse(st.test).startswith("fresh and"))
    stmts = body[start:end]
    used = {n.id for st in stmts for n in ast.walk(st) if isinstance(n, ast.Name)}
    assert used <= TENANT_NAMES, sorted(used - TENANT_NAMES)
    params = ["cfg", "storage_header", "volume", "legacy_owner", "tenant_root", "tenant_db", "user_id"]
    func = ast.FunctionDef(
        name="corpus_choice",
        args=ast.arguments(posonlyargs=[], args=[ast.arg(arg=a) for a in params], kwonlyargs=[], kw_defaults=[], defaults=[]),
        body=stmts + [ast.parse("return fresh").body[0]], decorator_list=[], returns=None, type_params=[])
    module = ast.Module(body=[funcs["_set_cfg"], func], type_ignores=[])
    ast.fix_missing_locations(module)
    namespace = {"json": json, "base64": base64, "re": re, "Path": Path}
    exec(compile(module, "app.py:_build_tenant_state_locked", "exec"), namespace)  # noqa: S102 - the shipped source
    return namespace["corpus_choice"]


def header(descriptor):
    return base64.urlsafe_b64encode(json.dumps(descriptor).encode()).decode().rstrip("=")


def tenant_cases(mods, agent):
    choose = tenant_choice(agent)
    Config = mods["config"].Config
    local_base = {"retrieval": {"db_path": "$TMP/data/index.db"},
                  "corpus": {"backend": "local", "root": "Diary", "monthly_prefix": "Monthly",
                             "local": {"root": "$TMP/base-corpus"}, "webdav": {"remote_root": "R"}}}
    dav_base = {"corpus": {"backend": "webdav", "root": "Diary", "webdav": {"base_url": "https://dav.qa.example.invalid/remote.php/dav/files/qa",
                                                                         "username": "qa-user", "password": "qa-secret"}}}
    nextcloud = {"kind": "nextcloud", "baseUrl": "https://cloud.qa.example.invalid/remote.php/dav/files/qa", "username": "qa-user",
                 "secret": "qa-app-token", "corpusRoot": "Cowork/Diary"}
    s3 = {"kind": "s3", "baseUrl": "https://s3.qa.example.invalid", "bucket": "qa-bucket", "username": "QAKEY",
          "secret": "qa-secret", "region": "eu-west-3", "corpusRoot": "qa/diary"}
    volume = {"root": "$TMP/vol", "prefix": "d", "reader_uid": 1000}
    tenant_files = [{"write": "users/t/corpus/2026/x.md", "text": "x"}]
    cases = [
        ("fresh-local", local_base, None, None, False, []),
        ("existing-index", local_base, None, None, False, [{"write": "users/t/index.db", "text": ""}]),
        ("existing-corpus", local_base, None, None, False, tenant_files),
        ("empty-corpus-dir", local_base, None, None, False, [{"mkdir": "users/t/corpus"}]),
        ("corpus-is-file", local_base, None, None, False, [{"write": "users/t/corpus", "text": "f"}]),
        ("volume", local_base, None, volume, False, []),
        ("volume-and-descriptor", local_base, nextcloud, volume, False, []),
        ("volume-no-uid", local_base, None, {"root": "$TMP/vol", "prefix": ""}, False, []),
        ("nextcloud", local_base, nextcloud, None, False, []),
        ("webdav", local_base, {**nextcloud, "kind": "webdav"}, None, False, []),
        ("webdav-missing-fields", local_base, {"kind": "webdav"}, None, False, []),
        ("webdav-odd-values", local_base, {"kind": "webdav", "baseUrl": 5, "username": None, "secret": ["x"], "corpusRoot": 0}, None, False, []),
        ("s3", local_base, s3, None, False, []),
        ("s3-missing-fields", local_base, {"kind": "s3"}, None, False, []),
        ("local-descriptor", local_base, {"kind": "local", "corpusRoot": "ignored"}, None, False, []),
        ("unknown-kind", local_base, {"kind": "S3"}, None, False, []),
        ("empty-descriptor", local_base, {}, None, False, []),
        ("legacy-owner", local_base, None, None, True, []),
        ("legacy-owner-dav-base", dav_base, None, None, True, []),
        ("legacy-owner-nextcloud", local_base, nextcloud, None, True, []),
        ("legacy-owner-local-descriptor", dav_base, {"kind": "local"}, None, True, []),
        ("dav-base-tenant", dav_base, None, None, False, []),
        ("descriptor-string", local_base, "x", None, False, []),
        ("descriptor-list", local_base, [1], None, False, []),
        ("descriptor-int", local_base, 5, None, False, []),
        ("descriptor-empty-list", local_base, [], None, False, []),
        ("descriptor-zero", local_base, 0, None, False, []),
        ("descriptor-string-with-volume", local_base, "x", volume, False, []),
        ("base-root-int", {"corpus": {"backend": "local", "local": {"root": 5}}}, nextcloud, None, False, []),
        ("base-root-int-legacy", {"corpus": {"backend": "local", "local": {"root": 5}}}, None, None, True, []),
        ("base-s3-null", {"corpus": {"s3": None}}, s3, None, False, []),
        ("base-corpus-string", {"corpus": "x"}, None, None, False, []),
        ("base-corpus-list", {"corpus": []}, None, None, False, []),
        ("base-local-string", {"corpus": {"local": "x"}}, None, volume, False, []),
    ]
    for region in ["EU-West-3", " eu-west-3 ", "", None, "bad region!", "x" * 33, "x" * 32, 5, 1.5, True, "\u212a", {"a": 1}, "us_east"]:
        cases.append((f"s3-region-{json.dumps(region)}", local_base, {**s3, "region": region}, None, False, []))
    out = []
    for name, base, descriptor, vol, legacy, fs in cases:
        tmp = os.path.realpath(tempfile.mkdtemp(prefix="r17-tenant-"))
        rec = Recorder(tmp)
        try:
            setup(fs, tmp)
            cfg = Config(expand(json.loads(json.dumps(base)), tmp))
            tenant_root = Path(tmp) / "users" / "t"
            tenant_root.mkdir(parents=True, exist_ok=True)
            vol_value = expand(vol, tmp) if vol is not None else None
            try:
                fresh = choose(cfg, header(descriptor) if descriptor is not None else "", vol_value, legacy,
                               tenant_root, tenant_root / "index.db", UUID_A)
                expected = {"value": {"cfg": rec.sub(cfg.as_dict()), "fresh": fresh}}
            except Exception as exc:  # noqa: BLE001
                expected = {"error": rec.error(exc)}
            out.append({"name": name, "base": base, "descriptor": descriptor, "volume": vol, "legacy_owner": legacy,
                        "fs": fs, "expected": expected})
        finally:
            shutil.rmtree(tmp, ignore_errors=True)
    return out


def main() -> int:
    argp = argparse.ArgumentParser()
    argp.add_argument("--source", required=True, type=Path, help="noevia-services diary/agent directory")
    argp.add_argument("--out", required=True, type=Path)
    argp.add_argument("--check", type=Path, help="committed fixture to compare with")
    args = argp.parse_args()
    if sys.version_info[:2] != (3, 12):
        raise SystemExit("record with CPython 3.12 (the Diary image's Python)")
    os.umask(0o022)
    mods = load(args.source)
    data = {
        "generator": "crates/diary-corpus-backend/tests/generate_fixtures.py",
        "python": "3.12",
        "sources": {name: hashlib.sha256((args.source / name).read_bytes()).hexdigest() for name in SOURCES},
        "fixed_ns": FIXED_NS,
        "volume_cases": volume_cases(mods),
        "local_cases": local_cases(mods),
        "factory_cases": factory_cases(mods),
        "snapshot_cases": snapshot_cases(mods),
        "local_snapshot_cases": local_snapshot_cases(mods),
        "settings_cases": settings_cases(mods),
        "guard_cases": guard_cases(mods),
        "tenant_cases": tenant_cases(mods, args.source),
    }
    text = json.dumps(data, ensure_ascii=False, sort_keys=True, indent=1) + "\n"
    args.out.write_text(text, encoding="utf-8")
    if args.check is not None:
        committed = args.check.read_text(encoding="utf-8") if args.check.exists() else ""
        if committed != text:
            print(f"fixture differs from the fresh recording: {args.check}", file=sys.stderr)
            return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
