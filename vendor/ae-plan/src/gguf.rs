//! Minimal GGUF metadata reader (header, key/values and tensor table; never reads weights). Port of ae/gguf.py.
use regex::Regex;
use serde_json::Value;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

const MAGIC: &[u8; 4] = b"GGUF";
const U8: u32 = 0;
const I8: u32 = 1;
const U16: u32 = 2;
const I16: u32 = 3;
const U32: u32 = 4;
const I32: u32 = 5;
const F32: u32 = 6;
const BOOL: u32 = 7;
const STR: u32 = 8;
const ARR: u32 = 9;
const U64: u32 = 10;
const I64: u32 = 11;
const F64: u32 = 12;

// Noevia hardening (#3110, local patch to the vendored bundle; see VENDOR.md). Real models sit far below every limit
// (a 262k-token vocabulary header is a few MB); a hostile header must not be able to make the planner allocate,
// loop or recurse without bound.
const MAX_HEADER_BYTES: u64 = 256 << 20;
const MAX_KV: u64 = 1 << 16;
const MAX_TENSORS: u64 = 1 << 20;
const MAX_ARRAY_LEN: u64 = 1 << 26;
const MAX_ARRAY_DEPTH: u32 = 4;
const MAX_STRING_LEN: u64 = 1 << 22;
const MAX_DIMS: u32 = 8;
const MAX_ALIGNMENT: i64 = 1 << 20;
const MAX_SHARDS: usize = 4096;

/// ggml type -> (name, block elements, bytes per block)
pub fn ggml_type(t: u32) -> Option<(&'static str, u64, u64)> {
    Some(match t {
        0 => ("F32", 1, 4), 1 => ("F16", 1, 2), 2 => ("Q4_0", 32, 18), 3 => ("Q4_1", 32, 20),
        6 => ("Q5_0", 32, 22), 7 => ("Q5_1", 32, 24), 8 => ("Q8_0", 32, 34), 9 => ("Q8_1", 32, 36),
        10 => ("Q2_K", 256, 84), 11 => ("Q3_K", 256, 110), 12 => ("Q4_K", 256, 144),
        13 => ("Q5_K", 256, 176), 14 => ("Q6_K", 256, 210), 15 => ("Q8_K", 256, 292),
        16 => ("IQ2_XXS", 256, 66), 17 => ("IQ2_XS", 256, 74), 18 => ("IQ3_XXS", 256, 98),
        19 => ("IQ1_S", 256, 50), 20 => ("IQ4_NL", 32, 18), 21 => ("IQ3_S", 256, 110),
        22 => ("IQ2_S", 256, 82), 23 => ("IQ4_XS", 256, 136), 24 => ("I8", 1, 1), 25 => ("I16", 1, 2),
        26 => ("I32", 1, 4), 27 => ("I64", 1, 8), 28 => ("F64", 1, 8), 29 => ("IQ1_M", 256, 56),
        30 => ("BF16", 1, 2), 34 => ("TQ1_0", 256, 54), 35 => ("TQ2_0", 256, 66), 39 => ("MXFP4", 32, 17),
        41 => ("Q1_0", 128, 18), 42 => ("Q2_0", 64, 18), 43 => ("F8_E4M3", 1, 1),
        _ => return None,
    })
}

#[derive(Clone, Debug)]
pub struct Tensor {
    pub name: String,
    pub shape: Vec<u64>,
    pub ggml_type: u32,
    pub offset: i64,
    pub nbytes: i64,
    pub shard: usize,
    pub data_start: i64,
}

impl Tensor {
    pub fn n_elements(&self) -> u64 {
        self.shape.iter().product()
    }
    pub fn type_name(&self) -> String {
        ggml_type(self.ggml_type).map(|t| t.0.to_string()).unwrap_or_else(|| format!("T{}", self.ggml_type))
    }
}

