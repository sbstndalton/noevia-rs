//! The sandbox selector's bridge preflight: noevia-core `code-sandbox/sandbox-bridge-wasm.cjs` `ensure()`,
//! which `native-supervisor-entrypoint.sh` runs through `node -e` before it starts the native supervisor.
//!
//! The reference, in order (the reason codes are its `SandboxBridgeError.reason` values):
//! 1. `lock`: read `sandbox-bridge.lock` (lines `KEY=VALUE`, JavaScript's `^([A-Z0-9_]+)=(\S+)\s*$`, a later
//!    line wins) and take `SANDBOX_BRIDGE_WASM_SHA256`, which must be 64 lowercase hex digits;
//! 2. `missing`: read the module (`SANDBOX_BRIDGE_WASM`, or `wasm/sandbox-bridge.wasm` beside the loader);
//! 3. `checksum`: its sha256 must equal the pin;
//! 4. `compile`: `new WebAssembly.Module(bytes)`;
//! 5. `abi`: the module imports nothing and exports every name in [`EXPORTS`];
//! 6. `instantiate`: `new WebAssembly.Instance(module, {})`.
//!
//! Steps 1-3 and 5 are exact. Steps 4 and 6 are a structural decode, not an engine: every section of the
//! binary format is decoded and bounded (section order and sizes, LEB128 encodings, UTF-8 names, type,
//! function, table, memory, global, export and element indices, duplicate export names, the code and
//! data counts, local counts, constant expressions, active segment bounds against the initial memory and
//! table). Named differences, both only ever refusing or trusting the pin:
//! - instruction sequences inside function bodies are framed (each body ends in `end`) but not type-checked.
//!   A module whose sha256 equals the pin is the reviewed build that core CI compiles with Node, so a body
//!   the engine would refuse cannot reach this step with a matching hash;
//! - a start function is refused (`instantiate`) instead of run, and proposals beyond those a Rust
//!   `wasm32-unknown-unknown` build emits (garbage-collected types, 64-bit memories) are refused (`compile`).

use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// The ABI the loader requires (sandbox-bridge-wasm.cjs `EXPORTS`).
pub const EXPORTS: [&str; 11] = [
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

/// The lock key holding the module's sha256.
pub const LOCK_KEY: &str = "SANDBOX_BRIDGE_WASM_SHA256";
/// The one message every failure carries (sandbox-bridge-wasm.cjs `FAILED`).
pub const FAILED: &str = "the sandbox bridge (rust) failed";

/// The reference's failure reasons, in the order it checks them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Lock,
    Missing,
    Checksum,
    Compile,
    Abi,
    Instantiate,
}

impl Reason {
    pub fn code(self) -> &'static str {
        match self {
            Reason::Lock => "lock",
            Reason::Missing => "missing",
            Reason::Checksum => "checksum",
            Reason::Compile => "compile",
            Reason::Abi => "abi",
            Reason::Instantiate => "instantiate",
        }
    }
}

impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{FAILED} ({})", self.code())
    }
}

