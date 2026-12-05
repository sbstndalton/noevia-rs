//! Per-user Hermes app keys for the phone apps (`nvh_`).
//!
//! The phone apps store one static bearer key and cannot run Noevia's device flow, so each user
//! issues app keys from Noevia settings (browser session only). Format: `nvh_` + 64 lowercase hex
//! (256 bits from the OS RNG; the caller supplies the bytes so this crate needs no RNG).
//!
//! * Shown once at issuance; only [`KeyHash`] is stored: `v1$` + HMAC-SHA256(pepper, label, key)
//!   in hex. The pepper lives outside the database, so a leaked database (or backup) cannot even
//!   confirm a guessed key.
//! * The public [`KeyId`] (first 8 hex of the key body) is stored beside the hash for lookup and
//!   display; lookup is by id, then a constant-time hash comparison.
//! * Rotation issues a new key and gives the old one a short grace expiry ([`rotate`]); revocation
//!   is immediate ([`KeyRecord::revoke`]). Revoked and expired keys never authenticate.

use crate::hex;
use crate::identity::AccountId;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::fmt;
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

type HmacSha256 = Hmac<Sha256>;

pub const PREFIX: &str = "nvh_";
pub const BODY_HEX_LEN: usize = 64;
pub const KEY_LEN: usize = 4 + BODY_HEX_LEN;
const KEY_ID_LEN: usize = 8;
const HASH_LABEL: &[u8] = b"noevia-hermes-app-key-v1";
/// Longest grace an old key keeps after rotation: 24 hours.
pub const MAX_ROTATION_GRACE_MS: i64 = 24 * 60 * 60 * 1000;

/// A full app key. Zeroized on drop; `Debug` is redacted and there is no `Display`.
pub struct AppKey(Zeroizing<String>);

impl AppKey {
    /// Builds a key from 32 bytes of OS randomness.
    pub fn from_entropy(bytes: &Zeroizing<[u8; 32]>) -> AppKey {
        AppKey(Zeroizing::new(format!(
            "{PREFIX}{}",
            hex::encode(bytes.as_slice())
        )))
    }

    /// The secret, for showing to the user exactly once.
    pub fn expose_once(&self) -> &str {
        &self.0
    }

    pub fn key_id(&self) -> KeyId {
        KeyId(
            self.0
                .get(PREFIX.len()..PREFIX.len() + KEY_ID_LEN)
                .unwrap_or("")
                .to_string(),
        )
    }
}

impl fmt::Debug for AppKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "AppKey({}…)", self.key_id().0)
    }
}

/// A bearer value that has the exact app-key shape. Says nothing about validity.
pub struct PresentedKey(Zeroizing<String>);

impl PresentedKey {
    /// `Some` only for `nvh_` + exactly 64 lowercase hex.
    pub fn parse(bearer: &str) -> Option<PresentedKey> {
        let body = bearer.strip_prefix(PREFIX)?;
        if bearer.len() != KEY_LEN || !hex::is_lower_hex(body) {
            return None;
        }
        Some(PresentedKey(Zeroizing::new(bearer.to_string())))
    }

    pub fn key_id(&self) -> KeyId {
        KeyId(
            self.0
                .get(PREFIX.len()..PREFIX.len() + KEY_ID_LEN)
                .unwrap_or("")
                .to_string(),
        )
    }
}

impl fmt::Debug for PresentedKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PresentedKey({}…)", self.key_id().0)
    }
}

/// The public id of a key (safe to show and log).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeyId(String);

impl KeyId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What the database stores instead of the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyHash(String);

