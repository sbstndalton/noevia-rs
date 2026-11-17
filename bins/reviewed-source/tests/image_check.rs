//! `code-sandbox-image-check`: the three Node one-liners of noevia-core's code-sandbox image, ported.
//!
//! With `CODE_SANDBOX_IMAGE_CHECK_ORACLE=<noevia-core checkout>` the references themselves are run on every
//! case (node 22): `code-sandbox/sandbox-bridge-wasm.cjs` `ensure()` (copied beside each case's lock and
//! module, so its own default paths are used) and the capabilities `node -e` script taken verbatim from
//! `code-sandbox/Dockerfile`. `CODE_SANDBOX_IMAGE_CHECK_ORACLE_REQUIRED=1` turns a missing oracle into a
//! failure. The archive stage is compared with GNU `tar --strip-components=1` whenever `tar` is installed.
#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::type_complexity
)]

mod common;
use common::{gzip, Tar};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_code-sandbox-image-check");

// ---------------------------------------------------------------------------------------------------------
// Running the binary and the references.

struct Outcome {
    ok: bool,
    stderr: String,
}

fn run_bin(args: &[&str], stdin: &[u8], env: &[(&str, &str)]) -> Outcome {
    let mut command = Command::new(BIN);
    command.args(args).env_remove("SANDBOX_BRIDGE_WASM");
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A child that refuses before reading stdin may close it first: a broken pipe is not a test failure.
    let written = child.stdin.take().unwrap().write_all(stdin);
    assert!(
        written.is_ok()
            || written
                .as_ref()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::BrokenPipe)
    );
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if output.status.success() {
        assert!(stderr.is_empty(), "success must be silent: {stderr}");
    } else {
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert_eq!(stderr.lines().count(), 1, "one line: {stderr}");
        assert!(stderr.starts_with("code-sandbox-image-check: "), "{stderr}");
    }
    Outcome {
        ok: output.status.success(),
        stderr,
    }
}

fn oracle_core() -> Option<PathBuf> {
    match std::env::var_os("CODE_SANDBOX_IMAGE_CHECK_ORACLE").filter(|v| !v.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir)),
        None => {
            assert!(
                std::env::var("CODE_SANDBOX_IMAGE_CHECK_ORACLE_REQUIRED").as_deref() != Ok("1"),
                "CODE_SANDBOX_IMAGE_CHECK_ORACLE_REQUIRED=1 but CODE_SANDBOX_IMAGE_CHECK_ORACLE is unset"
            );
            println!("skipped: the Node oracle (set CODE_SANDBOX_IMAGE_CHECK_ORACLE=<noevia-core checkout>)");
            None
        }
    }
}

fn node(script: &str, args: &[&str], stdin: &[u8]) -> (bool, String) {
    let mut child = Command::new("node")
        .arg("-e")
        .arg(script)
        .args(args)
        .env_remove("SANDBOX_BRIDGE_WASM")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("node on PATH for the oracle");
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    let output = child.wait_with_output().unwrap();
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).trim().to_string(),
    )
}

// ---------------------------------------------------------------------------------------------------------
// A tiny WebAssembly encoder.

fn leb(mut value: u32) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return out;
        }
        out.push(byte | 0x80);
    }
}

fn name(text: &str) -> Vec<u8> {
    let mut out = leb(text.len() as u32);
    out.extend_from_slice(text.as_bytes());
    out
}

fn vec_of(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = leb(items.len() as u32);
    for item in items {
        out.extend_from_slice(item);
    }
    out
}

fn section(id: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![id];
    out.extend(leb(body.len() as u32));
    out.extend_from_slice(body);
    out
}

const ABI: [&str; 11] = [
    "memory",
    "sb_input",
    "sb_frame_new",
    "sb_frame_push",
    "sb_frame_reset",
    "sb_frame_free",
    "sb_tool_call",
    "sb_start",
    "sb_contained",
    "sb_output_ptr",
    "sb_output_len",
];

/// The parts of a module; `build` writes them in section order.
#[derive(Clone)]
struct Module {
    header: Vec<u8>,
    types: Vec<Vec<u8>>,
    imports: Vec<Vec<u8>>,
    functions: Vec<u32>,
    tables: Vec<Vec<u8>>,
    memories: Vec<Vec<u8>>,
    exports: Vec<(String, u8, u32)>,
    start: Option<u32>,
    elements: Vec<Vec<u8>>,
    bodies: Vec<Vec<u8>>,
    data: Vec<Vec<u8>>,
    custom: bool,
    /// Raw sections inserted right after the header (for order tests).
    early: Vec<Vec<u8>>,
}