/// JavaScript's `\s` (WhiteSpace and LineTerminator): unlike `char::is_whitespace` it has U+FEFF and
/// lacks U+0085.
fn js_space(ch: char) -> bool {
    matches!(
        ch,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// sandbox-bridge-wasm.cjs `readLock` over the file's text (read as UTF-8 with replacement characters).
pub fn read_lock(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in text.split('\n') {
        let Some((key, rest)) = line.split_once('=') else {
            continue;
        };
        if key.is_empty()
            || !key
                .bytes()
                .all(|b| matches!(b, b'A'..=b'Z' | b'0'..=b'9' | b'_'))
        {
            continue;
        }
        // `(\S+)\s*$`: a non-empty run without whitespace, then only whitespace to the end of the line.
        let value_end = rest.find(js_space).unwrap_or(rest.len());
        let (value, tail) = rest.split_at(value_end);
        if value.is_empty() || !tail.chars().all(js_space) {
            continue;
        }
        out.insert(key.to_string(), value.to_string());
    }
    out
}

fn is_pin(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The whole preflight over already-read inputs: `lock` is the lock file's bytes (an error = unreadable),
/// `module` the module file's bytes.
pub fn preflight(
    lock: std::io::Result<Vec<u8>>,
    module: std::io::Result<Vec<u8>>,
) -> Result<(), Reason> {
    let lock = lock.map_err(|_| Reason::Lock)?;
    let pins = read_lock(&String::from_utf8_lossy(&lock));
    let expected = pins
        .get(LOCK_KEY)
        .filter(|pin| is_pin(pin))
        .ok_or(Reason::Lock)?;
    let bytes = module.map_err(|_| Reason::Missing)?;
    if crate::hex(&Sha256::digest(&bytes)) != *expected {
        return Err(Reason::Checksum);
    }
    let decoded = decode(&bytes).map_err(|_| Reason::Compile)?;
    if decoded.imports != 0 || EXPORTS.iter().any(|name| !decoded.exports.contains(*name)) {
        return Err(Reason::Abi);
    }
    if !decoded.instantiable {
        return Err(Reason::Instantiate);
    }
    Ok(())
}

/// What the preflight needs from a decoded module.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Decoded {
    /// Number of imports of any kind.
    pub imports: usize,
    /// Export names.
    pub exports: BTreeSet<String>,
    /// False when instantiation with no imports would fail or need a start function run.
    pub instantiable: bool,
}

/// The module does not decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Malformed;

const PAGE: u64 = 65536;
const MAX_PAGES: u64 = 65536;
/// V8's per-function local limit (kV8MaxWasmFunctionLocals).
const MAX_LOCALS: u64 = 50_000;
/// V8's initial table size limit (kV8MaxWasmTableInitEntries).
const MAX_TABLE_INIT: u64 = 10_000_000;

struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Cursor { bytes, at: 0 }
    }

    fn done(&self) -> bool {
        self.at >= self.bytes.len()
    }

    fn left(&self) -> usize {
        self.bytes.len().saturating_sub(self.at)
    }

    fn byte(&mut self) -> Result<u8, Malformed> {
        let byte = *self.bytes.get(self.at).ok_or(Malformed)?;
        self.at += 1;
        Ok(byte)
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], Malformed> {
        let end = self.at.checked_add(len).ok_or(Malformed)?;
        let out = self.bytes.get(self.at..end).ok_or(Malformed)?;
        self.at = end;
        Ok(out)
    }

    /// Unsigned LEB128 of at most `bits` bits: at most ceil(bits/7) bytes, and the unused high bits of the
    /// last byte must be zero (as the engine requires).
    fn uleb(&mut self, bits: u32) -> Result<u64, Malformed> {
        let mut value: u64 = 0;
        let mut shift = 0u32;
        loop {
            let byte = self.byte()?;
            let low = u64::from(byte & 0x7f);
            if shift + 7 > bits {
                // Last permitted byte: no continuation, and no bits above `bits`.
                if byte & 0x80 != 0 || low >> (bits - shift) != 0 {
                    return Err(Malformed);
                }
            }
            value |= low << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
            shift += 7;
            if shift >= bits {
                return Err(Malformed);
            }
        }
    }

    fn u32(&mut self) -> Result<u32, Malformed> {
        u32::try_from(self.uleb(32)?).map_err(|_| Malformed)
    }

    /// Signed LEB128 of `bits` bits: the unused bits of the last byte must repeat the sign bit.
    fn sleb(&mut self, bits: u32) -> Result<i64, Malformed> {
        let mut value: i64 = 0;
        let mut shift = 0u32;
        loop {
            let byte = self.byte()?;
            let low = i64::from(byte & 0x7f);
            let last = byte & 0x80 == 0;
            if shift + 7 >= bits {
                if !last {
                    return Err(Malformed);
                }
                // Bits of this byte at and above position `bits - shift - 1` must all equal the sign.
                let used = bits - shift;
                let sign_and_rest = low >> (used - 1);
                let all = (1i64 << (8 - used)) - 1;
                if used < 7 && sign_and_rest != 0 && sign_and_rest != all {
                    return Err(Malformed);
                }
            }
            value |= low << shift;
            shift += 7;
            if last {
                if shift < 64 && byte & 0x40 != 0 {
                    value |= -1i64 << shift;
                }
                return Ok(value);
            }
        }
    }

    /// A vector length: each element takes at least `min_size` bytes, so a count beyond what is left is
    /// malformed before anything is allocated.
    fn count(&mut self, min_size: usize) -> Result<usize, Malformed> {
        let count = usize::try_from(self.u32()?).map_err(|_| Malformed)?;
        if count.saturating_mul(min_size.max(1)) > self.left() {
            return Err(Malformed);
        }
        Ok(count)
    }

    fn name(&mut self) -> Result<&'a str, Malformed> {
        let len = self.count(1)?;
        std::str::from_utf8(self.take(len)?).map_err(|_| Malformed)
    }
}

