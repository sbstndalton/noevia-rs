//! Completion barrier for every revocation, including context invalidation: record it first, then have Node advance
//! its executor epoch. Time and wrapper-entry reports never establish that a write was sent.
use reqwest::header::{HeaderName, HeaderValue};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

#[derive(Debug)]
pub struct Pending;

#[derive(Clone)]
pub struct Revoker {
    client: Option<reqwest::Client>,
    base: String,
    token: Option<HeaderValue>,
    cleanup: Arc<Semaphore>,
    /// NOEVIA_RUST_APPROVAL_REVOKE: this front's registry is the only executor for deletes; Node's grant/redeem is refused.
    native: bool,
}
impl std::fmt::Debug for Revoker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Revoker { .. }")
    }
}
impl Revoker {
    pub fn new(base: String, token: Option<String>) -> Self {
        let token = token
            .filter(|t| !t.is_empty())
            .and_then(|t| HeaderValue::from_str(&t).ok())
            .map(|mut t| {
                t.set_sensitive(true);
                t
            });
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(2))
            .build()
            .ok();
        Self {
            client,
            base,
            token,
            cleanup: Arc::new(Semaphore::new(1)),
            native: false,
        }
    }
    /// Unset keeps today's Node acknowledgement; set, the registry's own record is the whole barrier.
    #[must_use]
    pub fn native(mut self, on: bool) -> Self {
        self.native = on;
        self
    }
    /// True when this front's registry owns revocation, so Node's approval executor is refused.
    pub fn is_native(&self) -> bool {
        self.native
    }
    /// `delete` fences (chat/project deletes) are fully owned by the native registry; an invalidation
    /// fence is never acknowledged natively and goes to Node like the unset case.
    pub async fn ack(&self, user: &str, chat: Option<&str>, delete: bool) -> Result<(), Pending> {
        if self.native && delete {
            return Ok(());
        }
        let client = self.client.as_ref().ok_or(Pending)?;
        let token = self.token.as_ref().ok_or(Pending)?;
        // Covers response body consumption as well as connection and response headers.
        tokio::time::timeout(Duration::from_secs(2), async {
            let response = client
                .post(format!("{}/internal/approvals/revoke", self.base))
                .header(
                    HeaderName::from_static("x-noevia-store-token"),
                    token.clone(),
                )
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(
                    json!({"user":user,"chat":chat,"protocol":crate::approval_registry::PROTOCOL})
                        .to_string(),
                )
                .send()
                .await
                .map_err(|_| Pending)?;
            if response.status() != reqwest::StatusCode::OK {
                return Err(Pending);
            }
            let bytes = response.bytes().await.map_err(|_| Pending)?;
            let answer: Value = serde_json::from_slice(&bytes).map_err(|_| Pending)?;
            if answer.get("acknowledged").and_then(Value::as_bool) == Some(true)
                && answer.get("protocol").and_then(Value::as_str)
                    == Some(crate::approval_registry::PROTOCOL)
            {
                Ok(())
            } else {
                Err(Pending)
            }
        })
        .await
        .map_err(|_| Pending)?
    }
}
impl crate::App {
    /// Only the requested scope gates completion. Its generation is captured before the await;
    /// a concurrent newer invalidation cannot be retired by this acknowledgement.
    async fn target_approval_fence(
        &self,
        user: &str,
        chat: Option<&str>,
        delete: bool,
    ) -> Result<(), Pending> {
        tokio::time::timeout(Duration::from_secs(2), async {
            let cover = self.approvals.covering_fence().map_err(|_| Pending)?;
            self.config
                .approval_revocation
                .ack(user, chat, delete)
                .await?;
            self.approvals
                .acknowledge_through(user, chat, cover.through)
                .map_err(|_| Pending)
        })
        .await
        .map_err(|_| Pending)?
    }

    /// At most one bounded cleanup runs per peer. No caller awaits unrelated acknowledgements;
    /// each successful scope retires its covered generations, and failures stay retryable.
    pub fn drain_approval_invalidations(&self) {
        let revoker = self.config.approval_revocation.clone();
        let Ok(permit) = Arc::clone(&revoker.cleanup).try_acquire_owned() else {
            return;
        };
        let registry = Arc::clone(&self.approvals);
        tokio::spawn(async move {
            let _permit = permit;
            let _ = tokio::time::timeout(Duration::from_secs(2), async {
                let Ok(cover) = registry.covering_fence() else {
                    return;
                };
                for (user, chat) in cover.chats {
                    if revoker.ack(&user, Some(&chat), false).await.is_ok() {
                        let _ = registry.acknowledge_through(&user, Some(&chat), cover.through);
                    }
                }
            })
            .await;
        });
    }

    pub async fn confirm_approval_invalidation(
        &self,
        user: &str,
        chat: &str,
        mut generation: Option<u64>,
    ) -> Result<(), Pending> {
        tokio::time::timeout(Duration::from_secs(2), async {
            while generation.is_some() {
                self.target_approval_fence(user, Some(chat), false).await?;
                generation = self
                    .approvals
                    .pending_invalidation(user, chat)
                    .map_err(|_| Pending)?;
            }
            Ok::<(), Pending>(())
        })
        .await
        .map_err(|_| Pending)??;
        self.drain_approval_invalidations();
        Ok(())
    }

    /// A chat's grant revoked for anything but its deletion (a move, Node's standalone revoke):
    /// Node always acknowledges, also with NOEVIA_RUST_APPROVAL_REVOKE set.
    pub async fn revoke_approvals(&self, user: &str, chat: &str) -> Result<bool, Pending> {
        self.revoke_chat_approvals(user, chat, false).await
    }
    /// A chat's grant revoked because the chat is deleted: the only chat fence the native switch owns.
    pub async fn revoke_deleted_chat_approvals(
        &self,
        user: &str,
        chat: &str,
    ) -> Result<bool, Pending> {
        self.revoke_chat_approvals(user, chat, true).await
    }
    async fn revoke_chat_approvals(
        &self,
        user: &str,
        chat: &str,
        delete: bool,
    ) -> Result<bool, Pending> {
        let revoked = self.approvals.revoke(user, chat);
        self.target_approval_fence(user, Some(chat), delete).await?;
        self.drain_approval_invalidations();
        Ok(revoked)
    }
    /// Only a project delete revokes a whole project, so its fence is a delete fence.
    pub async fn revoke_project_approvals(
        &self,
        user: &str,
        project: &str,
    ) -> Result<usize, Pending> {
        let revoked = self.approvals.revoke_project(user, project);
        self.target_approval_fence(user, None, true).await?;
        self.drain_approval_invalidations();
        Ok(revoked)
    }
}
