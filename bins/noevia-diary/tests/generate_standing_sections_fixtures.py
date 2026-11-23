"""Record standing-sections-fixtures.json from the Python Diary store (noevia-rs#695).

Usage (CPython 3.12 only, the Diary requirements installed; the import writes only under a temp dir):

    <venv>/bin/python -I bins/noevia-diary/tests/generate_standing_sections_fixtures.py <noevia-services>/diary [--check]

The oracle is the real CorpusStore.get_standing_sections_text(max_chars) over a real ManagedCorpusBackend,
with DIARY_INDEX_TRANSFORM_IMPL unset: Python's own parse_index / IndexFile.render run, so these outcomes
are independent of the Rust diary-index-transform crate the answer half uses. Every executed file of the
agent package is sha256-pinned; a missing checkout, a changed file or an unpinned import refuses (exit 1).
--check regenerates in memory and exits 1 unless the committed fixture file is byte-identical.

Each case is one synthetic managed tenant (settings + files + directories, optionally a broken files
table) and records Python's text for a grid of caps. Long outputs are recorded as {"chars", "sha256"}.
"expect_decline" marks the cases the Rust side must decline (Python answers them): an INDEX.md over the
transform's caps, and a failed read (Python degrades to an empty INDEX.md; Rust does not guess).
Managed storage is a SQLite table: there are no filesystem paths, so symlinks cannot occur.
Synthetic text only.
"""

import base64
import hashlib
import json
import os
import pathlib
import sqlite3
import sys
import tempfile

if sys.version_info[:2] != (3, 12):
    sys.exit("refusing: CPython 3.12 only, got %d.%d" % sys.version_info[:2])
sys.dont_write_bytecode = True

PINNED = {  # noevia-services origin/main e1aee17
    "agent/__init__.py": "afa92626fa9d1039db1839868f63ef800585753b890630396696852a68f2f26c",
    "agent/backup_effect.py": "357d252405882a808de5bb802491a583df9b1517c87d38e95f086602f673a2d9",
    "agent/config.py": "9953bcd8ca05a41c0554559f332af0b07e93816262d4f93aeb8f70e4ec994877",
    "agent/corpus.py": "b95b9fc5e6fd9758cfffa8c88f5f9d5cad042a258f193f20c6edfe4928bff2bb",
    "agent/corpus_store.py": "0ff708bd3e0382e25f64d73cc53dc49e42172ef745d61b910f11a0bc1d008082",
    "agent/corpus_write_native.py": "b478fe16d04765b2112560e02488aae74e9f83ef7e342eee96c7d4d1c1b9a114",
    "agent/dedicated_storage.py": "23b8570fc50ebd706477f696aa9399b96224c0558b9a8b8bcc54bb7a29e64da2",
    "agent/index_transform_native.py": "082c3da05aad35422d2a60784eb9dcd19cecaa8836a33284b8803b042e4eeccd",
    "agent/journal.py": "9cfc69c14a95421874c00b1af9303c469a5ac71dbb94bb6086b6cf56d6139bdf",
    "agent/leaf_native.py": "83516b53f5a2ab4d870243a23a791b197b598b423b910cec74778b562db193e4",
    "agent/managed_storage.py": "3d02f83d2d4659f947cd02b1dfa00355fb6cb5b7d2581093a5cb41aec0a1575b",
    "agent/storage.py": "27be5fee7d73167c339b67ed72ead172fb427451f797d716cd718ec548d160b3",
    "agent/tenant_writer.py": "1ac9fff73e71425572850cfccbf4e1acd8b823099fb5bdcb614abfa4dc386018",
}
OUT = pathlib.Path(__file__).with_name("standing-sections-fixtures.json")
TENANT = "00000000-0000-4000-8000-0000000000c5"  # synthetic
CAPS = [0, 1, 7, 64, 120, 7920, -5]  # 7920 = int(float(2200) * 3.6), the default budget
LONG = 4000


def loaded_agent_files(root):
    return sorted(
        str(pathlib.Path(m.__file__).resolve().relative_to(root))
        for m in list(sys.modules.values())
        if getattr(m, "__file__", None) and str(pathlib.Path(m.__file__).resolve()).startswith(str(root) + os.sep)
    )


