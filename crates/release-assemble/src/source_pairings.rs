//! The source pairings of assemble-release.sh (council p25), in script order (noevia main df816a8a = 02a649bc
//! for this script):
//! - large-document lock (script lines 3402-3425): Core's `large-document-lock.cjs` taking
//!   `large-document-file-lock.cjs` and the front's `rust-large-document-host-lock` capability go together, and
//!   both halves name the same lock file and take it with `BEGIN IMMEDIATE`;
//! - project source work (3426-3483): Core's `rust-project-source-work.cjs` refusal and the front's
//!   `rust-project-source-work` capability, the three capabilities it needs, no worker path left in Core, the
//!   same file-operation list (and storage latch while Core carries one), and exactly POST of the upload, the
//!   sync and the folder import's plan Rust's;
//! - source jobs (3484-3522): Core's `rust-source-jobs.cjs` refusal and the front's `rust-source-jobs`
//!   capability, no source journal client in Core and no internal source store in the front, exactly POST of
//!   the upload and the sync and GET of the poll Rust's; and, when neither half has moved but a source journal
//!   is there, the source job store pairing (Core's exported client and the front's compiled store with its
//!   six internal routes).
//!
//! Refusal texts are the script's `die` arguments, without the `assemble-release: ` prefix. Where the script
//! exits without a `die` (a `sed … | head -1` assignment of a missing file under `set -e -o pipefail`), the
//! answer is [`sed_abort`]'s text: the script stops there too, only without a message.
//!
//! Inert: nothing in the release path calls it (the `ASSEMBLE_RS_BIN` seam is the root's).
use crate::guard::{code_lines, move_capability, read_file, records, routes_toml_file, tab_fields, MoveKind};
use std::path::Path;

pub const LARGE_LOCK: &str = "large-document lock pairing";
pub const SOURCE_WORK: &str = "project source work ownership pairing";
pub const SOURCE_JOBS: &str = "source job ownership pairing";
pub const SOURCE_JOB_STORE: &str = "source job store pairing";

const LIB_RS: &str = "rs/bins/noevia-server/src/lib.rs";
const ROUTES: &str = "rs/contracts/http/routes.toml";

/// The script's silent exit at a `x="$(sed -n … FILE | head -1)"` assignment whose FILE cannot be read: sed's
/// status 2 is the pipeline's under `pipefail`, and `set -e` ends the script (sed's own message aside, which
/// the `2>/dev/null` forms hide).
pub fn sed_abort(rel: &str) -> String {
    format!("exit 2 without a message: sed could not read {rel} (set -e, pipefail)")
}

/// `move_capability lib.rs FEATURES NAME features`.
fn feature(tree: &Path, name: &str) -> bool {
    move_capability(read_file(&tree.join(LIB_RS)).as_deref(), "FEATURES", name, MoveKind::Features)
}

/// `grep -qF NEEDLE FILE` (also with `2>/dev/null`): some line holds NEEDLE; a missing file is false.
fn has(tree: &Path, rel: &str, needle: &str) -> bool {
    read_file(&tree.join(rel)).is_some_and(|src| holds(&src, needle.as_bytes()))
}

/// Some line of `text` holds `needle` (a needle without a newline, so the whole text is the same search).
fn holds(text: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && text.windows(needle.len()).any(|w| w == needle)
}

/// `grep -qiF NEEDLE FILE 2>/dev/null` for an ASCII needle. ASCII letters fold both ways; where a UTF-8 locale
/// also folds a non-ASCII character onto an ASCII letter of the needle (U+212A KELVIN SIGN = `k`, U+017F LONG S
/// = `s`, U+0131 DOTLESS I = `i`) that spelling counts too, so the port finds at least what grep finds in either locale (never looser:
/// a found needle refuses).
fn has_folded(tree: &Path, rel: &str, needle: &str) -> bool {
    let Some(src) = read_file(&tree.join(rel)) else {
        return false;
    };
    let needle = needle.as_bytes();
    (0..src.len()).any(|i| folded_at(&src, i, needle))
}

fn folded_at(hay: &[u8], mut i: usize, needle: &[u8]) -> bool {
    for &n in needle {
        let Some(&c) = hay.get(i) else {
            return false;
        };
        if c.eq_ignore_ascii_case(&n) {
            i += 1;
            continue;
        }
        let lower = n.to_ascii_lowercase();
        // KELVIN SIGN E2 84 AA, LATIN SMALL LETTER LONG S C5 BF.
        let alt: &[u8] = match lower {
            b'k' => b"\xE2\x84\xAA",
            b's' => b"\xC5\xBF",
            // LATIN SMALL LETTER DOTLESS I C4 B1 (folds onto `i` in GNU grep's UTF-8 matcher).
            b'i' => b"\xC4\xB1",
            _ => return false,
        };
        if hay.get(i..i + alt.len()) == Some(alt) {
            i += alt.len();
        } else {
            return false;
        }
    }
    true
}

