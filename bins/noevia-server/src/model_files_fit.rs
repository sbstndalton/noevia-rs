//! noevia#3551: does a model's projector (`mmproj`) file fit its text model?
//!
//! llama.cpp refuses to load a vision/audio model whose projector output size differs from the text
//! model's input embedding size ("mismatch between text model (n_embd = 2560) and mmproj (n_embd = 2048)").
//! The router forgets such a failure on a restart or preset reload and knows nothing before the first
//! try, so the installed list offered the model anyway. This module reads the two GGUF headers (never
//! tensor data) and answers [`Fit`]. It mirrors the engine's own rule (`tools/mtmd/mtmd.cpp`,
//! `mtmd_model::n_mmproj_embd`) only for the projector types we ship; anything else, a file the front
//! cannot see, or a header it cannot read is [`Fit::Unknown`], and Unknown never hides a model.
//!
//! The answer is cached: Ok and Mismatch until a file's size or mtime or the preset revision changes
//! (so a fixed models.ini or a replaced file brings the model back on its own); Unknown for 60 s only,
//! because a network mount may come back. The files live on a network mount, so one list request must
//! not re-read every header.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use gguf::{Raw, ReadLimits, Value};

use crate::model_sizing::{read_presets, Sizing};

/// The `loadProblem` an installed row carries when the projector cannot fit.
pub(crate) const PROJECTOR_MISMATCH: &str = "projector_mismatch";

const UNKNOWN_TTL: Duration = Duration::from_secs(60);

/// Header reads are bounded: a few MB at most for real files.
const LIMITS: ReadLimits = ReadLimits {
    header_bytes: 64 * 1024 * 1024,
    retained_string_bytes: 8 * 1024 * 1024,
    retained_values: 200_000,
    kv_count: 100_000,
    string_bytes: 200_000,
    key_bytes: 65_535,
};

/// Tensors whose shape the projector rule reads.
const WANTED: [&str; 2] = ["mm.1.bias", "mm.2.weight"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Fit {
    /// No projector, or the sizes agree.
    Ok,
    /// The text model takes `text` values per token and the projector produces `projector`.
    Mismatch { text: u64, projector: u64 },
    /// Could not tell (file not visible, unreadable header, a projector type we do not model).
    Unknown(&'static str),
}

impl Fit {
    pub(crate) fn is_mismatch(&self) -> bool {
        matches!(self, Fit::Mismatch { .. })
    }
}

fn int(raw: &Raw, key: &str) -> Option<u64> {
    match raw.get(key)? {
        Value::Int(n) => u64::try_from(*n).ok(),
        _ => None,
    }
}

fn string<'a>(raw: &'a Raw, key: &str) -> Option<&'a str> {
    match raw.get(key)? {
        Value::Str(s) => Some(s.as_str()),
        _ => None,
    }
}

fn read(path: &Path, wanted: &[&str]) -> Result<(Raw, Vec<gguf::TensorDims>), &'static str> {
    let file = std::fs::File::open(path).map_err(|_| "file could not be opened")?;
    let (raw, dims) = gguf::read_raw_with_tensor_dims(file, Some(LIMITS), wanted)
        .map_err(|_| "header could not be read")?;
    if raw.contains_key("_error") {
        return Err("header is cut short");
    }
    Ok((raw, dims))
}

/// The text side: `{arch}.embedding_length` times (1 + `{arch}.n_deepstack_layers`), llama.cpp's `n_embd_inp`.
fn text_embd(raw: &Raw) -> Result<u64, &'static str> {
    let arch = string(raw, "general.architecture").ok_or("text model has no architecture")?;
    let embd = int(raw, &format!("{arch}.embedding_length"))
        .ok_or("text model has no embedding length")?;
    let deep = int(raw, &format!("{arch}.n_deepstack_layers")).unwrap_or(0);
    embd.checked_mul(1 + deep)
        .ok_or("text embedding size overflows")
}