impl KeyHash {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn from_stored(s: &str) -> Option<KeyHash> {
        let body = s.strip_prefix("v1$")?;
        (body.len() == 64 && hex::is_lower_hex(body)).then(|| KeyHash(s.to_string()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyError {
    /// A pepper shorter than 32 bytes.
    WeakPepper,
}

/// Hashes keys with the server pepper. Never printed.
pub struct KeyHasher {
    pepper: Zeroizing<Vec<u8>>,
}

impl fmt::Debug for KeyHasher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("KeyHasher(<redacted>)")
    }
}

impl KeyHasher {
    pub fn new(pepper: Vec<u8>) -> Result<KeyHasher, KeyError> {
        let pepper = Zeroizing::new(pepper);
        if pepper.len() < 32 {
            return Err(KeyError::WeakPepper);
        }
        Ok(KeyHasher { pepper })
    }

    fn mac(&self, key: &str) -> String {
        let Ok(mut mac) = HmacSha256::new_from_slice(&self.pepper) else {
            return String::new();
        };
        mac.update(HASH_LABEL);
        mac.update(b"\n");
        mac.update(key.as_bytes());
        format!("v1${}", hex::encode(&mac.finalize().into_bytes()))
    }

    pub fn hash_new(&self, key: &AppKey) -> KeyHash {
        KeyHash(self.mac(key.expose_once()))
    }

    /// Constant-time comparison of the presented key's hash with the stored one.
    pub fn verify(&self, presented: &PresentedKey, stored: &KeyHash) -> bool {
        let got = self.mac(&presented.0);
        bool::from(got.as_bytes().ct_eq(stored.0.as_bytes()))
    }
}

/// One stored key row (`hermes_app_keys` in the spec).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyRecord {
    pub key_id: KeyId,
    pub hash: KeyHash,
    pub account: AccountId,
    /// User-chosen label, e.g. "iPhone Hermes AI".
    pub label: String,
    /// Web access default for turns from this key when the app sends no `X-Noevia-Web`.
    pub web_default: bool,
    pub created_at_ms: i64,
    pub expires_at_ms: Option<i64>,
    pub revoked_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyStatus {
    Active,
    Expired,
    Revoked,
}

impl KeyRecord {
    pub fn status(&self, now_ms: i64) -> KeyStatus {
        if self.revoked_at_ms.is_some_and(|r| r <= now_ms) {
            return KeyStatus::Revoked;
        }
        if self.expires_at_ms.is_some_and(|e| e <= now_ms) {
            return KeyStatus::Expired;
        }
        KeyStatus::Active
    }

    pub fn revoke(&mut self, now_ms: i64) {
        if self.revoked_at_ms.is_none() {
            self.revoked_at_ms = Some(now_ms);
        }
    }