/// type 0: [] -> [i32]; type 1: [] -> []
fn abi_module() -> Module {
    let ret_i32 = vec![0x60, 0x00, 0x01, 0x7f];
    let unit = vec![0x60, 0x00, 0x00];
    let body = vec![0x00, 0x41, 0x00, 0x0b]; // no locals; i32.const 0; end
    let mut exports = vec![("memory".to_string(), 2u8, 0u32)];
    for (i, name) in ABI.iter().skip(1).enumerate() {
        exports.push((name.to_string(), 0, i as u32));
    }
    Module {
        header: b"\0asm\x01\0\0\0".to_vec(),
        types: vec![ret_i32, unit],
        imports: Vec::new(),
        functions: vec![0; 10],
        tables: Vec::new(),
        memories: vec![vec![0x00, 0x01]], // min 1 page
        exports,
        start: None,
        elements: Vec::new(),
        bodies: vec![body; 10],
        data: Vec::new(),
        custom: true,
        early: Vec::new(),
    }
}

impl Module {
    fn build(&self) -> Vec<u8> {
        let mut out = self.header.clone();
        for raw in &self.early {
            out.extend_from_slice(raw);
        }
        if self.custom {
            let mut body = name("producers");
            body.extend_from_slice(b"anything at all");
            out.extend(section(0, &body));
        }
        out.extend(section(1, &vec_of(&self.types)));
        if !self.imports.is_empty() {
            out.extend(section(2, &vec_of(&self.imports)));
        }
        let functions: Vec<Vec<u8>> = self.functions.iter().map(|t| leb(*t)).collect();
        out.extend(section(3, &vec_of(&functions)));
        if !self.tables.is_empty() {
            out.extend(section(4, &vec_of(&self.tables)));
        }
        if !self.memories.is_empty() {
            out.extend(section(5, &vec_of(&self.memories)));
        }
        let exports: Vec<Vec<u8>> = self
            .exports
            .iter()
            .map(|(n, kind, index)| {
                let mut e = name(n);
                e.push(*kind);
                e.extend(leb(*index));
                e
            })
            .collect();
        out.extend(section(7, &vec_of(&exports)));
        if let Some(start) = self.start {
            out.extend(section(8, &leb(start)));
        }
        if !self.elements.is_empty() {
            out.extend(section(9, &vec_of(&self.elements)));
        }
        let bodies: Vec<Vec<u8>> = self
            .bodies
            .iter()
            .map(|b| {
                let mut e = leb(b.len() as u32);
                e.extend_from_slice(b);
                e
            })
            .collect();
        out.extend(section(10, &vec_of(&bodies)));
        if !self.data.is_empty() {
            out.extend(section(11, &vec_of(&self.data)));
        }
        out
    }
}

fn data_segment(offset: u32, len: usize) -> Vec<u8> {
    let mut seg = vec![0x00, 0x41];
    // i32.const as signed LEB: an offset below 2^31 is non-negative, encoded with a clear sign bit.
    let mut value = offset as i64;
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if (value == 0 && byte & 0x40 == 0) || (value == -1 && byte & 0x40 != 0) {
            seg.push(byte);
            break;
        }
        seg.push(byte | 0x80);
    }
    seg.push(0x0b);
    seg.extend(leb(len as u32));
    seg.extend(std::iter::repeat_n(0x2a, len));
    seg
}

