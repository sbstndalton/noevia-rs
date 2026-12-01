# noevia-rs

Rust workspace for noevia strangler slices: self-contained Rust replacements for
pieces of [noevia](https://github.com/sbstndalton/noevia), built and tested here
one slice at a time.

- Integration, releases and the issue tracker live in
  [sbstndalton/noevia](https://github.com/sbstndalton/noevia). File issues there.
- Every slice ships dark. Nothing here replaces a live code path until the owner
  switches it on.

## Layout

- `crates/` — libraries
- `bins/` — command-line binaries

## Slices

- `crates/gguf` + `bins/gguf-meta` (sbstndalton/noevia#896): bounded GGUF metadata reader.
  `gguf-meta <path>` prints the same summary JSON as model-manager's `gguf_meta.py`. Its
  differential corpus is regenerated from the Python reference with
  `NOEVIA_GGUF_META=<noevia-services>/model-manager/app/gguf_meta.py python3 tools/gen-fixtures.py`.
  `gguf::node` was the noevia-core gguf-meta.cjs reader instead (`summarize(readGguf(file))`, its
  own caps and thrown errors): the host passed the file's size and the byte ranges it had read and
  was told the next range to read; bytes the former JS skipped (long strings, the rest of big
  arrays) were never read or passed. Same summary as the former JS, byte for byte (numbers as
  `Number#toString`, NaN/±Infinity/-0 tagged, mode() ties, `kv[null]`). Stricter than the former JS,
  as refusals: arrays nested past 64, more than 262,144 kept values, more than 24 MiB of read (not
  skipped) header bytes in 512 ranges. In `dav-parse.wasm` as `gguf_summary` (GGUF_META_IMPL,
  retired in noevia-core#184: the host always uses it). Table printed once from noevia-core's former
  JS reader (its generator was deleted with it; the file is frozen), synthetic headers incl.
  truncated at every byte, huge counts and lengths, odd types), copied byte-for-byte to
  `crates/gguf/tests/fixtures/gguf-meta.v1.json`.
- `crates/policy-leaves`: noevia-core's auth-tokens.cjs (`resolveAuthTokens`, #294: both tokens
  trimmed as `String#trim` over UTF-16 units, no fallback between them, the two warnings) and
  tool-policy.cjs's per-tool decision and `set()` checks (the table stays in the JS). Never
  weaker than the JS: a stored mode outside the table's CHECK is `block`, writes are never
  `allow`; no refusal carries input, so no token is ever echoed. In `dav-parse.wasm` as
  `auth_tokens` (a secret call) and `tool_policy` (POLICY_LEAVES_IMPL). Table from noevia-core
  (`node tools/gen-policy-leaves-fixtures.cjs`, synthetic tokens only), copied byte-for-byte to
  `crates/policy-leaves/tests/fixtures/policy-leaves.v1.json`.
- `crates/review-verdict`: noevia-core's code-review-verdict.cjs (#519): `readVerdict` (the
  strict reading of a Planner review verdict: only the schema's fields, controls and bidi
  overrides dropped, trimmed and cut by code points, inconsistent verdicts refused, with the JS's
  nine reasons) and `boundReviewEvent` (what a `review.*` job event keeps, -0 included). The host
  sends JS values in a tagged JSON form that keeps undefined/-0/NaN and hides objects that are not
  plain data; where the JS would look inside one, the port refuses (`opaque`), which the host
  turns into the JS's own failure. In `dav-parse.wasm` as `review_verdict`
  (CODE_REVIEW_VERDICT_IMPL). Table from noevia-core (`node tools/gen-code-review-verdict-fixtures.cjs`,
  synthetic text only), copied byte-for-byte to
  `crates/review-verdict/tests/fixtures/code-review-verdict.v1.json`.
- `crates/tool-exchange`: noevia-core's tool-exchange.cjs checks before a chat tool runs
  (cancelled, enabled, arguments a JSON object, exactly as `JSON.parse`), its canonical-JSON
  dedupe key (keys in UTF-16 order, numbers as `JSON.stringify` writes them, lone surrogates
  escaped) and a failed call's text; the per-turn exchange stays in the JS. Stricter, as
  refusals (the host answers with an error, the tool never runs): arguments over 4 Mi units or
  nested 1,024 containers deep. In `dav-parse.wasm` as `tool_exchange` (TOOL_EXCHANGE_IMPL).
  Table from noevia-core (`node tools/gen-tool-exchange-fixtures.cjs`), copied byte-for-byte to
  `crates/tool-exchange/tests/fixtures/tool-exchange.v1.json`.
- `crates/mcp-servers`: noevia-core's mcp-servers.cjs: `parseMcpServers` (MCP_SERVERS
  `id|url|auth` entries or MCP_SERVER_URL: http(s) only, no credentials in the URL, `internal`
  only on a loopback IP literal and once, `bearer:ENV_NAME` by name, the JS's warnings word for
  word), `parseEnabledToolboxes` and `toolboxOffered`. Token values never cross. Stricter, as a
  refusal of the whole list (the host configures no MCP server): a URL it must judge that is not
  printable ASCII or has `%` / `xn--` in its authority, or an id re-accepted after a URL drop. In
  `dav-parse.wasm` as `mcp_servers` (MCP_SERVERS_IMPL). Table from noevia-core
  (`node tools/gen-mcp-servers-fixtures.cjs`, synthetic URLs only), copied byte-for-byte to
  `crates/mcp-servers/tests/fixtures/mcp-servers.v1.json`.
