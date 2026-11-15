//! The auto-tune read and runner ownership pairings of assemble-release.sh (council p25): script lines
//! 1826-1891 (noevia main df816a8a = 02a649bc for this script).
//! - read (#2306): Core's `rust-autotune-read.cjs` refusal and the front's `rust-autotune-read` capability
//!   move together; every `routes.toml` row of `/api/models/autotune` is Node's until then and Rust's GET (or
//!   GET and POST, the runner pair) after, with no switch; then Core refuses exactly GET status, carries no
//!   public status formatter or GET handler, keeps POST start, exposes the raw status facts and mounts the
//!   facts bridge with the front's captured secret;
//! - runner (R6, #2516): Core requiring `rust-autotune-runner.cjs` and the front's GET+POST row go together,
//!   and a GET+POST front forwards POST to Node behind the native runner switch, carries the runner module
//!   switched by `AUTOTUNE_RUNNER_IMPL`, beside a Core module that reads the same switch.
//!
//! Refusal texts are the script's `die` arguments, without the `assemble-release: ` prefix. Inert: nothing
//! in the release path calls it.
use crate::bridged::{captured_secret, code_has, secret_near};
use crate::guard::{
    code_lines, grep_fixed, move_capability, project_routes_core, read_file, routes_toml_file, tab_fields, MoveKind,
};
use std::path::Path;

pub const READ: &str = "auto-tune read ownership pairing";
pub const RUNNER: &str = "auto-tune runner ownership pairing";
const PATH: &[u8] = b"/api/models/autotune";

/// The awk's `m = $4; gsub(/[ \t]/, "", m); if (m == "POST,GET") m = "GET,POST"`.
pub fn row_methods(methods: &[u8]) -> Vec<u8> {
    let m: Vec<u8> = methods.iter().copied().filter(|c| *c != b' ' && *c != b'\t').collect();
    if m == b"POST,GET" {
        b"GET,POST".to_vec()
    } else {
        m
    }
}

/// `atr_rows`: the methods of each `/api/models/autotune` row, `Err(())` = the awk's `exit 1`. A missing
/// table is `None` (the variable stays unset); a refused one has no rows.
fn rows(tree: &Path, rs: bool) -> Result<Option<Vec<Vec<u8>>>, ()> {
    let contract = tree.join("rs/contracts/http/routes.toml");
    if !contract.is_file() {
        return Ok(None);
    }
    let rt = routes_toml_file(&contract);
    let mut out = Vec::new();
    if rt.error.is_some() {
        return Ok(Some(out));
    }
    for r in &rt.routes {
        let [path, owner, switch, methods] = tab_fields(r);
        if path != PATH {
            continue;
        }
        let m = row_methods(&methods);
        if rs && (owner != b"rust" || switch != b"-" || (m != b"GET" && m != b"GET,POST")) {
            return Err(());
        }
        if !rs && owner != b"node" {
            return Err(());
        }
        out.push(m);
    }
    Ok(Some(out))
}

fn file(tree: &Path, rel: &str) -> Option<Vec<u8>> {
    read_file(&tree.join(rel))
}

