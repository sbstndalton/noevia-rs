"""Record the frozen Python S3 corpus backend (noevia-services diary/agent/s3_storage.py) against a stub.

  python3.12 tests/generate_s3_fixtures.py --source <services>/diary/agent --out <file> [--check <committed>]

Runs in CI (.github/workflows/diary-corpus-backend.yml) with httpx installed at the services pin's
constraints; never on MS02. The S3 server is an in-memory stub behind httpx.MockTransport (no network,
no real storage, synthetic QA keys and data). The clock, the probe id and the retry sleeps are fixed.
Every request the backend sends (method, raw path, decoded query in wire order, the headers that
matter, body digest) and every stub reply is recorded, so tests/s3.rs can replay the replies and
require the port to send the same requests and return the same results.
"""
from __future__ import annotations

import argparse
import base64
import datetime as real_dt
import hashlib
import importlib.util
import json
import sys
import types
from pathlib import Path
from urllib.parse import unquote

import httpx

SOURCES = ["s3_storage.py", "util.py"]
HEADERS = ("host", "authorization", "x-amz-content-sha256", "x-amz-date", "x-amz-security-token",
           "if-match", "if-none-match", "content-type", "accept-encoding")
NS = "http://s3.amazonaws.com/doc/2006-03-01/"


def load(agent: Path):
    pkg = types.ModuleType("oracle")
    pkg.__path__ = [str(agent)]
    sys.modules["oracle"] = pkg
    backoff = types.ModuleType("oracle.storage_backoff")
    backoff.gate_for = lambda *parts: None  # the storage gate is its own port (diary-storage-backoff)
    sys.modules["oracle.storage_backoff"] = backoff
    modules = {}
    for name in ("util", "s3_storage"):
        spec = importlib.util.spec_from_file_location(f"oracle.{name}", agent / f"{name}.py")
        module = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = module
        spec.loader.exec_module(module)
        modules[name] = module
    return modules


class FixedClock:
    class datetime:
        @staticmethod
        def now(tz=None):
            return real_dt.datetime(2026, 11, 14, 12, 0, 0, tzinfo=real_dt.timezone.utc)

    timezone = real_dt.timezone


