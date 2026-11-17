"""Record the frozen Python WebDAV corpus backend (noevia-services diary/agent/webdav.py) against a stub.

  python3.12 tests/generate_webdav_fixtures.py --source <services>/diary/agent --out <file> [--check <committed>]

Runs in CI with httpx at the services pin's constraints; never on MS02. The server is an in-memory
WebDAV stub behind httpx.MockTransport in two dialects: `classic` (honours If-None-Match and If-Match)
and `space` (the second server type of track S1: a `/dav/spaces/<id>/` address that ignores
If-None-Match: * on PUT, and answers 425 for a file still being processed). No network, synthetic QA
names and data, the retry sleep recorded instead of slept. Every request (method, raw path, the headers
that matter, body digest) and reply is recorded for tests/webdav.rs to replay.
"""
from __future__ import annotations

import argparse
import base64
import hashlib
import importlib.util
import json
import sys
import time
import types
from pathlib import Path
from urllib.parse import quote, unquote

import httpx

SOURCES = ["webdav.py", "util.py"]
HEADERS = ("host", "authorization", "accept-encoding", "if-match", "if-none-match", "content-type", "depth")


def load(agent: Path):
    pkg = types.ModuleType("oracle")
    pkg.__path__ = [str(agent)]
    sys.modules["oracle"] = pkg
    backoff = types.ModuleType("oracle.storage_backoff")

    class StorageReply(ValueError):
        pass

    backoff.StorageReply = StorageReply
    backoff.gate_for = lambda *parts: None  # the storage gate is its own port (diary-storage-backoff)
    sys.modules["oracle.storage_backoff"] = backoff
    modules = {}
    for name in ("util", "webdav"):
        spec = importlib.util.spec_from_file_location(f"oracle.{name}", agent / f"{name}.py")
        module = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = module
        spec.loader.exec_module(module)
        modules[name] = module
    return modules