/// The module cases: (name, module bytes, the reason this port gives, the reason Node gives).
/// `None` for Node: a named difference whose engine verdict is printed, not asserted.
fn wasm_cases() -> Vec<(&'static str, Vec<u8>, &'static str, Option<&'static str>)> {
    let good = abi_module();
    let mut cases: Vec<(&'static str, Vec<u8>, &'static str, Option<&'static str>)> = Vec::new();
    let mut add = |name: &'static str, bytes: Vec<u8>, reason: &'static str| {
        cases.push((name, bytes, reason, Some(reason)))
    };

    add("abi module", good.build(), "ok");
    let mut m = good.clone();
    m.custom = false;
    add("no custom section", m.build(), "ok");
    let mut m = good.clone();
    m.exports.push(("extra".into(), 0, 3));
    add("an extra export", m.build(), "ok");
    let mut m = good.clone();
    m.exports.retain(|(n, _, _)| n != "sb_output_len");
    add("an ABI export missing", m.build(), "abi");
    let mut m = good.clone();
    m.exports.retain(|(n, _, _)| n != "memory");
    m.exports.push(("memory".into(), 0, 0));
    add(
        "memory exported as a function (names only)",
        m.build(),
        "ok",
    );
    let mut m = good.clone();
    m.imports
        .push([name("env"), name("f"), vec![0x00, 0x01]].concat());
    add("one function import", m.build(), "abi");
    let mut m = good.clone();
    m.imports
        .push([name("env"), name("g"), vec![0x03, 0x7f, 0x00]].concat());
    add("one global import", m.build(), "abi");
    let mut m = good.clone();
    m.imports
        .push([name("env"), name("f"), vec![0x00, 0x09]].concat());
    add("an import of a missing type", m.build(), "compile");
    let mut m = good.clone();
    m.header = b"\0asn\x01\0\0\0".to_vec();
    add("bad magic", m.build(), "compile");
    let mut m = good.clone();
    m.header = b"\0asm\x02\0\0\0".to_vec();
    add("version 2", m.build(), "compile");
    let mut bytes = good.build();
    bytes.pop();
    add("truncated", bytes, "compile");
    let mut bytes = good.build();
    bytes.push(0x00);
    add("a trailing byte", bytes, "compile");
    add("empty file", Vec::new(), "compile");
    add("header only", b"\0asm\x01\0\0\0".to_vec(), "abi");
    let mut m = good.clone();
    m.exports.push(("sb_input".into(), 0, 2));
    add("a duplicate export name", m.build(), "compile");
    let mut m = good.clone();
    m.exports.push(("far".into(), 0, 10));
    add("an export past the last function", m.build(), "compile");
    let mut m = good.clone();
    m.exports.push(("mem2".into(), 2, 1));
    add("an export of a missing memory", m.build(), "compile");
    let mut m = good.clone();
    m.exports.push(("bad\u{fffd}".into(), 0, 1));
    let mut bytes = m.build();
    let at = bytes
        .windows(3)
        .position(|w| w == "\u{fffd}".as_bytes())
        .unwrap();
    bytes[at] = 0xff;
    add("an export name that is not UTF-8", bytes, "compile");
    let mut m = good.clone();
    m.early.push(section(7, &vec_of(&[])));
    add(
        "a second export section, out of order",
        m.build(),
        "compile",
    );
    let mut m = good.clone();
    m.bodies.pop();
    add("one body fewer than functions", m.build(), "compile");
    let mut m = good.clone();
    m.functions.push(0);
    add("one function without a body", m.build(), "compile");
    let mut m = good.clone();
    m.bodies[3] = vec![0x00, 0x41, 0x00];
    add("a body without end", m.build(), "compile");
    let mut m = good.clone();
    m.bodies[4] = vec![0x01, 0x02, 0x7f, 0x41, 0x00, 0x0b];
    add("a body with locals", m.build(), "ok");
    let mut m = good.clone();
    m.bodies[4] = vec![0x01, 0x02, 0x55, 0x41, 0x00, 0x0b];
    add("a local of an unknown type", m.build(), "compile");
    let mut m = good.clone();
    m.functions[2] = 7;
    add("a function of a missing type", m.build(), "compile");
    let mut m = good.clone();
    m.memories = vec![vec![0x00, 0x81, 0x80, 0x04]]; // 65537 pages
    add("a memory over 4 GiB", m.build(), "compile");
    let mut m = good.clone();
    m.memories = vec![vec![0x01, 0x02, 0x01]];
    add("a memory maximum below its minimum", m.build(), "compile");
    let mut m = good.clone();
    m.memories = vec![vec![0x01, 0x01, 0x10]];
    add("a memory with a maximum", m.build(), "ok");
    let mut m = good.clone();
    m.memories = vec![vec![0x00, 0x81, 0x00]]; // padded LEB for 1
    add("a padded but valid LEB128", m.build(), "ok");
    let mut m = good.clone();
    m.memories = vec![vec![0x00, 0x81, 0x80, 0x80, 0x80, 0x80, 0x00]];
    add("an over-long LEB128", m.build(), "compile");
    let mut m = good.clone();
    m.memories = vec![vec![0x00, 0x81, 0x80, 0x80, 0x80, 0x10]];
    add("a LEB128 with bits above 32", m.build(), "compile");
    let mut m = good.clone();
    m.data.push(data_segment(16, 8));
    add("a data segment inside memory", m.build(), "ok");
    let mut m = good.clone();
    m.data.push(data_segment(65530, 6));
    add("a data segment ending at the memory end", m.build(), "ok");
    let mut m = good.clone();
    m.data.push(data_segment(65531, 6));
    add(
        "a data segment past the memory end",
        m.build(),
        "instantiate",
    );
    let mut m = good.clone();
    m.data.push(vec![0x01, 0x03, 1, 2, 3]);
    add("a passive data segment", m.build(), "ok");
    let mut m = good.clone();
    m.data.push(vec![0x00, 0x41, 0x00, 0x0b, 0x05, 1, 2]);
    add(
        "a data segment shorter than its length",
        m.build(),
        "compile",
    );
    let mut m = good.clone();
    m.tables.push(vec![0x70, 0x00, 0x02]);
    m.elements
        .push(vec![0x00, 0x41, 0x00, 0x0b, 0x02, 0x00, 0x01]);
    add("a table and an element segment", m.build(), "ok");
    let mut m = good.clone();
    m.tables.push(vec![0x70, 0x00, 0x02]);
    m.elements
        .push(vec![0x00, 0x41, 0x01, 0x0b, 0x02, 0x00, 0x01]);
    add(
        "an element segment past the table end",
        m.build(),
        "instantiate",
    );
    let mut m = good.clone();
    m.tables.push(vec![0x70, 0x00, 0x02]);
    m.elements.push(vec![0x00, 0x41, 0x00, 0x0b, 0x01, 0x0a]);
    add("an element naming a missing function", m.build(), "compile");
    let mut m = good.clone();
    m.elements.push(vec![0x03, 0x00, 0x01, 0x00]);
    add("a declarative element segment", m.build(), "ok");
    let mut m = good.clone();
    m.start = Some(10);
    add("a start index past the last function", m.build(), "compile");

    // Named differences: Node runs a start function and type-checks bodies; this port does neither.
    let mut m = good.clone();
    m.functions.push(1);
    m.bodies.push(vec![0x00, 0x0b]);
    m.start = Some(10);
    cases.push((
        "a start function (refused, not run)",
        m.build(),
        "instantiate",
        Some("ok"),
    ));
    let mut m = good.clone();
    m.bodies[0] = vec![0x00, 0x41, 0x00, 0x41, 0x00, 0x0b];
    cases.push((
        "a body of the wrong type (not type-checked)",
        m.build(),
        "ok",
        None,
    ));
    cases
}

fn sha_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A case directory laid out like the image's /srv: loader (oracle only), lock, wasm/sandbox-bridge.wasm.
fn bridge_dir(
    lock: Option<&[u8]>,
    module: Option<&[u8]>,
    core: Option<&Path>,
) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    if let Some(lock) = lock {
        std::fs::write(dir.path().join("sandbox-bridge.lock"), lock).unwrap();
    }
    if let Some(module) = module {
        std::fs::create_dir(dir.path().join("wasm")).unwrap();
        std::fs::write(dir.path().join("wasm/sandbox-bridge.wasm"), module).unwrap();
    }
    if let Some(core) = core {
        std::fs::copy(
            core.join("code-sandbox/sandbox-bridge-wasm.cjs"),
            dir.path().join("sandbox-bridge-wasm.cjs"),
        )
        .unwrap();
    }
    dir
}