fn val_type(byte: u8) -> Result<(), Malformed> {
    match byte {
        // i32 i64 f32 f64 v128 funcref externref
        0x7f | 0x7e | 0x7d | 0x7c | 0x7b | 0x70 | 0x6f => Ok(()),
        _ => Err(Malformed),
    }
}

fn ref_type(byte: u8) -> Result<(), Malformed> {
    match byte {
        0x70 | 0x6f => Ok(()),
        _ => Err(Malformed),
    }
}

/// Limits: (min, max). `table` allows flags 0/1; memories also 3 (shared, needs a maximum).
fn limits(cursor: &mut Cursor, memory: bool) -> Result<(u64, Option<u64>), Malformed> {
    let flags = cursor.byte()?;
    let (min, max) = match flags {
        0 => (u64::from(cursor.u32()?), None),
        1 => (u64::from(cursor.u32()?), Some(u64::from(cursor.u32()?))),
        3 if memory => (u64::from(cursor.u32()?), Some(u64::from(cursor.u32()?))),
        _ => return Err(Malformed),
    };
    if memory && (min > MAX_PAGES || max.is_some_and(|max| max > MAX_PAGES)) {
        return Err(Malformed);
    }
    if !memory && min > MAX_TABLE_INIT {
        return Err(Malformed);
    }
    if max.is_some_and(|max| max < min) {
        return Err(Malformed);
    }
    Ok((min, max))
}

/// What a constant expression evaluates to when it is a single literal offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Const {
    I32(i64),
    Other,
}

/// A constant expression up to its `end`. Global and function indices are checked against `globals` and
/// `functions`; extended-constant arithmetic is accepted (its value is then unknown).
fn const_expr(cursor: &mut Cursor, globals: usize, functions: usize) -> Result<Const, Malformed> {
    let mut first: Option<Const> = None;
    let mut ops = 0usize;
    loop {
        let op = cursor.byte()?;
        let value = match op {
            0x0b => break,
            0x41 => Const::I32(cursor.sleb(32)?),
            0x42 => {
                cursor.sleb(64)?;
                Const::Other
            }
            0x43 => {
                cursor.take(4)?;
                Const::Other
            }
            0x44 => {
                cursor.take(8)?;
                Const::Other
            }
            0x23 => {
                if cursor.u32()? as usize >= globals {
                    return Err(Malformed);
                }
                Const::Other
            }
            0xd0 => {
                ref_type(cursor.byte()?)?;
                Const::Other
            }
            0xd2 => {
                if cursor.u32()? as usize >= functions {
                    return Err(Malformed);
                }
                Const::Other
            }
            // i32/i64 add, sub, mul (extended constant expressions).
            0x6a | 0x6b | 0x6c | 0x7c | 0x7d | 0x7e => Const::Other,
            _ => return Err(Malformed),
        };
        ops += 1;
        if first.is_none() {
            first = Some(value);
        }
    }
    match (ops, first) {
        (0, _) | (_, None) => Err(Malformed),
        (1, Some(value)) => Ok(value),
        _ => Ok(Const::Other),
    }
}

/// Section ids in their required order (custom sections, id 0, may appear anywhere).
fn rank(id: u8) -> Result<u8, Malformed> {
    Ok(match id {
        1 => 1,   // type
        2 => 2,   // import
        3 => 3,   // function
        4 => 4,   // table
        5 => 5,   // memory
        13 => 6,  // tag
        6 => 7,   // global
        7 => 8,   // export
        8 => 9,   // start
        9 => 10,  // element
        12 => 11, // data count
        10 => 12, // code
        11 => 13, // data
        _ => return Err(Malformed),
    })
}

