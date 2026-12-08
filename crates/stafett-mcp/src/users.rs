//! Per-user records.
//!
//! A signed-in user is identified by their sign-in address (lower-cased),
//! pinned to the immutable Microsoft account it belongs to the first time
//! it signs in. The record also carries the token generation (bumped to
//! sign the user out everywhere) and each OAuth client's refresh chain.
//! Records live in the secret store, under a name derived from a hash of
//! the address, never the address itself.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::secrets::SharedSecrets;

/// The immutable identity of a Microsoft account: its tenant and object id,
/// from the ID token of the sign-in. Pinned on first use, so a later sign-in
/// whose address matches but whose account differs is refused.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Identity {
    pub tid: String,
    pub oid: String,
}

/// A signed-in user.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserRecord {
    pub signin: String,
    /// The Microsoft account this user signs in with; pinned at the first
    /// sign-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<Identity>,
    /// Tokens carrying any other generation have been signed out. Only ever
    /// goes up (see [`UserStore::save`]).
    #[serde(default)]
    pub token_generation: u32,
    /// The current refresh token of each OAuth client the user signed in
    /// with, at most [`MAX_REFRESH_CHAINS`]; see [`Self::refresh_check`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refresh_chains: Vec<RefreshChain>,
}

/// Clients whose refresh chain a user record keeps; the least recently
/// rotated is dropped beyond it, and its next refresh starts a new chain.
pub const MAX_REFRESH_CHAINS: usize = 20;

/// How long the refresh token just retired by a rotation is still answered,
/// so a client that sent the same refresh twice at once isn't taken for a
/// thief. See [`RefreshCheck::Grace`].
pub const REFRESH_GRACE: chrono::Duration = chrono::Duration::seconds(30);

/// One OAuth client's refresh-token chain: the id (`jti`) of the refresh
/// token it holds now, and of the one it held before the last rotation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RefreshChain {
    /// [`client_key`] of the client id (client ids are long signed tokens).
    pub client: String,
    pub current: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<String>,
    pub rotated_at: chrono::DateTime<chrono::Utc>,
    /// A retired token was presented again: every refresh token of this
    /// client is refused until it signs in again (which starts a new chain).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub revoked: bool,
}

/// What a refresh token's `jti` is, against the client's stored chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshCheck {
    /// The client's current token: rotate.
    Current,
    /// No chain for this client (dropped by the cap, say). Accepted once;
    /// it starts the chain.
    Unchained,
    /// The token the last rotation retired, presented within
    /// [`REFRESH_GRACE`]: the same refresh sent twice at once. Answered
    /// with a token carrying the chain's current id (held here), so both
    /// responses continue the one chain and neither copy becomes reuse.
    Grace(String),
    /// Anything else: a retired token presented again, so someone else
    /// holds a copy of it.
    Reused,
}