/// The reason this port gives for a case directory ("ok" on success).
fn rust_reason(dir: &Path) -> String {
    let lock = dir.join("sandbox-bridge.lock");
    let module = dir.join("wasm/sandbox-bridge.wasm");
    let out = run_bin(
        &[
            "bridge-wasm",
            "--lock",
            lock.to_str().unwrap(),
            "--wasm",
            module.to_str().unwrap(),
        ],
        b"",
        &[],
    );
    if out.ok {
        return "ok".into();
    }
    let open = out.stderr.rfind('(').unwrap();
    let close = out.stderr.rfind(')').unwrap();
    assert!(
        out.stderr.contains("the sandbox bridge (rust) failed ("),
        "{}",
        out.stderr
    );
    out.stderr[open + 1..close].to_string()
}

const ENSURE: &str = r#"try { require(process.argv[1] + "/sandbox-bridge-wasm.cjs").ensure(); console.log("ok"); }
catch (e) { console.log(e && e.name === "SandboxBridgeError" ? e.reason : "other:" + e); }"#;

fn node_reason(dir: &Path) -> String {
    node(ENSURE, &[dir.to_str().unwrap()], b"").1
}

fn lock_for(module: &[u8]) -> Vec<u8> {
    format!(
        "# comment\nNOEVIA_RS_REF={}\nNOEVIA_RS_SHA256={}\nSANDBOX_BRIDGE_WASM_SHA256={}\n",
        "a".repeat(40),
        "b".repeat(64),
        sha_hex(module)
    )
    .into_bytes()
}

#[test]
fn bridge_module_cases_match_the_loader() {
    let core = oracle_core();
    let mut checked = 0;
    for (name, module, ours, theirs) in wasm_cases() {
        let dir = bridge_dir(
            Some(lock_for(&module).as_slice()),
            Some(module.as_slice()),
            core.as_deref(),
        );
        assert_eq!(rust_reason(dir.path()), ours, "{name}");
        if core.is_some() {
            let node = node_reason(dir.path());
            match theirs {
                Some(theirs) => assert_eq!(node, theirs, "oracle: {name}"),
                None => println!("named difference {name:?}: this port {ours}, Node {node}"),
            }
            checked += 1;
        }
    }
    if core.is_some() {
        assert!(checked >= 40, "{checked}");
    }
}