/// Decode a module's structure (see the module documentation for what is and is not checked).
pub fn decode(bytes: &[u8]) -> Result<Decoded, Malformed> {
    let mut module = Cursor::new(bytes);
    if module.take(4)? != b"\0asm" || module.take(4)? != [1, 0, 0, 0] {
        return Err(Malformed);
    }
    let mut last_rank = 0u8;
    let mut types = 0usize;
    let mut imported = [0usize; 5]; // func, table, memory, global, tag
    let mut declared_functions: Option<usize> = None;
    let mut tables: Vec<u64> = Vec::new();
    let mut memories: Vec<u64> = Vec::new();
    let mut globals = 0usize;
    let mut tags = 0usize;
    let mut exports = BTreeSet::new();
    let mut has_start = false;
    let mut data_count: Option<usize> = None;
    let mut code_bodies: Option<usize> = None;
    let mut data_segments: Option<usize> = None;
    let mut instantiable = true;
    // Active segments whose bounds are checked once every section is known: (index, offset, length).
    let mut active_data: Vec<(usize, i64, u64)> = Vec::new();
    let mut active_elem: Vec<(usize, i64, u64)> = Vec::new();

    while !module.done() {
        let id = module.byte()?;
        let size = usize::try_from(module.u32()?).map_err(|_| Malformed)?;
        let mut s = Cursor::new(module.take(size)?);
        if id == 0 {
            s.name()?;
            continue;
        }
        let r = rank(id)?;
        if r <= last_rank {
            return Err(Malformed);
        }
        last_rank = r;
        let functions_so_far = imported[0] + declared_functions.unwrap_or(0);
        match id {
            1 => {
                types = s.count(3)?;
                for _ in 0..types {
                    if s.byte()? != 0x60 {
                        return Err(Malformed);
                    }
                    for _ in 0..2 {
                        let n = s.count(1)?;
                        for _ in 0..n {
                            val_type(s.byte()?)?;
                        }
                    }
                }
            }
            2 => {
                let n = s.count(4)?;
                for _ in 0..n {
                    s.name()?;
                    s.name()?;
                    let kind = s.byte()?;
                    match kind {
                        0 => {
                            if s.u32()? as usize >= types {
                                return Err(Malformed);
                            }
                        }
                        1 => {
                            ref_type(s.byte()?)?;
                            limits(&mut s, false)?;
                        }
                        2 => {
                            limits(&mut s, true)?;
                        }
                        3 => {
                            val_type(s.byte()?)?;
                            if s.byte()? > 1 {
                                return Err(Malformed);
                            }
                        }
                        4 => {
                            if s.byte()? != 0 || s.u32()? as usize >= types {
                                return Err(Malformed);
                            }
                        }
                        _ => return Err(Malformed),
                    }
                    if let Some(slot) = imported.get_mut(usize::from(kind)) {
                        *slot += 1;
                    }
                }
            }
            3 => {
                let n = s.count(1)?;
                for _ in 0..n {
                    if s.u32()? as usize >= types {
                        return Err(Malformed);
                    }
                }
                declared_functions = Some(n);
            }
            4 => {
                let n = s.count(2)?;
                for _ in 0..n {
                    ref_type(s.byte()?)?;
                    tables.push(limits(&mut s, false)?.0);
                }
            }
            5 => {
                let n = s.count(2)?;
                for _ in 0..n {
                    memories.push(limits(&mut s, true)?.0);
                }
            }
            13 => {
                let n = s.count(2)?;
                for _ in 0..n {
                    if s.byte()? != 0 || s.u32()? as usize >= types {
                        return Err(Malformed);
                    }
                }
                tags = n;
            }
            6 => {
                let n = s.count(3)?;
                for _ in 0..n {
                    val_type(s.byte()?)?;
                    if s.byte()? > 1 {
                        return Err(Malformed);
                    }
                    // A global initialiser may read imported globals and earlier ones.
                    const_expr(&mut s, imported[3] + globals, functions_so_far)?;
                    globals += 1;
                }
            }
            7 => {
                let n = s.count(3)?;
                for _ in 0..n {
                    let name = s.name()?;
                    let kind = s.byte()?;
                    let index = s.u32()? as usize;
                    let bound = match kind {
                        0 => functions_so_far,
                        1 => imported[1] + tables.len(),
                        2 => imported[2] + memories.len(),
                        3 => imported[3] + globals,
                        4 => imported[4] + tags,
                        _ => return Err(Malformed),
                    };
                    if index >= bound || !exports.insert(name.to_string()) {
                        return Err(Malformed);
                    }
                }
            }
            8 => {
                if s.u32()? as usize >= functions_so_far {
                    return Err(Malformed);
                }
                has_start = true;
            }
            9 => {
                let n = s.count(2)?;
                let all_globals = imported[3] + globals;
                for _ in 0..n {
                    let flags = s.u32()?;
                    let active = flags & 1 == 0;
                    let explicit_table = flags & 2 != 0;
                    let exprs = flags & 4 != 0;
                    if flags > 7 {
                        return Err(Malformed);
                    }
                    let table = if active && explicit_table {
                        s.u32()? as usize
                    } else {
                        0
                    };
                    let offset = if active {
                        Some(const_expr(&mut s, all_globals, functions_so_far)?)
                    } else {
                        None
                    };
                    if flags & 3 != 0 {
                        // elemkind (0x00 = funcref) or a reference type.
                        let kind = s.byte()?;
                        if exprs {
                            ref_type(kind)?;
                        } else if kind != 0 {
                            return Err(Malformed);
                        }
                    }
                    let items = s.count(1)?;
                    for _ in 0..items {
                        if exprs {
                            const_expr(&mut s, all_globals, functions_so_far)?;
                        } else if s.u32()? as usize >= functions_so_far {
                            return Err(Malformed);
                        }
                    }
                    if active {
                        if table >= imported[1] + tables.len() {
                            return Err(Malformed);
                        }
                        match offset {
                            Some(Const::I32(at)) => active_elem.push((table, at, items as u64)),
                            _ => instantiable = false,
                        }
                    }
                }
            }
            12 => data_count = Some(usize::try_from(s.u32()?).map_err(|_| Malformed)?),
            10 => {
                let n = s.count(1)?;
                for _ in 0..n {
                    let size = usize::try_from(s.u32()?).map_err(|_| Malformed)?;
                    let mut body = Cursor::new(s.take(size)?);
                    let groups = body.count(2)?;
                    let mut locals = 0u64;
                    for _ in 0..groups {
                        locals += u64::from(body.u32()?);
                        val_type(body.byte()?)?;
                        if locals > MAX_LOCALS {
                            return Err(Malformed);
                        }
                    }
                    // Named difference: the instructions are not decoded; the body must end in `end`.
                    if body.left() == 0 || body.bytes.last() != Some(&0x0b) {
                        return Err(Malformed);
                    }
                }
                code_bodies = Some(n);
            }
            11 => {
                let n = s.count(1)?;
                let all_globals = imported[3] + globals;
                for _ in 0..n {
                    let flags = s.u32()?;
                    let (memory, offset) = match flags {
                        0 => (0, Some(const_expr(&mut s, all_globals, functions_so_far)?)),
                        1 => (0, None),
                        2 => {
                            let memory = s.u32()? as usize;
                            (
                                memory,
                                Some(const_expr(&mut s, all_globals, functions_so_far)?),
                            )
                        }
                        _ => return Err(Malformed),
                    };
                    let len = s.count(1)?;
                    s.take(len)?;
                    if let Some(offset) = offset {
                        if memory >= imported[2] + memories.len() {
                            return Err(Malformed);
                        }
                        match offset {
                            Const::I32(at) => active_data.push((memory, at, len as u64)),
                            Const::Other => instantiable = false,
                        }
                    }
                }
                data_segments = Some(n);
            }
            _ => return Err(Malformed),
        }
        if !s.done() {
            return Err(Malformed);
        }
    }

    if declared_functions.unwrap_or(0) != code_bodies.unwrap_or(0) {
        return Err(Malformed);
    }
    if let Some(expected) = data_count {
        if data_segments.unwrap_or(0) != expected {
            return Err(Malformed);
        }
    }
    let imports: usize = imported.iter().sum();
    // Bounds of active segments against the initial sizes; an imported memory or table has no known size
    // here, which only matters for a module that imports (refused as `abi` before this is read).
    for (memory, at, len) in active_data {
        let pages = memory
            .checked_sub(imported[2])
            .and_then(|i| memories.get(i))
            .copied();
        let fits = pages.is_some_and(|pages| {
            // An i32.const offset is read as unsigned.
            let start = u64::from(at as u32);
            start.saturating_add(len) <= pages * PAGE
        });
        instantiable &= fits;
    }
    for (table, at, len) in active_elem {
        let size = table
            .checked_sub(imported[1])
            .and_then(|i| tables.get(i))
            .copied();
        let fits = size.is_some_and(|size| u64::from(at as u32).saturating_add(len) <= size);
        instantiable &= fits;
    }
    instantiable &= !has_start;
    Ok(Decoded {
        imports,
        exports,
        instantiable,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_lines_follow_the_javascript_pattern() {
        let pins = read_lock(
            "A=1\nB=2 \r\n C=3\nD =4\nE=5 x\nF=\nG=7\u{a0}\nH=8\u{85}\nA=9\nlower=1\n=0\nI==\n",
        );
        let pairs: Vec<(&str, &str)> = pins.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(
            pairs,
            [
                ("A", "9"),
                ("B", "2"),
                ("G", "7"),
                ("H", "8\u{85}"),
                ("I", "=")
            ]
        );
    }

    #[test]
    fn leb128_bounds() {
        let u = |bytes: &[u8]| Cursor::new(bytes).uleb(32);
        assert_eq!(u(&[0x00]), Ok(0));
        assert_eq!(u(&[0xe5, 0x8e, 0x26]), Ok(624_485));
        assert_eq!(u(&[0x80, 0x00]), Ok(0));
        assert_eq!(u(&[0xff, 0xff, 0xff, 0xff, 0x0f]), Ok(u64::from(u32::MAX)));
        assert_eq!(u(&[0xff, 0xff, 0xff, 0xff, 0x1f]), Err(Malformed));
        assert_eq!(u(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x00]), Err(Malformed));
        assert_eq!(u(&[0x80]), Err(Malformed));
        let s = |bytes: &[u8]| Cursor::new(bytes).sleb(32);
        assert_eq!(s(&[0x7f]), Ok(-1));
        assert_eq!(s(&[0x3f]), Ok(63));
        assert_eq!(s(&[0xc0, 0x00]), Ok(64));
        assert_eq!(s(&[0xfa, 0xff, 0x03]), Ok(65530));
        assert_eq!(s(&[0xff, 0xff, 0xff, 0xff, 0x07]), Ok(i64::from(i32::MAX)));
        assert_eq!(s(&[0x80, 0x80, 0x80, 0x80, 0x78]), Ok(i64::from(i32::MIN)));
        // The unused bits of the fifth byte must repeat the sign.
        assert_eq!(s(&[0xff, 0xff, 0xff, 0xff, 0x0f]), Err(Malformed));
        assert_eq!(s(&[0x80, 0x80, 0x80, 0x80, 0x70]), Err(Malformed));
        assert_eq!(s(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x00]), Err(Malformed));
        let s64 = |bytes: &[u8]| Cursor::new(bytes).sleb(64);
        assert_eq!(
            s64(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00]),
            Ok(i64::MAX)
        );
        assert_eq!(
            s64(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x7f]),
            Ok(i64::MIN)
        );
        assert_eq!(
            s64(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01]),
            Err(Malformed)
        );
    }

    #[test]
    fn preflight_order() {
        let module = b"\0asm\x01\0\0\0".to_vec();
        let pin = crate::hex(&Sha256::digest(&module));
        let lock = format!("{LOCK_KEY}={pin}\n").into_bytes();
        let gone = || Err(std::io::Error::from(std::io::ErrorKind::NotFound));
        assert_eq!(preflight(gone(), gone()), Err(Reason::Lock));
        assert_eq!(preflight(Ok(lock.clone()), gone()), Err(Reason::Missing));
        assert_eq!(
            preflight(Ok(lock.clone()), Ok(b"x".to_vec())),
            Err(Reason::Checksum)
        );
        // An empty module decodes and imports nothing, but exports none of the ABI.
        assert_eq!(preflight(Ok(lock), Ok(module)), Err(Reason::Abi));
        assert_eq!(
            Reason::Instantiate.to_string(),
            "the sandbox bridge (rust) failed (instantiate)"
        );
    }
}