    /// The account this key authenticates, if the key is the presented one and still active.
    pub fn authenticate(
        &self,
        hasher: &KeyHasher,
        presented: &PresentedKey,
        now_ms: i64,
    ) -> Option<&AccountId> {
        let hash_ok = hasher.verify(presented, &self.hash);
        let id_ok = presented.key_id() == self.key_id;
        (hash_ok && id_ok && self.status(now_ms) == KeyStatus::Active).then_some(&self.account)
    }
}

/// Rotation: the old key expires at `now + grace` (capped at [`MAX_ROTATION_GRACE_MS`], never
/// later than an expiry it already had); the caller stores `new` beside it.
pub fn rotate(old: &mut KeyRecord, now_ms: i64, grace_ms: i64) {
    let grace = grace_ms.clamp(0, MAX_ROTATION_GRACE_MS);
    let until = now_ms.saturating_add(grace);
    old.expires_at_ms = Some(old.expires_at_ms.map_or(until, |e| e.min(until)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::IdentityError;

    fn key(fill: u8) -> AppKey {
        AppKey::from_entropy(&Zeroizing::new([fill; 32]))
    }

    fn hasher(fill: u8) -> Result<KeyHasher, KeyError> {
        KeyHasher::new(vec![fill; 32])
    }

    fn record(h: &KeyHasher, k: &AppKey) -> Result<KeyRecord, IdentityError> {
        Ok(KeyRecord {
            key_id: k.key_id(),
            hash: h.hash_new(k),
            account: AccountId::new("user-a")?,
            label: "phone".into(),
            web_default: false,
            created_at_ms: 0,
            expires_at_ms: None,
            revoked_at_ms: None,
        })
    }

    #[test]
    fn format_and_redaction() {
        let k = key(0xab);
        assert_eq!(k.expose_once().len(), KEY_LEN);
        assert!(k.expose_once().starts_with("nvh_abab"));
        assert_eq!(k.key_id().as_str(), "abababab");
        assert_eq!(format!("{k:?}"), "AppKey(abababab…)");
        assert!(!format!("{k:?}").contains(k.expose_once().get(12..).unwrap_or("x")));
    }

    #[test]
    fn parse_is_exact() {
        let good = key(0xab);
        assert!(PresentedKey::parse(good.expose_once()).is_some());
        let upper = good
            .expose_once()
            .to_uppercase()
            .replacen("NVH_", "nvh_", 1);
        for bad in [
            "",
            "nvh_",
            "nva_0101010101010101010101010101010101010101010101010101010101010101",
            good.expose_once().get(..KEY_LEN - 1).unwrap_or(""),
            &format!("{}0", good.expose_once()),
            &upper,
            &format!(" {}", good.expose_once()),
        ] {
            assert!(PresentedKey::parse(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn hash_verifies_only_the_right_key_and_pepper() -> Result<(), KeyError> {
        let (h, other) = (hasher(1)?, hasher(2)?);
        let (k, k2) = (key(3), key(4));
        let stored = h.hash_new(&k);
        assert!(KeyHash::from_stored(stored.as_str()).is_some());
        assert!(!stored
            .as_str()
            .contains(k.expose_once().get(4..).unwrap_or("x")));
        let p = PresentedKey::parse(k.expose_once());
        let p2 = PresentedKey::parse(k2.expose_once());
        assert_eq!(p.as_ref().map(|p| h.verify(p, &stored)), Some(true));
        assert_eq!(p2.as_ref().map(|p| h.verify(p, &stored)), Some(false));
        assert_eq!(p.as_ref().map(|p| other.verify(p, &stored)), Some(false));
        assert!(matches!(
            KeyHasher::new(vec![0; 31]),
            Err(KeyError::WeakPepper)
        ));
        Ok(())
    }

    #[test]
    fn revoked_and_expired_keys_never_authenticate() -> Result<(), Box<dyn std::error::Error>> {
        let h = hasher(1).map_err(|e| format!("{e:?}"))?;
        let k = key(5);
        let mut rec = record(&h, &k).map_err(|e| format!("{e:?}"))?;
        let p = PresentedKey::parse(k.expose_once()).ok_or("parse")?;
        assert!(rec.authenticate(&h, &p, 10).is_some());
        rec.revoke(20);
        assert_eq!(rec.status(19), KeyStatus::Active);
        assert_eq!(rec.status(20), KeyStatus::Revoked);
        assert!(rec.authenticate(&h, &p, 20).is_none());
        rec.revoke(99);
        assert_eq!(rec.revoked_at_ms, Some(20), "revocation time is sticky");
        Ok(())
    }

    #[test]
    fn rotation_grace_is_capped() -> Result<(), Box<dyn std::error::Error>> {
        let h = hasher(1).map_err(|e| format!("{e:?}"))?;
        let k = key(6);
        let mut rec = record(&h, &k).map_err(|e| format!("{e:?}"))?;
        rotate(&mut rec, 1_000, i64::MAX);
        assert_eq!(rec.expires_at_ms, Some(1_000 + MAX_ROTATION_GRACE_MS));
        rotate(&mut rec, 2_000, 0);
        assert_eq!(rec.expires_at_ms, Some(2_000));
        rotate(&mut rec, 3_000, 10_000);
        assert_eq!(
            rec.expires_at_ms,
            Some(2_000),
            "never extends an earlier expiry"
        );
        let p = PresentedKey::parse(k.expose_once()).ok_or("parse")?;
        assert!(rec.authenticate(&h, &p, 2_000).is_none());
        Ok(())
    }
}