#[test]
fn lock_and_file_cases_match_the_loader() {
    let core = oracle_core();
    let built = abi_module().build();
    let module: &[u8] = &built;
    let pin = sha_hex(module);
    let other = "c".repeat(64);
    let lock_cases: Vec<(&str, Option<Vec<u8>>, Option<&[u8]>, &str)> = vec![
        (
            "the pinned module",
            Some(lock_for(module)),
            Some(module),
            "ok",
        ),
        ("no lock file", None, Some(module), "lock"),
        ("no module file", Some(lock_for(module)), None, "missing"),
        (
            "a different module",
            Some(lock_for(b"other")),
            Some(module),
            "checksum",
        ),
        ("an empty lock", Some(Vec::new()), Some(module), "lock"),
        (
            "no pin line",
            Some(b"NOEVIA_RS_REF=abc\n".to_vec()),
            Some(module),
            "lock",
        ),
        (
            "an uppercase pin",
            Some(format!("SANDBOX_BRIDGE_WASM_SHA256={}\n", pin.to_uppercase()).into_bytes()),
            Some(module),
            "lock",
        ),
        (
            "a short pin",
            Some(format!("SANDBOX_BRIDGE_WASM_SHA256={}\n", &pin[..63]).into_bytes()),
            Some(module),
            "lock",
        ),
        (
            "CRLF and trailing blanks",
            Some(format!("SANDBOX_BRIDGE_WASM_SHA256={pin} \t\r\n").into_bytes()),
            Some(module),
            "ok",
        ),
        (
            "no final newline",
            Some(format!("SANDBOX_BRIDGE_WASM_SHA256={pin}").into_bytes()),
            Some(module),
            "ok",
        ),
        (
            "a trailing no-break space (JS \\s)",
            Some(format!("SANDBOX_BRIDGE_WASM_SHA256={pin}\u{a0}\n").into_bytes()),
            Some(module),
            "ok",
        ),
        (
            "a trailing BOM character (JS \\s)",
            Some(format!("SANDBOX_BRIDGE_WASM_SHA256={pin}\u{feff}\n").into_bytes()),
            Some(module),
            "ok",
        ),
        (
            "a trailing NEL (not JS \\s)",
            Some(format!("SANDBOX_BRIDGE_WASM_SHA256={pin}\u{85}\n").into_bytes()),
            Some(module),
            "lock",
        ),
        (
            "a leading space",
            Some(format!(" SANDBOX_BRIDGE_WASM_SHA256={pin}\n").into_bytes()),
            Some(module),
            "lock",
        ),
        (
            "a BOM before the only line",
            Some(format!("\u{feff}SANDBOX_BRIDGE_WASM_SHA256={pin}\n").into_bytes()),
            Some(module),
            "lock",
        ),
        (
            "a space before =",
            Some(format!("SANDBOX_BRIDGE_WASM_SHA256 ={pin}\n").into_bytes()),
            Some(module),
            "lock",
        ),
        (
            "text after the value",
            Some(format!("SANDBOX_BRIDGE_WASM_SHA256={pin} # pinned\n").into_bytes()),
            Some(module),
            "lock",
        ),
        (
            "a later line wins (bad)",
            Some(
                format!("SANDBOX_BRIDGE_WASM_SHA256={pin}\nSANDBOX_BRIDGE_WASM_SHA256={other}\n")
                    .into_bytes(),
            ),
            Some(module),
            "checksum",
        ),
        (
            "a later line wins (good)",
            Some(
                format!("SANDBOX_BRIDGE_WASM_SHA256={other}\nSANDBOX_BRIDGE_WASM_SHA256={pin}\n")
                    .into_bytes(),
            ),
            Some(module),
            "ok",
        ),
        (
            "a later malformed line is skipped",
            Some(
                format!("SANDBOX_BRIDGE_WASM_SHA256={pin}\nSANDBOX_BRIDGE_WASM_SHA256=\n")
                    .into_bytes(),
            ),
            Some(module),
            "ok",
        ),
        (
            "invalid UTF-8 elsewhere",
            Some(
                [
                    b"X=\xff\xfe\n".to_vec(),
                    format!("SANDBOX_BRIDGE_WASM_SHA256={pin}\n").into_bytes(),
                ]
                .concat(),
            ),
            Some(module),
            "ok",
        ),
        (
            "a pin with an embedded = sign",
            Some(format!("SANDBOX_BRIDGE_WASM_SHA256=={pin}\n").into_bytes()),
            Some(module),
            "lock",
        ),
    ];
    for (name, lock, module, expected) in lock_cases {
        let dir = bridge_dir(lock.as_deref(), module, core.as_deref());
        assert_eq!(rust_reason(dir.path()), expected, "{name}");
        if core.is_some() {
            assert_eq!(node_reason(dir.path()), expected, "oracle: {name}");
        }
    }
}

