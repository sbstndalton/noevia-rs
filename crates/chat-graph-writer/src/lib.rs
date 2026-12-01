//! Writes one user's chats, projects and daily journals into their outliner graph folder, in the
//! plain-markdown page/journal file format (file format only: no outliner code, server or sync
//! service), without ever overwriting what the user wrote there (noevia#3488, slice 1), and
//! reads linked pages, backlinks and today's journal back as bounded chat context (slice 2, see
//! [`reader`]).
//!
//! # Layout
//!
//! Under the per-user graph root the caller passes to [`GraphWriter::open`]:
//!
//! - `pages/<chat>.md`: page properties `title::`, `type:: chat`, `noevia-chat::` (a hash of the
//!   chat id, never the id), `project:: [[...]]`, `tags:: [[topic]], ...`, `created::`,
//!   `updated::`, then one block per message, keyed by the caller's stable message id
//!   ([`ChatMessage::id`]).
//! - `pages/<project>.md`: `title::`, `type:: project`, `noevia-project::`, `created::`,
//!   `updated::`, then a `- [[chat]]` block per chat.
//! - `journals/YYYY_MM_DD.md`: a `- [[chat]]` block per chat created that UTC day.
//!
//! # The user's blocks are never overwritten
//!
//! Every block Noevia writes carries the block property `noevia-owned:: <key>`. An update
//! replaces only those blocks (matched by key, in place) and keeps every other block, and its
//! order, byte for byte. Child blocks the user nests under a Noevia block are kept under its
//! replacement. A Noevia block that is no longer wanted is removed, unless the user nested blocks
//! under it: then it stays, without its mark, as theirs. Of the page properties, Noevia owns only
//! the keys above; every other preamble line is kept.
//!
//! **Edits inside a marked block are overwritten.** A block that still carries
//! `noevia-owned::` is Noevia's: on the next update its text is replaced with Noevia's text, and
//! anything the user changed in that text is lost. Only these survive inside a marked block:
//! its child blocks, its block properties other than the mark (the outliner's `id::` for block
//! references, `collapsed::`, ...) and non-empty column-0 text lines. To keep an edit, delete the
//! `noevia-owned::` line: the block is then the user's and is never touched again (Noevia writes
//! a fresh block for that message next to it).
//!
//! Message blocks are keyed by [`ChatMessage::id`], so deleting or regenerating a message never
//! moves the user's children to another message: a deleted message's block goes (or, with user
//! children, stays as the user's); a regenerated message (new id) gets a new block and the old
//! one is handled like a deleted one.
//!
//! # Concurrency
//!
//! Every write takes a per-graph advisory lock (`.noevia-graph.lock` in the root, `flock`), so
//! Noevia's writers (threads or processes) never interleave a read-merge-write. The wait is
//! bounded ([`DEFAULT_LOCK_WAIT`], [`GraphWriter::with_lock_wait`]): a write that cannot get the lock
//! in time fails with [`GraphError::LockTimeout`] and writes nothing. Other programs do
//! not take that lock: right before each rename the file on disk is compared with what was read,
//! and on a difference the file is re-read, re-merged and written again (up to
//! [`MAX_ATTEMPTS`] times, then [`GraphError::Conflict`]). New files are created exclusively.
//!
//! # Finding a page
//!
//! A page is Noevia's object's page when its `noevia-chat::` / `noevia-project::` property holds
//! the object's id hash; only the head of the file is read for that, so a page of any size is
//! recognised (one too large to update is refused, never duplicated). Names are compared
//! case-insensitively, as the outliner does (`Foo` and `foo` are one page). When the page is not
//! under any name the current title gives, it is looked up by that property (the previous title
//! first, then the other pages) and renamed. That scan is bounded: at most [`MAX_LOCATE_SCAN`]
//! pages, the first [`SCAN_HEAD_BYTES`] of each (4 MiB at most, once per first write of a chat
//! or project); a renamed page past the cap without a `previous_title` is not found and the
//! object gets a new page. A page Noevia is not permitted to read is treated as not Noevia's, and
//! the write goes on; any other read failure (the file was replaced under the read, a temporary
//! I/O error) fails the write ([`GraphError::Conflict`] or [`GraphError::Io`]) so the caller
//! starts it again, rather than risk a second page for the same id.
//!
//! # Safety and bounds
//!
//! - Tenant isolation: every path is `pages/<stem>.md` or `journals/<stem>.md` under the
//!   canonical root; `..`, separators, symlinks (root, folder or file) and hard-linked files
//!   are refused ([`GraphError::PathEscape`]).
//! - Names: see [`names`]; a name held by another page gets a stable hash suffix.
//! - Atomic writes: temp file in the same folder, fsync, rename, folder fsync. A failed write
//!   leaves the previous file intact and removes its temp file; temp files left by a crash are
//!   removed on [`GraphWriter::open`] once older than [`fs::STALE_TEMP_AGE`], and a temp name
//!   that is also a published page's second name (the cleanup after a hard link failed) at any
//!   age. A new file is published by hard link; when the temp name cannot be removed afterwards
//!   (retried), the new link is taken back, so a page is never left under two names (which every
//!   read refuses) and never written twice. An unchanged page
//!   is not rewritten; a rewritten one keeps its permission bits, line endings (CRLF) and
//!   byte-order mark. Files are opened without following symlinks (see [`fs`]).
//! - Size: a message is cut at [`MAX_MESSAGE_BYTES`]; Noevia's blocks on a page stop at
//!   [`MAX_PAGE_BYTES`] (the rest replaced by one marker block); an existing file over
//!   [`MAX_EXISTING_BYTES`] or not UTF-8 is left untouched ([`GraphError`]). User content is
//!   never cut.
//! - Errors carry kinds only, never titles, paths or message text.
//!
//! The writer is off unless [`SWITCH_ENV`] is `1`; the server's `chat_graph` module (slice 3)
//! wires it into the chat flow.

