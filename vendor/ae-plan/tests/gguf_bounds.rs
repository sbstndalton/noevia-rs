//! #3110: the GGUF header parser must bound entry counts, array/string lengths, header bytes, nesting and
//! tensor dimensions, and must refuse symlinked files. These files are Noevia's, not part of the vendored bundle.
use ae_plan::gguf::read_gguf;
use std::io::Write;
use std::path::{Path, PathBuf};

fn dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ae-plan-3110-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn s(b: &mut Vec<u8>, v: &str) {
    b.extend((v.len() as u64).to_le_bytes());
    b.extend(v.as_bytes());
}

/// header with `n_tensors`/`n_kv` as declared; the caller appends the body.
fn header(n_tensors: u64, n_kv: u64) -> Vec<u8> {
    let mut b = b"GGUF".to_vec();
    b.extend(3u32.to_le_bytes());
    b.extend(n_tensors.to_le_bytes());
    b.extend(n_kv.to_le_bytes());
    b
}

fn write(d: &Path, name: &str, bytes: &[u8]) -> String {
    let p = d.join(name);
    std::fs::File::create(&p).unwrap().write_all(bytes).unwrap();
    p.to_string_lossy().into_owned()
}

fn valid() -> Vec<u8> {
    let mut b = header(1, 1);
    s(&mut b, "general.architecture");
    b.extend(8u32.to_le_bytes());
    s(&mut b, "llama");
    s(&mut b, "w");
    b.extend(1u32.to_le_bytes());
    b.extend(64u64.to_le_bytes());
    b.extend(0u32.to_le_bytes());
    b.extend(0u64.to_le_bytes());
    b.resize(b.len() + 4096, 0);
    b
}

fn err(r: Result<ae_plan::gguf::Gguf, String>) -> String {
    r.expect_err("must be refused")
}

#[test]
fn valid_file_still_parses() {
    let d = dir("valid");
    let g = read_gguf(&write(&d, "m.gguf", &valid())).unwrap();
    assert_eq!(g.arch(), "llama");
    assert_eq!(g.tensors.len(), 1);
}

#[test]
fn too_many_metadata_entries() {
    let d = dir("nkv");
    let e = err(read_gguf(&write(&d, "m.gguf", &header(0, u64::MAX))));
    assert!(e.contains("too many"), "{e}");
}

#[test]
fn too_many_tensors() {
    let d = dir("nt");
    let e = err(read_gguf(&write(&d, "m.gguf", &header(u64::MAX, 0))));
    assert!(e.contains("too many"), "{e}");
}

#[test]
fn oversized_string_value() {
    let d = dir("str");
    let mut b = header(0, 1);
    s(&mut b, "general.name");
    b.extend(8u32.to_le_bytes());
    b.extend((5u64 << 20).to_le_bytes());
    b.resize(b.len() + (5 << 20), b'a');
    let e = err(read_gguf(&write(&d, "m.gguf", &b)));
    assert!(e.contains("string"), "{e}");
}

#[test]
fn scalar_array_length_overflow_is_an_error_not_a_panic() {
    let d = dir("arr");
    let mut b = header(0, 1);
    s(&mut b, "tokenizer.ggml.scores");
    b.extend(9u32.to_le_bytes());
    b.extend(10u32.to_le_bytes()); // u64 elements
    b.extend((u64::MAX / 4).to_le_bytes());
    let e = err(read_gguf(&write(&d, "m.gguf", &b)));
    assert!(e.contains("limit") || e.contains("too long"), "{e}");
}

#[test]
fn array_past_header_budget() {
    let d = dir("budget");
    let mut b = header(0, 1);
    s(&mut b, "tokenizer.ggml.scores");
    b.extend(9u32.to_le_bytes());
    b.extend(0u32.to_le_bytes()); // u8 elements, 1 TiB
    b.extend((1u64 << 40).to_le_bytes());
    let e = err(read_gguf(&write(&d, "m.gguf", &b)));
    assert!(e.contains("limit") || e.contains("too long"), "{e}");
}

#[test]
fn deeply_nested_arrays_do_not_overflow_the_stack() {
    let d = dir("deep");
    // key "x", value type ARR, then (elem type ARR, len 1) pairs: every element is itself an array
    let mut body = header(0, 1);
    s(&mut body, "x");
    body.extend(9u32.to_le_bytes());
    for _ in 0..200_000 {
        body.extend(9u32.to_le_bytes());
        body.extend(1u64.to_le_bytes());
    }
    let e = err(read_gguf(&write(&d, "m.gguf", &body)));
    assert!(e.contains("nest") || e.contains("limit"), "{e}");
}