#[test]
fn bridge_module_path_follows_the_loader() {
    let module = abi_module().build();
    let dir = bridge_dir(
        Some(lock_for(&module).as_slice()),
        Some(module.as_slice()),
        None,
    );
    let lock = dir.path().join("sandbox-bridge.lock");
    let lock = lock.to_str().unwrap();
    let module_path = dir.path().join("wasm/sandbox-bridge.wasm");
    let module_path = module_path.to_str().unwrap();
    // SANDBOX_BRIDGE_WASM names the module when --wasm is absent.
    assert!(
        run_bin(
            &["bridge-wasm", "--lock", lock],
            b"",
            &[("SANDBOX_BRIDGE_WASM", module_path)]
        )
        .ok
    );
    // --wasm beats the variable.
    assert!(
        run_bin(
            &["bridge-wasm", "--lock", lock, "--wasm", module_path],
            b"",
            &[("SANDBOX_BRIDGE_WASM", "/nonexistent")]
        )
        .ok
    );
    let missing = run_bin(
        &["bridge-wasm", "--lock", lock],
        b"",
        &[("SANDBOX_BRIDGE_WASM", "/nonexistent/x.wasm")],
    );
    assert!(missing.stderr.contains("(missing)"), "{}", missing.stderr);
    // Empty means the image default, which does not exist here.
    if !Path::new("/srv/wasm/sandbox-bridge.wasm").exists() {
        let default = run_bin(
            &["bridge-wasm", "--lock", lock],
            b"",
            &[("SANDBOX_BRIDGE_WASM", "")],
        );
        assert!(default.stderr.contains("(missing)"), "{}", default.stderr);
    }
    for bad in [
        &["bridge-wasm", "--lock"][..],
        &["bridge-wasm", "--other", "x"],
        &["bridge-wasm", "x"],
    ] {
        let out = run_bin(bad, b"", &[]);
        assert!(out.stderr.contains("usage:"), "{bad:?}: {}", out.stderr);
    }
}

// ---------------------------------------------------------------------------------------------------------
// The capabilities check.

/// The `node -e` script of the capabilities line in core's Dockerfile, verbatim.
fn dockerfile_script(core: &Path) -> String {
    let text = std::fs::read_to_string(core.join("code-sandbox/Dockerfile")).unwrap();
    let line = text
        .lines()
        .find(|line| line.contains("--capabilities | node -e '"))
        .expect("the recipe's capabilities check");
    let start = line.find("node -e '").unwrap() + "node -e '".len();
    let end = line.rfind('\'').unwrap();
    assert!(end > start, "{line}");
    line[start..end].to_string()
}

const SHIPPED: &str = r#"{"probe":"source-capability","nativeVerifier":true,"oneShot":true,"readiness":"requires-isolated-namespace-init","requestMaxBytes":65536,"capabilities":["noevia-code-verify/1","other/2"],"extra":{"a":[1,2]}}"#;