mod date;
mod doc;
pub mod fs;
#[cfg(test)]
mod locate_tests;
pub mod names;
pub mod reader;
mod text;

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

pub use date::journal_stem;
pub use doc::OWNED_PROP;
pub use fs::MAX_EXISTING_BYTES;
pub use reader::{
    ContextPage, GraphContext, GraphReader, ReadLimits, Relation, Target, DEFAULT_MAX_PAGES,
    DEFAULT_MAX_PAGE_BYTES, DEFAULT_MAX_TOTAL_BYTES,
};
pub use text::MAX_MESSAGE_BYTES;

/// The switch: the writer runs only when this is exactly `1`. Default off.
pub const SWITCH_ENV: &str = "NOEVIA_RUST_CHAT_GRAPH";

/// Budget for Noevia's own blocks and properties on one page.
pub const MAX_PAGE_BYTES: usize = 256 * 1024;
pub const MAX_TOPICS: usize = 16;
pub const MAX_TOPIC_CHARS: usize = 64;
/// Attempts at one file when another program keeps changing it.
pub const MAX_ATTEMPTS: usize = 3;
/// Bytes read from the head of a page to recognise its owner (the pages whose name the object's
/// title gives).
const HEAD_BYTES: usize = 16 * 1024;
/// When an object's page is not under any name its title gives, the writer looks for it by its
/// `noevia-chat::` / `noevia-project::` property among the other pages. That scan reads at most
/// this many pages (in file-name order, case-insensitive), the first [`SCAN_HEAD_BYTES`] of each:
/// at most `MAX_LOCATE_SCAN * SCAN_HEAD_BYTES` = 4 MiB, once per first write of a chat or project
/// (a page already known by name, or by `previous_title`, is found without the scan). A renamed
/// page that lies past the cap and has no `previous_title` is not found, and the renamed object
/// gets a new page; the property sits in the first lines Noevia writes, so a small head is enough.
pub const MAX_LOCATE_SCAN: usize = 1000;
/// Bytes read from the head of each page in that scan.
pub const SCAN_HEAD_BYTES: usize = 4 * 1024;
/// Room kept for the omission marker block.
const OMIT_RESERVE: usize = 128;
const OMITTED_KEY: &str = "omitted";

/// The strict `^1$` reading of the switch value.
pub fn switch_on(value: Option<&str>) -> bool {
    value == Some("1")
}

