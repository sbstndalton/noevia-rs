//! Server-side identity derivation.
//!
//! Every value that names a user to Hermes is derived here from the authenticated Noevia account
//! id and a server secret, never from anything the client sent:
//!
//! | Value | Derivation | Used as |
//! |---|---|---|
//! | [`ProfileName`] | `nv-` + 24 hex of HMAC(scope secret, profile label, account) | the `/p/<profile>/` prefix: one Hermes profile (own HERMES_HOME, state.db, memory, skills, MCP config) per account |
//! | [`McpScope`] | `nvs1.` + 64 hex of HMAC(scope secret, mcp label, account) | the user scope Noevia MCP servers (Diary, sources) are configured with for that profile |
//! | [`SessionKey`] | `nv1.` + profile + `.` + 32 hex of HMAC(scope secret, session label, account, channel) | `X-Hermes-Session-Key` |
//! | upstream key | 64 hex of HMAC(upstream secret, key label, account) | that profile's `API_SERVER_KEY` |
//!
//! Each derivation has its own domain label, and fields are length-prefixed, so no two inputs
//! (or two kinds of value) can collide. The scope secret is stable (renaming profiles would orphan
//! user data); the upstream secret is rotatable (rotate, then re-provision each profile's `.env`).

use crate::hex;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::fmt;
use zeroize::Zeroizing;

type HmacSha256 = Hmac<Sha256>;

/// Minimum secret length in bytes.
pub const MIN_SECRET_BYTES: usize = 32;
/// Longest account id accepted (Noevia ids are UUIDs, 36 bytes).
pub const MAX_ACCOUNT_ID_BYTES: usize = 64;
/// Hermes caps `X-Hermes-Session-Key` at 256 characters.
pub const MAX_SESSION_KEY_LEN: usize = 256;

const PROFILE_LABEL: &[u8] = b"noevia-hermes-profile-v1";
const MCP_LABEL: &[u8] = b"noevia-hermes-mcp-scope-v1";
const SESSION_LABEL: &[u8] = b"noevia-hermes-session-key-v1";
const UPSTREAM_LABEL: &[u8] = b"noevia-hermes-upstream-key-v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityError {
    /// A secret shorter than [`MIN_SECRET_BYTES`].
    WeakSecret,
    /// An account id that is empty, too long or not `[A-Za-z0-9_-]`.
    BadAccountId,
}

/// A server secret (scope or upstream). Never printed.
pub struct ScopeSecret(Zeroizing<Vec<u8>>);

impl ScopeSecret {
    pub fn new(bytes: Vec<u8>) -> Result<ScopeSecret, IdentityError> {
        let bytes = Zeroizing::new(bytes);
        if bytes.len() < MIN_SECRET_BYTES {
            return Err(IdentityError::WeakSecret);
        }
        Ok(ScopeSecret(bytes))
    }

    /// HMAC-SHA256 over the label and each part, every field length-prefixed (u64 BE).
    fn mac(&self, label: &[u8], parts: &[&[u8]]) -> [u8; 32] {
        // HMAC accepts keys of any length, so this cannot fail; the fallback is unreachable and
        // still yields a value no attacker controls.
        let Ok(mut mac) = HmacSha256::new_from_slice(&self.0) else {
            return [0u8; 32];
        };
        for field in std::iter::once(label).chain(parts.iter().copied()) {
            mac.update(&(field.len() as u64).to_be_bytes());
            mac.update(field);
        }
        mac.finalize().into_bytes().into()
    }
}

impl fmt::Debug for ScopeSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ScopeSecret(<redacted>)")
    }
}

/// A Noevia account id (`users.id`), as the auth gate read it from the database.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AccountId(String);