fn capability_cases() -> Vec<(String, bool)> {
    let swap = |from: &str, to: &str| SHIPPED.replacen(from, to, 1);
    let mut cases: Vec<(String, bool)> = vec![
        (SHIPPED.to_string(), true),
        (format!("  {SHIPPED}\n\n"), true),
        (swap("65536", "65536.0"), true),
        (swap("65536", "6553.6e1"), true),
        (swap("65536", "65536.00000000000001"), true),
        (swap("65536", "65535"), false),
        (swap("65536", "\"65536\""), false),
        (
            swap("\"source-capability\"", "\"source\\u002Dcapability\""),
            true,
        ),
        (
            swap("\"source-capability\"", "\"Source-capability\""),
            false,
        ),
        (
            swap("\"nativeVerifier\":true", "\"nativeVerifier\":1"),
            false,
        ),
        (swap("\"oneShot\":true", "\"oneShot\":false"), false),
        (
            swap("\"oneShot\":true", "\"oneShot\":false,\"oneShot\":true"),
            true,
        ),
        (
            swap("\"oneShot\":true", "\"oneShot\":true,\"oneShot\":null"),
            false,
        ),
        (swap("requires-isolated-namespace-init", "ready"), false),
        (swap("[\"noevia-code-verify/1\",\"other/2\"]", "[]"), false),
        (
            swap("[\"noevia-code-verify/1\",\"other/2\"]", "null"),
            false,
        ),
        (
            swap("[\"noevia-code-verify/1\",\"other/2\"]", "{\"includes\":1}"),
            false,
        ),
        (swap("[\"noevia-code-verify/1\",\"other/2\"]", "7"), false),
        (
            swap(
                "[\"noevia-code-verify/1\",\"other/2\"]",
                "[\"noevia-code-verify/1 \"]",
            ),
            false,
        ),
        (
            swap("\"extra\":{\"a\":[1,2]}", "\"extra\":\"\\ud800\""),
            true,
        ),
        (
            swap("\"extra\":{\"a\":[1,2]}", "\"__proto__\":{\"probe\":1}"),
            true,
        ),
        (swap("\"extra\":{\"a\":[1,2]}", "\"x\":1e400"), true),
        (
            SHIPPED.replace("\"capabilities\"", "\"Capabilities\""),
            false,
        ),
        (format!("{SHIPPED}x"), false),
        (format!("\u{feff}{SHIPPED}"), false),
        (format!("[{SHIPPED}]"), false),
        (String::new(), false),
        ("null".into(), false),
        ("\"source-capability\"".into(), false),
        ("{".into(), false),
    ];
    let deep = format!("{}{}", "[".repeat(100), "]".repeat(100));
    cases.push((swap("{\"a\":[1,2]}", &deep), true));
    cases
}

#[test]
fn capabilities_cases_match_the_recipe() {
    let core = oracle_core();
    let script = core.as_deref().map(dockerfile_script);
    for (text, expected) in capability_cases() {
        assert_eq!(
            run_bin(&["capabilities"], text.as_bytes(), &[]).ok,
            expected,
            "{text}"
        );
        if let Some(script) = &script {
            assert_eq!(
                node(script, &[], text.as_bytes()).0,
                expected,
                "oracle: {text}"
            );
        }
    }
    // The fix (noevia#2846): a string is refused; the recipe's String.prototype.includes accepts it.
    let substring = SHIPPED.replace(
        "[\"noevia-code-verify/1\",\"other/2\"]",
        "\"x-noevia-code-verify/1-x\"",
    );
    let out = run_bin(&["capabilities"], substring.as_bytes(), &[]);
    assert!(
        !out.ok && out.stderr.contains("is not a list"),
        "{}",
        out.stderr
    );
    if let Some(script) = &script {
        assert!(
            node(script, &[], substring.as_bytes()).0,
            "the reference's substring match (noevia#2846)"
        );
    }
}

#[test]
fn capabilities_reads_a_file_and_refuses_bad_usage() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("caps.json");
    std::fs::write(&file, SHIPPED).unwrap();
    assert!(run_bin(&["capabilities", file.to_str().unwrap()], b"", &[]).ok);
    let missing = run_bin(&["capabilities", "/nonexistent/caps.json"], b"", &[]);
    assert!(
        missing.stderr.contains("could not be read"),
        "{}",
        missing.stderr
    );
    for bad in [&[][..], &["capabilities", "a", "b"], &["nope"]] {
        let out = run_bin(bad, b"", &[]);
        assert!(out.stderr.contains("usage:"), "{bad:?}: {}", out.stderr);
    }
}

// ---------------------------------------------------------------------------------------------------------
// The pinned archive stage.

const REF: &str = "0123456789abcdef0123456789abcdef01234567";

fn export(root: &str) -> Vec<u8> {
    gzip(
        &Tar::new()
            .pax(b'g', &[("comment", REF.as_bytes())])
            .dir(root)
            .dir(&format!("{root}/crates"))
            .dir(&format!("{root}/crates/a"))
            .file(&format!("{root}/Cargo.toml"), b"[workspace]\n", 0o664)
            .file(
                &format!("{root}/crates/a/lib.rs"),
                b"pub fn a() {}\n",
                0o664,
            )
            .dir(&format!("{root}/tools"))
            .file(
                &format!("{root}/tools/build.sh"),
                b"#!/bin/sh\necho hi\n",
                0o775,
            )
            .symlink(&format!("{root}/link"), "Cargo.toml")
            .end(),
        1_700_000_000,
    )
}

