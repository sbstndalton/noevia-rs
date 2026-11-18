//! The read side of `embedding-config.cjs` as a plain in-process handle (port queue 08): what
//! `get()`, `active()`, `next()`, `previous()`, `version()` and `modelNames()` answer, over the
//! saved `embedding-config.json` or the environment's seed, with Node's `reread` mode (track R11):
//! the file is read again whenever its identity (inode, size, mtime) changes, before every read.
//!
//! Writes stay where they are today ([`crate::Config`] and the migration; no second writer). This
//! handle never writes the file: a change another writer makes arrives through the re-read. The
//! start-up address guard's in-memory refusals (`refuseSeeded` / `releaseSeeded`) are here because
//! they change what a read answers. `withLock` takes the same OS flock (`<stateFile>.lock`, the
//! `flock(1)` helper held until stdin closes) the publication path takes, for a native owner only
//! ([`OpenOptions::native_owner`]); [`EmbedConfigHandle::with_lock`] waits for it with the handle's
//! mutex released.
//!
//! Behind `NOEVIA_RUST_EMBED_CONFIG_STATE=rust` ([`EmbedConfigHandle::from_switch`]); unset, there is
//! no handle and nothing changes. Named differences from Node, the same as `config.rs` already
//! makes: the reason text of a file that is not JSON ("not valid JSON") or cannot be read (the I/O
//! error's kind) is not the engine's message.
//! Recorded in `bins/noevia-server/tests/fixtures/node-embedding-config-state.v1.json`.

use crate::config::{damaged_message, parsed_state, Seeded, Source, State};
use crate::target::{seed_from_env, Target};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// The switch that turns the native read handle on (`rust`); anything else, or unset, is today.
pub const SWITCH: &str = "NOEVIA_RUST_EMBED_CONFIG_STATE";

/// `get()`: the three targets, where they came from and how many times they changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub active: Target,
    pub next: Option<Target>,
    pub previous: Option<Target>,
    pub source: Source,
    pub version: u64,
}

/// `fileIdentity`: `absent`, null (cannot be examined) or `inode:size:mtime`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Ident {
    Absent,
    Unreadable,
    Id(String),
}