class Stub:
    """An in-memory S3 endpoint. `script` replies override the next matching requests in order."""

    def __init__(self, bucket="qa-bucket", enforce_inm=True, enforce_im=True, put_etag="md5", delete_status=204,
                 page_size=1000, namespace=True, script=(), objects=None):
        self.bucket, self.enforce_inm, self.enforce_im = bucket, enforce_inm, enforce_im
        self.put_etag, self.delete_status, self.page_size, self.namespace = put_etag, delete_status, page_size, namespace
        self.script = [dict(s) for s in script]
        self.objects = {k: v.encode() if isinstance(v, str) else v for k, v in (objects or {}).items()}
        self.transcript = []

    @staticmethod
    def etag(data):
        return '"%s"' % hashlib.md5(data).hexdigest()

    def handle(self, request: httpx.Request) -> httpx.Response:
        raw = request.url.raw_path.decode("ascii")
        path = raw.split("?", 1)[0]
        body = request.content
        entry = {
            "method": request.method,
            "path": path,
            "query": [list(item) for item in request.url.params.multi_items()],
            "headers": {k: request.headers[k] for k in HEADERS if k in request.headers},
            "body_sha256": hashlib.sha256(body).hexdigest(),
            "body_len": len(body),
        }
        response = self.reply(request, path, body)
        entry["response"] = {
            "status": response.status_code,
            "headers": {k: v for k, v in response.headers.items() if k.lower() not in ("content-length",)},
            "b64": base64.b64encode(response.content).decode(),
        }
        self.transcript.append(entry)
        return response

    def reply(self, request, path, body):
        for i, rule in enumerate(self.script):
            if rule["method"] == request.method and rule.get("contains", "") in path:
                self.script.pop(i)
                headers = rule.get("headers", {})
                return httpx.Response(rule["status"], headers=headers, content=rule.get("body", "").encode())
        prefix = f"/{self.bucket}/"
        assert path.startswith(prefix), path
        key = unquote(path[len(prefix):])
        params = dict(request.url.params)
        if request.method == "GET" and key == "" and params.get("list-type") == "2":
            return self.listing(params)
        if request.method in ("GET", "HEAD"):
            if key not in self.objects:
                return httpx.Response(404, content=b"" if request.method == "HEAD" else b"<Error><Code>NoSuchKey</Code></Error>")
            data = self.objects[key]
            return httpx.Response(200, headers={"ETag": self.etag(data)}, content=b"" if request.method == "HEAD" else data)
        if request.method == "PUT":
            inm, im = request.headers.get("if-none-match"), request.headers.get("if-match")
            if inm == "*" and key in self.objects and self.enforce_inm:
                return httpx.Response(412)
            if im is not None and self.enforce_im and (key not in self.objects or self.etag(self.objects[key]) != im):
                return httpx.Response(412)
            status = 200
            self.objects[key] = body
            headers = {"ETag": self.etag(body)} if self.put_etag == "md5" else {"ETag": ""} if self.put_etag == "empty" else {}
            return httpx.Response(status, headers=headers)
        if request.method == "DELETE":
            self.objects.pop(key, None)
            return httpx.Response(self.delete_status)
        return httpx.Response(405)

    def listing(self, params):
        prefix, delimiter = params.get("prefix", ""), params.get("delimiter", "")
        rows = []
        seen = set()
        for key in sorted(self.objects):
            if not key.startswith(prefix):
                continue
            rest = key[len(prefix):]
            if delimiter and delimiter in rest:
                common = prefix + rest.split(delimiter, 1)[0] + delimiter
                if common not in seen:
                    seen.add(common)
                    rows.append(("p", common))
                continue
            rows.append(("k", key))
        start = int(params.get("continuation-token") or 0)
        page = rows[start:start + self.page_size]
        truncated = start + self.page_size < len(rows)
        ns = f' xmlns="{NS}"' if self.namespace else ""
        parts = [f"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ListBucketResult{ns}><Name>{self.bucket}</Name>",
                 f"<Prefix>{xml(prefix)}</Prefix><KeyCount>{len(page)}</KeyCount><MaxKeys>1000</MaxKeys>",
                 f"<IsTruncated>{'true' if truncated else 'false'}</IsTruncated>"]
        if truncated:
            parts.append(f"<NextContinuationToken>{start + self.page_size}</NextContinuationToken>")
        for kind, value in page:
            if kind == "p":
                parts.append(f"<CommonPrefixes><Prefix>{xml(value)}</Prefix></CommonPrefixes>")
            else:
                data = self.objects[value]
                parts.append(f"<Contents><Key>{xml(value)}</Key><LastModified>2026-11-14T12:00:00.000Z</LastModified>"
                             f"<ETag>&quot;{hashlib.md5(data).hexdigest()}&quot;</ETag><Size>{len(data)}</Size>"
                             f"<StorageClass>STANDARD</StorageClass></Contents>")
        parts.append("</ListBucketResult>")
        return httpx.Response(200, headers={"Content-Type": "application/xml"}, content="".join(parts).encode())


def xml(text):
    return text.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


def raw_listing(body, status=200):
    return {"method": "GET", "contains": "/", "status": status, "body": body, "headers": {"Content-Type": "application/xml"}}


SIGNED = {"endpoint_url": "https://s3.qa.example.invalid", "bucket": "qa-bucket", "access_key": "QAACCESSKEY",
          "secret_key": "qa-secret-key", "region": "eu-west-3", "prefix": "qa/diary", "session_token": "qa-session"}
UNSIGNED = {"endpoint_url": "http://s3.qa.example.invalid:9000", "bucket": "qa-bucket", "prefix": ""}