#[derive(Clone, Debug)]
pub struct Gguf {
    pub paths: Vec<String>,
    pub version: u32,
    pub kv: HashMap<String, Value>,
    pub tensors: Vec<Tensor>,
}

impl Gguf {
    pub fn file_bytes(&self) -> u64 {
        self.paths.iter().map(|p| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)).sum()
    }
    pub fn arch(&self) -> String {
        self.kv.get("general.architecture").map(crate::pyutil::py_str).unwrap_or_else(|| "unknown".into())
    }
    /// Arch-relative lookup: get("block_count") reads "<arch>.block_count".
    pub fn get(&self, key: &str) -> Option<&Value> {
        if let Some(v) = self.kv.get(key) {
            return Some(v);
        }
        self.kv.get(&format!("{}.{}", self.arch(), key))
    }
}

struct Rd<'a> {
    f: &'a mut BufReader<File>,
    /// header bytes consumed so far (counted before anything is allocated or skipped)
    used: u64,
}

impl<'a> Rd<'a> {
    fn take(&mut self, n: u64) -> Result<(), String> {
        self.used = self.used.checked_add(n).filter(|u| *u <= MAX_HEADER_BYTES).ok_or("GGUF header exceeds the size limit")?;
        Ok(())
    }
    fn read(&mut self, n: usize) -> Result<Vec<u8>, String> {
        self.take(n as u64)?;
        let mut b = vec![0u8; n];
        self.f.read_exact(&mut b).map_err(|_| "truncated GGUF".to_string())?;
        Ok(b)
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.read(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.read(8)?.try_into().unwrap()))
    }
    fn string(&mut self) -> Result<String, String> {
        let n = self.u64()?;
        if n > MAX_STRING_LEN {
            return Err("GGUF string length exceeds the limit".into());
        }
        Ok(String::from_utf8_lossy(&self.read(n as usize)?).into_owned())
    }
    fn scalar_size(t: u32) -> Option<usize> {
        Some(match t {
            U8 | I8 | BOOL => 1,
            U16 | I16 => 2,
            U32 | I32 | F32 => 4,
            U64 | I64 | F64 => 8,
            _ => return None,
        })
    }
    fn scalar(&mut self, t: u32) -> Result<Value, String> {
        let sz = Self::scalar_size(t).ok_or_else(|| format!("unknown GGUF value type {}", t))?;
        let b = self.read(sz)?;
        Ok(match t {
            U8 => Value::from(b[0] as u64),
            I8 => Value::from(b[0] as i8 as i64),
            U16 => Value::from(u16::from_le_bytes(b[..2].try_into().unwrap()) as u64),
            I16 => Value::from(i16::from_le_bytes(b[..2].try_into().unwrap()) as i64),
            U32 => Value::from(u32::from_le_bytes(b[..4].try_into().unwrap()) as u64),
            I32 => Value::from(i32::from_le_bytes(b[..4].try_into().unwrap()) as i64),
            F32 => crate::pyutil::num(f32::from_le_bytes(b[..4].try_into().unwrap()) as f64),
            BOOL => Value::Bool(b[0] != 0),
            U64 => Value::from(u64::from_le_bytes(b[..8].try_into().unwrap())),
            I64 => Value::from(i64::from_le_bytes(b[..8].try_into().unwrap())),
            F64 => crate::pyutil::num(f64::from_le_bytes(b[..8].try_into().unwrap())),
            _ => unreachable!(),
        })
    }
    fn value(&mut self, t: u32, keep: bool, depth: u32) -> Result<Value, String> {
        if t == STR {
            return Ok(Value::String(self.string()?));
        }
        if t == ARR {
            if depth >= MAX_ARRAY_DEPTH {
                return Err("GGUF arrays nested too deeply".into());
            }
            let et = self.u32()?;
            let n = self.u64()?;
            if n > MAX_ARRAY_LEN {
                return Err("GGUF array too long (over the limit)".into());
            }
            if let Some(sz) = Self::scalar_size(et) {
                if !keep {
                    let bytes = n * sz as u64; // n <= MAX_ARRAY_LEN: cannot overflow
                    self.take(bytes)?;
                    self.f.seek(SeekFrom::Current(bytes as i64)).map_err(|e| e.to_string())?;
                    return Ok(Value::from(n));
                }
            }
            let mut items = Vec::new();
            for _ in 0..n {
                items.push(self.value(et, keep, depth + 1)?);
            }
            return Ok(if keep { Value::Array(items) } else { Value::from(n) });
        }
        self.scalar(t)
    }
}