fn dim(dims: &[gguf::TensorDims], name: &str, at: usize) -> Option<u64> {
    dims.iter()
        .find(|(n, _)| n == name)
        .and_then(|(_, ne)| ne.get(at).copied())
}

/// Deepstack layers of a Qwen3-VL style projector: the explicit count, else the flagged layers.
fn deepstack(raw: &Raw) -> Result<u64, &'static str> {
    if let Some(n) = int(raw, "clip.vision.n_deepstack_layers") {
        return Ok(n);
    }
    match raw.get("clip.vision.is_deepstack_layers") {
        None => Ok(0),
        Some(Value::List(flags)) => Ok(flags
            .iter()
            .filter(|f| match f {
                Value::Bool(b) => *b,
                Value::Int(n) => *n != 0,
                _ => false,
            })
            .count() as u64),
        Some(_) => Err("deepstack layer flags are not fully readable"),
    }
}

/// What one projector type produces per token, as `n_mmproj_embd()` does for the types we ship.
fn projector_embd(
    kind: &str,
    raw: &Raw,
    dims: &[gguf::TensorDims],
) -> Result<Vec<u64>, &'static str> {
    match kind {
        "qwen3vl_merger" => {
            let bias = dim(dims, "mm.1.bias", 0).ok_or("projector has no mm.1.bias")?;
            let deep = deepstack(raw)?;
            Ok(vec![bias
                .checked_mul(1 + deep)
                .ok_or("projector size overflows")?])
        }
        "mlp" | "mlp_norm" | "pixtral" | "ldp" | "ldpv2" | "llama4" | "internvl" => {
            Ok(vec![
                dim(dims, "mm.2.weight", 1).ok_or("projector has no mm.2.weight")?
            ])
        }
        // gemma4v / gemma4a and any other type that states its projection size.
        _ => {
            let found: Vec<u64> = [
                "clip.projection_dim",
                "clip.vision.projection_dim",
                "clip.audio.projection_dim",
            ]
            .iter()
            .filter_map(|k| int(raw, k))
            .collect();
            if found.is_empty() {
                Err("projector type is not one we check")
            } else {
                Ok(found)
            }
        }
    }
}

/// The pure check on two GGUF files (headers only).
pub(crate) fn check_files(text: &Path, mmproj: &Path) -> Fit {
    let text_raw = match read(text, &[]) {
        Ok((raw, _)) => raw,
        Err(why) => return Fit::Unknown(why),
    };
    let (proj_raw, dims) = match read(mmproj, &WANTED) {
        Ok(found) => found,
        Err(why) => return Fit::Unknown(why),
    };
    let want = match text_embd(&text_raw) {
        Ok(n) => n,
        Err(why) => return Fit::Unknown(why),
    };
    let mut kinds: Vec<&str> = Vec::new();
    for key in [
        "clip.projector_type",
        "clip.vision.projector_type",
        "clip.audio.projector_type",
    ] {
        if let Some(k) = string(&proj_raw, key) {
            if !kinds.contains(&k) {
                kinds.push(k);
            }
        }
    }
    if kinds.is_empty() {
        return Fit::Unknown("projector has no type");
    }
    let mut unknown: Option<&'static str> = None;
    let mut wrong: Option<u64> = None;
    for kind in kinds {
        match projector_embd(kind, &proj_raw, &dims) {
            Ok(sizes) => {
                if let Some(bad) = sizes.into_iter().find(|n| *n != want) {
                    wrong.get_or_insert(bad);
                }
            }
            Err(why) => {
                unknown.get_or_insert(why);
            }
        }
    }
    match (wrong, unknown) {
        (Some(projector), _) => Fit::Mismatch {
            text: want,
            projector,
        },
        (None, Some(why)) => Fit::Unknown(why),
        (None, None) => Fit::Ok,
    }
}

fn stamp(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some(format!("{}|{}|{mtime}", path.display(), meta.len()))
}

struct Entry {
    key: String,
    fit: Fit,
    at: Instant,
}