- `crates/decision`: noevia-core's decision/index.cjs pure checks: `invalidRequest`,
  `invalidResult` (a backend's answer stays inside the offered ids, `SameValueZero`, hashed) and
  `causeOf`; the chain, deadlines and backends stay in the JS. The host projects exactly the
  values they read; where the JS would throw, compare object identities, coerce an object or walk
  a sparse array, the port refuses and the host falls back. In `dav-parse.wasm` as `decision`
  (DECISION_IMPL). Table from noevia-core (`node tools/gen-decision-fixtures.cjs`), copied
  byte-for-byte to `crates/decision/tests/fixtures/decision.v1.json`.
- `crates/code-net-guard`: noevia-core's code-net-guard.cjs decisions (noevia#853): parse
  `COWORK_CODE_NET_ADDR` (IP literals as Node's `net.isIP` accepts them, host names of the JS's
  pattern), the addresses a lookup keeps, and whether a request arrived on web's own code-network
  address. DNS, retries and the 403 stay in the JS; the host serves a request only when the JS and
  the port both say so. Stricter: non-ASCII text, `%zone` literals and `xn--`/IPv4-like host names
  are refused; the same IP in another spelling (`0:0::1` / `::1`) is refused. In `dav-parse.wasm` as
  `code_net_guard` (CODE_NET_GUARD_IMPL). Table from noevia-core
  (`node tools/gen-code-net-guard-fixtures.cjs`), copied byte-for-byte to
  `crates/code-net-guard/tests/fixtures/code-net-guard.v1.json`.
- `crates/role-context`: noevia-core's role-context.cjs (noevia#511/#515, #519, #702): the
  per-role context projections of the multi-agent pipeline (allowlists, code-point caps, the
  serialised diff budget, credential redaction, total-size refusal and the leak guard: sensitive
  state values in any searched form, copied excerpts of 63+ folded code points, credential
  patterns), and the shared dossier. The host returns the JS projection only when the port gives
  the byte-identical one, so the port can refuse context but never add any. Stricter: lone
  surrogates (in the state, or written by decoding a literal `\uXXXX`), states over 8 MiB and leak
  searches past a work bound are refused. A secret call (the state carries credentials). In
  `dav-parse.wasm` as `role_context` (ROLE_CONTEXT_IMPL). Table from noevia-core
  (`node tools/gen-role-context-fixtures.cjs`), copied byte-for-byte to
  `crates/role-context/tests/fixtures/role-context.v1.json`.
- `crates/task-lifecycle`: noevia-core's task-lifecycle.cjs (noevia#511/#512, #701): the guarded
  task state table, the pipeline's stage moves (merged only from reviewing, reviewing only with a
  completeness report hash) and the fold over a jobs.cjs journal (authoritative or not). The host
  allows a move or derives a state only when the JS and the port agree. Stricter: a `reportHash`
  that is an array or object (the JS reads it through `String()`) and journals over 8 MiB are
  refused. In `dav-parse.wasm` as `task_lifecycle` (TASK_LIFECYCLE_IMPL). Table from noevia-core
  (`node tools/gen-task-lifecycle-fixtures.cjs`), copied byte-for-byte to
  `crates/task-lifecycle/tests/fixtures/task-lifecycle.v1.json`.
- `crates/completeness-report`: noevia-core's completeness-report.cjs (noevia#514, #701): the
  five named checks of buildCompletenessReport over a derived job (server-defined test steps and
  test-report artifacts only, expected artifacts, plan steps closed, unresolved uncertainty or a
  pending approval, the checkpoint head SHA), the overall verdict, and reportHash's canonical JSON
  and sha256 with its depth and size refusals. The host hands out the JS report as verified only
  when the port gives the byte-identical canonical text and hash; otherwise the report is marked
  unverified and cannot let a task into `reviewing`. Stricter: a truthy non-array `uncertain`,
  an expectedArtifacts string or one with non-strings, a not-completed step whose id or status is
  an object or array, and inputs over 8 MiB are refused. In `dav-parse.wasm` as
  `completeness_report` (COMPLETENESS_REPORT_IMPL). Table from noevia-core
  (`node tools/gen-completeness-report-fixtures.cjs`), copied byte-for-byte to
  `crates/completeness-report/tests/fixtures/completeness-report.v1.json`.
- `crates/llamacpp-autoconfig`: noevia-core's llamacpp-autoconfig.cjs (#204, #697): KV-cache
  sizing (hybrid, sliding-window, shared-KV, MTP draft), the preset suggestion (largest qualified
  context that fits the inference budget, prompt cache, projector and MTP knobs, notes), the
  Will-it-fit inputs and the load footprint, plus cacheRamMibOf, isPromptCacheFree and
  parseMemoryLimit, in exact JS f64 order. File and process I/O stay in JS; nothing loads a model.
  The host returns the JS answer when the port's reply is byte-identical; otherwise only if the JS
  answer is the conservative one, else no suggestion / a refused load. Stricter: non-number
  metadata fields, containers where the JS converts a value, radix literals past 128 bits, pattern
  periods over 4096 and native contexts toLocaleString formats through ICU are refused. In
  `dav-parse.wasm` as `llamacpp_autoconfig` (LLAMACPP_AUTOCONFIG_IMPL). Table from noevia-core
  (`node tools/gen-llamacpp-autoconfig-fixtures.cjs`), copied byte-for-byte to
  `crates/llamacpp-autoconfig/tests/fixtures/llamacpp-autoconfig.v1.json`.