def cases():
    put = lambda path, text, **kw: {"op": "put", "path": path, "b64": base64.b64encode(text.encode()).decode(), **kw}  # noqa: E731
    md5 = lambda text: '"%s"' % hashlib.md5(text.encode()).hexdigest()  # noqa: E731
    return [
        ("signed-create-read-replace", SIGNED, {}, [
            {"op": "get", "path": "2026/11-November.md"},
            put("2026/11-November.md", "# November\n"),
            put("2026/11-November.md", "again"),
            {"op": "get", "path": "2026/11-November.md"},
            {"op": "get_text", "path": "2026/11-November.md"},
            put("2026/11-November.md", "# November\nmore\n", if_match=md5("# November\n")),
            {"op": "exists", "path": "2026/11-November.md"},
            {"op": "exists", "path": "missing.md"},
            {"op": "get_bounded", "path": "2026/11-November.md", "limit": 4},
            {"op": "get_bounded", "path": "2026/11-November.md", "limit": 17},
        ]),
        ("signed-without-token", {k: v for k, v in SIGNED.items() if k != "session_token"},
         {"objects": {"qa/diary/full.md": "full", "qa/diary/empty.md": ""}}, [
            {"op": "get_bounded", "path": "full.md", "limit": 0}, {"op": "get_bounded", "path": "full.md", "limit": -1},
            {"op": "get_bounded", "path": "empty.md", "limit": 0}, {"op": "get_bounded", "path": "empty.md", "limit": -1},
            {"op": "get_bounded", "path": "full.md", "limit": 4}, put("new.md", "n")]),
        ("listing-doctype", SIGNED, {"script": [raw_listing(
            '<?xml version="1.0"?><!DOCTYPE ListBucketResult [<!ENTITY k "qa/diary/x.md">]>'
            f'<ListBucketResult xmlns="{NS}"><IsTruncated>false</IsTruncated><Contents><Key>&k;</Key></Contents></ListBucketResult>')]},
         [{"op": "list_dir", "path": ""}]),
        ("stale-if-match-retries", SIGNED, {"objects": {"qa/diary/a.md": "a"}}, [
            put("a.md", "b", if_match='"stale"'),
            put("b.md", "b", if_none_match=""),
            put("a.md", "c", if_none_match="", max_retries=2),
        ]),
        ("unsigned", UNSIGNED, {"objects": {"d/a.md": "a", "d/sub/b.md": "b", "top.md": "t"}}, [
            put("d/new é.md", "x"), {"op": "get", "path": "/d/new é.md"}, {"op": "list_dir", "path": ""},
            {"op": "list_dir", "path": "/d/"}, {"op": "list_dir", "path": "d/sub"}, {"op": "exists", "path": "top.md"},
        ]),
        ("listing-pages", SIGNED, {"page_size": 2, "objects": {
            "qa/diary/2026/01.md": "1", "qa/diary/2026/02.md": "2", "qa/diary/2026/03.md": "3",
            "qa/diary/2026/x/4.md": "4", "qa/diary/2026/Z.md": "z", "qa/diary/2026/a.md": "a"}}, [
            {"op": "list_dir", "path": "2026"}, {"op": "list_dir", "path": ""}, {"op": "list_dir", "path": "none"}]),
        ("listing-no-namespace", SIGNED, {"namespace": False, "objects": {"qa/diary/a.md": "a", "qa/diary/b/c.md": "c"}},
         [{"op": "list_dir", "path": ""}]),
        ("listing-odd-rows", SIGNED, {"script": [raw_listing(
            f'<ListBucketResult xmlns="{NS}"><IsTruncated>false</IsTruncated>'
            '<CommonPrefixes><Prefix>qa/diary/d/deeper/</Prefix></CommonPrefixes>'
            '<CommonPrefixes><Prefix>qa/diary/</Prefix></CommonPrefixes>'
            '<CommonPrefixes><Prefix>other/x/</Prefix></CommonPrefixes>'
            '<Contents><Key>qa/diary/d/</Key></Contents>'
            '<Contents><Key>qa/diary/d/a.md</Key><ETag>abc</ETag><LastModified>t1</LastModified></Contents>'
            '<Contents><Key>qa/diary/e/b.md</Key></Contents>'
            '<Contents><Key>qa/diary/d/B.md</Key><ETag> "q" </ETag></Contents>'
            '<Contents><Key></Key></Contents>'
            '<Contents><Key>qa/diary/d/&lt;c&amp;d&gt;.md</Key><ETag></ETag></Contents>'
            '</ListBucketResult>')]}, [{"op": "list_dir", "path": "d"}]),
        ("listing-repeated-token", SIGNED, {"script": [
            raw_listing(f'<ListBucketResult xmlns="{NS}"><IsTruncated>true</IsTruncated><NextContinuationToken>t</NextContinuationToken></ListBucketResult>'),
            raw_listing(f'<ListBucketResult xmlns="{NS}"><IsTruncated>true</IsTruncated><NextContinuationToken>t</NextContinuationToken></ListBucketResult>')]},
         [{"op": "list_dir", "path": ""}]),
        ("listing-missing-token", SIGNED, {"script": [
            raw_listing(f'<ListBucketResult xmlns="{NS}"><IsTruncated>true</IsTruncated></ListBucketResult>')]},
         [{"op": "list_dir", "path": ""}]),
        ("listing-404", SIGNED, {"script": [raw_listing("", 404)]}, [{"op": "list_dir", "path": ""}]),
        ("listing-500", SIGNED, {"script": [raw_listing("<Error/>", 500)]}, [{"op": "list_dir", "path": ""}]),
        ("listing-second-page-404", SIGNED, {"script": [
            raw_listing(f'<ListBucketResult xmlns="{NS}"><IsTruncated>true</IsTruncated><NextContinuationToken>n</NextContinuationToken></ListBucketResult>'),
            raw_listing("", 404)]}, [{"op": "list_dir", "path": ""}]),
        ("probe-ignores-if-none-match", SIGNED, {"enforce_inm": False}, [put("a.md", "a"), put("a.md", "b")]),
        ("probe-ignores-if-match", SIGNED, {"enforce_im": False}, [put("a.md", "a")]),
        ("probe-delete-forbidden", SIGNED, {"delete_status": 403}, [put("a.md", "a"), put("a.md", "b")]),
        ("probe-delete-404-ok", SIGNED, {"delete_status": 404}, [put("a.md", "a")]),
        ("probe-put-forbidden", SIGNED, {"script": [{"method": "PUT", "contains": ".cowork-probes", "status": 403}]},
         [put("a.md", "a"), put("a.md", "b")]),
        ("probe-redirect", SIGNED, {"script": [{"method": "PUT", "contains": ".cowork-probes", "status": 307,
                                               "headers": {"Location": "http://10.0.0.1/"}}]}, [put("a.md", "a")]),
        ("put-without-etag", SIGNED, {"put_etag": "none"}, [put("a.md", "a")]),
        ("put-without-etag-head-missing", SIGNED, {"put_etag": "none", "script": [
            {"method": "HEAD", "contains": "a.md", "status": 200}]}, [put("a.md", "a")]),
        ("put-without-etag-head-404", SIGNED, {"put_etag": "none", "script": [
            {"method": "HEAD", "contains": "a.md", "status": 404}]}, [put("a.md", "a")]),
        ("put-empty-etag", SIGNED, {"put_etag": "empty"}, [put("a.md", "a")]),
        ("put-conflict-then-ok", SIGNED, {"script": [{"method": "PUT", "contains": "a.md", "status": 409}]},
         [put("a.md", "a")]),
        ("put-server-error", SIGNED, {"script": [{"method": "PUT", "contains": "a.md", "status": 503}]}, [put("a.md", "a")]),
        ("put-405-exhausts", SIGNED, {"script": [{"method": "PUT", "contains": "a.md", "status": 405}] * 2},
         [put("a.md", "a", max_retries=2)]),
        ("get-errors", SIGNED, {"script": [
            {"method": "GET", "contains": "a.md", "status": 500},
            {"method": "GET", "contains": "b.md", "status": 301, "headers": {"Location": "http://169.254.169.254/"}},
            {"method": "GET", "contains": "c.md", "status": 403},
            {"method": "HEAD", "contains": "d.md", "status": 204},
            {"method": "HEAD", "contains": "e.md", "status": 500},
            {"method": "GET", "contains": "f.md", "status": 200, "headers": {"ETag": "unquoted"}, "body": "f"},
            {"method": "GET", "contains": "g.md", "status": 200, "body": "g"}]}, [
            {"op": "get", "path": "a.md"}, {"op": "get", "path": "b.md"}, {"op": "get", "path": "c.md"},
            {"op": "exists", "path": "d.md"}, {"op": "exists", "path": "e.md"}, {"op": "get", "path": "f.md"},
            {"op": "get", "path": "g.md"}]),
        ("pre-read-error", SIGNED, {"script": [{"method": "GET", "contains": "a.md", "status": 500}]}, [put("a.md", "a")]),
        ("odd-keys", {**SIGNED, "prefix": "/qa diary/é/", "bucket": "/qa-bucket/"}, {"bucket": "qa-bucket"}, [
            put("a b/c+d%41~!*'();:@&=$,?#[].md", "x"), {"op": "get", "path": "//a b/c+d%41~!*'();:@&=$,?#[].md"},
            {"op": "list_dir", "path": "a b"}]),
    ]