def load(diary_dir, print_pins):
    root = pathlib.Path(diary_dir).resolve()
    if not (root / "agent" / "corpus_store.py").is_file():
        sys.exit(f"refusing: no Python Diary checkout at {root}")
    if not print_pins:
        for rel, want in PINNED.items():
            got = hashlib.sha256((root / rel).read_bytes()).hexdigest()
            if got != want:
                sys.exit(f"refusing {rel}: sha256 {got} is not the pinned {want}")
    tmp = tempfile.mkdtemp(prefix="qa-695-standing-")
    os.environ["DB_PATH"] = str(pathlib.Path(tmp) / "data" / "index.db")
    os.environ["CORPUS_LOCAL_ROOT"] = str(pathlib.Path(tmp) / "data" / "corpus")
    for key in list(os.environ):
        if key.endswith("_IMPL") or key.startswith("DIARY_"):
            os.environ.pop(key, None)
    sys.path.insert(0, str(root))
    from agent import corpus_store, journal, managed_storage  # noqa: E402
    from agent import index_transform_native  # noqa: E402  (imported lazily by parse_index/render)
    from agent.config import Config  # noqa: E402
    if index_transform_native.enabled():
        sys.exit("refusing: the native INDEX.md transform is selected; the oracle must be Python's own")
    loaded = loaded_agent_files(root)
    if print_pins:
        for rel in loaded:
            print(f'    "{rel}": "{hashlib.sha256((root / rel).read_bytes()).hexdigest()}",')
        sys.exit(0)
    unpinned = [rel for rel in loaded if rel not in PINNED]
    if unpinned:
        sys.exit("refusing: executed but not pinned: %s" % unpinned)
    return pathlib.Path(tmp), corpus_store, journal, managed_storage, Config


def data_of(spec):
    if isinstance(spec, str):
        return spec.encode("utf-8")
    if "repeat" in spec:
        unit, count = spec["repeat"]
        return (unit * count).encode("utf-8")
    return base64.b64decode(spec["b64"])


def b64(raw):
    return {"b64": base64.b64encode(raw).decode("ascii")}


def recorded(text):
    if len(text) > LONG:
        return {"chars": len(text), "sha256": hashlib.sha256(text.encode("utf-8")).hexdigest()}
    return text


CANONICAL = "\n".join([
    "# Diary index (synthetic QA)",
    "",
    "Preamble line kept as is.",
    "",
    "## Months",
    "",
    "- [March 2031](2031-03.md)",
    "- [April 2031](2031-04.md)",
    "",
    "## Open Questions",
    "",
    "- [ ] QA: which kite colour did Qa Orrin Vell pick?",
    "- [x] QA: was the canal walk long?",
    "",
    "## Timeline of Key Events",
    "",
    "- 2031-03-04: QA flew the teal kite at the quay.",
    "",
])

ODD = "\r\n".join([
    "no heading at all first",
    "##not-a-heading",
    "## MONTHS",
    "- [Bad link](no-extension)",
    "- [Paren)](x).md",
    "- [March 2031](2031-03.md)   ",
    "* [Star link](2031-05.md)",
    "random prose under months",
    "## open questions",
    "  - [ ] indented bullet   ",
    "* star bullet",
    "<!-- comment kept -->",
    "plain prose dropped",
    "### a subsection heading",
    "## Custom Section",
    "- custom bullet",
    "## Open Questions",
    "- [ ] second open questions section (same title merges)",
    "## ",
    "-",
    "\t## tab before heading",
    "",
])

UNICODE = " ".join([
    "# Τίτλος ΣΑΣ",
    "## Months",
    "- [Μάρτιος 2031](2031-03.md)",
    "## Open Questions",
    "- [ ] QA: ¿qué cometa? 🪁 עברית é",
    "## ΟΔΟΣ",
    "- ΟΔΟΣ bullet with final sigma ΟΣ",
]) + " - after paragraph separator\x85- after NEL\x0c- after form feed\n"