class Stub:
    def __init__(self, base_path, dialect="classic", files=None, dirs=(), processing=(), gzip_etags=False,
                 script=(), absolute_hrefs=False):
        self.base = base_path  # decoded, ends with "/"
        self.dialect, self.gzip, self.absolute = dialect, gzip_etags, absolute_hrefs
        self.files = {k: v.encode() if isinstance(v, str) else v for k, v in (files or {}).items()}
        self.dirs = set(dirs) | {""}
        for key in self.files:
            parts = key.split("/")[:-1]
            for i in range(1, len(parts) + 1):
                self.dirs.add("/".join(parts[:i]))
        self.processing = set(processing)
        self.script = [dict(s) for s in script]
        self.transcript = []

    def etag(self, data):
        core = hashlib.md5(data).hexdigest()
        return f'"{core}-gzip"' if self.gzip else f'"{core}"'

    def handle(self, request: httpx.Request) -> httpx.Response:
        raw = request.url.raw_path.decode("ascii")
        body = request.content
        entry = {"method": request.method, "path": raw.split("?", 1)[0],
                 "query": [list(item) for item in request.url.params.multi_items()],
                 "headers": {k: request.headers[k] for k in HEADERS if k in request.headers},
                 "body_sha256": hashlib.sha256(body).hexdigest(), "body_len": len(body)}
        response = self.reply(request, raw, body)
        entry["response"] = {"status": response.status_code,
                             "headers": {k: v for k, v in response.headers.items() if k.lower() != "content-length"},
                             "b64": base64.b64encode(response.content).decode()}
        self.transcript.append(entry)
        return response

    def reply(self, request, raw, body):
        for i, rule in enumerate(self.script):
            if rule["method"] == request.method and rule.get("contains", "") in unquote(raw):
                self.script.pop(i)
                body = rule.get("body", "").encode("latin-1" if rule.get("latin1") else "utf-8")
                return httpx.Response(rule["status"], headers=rule.get("headers", {}), content=body)
        path = unquote(raw.split("?", 1)[0])
        assert path.startswith(self.base), (path, self.base)
        rel = path[len(self.base):]
        key = rel.rstrip("/")
        method = request.method
        if method == "GET":
            if key in self.files:
                return httpx.Response(200, headers={"ETag": self.etag(self.files[key])}, content=self.files[key])
            return httpx.Response(404, content=b"<d:error xmlns:d=\"DAV:\"/>")
        if method == "HEAD":
            if key in self.processing:
                return httpx.Response(425)
            if key in self.files:
                return httpx.Response(200, headers={"ETag": self.etag(self.files[key])})
            return httpx.Response(200 if key in self.dirs else 404)
        if method == "MKCOL":
            if key in self.dirs or key in self.files:
                return httpx.Response(405)
            if key.rsplit("/", 1)[0] not in self.dirs if "/" in key else False:
                return httpx.Response(409)
            self.dirs.add(key)
            return httpx.Response(201)
        if method == "PUT":
            parent = key.rsplit("/", 1)[0] if "/" in key else ""
            if parent not in self.dirs:
                return httpx.Response(409)
            im, inm = request.headers.get("if-match"), request.headers.get("if-none-match")
            if im is not None and (key not in self.files or self.etag(self.files[key]) != im):
                return httpx.Response(412)
            if inm == "*" and key in self.files and self.dialect == "classic":
                return httpx.Response(412)
            created = key not in self.files
            self.files[key] = body
            return httpx.Response(201 if created else 204, headers={"ETag": self.etag(body)})
        if method == "PROPFIND":
            if key and key not in self.dirs:
                return httpx.Response(404)
            return httpx.Response(207, headers={"Content-Type": "application/xml; charset=utf-8"}, content=self.multistatus(key).encode())
        return httpx.Response(405)

    def href(self, rel, is_dir):
        href = quote(self.base + rel) + ("/" if is_dir and rel else "")
        return ("https://dav.qa.example.invalid" + href) if self.absolute else href

    def multistatus(self, key):
        prefix = f"{key}/" if key else ""
        rows = [(key, True)]
        children = sorted({k[len(prefix):].split("/", 1)[0] for k in list(self.files) + list(self.dirs) if k.startswith(prefix) and k != key and k[len(prefix):]})
        for name in children:
            rel = prefix + name
            rows.append((rel, rel in self.dirs))
        parts = ['<?xml version="1.0"?><d:multistatus xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">']
        for rel, is_dir in rows:
            if is_dir:
                props = "<d:resourcetype><d:collection/></d:resourcetype><d:getetag>&quot;dir&quot;</d:getetag>"
            else:
                etag = self.etag(self.files[rel]).replace('"', "&quot;")
                props = f"<d:resourcetype/><d:getetag>{etag}</d:getetag><d:getlastmodified>Sat, 14 Nov 2026 12:00:00 GMT</d:getlastmodified>"
            status = "HTTP/1.1 425 Too Early" if rel in self.processing else "HTTP/1.1 200 OK"
            parts.append(f"<d:response><d:href>{self.href(rel, is_dir).replace('&', '&amp;')}</d:href><d:propstat><d:prop>{props}</d:prop>"
                         f"<d:status>{status}</d:status></d:propstat></d:response>")
        parts.append("</d:multistatus>")
        return "".join(parts)


CLASSIC = {"base_url": "https://dav.qa.example.invalid/remote.php/dav/files/qa/Cowork/Diary/", "username": "qa-user", "password": "qa-app-token"}
SPACE = {"base_url": "https://cloud.qa.example.invalid/dav/spaces/s1$p1/Diary", "username": "qa-user", "password": "qa-app-token"}
ANON = {"base_url": "http://dav.qa.example.invalid:8080/dav/", "username": "", "password": "ignored"}
SPACED = {"base_url": "https://dav.qa.example.invalid/remote.php/dav/files/qa user/Di\u00e4ry/./x/../", "username": "qa user", "password": "qa-\u00e9"}
USERINFO = {"base_url": "https://qa-user:qa%20pass@dav.qa.example.invalid/dav/", "username": "", "password": ""}


def ms(body):
    return {"method": "PROPFIND", "status": 207, "body": '<?xml version="1.0"?>' + body, "headers": {"Content-Type": "application/xml"}}