- `crates/code-actions`: noevia-core's code-actions.cjs (CodeHarness contract v0): one ACP tool call
  of a coding agent read into noevia's action classes (the shell reader, wrappers, `sh -c`,
  interpreters, `find -exec`, git, installers, publishers, curl/wget/httpie flags, redirects),
  failing closed; `decide` (allow / ask / deny with the domain allow-list over every URL host) and
  `pickOption`. The host applies its answer alone (CODE_ACTIONS_IMPL, retired in noevia-core#189;
  the JS classifier was deleted): a call the crate cannot classify is never auto-allowed or
  standing, a decision it cannot give asks a person, an option is `cancelled`. Stricter: command
  array elements `String()` reads unpredictably, URL hosts outside plain ASCII labels or a canonical
  dotted quad (in `decide`'s network branch), more than `MAX_WORK` reading work (every refusal well
  under 10 ms), inputs over 2 MiB. More than 64 `-exec`s in one find is every class, never standing,
  as in the former JS (noevia#1212). In `dav-parse.wasm` as `code_actions`. Table printed once from
  noevia-core's former JS classifier (its generator was deleted with it; the file is frozen), copied
  byte-for-byte to `crates/code-actions/tests/fixtures/code-actions.v1.json`.
- `crates/project-file-names`: noevia-core's project-file-names.cjs (#642): a model-given file
  name resolved to exactly one file of the requesting project (verbatim or a unique trailing part),
  traversal-shaped names refused. No normalization tables: a name outside the NFC-inert set is
  refused, so the host answers `unverified` for it (PROJECT_FILE_NAMES_IMPL, retired in
  noevia-core#185: the host applies this crate's answer alone). In `dav-parse.wasm` as `project_file_names`. Table printed once from
  noevia-core's former JS resolver (its generator was deleted with it; the file is frozen), copied byte-for-byte to
  `crates/project-file-names/tests/fixtures/project-file-names.v1.json`.
- `crates/provider-egress`: noevia-core's provider-egress.cjs (#447, #452): which providers are
  external, Diary text refused for them, private toolboxes stripped, and storage-tool paths in (or,
  for tree tools, containing) the Diary folder refused. The host applies its answer alone
  (PROVIDER_EGRESS_IMPL, retired in noevia-core#186; an unknown, a fault or a refusal is the strict result). No normalization tables:
  a path outside the NFC-inert set is treated as possibly in the Diary. In `dav-parse.wasm` as
  `provider_egress`. Table printed once from noevia-core's former JS rules (their generator was deleted with them; the file is frozen), copied
  byte-for-byte to `crates/provider-egress/tests/fixtures/provider-egress.v1.json`.
- `crates/browser-policy`: noevia-core's browser-policy.cjs (spec-agent-execution §6): allow, needs
  approval or blocked for each browser action from the facts the executor read off the page, where
  the browser may go, and which `{{secret:name}}` placeholders may be filled on an origin (names and
  domains only, never a value). The host applies its answer alone (BROWSER_POLICY_IMPL, retired in
  noevia-core#188; the JS rules were deleted): an unknown, a refusal or a fault asks, and a
  navigation is then not opened. Folds labels with ICU4X NFKD over a table of code points; anything
  outside it is unknown. In `dav-parse.wasm` as `browser_policy`. Table printed once from
  noevia-core's former JS rules (their generator was deleted with them; the file is frozen), copied
  byte-for-byte to `crates/browser-policy/tests/fixtures/browser-policy.v1.json`.
- `crates/tool-gate`: noevia-core's tool-gate.cjs rules: whether one message makes the chat loop
  prefetch a read-only tool (run it on arguments taken from the message) or require it, what the
  Stage 2 decision service is shown, and how its answer is read (the service call stays in JS).
  The host never forces more with it (TOOL_GATE_IMPL=wasm): prefetch only when both prefetch the
  same arguments, require when one requires, otherwise no tool is forced. Stricter by design: a
  non-ASCII or `xn--` URL is required, not prefetched. The fixed JS patterns are matched as V8 matches non-Unicode regular expressions. In
  `dav-parse.wasm` as `tool_gate`. Table from noevia-core (`node tools/gen-tool-gate-fixtures.cjs`),
  copied byte-for-byte to `crates/tool-gate/tests/fixtures/tool-gate.v1.json`.
- `crates/toolboxes-permitted`: noevia-core's toolboxes-permitted.cjs: the toolbox ids one request
  carries and the per-turn catalogue (box and tool states and reason codes). The host never offers
  more with it (TOOLBOXES_PERMITTED_IMPL=wasm): ids both carry, the stricter state and permission,
  nothing on a fault. In `dav-parse.wasm` as `toolboxes_permitted`. Table from noevia-core
  (`node tools/gen-toolboxes-permitted-fixtures.cjs`), copied byte-for-byte to
  `crates/toolboxes-permitted/tests/fixtures/toolboxes-permitted.v1.json`.
- `crates/llamacpp-presets`: noevia-core's llamacpp-presets.cjs validation: the allowlisted
  llama.cpp preset options, their aliases and ranges, prepare's option check (with
  inference-budget.cjs's cache-ram clamp), canonicalOptions, the micro-batch check (ECMAScript
  `Number()` string conversion) and the model name pattern. Preset values reach llama-server's
  command line (noevia#697, #1132). The host never accepts more with it
  (LLAMACPP_PRESETS_IMPL=wasm): an option is written only if both accept it with the identical
  value. Stricter by design: a cache-ram clamp without a safe-integer hard maximum and a
  `0x`/`0o`/`0b` number wider than 53 bits are undecided (refused). In `dav-parse.wasm` as
  `llamacpp_presets`. Table from noevia-core (`node tools/gen-llamacpp-presets-fixtures.cjs`),
  copied byte-for-byte to `crates/llamacpp-presets/tests/fixtures/llamacpp-presets.v1.json`.
- `crates/project-edit-target`: noevia-core's project-edit-target.cjs `planEdit`: which stored
  file a project edit tool (`project_append_file`, `project_replace_text`) may change, the plain
  name the write path gets and the stored path it writes (the approval card's pinned target,
  noevia#648, #687; a plain-named file in a project with connected storage moves to
  `<folder>/Text/<name>`). The host never allows more with it (PROJECT_EDIT_TARGET_IMPL=wasm): an
  edit goes ahead only when both give the identical plan. Stricter only past the 8 MiB input cap or
  the work budget. In `dav-parse.wasm` as `project_edit_target`. Table from noevia-core
  (`node tools/gen-project-edit-target-fixtures.cjs`), copied byte-for-byte to
  `crates/project-edit-target/tests/fixtures/project-edit-target.v1.json`.
- `crates/egress` + `bins/egress-proxy` (sbstndalton/noevia#926): deny-by-default egress
  proxy for coding tasks (port of `code-egress.cjs` + `ssrf.cjs` `isPrivateIp`).
  `egress-proxy --grants <file.json> --listen 127.0.0.1:<port>`. Its differential corpus is
  regenerated with
  `NOEVIA_CHECKOUT=<noevia> node tools/egress-diff.cjs > crates/egress/tests/fixtures/egress-diff.json`.
- `crates/model-files` + `bins/model-files` (sbstndalton/noevia#964): the model manager's
  model-files front. `model-files tree < listing.json` turns a Hugging Face repository tree
  listing (untrusted, from the network) into the file entries the service uses (path, size,
  quant label, shard group), exactly as noevia-services' `model-manager/app/model_files.py`
  `files_from_tree_py` does, Python's Unicode rules included. Bounded (16 MiB input, 100k
  entries, 4096-char strings, depth 64), no network or filesystem. The Unicode tables and
  the differential corpus are regenerated from the Python reference (on the service's Python,
  3.12) with
  `uv run --python 3.12 tools/gen-model-files.py --model-manager <noevia-services>/model-manager`;
  copy `crates/model-files/tests/fixtures/model-files.v1.json` into noevia-services'
  `model-manager/tests/fixtures/` when it changes.
- `crates/model-autoconfig` + `bins/model-autoconfig` (`MODEL_AUTOCONFIG`, autoconfig slices
  1-6): the model manager's autoconfig, as noevia-services' `model-manager/app/autoconfig_core.py`
  computes it, floats to the bit (Python's `round`, `int()`, `==`, truthiness and `str.strip`
  reproduced; see `src/pyfloat.rs` and `src/pyval.rs`). `model-autoconfig size < request.json`
  is the size core (`size_plan`: the per-backend fit sweep, the recommended backend and context,
  the usable-context cap, the offload presets, the prompt cache). `model-autoconfig check`
  takes `{"prep"?, "size"?, "values"?, "spec"?, "files"?, "present"?, "baseline"?}` and answers
  each part in one process: input prep
  (`prepare_all`: the GGUF summary read with Python's conversions, `_kv_first_int`, `kv_shape`,
  `_moe_ratio`, the early refusals, the main-GPU reservation, the sized backends), the size core,
  and values assembly (`assemble_values`: batch/ubatch/image-max-tokens, rope, split-mode,
  reasoning flags, ...), the speculative-decoding profiles (`resolve_spec`), the companion-file
  name rules (`pick_file`: which projector and draft head belong to a model, from a directory
  listing the service read; stat stays in Python), the baseline parser (`parse_baseline`), and
  the report beside the values (`present`: baseline redundancy and conflicts, quirks, the saved
  preset, the diff in its #1152 order, the displaced keys, the quality warnings; `src/pystr.rs`
  has Python's `repr`, `lower` and number formatting). The service keeps Python authoritative and
  uses this only to confirm it. Where exact reproduction would need Unicode tables or big
  integers (non-ASCII digit strings, string backend numbers, a NaN name, integers past 2^100,
  `repr` past U+024F, a non-ASCII model file or section name) it refuses instead
  (`unsupported` / `out_of_range`). Bounded (4 MiB input, 4096 layers, 64 backends/GPUs, a
  200M-step work budget for the size core and 2M for prep, integers below 2^100); no network or
  filesystem. The differential corpora are regenerated with
  `uv run --python 3.12 tools/gen-model-autoconfig.py --model-manager <noevia-services>/model-manager`;
  copy `crates/model-autoconfig/tests/fixtures/model-autoconfig.v1.json`,
  `model-autoconfig-check.v1.json` and `model-autoconfig-present.v1.json` into
  noevia-services' `model-manager/tests/fixtures/` when they change.
- `crates/tenant-assertion` + `bins/tenant-assertion` (`TENANT_ASSERTION_IMPL`, Diary): the
  per-request `X-Cowork-Tenant-Assertion` v2 check of noevia-services'
  `diary/agent/tenant_assertion.py` (`verify` minus its nonce cache, and the `storage_secret_ref`
  secretRef check). `tenant-assertion check < request.json`; the key and every header value
  travel on stdin only, and nothing derived from the input is ever printed. The Diary only
  AND-composes it with Python (both must accept), so it may be stricter and never more lenient:
  ASCII-only user id and method, non-empty key, body hash = sha256 hex or `stream`, finite `now`,
  256 KiB per field, ASCII-digit timestamps. Constant-time signature compare (`subtle`).
  `tenant-assertion self-test` is the image smoke test. The differential corpus is regenerated
  with `python3 -I tools/gen-tenant-assertion.py --diary <noevia-services>/diary --bin target/release/tenant-assertion`;
  copy `crates/tenant-assertion/tests/fixtures/tenant-assertion.v1.json` into noevia-services'
  `diary/tests/fixtures/` when it changes.
- `crates/workspace-restore-verify` + `bins/workspace-restore-verify`
  (`WORKSPACE_RESTORE_VERIFY_IMPL`, Diary, sbstndalton/noevia#982): the workspace ZIP gate of
  noevia-services' `diary/agent/workspace_restore.py` `_verify` (operator restore, its preview and
  the in-app ZIP import), every check in Python's order with Python's refusal class, plus a
  stricter container (local headers must agree with the central directory, members tile the file,
  no comment / prepended data / zip64 / NUL names, exact DEFLATE end and size). The crate docs list
  every check and every intended difference. `workspace-restore-verify verify < archive.zip`
  prints `accept <listing sha256>` or `reject: <code>`; no name or byte of the archive is printed.
  The Diary runs it FIRST, then Python, and requires both listings to hash identically (fails
  closed). `workspace-restore-verify self-test` is the image smoke test. The differential corpus
  is regenerated with `python3 -I tools/gen-workspace-restore.py --diary <noevia-services>/diary --bin target/release/workspace-restore-verify`
  (in a virtualenv with the Diary's requirements); copy
  `crates/workspace-restore-verify/tests/fixtures/workspace-restore.v1.json` into
  noevia-services' `diary/tests/fixtures/` when it changes.
  The additive `verify_archive` API retains checked content/settings from that same validation
  path; `workspace-restore-verify decode-v1` emits a bounded, versioned raw-content frame.
  See [the private IPC contract](crates/workspace-restore-verify/DECODE-V1.md). A future adapter
  must require complete framing, exact EOF and exit0 before publishing any content; this does
  not change the currently deployed Python adapter or implement filesystem restore.
- `crates/dav-parse` + `bins/dav-parse-wasm` (sbstndalton/noevia#967): the storage browser's
  WebDAV PROPFIND (`Depth: 1`) listing parser, a port of noevia-core's `server/dav-listing.cjs`
  `listingRecordsJs` (entity decoding, WHATWG href resolution, `decodeURIComponent`, direct
  children of the requested folder only). Not an XML parser: no DTD, entities or external
  resources. Bounded (16 MiB body, 8 KiB URL, 100k responses), typed errors. Shipped as
  WebAssembly with no imports: `tools/build-dav-parse-wasm.sh [out]` builds `dav-parse.wasm`
  reproducibly (paths remapped) and prints its sha256, which noevia-core pins in
  `server/dav-parse.lock`. The differential table is generated by noevia-core
  (`node tools/gen-dav-listing-fixtures.cjs`); copy it to
  `crates/dav-parse/tests/fixtures/dav-listing.v1.json` byte-for-byte when it changes.
- `crates/s3-list-parse` (sbstndalton/noevia#976): one S3 ListObjectsV2 page (CommonPrefixes,
  Contents, IsTruncated, NextContinuationToken), a port of noevia-core's `server/s3-listing.cjs`
  `s3PageRecordsJs` on dav-parse's forward-only scanner and entity decoder. Bounded (12 MiB
  decoded body = Node's 4 MiB read with U+FFFD expansion, 64 KiB prefix, 200k blocks).
- `crates/storage-path` (sbstndalton/noevia#978): `safeRelativePath`, `cleanRoot`, `joinRoot` and
  the upload filename rule, a port of noevia-core's `server/storage-path.cjs`. 64 KiB per argument.
- Both ship inside the same `dav-parse.wasm` (exports `s3_list` and `storage_path(op)` next to
  `dav_list`), so one lock pins all three switches. Their differential tables come from
  noevia-core (`node tools/gen-storage-fixtures.cjs s3|path`); copy them to
  `crates/s3-list-parse/tests/fixtures/s3-list.v1.json` and
  `crates/storage-path/tests/fixtures/storage-path.v1.json` byte-for-byte when they change.
- `crates/upload-sniff` (sbstndalton/noevia#977): the upload checks, a port of noevia-core's
  `server/upload-sniff.cjs`: `validate` (the storage-path filename rule, the 25 MiB cap, archive
  names and magic numbers; only the first 262 bytes are read), `classify` and `decodeText` (BOM,
  then NUL means binary, then strict UTF-8, then WHATWG windows-1252, byte-identical to Node's
  `TextDecoder`). In the same `dav-parse.wasm` as `upload_validate`, `upload_classify` and
  `upload_decode` (raw reply: tag byte + UTF-8 text). The module's input cap rises to 25 MiB for
  `upload_decode`; every other call keeps its own smaller cap. Table from noevia-core
  (`node tools/gen-upload-fixtures.cjs`), copied byte-for-byte to
  `crates/upload-sniff/tests/fixtures/upload-sniff.v1.json`.
- `crates/secret-envelope` (sbstndalton/noevia#979): stored-credential envelopes, a port of
  noevia-core's `server/secret-envelope.cjs` (`enc:v1` without AAD, `enc:v2` with AAD
  `noevia:user:<id>`, AES-256-GCM from RustCrypto `aes-gcm` =0.10.3, no `getrandom`). Node keeps
  the key files and passes key bytes (and, to seal, a 12-byte nonce from `crypto.randomBytes`) per
  call, so the module still imports nothing. In `dav-parse.wasm` as `secret_open` and
  `secret_seal`; both wipe their input buffer and previous reply (`zeroize`), and the host wipes
  the whole linear memory and drops the instance after each call. Table from noevia-core
  (`node tools/gen-secret-fixtures.cjs`; synthetic keys), copied byte-for-byte to
  `crates/secret-envelope/tests/fixtures/secret-envelope.v1.json`.
- `crates/sandbox-bridge` + `bins/sandbox-bridge-wasm` (sbstndalton/noevia#999): the code
  sandbox bridge's untrusted-input handling, a port of noevia-core's `code-sandbox/`
  `pi-acp-bridge.cjs` (`lines()` JSONL framing, `toolCallFor()`) and `supervisor.cjs` (start-line
  parsing, `insideRoot`'s decision on two real paths; realpath stays in Node). Its own
  WebAssembly module, `sandbox-bridge.wasm` (`tools/build-sandbox-bridge-wasm.sh [out]`,
  reproducible, no imports), because it ships in the code-sandbox image rather than the web one;
  noevia-core pins its sha256 in `code-sandbox/sandbox-bridge.lock` and loads it under
  `SANDBOX_BRIDGE_IMPL=rust`. Framing state lives in the module (one handle per stream). Table
  from noevia-core (`node tools/gen-sandbox-bridge-fixtures.cjs`), copied byte-for-byte to
  `crates/sandbox-bridge/tests/fixtures/sandbox-bridge.v1.json`.
- `crates/mcp-frame` (sbstndalton/noevia#980): MCP response framing, a port of noevia-core's
  `server/mcp.cjs` `parseRpcBody` (plain JSON or `text/event-stream` bodies, id matching, server
  requests and notifications refused as replies) and `resolveSchemaRefs` (local `$ref` inlining
  under the same depth, node and character budget, JS corner cases included). Text crosses as
  UTF-16 units; the JSON scanner accepts exactly what `JSON.parse` accepts, iteratively. In
  `dav-parse.wasm` as `mcp_rpc_body` and `mcp_schema_refs` (raw replies: tag byte + UTF-8 JSON).
  Table from noevia-core (`node tools/gen-mcp-fixtures.cjs`), copied byte-for-byte to
  `crates/mcp-frame/tests/fixtures/mcp-frame.v1.json`.
- `crates/chat-template-caps` + `crates/provider-error` (sbstndalton/noevia#1002, #1003): a
  lexical capability scan of a model's Jinja chat template (tools, tool calls, tool role, system
  role, strict role alternation, `raise_exception`, thinking switch) and the decision noevia-core
  makes from it (`sendTools`: native tools, or a template that never raises); a classifier for
  upstream provider errors (context_full / template_or_tools_unsupported / bad_request /
  backend_down / other) with a capped, redacted reason; and autotune's serving verdict. In
  `dav-parse.wasm` as `template_caps`, `provider_error` and `serving_verdict`. Table from
  noevia-core (`node tools/gen-chat-template-caps-fixtures.cjs`, public chat templates with
  their sources, adversarial ones, and the JS context test's own answers), copied byte-for-byte
  to `crates/chat-template-caps/tests/fixtures/chat-template-caps.v1.json`.
- `crates/autotune-plan` (sbstndalton/noevia#1003): the deterministic step planner behind
  native model auto-tune. From a model's GGUF facts, the inference memory budget (less the
  services reserve and the floor, bounded by `MemAvailable`) and every result so far, it returns
  the one next step: the largest context that fits first, then the most precise KV cache type
  for it, fill-and-recall probes (memory failure: a more compact type at the same context;
  recall, time or quality failure: bisect down), the sampling/drafting/batch phases once each,
  one final fill check and the serving check, never planning a measured step twice. Integer
  byte arithmetic mirroring noevia-core's `kvCacheBytes` estimate. In `dav-parse.wasm` as
  `autotune_plan`. Table from noevia-core (`node tools/gen-autotune-plan-fixtures.cjs`, seeded
  simulated runs over synthetic model layouts, expectations from an independent JS reference),
  copied byte-for-byte to `crates/autotune-plan/tests/fixtures/autotune-plan.v1.json`.
- `crates/load-verdict` (sbstndalton/noevia#1004): why a failed auto-tune step failed, in the
  planner's words (`oom`, `load_failed`, `timeout`, `over_time`, `recall_failed`, `template`).
  A measured cause (memory floor, time limit, recall) stands. For a guessed one (refused load,
  failed router row, stream error, engine gone) a fixed, ordered rule list reads the engine's
  evidence (exit code 137, out-of-memory, chat-template, context, time-out and model-file
  patterns); only when no rule matches may an advisory label from the decision service (Laya)
  decide, at a confidence of at least 0.6 and never as `timeout`; a crash (`crash: true`) never
  reads as a time out (noevia#1046); otherwise the calibrator's own cause stands. Fixed
  reasons, never echoing the engine's text. In `dav-parse.wasm` as `load_verdict`. Table from
  noevia-core (`node tools/gen-load-verdict-fixtures.cjs`, synthetic engine messages, seeded
  combinations, expectations from an independent JS reference), copied byte-for-byte to
  `crates/load-verdict/tests/fixtures/load-verdict.v1.json`.
- `crates/tune-contention` (sbstndalton/noevia#1062): while auto-tune runs, may it go on when
  another client of the llama.cpp router has a model live? Foreign rows (not the tuned model,
  not `unloaded`/`failed`) that are loading, in an unrecognised state or resident with requests
  in flight (`llamacpp:requests_processing`) make it wait; when every foreign model is resident
  and idle and the foreign set has looked the same for the quiet window (twice that when a
  request count could not be read), it may send the router's own unload; past the wait limit it
  gives up (the tune stops as interrupted, resumable). Stateless: the caller hands back the
  previous reply's fingerprint and since. Never asks to stop a busy or loading model. In
  `dav-parse.wasm` as `tune_contention`. Table from noevia-core
  (`node tools/gen-tune-contention-fixtures.cjs`, synthetic model ids, seeded combinations,
  expectations from an independent JS reference), copied byte-for-byte to
  `crates/tune-contention/tests/fixtures/tune-contention.v1.json`.
- `crates/long-profile` (sbstndalton/noevia#1079): low- and high-context profiles per model. A
  Long auto-tune writes `[<model>-long]`, which loads the same weights with its own context, KV
  cache and batch values. Three decisions: which router rows pair as a model and its long
  profile (the `-long` id and the same model file, never a name alone); the models.ini text with
  that section appended (the base section's lines without `load-on-startup` and `alias`, the
  router's model and projector files when the base has none, and every existing section left
  as preset-reload needs it to reload without unloading anything); and which entry serves a
  chat with Context Low or High. In `dav-parse.wasm` as `long_profile`. Table from noevia-core
  (`node tools/gen-long-profile-fixtures.cjs`, synthetic ids and paths, expectations from an
  independent JS reference), copied byte-for-byte to
  `crates/long-profile/tests/fixtures/long-profile.v1.json`.
- `crates/ssrf-policy` (sbstndalton/noevia#795, #930): the decision core of noevia-core's
  outbound-URL guard (ssrf.cjs `isPublicUrl`/`isPrivateIp`, public-fetch.cjs). Is this URL
  acceptable (WHATWG parse, so decimal/octal/hex IPv4, userinfo and backslash tricks resolve to
  the host Node connects to), and is every resolved address public; DNS and the socket stay in
  JS, and the loader refuses unless the host matches `new URL().hostname`. Addresses via
  `egress::is_private_ip`. Stricter than the JS: trailing-dot names, internationalized (`xn--`)
  hosts, and the metadata name under public fetch. In `dav-parse.wasm` as `ssrf_policy`. Table
  from noevia-core (`node tools/gen-ssrf-fixtures.cjs`, expectations from the JS itself with the
  network stubbed), copied byte-for-byte to `crates/ssrf-policy/tests/fixtures/ssrf.v1.json`.
- `crates/stream-guard` (sbstndalton/noevia#516, #704): noevia-core's stream-guard.cjs, the
  incremental JSON validator over the restricted schema subset (type, required, properties,
  additionalProperties: false, enum, items, maxItems, maxLength) and its bounded correction
  request. Same first violation (message and path, unit for unit, after the same chunk) as the
  JS over UTF-16 code units, lone surrogates, split pairs and Node's `/\s/` included; maxBytes
  counts each chunk's `Buffer.byteLength` as the JS does. The state between chunks is bytes the
  host holds (bounded, checked on decode). No dependencies. Stricter than the JS, as refusals:
  schema shapes outside plain JSON subset use, maxBytes over 2 MiB, maxDepth over 1024,
  non-integer options. In `dav-parse.wasm` as `stream_guard` (STREAM_GUARD_IMPL). Table from
  noevia-core (`node tools/gen-stream-guard-fixtures.cjs`, synthetic texts and the real caller
  schemas, expectations from the JS itself), copied byte-for-byte to
  `crates/stream-guard/tests/fixtures/stream-guard.v1.json`.
- `crates/prompt-framing` (sbstndalton/noevia#769, #740): noevia-core's prompt-injection
  boundary, byte-identical to the JS over UTF-16 code units (lone surrogates included):
  `frameUntrusted`/`escapeClosing` (prompt-framing.cjs: the `<untrusted kind label>` block and
  its defused closing markers), the tool-layer provenance policy (provenance-policy.cjs: framed
  block parsing, NFKC/lowercase normalisation, 16-unit FNV-1a grams, sensitive key stems, the
  candidate forms of a value with WHATWG URL hosts and Node's `domainToUnicode`, `checkWrite`)
  and task packet schema 1 (task-packet.cjs: strict parse/validate with the JS's `path: rule`
  errors, render). The taint store is plain data the host hands back each call. In
  `dav-parse.wasm` as `frame_untrusted`, `escape_closing`, `provenance` and `task_packet`
  (PROMPT_FRAMING_IMPL). Table from noevia-core (`node tools/gen-prompt-framing-fixtures.cjs`
  on Node 22, the shipped runtime; synthetic text, seeded), copied byte-for-byte to
  `crates/prompt-framing/tests/fixtures/prompt-framing.v1.json`. Node 22's ada maps U+1E9E to
  "ss" (pre-15.1 UTS46); the crate does the same for hosts (see `idna_compat`).
- `model-files backups` (`crates/model-files/src/backups.rs`, sbstndalton/noevia#1021): which
  recovery copies of models.ini a model-manager write makes and which old ones it removes. The
  rotating `<file>.bak-*` copies keep ini.py's rule (newest 10 by name); the
  `<file>.noevia-backup-<revision>` copies, never removed before, keep the newest
  `keepRevisions` (default 10) by mtime, this write's copy always among them; a write with
  noevia-core's `backup: false` hint (#1003, one copy per auto-tune run) makes neither. Only
  listed names of the two patterns are ever returned. Table from `python3
  tools/gen-model-backups.py` (an independent reference of the specification), copied
  byte-for-byte to noevia-services `model-manager/tests/fixtures/model-backups.v1.json`.
- `crates/docx-text` + `bins/docx-text` (sbstndalton/noevia#981): the OCR service's DOCX
  text front. `docx-text extract < upload.docx` checks the ZIP container (EOCD, member
  count/sizes, encryption, compression ratio) and prints `{"text", "truncated", "scope"}`
  exactly as noevia-services' `ocr/docx_text.py` `extract_docx` does; refusals print
  `docx-text: refused: <class>` and exit 1. Same limits as Python (1000 members, 64 MiB,
  8 MiB XML, 200k characters, 25 MiB input), a strict streaming XML reader with no DTD or
  entities, and a ZIP reader stricter than `zipfile` (the crate docs list each difference).
  The differential corpus is regenerated with
  `uv run --python 3.12 tools/gen-docx-text.py --ocr <noevia-services>/ocr --bin target/release/docx-text`;
  copy `crates/docx-text/tests/fixtures/docx-text.v1.json` into noevia-services'
  `ocr/tests/fixtures/` when it changes. Producer compatibility (python-docx, pandoc,
  LibreOffice headless, macOS textutil, Java ZipOutputStream and Info-ZIP/ditto/zipfile re-packs,
  synthetic content) is
  `crates/docx-text/tests/fixtures/docx-producers.v1.json`, regenerated on a Mac with
  `uv run --python 3.12 --with python-docx tools/gen-docx-producers.py --ocr <noevia-services>/ocr --bin target/release/docx-text`
  (copied into noevia-services the same way).
- `crates/server-store` (full-Rust migration M2): read-only access to noevia-core's
  `UI_DATA_DIR/cowork.db` for the Rust front. Opens without CREATE, `query_only`, and an SQLite
  authorizer that refuses every write, DDL and ATTACH; busy timeout 5000 ms (better-sqlite3's
  default) and WAL, as Node. Refuses a schema newer than `schema_migrations` v5 (rechecked on
  every read) or missing a column it reads. M3: `Writer` writes only what the compiled
  `OWNED_TABLES` grants (the auth tables, per-table INSERT/UPDATE/DELETE; `audit_events`
  append-only; `diary_connectors` insert and delete only, the Diary connector credentials, #2206), `settings` only for
  `OWNED_SETTING_KEYS` through key-checked helpers, with `foreign_keys = ON`; it opens with the
  ownership token `RustAuth::owned()` (the old switch `NOEVIA_RUST_AUTH` is retired,
  sbstndalton/noevia#1071). Node always refuses the same writes (noevia-core
  `server/rust-auth.cjs`). `json.rs` is Node's `atomicJson` (same temp
  name, modes and rename, `JSON.stringify` bytes), gated by `OWNED_JSON_FILES` (the account-*.json
  records) and the ownership token.
- `crates/server-auth` (M2): noevia-core's request gate, read-only: auth.cjs `authenticate`
  (session cookie, legacy bearer), device-auth.cjs device tokens and `browserOnly`, `csrfValid`,
  `originValid` (never wider than Node: after a first-run setup that chose an address other
  than PUBLIC_ORIGIN, neither address matches, noevia#1254), `nativeClientAuth`, app-passwords.cjs `verifyDav` (Argon2 from the stored PHC),
  and secrets.cjs key loading with `secrets.key.previous`. Constant-time token compares, no
  user-existence timing on app passwords (the Argon2 decoy is built at startup).
  `noevia-server`'s `identity::ValidatedIdentity` uses it (a path WHATWG parsing would change
  is refused 400 before the gate). M3 `upkeep`: the writes Node's gate made on every request
  (a live session's `last_seen_at`, a rejected session's DELETE, a device grant's `last_used_at`
  at most once a minute), which the front always makes before proxying; the differential table
  records each case's writes and Rust must make the same ones. The address is the restart rule
  (`origin_from_settings`, always set by `AuthConfig::from_lookup`), as Node re-reads it.
  Differential table from noevia-core's own code at
  `contracts/http/core.ref`:
  `NOEVIA_CORE_CHECKOUT=<noevia-core> node tools/gen-auth-fixtures.cjs > crates/server-auth/tests/fixtures/node-auth.v1.json`
  (CI regenerates it and requires the committed copy to match).
- `crates/js-json` (M3): JSON with JavaScript's semantics for ported handlers: `JSON.parse` into
  ordered values (a repeated key keeps its first place), `JSON.stringify` bytes, `String()`,
  truthiness, UTF-16 lengths and slices. `js_json::wtf16` (M4) is the lossless variant for files
  Node writes: lone surrogates (a preview cut mid-emoji) kept and written back as `\udxxx`, JS
  property order for array-index keys; it says whether a refusal is one `JSON.parse` shares.
- `crates/server-projects` (M4): the project routes the front always answers (their switch
  `NOEVIA_RUST_PROJECTS` is retired, sbstndalton/noevia#1071): a project's images, and (in a
  noevia-server built with the cargo feature `rust-project-chats`, a default feature) its chat list (`GET`/`POST /api/projects/{id}/chats`, with core's
  getProject heal, instruction-skill reconcile, mergeChats and normalizeFrame). Differential table from core's own route on synthetic workspaces:
  `node tools/gen-project-chats-fixtures.cjs <noevia-core> crates/server-projects/tests/fixtures/node-chats.v1.json`;
  `tests/chats_property.rs` also runs generated saves through core when `NOEVIA_CORE_CHECKOUT` is set.
  With the cargo feature `rust-free-chats` also the free-chat list (`GET`/`POST /api/freechats`;
  the delete stays Node's): `node tools/gen-free-chats-fixtures.cjs <noevia-core>
  crates/server-projects/tests/fixtures/node-free-chats.v1.json`, `tests/free_chats_property.rs`.
- `crates/passkey` (M3): @simplewebauthn/server v14's `verifyRegistrationResponse` and
  `verifyAuthenticationResponse` as core auth.cjs calls them, check for check, so passkeys Node
  stored sign in under Rust: @hexagon/base64's lenient decoding, tiny-cbor's decode/re-encode
  (the stored `public_key`), the authenticator-data walk, COSE EC2 (P-256/384/521), RSA (PKCS#1
  v1.5, PSS) and Ed25519. Attestation `none` and `packed` self-attestation; other formats are
  refused (stricter). Compatibility: `NOEVIA_CORE_CHECKOUT=<noevia-core> node tools/gen-passkey-fixtures.cjs`
  builds registrations and assertions with a software authenticator, verified by core's own
  @simplewebauthn; `tests/compat.rs` must agree on every verdict, stored field and exact message
  (CI job `passkey-compat` runs it on a fresh run; keys are random per run).
- `crates/server-account` (M3): core's sign-in and account routes (routes/auth.cjs open and
  account mounts, routes/device-auth.cjs, routes/account.cjs for instructions/memory/preferences)
  over server-store's writer, in index.cjs's order with Node's bodies, statuses, cookies, audit
  details and in-memory rate limits; Argon2 bounded to 4 at a time like Node's thread pool.
  `noevia-server` always answers the sign-in and account routes with it (no switch since
  sbstndalton/noevia#1071); what Node's chain would hand on goes to Node. CI job `corpus-replay-front-rust-auth`
  replays the corpus that way with zero differences and Node's final data dir, plus a negative
  control (Node alone with the switch refuses setup).

## Checks

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

The toolchain is pinned in `rust-toolchain.toml`.

### CI

All CI jobs live in `.github/workflows/ci.yml` (one run per push or pull request). A new push to a
pull request cancels the superseded run; every main push runs to completion. A pull request that
changes nothing but markdown and `docs/` runs only `Rust fmt, clippy, test` and the `CI ok` gate;
every other job reports as skipped. Anything else, and every main push, runs every job. The decision is
in `.github/workflows/changed-areas.yml`; `tools/ci/changed_areas.py` (leaf-crate scoping, now unused
for gating) keeps its self-test: `python3 -m unittest tools/ci/test_changed_areas.py`.
Work-in-progress pushes put `[skip ci]` in the head commit message, so they start no runs at all.
Drop it from the last push, which must run CI before review.