/// Both auto-tune pairings on an assembled tree, in the script's order.
pub fn autotune_pairing(tree: &Path) -> Result<(), String> {
    const INDEX: &str = "core/server/index.cjs";
    let core = grep_fixed(&tree.join(INDEX), "require('./rust-autotune-read.cjs')");
    let rs = move_capability(
        file(tree, "rs/bins/noevia-server/src/lib.rs").as_deref(),
        "FEATURES",
        "rust-autotune-read",
        MoveKind::Features,
    );
    if core != rs {
        return Err(format!("{READ}: Core and Rust must move together"));
    }
    let rows = rows(tree, rs).map_err(|()| {
        format!("{READ}: GET only; POST start and other methods stay Node (POST beside GET only with the #2516 runner pair)")
    })?
    .unwrap_or_default();
    // `printf '%s\n' "${atr_rows:-}" | cut -f2`: one row gives its methods; none gives ""; several give
    // several lines, which equal neither GET,POST nor the path.
    let one = rows.len() == 1;
    let only: &[u8] = if one { rows.first().map(Vec::as_slice).unwrap_or_default() } else { b"" };
    let index_code = code_lines(file(tree, INDEX).as_deref());
    let needle: &[u8] = b"require('./rust-autotune-runner.cjs')";
    let runner_core = index_code.windows(needle.len()).any(|w| w == needle);
    let runner_rs = rs && one && only == b"GET,POST";
    if runner_core && !runner_rs {
        return Err(format!("{RUNNER}: Core requires rust-autotune-runner.cjs (builds no auto-tuner with AUTOTUNE_RUNNER_IMPL=rust) but the Rust front's /api/models/autotune row is not GET and POST (POST start would reach a Core with no auto-tuner)"));
    }
    if runner_rs && !runner_core {
        return Err(format!("{RUNNER}: the Rust front's /api/models/autotune row lists GET and POST (its native runner starts with AUTOTUNE_RUNNER_IMPL=rust) but Core lacks require('./rust-autotune-runner.cjs') (Core would build its own auto-tuner on the same state file)"));
    }
    if runner_rs {
        let handler = file(tree, "rs/bins/noevia-server/src/autotune_read_routes.rs");
        if !(code_has(handler.as_deref(), r"req[.]method[(][)] != Method::GET && !native_start")
            && code_has(handler.as_deref(), r"app[.]proxy[.]forward[(]"))
        {
            return Err(format!("{RUNNER}: the Rust front's row lists POST but autotune_read_routes.rs does not forward POST to Node behind the native runner switch"));
        }
        let lib_code = code_lines(file(tree, "rs/bins/noevia-server/src/lib.rs").as_deref());
        let module = lib_code.split(|c| *c == b'\n').any(|l| l == b"pub mod autotune_runner;");
        if !(module
            && code_has(
                file(tree, "rs/bins/noevia-server/src/model_maint/autotune_deps.rs").as_deref(),
                r#"^pub const IMPL_ENV: &str = "AUTOTUNE_RUNNER_IMPL";"#,
            ))
        {
            return Err(format!("{RUNNER}: the Rust front's row lists POST but the front carries no native runner switched by AUTOTUNE_RUNNER_IMPL"));
        }
        if !code_has(
            file(tree, "core/server/rust-autotune-runner.cjs").as_deref(),
            r"^const IMPL_ENV = 'AUTOTUNE_RUNNER_IMPL';",
        ) {
            return Err(format!(
                "{RUNNER}: Core's server/rust-autotune-runner.cjs does not read AUTOTUNE_RUNNER_IMPL"
            ));
        }
    }
    if !rs {
        return Ok(());
    }
    if !one {
        return Err(format!("{READ}: incomplete route ownership"));
    }
    let refused = project_routes_core(file(tree, "core/server/rust-autotune-read.cjs").as_deref(), "OWNED_ROUTES");
    if refused != [b"GET /api/models/autotune".to_vec()] {
        return Err(format!("{READ}: Core must refuse exactly GET status"));
    }
    if code_has(
        file(tree, "core/server/llamacpp-full-autotune.cjs").as_deref(),
        r"(^|[^[:alnum:]_$])const[[:space:]]+status[[:space:]]*=[[:space:]]*(model|[(][[:space:]]*model[[:space:]]*[)])[[:space:]]*=>",
    ) {
        return Err(format!("{READ}: Core still carries the public status formatter"));
    }
    let models = file(tree, "core/server/routes/models.cjs");
    if code_has(models.as_deref(), r"modelManager[.]autotune[.]status[[:space:]]*[(]") {
        return Err(format!("{READ}: Core still carries the public GET handler"));
    }
    if !code_has(models.as_deref(), r"modelManager[.]autotune[.]start[[:space:]]*[(]") {
        return Err(format!("{READ}: POST start must stay Node-owned"));
    }
    if !code_has(
        file(tree, "core/server/llamacpp-manager.cjs").as_deref(),
        "statusFacts: autotuner.statusFacts",
    ) {
        return Err(format!("{READ}: Core does not expose raw status facts"));
    }
    if !tree.join("core/server/rust-autotune-read-bridge.cjs").is_file() {
        return Err(format!("{READ}: missing facts bridge"));
    }
    let mount: &[u8] = b"autotuneReadBridge(req, res)";
    if !index_code.windows(mount.len()).any(|w| w == mount) {
        return Err(format!("{READ}: missing facts bridge mount"));
    }
    match captured_secret(&index_code) {
        Some(s) if !s.is_empty() && secret_near(&index_code, r"createAutotuneReadBridge\(\{", &s) => Ok(()),
        _ => Err(format!("{READ}: facts bridge needs the front captured secret")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn methods_are_normalized_as_the_awk_does() {
        assert_eq!(row_methods(b"GET"), b"GET");
        assert_eq!(row_methods(b"GET, POST"), b"GET,POST");
        assert_eq!(row_methods(b"POST,\tGET"), b"GET,POST");
        assert_eq!(row_methods(b" G E T "), b"GET");
        assert_eq!(row_methods(b"-"), b"-");
    }
}