def cases():
    put = lambda path, text, **kw: {"op": "put", "path": path, "b64": base64.b64encode(text.encode()).decode(), **kw}  # noqa: E731
    md5 = lambda text: '"%s"' % hashlib.md5(text.encode()).hexdigest()  # noqa: E731
    cb = "/remote.php/dav/files/qa/Cowork/Diary/"
    sb = "/dav/spaces/s1$p1/Diary/"
    return [
        ("classic-create-read-replace", CLASSIC, {"base_path": cb}, [
            {"op": "get", "path": "2026/11-November.md"},
            put("2026/11/14.md", "# 14\n"),
            put("2026/11/14.md", "again"),
            {"op": "get", "path": "2026/11/14.md"},
            {"op": "get_text", "path": "/2026/11/14.md"},
            put("2026/11/14.md", "# 14\nmore\n", if_match=md5("# 14\n")),
            put("2026/11/14.md", "stale", if_match='"stale"', max_retries=2),
            {"op": "exists", "path": "2026/11/14.md"},
            {"op": "exists", "path": "nope.md"},
            {"op": "get_bounded", "path": "2026/11/14.md", "limit": 3},
            {"op": "list_dir", "path": ""},
            {"op": "list_dir", "path": "/2026/11/"},
            {"op": "list_dir", "path": "missing"},
        ]),
        ("space-create-only-checks-first", SPACE, {"base_path": sb, "dialect": "space", "files": {"a.md": "a"}}, [
            put("a.md", "overwrite?"), put("b.md", "new"), put("a.md", "replace", if_match=md5("a")),
            put("c.md", "no condition", if_none_match=""), {"op": "list_dir", "path": ""}]),
        ("space-processing", SPACE, {"base_path": sb, "dialect": "space", "files": {"p.md": "p"}, "processing": ["p.md"]}, [
            put("p.md", "x"), {"op": "exists", "path": "p.md"}, {"op": "list_dir", "path": ""}]),
        ("space-head-error", SPACE, {"base_path": sb, "dialect": "space", "script": [{"method": "HEAD", "contains": "x.md", "status": 500}]},
         [put("x.md", "x")]),
        ("space-head-other-2xx", SPACE, {"base_path": sb, "dialect": "space", "script": [{"method": "HEAD", "contains": "x.md", "status": 204}]},
         [put("x.md", "x")]),
        ("classic-gzip-etags", CLASSIC, {"base_path": cb, "gzip_etags": True, "files": {"g.md": "g"}}, [
            {"op": "get", "path": "g.md"}, put("g.md", "h", if_match='"%s"' % hashlib.md5(b"g").hexdigest()), {"op": "list_dir", "path": ""}]),
        ("anonymous", ANON, {"base_path": "/dav/", "files": {"x y/é+&.md": "x"}}, [
            {"op": "get", "path": "x y/é+&.md"}, {"op": "list_dir", "path": "x y"}, put("x y/new #?.md", "n")]),
        ("absolute-hrefs", CLASSIC, {"base_path": cb, "absolute_hrefs": True, "files": {"d/a.md": "a"}}, [{"op": "list_dir", "path": "d"}]),
        ("mkcol-conflict", CLASSIC, {"base_path": cb, "script": [{"method": "MKCOL", "contains": "deep/", "status": 409}]},
         [put("deep/x/y.md", "y")]),
        ("mkcol-redirect", CLASSIC, {"base_path": cb, "script": [{"method": "MKCOL", "contains": "r/", "status": 302, "headers": {"Location": "http://10.0.0.1/"}}]},
         [put("r/y.md", "y")]),
        ("put-conflict-retries", CLASSIC, {"base_path": cb, "script": [{"method": "PUT", "contains": "c.md", "status": 409},
                                                                       {"method": "PUT", "contains": "c.md", "status": 405}]},
         [put("c.md", "c", max_retries=3)]),
        ("put-405-with-if-match", CLASSIC, {"base_path": cb, "files": {"c.md": "c"}, "script": [{"method": "PUT", "contains": "c.md", "status": 405}]},
         [put("c.md", "d", if_match=md5("c"))]),
        ("put-server-error", CLASSIC, {"base_path": cb, "script": [{"method": "PUT", "contains": "e.md", "status": 507}]}, [put("e.md", "e")]),
        ("put-202", CLASSIC, {"base_path": cb, "script": [{"method": "PUT", "contains": "a.md", "status": 202}]}, [put("a.md", "a", max_retries=2)]),
        ("put-no-etag", CLASSIC, {"base_path": cb, "script": [{"method": "PUT", "contains": "a.md", "status": 201}]}, [put("a.md", "a")]),
        ("get-errors", CLASSIC, {"base_path": cb, "script": [
            {"method": "GET", "contains": "a.md", "status": 500}, {"method": "GET", "contains": "b.md", "status": 301, "headers": {"Location": "/x"}},
            {"method": "GET", "contains": "c.md", "status": 401}, {"method": "HEAD", "contains": "d.md", "status": 302},
            {"method": "HEAD", "contains": "e.md", "status": 403}, {"method": "HEAD", "contains": "f.md", "status": 204}]}, [
            {"op": "get", "path": "a.md"}, {"op": "get", "path": "b.md"}, {"op": "get", "path": "c.md"},
            {"op": "exists", "path": "d.md"}, {"op": "exists", "path": "e.md"}, {"op": "exists", "path": "f.md"}]),
        ("listing-replies", CLASSIC, {"base_path": cb, "script": [
            {"method": "PROPFIND", "contains": "a/", "status": 301, "headers": {"Location": "/elsewhere/"}},
            {"method": "PROPFIND", "contains": "b/", "status": 500},
            ms("<not-xml"),
            ms('<d:other xmlns:d="DAV:"/>'),
            ms('<d:multistatus xmlns:d="DAV:"><d:response><d:href></d:href></d:response></d:multistatus>'),
            ms('<d:multistatus xmlns:d="DAV:"><d:response><d:href>/other/x.md</d:href></d:response></d:multistatus>'),
            ms(f'<d:multistatus xmlns:d="DAV:"><d:response><d:href>{cb}g/h/x.md</d:href></d:response></d:multistatus>'),
            ms(f'<d:multistatus xmlns:d="DAV:"><d:response><d:href>{cb}e/x.md</d:href><d:propstat><d:prop/><d:status>HTTP/1.1 404 Not Found</d:status></d:propstat></d:response></d:multistatus>'),
            ms(f'<d:multistatus xmlns:d="DAV:"><d:response><d:href>{cb}f</d:href><d:propstat><d:prop><d:getetag/></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>'
               f'<d:response><d:href>{cb}f/x.md</d:href><d:propstat><d:status>HTTP/1.1 200 OK</d:status></d:propstat>'
               f'<d:propstat><d:prop><d:getetag>"q"</d:getetag><d:getlastmodified/></d:prop><d:status>HTTP/1.1 425 TOO EARLY</d:status></d:propstat></d:response>'
               f'<d:response><d:href>{cb}f/y.md</d:href><d:propstat><d:prop><d:getetag> "y-br" </d:getetag><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>'
               f'<d:response><d:href>{cb}f/z.md</d:href><d:propstat><d:prop><d:getetag>a<!--c-->b</d:getetag></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>'
               '</d:multistatus>'),
            ms(f'<d:multistatus xmlns:d="DAV:"><d:response><d:href>{cb}h/x.md</d:href><d:propstat><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>'),
            ms(f'<!DOCTYPE d:multistatus [<!ENTITY base "{cb}">]><d:multistatus xmlns:d="DAV:"><d:response><d:href>&base;i/x.md</d:href>'
               '<d:propstat><d:prop><d:getetag>"i"</d:getetag></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>'),
            ms(f'<d:multistatus xmlns:d="DAV:"><d:response><d:href>\n    https://dav.qa.example.invalid{cb}j/x.md\n  </d:href>'
               '<d:propstat><d:prop><d:getetag>"j"</d:getetag></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>'),
            {**ms(f'<d:multistatus xmlns:d="DAV:"><d:response><d:href>{cb}k/x.md</d:href><d:propstat><d:prop><d:getetag>"k"</d:getetag>'
                  '<d:getlastmodified>Sam, 14 Nov 2026 12:00:00 GMT \u00e9t\u00e9</d:getlastmodified></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>'),
             "headers": {"Content-Type": "application/xml; Charset=\"ISO-8859-1\""}, "latin1": True},
        ]}, [{"op": "list_dir", "path": p} for p in ("a", "b", "c", "d", "e", "e2", "g", "e", "f", "h", "i", "j", "k")]),
        ("listing-semicolon", CLASSIC, {"base_path": cb, "script": [ms(
            f'<d:multistatus xmlns:d="DAV:"><d:response><d:href>{cb}d/a;b.md</d:href><d:propstat><d:prop><d:getetag>"s"</d:getetag></d:prop>'
            '<d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>')]}, [{"op": "list_dir", "path": "d"}]),
        ("spaced-base", SPACED, {"base_path": "/remote.php/dav/files/qa user/Di\u00e4ry/", "files": {"n.md": "n"}}, [
            {"op": "get", "path": "n.md"}, {"op": "get", "path": "sub/../n.md"}, {"op": "list_dir", "path": ""}, put("m/./o.md", "o")]),
        ("userinfo-auth", USERINFO, {"base_path": "/dav/", "files": {"u.md": "u"}}, [{"op": "get", "path": "u.md"}]),
    ]