impl AccountId {
    pub fn new(id: &str) -> Result<AccountId, IdentityError> {
        let ok = !id.is_empty()
            && id.len() <= MAX_ACCOUNT_ID_BYTES
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if !ok {
            return Err(IdentityError::BadAccountId);
        }
        // Ids are compared case-insensitively nowhere in Noevia; keep the bytes exactly.
        Ok(AccountId(id.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Admin,
    Member,
}

/// How the user proved who they are. Only the front's auth adapter builds this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthVia {
    /// `cowork_session` cookie with CSRF and origin already checked by server-auth's gate.
    BrowserSession,
    /// A Noevia native-client `nva_` access token.
    DeviceToken,
    /// A per-user Hermes app key (`nvh_`), by its public key id.
    HermesAppKey { key_id: String },
}

/// An account the Noevia auth gate has already authenticated. There is deliberately no way to
/// build one from request headers: the front constructs it from `server_auth::Identity`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedUser {
    pub account: AccountId,
    pub role: Role,
    pub via: AuthVia,
}

/// The Hermes profile that holds one account's sessions, memory, skills and files.
/// Always matches Hermes's `^[a-z0-9][a-z0-9_-]{0,63}$` and never a reserved name.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProfileName(String);

impl ProfileName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The user scope handed to Noevia MCP servers configured in that profile.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct McpScope(String);

impl McpScope {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Everything that scopes one account inside Hermes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserScope {
    pub profile: ProfileName,
    pub mcp_scope: McpScope,
}

/// The value of `X-Hermes-Session-Key`. Built only by [`derive_session_key`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SessionKey(String);

impl SessionKey {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Which client surface a request came through; each gets its own memory/conversation scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Channel {
    /// The Noevia web UI (browser session).
    Web,
    /// A Noevia native client (`nva_` device token).
    Device,
    /// A phone app holding an `nvh_` key, by key id: revoking a key ends its scope.
    App { key_id: String },
}

impl Channel {
    pub fn for_via(via: &AuthVia) -> Channel {
        match via {
            AuthVia::BrowserSession => Channel::Web,
            AuthVia::DeviceToken => Channel::Device,
            AuthVia::HermesAppKey { key_id } => Channel::App {
                key_id: key_id.clone(),
            },
        }
    }

    fn label(&self) -> String {
        match self {
            Channel::Web => "web".to_string(),
            Channel::Device => "device".to_string(),
            Channel::App { key_id } => format!("app:{key_id}"),
        }
    }
}

/// The account's Hermes profile and MCP scope. Deterministic: same secret and account, same scope.
pub fn derive_scope(secret: &ScopeSecret, account: &AccountId) -> UserScope {
    let profile_mac = secret.mac(PROFILE_LABEL, &[account.as_str().as_bytes()]);
    let mcp_mac = secret.mac(MCP_LABEL, &[account.as_str().as_bytes()]);
    let profile_hex = hex::encode(profile_mac.get(..12).unwrap_or(&profile_mac));
    UserScope {
        profile: ProfileName(format!("nv-{profile_hex}")),
        mcp_scope: McpScope(format!("nvs1.{}", hex::encode(&mcp_mac))),
    }
}

/// `X-Hermes-Session-Key` for this account on this channel.
pub fn derive_session_key(
    secret: &ScopeSecret,
    account: &AccountId,
    channel: &Channel,
) -> SessionKey {
    let scope = derive_scope(secret, account);
    let label = channel.label();
    let mac = secret.mac(
        SESSION_LABEL,
        &[account.as_str().as_bytes(), label.as_bytes()],
    );
    let tag = hex::encode(mac.get(..16).unwrap_or(&mac));
    SessionKey(format!("nv1.{}.{tag}", scope.profile.as_str()))
}

/// The bearer key the gateway presents upstream for this account's profile (the profile's
/// `API_SERVER_KEY`). Zeroized on drop; never logged.
pub fn derive_upstream_key(
    upstream_secret: &ScopeSecret,
    account: &AccountId,
) -> Zeroizing<String> {
    let mac = upstream_secret.mac(UPSTREAM_LABEL, &[account.as_str().as_bytes()]);
    Zeroizing::new(hex::encode(&mac))
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), IdentityError>;

    fn secret(fill: u8) -> Result<ScopeSecret, IdentityError> {
        ScopeSecret::new(vec![fill; 32])
    }

    #[test]
    fn weak_secret_refused_and_never_printed() -> R {
        assert!(matches!(
            ScopeSecret::new(vec![7; 31]),
            Err(IdentityError::WeakSecret)
        ));
        assert_eq!(format!("{:?}", secret(0x41)?), "ScopeSecret(<redacted>)");
        Ok(())
    }

