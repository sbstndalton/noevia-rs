# diary-corpus-backend

The Diary's corpus storage for tenants that are not on app-managed storage, ported from
noevia-services `diary/agent/` (pinned in `tests/oracle-services.ref`):

| Python | Rust |
|---|---|
| `storage.py` `CorpusBackend`, `create_backend` | `CorpusBackend` trait, `factory::backend_spec` |
| `dedicated_storage.py` `tenant_volume`, `check_volume` | `volume` |
| `local_storage.py` `LocalCorpusBackend` | `LocalBackend` |
| `diary_migration.py` `snapshot`, `corpus_settings`, `LegacyWriteGuard` | `snapshot`, `guard` |
| `managed_storage.py` `safe_key` | `snapshot::safe_key` |
| `s3_storage.py` `S3CorpusBackend` (with `util.ensure_not_redirect`) | `s3::S3Backend` over an injected `http::Transport` |

`webdav.py` `WebDAVCorpusBackend` (as changed by track S1, noevia-services#239) is
`webdav::WebDavBackend`, built the same way and recorded against a two-dialect WebDAV stub
(`tests/generate_webdav_fixtures.py`, `tests/webdav.rs`). The S3 backend has no network
code: the caller supplies the transport (its HTTP client behind the storage gate, no redirects,
no proxy) and the clock, probe id and retry sleep; `tests/generate_s3_fixtures.py` records the
Python against an in-memory S3 stub (every request: method, raw path, query, signed headers,
body digest) and `tests/s3.rs` replays the stub's replies and requires the same requests. SigV4
signs the extra headers too (Content-Type, If-Match, If-None-Match), as the Python does; the
signing primitives come from `crates/s3-sign`.

**Inert.** Nothing selects this crate. The binary `diary-corpus-backend json-v1` is the leaf the
Python Diary calls only with `DIARY_CORPUS_BACKEND_IMPL=rust` (default `python`); the Rust Diary
process does not link it yet.

**Proof.** `tests/generate_fixtures.py` runs the pinned Python on synthetic tenants in temporary
directories (volumes, symlinks, escapes, permissions-free error paths, listings with fixed
times, import listings at and over every limit, the write guard's lock order) and
`tests/differential.rs` replays the recording. CI (`.github/workflows/diary-corpus-backend.yml`)
records afresh, replays the fresh recording, then requires the committed one to equal it.
Python's path handling is reproduced step for step (`realpath`: CPython 3.12's
`posixpath.realpath(strict=False)` and `Path.resolve()`, pathlib's `mkdir(parents=True)` error
precedence, `tempfile.mkstemp`'s mode 0600 and name alphabet), because "inside the corpus root"
is decided on those results.

## Named differences
- **D3** One write lock per backend instead of one per resolved path (stricter). Through the
  leaf, each call is its own process: the Python adapter holds that lock and the closed flag
  (src/leaf.rs lists the caller's duties).
- **D3b** Leaf capacity: requests and replies up to 96 MiB (a 64 MiB file, the import's
  per-file limit, in base64); the Python adapter gives reads 10 s and writes 60 s, and a write
  cut off there is uncertain (the leaf may have renamed its file, or left its temporary file).
- **D4** A file name that is not UTF-8 is refused (`UnicodeEncodeError`); Python carries it as
  surrogate escapes.
- **D5** `DIARY_LOCAL_VOLUMES` JSON that Python reads but serde_json does not (`NaN`,
  `Infinity`, integers beyond 64 bits) makes the configuration invalid; with both an invalid
  entry and a symlink-loop root present, the error raised can differ (key order, not file order).
- **D6** A `corpus.backend` that is a list or object is refused with a fixed message (Python
  reports its `str()`); `factory::BackendSpec::open_local` refuses a non-string root or identity
  and a reader uid that is not a non-negative 32-bit integer (Python passes them on).
- **D7** `float()` of a configuration string accepts ASCII digits only (Python also reads other
  Unicode decimal digits); `~user` roots are refused (`~` and `~/` use `HOME`).
- **D8** S3 endpoints: only http and https are accepted (httpx fails other schemes at the first
  request); hosts are normalised by the WHATWG URL parser (IDNA via UTS 46, Python uses IDNA 2008);
  a listing must be UTF-8 (Python's parser honours a declared encoding); ElementTree's
  `ParseError` message is not reproduced. A listing's DOCTYPE and internal entities are read
  (as ElementTree does), within roxmltree's entity limits.
- **D9** WebDAV: the base URL must be a plain absolute http(s) URL (no control character,
  leading blank, query, fragment or backslash, and a `//` authority); httpx would fail at the
  first request or send the request elsewhere. `max_retries=0` answers `(False, None, 0)` where
  Python raises `UnboundLocalError`. A listing declared in a codec other than UTF-8, Latin-1 or
  ASCII (and their Python aliases) is read as UTF-8. An href Python's `urlparse` refuses with a
  `ValueError` ("Invalid IPv6 URL", the NFKC netloc check) is a `StorageReply` here.
- **D11** A response header sent more than once is read joined with `", "`, as httpx's
  `headers.get` reads it (both backends); the recordings hold one value per header.
- **D12** WebDAV: a key whose dot segments leave the configured base (`../other/file`) is refused with
  `ValueError` before any request (a put before it makes parent collections); Python sends whatever the
  normalised URL names. Refused outright too, instead of being encoded: a backslash or control character,
  a percent-encoded dot, slash or backslash (`%2e`, `%2f`, `%5c`) and an empty segment (`a//b`). Leading
  slashes are still dropped as Python's `_path` drops them (callers name keys both ways; recorded), and dot
  segments that stay inside the base are sent normalised as recorded.
- **D13** Local folder: every access is made through descriptors opened from the root one component at a
  time without following a symlink (`src/beneath.rs`), so a directory swapped for a symlink after the
  containment check is refused (`ValueError`, the escape message) instead of followed; Python opens the
  checked path by name. `tests/local_race.rs` runs the swap against live calls. Durability: a put syncs the
  entry of EVERY directory between the root and the file (made by this call or found: another process may
  have made it a moment ago without syncing yet), under the write lock, then the file, the rename and the
  file's directory; a root this process makes is synced into its parents the same way. Python syncs only
  the file's own directory. The order is asserted in `src/local.rs` tests through `src/trace.rs`.
- **D10** (finding noevia#2839) WebDAV listings keep a `;` in a file name: Python's `urlparse` cuts `;…` off the last
  segment as "params", so a file `a;b.md` is listed as `a` (and then cannot be read). The same
  rule decides the self entry: a self href `/base/d;v` listed for `d` is skipped by Python and is
  "unrelated" here.
- `repr()` in messages treats unassigned code points as printable (Python escapes them).