/// [`switch_on`] of the process environment.
pub fn enabled() -> bool {
    switch_on(std::env::var(SWITCH_ENV).ok().as_deref())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphError {
    /// The graph root is missing, not a directory, or a symlink.
    RootInvalid,
    /// A path would leave the graph root (bad name, `..`, symlink, hard link).
    PathEscape,
    NotADirectory,
    NotAFile,
    /// An existing file is over [`MAX_EXISTING_BYTES`]; it was left untouched.
    PageTooLarge,
    /// An existing file is not UTF-8; it was left untouched.
    NotUtf8,
    /// Every name for the page is held by other pages.
    NameTaken,
    /// The file kept changing under the writer (another program edited it between read and
    /// write); nothing was written.
    Conflict,
    /// The per-graph lock was still held after [`GraphWriter::lock_wait`]: nothing was written.
    LockTimeout,
    /// A message has an empty id: nothing was written (a position is never used as a key).
    EmptyMessageId,
    Io(std::io::ErrorKind),
}

impl std::fmt::Display for GraphError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GraphError::RootInvalid => f.write_str("graph root is not a usable directory"),
            GraphError::PathEscape => f.write_str("path would leave the graph root"),
            GraphError::NotADirectory => f.write_str("graph folder is not a directory"),
            GraphError::NotAFile => f.write_str("graph page is not a regular file"),
            GraphError::PageTooLarge => f.write_str("existing page is too large to update"),
            GraphError::NotUtf8 => f.write_str("existing page is not UTF-8"),
            GraphError::NameTaken => f.write_str("no free page name"),
            GraphError::Conflict => f.write_str("page changed during the write"),
            GraphError::LockTimeout => f.write_str("graph lock not free in time"),
            GraphError::EmptyMessageId => f.write_str("message without an id"),
            GraphError::Io(k) => write!(f, "graph write failed: {k}"),
        }
    }
}

impl std::error::Error for GraphError {}

#[derive(Debug, Clone)]
pub struct ChatMessage {
    /// The message's stable id (slice 3: the stored message id). It must not change when the
    /// message is edited or other messages are deleted, and must be unique within the chat (a
    /// repeated id gets a `-2`, `-3`, ... suffix in file order). A regenerated answer should get
    /// a new id. Never written to the page: only its hash is (see [`message_key`]). An empty id
    /// is refused ([`GraphError::EmptyMessageId`]): a position as key would re-attach the user's
    /// notes to the wrong message when earlier messages are deleted.
    pub id: String,
    pub role: String,
    pub text: String,
}

/// The block key of the message with this id: `m-<hash>`.
pub fn message_key(id: &str) -> String {
    format!("m-{}", names::hash_hex(id))
}

#[derive(Debug, Clone)]
pub struct ProjectRef {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct Chat {
    pub id: String,
    pub title: String,
    /// The title the page was last written under, when it changed: a hint only (the old page is
    /// also found without it, by its `noevia-chat::` property), and the page is renamed.
    pub previous_title: Option<String>,
    pub project: Option<ProjectRef>,
    /// Topic tags already chosen upstream (no inference here).
    pub topics: Vec<String>,
    pub created_ms: i64,
    pub updated_ms: i64,
    /// The whole transcript, in order (each message is the block [`message_key`] of its id).
    pub messages: Vec<ChatMessage>,
}

#[derive(Debug, Clone)]
pub struct ChatRef {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Clone)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub chats: Vec<ChatRef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Written {
    Created,
    Updated,
    Unchanged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatOutcome {
    pub page_name: String,
    pub page: Written,
    pub journal: Written,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Chat,
    Project,
}

impl Kind {
    fn id_prop(self) -> &'static str {
        match self {
            Kind::Chat => "noevia-chat",
            Kind::Project => "noevia-project",
        }
    }
    fn fallback(self) -> &'static str {
        match self {
            Kind::Chat => "Untitled chat",
            Kind::Project => "Untitled project",
        }
    }
}

/// One user's graph folder.
#[derive(Debug, Clone)]
pub struct GraphWriter {
    root: fs::Root,
    lock_wait: Duration,
}

/// The longest a write waits for the per-graph lock unless [`GraphWriter::with_lock_wait`] says
/// otherwise.
pub const DEFAULT_LOCK_WAIT: Duration = Duration::from_secs(5);

fn chat_key(id: &str) -> String {
    format!("c-{}", names::hash_hex(id))
}

fn prop_value(s: &str) -> String {
    names::clean(s)
}

/// Unique block keys for the messages, in order.
fn message_keys(messages: &[ChatMessage]) -> Vec<String> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    messages
        .iter()
        .map(|m| {
            let base = message_key(&m.id);
            let n = seen.entry(base.clone()).or_insert(0);
            *n += 1;
            if *n == 1 {
                base
            } else {
                format!("{base}-{n}")
            }
        })
        .collect()
}