fn file_identity(file: &Path) -> Ident {
    use std::os::unix::fs::MetadataExt;
    match std::fs::metadata(file) {
        Ok(m) => Ident::Id(format!(
            "{}:{}:{}.{}",
            m.ino(),
            m.size(),
            m.mtime(),
            m.mtime_nsec()
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ident::Absent,
        Err(_) => Ident::Unreadable,
    }
}

/// A strict read: `Ok(None)` for a missing file, `Err((message, retry))` for a file that is
/// damaged, `retry` when the file could not be read at all (not its content).
fn read_strict(file: &Path) -> Result<Option<State>, (String, bool)> {
    match std::fs::read(file) {
        Ok(bytes) => parsed_state(file, &bytes).map_err(|m| (m, false)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err((damaged_message(file, &e.kind().to_string()), true)),
    }
}

fn unavailable() -> Target {
    Target {
        base_url: None,
        model: "unavailable".into(),
        profile: "unavailable".into(),
    }
}

/// `createEmbeddingConfig`'s `reread` and `nativeOwner`, for [`EmbedConfigState::open_with`].
/// The default is what [`EmbedConfigState::open`] has always done: no re-read, and `withLock` takes
/// the file lock (as a native owner's does).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenOptions {
    pub reread: bool,
    /// Node's `nativeOwner`: without it `withLock` runs the action unlocked
    /// (`embedding-config.cjs:206`).
    pub native_owner: bool,
}

impl Default for OpenOptions {
    fn default() -> Self {
        OpenOptions {
            reread: false,
            native_owner: true,
        }
    }
}

/// `held[which]`: a seeded value refused at start-up, with what it was.
#[derive(Debug, Clone)]
struct Held {
    transient: bool,
    target: Option<Target>,
}

#[derive(Debug)]
pub struct EmbedConfigState {
    file: Option<PathBuf>,
    reread: bool,
    native_owner: bool,
    /// `loadEmbeddingConfig`'s stand-in for a damaged file without `reread`: its `damaged` and
    /// change refusal are the file's message, whatever the start-up guard does.
    stand_in: bool,
    seen: Ident,
    state: State,
    saved_now: bool,
    from_file: bool,
    locked: Option<String>,
    damaged: Option<String>,
    held_active: Option<Held>,
    held_next: Option<Held>,
    version: u64,
    in_hold: bool,
    log: Vec<String>,
}

impl EmbedConfigState {
    /// `loadEmbeddingConfig({ env, stateFile, nativeOwner, reread })`, and the lines Node logs at
    /// start-up. A damaged file never stops the start: embedding is off (profile `unavailable`),
    /// changes are locked, and with `reread` the next readable file brings it back. `withLock`
    /// takes the file lock; [`Self::open_with`] says whether this process is the native owner.
    pub fn open(
        env: &dyn Fn(&str) -> Option<String>,
        state_file: Option<PathBuf>,
        reread: bool,
    ) -> (Self, Vec<String>) {
        let options = OpenOptions {
            reread,
            ..OpenOptions::default()
        };
        Self::open_with(env, state_file, options)
    }

    /// [`Self::open`] with Node's `nativeOwner` as well.
    pub fn open_with(
        env: &dyn Fn(&str) -> Option<String>,
        state_file: Option<PathBuf>,
        options: OpenOptions,
    ) -> (Self, Vec<String>) {
        let OpenOptions {
            reread,
            native_owner,
        } = options;
        let mut seen = match (&state_file, reread) {
            (Some(f), true) => file_identity(f),
            _ => Ident::Unreadable,
        };
        let mut me = EmbedConfigState {
            file: state_file.clone(),
            reread,
            native_owner,
            stand_in: false,
            seen: Ident::Unreadable,
            state: State {
                active: unavailable(),
                next: None,
                previous: None,
            },
            saved_now: false,
            from_file: false,
            locked: None,
            damaged: None,
            held_active: None,
            held_next: None,
            version: 0,
            in_hold: false,
            log: Vec::new(),
        };
        let read = match &state_file {
            None => Ok(None),
            // Without `reread` only a missing or unreadable file is none, as Node's lenient read.
            Some(f) if !reread => crate::config::read_state(f).map_err(|m| (m, false)),
            Some(f) => read_strict(f),
        };
        match read {
            Ok(Some(state)) => {
                me.state = state;
                me.saved_now = true;
                me.from_file = true;
            }
            Ok(None) => {
                let (state, warnings) = seed_from_env(env);
                me.state = state;
                me.log.extend(warnings);
            }
            Err((message, retry)) => {
                if !reread {
                    // `loadEmbeddingConfig`'s stand-in: no file, nothing re-read, off until a restart.
                    // A fresh config not from a file (`embedding-config.cjs:297`), so the start-up
                    // guard's refusals still count (and bump the version) there.
                    me.file = None;
                    me.stand_in = true;
                } else {
                    if retry {
                        seen = Ident::Unreadable;
                    }
                    me.from_file = true;
                }
                me.locked = Some(message.clone());
                me.log.push(format!(
                    "[embedding] {message} Embeddings are off until then."
                ));
                me.damaged = Some(message);
            }
        }
        me.seen = seen;
        let lines = std::mem::take(&mut me.log);
        (me, lines)
    }

    /// The lines logged since the last call (damage found by a re-read).
    pub fn take_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }

    fn bump(&mut self) {
        self.version += 1;
    }

    /// A damaged file: embedding off, changes locked, logged once per message.
    fn damage(&mut self, message: String) {
        self.from_file = true;
        if self.damaged.as_deref() == Some(message.as_str()) {
            return;
        }
        self.log.push(format!(
            "[embedding] {message} Embeddings are off until then."
        ));
        self.state.active.profile = "unavailable".into();
        self.locked = Some(message.clone());
        self.damaged = Some(message);
        self.bump();
    }

    /// `refresh()`: the front's change to the file, read before the configuration is.
    fn refresh(&mut self) {
        let Some(file) = self.file.clone() else {
            return;
        };
        if !self.reread || self.in_hold {
            return;
        }
        let now = file_identity(&file);
        if now == self.seen {
            return;
        }
        self.seen = now.clone();
        // Removed: keep what is in use (the start-up address guard checked the seed only then).
        if now == Ident::Absent {
            return;
        }
        let next = if now == Ident::Unreadable {
            self.seen = Ident::Unreadable;
            let why = "it cannot be examined";
            Err((damaged_message(&file, why), true))
        } else {
            read_strict(&file)
        };
        match next {
            Err((message, retry)) => {
                if retry {
                    self.seen = Ident::Unreadable;
                }
                self.damage(message);
            }
            Ok(None) => {}
            Ok(Some(state)) => {
                self.state = state;
                self.saved_now = true;
                self.from_file = true;
                self.locked = None;
                self.damaged = None;
                self.held_active = None;
                self.held_next = None;
                self.bump();
            }
        }
    }

    pub fn get(&mut self) -> Snapshot {
        self.refresh();
        Snapshot {
            active: self.state.active.clone(),
            next: self.state.next.clone(),
            previous: self.state.previous.clone(),
            source: if self.saved_now {
                Source::Saved
            } else {
                Source::Environment
            },
            version: self.version,
        }
    }

    pub fn active(&mut self) -> Target {
        self.refresh();
        self.state.active.clone()
    }

    #[allow(clippy::should_implement_trait)] // Node's `next()`, not an iterator
    pub fn next(&mut self) -> Option<Target> {
        self.refresh();
        self.state.next.clone()
    }

    pub fn previous(&mut self) -> Option<Target> {
        self.refresh();
        self.state.previous.clone()
    }

    pub fn version(&mut self) -> u64 {
        self.refresh();
        self.version
    }

    /// Every model name that may embed now or after a switch or rollback.
    pub fn model_names(&mut self) -> Vec<String> {
        self.refresh();
        let s = &self.state;
        let mut names = vec![s.active.model.clone()];
        names.extend(
            s.next
                .iter()
                .chain(s.previous.iter())
                .map(|t| t.model.clone()),
        );
        names
    }

    /// Why embedding is off (a damaged file, or a seeded active address refused at start-up).
    pub fn damaged(&self) -> Option<&str> {
        self.damaged.as_deref()
    }

    /// Whether changes are refused (a damaged file or a refused seeded active address).
    pub fn locked(&self) -> Option<&str> {
        self.locked.as_deref()
    }

    /// Start-up guard (`refuseSeeded`): an address the environment seeded is not on this network.
    /// In memory only. A refused next is dropped; a refused active turns embedding off and locks.
    /// Empty reasons are none. Does nothing once a file decides.
    pub fn refuse_seeded(
        &mut self,
        active: Option<&str>,
        next: Option<&str>,
        transient: bool,
    ) -> Snapshot {
        self.refresh();
        if self.from_file {
            return self.get();
        }
        for (which, reason) in [(Seeded::Active, active), (Seeded::Next, next)] {
            let Some(reason) = reason.filter(|r| !r.is_empty()) else {
                continue;
            };
            let slot = match which {
                Seeded::Active => &mut self.held_active,
                Seeded::Next => &mut self.held_next,
            };
            if let Some(h) = slot {
                h.transient = transient;
            } else {
                let target = match which {
                    Seeded::Active => Some(self.state.active.clone()),
                    Seeded::Next => self.state.next.clone(),
                };
                *slot = Some(Held { transient, target });
                match which {
                    Seeded::Next => self.state.next = None,
                    Seeded::Active => self.state.active.profile = "unavailable".into(),
                }
            }
            if which == Seeded::Active && !self.stand_in {
                self.locked = Some(reason.to_string());
                self.damaged = Some(reason.to_string());
            }
        }
        self.bump();
        self.get()
    }

    /// `releaseSeeded`: takes back a transient refusal once the address resolves to this network.
    pub fn release_seeded(&mut self, which: Seeded) -> Snapshot {
        let held = match which {
            Seeded::Active => self.held_active.clone(),
            Seeded::Next => self.held_next.clone(),
        };
        self.refresh();
        let Some(h) = held.filter(|h| h.transient) else {
            return self.get();
        };
        if self.from_file {
            return self.get();
        }
        match which {
            Seeded::Next => {
                self.held_next = None;
                if self.state.next.is_none() {
                    self.state.next = h.target; // not over an administrator's own choice
                }
            }
            Seeded::Active => {
                self.held_active = None;
                if let Some(t) = h.target {
                    self.state.active = t;
                }
                if !self.stand_in {
                    self.locked = None;
                    self.damaged = None;
                }
            }
        }
        self.bump();
        self.get()
    }

    /// `withLock(action)`: the OS flock on `<stateFile>.lock`, held while `action` runs (reads in
    /// the hold do not re-read the file). Not the native owner, no file, or already in the hold:
    /// just the action. The wait for the lock (up to 5 s) blocks this thread with `self` borrowed;
    /// callers sharing an [`EmbedConfigHandle`] use [`EmbedConfigHandle::with_lock`].
    pub fn with_lock<T>(&mut self, action: impl FnOnce(&mut Self) -> T) -> Result<T, String> {
        let Some(file) = self.lock_file() else {
            return Ok(action(self));
        };
        let flock = FileLock::acquire(&file)?;
        let result = self.run_held(action);
        flock.release()?;
        Ok(result)
    }

    /// The file `withLock` locks, if it locks at all.
    fn lock_file(&self) -> Option<PathBuf> {
        if !self.native_owner || self.in_hold {
            return None;
        }
        self.file.clone()
    }

    fn run_held<T>(&mut self, action: impl FnOnce(&mut Self) -> T) -> T {
        self.in_hold = true;
        let hold = HoldGuard(self);
        action(hold.0)
    }
}

/// `withFlock` (`embedding-config-lock.cjs`): the `flock(1)` helper holding `<file>.lock` until its
/// stdin closes.
struct FileLock(Option<Child>);

impl FileLock {
    /// Waits up to 5 s for the lock (7 s guard). The helper giving up is Node's "unavailable", the
    /// guard firing its "timed out".
    fn acquire(file: &Path) -> Result<Self, String> {
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let mut lock = file.as_os_str().to_owned();
        lock.push(".lock");
        let mut child = Command::new("flock")
            .args(["-x", "-w", "5"])
            .arg(&lock)
            .args(["sh", "-c", "printf ready; cat >/dev/null"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        let mut out = child.stdout.take();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut b = [0u8; 5];
            let ok = out.as_mut().is_some_and(|o| o.read_exact(&mut b).is_ok());
            let _ = tx.send(ok);
        });
        let failure = match rx.recv_timeout(Duration::from_secs(7)) {
            Ok(true) => return Ok(FileLock(Some(child))),
            Ok(false) => "Embedding config lock unavailable",
            Err(_) => "Embedding config lock timed out",
        };
        let _ = child.kill();
        let _ = child.wait();
        Err(failure.into())
    }

    /// Closes the helper's stdin and waits for it; a helper that fails is Node's "unavailable".
    fn release(mut self) -> Result<(), String> {
        let Some(mut child) = self.0.take() else {
            return Ok(());
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.flush();
        }
        let status = child.wait().map_err(|e| e.to_string())?;
        if !status.success() {
            return Err("Embedding config lock unavailable".into());
        }
        Ok(())
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            drop(child.stdin.take());
            let _ = child.wait();
        }
    }
}