ENDPOINTS = [
    {"endpoint_url": "s3.qa.example.invalid", "bucket": "b"},
    {"endpoint_url": "HTTPS://S3.QA.Example.Invalid:443/ignored/path?x=1", "bucket": "b"},
    {"endpoint_url": "http://h.example.invalid:80", "bucket": "b"},
    {"endpoint_url": "http://h.example.invalid:9000/", "bucket": "b", "region": ""},
    {"endpoint_url": "https://qa-user@h.example.invalid", "bucket": "b"},
    {"endpoint_url": "https://qa-user:qa-pass@h.example.invalid", "bucket": "b"},
    {"endpoint_url": "https://", "bucket": "b"},
    {"endpoint_url": "", "bucket": "b"},
    {"endpoint_url": "https://bücher.example.invalid", "bucket": "b"},
    {"endpoint_url": "https://[::1]:9000", "bucket": "b"},
    {"endpoint_url": "https://10.0.0.5:8443", "bucket": "b", "prefix": "/x/y/", "region": "us-west-2"},
    {"endpoint_url": "https://h.example.invalid.", "bucket": "b"},
    {"endpoint_url": " https://h.example.invalid", "bucket": "b"},
    {"endpoint_url": "\thttps://h.ex\nample.invalid:9000", "bucket": "b"},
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
    s3 = mods["s3_storage"]
    s3._dt = FixedClock
    sleeps = []
    s3.time = types.SimpleNamespace(sleep=sleeps.append)
    counter = [0]

    def uuid4():
        counter[0] += 1
        return types.SimpleNamespace(hex=f"{counter[0]:032x}")

    s3.uuid = types.SimpleNamespace(uuid4=uuid4)
    stub_box = {}
    real_make_client = mods["util"].make_client

    def make_client(base_url=None, timeout_s=300.0, gate=None, **kw):
        return real_make_client(base_url=base_url, timeout_s=timeout_s, transport=httpx.MockTransport(stub_box["stub"].handle), **kw)

    s3.make_client = make_client
    endpoints = []
    for params in ENDPOINTS:
        stub_box["stub"] = Stub()
        try:
            backend = s3.S3CorpusBackend(**params)
            expected = {"value": {"scheme": backend.scheme, "host": backend.host, "base": backend.base, "bucket": backend.bucket,
                                  "prefix": backend.prefix, "region": backend.region}}
            backend.close()
        except Exception as exc:  # noqa: BLE001
            expected = {"error": {"type": type(exc).__name__, "message": str(exc)}}
        endpoints.append({"params": params, "expected": expected})
    out = []
    for name, params, stub_args, steps in cases():
        counter[0] = 0
        stub = stub_box["stub"] = Stub(**stub_args)
        backend = s3.S3CorpusBackend(**params)
        results = []
        for step in steps:
            sleeps.clear()
            mark = len(stub.transcript)
            try:
                op = step["op"]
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
            except httpx.HTTPStatusError as exc:
                expected = {"error": {"type": "HTTPStatusError", "status": exc.response.status_code}}
            except Exception as exc:  # noqa: BLE001
                expected = {"error": {"type": type(exc).__name__, "message": str(exc)}}
            results.append({**step, "expected": expected, "requests": stub.transcript[mark:], "sleeps": list(sleeps)})
        backend.close()
        out.append({"name": name, "params": params, "steps": results})
    data = {
        "generator": "crates/diary-corpus-backend/tests/generate_s3_fixtures.py",
        "python": "3.12",
        "httpx": httpx.__version__,
        "sources": {name: hashlib.sha256((args.source / name).read_bytes()).hexdigest() for name in SOURCES},
        "amz_date": "20261114T120000Z",
        "endpoints": endpoints,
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
