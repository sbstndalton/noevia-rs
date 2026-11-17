//! POST /api/workspace-ops (DAV DELETE / MOVE / COPY, docs/dav.md § Storage contract): the five
//! bounded, protected, one-transaction operations of workspace_ops.py (`stat`, `delete`, `move`,
//! `copy`, `preserve`) over a ready managed tenant. Reply bytes, refusal statuses and messages,
//! and every row the transaction writes (Trash capsules, directories, the index outbox, the
//! generation / due / snapshot_time bookkeeping) are workspace_ops.py's.
//!
//! The path, protection and version rules are the diary-workspace-rules crate's; this module only
//! reads and writes the managed database. The caller (server.rs `serve_write`) holds the tenant's
//! writer slot, refuses while the journal has unapplied rows, and drains the outbox afterwards,
//! as app.py's `api_workspace_ops` does. Served only with DIARY_RUST_WORKSPACE_OPS=on; unset,
//! the route stays with Python.

use crate::corpus::{self, Layout};
use crate::write::{self, now_epoch, py_float};
use diary_workspace_rules as rules;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::Path;

/// The env switch: only the value `on` serves the route here.
pub const SWITCH: &str = "DIARY_RUST_WORKSPACE_OPS";
pub const PENDING_JOURNAL: &str = "Finish pending Diary writes before changing files.";

const NOT_FOUND: &str = "File or folder not found";
const PROTECTED: &str = "Diary capture files, month files, the index and AI Memory are protected";

/// Why an operation did not produce a body.
#[derive(Debug, PartialEq, Eq)]
pub enum Fail {
    /// workspace_ops.py `OpError` (FastAPI's `{"detail": message}`).
    Op(u16, String),
    /// An unsettled backup intent: app.py's 503 BUSY.
    Busy,
    /// An unhandled exception in Python: Starlette's plain 500.
    Internal,
}

fn op(status: u16, message: &str) -> Fail {
    Fail::Op(status, message.to_owned())
}

impl From<rusqlite::Error> for Fail {
    fn from(_: rusqlite::Error) -> Self {
        Fail::Internal
    }
}

impl From<write::Error> for Fail {
    fn from(e: write::Error) -> Self {
        if e.is_settlement_refusal() {
            Fail::Busy
        } else {
            Fail::Internal
        }
    }
}

impl From<rules::Error> for Fail {
    fn from(_: rules::Error) -> Self {
        Fail::Internal
    }
}

type Res<T> = Result<T, Fail>;

struct Row {
    data: Vec<u8>,
    version: String,
}

/// Files (with bytes when asked) and explicit directories at or under one path.
struct Tree {
    files: BTreeMap<String, Row>,
    dirs: Vec<String>,
}

impl Tree {
    fn kind(&self, full: &str) -> Option<Kind> {
        if self.files.contains_key(full) {
            Some(Kind::File)
        } else if !self.files.is_empty() || !self.dirs.is_empty() {
            Some(Kind::Dir)
        } else {
            None
        }
    }

    fn paths(&self) -> impl Iterator<Item = &String> {
        self.files.keys().chain(self.dirs.iter())
    }

