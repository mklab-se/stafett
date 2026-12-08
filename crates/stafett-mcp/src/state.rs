//! Shared, process-wide state handed to every handler.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration as StdDuration, Instant};

use chrono::{DateTime, Duration, Utc};

use crate::config::Config;
use crate::engine::Engines;
use crate::microsoft::Microsoft;
use crate::oauth::jwt::Signer;
use crate::secrets::SharedSecrets;
use crate::users::{UserStore, log_store_error};

/// How long a cached token generation is trusted before it is re-read from
/// the store, so a sign-out recorded elsewhere (an edit in Key Vault) is
/// picked up within this.
pub const GENERATION_TTL: StdDuration = StdDuration::from_secs(5 * 60);

/// A sign-in the user has started but not finished at Microsoft. Keyed by
/// the `state` we send to Microsoft; lives in memory for minutes.
#[derive(Debug, Clone)]
pub struct PendingAuthorization {
    pub client_id: String,
    pub client_redirect_uri: String,
    pub client_state: Option<String>,
    pub code_challenge: String,
    /// Our PKCE verifier towards Microsoft.
    pub microsoft_verifier: String,
    /// The OpenID nonce sent to Microsoft, required back in the ID token.
    pub microsoft_nonce: String,
    /// The nonce set as a cookie by the consent page, which the Continue
    /// step (`/authorize/go`) must present.
    pub consent_nonce: Option<String>,
    /// The nonce set as a cookie by the Continue step when it sends the
    /// browser to Microsoft; `/callback` requires the same browser to
    /// present it. `None` until then, so a Microsoft sign-in URL lifted from
    /// one browser and opened in another (a victim's) completes nothing.
    pub callback_nonce: Option<String>,
    pub created_at: DateTime<Utc>,
}

pub const PENDING_TTL: Duration = Duration::minutes(10);
/// Most pending authorizations held at once; the oldest is evicted beyond
/// it, so unauthenticated `/authorize` calls can't grow the map unbounded.
pub const MAX_PENDING: usize = 1_000;

pub struct AppState {
    pub config: Config,
    pub signer: Signer,
    pub microsoft: Microsoft,
    pub users: UserStore,
    /// Every signed-in user's engine.
    pub engines: Engines,
    pending: Mutex<HashMap<String, PendingAuthorization>>,
    /// `jti` → expiry of authorization codes already redeemed, so a code
    /// can't be replayed inside its two-minute lifetime.
    used_codes: Mutex<HashMap<String, i64>>,
    /// Sign-in address → that user's current token generation and when it
    /// was last read from the store; see [`Self::generation_for`].
    generations: Mutex<HashMap<String, CachedGeneration>>,
    /// Held across the read-check-write of a user's refresh chain by the
    /// token endpoint, so two grants (a client sending the same refresh
    /// twice at once, say) are judged one after the other.
    pub refresh_lock: tokio::sync::Mutex<()>,
}

pub type SharedState = Arc<AppState>;

#[derive(Debug, Clone, Copy)]
struct CachedGeneration {
    generation: u32,
    at: Instant,
}

/// The secret store failed while looking up a user's token generation
/// (already logged, redacted, by [`AppState::generation_for`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreFailure;