    #[test]
    fn account_id_shape() {
        assert!(AccountId::new("6f1c2e9a-1b2c-4d5e-8f90-0123456789ab").is_ok());
        let long = "x".repeat(65);
        for bad in [
            "",
            "a b",
            "a/b",
            "a\nb",
            "ä",
            long.as_str(),
            "../etc",
            "a.b",
        ] {
            assert_eq!(
                AccountId::new(bad),
                Err(IdentityError::BadAccountId),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn scope_is_deterministic_per_user() -> R {
        let (s, a) = (secret(1)?, AccountId::new("user-a")?);
        assert_eq!(derive_scope(&s, &a), derive_scope(&s, &a));
        // A second handle on the same secret bytes derives the same scope (restart-stable).
        assert_eq!(derive_scope(&s, &a), derive_scope(&secret(1)?, &a));
        Ok(())
    }

    #[test]
    fn scope_differs_between_users_and_secrets() -> R {
        let (s, t) = (secret(1)?, secret(2)?);
        let (a, b) = (AccountId::new("user-a")?, AccountId::new("user-b")?);
        let (sa, sb) = (derive_scope(&s, &a), derive_scope(&s, &b));
        assert_ne!(sa.profile, sb.profile);
        assert_ne!(sa.mcp_scope, sb.mcp_scope);
        assert_ne!(derive_scope(&t, &a).profile, sa.profile);
        // Case is significant: ids are never folded.
        assert_ne!(
            derive_scope(&s, &AccountId::new("User-A")?).profile,
            sa.profile
        );
        Ok(())
    }

    #[test]
    fn profile_name_fits_hermes_rules() -> R {
        let s = secret(9)?;
        for id in ["a", "user-a", "6f1c2e9a-1b2c-4d5e-8f90-0123456789ab", "Z_9"] {
            let p = derive_scope(&s, &AccountId::new(id)?).profile;
            let name = p.as_str();
            assert_eq!(name.len(), 27, "{name}");
            assert!(name.starts_with("nv-"));
            assert!(name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_'));
            assert!(!["hermes", "default", "test", "tmp", "root", "sudo"].contains(&name));
        }
        Ok(())
    }

    #[test]
    fn session_key_is_server_derived_and_bounded() -> R {
        let s = secret(3)?;
        let (a, b) = (AccountId::new("user-a")?, AccountId::new("user-b")?);
        let web = derive_session_key(&s, &a, &Channel::Web);
        assert_eq!(web, derive_session_key(&s, &a, &Channel::Web));
        assert_ne!(web, derive_session_key(&s, &b, &Channel::Web));
        assert_ne!(web, derive_session_key(&s, &a, &Channel::Device));
        let app1 = derive_session_key(
            &s,
            &a,
            &Channel::App {
                key_id: "k1".into(),
            },
        );
        let app2 = derive_session_key(
            &s,
            &a,
            &Channel::App {
                key_id: "k2".into(),
            },
        );
        assert_ne!(app1, app2);
        let prefix = format!("nv1.{}.", derive_scope(&s, &a).profile.as_str());
        for k in [&web, &app1] {
            assert!(k.as_str().len() <= MAX_SESSION_KEY_LEN);
            assert!(k.as_str().bytes().all(|b| b.is_ascii_graphic()));
            assert!(k.as_str().starts_with(&prefix));
        }
        Ok(())
    }

    #[test]
    fn fields_are_length_prefixed() -> R {
        // ("ab", "c") and ("a", "bc") must not collide, nor two labels over the same input.
        let s = secret(5)?;
        assert_ne!(s.mac(b"l", &[b"ab", b"c"]), s.mac(b"l", &[b"a", b"bc"]));
        assert_ne!(s.mac(PROFILE_LABEL, &[b"x"]), s.mac(MCP_LABEL, &[b"x"]));
        Ok(())
    }

    #[test]
    fn upstream_key_is_per_user_and_per_secret() -> R {
        let (u, v) = (secret(7)?, secret(8)?);
        let (a, b) = (AccountId::new("user-a")?, AccountId::new("user-b")?);
        let ka = derive_upstream_key(&u, &a);
        assert_eq!(ka.len(), 64);
        assert_ne!(*ka, *derive_upstream_key(&u, &b));
        assert_ne!(*ka, *derive_upstream_key(&v, &a));
        Ok(())
    }
}