/// Leaves the hold even if the action panics.
struct HoldGuard<'a>(&'a mut EmbedConfigState);
impl Drop for HoldGuard<'_> {
    fn drop(&mut self) {
        self.0.in_hold = false;
    }
}

/// The shared handle later rows call directly: cheap to clone, one state behind a mutex.
#[derive(Debug, Clone)]
pub struct EmbedConfigHandle(Arc<Mutex<EmbedConfigState>>);

impl EmbedConfigHandle {
    pub fn new(state: EmbedConfigState) -> Self {
        EmbedConfigHandle(Arc::new(Mutex::new(state)))
    }

    /// `Some` only when [`SWITCH`] is `rust`: the handle over `state_file`, and the start-up log
    /// lines. Unset (or any other value) is `None`, today's behaviour.
    pub fn from_switch(
        env: &dyn Fn(&str) -> Option<String>,
        state_file: Option<PathBuf>,
        reread: bool,
    ) -> Option<(Self, Vec<String>)> {
        if env(SWITCH).as_deref() != Some("rust") {
            return None;
        }
        let (state, lines) = EmbedConfigState::open(env, state_file, reread);
        Some((Self::new(state), lines))
    }

    /// The state, for the calls that need more than one read at a time.
    pub fn lock(&self) -> MutexGuard<'_, EmbedConfigState> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn get(&self) -> Snapshot {
        self.lock().get()
    }
    pub fn active(&self) -> Target {
        self.lock().active()
    }
    pub fn next(&self) -> Option<Target> {
        self.lock().next()
    }
    pub fn previous(&self) -> Option<Target> {
        self.lock().previous()
    }
    pub fn version(&self) -> u64 {
        self.lock().version()
    }
    pub fn model_names(&self) -> Vec<String> {
        self.lock().model_names()
    }
    pub fn damaged(&self) -> Option<String> {
        self.lock().damaged().map(str::to_string)
    }

    /// [`EmbedConfigState::with_lock`] for callers sharing the handle: the file lock is waited for
    /// (up to 5 s) with the handle's mutex released, so other callers' reads go on meanwhile; the
    /// mutex is held only while `action` runs. Blocks the calling thread: on an async runtime, call
    /// it from a blocking task (`spawn_blocking`). Not from inside an action (the mutex is held).
    pub fn with_lock<T>(
        &self,
        action: impl FnOnce(&mut EmbedConfigState) -> T,
    ) -> Result<T, String> {
        let file = self.lock().lock_file();
        let Some(file) = file else {
            return Ok(action(&mut self.lock()));
        };
        let flock = FileLock::acquire(&file)?;
        let result = self.lock().run_held(action);
        flock.release()?;
        Ok(result)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn switch_unset_gives_no_handle() {
        assert!(EmbedConfigHandle::from_switch(&no_env, None, false).is_none());
        let on = |k: &str| (k == SWITCH).then(|| "rust".to_string());
        let (h, _) = EmbedConfigHandle::from_switch(&on, None, false).unwrap();
        assert_eq!(h.active().model, "default");
        assert_eq!(h.get().version, 0);
    }

    #[test]
    fn lock_runs_the_action_and_skips_rereads_inside() {
        let dir = std::env::temp_dir().join(format!("qa-embed-lock-{}", std::process::id()));
        let file = dir.join("embedding-config.json");
        let (mut s, _) = EmbedConfigState::open(&no_env, Some(file), true);
        let seen = s.with_lock(|s| (s.in_hold, s.version())).unwrap();
        assert_eq!(seen, (true, 0));
        assert!(!s.in_hold);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn qa_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("qa-embed-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A second holder of `<file>.lock`: another process's `flock(1)` helper, bounded by
    /// `timeout`, let go and reaped when dropped (also when a test fails).
    struct Holder(Child);
    impl Holder {
        fn take(file: &Path) -> Self {
            let mut lock = file.as_os_str().to_owned();
            lock.push(".lock");
            let mut child = Command::new("timeout")
                .args(["30", "flock", "-x"])
                .arg(&lock)
                .args(["sh", "-c", "printf ready; exec cat >/dev/null"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let mut b = [0u8; 5];
            child.stdout.take().unwrap().read_exact(&mut b).unwrap();
            Holder(child)
        }
    }
    impl Drop for Holder {
        fn drop(&mut self) {
            drop(self.0.stdin.take()); // `cat` ends, the helper lets go and exits
            let _ = self.0.wait();
        }
    }

    fn owner(reread: bool, native_owner: bool) -> OpenOptions {
        OpenOptions {
            reread,
            native_owner,
        }
    }

    #[test]
    fn open_is_open_with_the_default_options() {
        assert_eq!(OpenOptions::default(), owner(false, true));
        let dir = qa_dir("default");
        let file = dir.join("embedding-config.json");
        let (s, _) = EmbedConfigState::open(&no_env, Some(file.clone()), true);
        assert!(s.native_owner && s.reread);
        assert_eq!(s.lock_file(), Some(file));
        let _ = std::fs::remove_dir_all(dir);
    }

    // `withLock`: `if (!nativeOwner || !stateFile || inHold) return action();`
    // (embedding-config.cjs:206 at noevia-core 0e995b5): not the owner, no lock is taken, even
    // with another process holding it.
    #[test]
    fn not_the_native_owner_runs_the_action_unlocked() {
        let dir = qa_dir("not-owner");
        let file = dir.join("embedding-config.json");
        let _held = Holder::take(&file);
        let (mut s, _) = EmbedConfigState::open_with(&no_env, Some(file), owner(true, false));
        let start = std::time::Instant::now();
        let seen = s.with_lock(|s| s.in_hold).unwrap();
        assert!(!seen, "no hold without the lock");
        assert!(start.elapsed() < Duration::from_secs(2));
        let h = EmbedConfigHandle::new(s);
        assert_eq!(h.with_lock(|s| s.version()).unwrap(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    // Contention: another process holds the flock; `flock -w 5` gives up and the helper ends
    // without "ready", so Node rejects with "Embedding config lock unavailable"
    // (embedding-config-lock.cjs:7,19). The action never runs; once the holder lets go it does.
    #[test]
    fn a_held_lock_waits_then_gives_up_with_nodes_error() {
        let dir = qa_dir("contended");
        let file = dir.join("embedding-config.json");
        let (mut s, _) =
            EmbedConfigState::open_with(&no_env, Some(file.clone()), owner(true, true));
        let held = Holder::take(&file);
        let start = std::time::Instant::now();
        let mut ran = false;
        let r = s.with_lock(|_| ran = true);
        let waited = start.elapsed();
        assert_eq!(r, Err("Embedding config lock unavailable".to_string()));
        assert!(!ran);
        assert!(waited >= Duration::from_secs(4), "waited {waited:?}");
        assert!(waited < Duration::from_secs(7), "waited {waited:?}");
        assert!(!s.in_hold);
        drop(held);
        assert_eq!(s.with_lock(|s| s.in_hold), Ok(true));
        let _ = std::fs::remove_dir_all(dir);
    }

    // The wait for the file lock is not under the handle's mutex: a reader answers while another
    // caller is still waiting, and that caller gets the lock once the holder lets go.
    #[test]
    fn a_reader_is_not_stalled_by_a_caller_waiting_for_the_lock() {
        let dir = qa_dir("reader");
        let file = dir.join("embedding-config.json");
        let (s, _) = EmbedConfigState::open_with(&no_env, Some(file.clone()), owner(true, true));
        let h = EmbedConfigHandle::new(s);
        let held = Holder::take(&file);
        let (tx, rx) = mpsc::channel();
        let waiter = {
            let h = h.clone();
            std::thread::spawn(move || {
                let r = h.with_lock(|s| s.in_hold);
                let _ = tx.send(());
                r
            })
        };
        std::thread::sleep(Duration::from_millis(300));
        let start = std::time::Instant::now();
        assert_eq!(h.get().version, 0);
        assert_eq!(h.active().model, "default");
        assert!(start.elapsed() < Duration::from_secs(1), "read stalled");
        assert!(rx.try_recv().is_err(), "the other caller is still waiting");
        drop(held);
        assert_eq!(waiter.join().unwrap(), Ok(true));
        let _ = std::fs::remove_dir_all(dir);
    }

    // A damaged file without `reread`: `loadEmbeddingConfig`'s stand-in is a fresh
    // `createEmbeddingConfig` with `stateFile: null` (embedding-config.cjs:297 at noevia-core
    // 0e995b5), so `fromFile` is false and `refuseSeeded` / `releaseSeeded` (255-281) change it and
    // bump the version; `damaged` stays the file's message (298, spread over the stand-in).
    #[test]
    fn a_damaged_file_without_reread_still_counts_seeded_refusals() {
        let dir = qa_dir("stand-in");
        let file = dir.join("embedding-config.json");
        std::fs::write(&file, "{ not json").unwrap();
        let (mut s, lines) = EmbedConfigState::open(&no_env, Some(file.clone()), false);
        assert_eq!(lines.len(), 1);
        let message = s.damaged().unwrap().to_string();
        assert_eq!(s.locked(), Some(message.as_str()));
        assert_eq!(s.version(), 0);
        let after = s.refuse_seeded(Some("qa-embed address refused"), Some("qa-next"), true);
        assert_eq!(after.version, 1);
        assert_eq!(after.active.profile, "unavailable");
        assert_eq!(s.damaged(), Some(message.as_str()));
        assert_eq!(s.locked(), Some(message.as_str()));
        assert_eq!(s.release_seeded(Seeded::Active).version, 2);
        assert_eq!(s.damaged(), Some(message.as_str()));
        assert_eq!(s.locked(), Some(message.as_str()));
        assert_eq!(s.release_seeded(Seeded::Next).version, 3);
        assert_eq!(
            s.release_seeded(Seeded::Next).version,
            3,
            "nothing held any more"
        );

        // With `reread` the damaged file decides (`fromFile`, 134): the guard stands aside.
        let (mut r, _) = EmbedConfigState::open(&no_env, Some(file), true);
        assert_eq!(
            r.refuse_seeded(Some("qa-embed address refused"), None, true)
                .version,
            0
        );
        assert_eq!(r.damaged(), Some(message.as_str()));
        let _ = std::fs::remove_dir_all(dir);
    }
}