/// A short, stable key for an OAuth client id: the first 32 hex characters
/// (128 bits) of its SHA-256. Case-sensitive, unlike [`user_hash`].
pub fn client_key(client_id: &str) -> String {
    Sha256::digest(client_id.as_bytes())
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl UserRecord {
    pub fn new(signin: &str) -> Self {
        Self {
            signin: signin.to_ascii_lowercase(),
            identity: None,
            token_generation: 0,
            refresh_chains: Vec::new(),
        }
    }

    /// Classifies a refresh token `jti` issued to `client_id`, as of `now`.
    pub fn refresh_check(
        &self,
        client_id: &str,
        jti: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> RefreshCheck {
        let key = client_key(client_id);
        let Some(chain) = self.refresh_chains.iter().find(|c| c.client == key) else {
            return RefreshCheck::Unchained;
        };
        if chain.revoked {
            RefreshCheck::Reused
        } else if chain.current == jti {
            RefreshCheck::Current
        } else if chain.previous.as_deref() == Some(jti) && now - chain.rotated_at < REFRESH_GRACE {
            RefreshCheck::Grace(chain.current.clone())
        } else {
            RefreshCheck::Reused
        }
    }

    /// Makes `jti` `client_id`'s current refresh token as of `now`;
    /// `previous` is the one it replaces (`None` for a fresh sign-in).
    /// Keeps at most [`MAX_REFRESH_CHAINS`], dropping the least recently
    /// rotated.
    pub fn set_refresh(
        &mut self,
        client_id: &str,
        jti: &str,
        previous: Option<&str>,
        now: chrono::DateTime<chrono::Utc>,
    ) {
        let key = client_key(client_id);
        self.refresh_chains.retain(|c| c.client != key);
        self.refresh_chains.push(RefreshChain {
            client: key,
            current: jti.to_string(),
            previous: previous.map(str::to_string),
            rotated_at: now,
            revoked: false,
        });
        cap_chains(&mut self.refresh_chains);
    }

    /// Refuses every further refresh of `client_id` until it signs in
    /// again. Stamped `now` so it wins the chain merge in [`UserStore::save`].
    pub fn revoke_refresh(&mut self, client_id: &str, now: chrono::DateTime<chrono::Utc>) {
        let key = client_key(client_id);
        if let Some(chain) = self.refresh_chains.iter_mut().find(|c| c.client == key) {
            chain.revoked = true;
            chain.rotated_at = now;
        }
    }
}

/// Reads and writes [`UserRecord`]s through the shared secret store.
pub struct UserStore {
    secrets: SharedSecrets,
}

impl UserStore {
    pub fn new(secrets: SharedSecrets) -> Self {
        Self { secrets }
    }

    /// Load the user record for `signin`, `None` if never signed in.
    pub async fn load(&self, signin: &str) -> Result<Option<UserRecord>> {
        let Some(raw) = self.secrets.get(&user_secret_name(signin)).await? else {
            return Ok(None);
        };
        if raw.trim().is_empty() {
            return Ok(None);
        }
        Ok(Some(serde_json::from_str(&raw)?))
    }

    /// Persist a user record, keyed by its (already lower-cased) `signin`.
    /// Returns the `token_generation` actually stored: never lower than the
    /// stored one, so saving a record loaded before a sign-out everywhere
    /// can't resurrect the revoked tokens. Refresh chains are merged the
    /// same way, the more recently rotated entry per client winning, so
    /// saving a record loaded before a refresh can't roll a client's chain
    /// back (which would make its next refresh look like reuse).
    pub async fn save(&self, rec: &UserRecord) -> Result<u32> {
        let stored = self.load(&rec.signin).await?;
        let stored_generation = stored.as_ref().map_or(0, |r| r.token_generation);
        let rec = UserRecord {
            token_generation: rec.token_generation.max(stored_generation),
            refresh_chains: merge_chains(
                &rec.refresh_chains,
                stored.map(|r| r.refresh_chains).unwrap_or_default(),
            ),
            ..rec.clone()
        };
        let raw = serde_json::to_string(&rec)?;
        self.secrets
            .set(&user_secret_name(&rec.signin), &raw)
            .await?;
        Ok(rec.token_generation)
    }
}

/// `ours` plus every chain of `stored` that is newer than ours for its
/// client (or absent from ours), capped like [`UserRecord::set_refresh`].
fn merge_chains(ours: &[RefreshChain], stored: Vec<RefreshChain>) -> Vec<RefreshChain> {
    let mut merged = ours.to_vec();
    for theirs in stored {
        match merged.iter_mut().find(|c| c.client == theirs.client) {
            Some(mine) if theirs.rotated_at > mine.rotated_at => *mine = theirs,
            Some(_) => {}
            None => merged.push(theirs),
        }
    }
    cap_chains(&mut merged);
    merged
}

/// Drops the least recently rotated chains beyond [`MAX_REFRESH_CHAINS`].
fn cap_chains(chains: &mut Vec<RefreshChain>) {
    if chains.len() > MAX_REFRESH_CHAINS {
        chains.sort_by_key(|c| std::cmp::Reverse(c.rotated_at));
        chains.truncate(MAX_REFRESH_CHAINS);
    }
}

/// Logs a secret-store failure as a fixed message plus the hashed account it
/// concerned. The error's own text is deliberately dropped: store errors can
/// carry secret names and whatever the backend echoed.
pub fn log_store_error(context: &str, account: &str, _err: &anyhow::Error) {
    tracing::error!(account = %user_hash(account), "{context}: secret store failure");
}

/// A short, stable, non-reversible tag for a sign-in address, for logs:
/// the first 8 hex characters of the SHA-256 of the lower-cased address.
/// Addresses themselves never go into a log line.
pub fn user_hash(signin: &str) -> String {
    sha256_hex(signin)[..8].to_string()
}

/// A 128-bit form of [`user_hash`] (32 hex characters): the folder a user's
/// memories live under (`<hash>/car.md`), in Blob storage and on disk. Long
/// enough that two sign-ins never share one.
pub fn user_hash_long(signin: &str) -> String {
    sha256_hex(signin)[..32].to_string()
}

fn sha256_hex(signin: &str) -> String {
    Sha256::digest(signin.to_ascii_lowercase().as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Secret name for a user record: `"user-"` + the first 16 hex characters of
/// the SHA-256 hash of the lower-cased sign-in address, so the name itself
/// doesn't leak the address into logs or Key Vault's secret listing.
pub fn user_secret_name(signin: &str) -> String {
    format!("user-{}", &sha256_hex(signin)[..16])
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::secrets::FileSecrets;

    #[test]
    fn user_hashes_are_stable_case_insensitive_and_carry_no_address() {
        let h = user_hash("Jane@Example.com");
        assert_eq!(h.len(), 8);
        assert_eq!(h, user_hash("jane@example.com"));
        assert_ne!(h, user_hash("mallory@example.com"));
        let long = user_hash_long("Jane@Example.com");
        assert_eq!(long.len(), 32);
        assert!(long.starts_with(&h));
        assert!(long.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(
            user_secret_name("jane@example.com").ends_with(&sha256_hex("jane@example.com")[..16])
        );
    }

    #[tokio::test]
    async fn saving_a_stale_record_never_lowers_the_token_generation() {
        let dir = tempfile::tempdir().unwrap();
        let secrets: SharedSecrets = Arc::new(FileSecrets::new(dir.path()).unwrap());
        let store = UserStore::new(secrets);
        let stale = UserRecord::new("jane@example.com");
        store
            .save(&UserRecord {
                token_generation: 2,
                ..stale.clone()
            })
            .await
            .unwrap();
        store.save(&stale).await.unwrap();
        let rec = store.load("jane@example.com").await.unwrap().unwrap();
        assert_eq!(rec.token_generation, 2, "kept");
    }

    #[test]
    fn refresh_tokens_are_current_unchained_in_grace_or_reused() {
        let t0 = chrono::Utc::now();
        let mut rec = UserRecord::new("jane@example.com");
        assert_eq!(rec.refresh_check("c1", "j1", t0), RefreshCheck::Unchained);
        rec.set_refresh("c1", "j1", None, t0);
        assert_eq!(rec.refresh_check("c1", "j1", t0), RefreshCheck::Current);
        assert_eq!(rec.refresh_check("c1", "jx", t0), RefreshCheck::Reused);
        assert_eq!(rec.refresh_check("c2", "j1", t0), RefreshCheck::Unchained);

        rec.set_refresh("c1", "j2", Some("j1"), t0);
        let soon = t0 + REFRESH_GRACE - chrono::Duration::seconds(1);
        assert_eq!(
            rec.refresh_check("c1", "j1", soon),
            RefreshCheck::Grace("j2".into())
        );
        assert_eq!(
            rec.refresh_check("c1", "j1", t0 + REFRESH_GRACE),
            RefreshCheck::Reused
        );
        rec.set_refresh("c1", "j3", Some("j2"), t0);
        assert_eq!(rec.refresh_check("c1", "j1", t0), RefreshCheck::Reused);
        assert_eq!(rec.refresh_chains.len(), 1);
    }

    #[test]
    fn refresh_chains_are_capped_by_dropping_the_least_recently_rotated() {
        let t0 = chrono::Utc::now();
        let mut rec = UserRecord::new("jane@example.com");
        for i in 0..=MAX_REFRESH_CHAINS {
            rec.set_refresh(
                &format!("c{i}"),
                "j",
                None,
                t0 + chrono::Duration::seconds(i as i64),
            );
        }
        assert_eq!(rec.refresh_chains.len(), MAX_REFRESH_CHAINS);
        assert_eq!(rec.refresh_check("c0", "j", t0), RefreshCheck::Unchained);
        assert_eq!(rec.refresh_check("c1", "j", t0), RefreshCheck::Current);
        assert!(!serde_json::to_string(&rec).unwrap().contains("\"c1\""));
    }

    #[tokio::test]
    async fn saving_a_stale_record_never_rolls_a_refresh_chain_back() {
        let dir = tempfile::tempdir().unwrap();
        let secrets: SharedSecrets = Arc::new(FileSecrets::new(dir.path()).unwrap());
        let store = UserStore::new(secrets);
        let t0 = chrono::Utc::now();
        let mut rec = UserRecord::new("jane@example.com");
        rec.set_refresh("c1", "j1", None, t0);
        store.save(&rec).await.unwrap();
        let stale = store.load("jane@example.com").await.unwrap().unwrap();
        let mut fresh = stale.clone();
        let t1 = t0 + chrono::Duration::seconds(5);
        fresh.set_refresh("c1", "j2", Some("j1"), t1);
        fresh.set_refresh("c2", "k1", None, t1);
        store.save(&fresh).await.unwrap();
        store.save(&stale).await.unwrap();
        let rec = store.load("jane@example.com").await.unwrap().unwrap();
        assert_eq!(rec.refresh_check("c1", "j2", t1), RefreshCheck::Current);
        assert_eq!(rec.refresh_check("c2", "k1", t1), RefreshCheck::Current);
    }
}
