"""Oracle driver for tests/python_oracle.rs: runs noevia-services docling/extract.py (and isolated_worker.py)
with the fake engine each case describes, and prints what Python answered.

Usage: python3 -I driver.py <family> <services docling dir>   (cases as one JSON array on stdin)
Families: extract (a case with "target": "raw" runs engine_raw.raw instead), convert, env, chars, request. No engine, model or network is touched: every engine call
is a fake (extract.py injects them itself; _convert gets a fake converter).
"""
import base64
import json
import os
import subprocess
import sys
import tempfile

family, here = sys.argv[1], sys.argv[2]
sys.path.insert(0, here)
import extract as ex  # noqa: E402


class Engine(Exception):
    pass


def text(spec):
    if spec is None or isinstance(spec, str):
        return spec
    return spec["repeat"] * spec["times"]


def png(spec):
    n, k = spec["len"], spec["seed"]
    period = bytes((i * 31 + k) % 256 for i in range(256))
    return (period * (n // 256 + 1))[:n]


def run_extract(case):
    calls = []
    ex.NATIVE_FALLBACK_MIN_CHARS = case["min_chars"]
    conv = case["convert"]

    class Doc:
        pass

    doc = Doc()
    if conv.get("converted_pages") is not None:
        doc.pages = {n: object() for n in conv["converted_pages"]}

    def convert(path, figures=False, pages=None):
        calls.append(["convert", path, figures, list(pages) if pages else None])
        if conv.get("raise"):
            raise Engine("engine")
        if conv.get("bare"):
            return doc
        count = conv.get("page_count")
        return ex.Converted(doc, True if count == "bool" else count)

    def pages_from(document):
        calls.append(["pages_from"])
        grouped = case["grouped"]
        if "raise" in grouped:
            raise Engine("engine")
        return {int(n): [text(p) for p in pieces] for n, pieces in grouped.items()}

    def native_text(path, numbers):
        numbers = list(numbers)
        calls.append(["native_text", numbers])
        native = case["native"]
        if "raise" in native:
            raise Engine("engine")
        return {int(n): text(v) for n, v in native.items() if case.get("native_all") or int(n) in numbers}

    def pictures_from(document):
        calls.append(["pictures_from"])
        if isinstance(case["pictures"], dict):
            raise Engine("engine")
        return [(p["page"], p["image"], text(p["caption"]), text(p["text"])) for p in case["pictures"]]

    def encode_png(image):
        calls.append(["encode_png", image])
        spec = case["png"].get(image)
        if spec is None:
            return None
        if spec.get("raise"):
            raise Engine("engine")
        return png(spec)

    pages = tuple(case["pages"]) if case["pages"] else None
    target = ex.extract
    if case.get("target") == "raw":
        import engine_raw
        target = engine_raw.raw
    try:
        result = target(case["path"], case["name"], convert=convert, pages_from=pages_from,
                        native_text=native_text, figures=case["figures"], pictures_from=pictures_from,
                        encode_png=encode_png, pages=pages)
    except Engine:
        return {"result": None, "error": "engine", "calls": calls}
    except ValueError as err:
        return {"result": None, "error": str(err), "calls": calls}
    return {"result": result, "error": None, "calls": calls, "dumps": json.dumps({"ok": result})}


def run_convert(case):
    seen = []

    class Result:
        pass

    class Converter:
        def __init__(self, kind):
            self.kind = kind

        def convert(self, path, page_range, **limits):
            seen.append({"converter": self.kind, "path": path, "page_range": list(page_range), **limits})
            result = Result()
            result.document = None
            result.input = Result()
            result.input.page_count = 3
            return result

    ex._converter = Converter("plain")
    ex._figure_converter = Converter("figures")
    ex.RANGED_FILE_SIZE_CAP = case["ranged"]
    ex._convert(case["path"], figures=case["figures"], pages=tuple(case["pages"]) if case["pages"] else None)
    return seen[0]


def run_env(values):
    out = []
    for value in values:
        if value is None:
            os.environ.pop("P25_DOCLING_ENV", None)
        else:
            os.environ["P25_DOCLING_ENV"] = value
        out.append(ex._env_int("P25_DOCLING_ENV", 200))
    return out


def run_chars():
    space, decimal = [], []
    for code in range(0x110000):
        c = chr(code)
        if c.isspace():
            space.append(code)
        try:
            decimal.append([code, int(c)])
        except ValueError:
            pass
    import unicodedata
    return {"space": space, "decimal": decimal, "unicode": unicodedata.unidata_version}


ECHO = '''
def echo(path, name, figures=False, pages=None):
    # The real target (extract.extract) fails on a name that is not a string (no supported suffix) and on a
    # path that is not one (the engine cannot open it).
    if type(path) is not str or type(name) is not str:
        raise TypeError("not a string")
    return {"path": path, "name": name, "figures": figures, "pages": list(pages) if pages else None}
'''


def run_request(lines):
    with tempfile.TemporaryDirectory() as root:
        with open(os.path.join(root, "p25_echo.py"), "w") as module:
            module.write(ECHO)
        env = {"PATH": os.environ.get("PATH", ""), "PYTHONPATH": root, "PYTHONDONTWRITEBYTECODE": "1"}
        data = b"".join(line.encode() + b"\n" for line in lines)
        done = subprocess.run([sys.executable, os.path.join(here, "isolated_worker.py"), "--stdout-replies",
                               "p25_echo:echo"], input=data, stdout=subprocess.PIPE, env=env, cwd=root,
                              timeout=60, check=True)
    return base64.b64encode(done.stdout).decode()


cases = json.load(sys.stdin)
if family == "extract":
    answer = [run_extract(case) for case in cases]
elif family == "convert":
    answer = [run_convert(case) for case in cases]
elif family == "env":
    answer = run_env(cases)
elif family == "chars":
    answer = run_chars()
elif family == "request":
    answer = run_request(cases)
else:
    raise SystemExit("unknown family " + family)
sys.stdout.write(json.dumps(answer, ensure_ascii=False))