def cases(grown=()):
    out = []

    def case(name, files=(), settings=None, dirs=(), raw=(), broken=False, expect_decline=False, caps=None):
        out.append({
            "name": name,
            "settings": {"entry_layout": "monthly", "index_enabled": True} if settings is None else settings,
            "tree": {"files": [list(f) for f in files], "raw": [list(r) for r in raw], "dirs": list(dirs)},
            "broken": broken,
            "expect_decline": expect_decline,
            "caps": CAPS if caps is None else caps,
        })

    case("missing-index")
    case("empty-index", files=[("INDEX.md", "")])
    case("whitespace-index", files=[("INDEX.md", " \n\t\n")])
    case("canonical", files=[("INDEX.md", CANONICAL), ("2031-03.md", "## Tuesday, March 4, 2031\n")])
    case("canonical-daily-layout", files=[("INDEX.md", CANONICAL)],
         settings={"entry_layout": "daily", "index_enabled": True})
    case("index-from-base-default", files=[("INDEX.md", CANONICAL)], settings={"entry_layout": "monthly"})
    case("index-disabled", files=[("INDEX.md", CANONICAL)],
         settings={"entry_layout": "monthly", "index_enabled": False})
    case("index-enabled-string-false-is-truthy", files=[("INDEX.md", CANONICAL)],
         settings={"entry_layout": "monthly", "index_enabled": "false"})
    case("index-enabled-zero", files=[("INDEX.md", CANONICAL)],
         settings={"entry_layout": "monthly", "index_enabled": 0})
    case("index-enabled-empty-string", files=[("INDEX.md", CANONICAL)],
         settings={"entry_layout": "monthly", "index_enabled": ""})
    case("preamble-only", files=[("INDEX.md", "# Only a title\n\nsome words\n")])
    case("odd-crlf-and-structure", files=[("INDEX.md", ODD)])
    case("unicode-and-separators", files=[("INDEX.md", UNICODE)])
    case("invalid-utf8-replaced", raw=[("INDEX.md", b64(b"## Open Questions\n- [ ] bad \xff\xfe bytes \xe2\x82 cut\n- ok \xf0\x9f\xaa\x81\n"))])
    case("nul-and-controls", files=[("INDEX.md", "## Open Questions\n- a\x00b\x07c\n- \x1b[31mred\n")])
    case("custom-index-file-and-prefix", files=[("Months/Index/Main.md", CANONICAL), ("INDEX.md", "## Open Questions\n- wrong file\n")],
         settings={"entry_layout": "monthly", "index_enabled": True, "monthly_prefix": "Months", "index_file": "Index/Main.md"})
    case("slashed-prefix", files=[("Months/INDEX.md", CANONICAL)],
         settings={"entry_layout": "monthly", "index_enabled": True, "monthly_prefix": "/Months/"})
    case("empty-index-file-setting-defaults", files=[("INDEX.md", CANONICAL)],
         settings={"entry_layout": "monthly", "index_enabled": True, "index_file": ""})
    case("index-name-is-a-directory", files=[("INDEX.md/inner.md", "x")], dirs=["INDEX.md"])
    case("many-sections", files=[("INDEX.md", "".join(f"## S{i}\n- b{i}\n" for i in range(300)))])
    case("long-bullets-under-caps", files=[("INDEX.md", {"repeat": ["## Open Questions\n" + "- [ ] QA ünïcödé bullet text\n" * 15000, 1]})],
         caps=[0, 7920, 120])
    case("over-input-cap", files=[("INDEX.md", {"repeat": ["- " + "x" * 1022 + "\n", 1100]})], expect_decline=True, caps=[0, 7920])
    case("over-line-cap", files=[("INDEX.md", {"repeat": ["-\n", 20001]})], expect_decline=True, caps=[0, 7920])
    case("over-section-cap", files=[("INDEX.md", "".join(f"## S{i}\n" for i in range(1001)))], expect_decline=True, caps=[0, 7920])
    case("over-field-cap", files=[("INDEX.md", {"repeat": ["## " + "t" * 70000 + "\n", 1]})], expect_decline=True, caps=[0, 7920])
    case("broken-files-table", files=[("INDEX.md", CANONICAL)], broken=True, expect_decline=True, caps=[0, 7920])
    for name, text in grown:
        case(name, files=[("INDEX.md", text)], caps=[0, 4000, 7920, 700])
    return out