/// Where an object's page is, or will be.
#[derive(Debug)]
struct Located {
    /// The page name under the current title.
    name: String,
    /// The file stem to write.
    stem: String,
    /// The stem of the object's existing page, when it must first be renamed to `stem`.
    rename_from: Option<String>,
}

impl GraphWriter {
    /// Open the graph rooted at `user_root` (the caller's per-user folder; it must exist), and
    /// remove temp files that crashed writes left behind.
    pub fn open(user_root: &Path) -> Result<GraphWriter, GraphError> {
        let root = fs::Root::open(user_root)?;
        root.clean_stale_temps();
        Ok(GraphWriter {
            root,
            lock_wait: DEFAULT_LOCK_WAIT,
        })
    }

    /// The same graph with another longest wait for the per-graph lock (a write that cannot get
    /// it in time fails with [`GraphError::LockTimeout`] and writes nothing).
    pub fn with_lock_wait(mut self, wait: Duration) -> GraphWriter {
        self.lock_wait = wait;
        self
    }

    /// The longest wait for the per-graph lock.
    pub fn lock_wait(&self) -> Duration {
        self.lock_wait
    }

    /// The canonical root every write stays under.
    pub fn root(&self) -> &Path {
        self.root.path()
    }

    /// The canonical absolute path of `rel` (`pages/<stem>.md` or `journals/<stem>.md`), or the
    /// reason it is refused.
    pub fn resolve(&self, rel: &str) -> Result<std::path::PathBuf, GraphError> {
        self.root.resolve(rel)
    }

    /// Whether `pages/<stem>.md` is the page of the object with id hash `hash`, judged by the
    /// first `head_bytes` of it (any file size). A file Noevia may not touch is not, and neither
    /// is one it is not permitted to read: the page then simply is not found there, and the
    /// write goes on. Any other read failure (a concurrent replace, [`GraphError::Conflict`], or
    /// another I/O error) is returned, never read as "not ours".
    fn is_ours(
        &self,
        kind: Kind,
        stem: &str,
        hash: &str,
        head_bytes: usize,
    ) -> Result<bool, GraphError> {
        let head = match self.root.read_head(&format!("pages/{stem}.md"), head_bytes) {
            Ok(Some(h)) => h,
            Ok(None)
            | Err(
                GraphError::PathEscape
                | GraphError::NotAFile
                | GraphError::Io(std::io::ErrorKind::PermissionDenied),
            ) => return Ok(false),
            // A conflict (the file was replaced under the read: an editor's atomic save) and any
            // other I/O error (a temporary EMFILE, a disk error) say nothing about whose page it
            // is: guessing "not ours" would write a second page with the same id. The write
            // fails and the caller starts it again.
            Err(e) => return Err(e),
        };
        if !head.contains(hash) {
            return Ok(false);
        }
        Ok(doc::page_prop(&doc::parse(&head), kind.id_prop()) == Some(hash))
    }

    /// The page of `id`: the first name `raw` gives that is free or already its page (names
    /// compared case-insensitively); when none is its page, its page elsewhere (looked up by
    /// the `hint` title first, then by scanning every page) is to be renamed.
    fn locate(
        &self,
        kind: Kind,
        id: &str,
        raw: &str,
        hint: Option<&str>,
    ) -> Result<Located, GraphError> {
        let hash = names::hash_hex(id);
        let listing = self.root.stems(fs::Folder::Pages)?;
        let mut checked: HashSet<String> = HashSet::new();
        let mut first_free: Option<(String, String)> = None;
        for (name, stem) in names::candidates(raw, kind.fallback(), &hash) {
            match listing.get(&stem.to_lowercase()) {
                None => {
                    if first_free.is_none() {
                        first_free = Some((name, stem));
                    }
                }
                Some(holders) => {
                    for h in holders {
                        if checked.insert(h.clone()) && self.is_ours(kind, h, &hash, HEAD_BYTES)? {
                            return Ok(Located {
                                name,
                                stem: h.clone(),
                                rename_from: None,
                            });
                        }
                    }
                }
            }
        }
        let (name, stem) = first_free.ok_or(GraphError::NameTaken)?;
        let hinted: Vec<&String> = hint
            .map(|prev| names::candidates(prev, kind.fallback(), &hash))
            .unwrap_or_default()
            .iter()
            .filter_map(|(_, s)| listing.get(&s.to_lowercase()))
            .flatten()
            .collect();
        // The hinted pages are read in full head size; the rest of the graph is scanned with the
        // small head and the cap ([`MAX_LOCATE_SCAN`]).
        for h in &hinted {
            if checked.insert((*h).clone()) && self.is_ours(kind, h, &hash, HEAD_BYTES)? {
                return Ok(Located {
                    name,
                    stem,
                    rename_from: Some((*h).clone()),
                });
            }
        }
        let mut scanned = 0usize;
        for h in listing.values().flatten() {
            if scanned >= MAX_LOCATE_SCAN {
                break;
            }
            if !checked.insert(h.clone()) {
                continue;
            }
            scanned += 1;
            if self.is_ours(kind, h, &hash, SCAN_HEAD_BYTES)? {
                return Ok(Located {
                    name,
                    stem,
                    rename_from: Some(h.clone()),
                });
            }
        }
        Ok(Located {
            name,
            stem,
            rename_from: None,
        })
    }