    fn version(&self, kind: Kind, full: &str) -> String {
        match (kind, self.files.get(full)) {
            (Kind::File, Some(row)) => row.version.clone(),
            _ => {
                let files: Vec<rules::FileVersion> = self
                    .files
                    .iter()
                    .map(|(path, r)| rules::FileVersion {
                        path: path.clone(),
                        version: r.version.clone(),
                    })
                    .collect();
                rules::folder_version(&files, &self.dirs, full)
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    Dir,
}

fn tree(db: &Connection, full: &str, bodies: bool) -> Res<Tree> {
    let from = full.chars().count() as i64 + 1;
    let below = format!("{full}/");
    let mut files = BTreeMap::new();
    let mut stmt =
        db.prepare("SELECT path,data,version FROM files WHERE path=?1 OR substr(path,1,?2)=?3")?;
    let mut rows = stmt.query(params![full, from, below])?;
    while let Some(r) = rows.next()? {
        let data = match (bodies, r.get_ref(1)?) {
            (false, _) => Vec::new(),
            (true, rusqlite::types::ValueRef::Blob(b) | rusqlite::types::ValueRef::Text(b)) => {
                b.to_vec()
            }
            (true, _) => return Err(Fail::Internal),
        };
        files.insert(
            r.get::<_, String>(0)?,
            Row {
                data,
                version: r.get(2)?,
            },
        );
    }
    let mut stmt =
        db.prepare("SELECT path FROM directories WHERE path=?1 OR substr(path,1,?2)=?3")?;
    let dirs = stmt
        .query_map(params![full, from, below], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Tree { files, dirs })
}

/// A path as the body names it (`body.get('path')`) through `rel_path`.
fn rel(value: Option<&Value>) -> Res<String> {
    let Some(Value::String(path)) = value else {
        return Err(op(400, "Invalid path"));
    };
    if path.chars().count() > 500 || path.contains(['\\', '\0']) {
        return Err(op(400, "Invalid path"));
    }
    rules::rel_path(path, false).map_err(|_| {
        if path.trim_matches('/').is_empty() {
            op(403, "The workspace root cannot be changed")
        } else {
            op(403, "Choose a path inside the diary folder")
        }
    })
}

struct Protect {
    cfg: rules::ProtectionConfig,
}

impl Protect {
    fn new(layout: &Layout) -> Self {
        Protect {
            cfg: rules::ProtectionConfig {
                remote_root: String::new(),
                entries_prefix: layout.entries_prefix.clone(),
                monthly_prefix: layout.monthly_prefix.clone(),
                month_file_template: layout.month_file_template.clone(),
                index_file: layout.index_file.clone(),
                month_names: (1..=12).map(|m| corpus::month_name(m).to_owned()).collect(),
            },
        }
    }

    fn protected(&self, full: &str) -> Res<bool> {
        Ok(self.cfg.protected(full)?)
    }

    /// `protected(destination + p[len(source):])` for any tree path (and the destination itself).
    fn any_under(&self, destination: &str, source: &str, tree: &Tree) -> Res<bool> {
        for p in tree.paths() {
            let target = format!("{destination}{}", p.get(source.len()..).unwrap_or_default());
            if self.protected(&target)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn refuse(&self, tree: &Tree, full: &str) -> Res<()> {
        if self.protected(full)? {
            return Err(op(403, PROTECTED));
        }
        for p in tree.paths() {
            if self.protected(p)? {
                return Err(op(403, PROTECTED));
            }
        }
        Ok(())
    }
}

fn check_version(
    kind: Kind,
    tree: &Tree,
    full: &str,
    expected: Option<&Value>,
    label: &str,
) -> Res<()> {
    let expected = match expected {
        Some(Value::String(s)) if !s.is_empty() => s,
        _ => {
            return Err(Fail::Op(
                428,
                format!("Read the {label} ETag and send it with If-Match"),
            ))
        }
    };
    if &tree.version(kind, full) != expected {
        return Err(Fail::Op(412, format!("The {label} changed; read it again")));
    }
    Ok(())
}

fn bounded(tree: &Tree) -> Res<()> {
    let bytes: usize = tree.files.values().map(|r| r.data.len()).sum();
    rules::check_tree_bounds(tree.files.len(), tree.dirs.len(), bytes).map_err(|_| {
        op(
            507,
            "Folder operations are limited to 500 entries and 50 MiB",
        )
    })
}

fn parent_of(full: &str) -> &str {
    full.rsplit_once('/').map_or("", |(p, _)| p)
}

fn parent_exists(db: &Connection, full: &str) -> Res<bool> {
    let parent = parent_of(full);
    if parent.is_empty() {
        return Ok(true);
    }
    if db
        .query_row("SELECT 1 FROM files WHERE path=?", [parent], |_| Ok(()))
        .optional()?
        .is_some()
    {
        return Ok(false);
    }
    let from = parent.chars().count() as i64 + 1;
    let below = format!("{parent}/");
    Ok(db
        .query_row(
            "SELECT 1 FROM directories WHERE path=?1 UNION SELECT 1 FROM files WHERE substr(path,1,?2)=?3 \
             UNION SELECT 1 FROM directories WHERE substr(path,1,?2)=?3 LIMIT 1",
            params![parent, from, below],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Removing the last child must not make its folder vanish from listings.
fn keep_parent(db: &Connection, full: &str) -> Res<()> {
    let parent = parent_of(full);
    if parent.is_empty() {
        return Ok(());
    }
    let from = parent.chars().count() as i64 + 1;
    let below = format!("{parent}/");
    let any = db
        .query_row(
            "SELECT 1 FROM files WHERE substr(path,1,?1)=?2 UNION SELECT 1 FROM directories WHERE path=?3 \
             OR substr(path,1,?1)=?2 LIMIT 1",
            params![from, below, parent],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if !any {
        db.execute("INSERT OR IGNORE INTO directories VALUES (?)", [parent])?;
    }
    Ok(())
}

fn json_string(s: &str) -> Res<String> {
    serde_json::to_string(s).map_err(|_| Fail::Internal)
}

/// One Trash capsule (`json.dumps(record, sort_keys=True, ensure_ascii=False)`, the Python
/// separators) inserted as `.noevia-trash/<id>.json`; the new operation id.
fn capsule(
    db: &Connection,
    full: &str,
    row: &Row,
    now: f64,
    restore_as: Option<&str>,
    new_id: &mut dyn FnMut() -> Result<String, write::Error>,
) -> Res<String> {
    rules::trashable(&row.data).map_err(|_| {
        op(
            403,
            "Capture records or files over 512 KiB cannot be moved to Trash",
        )
    })?;
    let id = new_id()?;
    let encoded = format!(
        "{{\"data\": {}, \"format\": \"noevia-trash-v1\", \"id\": {}, \"path\": {}, \"state\": \"trashed\", \"trashedAt\": {}, \"version\": {}}}",
        json_string(&base64_standard(&row.data))?,
        json_string(&id)?,
        json_string(restore_as.unwrap_or(full))?,
        py_float(now).ok_or(Fail::Internal)?,
        json_string(&row.version)?,
    )
    .into_bytes();
    db.execute(
        "INSERT INTO files VALUES (?,?,?,?)",
        params![
            format!("{}{id}.json", rules::TRASH_PREFIX),
            encoded,
            rules::sha256(&encoded),
            now
        ],
    )?;
    Ok(id)
}

fn base64_standard(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(
                    A.get(((n >> (18 - 6 * i)) & 63) as usize)
                        .map_or('=', |c| char::from(*c)),
                );
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn commit(tx: &Connection, paths: &[String], now: f64) -> Res<()> {
    for path in paths {
        tx.execute(
            "INSERT OR IGNORE INTO workspace_index_outbox VALUES (?)",
            [path],
        )?;
    }
    write::bump(tx, now)?;
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Stat {
    path: String,
    is_dir: bool,
    version: String,
    entries: usize,
}

#[derive(Serialize)]
struct Deleted {
    deleted: String,
    trash: Vec<String>,
}

#[derive(Serialize)]
struct Preserved {
    path: String,
    trash: String,
}

#[derive(Serialize)]
struct Transferred {
    path: String,
    destination: String,
    replaced: bool,
}

fn body_of<T: Serialize>(value: &T) -> Res<Vec<u8>> {
    serde_json::to_vec(value).map_err(|_| Fail::Internal)
}

fn trimmed(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim_matches('/')
        .to_owned()
}

fn begin(conn: &mut Connection) -> Res<Transaction<'_>> {
    conn.execute_batch("PRAGMA synchronous=FULL")?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if diary_backup_run::pending_effect(&tx).map_err(|_| Fail::Internal)? {
        return Err(Fail::Busy);
    }
    Ok(tx)
}

fn stat(db_path: &Path, body: &Map<String, Value>) -> Res<Vec<u8>> {
    let full = rel(body.get("path"))?;
    let db = crate::managed::open_ro(db_path).map_err(|_| Fail::Internal)?;
    let t = tree(&db, &full, false)?;
    let kind = t.kind(&full).ok_or_else(|| op(404, NOT_FOUND))?;
    body_of(&Stat {
        path: trimmed(body.get("path")),
        is_dir: kind == Kind::Dir,
        version: t.version(kind, &full),
        entries: if kind == Kind::File {
            1
        } else {
            t.files.len() + t.dirs.len()
        },
    })
}

type NewId<'a> = &'a mut dyn FnMut() -> Result<String, write::Error>;

fn delete(
    db_path: &Path,
    prot: &Protect,
    body: &Map<String, Value>,
    now: f64,
    new_id: NewId<'_>,
) -> Res<Vec<u8>> {
    let full = rel(body.get("path"))?;
    let mut conn = write::open_rw(db_path)?;
    let tx = begin(&mut conn)?;
    let t = tree(&tx, &full, true)?;
    let kind = t.kind(&full).ok_or_else(|| op(404, NOT_FOUND))?;
    prot.refuse(&t, &full)?;
    check_version(kind, &t, &full, body.get("version"), "source")?;
    bounded(&t)?;
    if t.files.keys().any(|p| p.starts_with(rules::TRASH_PREFIX)) {
        return Err(op(403, "Trash records cannot be deleted"));
    }
    if t.files
        .keys()
        .any(|p| !p.to_ascii_lowercase().ends_with(".md"))
    {
        return Err(op(
            409,
            "The folder holds files this endpoint cannot show; remove it in the app",
        ));
    }
    let mut trashed = Vec::new();
    for (path, row) in &t.files {
        trashed.push(capsule(&tx, path, row, now, None, new_id)?);
    }
    let from = full.chars().count() as i64 + 1;
    let below = format!("{full}/");
    tx.execute(
        "DELETE FROM files WHERE path=?1 OR substr(path,1,?2)=?3",
        params![full, from, below],
    )?;
    tx.execute(
        "DELETE FROM directories WHERE path=?1 OR substr(path,1,?2)=?3",
        params![full, from, below],
    )?;
    keep_parent(&tx, &full)?;
    commit(&tx, &t.files.keys().cloned().collect::<Vec<_>>(), now)?;
    tx.commit()?;
    body_of(&Deleted {
        deleted: trimmed(body.get("path")),
        trash: trashed,
    })
}

fn preserve(
    db_path: &Path,
    prot: &Protect,
    body: &Map<String, Value>,
    now: f64,
    new_id: NewId<'_>,
) -> Res<Vec<u8>> {
    let relative = rel(body.get("path"))?;
    let mut conn = write::open_rw(db_path)?;
    let tx = begin(&mut conn)?;
    let t = tree(&tx, &relative, true)?;
    if t.kind(&relative) != Some(Kind::File) {
        return Err(op(404, "File not found"));
    }
    if prot.protected(&relative)? {
        return Err(op(
            428,
            "Diary capture files, month files, the index and AI Memory need If-Match to be replaced",
        ));
    }
    check_version(Kind::File, &t, &relative, body.get("version"), "source")?;
    let restore_as = rules::replaced_name(&relative, now)?;
    let row = t.files.get(&relative).ok_or(Fail::Internal)?;
    let operation = capsule(&tx, &relative, row, now, Some(&restore_as), new_id)?;
    commit(&tx, &[], now)?;
    tx.commit()?;
    body_of(&Preserved {
        path: relative,
        trash: operation,
    })
}

fn transfer(
    db_path: &Path,
    prot: &Protect,
    body: &Map<String, Value>,
    keep_source: bool,
    now: f64,
    new_id: NewId<'_>,
) -> Res<Vec<u8>> {
    let source = rel(body.get("path"))?;
    let destination = rel(body.get("destination"))?;
    if destination == source || destination.starts_with(&format!("{source}/")) {
        return Err(op(403, "A folder cannot be moved or copied into itself"));
    }
    let overwrite = body.get("overwrite") == Some(&Value::Bool(true));
    let mut conn = write::open_rw(db_path)?;
    let tx = begin(&mut conn)?;
    let t = tree(&tx, &source, true)?;
    let kind = t.kind(&source).ok_or_else(|| op(404, NOT_FOUND))?;
    if keep_source {
        if prot.protected(&destination)? || prot.any_under(&destination, &source, &t)? {
            return Err(op(403, PROTECTED));
        }
        if body.contains_key("version") {
            check_version(kind, &t, &source, body.get("version"), "source")?;
        }
    } else {
        prot.refuse(&t, &source)?;
        check_version(kind, &t, &source, body.get("version"), "source")?;
        if prot.protected(&destination)?
            || (kind == Kind::Dir && prot.any_under(&destination, &source, &t)?)
        {
            return Err(op(403, PROTECTED));
        }
    }
    bounded(&t)?;
    if kind == Kind::File && !destination.to_ascii_lowercase().ends_with(".md") {
        return Err(op(403, "Only Markdown file names are allowed"));
    }
    if !parent_exists(&tx, &destination)? {
        return Err(op(409, "Destination folder does not exist"));
    }
    let dest = tree(&tx, &destination, true)?;
    let dest_kind = dest.kind(&destination);
    let mut replaced = false;
    if let Some(dest_kind) = dest_kind {
        if !overwrite {
            return Err(op(
                412,
                "Destination exists; send Overwrite: T with its ETag to replace it",
            ));
        }
        if dest_kind != Kind::File || kind != Kind::File {
            return Err(op(
                409,
                "Replacing folders is not supported; delete the destination first",
            ));
        }
        check_version(
            dest_kind,
            &dest,
            &destination,
            body.get("destinationVersion"),
            "destination",
        )?;
        let row = dest.files.get(&destination).ok_or(Fail::Internal)?;
        capsule(&tx, &destination, row, now, None, new_id)?;
        tx.execute("DELETE FROM files WHERE path=?", [&destination])?;
        replaced = true;
    }
    let mut touched = Vec::new();
    for (path, row) in &t.files {
        let target = format!("{destination}{}", &path[source.len()..]);
        if keep_source {
            tx.execute(
                "INSERT INTO files VALUES (?,?,?,?)",
                params![target, row.data, rules::sha256(&row.data), now],
            )?;
        } else {
            tx.execute(
                "UPDATE files SET path=?, updated=? WHERE path=?",
                params![target, now, path],
            )?;
            touched.push(path.clone());
        }
        touched.push(target);
    }
    for path in &t.dirs {
        let target = format!("{destination}{}", &path[source.len()..]);
        if keep_source {
            tx.execute("INSERT OR IGNORE INTO directories VALUES (?)", [target])?;
        } else {
            tx.execute(
                "UPDATE directories SET path=? WHERE path=?",
                params![target, path],
            )?;
        }
    }
    if !keep_source {
        keep_parent(&tx, &source)?;
    }
    commit(&tx, &touched, now)?;
    tx.commit()?;
    body_of(&Transferred {
        path: trimmed(body.get("path")),
        destination: trimmed(body.get("destination")),
        replaced,
    })
}

/// Which operation a body names; None when Python would not answer it with a reply of its own
/// (an unhashable `op` is a TypeError there: its 500 stays Python's).
pub fn named(body: &Map<String, Value>) -> Option<&'static str> {
    match body.get("op") {
        Some(Value::Array(_) | Value::Object(_)) => None,
        Some(Value::String(s)) => Some(match s.as_str() {
            "stat" => "stat",
            "delete" => "delete",
            "move" => "move",
            "copy" => "copy",
            "preserve" => "preserve",
            _ => "",
        }),
        _ => Some(""),
    }
}

/// `operate(store, body)` for one request: the reply body bytes (200) or why not. `now` and
/// `new_id` are the clock and the id source (Python's `time.time()` and `uuid.uuid4()`).
pub fn operate(
    db_path: &Path,
    layout: &Layout,
    body: &Map<String, Value>,
    now: f64,
    new_id: NewId<'_>,
) -> Res<Vec<u8>> {
    let prot = Protect::new(layout);
    match named(body) {
        Some("stat") => stat(db_path, body),
        Some("delete") => delete(db_path, &prot, body, now, new_id),
        Some("move") => transfer(db_path, &prot, body, false, now, new_id),
        Some("copy") => transfer(db_path, &prot, body, true, now, new_id),
        Some("preserve") => preserve(db_path, &prot, body, now, new_id),
        _ => Err(op(400, "Choose stat, delete, move, copy or preserve")),
    }
}

/// The production entry: the real clock and random ids.
pub fn run(db_path: &Path, layout: &Layout, body: &Map<String, Value>) -> Res<Vec<u8>> {
    operate(db_path, layout, body, now_epoch(), &mut write::uuid4)
}