fn cache() -> &'static Mutex<HashMap<String, Entry>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Entry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn flag_value<'a>(args: &'a [String], names: [&str; 2]) -> Option<&'a str> {
    let at = args.iter().position(|a| names.contains(&a.as_str()))?;
    args.get(at + 1)
        .map(String::as_str)
        .filter(|v| !v.is_empty())
}

/// The fit of one model's files. Blocking (stats and header reads): call from `spawn_blocking`.
/// `args` are the router's launch arguments for the row; the preset supplies what they lack.
pub(crate) fn fit_of(sizing: &Sizing, model: &str, args: &[String], fresh: bool) -> Fit {
    let (revision, preset_model, preset_mmproj) = match sizing.presets_path().map(read_presets) {
        Some(Ok(p)) => {
            let (m, mm) = p.files(model);
            (p.revision.clone(), m, mm)
        }
        _ => (String::new(), None, None),
    };
    let mmproj = flag_value(args, ["--mmproj", "-mm"])
        .map(str::to_owned)
        .or(preset_mmproj);
    let Some(mmproj) = mmproj else {
        return Fit::Ok;
    };
    let text = flag_value(args, ["--model", "-m"])
        .map(str::to_owned)
        .or(preset_model);
    let (Some((text_path, _)), Some((proj_path, _))) = (
        text.as_deref().and_then(|t| sizing.local_file_path(t)),
        sizing.local_file_path(&mmproj),
    ) else {
        return Fit::Unknown("a model file is not visible to the front");
    };
    let (Some(a), Some(b)) = (stamp(&text_path), stamp(&proj_path)) else {
        return Fit::Unknown("a model file could not be inspected");
    };
    let key = format!("{revision}|{a}|{b}");
    if !fresh {
        if let Ok(map) = cache().lock() {
            if let Some(e) = map.get(model) {
                let live = !matches!(e.fit, Fit::Unknown(_)) || e.at.elapsed() < UNKNOWN_TTL;
                if e.key == key && live {
                    return e.fit.clone();
                }
            }
        }
    }
    let fit = check_files(&text_path, &proj_path);
    if let Ok(mut map) = cache().lock() {
        map.insert(
            model.to_owned(),
            Entry {
                key,
                fit: fit.clone(),
                at: Instant::now(),
            },
        );
    }
    fit
}

/// [`fit_of`] for every `(model, args)` pair, on a blocking thread.
pub(crate) async fn fits(
    sizing: &std::sync::Arc<Sizing>,
    rows: Vec<(String, Vec<String>)>,
) -> HashMap<String, Fit> {
    let sizing = std::sync::Arc::clone(sizing);
    tokio::task::spawn_blocking(move || {
        rows.into_iter()
            .map(|(name, args)| {
                let fit = fit_of(&sizing, &name, &args, false);
                (name, fit)
            })
            .collect()
    })
    .await
    .unwrap_or_default()
}

/// The refusal text a turn or a manual load shows when [`preflight`] finds a mismatch.
pub(crate) const MISMATCH_TEXT: &str = "This model's projector file does not match it, so it cannot load. Pick another model; the current one stays loaded.";
/// The refusal code for the same.
pub(crate) const MISMATCH_CODE: &str = "model_files_mismatch";

/// noevia#3551 part 2: the fit of `model`'s files, asked BEFORE any gate lease is taken (a lease makes the
/// gate unload the resident model, and a load that then fails leaves nothing loaded). A model the router
/// already runs (loaded, sleeping, loading) is not checked: it plainly loaded once. Anything the front
/// cannot tell (no router answer, file not visible) is Unknown, which never refuses.
pub(crate) async fn preflight(
    sizing: &std::sync::Arc<Sizing>,
    router: &crate::model_maint::router::Router,
    model: &str,
) -> Fit {
    let args = match router.models(None).await {
        Ok(listing) if listing.ok => {
            let row = crate::model_maint::router::rows(&listing.body).and_then(|rows| {
                rows.iter()
                    .find(|m| m.get("id").and_then(serde_json::Value::as_str) == Some(model))
            });
            let status = row.and_then(|m| m.get("status"));
            let value = status
                .and_then(|s| s.get("value"))
                .and_then(serde_json::Value::as_str);
            if matches!(value, Some("loaded" | "sleeping" | "loading")) {
                return Fit::Ok;
            }
            status
                .and_then(|s| s.get("args"))
                .and_then(serde_json::Value::as_array)
                .map(|a| {
                    a.iter()
                        .map(|x| x.as_str().unwrap_or_default().to_owned())
                        .collect()
                })
                .unwrap_or_default()
        }
        _ => Vec::new(),
    };
    // The engine loads text-only under --no-mmproj: nothing to fit (review of #786, item 8).
    if args.iter().any(|a| a == "--no-mmproj") {
        return Fit::Ok;
    }
    fits(sizing, vec![(model.to_owned(), args)])
        .await
        .remove(model)
        .unwrap_or(Fit::Unknown("the files could not be checked"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    fn s(text: &str) -> Vec<u8> {
        let mut out = (text.len() as u64).to_le_bytes().to_vec();
        out.extend_from_slice(text.as_bytes());
        out
    }
    fn kv_str(key: &str, value: &str) -> Vec<u8> {
        let mut out = s(key);
        out.extend(8u32.to_le_bytes());
        out.extend(s(value));
        out
    }
    fn kv_u32(key: &str, value: u32) -> Vec<u8> {
        let mut out = s(key);
        out.extend(4u32.to_le_bytes());
        out.extend(value.to_le_bytes());
        out
    }
    fn info(name: &str, dims: &[u64]) -> Vec<u8> {
        let mut out = s(name);
        out.extend((dims.len() as u32).to_le_bytes());
        for d in dims {
            out.extend(d.to_le_bytes());
        }
        out.extend(0u32.to_le_bytes());
        out.extend(0u64.to_le_bytes());
        out
    }
    fn header(kvs: &[Vec<u8>], infos: &[Vec<u8>]) -> Vec<u8> {
        let mut out = b"GGUF".to_vec();
        out.extend(3u32.to_le_bytes());
        out.extend((infos.len() as u64).to_le_bytes());
        out.extend((kvs.len() as u64).to_le_bytes());
        kvs.iter().for_each(|kv| out.extend(kv));
        infos.iter().for_each(|i| out.extend(i));
        out
    }
    fn text(arch: &str, embd: u32, deep: Option<u32>) -> Vec<u8> {
        let mut kvs = vec![
            kv_str("general.architecture", arch),
            kv_u32(&format!("{arch}.embedding_length"), embd),
        ];
        if let Some(d) = deep {
            kvs.push(kv_u32(&format!("{arch}.n_deepstack_layers"), d));
        }
        header(&kvs, &[])
    }
    fn clip(kvs: &[Vec<u8>], infos: &[Vec<u8>]) -> Vec<u8> {
        let mut all = vec![kv_str("general.architecture", "clip")];
        all.extend(kvs.iter().cloned());
        header(&all, infos)
    }
    fn qwen_proj(ne0: u64, deep: Option<u32>) -> Vec<u8> {
        let mut kvs = vec![kv_str("clip.projector_type", "qwen3vl_merger")];
        if let Some(d) = deep {
            kvs.push(kv_u32("clip.vision.n_deepstack_layers", d));
        }
        clip(&kvs, &[info("mm.1.bias", &[ne0])])
    }
    fn fit(text_file: &[u8], proj_file: &[u8]) -> Fit {
        let d = tempfile::tempdir().unwrap();
        let (t, p) = (d.path().join("t.gguf"), d.path().join("p.gguf"));
        std::fs::write(&t, text_file).unwrap();
        std::fs::write(&p, proj_file).unwrap();
        check_files(&t, &p)
    }

    #[test]
    fn a_projector_of_the_wrong_size_is_a_mismatch() {
        assert_eq!(
            fit(&text("qwen35", 2560, None), &qwen_proj(2048, None)),
            Fit::Mismatch {
                text: 2560,
                projector: 2048
            }
        );
    }

    #[test]
    fn a_projector_of_the_right_size_fits() {
        assert_eq!(
            fit(&text("qwen35", 2560, None), &qwen_proj(2560, None)),
            Fit::Ok
        );
    }

    #[test]
    fn deepstack_layers_widen_both_sides_the_way_the_engine_counts() {
        // text n_embd_inp = 640 * (1 + 3); projector 640 * (1 + 3)
        assert_eq!(
            fit(&text("qwen3vl", 640, Some(3)), &qwen_proj(640, Some(3))),
            Fit::Ok
        );
        // 2560 = 640 * 4 on the text side, projector 2560 with no deepstack: mismatch of the real sizes
        assert_eq!(
            fit(&text("qwen3vl", 640, Some(3)), &qwen_proj(2560, Some(1))),
            Fit::Mismatch {
                text: 2560,
                projector: 5120
            }
        );
    }

    #[test]
    fn gemma4_vision_and_audio_must_both_match() {
        let both = |audio: u32| {
            clip(
                &[
                    kv_str("clip.vision.projector_type", "gemma4v"),
                    kv_str("clip.audio.projector_type", "gemma4a"),
                    kv_u32("clip.vision.projection_dim", 2560),
                    kv_u32("clip.audio.projection_dim", audio),
                ],
                &[],
            )
        };
        let t = text("gemma4", 2560, None);
        assert_eq!(fit(&t, &both(2560)), Fit::Ok);
        assert_eq!(
            fit(&t, &both(2048)),
            Fit::Mismatch {
                text: 2560,
                projector: 2048
            }
        );
    }

    #[test]
    fn the_mlp_family_reads_the_second_dimension_of_mm_2_weight() {
        let proj = clip(
            &[kv_str("clip.projector_type", "mlp")],
            &[info("mm.2.weight", &[4096, 2560])],
        );
        assert_eq!(fit(&text("llama", 2560, None), &proj), Fit::Ok);
        assert_eq!(
            fit(&text("llama", 4096, None), &proj),
            Fit::Mismatch {
                text: 4096,
                projector: 2560
            }
        );
    }

    #[test]
    fn a_projector_type_we_do_not_check_is_unknown_not_broken() {
        let proj = clip(&[kv_str("clip.projector_type", "some_new_type")], &[]);
        assert!(matches!(
            fit(&text("llama", 2560, None), &proj),
            Fit::Unknown(_)
        ));
    }

    #[test]
    fn garbage_and_truncated_headers_are_unknown_and_never_panic() {
        let t = text("qwen35", 2560, None);
        let good = qwen_proj(2048, None);
        for cut in 0..good.len() {
            let f = fit(&t, &good[..cut]);
            assert!(!f.is_mismatch(), "cut {cut}: {f:?}");
        }
        for at in 0..good.len() {
            let mut bad = good.clone();
            bad[at] ^= 0xff;
            let _ = fit(&t, &bad);
        }
        assert!(matches!(fit(&t, b"not a gguf at all"), Fit::Unknown(_)));
        assert!(matches!(fit(b"", &good), Fit::Unknown(_)));
    }

    #[test]
    fn an_unchanged_gguf_reads_the_same_with_and_without_names_wanted() {
        let buf = qwen_proj(2048, None);
        let plain = gguf::read_raw_bytes(&buf).unwrap();
        let (with, dims) =
            gguf::read_raw_with_tensor_dims(std::io::Cursor::new(&buf), None, &["mm.1.bias"])
                .unwrap();
        assert_eq!(plain.get("_tensor_params"), with.get("_tensor_params"));
        assert_eq!(dims, vec![("mm.1.bias".to_owned(), vec![2048])]);
    }
}