#[test]
fn too_many_tensor_dimensions() {
    let d = dir("nd");
    let mut b = header(1, 0);
    s(&mut b, "w");
    b.extend(1_000_000u32.to_le_bytes());
    b.resize(b.len() + 8_000_000 + 64, 0);
    let e = err(read_gguf(&write(&d, "m.gguf", &b)));
    assert!(e.contains("dimension"), "{e}");
}

#[test]
fn zero_alignment_is_an_error_not_a_panic() {
    let d = dir("align0");
    let mut b = header(0, 1);
    s(&mut b, "general.alignment");
    b.extend(4u32.to_le_bytes());
    b.extend(0u32.to_le_bytes());
    let e = err(read_gguf(&write(&d, "m.gguf", &b)));
    assert!(e.contains("alignment"), "{e}");
}

#[test]
fn tensor_element_count_overflow_is_an_error_not_a_panic() {
    let d = dir("elems");
    let mut b = header(1, 0);
    s(&mut b, "w");
    b.extend(2u32.to_le_bytes());
    b.extend(u64::MAX.to_le_bytes());
    b.extend(u64::MAX.to_le_bytes());
    b.extend(0u32.to_le_bytes());
    b.extend(0u64.to_le_bytes());
    b.resize(b.len() + 64, 0);
    let e = err(read_gguf(&write(&d, "m.gguf", &b)));
    assert!(e.contains("overflow") || e.contains("size"), "{e}");
}

#[cfg(unix)]
#[test]
fn symlinked_file_is_refused() {
    let d = dir("link");
    let real = write(&d, "real.gguf", &valid());
    let link = d.join("link.gguf");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let e = err(read_gguf(&link.to_string_lossy()));
    assert!(e.contains("symlink"), "{e}");
}

#[cfg(unix)]
#[test]
fn symlinked_shard_is_refused() {
    let d = dir("shard");
    write(&d, "m-00001-of-00002.gguf", &valid());
    let real = write(&d, "other.gguf", &valid());
    std::os::unix::fs::symlink(&real, d.join("m-00002-of-00002.gguf")).unwrap();
    let e = err(read_gguf(
        &d.join("m-00001-of-00002.gguf").to_string_lossy(),
    ));
    assert!(e.contains("symlink"), "{e}");
}

#[test]
fn directory_is_not_a_gguf() {
    let d = dir("isdir");
    let e = err(read_gguf(&d.to_string_lossy()));
    assert!(e.contains("regular"), "{e}");
}

#[test]
fn zero_shard_count_is_an_error_not_a_panic() {
    let d = dir("shard0");
    let p = write(&d, "m-00001-of-00000.gguf", &valid());
    let e = err(read_gguf(&p));
    assert!(e.contains("shard"), "{e}");
}

#[test]
fn tensor_offset_past_the_data_is_not_a_panic() {
    let d = dir("offset");
    let mut b = header(1, 1);
    s(&mut b, "general.alignment");
    b.extend(4u32.to_le_bytes());
    b.extend((1u32 << 20).to_le_bytes());
    s(&mut b, "w");
    b.extend(1u32.to_le_bytes());
    b.extend(64u64.to_le_bytes());
    b.extend(0u32.to_le_bytes());
    b.extend(i64::MAX.to_le_bytes()); // data_start lies past the end of this small file
    let g = read_gguf(&write(&d, "m.gguf", &b)).unwrap();
    assert_eq!(g.tensors[0].nbytes, 256);
}

#[test]
fn tensor_size_near_the_limit_is_not_a_panic() {
    let d = dir("calc");
    let mut b = header(1, 0);
    s(&mut b, "w");
    b.extend(1u32.to_le_bytes());
    b.extend(((1u64 << 61) - 1).to_le_bytes()); // f32: 2^63 - 4 bytes, the largest size that fits an i64
    b.extend(0u32.to_le_bytes());
    b.extend(0u64.to_le_bytes());
    b.resize(b.len() + 4096, 0);
    let g = read_gguf(&write(&d, "m.gguf", &b)).unwrap();
    assert_eq!(g.tensors.len(), 1);
}