/// Relative path -> (kind, executable, content or link target) of a tree.
fn tree(root: &Path) -> std::collections::BTreeMap<String, (char, bool, Vec<u8>)> {
    let mut out = std::collections::BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_str()
                .unwrap()
                .to_string();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            if meta.file_type().is_symlink() {
                let target = std::fs::read_link(&path).unwrap();
                out.insert(
                    rel,
                    ('l', false, target.to_str().unwrap().as_bytes().to_vec()),
                );
            } else if meta.is_dir() {
                out.insert(rel, ('d', false, Vec::new()));
                stack.push(path);
            } else {
                let exec = meta.permissions().mode() & 0o111 != 0;
                out.insert(rel, ('f', exec, std::fs::read(&path).unwrap()));
            }
        }
    }
    out
}

fn archive_run(archive: &[u8], reference: &str, sha: &str) -> (Outcome, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("rs.tgz");
    std::fs::write(&file, archive).unwrap();
    let dest = dir.path().join("out");
    let out = run_bin(
        &[
            "archive",
            file.to_str().unwrap(),
            reference,
            sha,
            dest.to_str().unwrap(),
        ],
        b"",
        &[],
    );
    (out, dir)
}

#[test]
fn archive_extracts_only_the_pinned_export() {
    let archive = export(&format!("noevia-rs-{REF}"));
    let pin = sha_hex(&archive);
    let (out, dir) = archive_run(&archive, REF, &pin);
    assert!(out.ok, "{}", out.stderr);
    let got = tree(&dir.path().join("out"));
    let names: Vec<&str> = got.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        [
            "Cargo.toml",
            "crates",
            "crates/a",
            "crates/a/lib.rs",
            "link",
            "tools",
            "tools/build.sh"
        ]
    );
    assert_eq!(
        got["tools/build.sh"],
        ('f', true, b"#!/bin/sh\necho hi\n".to_vec())
    );
    assert_eq!(got["link"], ('l', false, b"Cargo.toml".to_vec()));
    assert!(!got["crates/a/lib.rs"].1);

    let orphan = gzip(
        &Tar::new()
            .dir(&format!("noevia-rs-{REF}"))
            .file(&format!("noevia-rs-{REF}/tools/x"), b"x", 0o644)
            .end(),
        0,
    );
    let refusals: Vec<(&str, Vec<u8>, String, String, &str)> = vec![
        (
            "another pin",
            archive.clone(),
            REF.into(),
            "0".repeat(64),
            "checksum mismatch",
        ),
        (
            "an uppercase pin",
            archive.clone(),
            REF.into(),
            pin.to_uppercase(),
            "invalid source checksum",
        ),
        (
            "a short pin",
            archive.clone(),
            REF.into(),
            pin[..63].to_string(),
            "invalid source checksum",
        ),
        (
            "a short ref",
            archive.clone(),
            REF[..12].to_string(),
            pin.clone(),
            "invalid source ref",
        ),
        (
            "another root",
            export("noevia-rs-main"),
            REF.into(),
            sha_hex(&export("noevia-rs-main")),
            "",
        ),
        (
            "not gzip at all",
            b"plain".to_vec(),
            REF.into(),
            sha_hex(b"plain"),
            "",
        ),
        // Named difference: tar would create the missing parent; the export always has it.
        (
            "a file without its directory",
            orphan.clone(),
            REF.into(),
            sha_hex(&orphan),
            "missing or non-directory source parent",
        ),
    ];
    for (name, data, reference, sha, text) in refusals {
        let (out, dir) = archive_run(&data, &reference, &sha);
        assert!(!out.ok, "{name}");
        assert!(out.stderr.contains(text), "{name}: {}", out.stderr);
        assert!(!dir.path().join("out").exists(), "{name}: nothing written");
    }
    // A destination that exists is refused (the reference's `mkdir` would fail too).
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("rs.tgz");
    std::fs::write(&file, &archive).unwrap();
    std::fs::create_dir(dir.path().join("out")).unwrap();
    let out = run_bin(
        &[
            "archive",
            file.to_str().unwrap(),
            REF,
            &pin,
            dir.path().join("out").to_str().unwrap(),
        ],
        b"",
        &[],
    );
    assert!(!out.ok);
}

#[test]
fn archive_tree_matches_gnu_tar() {
    if Command::new("tar")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        != Ok(true)
    {
        println!("skipped: GNU tar is not installed");
        return;
    }
    let archive = export(&format!("noevia-rs-{REF}"));
    let (out, dir) = archive_run(&archive, REF, &sha_hex(&archive));
    assert!(out.ok, "{}", out.stderr);
    let reference = dir.path().join("tar");
    std::fs::create_dir(&reference).unwrap();
    let status = Command::new("tar")
        .args([
            "-xzf",
            dir.path().join("rs.tgz").to_str().unwrap(),
            "--strip-components=1",
            "-C",
        ])
        .arg(&reference)
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(tree(&dir.path().join("out")), tree(&reference));
}