fn keep_array(key: &str) -> bool {
    use std::sync::OnceLock;
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\.(head_count|head_count_kv|feed_forward_length|sliding_window_pattern|swa_layers|layer_types|n_expert_per_layer)$|^general\.tags$")
            .unwrap()
    })
    .is_match(key)
}

/// Open a GGUF shard only if it is a regular file and not a symlink (the link itself is refused, and the opened file
/// must be the one that was inspected, so a swap between the check and the open is caught too).
fn open_regular(path: &str) -> Result<File, String> {
    let lm = std::fs::symlink_metadata(path).map_err(|e| format!("{}: {}", path, e))?;
    if lm.file_type().is_symlink() {
        return Err(format!("{}: refusing a symlinked GGUF file", path));
    }
    if !lm.is_file() {
        return Err(format!("{}: not a regular file", path));
    }
    let file = File::open(path).map_err(|e| format!("{}: {}", path, e))?;
    let fm = file.metadata().map_err(|e| e.to_string())?;
    if !fm.is_file() {
        return Err(format!("{}: not a regular file", path));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if fm.dev() != lm.dev() || fm.ino() != lm.ino() {
            return Err(format!("{}: changed while opening (refusing a symlinked GGUF file)", path));
        }
    }
    Ok(file)
}

fn read_one(path: &str, shard: usize, want_kv: bool) -> Result<(u32, HashMap<String, Value>, Vec<Tensor>), String> {
    let file = open_regular(path)?;
    let fsize = i64::try_from(file.metadata().map_err(|e| e.to_string())?.len()).map_err(|_| "GGUF file too large".to_string())?;
    let mut br = BufReader::with_capacity(1 << 20, file);
    let mut r = Rd { f: &mut br, used: 0 };
    if r.read(4)? != MAGIC {
        return Err(format!("{}: not a GGUF file", path));
    }
    let version = r.u32()?;
    if version < 2 {
        return Err(format!("{}: GGUF v{} unsupported", path, version));
    }
    let n_tensors = r.u64()?;
    let n_kv = r.u64()?;
    if n_kv > MAX_KV {
        return Err(format!("{}: too many GGUF metadata entries", path));
    }
    if n_tensors > MAX_TENSORS {
        return Err(format!("{}: too many GGUF tensors", path));
    }
    let mut kv = HashMap::new();
    for _ in 0..n_kv {
        let key = r.string()?;
        let t = r.u32()?;
        let v = r.value(t, keep_array(&key), 0)?;
        if want_kv || key == "general.alignment" || key == "split.count" {
            kv.insert(key, v);
        }
    }
    let mut tensors = Vec::new();
    for _ in 0..n_tensors {
        let name = r.string()?;
        let nd = r.u32()?;
        if nd > MAX_DIMS {
            return Err(format!("{}: GGUF tensor has too many dimensions", path));
        }
        let mut shape = Vec::new();
        for _ in 0..nd {
            shape.push(r.u64()?);
        }
        shape.iter().try_fold(1u64, |a, d| a.checked_mul(*d)).ok_or_else(|| format!("{}: GGUF tensor size overflow", path))?;
        let gt = r.u32()?;
        let off = i64::try_from(r.u64()?).map_err(|_| format!("{}: GGUF tensor offset out of range", path))?;
        tensors.push(Tensor { name, shape, ggml_type: gt, offset: off, nbytes: 0, shard, data_start: 0 });
    }
    let align = kv.get("general.alignment").and_then(crate::pyutil::as_int).unwrap_or(32);
    if !(1..=MAX_ALIGNMENT).contains(&align) {
        return Err(format!("{}: implausible GGUF alignment {}", path, align));
    }
    let pos = br.stream_position().map_err(|e| e.to_string())? as i64;
    let data_start = (pos + align - 1) / align * align;
    for t in tensors.iter_mut() {
        t.data_start = data_start;
    }
    // sizes from offset deltas (exact incl. padding); the type table is the fallback
    let mut order: Vec<usize> = (0..tensors.len()).collect();
    order.sort_by_key(|&i| tensors[i].offset);
    for k in 0..order.len() {
        let end = if k + 1 < order.len() { tensors[order[k + 1]].offset } else { fsize - data_start };
        let t = &mut tensors[order[k]];
        t.nbytes = end.saturating_sub(t.offset).max(0);
        if let Some((_, blk, bytes)) = ggml_type(t.ggml_type) {
            if blk != 0 {
                let calc = (t.n_elements() / blk)
                    .checked_mul(bytes)
                    .and_then(|c| i64::try_from(c).ok())
                    .ok_or_else(|| format!("{}: GGUF tensor size overflow", path))?;
                if t.nbytes == 0 || t.nbytes > calc.saturating_add(4096) {
                    t.nbytes = calc;
                }
            }
        }
    }
    Ok((version, kv, tensors))
}