    /// Locate the page and move an existing page of the object to its current name.
    fn place(
        &self,
        kind: Kind,
        id: &str,
        raw: &str,
        hint: Option<&str>,
    ) -> Result<Located, GraphError> {
        let loc = self.locate(kind, id, raw, hint)?;
        if let Some(from) = &loc.rename_from {
            self.root.rename_new(
                &format!("pages/{from}.md"),
                &format!("pages/{}.md", loc.stem),
            )?;
        }
        Ok(loc)
    }

    /// The page name the chat's page has, or will get, under `title`.
    pub fn chat_page_name(&self, id: &str, title: &str) -> Result<String, GraphError> {
        Ok(self.locate(Kind::Chat, id, title, None)?.name)
    }

    /// The page name the project's page has, or will get, under `name`.
    pub fn project_page_name(&self, id: &str, name: &str) -> Result<String, GraphError> {
        Ok(self.locate(Kind::Project, id, name, None)?.name)
    }

    /// Write or update the chat's page, and list it in the journal of the day it was created.
    pub fn write_chat(&self, chat: &Chat) -> Result<ChatOutcome, GraphError> {
        if chat.messages.iter().any(|m| m.id.is_empty()) {
            return Err(GraphError::EmptyMessageId);
        }
        let _lock = self.root.lock(self.lock_wait)?;
        let Located { name, stem, .. } = self.place(
            Kind::Chat,
            &chat.id,
            &chat.title,
            chat.previous_title.as_deref(),
        )?;

        let project = match &chat.project {
            Some(p) => format!("[[{}]]", self.project_page_name(&p.id, &p.name)?),
            None => String::new(),
        };
        let mut topics: Vec<String> = Vec::new();
        for t in chat.topics.iter().take(MAX_TOPICS * 4) {
            if topics.len() >= MAX_TOPICS {
                break;
            }
            let t: String = names::clean(t).chars().take(MAX_TOPIC_CHARS).collect();
            let (n, _) = names::page_name(&t, "");
            if !n.is_empty() && !topics.iter().any(|x| x.to_lowercase() == n.to_lowercase()) {
                topics.push(n);
            }
        }
        let tags = topics
            .iter()
            .map(|t| format!("[[{t}]]"))
            .collect::<Vec<_>>()
            .join(", ");
        let props = [
            ("title", prop_value(&name)),
            ("type", "chat".to_string()),
            (Kind::Chat.id_prop(), names::hash_hex(&chat.id)),
            ("project", project),
            ("tags", tags),
            ("created", date::iso(chat.created_ms)),
            ("updated", date::iso(chat.updated_ms)),
        ];
        let items: Vec<(String, String)> = message_keys(&chat.messages)
            .into_iter()
            .zip(&chat.messages)
            .map(|(key, m)| {
                let block = text::message_block(&key, &m.role, &m.text);
                (key, block)
            })
            .collect();
        let page = self.update_page(&format!("pages/{stem}.md"), &props, &items)?;
        let journal = self.journal_locked(chat.created_ms, &chat.id, &name)?;
        Ok(ChatOutcome {
            page_name: name,
            page,
            journal,
        })
    }