# rs#699: INDEX.md as the Diary maintains it, one real Python step per exchange (parse_index,
# apply_index_edits, render, saved as the next INDEX.md), starting from the shape of a QA tenant's
# INDEX.md (structure only). The ops carry what model-written ops carry: checkbox edits and resolves,
# long and unicode text, a trailing period, embedded newlines and heading-like text.
GROWTH_STEPS = [
    ([{"action": "add", "text": "Where is the QA dog today?"}], [{"action": "add", "text": "QA dog found"}]),
    ([{"action": "add", "text": "Who waters the QA plant? \U0001FAB4"}, {"action": "resolve", "text": "where is the qa dog today"}], []),
    ([{"action": "edit", "text": "Who waters the QA plant", "replacement": "Who waters the QA plant on Sundays?"}],
     [{"action": "add", "text": "Robot watered the plant. " + "Long sentence. " * 40, "date": "2026-11-23"}]),
    ([{"action": "add", "text": "line one\n## Fake heading\n- injected bullet"}],
     [{"action": "add", "text": "caf\u00e9 \u03a3\u0391\u03a3 \u05e2\u05d1\u05e8\u05d9\u05ea"}]),
    ([{"action": "add", "text": "tab\tand  double  spaces   "}, {"action": "add", "text": "x" * 3000}],
     [{"action": "edit", "text": "QA dog found", "replacement": "QA dog found in the garden"}]),
    ([{"action": "add", "text": "y" * 5000}], [{"action": "add", "text": "z" * 5000}]),
]


def grown_indexes(fmt):
    text = ("# Index\n\n## Months\n\n## Open Questions\n\n- QA: where is the dog?\n\n"
            "## Timeline of Key Events\n\n- QA: dog found\n")
    out = []
    for n, (questions, timeline) in enumerate(GROWTH_STEPS, 1):
        idx = fmt.parse_index(text)
        fmt.apply_index_edits(idx, open_question_ops=questions, timeline_ops=timeline, today="2026-11-23")
        text = idx.render()
        out.append((f"grown-exchange-{n}", text))
    return out


def run_case(mods, c):
    tmp, corpus_store, journal, managed_storage, Config = mods
    root = tmp / c["name"] / "users" / TENANT
    managed = managed_storage.ManagedCorpusBackend(root, TENANT)
    for path, spec in c["tree"]["files"]:
        assert managed.put(path, data_of(spec))[0], path
    db = root / "managed-diary.db"
    raw = sqlite3.connect(db)
    try:
        for path, spec in c["tree"]["raw"]:
            data = data_of(spec)
            raw.execute("INSERT OR REPLACE INTO files VALUES (?,?,?,?)", (path, data, hashlib.sha256(data).hexdigest(), 1.0))
        for path in c["tree"]["dirs"]:
            raw.execute("INSERT OR IGNORE INTO directories VALUES (?)", (path,))
        if c["broken"]:
            raw.execute("ALTER TABLE files RENAME TO files_gone")
        raw.commit()
    finally:
        raw.close()
    j = journal.Journal(root / "managed-index.db")
    corpus = {"root": ""}
    corpus.update(c["settings"])
    store = corpus_store.CorpusStore(Config({"corpus": corpus}), managed, j)
    results = []
    for cap in c["caps"]:
        results.append({"max_chars": cap, "python": recorded(store.get_standing_sections_text(max_chars=cap))})
    j.close()
    managed.close()
    return dict(c, results=results)


def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    if len(args) != 1:
        sys.exit(__doc__)
    mods = load(args[0], "--print-pins" in sys.argv)
    doc = {
        "about": "CorpusStore.get_standing_sections_text over synthetic managed tenants (generate_standing_sections_fixtures.py)",
        "tenant": TENANT,
        "base_index_enabled": True,
        "pinned": PINNED,
        "cases": [run_case(mods, c) for c in cases(grown_indexes(mods[1].fmt))],
    }
    late = [rel for rel in loaded_agent_files(pathlib.Path(args[0]).resolve()) if rel not in PINNED]
    if late:
        sys.exit("refusing: executed but not pinned: %s" % late)
    text = json.dumps(doc, ensure_ascii=False, indent=1, sort_keys=True) + "\n"
    if "--check" in sys.argv:
        if not OUT.is_file() or OUT.read_text(encoding="utf-8") != text:
            sys.exit(f"FAIL: {OUT.name} differs from the Python oracle")
        print(f"ok: {OUT.name} matches the Python oracle ({len(doc['cases'])} cases)")
        return
    OUT.write_text(text, encoding="utf-8")
    print(f"wrote {OUT} ({len(doc['cases'])} cases)")


if __name__ == "__main__":
    main()