pub fn shard_paths(path: &str) -> Vec<String> {
    use std::sync::OnceLock;
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^(.*)-(\d{5})-of-(\d{5})\.gguf$").unwrap());
    let base = Path::new(path).file_name().and_then(|s| s.to_str()).unwrap_or("");
    let Some(m) = re.captures(base) else { return vec![path.to_string()] };
    let dir = Path::new(path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let n: usize = m[3].parse().unwrap();
    (1..=n)
        .map(|i| {
            let f = format!("{}-{:05}-of-{:05}.gguf", &m[1], i, n);
            if dir.is_empty() { f } else { format!("{}/{}", dir, f) }
        })
        .collect()
}

pub fn read_gguf(path: &str) -> Result<Gguf, String> {
    let paths = shard_paths(path);
    if paths.is_empty() {
        return Err(format!("{}: GGUF shard count is zero", path));
    }
    if paths.len() > MAX_SHARDS {
        return Err(format!("{}: too many GGUF shards", path));
    }
    let (version, kv, mut tensors) = read_one(&paths[0], 0, true)?;
    for (i, p) in paths.iter().enumerate().skip(1) {
        let (_, _, more) = read_one(p, i, false)?;
        tensors.extend(more);
        if tensors.len() as u64 > MAX_TENSORS {
            return Err(format!("{}: too many GGUF tensors", path));
        }
    }
    Ok(Gguf { paths, version, kv, tensors })
}

impl Gguf {
    /// JSON view for tests and tooling: paths, version, kv, tensor table.
    pub fn to_json(&self) -> Value {
        let mut keys: Vec<&String> = self.kv.keys().collect();
        keys.sort();
        let kv: serde_json::Map<String, Value> = keys.into_iter().map(|k| (k.clone(), self.kv[k].clone())).collect();
        let tensors: Vec<Value> = self
            .tensors
            .iter()
            .map(|t| serde_json::json!({"name": t.name, "shape": t.shape, "ggml_type": t.ggml_type, "offset": t.offset,
                "nbytes": t.nbytes, "shard": t.shard, "data_start": t.data_start, "type_name": t.type_name()}))
            .collect();
        serde_json::json!({"paths": self.paths, "version": self.version, "file_bytes": self.file_bytes(), "kv": kv, "tensors": tensors})
    }
}