def main() -> int:
    argp = argparse.ArgumentParser()
    argp.add_argument("--source", required=True, type=Path)
    argp.add_argument("--out", required=True, type=Path)
    argp.add_argument("--check", type=Path)
    args = argp.parse_args()
    if sys.version_info[:2] != (3, 12):
        raise SystemExit("record with CPython 3.12 (the Diary image's Python)")
    mods = load(args.source)
    dav = mods["webdav"]
    sleeps = []
    time.sleep = sleeps.append  # webdav.py imports time inside put; nothing else runs in this process
    out = []
    for name, params, stub_args, steps in cases():
        stub = Stub(**stub_args)
        backend = dav.WebDAVCorpusBackend(**params, transport=httpx.MockTransport(stub.handle))
        results = []
        for step in steps:
            sleeps.clear()
            mark = len(stub.transcript)
            op = step["op"]
            try:
                if op == "put":
                    kwargs = {k: step[k] for k in ("if_match", "if_none_match", "max_retries") if k in step}
                    ok, version, status = backend.put(step["path"], base64.b64decode(step["b64"]), **kwargs)
                    value = {"ok": ok, "version": version, "status": status}
                elif op in ("get", "get_bounded"):
                    data, version = backend.get(step["path"]) if op == "get" else backend.get_bounded(step["path"], step["limit"])
                    value = {"b64": None if data is None else base64.b64encode(data).decode(), "version": version}
                elif op == "get_text":
                    text, version = backend.get_text(step["path"])
                    value = {"text": text, "version": version}
                elif op == "exists":
                    value = backend.exists(step["path"])
                elif op == "list_dir":
                    value = backend.list_dir(step["path"])
                else:
                    raise AssertionError(op)
                expected = {"value": value}
            except AssertionError:
                raise  # the stub's own check failed: a recorder fault, never a recorded result
            except httpx.HTTPStatusError as exc:
                expected = {"error": {"type": "HTTPStatusError", "status": exc.response.status_code}}
            except Exception as exc:  # noqa: BLE001
                expected = {"error": {"type": type(exc).__name__, "message": str(exc)}}
            results.append({**step, "expected": expected, "requests": stub.transcript[mark:], "sleeps": list(sleeps)})
        backend.close()
        out.append({"name": name, "params": params, "checks_first": backend.checks_first, "base_path": backend.base_path,
                    "steps": results})
    data = {
        "generator": "crates/diary-corpus-backend/tests/generate_webdav_fixtures.py",
        "python": "3.12",
        "httpx": httpx.__version__,
        "sources": {name: hashlib.sha256((args.source / name).read_bytes()).hexdigest() for name in SOURCES},
        "cases": out,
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