impl AppState {
    pub fn new(
        config: Config,
        signer: Signer,
        microsoft: Microsoft,
        secrets: SharedSecrets,
        engines: Engines,
    ) -> Self {
        Self {
            config,
            signer,
            microsoft,
            users: UserStore::new(secrets),
            engines,
            pending: Mutex::new(HashMap::new()),
            used_codes: Mutex::new(HashMap::new()),
            generations: Mutex::new(HashMap::new()),
            refresh_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn insert_pending(&self, state: String, pending: PendingAuthorization) {
        let mut map = self.pending.lock().expect("pending lock");
        let cutoff = Utc::now() - PENDING_TTL;
        map.retain(|_, p| p.created_at > cutoff);
        while map.len() >= MAX_PENDING && !map.contains_key(&state) {
            let Some(oldest) = map
                .iter()
                .min_by_key(|(_, p)| p.created_at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            map.remove(&oldest);
        }
        map.insert(state, pending);
    }

    /// A copy of a live pending authorization, without consuming it.
    pub fn peek_pending(&self, state: &str) -> Option<PendingAuthorization> {
        let map = self.pending.lock().expect("pending lock");
        map.get(state)
            .filter(|p| p.created_at > Utc::now() - PENDING_TTL)
            .cloned()
    }

    /// Records the Continue step's cookie nonce on a live pending entry,
    /// replacing any earlier one. No-op if the entry is gone or expired.
    pub fn set_callback_nonce(&self, state: &str, nonce: String) {
        let mut map = self.pending.lock().expect("pending lock");
        if let Some(p) = map
            .get_mut(state)
            .filter(|p| p.created_at > Utc::now() - PENDING_TTL)
        {
            p.callback_nonce = Some(nonce);
        }
    }

    /// Removes and returns the pending authorization, so a Microsoft
    /// callback can only be consumed once.
    pub fn take_pending(&self, state: &str) -> Option<PendingAuthorization> {
        let mut map = self.pending.lock().expect("pending lock");
        let pending = map.remove(state)?;
        (pending.created_at > Utc::now() - PENDING_TTL).then_some(pending)
    }

    /// `signin`'s current token generation: tokens carrying any other one
    /// have been signed out. Served from memory for [`GENERATION_TTL`]
    /// after each store read. 0 when the user has no record yet. A store
    /// failure is logged (redacted) and returned as [`StoreFailure`], even
    /// if an expired value is still held: callers fail closed.
    pub async fn generation_for(&self, signin: &str) -> Result<u32, StoreFailure> {
        self.generation_at(signin, Instant::now()).await
    }

    async fn generation_at(&self, signin: &str, now: Instant) -> Result<u32, StoreFailure> {
        let key = signin.to_ascii_lowercase();
        if let Some(cached) = self.generations.lock().expect("generations lock").get(&key)
            && now.saturating_duration_since(cached.at) < GENERATION_TTL
        {
            return Ok(cached.generation);
        }
        let generation = match self.users.load(&key).await {
            Ok(record) => record.map_or(0, |r| r.token_generation),
            Err(e) => {
                log_store_error("loading token generation", &key, &e);
                return Err(StoreFailure);
            }
        };
        Ok(self.remember_generation(key, generation, now))
    }

    /// Records `signin`'s new token generation (after a sign-out everywhere).
    /// Like the stored value, the cached one only ever goes up.
    #[cfg(test)]
    pub fn set_generation(&self, signin: &str, generation: u32) {
        self.remember_generation(signin.to_ascii_lowercase(), generation, Instant::now());
    }

    fn remember_generation(&self, key: String, generation: u32, at: Instant) -> u32 {
        let mut map = self.generations.lock().expect("generations lock");
        let entry = map
            .entry(key)
            .or_insert(CachedGeneration { generation, at });
        entry.generation = entry.generation.max(generation);
        entry.at = entry.at.max(at);
        entry.generation
    }

    /// Returns `false` if this code id was already redeemed.
    pub fn mark_code_used(&self, jti: &str, exp: i64) -> bool {
        let mut map = self.used_codes.lock().expect("used codes lock");
        let now = Utc::now().timestamp();
        map.retain(|_, e| *e > now);
        map.insert(jti.to_string(), exp).is_none()
    }

    /// Undoes [`Self::mark_code_used`] for a code whose redemption failed
    /// afterwards (the store couldn't record the new refresh chain), so the
    /// client can retry it.
    pub fn unmark_code_used(&self, jti: &str) {
        self.used_codes.lock().expect("used codes lock").remove(jti);
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::test_support::{FlakySecrets, LogCapture, TestServer, assert_no_address};
    use crate::users::UserRecord;

    fn pending_at(created_at: DateTime<Utc>) -> PendingAuthorization {
        PendingAuthorization {
            client_id: String::new(),
            client_redirect_uri: String::new(),
            client_state: None,
            code_challenge: String::new(),
            microsoft_verifier: String::new(),
            microsoft_nonce: String::new(),
            consent_nonce: None,
            callback_nonce: None,
            created_at,
        }
    }

    #[tokio::test]
    async fn the_pending_map_is_capped_by_evicting_the_oldest() {
        let t = TestServer::new().await;
        let state = &t.state;
        let start = Utc::now() - chrono::Duration::minutes(5);
        for i in 0..MAX_PENDING {
            state.insert_pending(
                format!("s{i}"),
                pending_at(start + chrono::Duration::milliseconds(i as i64)),
            );
        }
        state.insert_pending("new".into(), pending_at(Utc::now()));
        assert!(state.peek_pending("new").is_some());
        assert!(state.peek_pending("s0").is_none(), "oldest evicted");
        assert!(state.peek_pending("s1").is_some());
        assert_eq!(state.pending.lock().unwrap().len(), MAX_PENDING);
        assert!(state.take_pending("s1").is_some());
        assert!(state.take_pending("s1").is_none(), "single use");
        state.insert_pending(
            "old".into(),
            pending_at(Utc::now() - PENDING_TTL - chrono::Duration::seconds(1)),
        );
        assert!(state.take_pending("old").is_none(), "expired");
    }

    #[tokio::test]
    async fn cached_generations_are_re_read_after_the_ttl_and_fail_closed() {
        const JANE: &str = "jane@example.com";
        let (logs, _guard) = LogCapture::start();
        let t = TestServer::new().await;
        let flaky: Arc<FlakySecrets> = t.flaky.clone();
        let users = UserStore::new(t.secrets.clone());
        let t0 = Instant::now();
        let second = Duration::from_secs(1);

        assert_eq!(t.state.generation_at(JANE, t0).await, Ok(0));
        let mut record = UserRecord::new(JANE);
        record.token_generation = 2;
        users.save(&record).await.unwrap();
        let fresh = t0 + GENERATION_TTL - second;
        assert_eq!(t.state.generation_at(JANE, fresh).await, Ok(0), "cached");
        let expired = t0 + GENERATION_TTL + second;
        assert_eq!(t.state.generation_at(JANE, expired).await, Ok(2), "re-read");

        flaky.fail_reads(true);
        let later = expired + GENERATION_TTL + second;
        assert_eq!(t.state.generation_at(JANE, later).await, Err(StoreFailure));
        let logged = logs.text();
        assert!(logged.contains("loading token generation"), "{logged}");
        assert_no_address("log", &logged);
        flaky.fail_reads(false);
        assert_eq!(t.state.generation_at(JANE, later).await, Ok(2));
    }
}
