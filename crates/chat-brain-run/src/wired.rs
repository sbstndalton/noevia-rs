//! The builder's dependencies as core's server composes them (index.cjs `createBrainBuilder({ … })`): the flags
//! and the reasoner model from settings, `complete` = [`crate::engine::complete`] on the default engine row,
//! `admit` = [`crate::admit::admit_reasoner`] with the keep-alongside list (read first, as core awaits it
//! before calling `admitReasoner`) and the model manager's load guard, the decision log.

use std::sync::Arc;

use js_json::JValue;

use crate::admit::admit_reasoner;
use crate::builder::{BuilderDeps, Completion};
use crate::engine::{complete, Post};
use crate::BoxFut;

/// A getter the server supplies.
pub type Get<T> = Box<dyn Fn() -> T + Send + Sync>;
/// `keepAlongside()` under the rerank settings: the models that may sit beside the chat model; `Err` is its
/// throw (the build's `error`).
pub type KeepAlongside = Box<dyn Fn() -> BoxFut<Result<Vec<String>, String>> + Send + Sync>;
/// `modelManager.loadRefusal(model)`: `Ok(true)` refuses; `None` when the manager has none (refused).
pub type LoadRefusal = Arc<dyn Fn(String) -> BoxFut<Result<bool, String>> + Send + Sync>;

pub struct Wired<P: Post> {
    pub post: Arc<P>,
    /// `features.framingReasoner AND features.chatFraming`.
    pub enabled: Get<bool>,
    /// `framingSettings.get().framingReasonerModel`.
    pub model: Get<String>,
    /// `lastLoadedModel()`.
    pub loaded_model: Get<Option<String>>,
    pub keep_alongside: KeepAlongside,
    pub load_refusal: Option<LoadRefusal>,
    /// `hasHarmonyReasoning(model)` (role-engine's family table).
    pub channel_reasoning: fn(&str) -> bool,
    /// `recordDecision('chat-brain', entry)`.
    pub log: Box<dyn Fn(&JValue) + Send + Sync>,
}

impl<P: Post> BuilderDeps for Wired<P> {
    fn enabled(&self) -> bool {
        (self.enabled)()
    }

    fn model(&self) -> String {
        (self.model)()
    }

    fn loaded_model(&self) -> Option<String> {
        (self.loaded_model)()
    }

    fn admit(
        &self,
        model: String,
        answer_model: Option<String>,
        answer_is_local: bool,
    ) -> BoxFut<Result<Option<String>, String>> {
        let keep = (self.keep_alongside)();
        let guard = self.load_refusal.clone();
        Box::pin(async move {
            let keep = keep.await?;
            let refusal = admit_reasoner(
                &model,
                answer_model.as_deref(),
                answer_is_local,
                Some(keep.as_slice()),
                guard.map(|g| move |m: String| g(m)),
            )
            .await;
            Ok(refusal.map(str::to_string))
        })
    }

    fn complete(&self, req: Completion) -> BoxFut<Result<String, String>> {
        let (post, channel) = (Arc::clone(&self.post), self.channel_reasoning);
        Box::pin(async move { complete(&*post, &req, channel).await })
    }

    fn log(&self, entry: &JValue) {
        (self.log)(entry);
    }
}
