//! `createBrainRunner`: one chat's brain build as the Rust scheduler (chat-mirror-sched) asks for it. Returns
//! the outcome reason: `built`, `current`, `off`, `gone`, or the builder's fallback. Builds are skipped when
//! the stored brain already matches the chat's `updatedAt`.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use chat_mirror_sched::{BrainExecutor, Log};
use js_json::JValue;
use server_projects::chat_brain::{number_or_zero, read_brain, remove_brain, write_brain, Brain};

use crate::builder::{now_ms, Build};
use crate::BoxFut;

/// What the runner reads about one account. `Err` is core's thrown dependency (the run's `error`).
pub trait Source: Send + Sync + 'static {
    /// The reasoner flag on AND the account's mirror opt-in (`enabled(userId) !== true` is off).
    fn enabled(&self, user: &str) -> Result<bool, String>;
    /// The chat meta from the account's own lists (free chats and its non-internal projects' chats).
    fn chat(&self, user: &str, chat: &str) -> Result<Option<JValue>, String>;
    /// The account's own transcript of the chat.
    fn read_history(&self, user: &str, chat: &str) -> Result<JValue, String>;
    /// The account's own tombstoned chat ids.
    fn deleted(&self, user: &str) -> Result<HashSet<String>, String> {
        let _ = user;
        Ok(HashSet::new())
    }
    /// `Date.now()`.
    fn now(&self) -> f64 {
        now_ms()
    }
}

/// The per-chat brain records (`store.read/write/remove`).
pub trait BrainStore: Send + Sync + 'static {
    /// The stored record's `sourceUpdatedAt`, or `None` when there is no valid record.
    fn read(&self, user: &str, chat: &str) -> Result<Option<f64>, String>;
    fn write(
        &self,
        user: &str,
        chat: &str,
        brain: &Brain,
        source_updated_at: f64,
        built_at: f64,
    ) -> Result<(), String>;
    fn remove(&self, user: &str, chat: &str) -> Result<(), String>;
}

/// The store core's server uses: one file per chat under the account's own workspace dir
/// (`readBrain/writeBrain/removeBrain`). `dir` resolves an account's workspace (core's
/// `workspaceStore.get(userId).dir`; `Err` = its throw for a removed account or a missing folder).
pub struct DirStore<F> {
    dir: F,
}

impl<F> DirStore<F>
where
    F: Fn(&str) -> Result<PathBuf, String> + Send + Sync + 'static,
{
    pub fn new(dir: F) -> Self {
        DirStore { dir }
    }
}

impl<F> BrainStore for DirStore<F>
where
    F: Fn(&str) -> Result<PathBuf, String> + Send + Sync + 'static,
{
    fn read(&self, user: &str, chat: &str) -> Result<Option<f64>, String> {
        Ok(read_brain(&(self.dir)(user)?, chat).map(|r| r.source_updated_at))
    }

    fn write(
        &self,
        user: &str,
        chat: &str,
        brain: &Brain,
        source_updated_at: f64,
        built_at: f64,
    ) -> Result<(), String> {
        write_brain(
            &(self.dir)(user)?,
            chat,
            &brain.to_json(),
            source_updated_at,
            built_at,
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    fn remove(&self, user: &str, chat: &str) -> Result<(), String> {
        remove_brain(&(self.dir)(user)?, chat);
        Ok(())
    }
}

/// `createBrainRunner(deps)`: cheap to clone, and a [`BrainExecutor`] for the scheduler.
pub struct Runner<S, T, B> {
    source: Arc<S>,
    store: Arc<T>,
    builder: Arc<B>,
    log: Arc<dyn Log>,
}

impl<S, T, B> Clone for Runner<S, T, B> {
    fn clone(&self) -> Self {
        Runner {
            source: Arc::clone(&self.source),
            store: Arc::clone(&self.store),
            builder: Arc::clone(&self.builder),
            log: Arc::clone(&self.log),
        }
    }
}

impl<S: Source, T: BrainStore, B: Build> Runner<S, T, B> {
    pub fn new(source: S, store: T, builder: B, log: Arc<dyn Log>) -> Self {
        Runner {
            source: Arc::new(source),
            store: Arc::new(store),
            builder: Arc::new(builder),
            log,
        }
    }

    pub fn source(&self) -> &S {
        &self.source
    }

    pub fn store(&self) -> &T {
        &self.store
    }

    /// `run(userId, chatId)`.
    pub async fn run_one(&self, user: &str, chat: &str) -> String {
        match self.steps(user, chat).await {
            Ok(reason) => reason.to_string(),
            Err(message) => {
                self.log
                    .line(&format!("chat-brain: build failed {message}"));
                "error".to_string()
            }
        }
    }

    async fn steps(&self, user: &str, chat: &str) -> Result<&'static str, String> {
        let (s, store) = (&*self.source, &*self.store);
        if !s.enabled(user)? {
            return Ok("off");
        }
        let Some(meta) = s.chat(user, chat)? else {
            // Deleted (tombstoned) chats lose their brain; merely absent ones keep it (a bad read is likelier).
            if s.deleted(user)?.contains(chat) {
                store.remove(user, chat)?;
            }
            return Ok("gone");
        };
        let updated_at = number_or_zero(meta.get("updatedAt"));
        if let Some(stored) = store.read(user, chat)? {
            if updated_at != 0.0 && stored == updated_at {
                return Ok("current");
            }
        }
        let history = s.read_history(user, chat)?;
        let brain = match self.builder.build(meta, history).await {
            Ok(brain) => brain,
            Err(fallback) => return Ok(fallback.code()),
        };
        // Re-checked after the model call: switching the mirror off stops the write at once.
        if !s.enabled(user)? {
            return Ok("off");
        }
        // #811: so is deletion. A chat deleted (tombstoned) or gone from the account's lists while the model
        // ran must not get its brain written back after the delete removed it.
        let tombstoned = s.deleted(user)?.contains(chat);
        if tombstoned || s.chat(user, chat)?.is_none() {
            if tombstoned {
                store.remove(user, chat)?;
            }
            return Ok("gone");
        }
        store.write(user, chat, &brain, updated_at, s.now())?;
        Ok("built")
    }
}

impl<S: Source, T: BrainStore, B: Build> BrainExecutor for Runner<S, T, B> {
    fn run(&self, user: &str, chat: &str) -> BoxFut<String> {
        let (me, user, chat) = (self.clone(), user.to_string(), chat.to_string());
        Box::pin(async move { me.run_one(&user, &chat).await })
    }
}