/// The capture group of a `sed -n "s/^PREFIX\(…\)SUFFIX.*/\1/p"` the script uses.
#[derive(Clone, Copy, Debug)]
enum Capture {
    /// `[^q]*`: no `q` character.
    Without(u8),
    /// Exactly this text (the script's `\(source-file-ops\.json\)` forms).
    Exactly(&'static str),
}

/// `sed -n "s/^PREFIX\(VALUE\)SUFFIX.*/\1/p" FILE | head -1`: the value of the first line that starts with
/// `prefix`, then a value `cap` allows, then `suffix`. `Err(())` = FILE unreadable (sed's status 2).
/// A line that starts with `prefix` but is not valid UTF-8 answers with the whole line: in a UTF-8 locale
/// sed's `.*` stops at the bad byte and prints the unmatched tail with the value, so the shell's value is
/// never the clean one (in the C locale it may be, so there the port is the stricter one, which only ever
/// refuses).
fn sed_first(tree: &Path, rel: &str, prefix: &str, suffix: &str, cap: Capture) -> Result<Vec<u8>, ()> {
    let src = read_file(&tree.join(rel)).ok_or(())?;
    let suffix = suffix.as_bytes();
    for line in records(&src) {
        let Some(rest) = line.strip_prefix(prefix.as_bytes()) else {
            continue;
        };
        if std::str::from_utf8(line).is_err() {
            return Ok(line.to_vec());
        }
        let found = match cap {
            // `[^q]*` then SUFFIX, whose first byte is q: the value ends at the first q.
            Capture::Without(q) => {
                let end = rest.iter().position(|c| *c == q).unwrap_or(rest.len());
                let value = rest.get(..end).unwrap_or_default();
                rest.get(end..).is_some_and(|t| t.starts_with(suffix)).then_some(value)
            }
            Capture::Exactly(fixed) => rest
                .strip_prefix(fixed.as_bytes())
                .is_some_and(|t| t.starts_with(suffix))
                .then_some(fixed.as_bytes()),
        };
        if let Some(value) = found {
            return Ok(value.to_vec());
        }
    }
    Ok(Vec::new())
}

/// `[ -e PATH ]`: exists (following a symlink; a dangling one does not).
fn exists(tree: &Path, rel: &str) -> bool {
    tree.join(rel).exists()
}

fn shown(v: &[u8]) -> String {
    String::from_utf8_lossy(v).into_owned()
}

/// awk `n = split($4, m, /[^A-Z]+/)`: every non-empty piece is `want` and there is exactly one.
fn one_method(methods: &[u8], want: &[u8]) -> bool {
    let mut k = 0usize;
    for piece in methods.split(|c| !c.is_ascii_uppercase()) {
        if piece.is_empty() {
            continue;
        }
        if piece != want {
            return false;
        }
        k += 1;
    }
    k == 1
}

/// `routes_toml routes.toml | awk … | LC_ALL=C sort | tr '\n' ' '`: for each row naming one of `paths`,
/// owner `rust`, no switch and exactly the wanted method, printing the path; any other such row (or a
/// refused table: `pipefail`) is `Err(())`. The answer is the printed paths sorted bytewise, each followed by
/// a space.
fn owned_rows(tree: &Path, paths: &[(&str, &str)]) -> Result<Vec<u8>, ()> {
    let rt = routes_toml_file(&tree.join(ROUTES));
    if rt.error.is_some() {
        return Err(());
    }
    let mut printed: Vec<Vec<u8>> = Vec::new();
    for r in &rt.routes {
        let [path, owner, switch, methods] = tab_fields(r);
        let Some((_, want)) = paths.iter().find(|(p, _)| p.as_bytes() == path.as_slice()) else {
            continue;
        };
        if owner != b"rust" || switch != b"-" || !one_method(&methods, want.as_bytes()) {
            return Err(());
        }
        printed.push(path);
    }
    printed.sort();
    let mut out = Vec::new();
    for p in printed {
        out.extend_from_slice(&p);
        out.push(b' ');
    }
    Ok(out)
}

/// The large-document lock pairing on an assembled tree.
pub fn large_lock_pairing(tree: &Path) -> Result<(), String> {
    const CORE_LOCK: &str = "core/server/large-document-lock.cjs";
    const CORE_FILE_LOCK: &str = "core/server/large-document-file-lock.cjs";
    const RS_EXTRACT: &str = "rs/crates/server-projects/src/extract.rs";
    let core = has(tree, CORE_LOCK, "require('./large-document-file-lock.cjs')")
        && tree.join(CORE_FILE_LOCK).is_file();
    let rs = feature(tree, "rust-large-document-host-lock");
    if core != rs {
        return Err(format!("{LARGE_LOCK}: Core and Rust must share the host lock"));
    }
    if !core {
        return Ok(());
    }
    let core_file = sed_first(tree, CORE_FILE_LOCK, "const LOCK_FILE = '", "';", Capture::Without(b'\''),)
        .map_err(|()| sed_abort(CORE_FILE_LOCK))?;
    let rs_file = sed_first(
        tree,
        RS_EXTRACT,
        "pub const LARGE_LOCK_FILE: &str = \"",
        "\";",
        Capture::Without(b'"'),
    )
    .map_err(|()| sed_abort(RS_EXTRACT))?;
    if core_file.is_empty() || core_file != rs_file {
        return Err(format!(
            "{LARGE_LOCK}: Core and Rust must name the same lock file (Core '{}', Rust '{}')",
            shown(&core_file),
            shown(&rs_file)
        ));
    }
    if !(has(tree, CORE_FILE_LOCK, "db.exec('BEGIN IMMEDIATE')")
        && has(tree, RS_EXTRACT, "execute_batch(\"BEGIN IMMEDIATE\")"))
    {
        return Err(format!(
            "{LARGE_LOCK}: Core and Rust must both take the lock with BEGIN IMMEDIATE"
        ));
    }
    Ok(())
}

/// The three routes the source work pairing gives Rust (POST each), in the script's expected order.
pub const SOURCE_WORK_ROUTES: &[(&str, &str)] = &[
    ("/api/projects/{id}/folder-import/plan", "POST"),
    ("/api/projects/{id}/sources/sync", "POST"),
    ("/api/projects/{id}/upload", "POST"),
];

/// The three routes the source job pairing gives Rust.
pub const SOURCE_JOB_ROUTES: &[(&str, &str)] = &[
    ("/api/projects/{id}/source-jobs/{jobId}", "GET"),
    ("/api/projects/{id}/sources/sync", "POST"),
    ("/api/projects/{id}/upload", "POST"),
];

fn expected(routes: &[(&str, &str)]) -> Vec<u8> {
    routes.iter().flat_map(|(p, _)| [p.as_bytes(), b" "].concat()).collect()
}

/// The project source work pairing on an assembled tree.
pub fn source_work_pairing(tree: &Path) -> Result<(), String> {
    const INDEX: &str = "core/server/index.cjs";
    const OPS_CORE: &str = "core/server/rust-source-ops.cjs";
    const OPS_RS: &str = "rs/crates/server-projects/src/source_ops.rs";
    const LATCH_CORE: &str = "core/server/storage-latch.cjs";
    const LATCH_RS: &str = "rs/crates/server-projects/src/storage_latch.rs";
    let core = has(tree, INDEX, "require('./rust-project-source-work.cjs')");
    let rs = feature(tree, "rust-project-source-work");
    if core != rs {
        return Err(format!("{SOURCE_WORK}: Core and Rust must move together"));
    }
    if !rs {
        return Ok(());
    }
    for needed in ["rust-source-jobs", "rust-document-extraction", "rust-large-document-host-lock"] {
        if !feature(tree, needed) {
            return Err(format!("{SOURCE_WORK}: needs the {needed} capability"));
        }
    }
    let worker_gone = !exists(tree, "core/server/source-work.cjs")
        && !exists(tree, "core/server/folder-import.cjs")
        && !exists(tree, "core/server/pdf-reduce.cjs")
        && !has_folded(tree, "core/server/routes/projects.cjs", "x-noevia-source-work")
        && !has_folded(tree, INDEX, "x-noevia-source-work");
    if !worker_gone {
        return Err(format!("{SOURCE_WORK}: Core still carries the worker path"));
    }
    if !tree.join(OPS_CORE).is_file() {
        return Err(format!(
            "{SOURCE_WORK}: Core lacks its readers of the front's file operations"
        ));
    }
    let core_ops = sed_first(tree, OPS_CORE, "const FILE = '", "';", Capture::Exactly("source-file-ops.json"),)
        .map_err(|()| sed_abort(OPS_CORE))?;
    let rs_ops = sed_first(
        tree,
        OPS_RS,
        "pub const FILE: &str = \"",
        "\";",
        Capture::Exactly("source-file-ops.json"),
    )
    .map_err(|()| sed_abort(OPS_RS))?;
    if core_ops.is_empty() || core_ops != rs_ops {
        return Err(format!(
            "{SOURCE_WORK}: Core and Rust must name the same file-operation list (Core '{}', Rust '{}')",
            shown(&core_ops),
            shown(&rs_ops)
        ));
    }
    // `code_lines index.cjs | grep -o "storage-latch\.db" | head -1 || true`.
    let index_code = code_lines(read_file(&tree.join(INDEX)).as_deref());
    let core_latch: &[u8] = if holds(&index_code, b"storage-latch.db") { b"storage-latch.db" } else { b"" };
    let latch_module = tree.join(LATCH_CORE).is_file();
    if latch_module || !core_latch.is_empty() {
        if !latch_module {
            return Err(format!(
                "{SOURCE_WORK}: Core lacks its reader of the storage latch it names"
            ));
        }
        let rs_latch = sed_first(
            tree,
            LATCH_RS,
            "pub const FILE: &str = \"",
            "\";",
            Capture::Exactly("storage-latch.db"),
        )
        .map_err(|()| sed_abort(LATCH_RS))?;
        if core_latch.is_empty() || core_latch != rs_latch.as_slice() {
            return Err(format!(
                "{SOURCE_WORK}: Core and Rust must name the same storage latch file (Core '{}', Rust '{}')",
                shown(core_latch),
                shown(&rs_latch)
            ));
        }
        let latch_core_code = code_lines(read_file(&tree.join(LATCH_CORE)).as_deref());
        let latch_rs_code = code_lines(read_file(&tree.join(LATCH_RS)).as_deref());
        if !(holds(&latch_core_code, b"exec('BEGIN IMMEDIATE')")
            && holds(&latch_rs_code, b"execute_batch(\"BEGIN IMMEDIATE\")"))
        {
            return Err(format!(
                "{SOURCE_WORK}: Core and Rust must both change the storage latch with BEGIN IMMEDIATE"
            ));
        }
    }
    if !tree.join(ROUTES).is_file() {
        return Err(format!("{SOURCE_WORK}: missing route contract"));
    }
    let routes = owned_rows(tree, SOURCE_WORK_ROUTES).map_err(|()| {
        format!("{SOURCE_WORK}: exactly POST of the upload, the sync and the folder import's plan must belong to Rust")
    })?;
    if routes != expected(SOURCE_WORK_ROUTES) {
        return Err(format!("{SOURCE_WORK}: incomplete route ownership"));
    }
    Ok(())
}

const STORE_CLIENT: &str = "core/server/project-store-client.cjs";
const SOURCE_JOBS_RS: &str = "rs/crates/server-projects/src/source_jobs.rs";
const PROJECT_STORE_RS: &str = "rs/bins/noevia-server/src/project_store.rs";

/// `grep -qE 'SOURCE_JOBS_CLIENT_MARKER|sourceJobsFor\(' project-store-client.cjs 2>/dev/null`.
fn journal_client(tree: &Path) -> bool {
    read_file(&tree.join(STORE_CLIENT))
        .is_some_and(|s| holds(&s, b"SOURCE_JOBS_CLIENT_MARKER") || holds(&s, b"sourceJobsFor("))
}

/// The script's `core_source_client`.
pub fn core_source_client(tree: &Path) -> bool {
    move_capability(
        read_file(&tree.join(STORE_CLIENT)).as_deref(),
        "SOURCE_JOBS_CLIENT_MARKER",
        "noevia-source-jobs-client/1",
        MoveKind::Js,
    )
}

/// The six internal routes of the front's source store.
pub const STORE_ROUTES: [&str; 6] = ["recover", "start", "abandon", "progress", "finish", "read"];

/// The script's `rs_source_store`.
pub fn rs_source_store(tree: &Path) -> bool {
    if !move_capability(
        read_file(&tree.join(SOURCE_JOBS_RS)).as_deref(),
        "SOURCE_JOBS_STORE_MARKER",
        "noevia-source-jobs-store/1",
        MoveKind::Rust,
    ) {
        return false;
    }
    if !move_capability(
        read_file(&tree.join(LIB_RS)).as_deref(),
        "FEATURES",
        "server_projects::source_jobs::SOURCE_JOBS_STORE_MARKER",
        MoveKind::FeatureRef,
    ) {
        return false;
    }
    // grep -qxF 'pub mod source_jobs;' (grep's lines: split at `\n`).
    let whole_line = read_file(&tree.join("rs/crates/server-projects/src/lib.rs"))
        .is_some_and(|s| s.split(|c| *c == b'\n').any(|l| l == b"pub mod source_jobs;"));
    if !whole_line {
        return false;
    }
    if !has(tree, PROJECT_STORE_RS, "use server_projects::source_jobs as jobs;") {
        return false;
    }
    STORE_ROUTES.iter().all(|route| {
        has(
            tree,
            PROJECT_STORE_RS,
            &format!(".route(\"/v1/source-jobs/{route}\", source_route("),
        )
    })
}

/// The source job pairing (and, on its `elif` branch, the source job store pairing) on an assembled tree.
pub fn source_jobs_pairing(tree: &Path) -> Result<(), String> {
    let core = has(tree, "core/server/index.cjs", "require('./rust-source-jobs.cjs')");
    let rs = feature(tree, "rust-source-jobs");
    if core != rs {
        return Err(format!("{SOURCE_JOBS}: Core and Rust must move together"));
    }
    if rs {
        if journal_client(tree) || exists(tree, "core/server/source-jobs.cjs") {
            return Err(format!("{SOURCE_JOBS}: Core still carries a source journal client"));
        }
        if has(tree, LIB_RS, "SOURCE_JOBS_STORE_MARKER") || has(tree, PROJECT_STORE_RS, "/v1/source-jobs/") {
            return Err(format!(
                "{SOURCE_JOBS}: the front still serves the internal source store"
            ));
        }
        if !tree.join(ROUTES).is_file() {
            return Err(format!("{SOURCE_JOBS}: missing route contract"));
        }
        let routes = owned_rows(tree, SOURCE_JOB_ROUTES).map_err(|()| {
            format!("{SOURCE_JOBS}: exactly POST of the upload and the sync and GET of the poll must belong to Rust")
        })?;
        if routes != expected(SOURCE_JOB_ROUTES) {
            return Err(format!("{SOURCE_JOBS}: incomplete route ownership"));
        }
        return Ok(());
    }
    let journal = tree.join(SOURCE_JOBS_RS).is_file()
        || journal_client(tree)
        || has(tree, "core/server/source-jobs.cjs", "workspace.sourceJobs");
    if journal && !(core_source_client(tree) && rs_source_store(tree)) {
        return Err(format!("{SOURCE_JOB_STORE}: core needs an exported source client and Rust needs the compiled source store capability and six internal routes"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_method_is_the_awk_split() {
        assert!(one_method(b"POST", b"POST"));
        assert!(one_method(b"\"POST\"", b"POST"));
        assert!(one_method(b" POST, ", b"POST"));
        for no in [&b"-"[..], b"", b"GET,POST", b"POST,POST", b"POSTS", b"post"] {
            assert!(!one_method(no, b"POST"), "{}", String::from_utf8_lossy(no));
        }
        assert!(one_method(b"GET", b"GET"));
    }

    #[test]
    fn folding_finds_what_grep_i_finds() {
        let hay = b"headers['X-Noevia-Source-Work']";
        assert!((0..hay.len()).any(|i| folded_at(hay, i, b"x-noevia-source-work")));
        let kelvin = "x-noevia-source-wor\u{212A}".as_bytes();
        assert!(folded_at(kelvin, 0, b"x-noevia-source-work"));
        let long_s = "x-noevia-\u{17F}ource-work".as_bytes();
        assert!(folded_at(long_s, 0, b"x-noevia-source-work"));
        let dotless = "x-no\u{131}evia-source-work".replace("no\u{131}evia", "noev\u{131}a");
        assert!(folded_at(dotless.as_bytes(), 0, b"x-noevia-source-work"));
        assert!(!folded_at(b"x-noevia-source-wor", 0, b"x-noevia-source-work"));
        assert!(!folded_at(b"x_noevia-source-work", 0, b"x-noevia-source-work"));
    }

    #[test]
    fn the_expected_route_lists_are_the_script_strings() {
        assert_eq!(
            expected(SOURCE_WORK_ROUTES),
            b"/api/projects/{id}/folder-import/plan /api/projects/{id}/sources/sync /api/projects/{id}/upload "
        );
        assert_eq!(
            expected(SOURCE_JOB_ROUTES),
            b"/api/projects/{id}/source-jobs/{jobId} /api/projects/{id}/sources/sync /api/projects/{id}/upload "
        );
        // LC_ALL=C sort is bytewise: the lists above are already sorted.
        for list in [SOURCE_WORK_ROUTES, SOURCE_JOB_ROUTES] {
            let mut sorted = list.to_vec();
            sorted.sort();
            assert_eq!(sorted, list);
        }
    }
}