    /// Write or update the project's page: its properties and one `[[chat]]` block per chat.
    pub fn write_project(&self, project: &Project) -> Result<Written, GraphError> {
        let _lock = self.root.lock(self.lock_wait)?;
        let Located { name, stem, .. } =
            self.place(Kind::Project, &project.id, &project.name, None)?;
        let props = [
            ("title", prop_value(&name)),
            ("type", "project".to_string()),
            (Kind::Project.id_prop(), names::hash_hex(&project.id)),
            ("created", date::iso(project.created_ms)),
            ("updated", date::iso(project.updated_ms)),
        ];
        let mut items = Vec::with_capacity(project.chats.len());
        for c in &project.chats {
            let key = chat_key(&c.id);
            let chat_name = self.chat_page_name(&c.id, &c.title)?;
            let block = text::link_block(&key, &chat_name);
            items.push((key, block));
        }
        self.update_page(&format!("pages/{stem}.md"), &props, &items)
    }

    /// List the chat in the journal of the UTC day of `day_ms` (idempotent: one block per chat,
    /// updated in place when its page name changes). `page_name` skips the name lookup.
    pub fn add_to_journal(
        &self,
        day_ms: i64,
        chat: &ChatRef,
        page_name: Option<&str>,
    ) -> Result<Written, GraphError> {
        let _lock = self.root.lock(self.lock_wait)?;
        let name = match page_name {
            Some(n) => n.to_string(),
            None => self.chat_page_name(&chat.id, &chat.title)?,
        };
        self.journal_locked(day_ms, &chat.id, &name)
    }

    /// [`GraphWriter::add_to_journal`] with the graph lock already held.
    fn journal_locked(
        &self,
        day_ms: i64,
        chat_id: &str,
        name: &str,
    ) -> Result<Written, GraphError> {
        let rel = format!("journals/{}.md", date::journal_stem(day_ms));
        let key = chat_key(chat_id);
        let block = text::link_block(&key, name);
        self.update(&rel, &|d| {
            let mut items: Vec<(String, String)> = doc::owned_items(&d)
                .into_iter()
                .filter(|(k, _)| k != OMITTED_KEY)
                .collect();
            match items.iter_mut().find(|(k, _)| *k == key) {
                Some(it) => it.1 = block.clone(),
                None => items.push((key.clone(), block.clone())),
            }
            (d, items)
        })
    }

    fn update_page(
        &self,
        rel: &str,
        props: &[(&str, String)],
        items: &[(String, String)],
    ) -> Result<Written, GraphError> {
        self.update(rel, &|mut d| {
            d.pre = doc::set_props(&d.pre, props);
            (d, items.to_vec())
        })
    }

    /// Read, merge (`build` gives the document and Noevia's items) and write the file when it
    /// changed; on a concurrent change by another program, start over (see [`MAX_ATTEMPTS`]).
    fn update(
        &self,
        rel: &str,
        build: &dyn Fn(doc::Doc) -> (doc::Doc, Vec<(String, String)>),
    ) -> Result<Written, GraphError> {
        for _ in 0..MAX_ATTEMPTS {
            let old = self.root.read(rel)?;
            let (d, items) = build(doc::parse(old.as_deref().unwrap_or("")));
            let new = bounded_merge(&d, items);
            if old.as_deref() == Some(new.as_str()) {
                return Ok(Written::Unchanged);
            }
            match self.root.replace(rel, old.as_deref(), new.as_bytes()) {
                Ok(()) if old.is_some() => return Ok(Written::Updated),
                Ok(()) => return Ok(Written::Created),
                Err(GraphError::Conflict) => continue,
                Err(e) => return Err(e),
            }
        }
        Err(GraphError::Conflict)
    }
}

/// Bound Noevia's blocks to the page budget, merge them into `d`, and render.
fn bounded_merge(d: &doc::Doc, items: Vec<(String, String)>) -> String {
    let used = doc::user_bytes(d);
    let budget = MAX_PAGE_BYTES.saturating_sub(used + OMIT_RESERVE);
    let mut kept: Vec<(String, String)> = Vec::new();
    let mut size = 0usize;
    let mut omitted = 0usize;
    for (k, block) in items {
        if omitted == 0 && size + block.len() <= budget {
            size += block.len();
            kept.push((k, block));
        } else {
            omitted += 1;
        }
    }
    if omitted > 0 {
        kept.push((
            OMITTED_KEY.to_string(),
            text::omitted_block(OMITTED_KEY, omitted),
        ));
    }
    doc::render(&doc::merge(d, &kept))
}
