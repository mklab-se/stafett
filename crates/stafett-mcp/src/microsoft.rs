//! Microsoft sign-in: the authorization-code + PKCE flow against the Entra
//! v2.0 endpoints (`common`, so work, school and personal accounts), with
//! only `openid email profile`, and validation of the ID token it returns.
//!
//! The ID token is checked in full before anything is read from it: RS256
//! signature against Microsoft's published keys (JWKS), issuer
//! `<login>/<tid>/v2.0` for the token's own tenant, audience = our client
//! id, the nonce this flow sent, and expiry. The user is its
//! `preferred_username` (the UPN of a work or school account, the sign-in
//! address of a personal one), never `email`: a tenant admin can set a
//! user's mail attribute to any address, including an allowlisted one,
//! while a UPN is limited to the tenant's verified domains. The caller pins
//! the address to the immutable `tid` + `oid` at first sign-in.

use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde::Deserialize;

use crate::users::Identity;

/// Microsoft's login origin in production.
pub const LOGIN_BASE: &str = "https://login.microsoftonline.com";
/// Which accounts may sign in at Microsoft by default: any (the allowlist
/// decides). `STAFETT_MCP_MICROSOFT_TENANT` narrows it to one tenant.
const COMMON: &str = "common";
const SCOPE: &str = "openid email profile";
/// Clock skew tolerated on `exp` / `nbf`, in seconds.
const LEEWAY: u64 = 120;

/// A completed sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedIn {
    /// Lower-cased `preferred_username`.
    pub email: String,
    pub identity: Identity,
}

/// Why a sign-in could not be completed. Carries no text from Microsoft
/// (which can echo the request) and no token: safe to log as is.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MicrosoftError {
    /// The token or keys endpoint failed; the HTTP status when there was one.
    #[error("Microsoft answered {}", .0.map_or("nothing".to_string(), |s| s.to_string()))]
    Http(Option<u16>),
    /// Microsoft returned no ID token.
    #[error("no ID token")]
    NoIdToken,
    /// The ID token failed validation; the reason is a fixed phrase.
    #[error("ID token rejected: {0}")]
    InvalidIdToken(&'static str),
}

/// The Microsoft side of the server: its Entra client id and where login is.
#[derive(Clone)]
pub struct Microsoft {
    client_id: String,
    login_base: String,
    /// `common`, or the one tenant id whose accounts may sign in.
    tenant: String,
    http: reqwest::Client,
}

#[derive(Deserialize)]
struct TokenResponse {
    id_token: Option<String>,
}

#[derive(Deserialize)]
struct Jwks {
    keys: Vec<Jwk>,
}

#[derive(Deserialize)]
struct Jwk {
    kid: Option<String>,
    kty: String,
    n: Option<String>,
    e: Option<String>,
}

#[derive(Deserialize)]
struct IdClaims {
    iss: String,
    tid: Option<String>,
    oid: Option<String>,
    nonce: Option<String>,
    preferred_username: Option<String>,
}

impl Microsoft {
    /// `login_base` is [`LOGIN_BASE`] in production, a mock server in tests.
    pub fn new(client_id: impl Into<String>, login_base: impl Into<String>) -> Self {
        Self {
            client_id: client_id.into(),
            login_base: login_base.into().trim_end_matches('/').to_string(),
            tenant: COMMON.to_string(),
            http: reqwest::Client::builder()
                .user_agent(format!("stafett-mcp/{}", env!("CARGO_PKG_VERSION")))
                .timeout(std::time::Duration::from_secs(20))
                .build()
                .unwrap_or_default(),
        }
    }

    /// Only accounts of this tenant may sign in: the authority becomes the
    /// tenant's own and an ID token from any other tenant is refused, so an
    /// admin elsewhere cannot mint a look-alike of an allowlisted address.
    pub fn with_tenant(mut self, tenant: impl Into<String>) -> Self {
        self.tenant = tenant.into();
        self
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}/{}/{path}", self.login_base, self.tenant)
    }

    /// Where the browser is sent to sign in. `state` comes back on the
    /// callback; `nonce` comes back inside the ID token.
    pub fn authorize_url(
        &self,
        redirect_uri: &str,
        code_challenge: &str,
        state: &str,
        nonce: &str,
    ) -> String {
        let mut url = url::Url::parse(&self.endpoint("oauth2/v2.0/authorize"))
            .expect("login base is a valid URL");
        url.query_pairs_mut()
            .append_pair("client_id", &self.client_id)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("response_mode", "query")
            .append_pair("scope", SCOPE)
            .append_pair("code_challenge", code_challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", state)
            .append_pair("nonce", nonce)
            .append_pair("prompt", "select_account");
        url.into()
    }

    /// Redeems `code` (with the flow's PKCE `verifier`) and validates the
    /// ID token against `nonce`.
    pub async fn sign_in(
        &self,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
        nonce: &str,
    ) -> Result<SignedIn, MicrosoftError> {
        let id_token = self.exchange_code(code, verifier, redirect_uri).await?;
        self.verify_id_token(&id_token, nonce).await
    }

    async fn exchange_code(
        &self,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
    ) -> Result<String, MicrosoftError> {
        let resp = self
            .http
            .post(self.endpoint("oauth2/v2.0/token"))
            .form(&[
                ("client_id", self.client_id.as_str()),
                ("grant_type", "authorization_code"),
                ("scope", SCOPE),
                ("code", code),
                ("code_verifier", verifier),
                ("redirect_uri", redirect_uri),
            ])
            .send()
            .await
            .map_err(|e| MicrosoftError::Http(e.status().map(|s| s.as_u16())))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(MicrosoftError::Http(Some(status.as_u16())));
        }
        let body: TokenResponse = resp
            .json()
            .await
            .map_err(|_| MicrosoftError::Http(Some(status.as_u16())))?;
        body.id_token.ok_or(MicrosoftError::NoIdToken)
    }

    /// The RSA key Microsoft signs with under `kid`.
    async fn signing_key(&self, kid: &str) -> Result<DecodingKey, MicrosoftError> {
        let resp = self
            .http
            .get(self.endpoint("discovery/v2.0/keys"))
            .send()
            .await
            .map_err(|e| MicrosoftError::Http(e.status().map(|s| s.as_u16())))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(MicrosoftError::Http(Some(status.as_u16())));
        }
        let jwks: Jwks = resp
            .json()
            .await
            .map_err(|_| MicrosoftError::Http(Some(status.as_u16())))?;
        let key = jwks
            .keys
            .iter()
            .find(|k| k.kid.as_deref() == Some(kid) && k.kty == "RSA")
            .ok_or(MicrosoftError::InvalidIdToken("unknown signing key"))?;
        let (Some(n), Some(e)) = (key.n.as_deref(), key.e.as_deref()) else {
            return Err(MicrosoftError::InvalidIdToken("unusable signing key"));
        };
        DecodingKey::from_rsa_components(n, e)
            .map_err(|_| MicrosoftError::InvalidIdToken("unusable signing key"))
    }

    async fn verify_id_token(&self, token: &str, nonce: &str) -> Result<SignedIn, MicrosoftError> {
        let header = jsonwebtoken::decode_header(token)
            .map_err(|_| MicrosoftError::InvalidIdToken("malformed"))?;
        if header.alg != Algorithm::RS256 {
            return Err(MicrosoftError::InvalidIdToken("unexpected algorithm"));
        }
        let kid = header
            .kid
            .ok_or(MicrosoftError::InvalidIdToken("no key id"))?;
        let key = self.signing_key(&kid).await?;

        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_audience(&[&self.client_id]);
        validation.leeway = LEEWAY;
        validation.validate_nbf = true;
        validation.set_required_spec_claims(&["exp", "aud", "iss"]);
        let claims = jsonwebtoken::decode::<IdClaims>(token, &key, &validation)
            .map_err(|_| MicrosoftError::InvalidIdToken("signature, audience or expiry"))?
            .claims;

        let tid = claims
            .tid
            .filter(|t| !t.is_empty())
            .ok_or(MicrosoftError::InvalidIdToken("no tenant id"))?;
        // `common` keys are shared by every tenant, so the issuer is what
        // ties the token to the tenant it claims.
        if claims.iss != format!("{}/{tid}/v2.0", self.login_base) {
            return Err(MicrosoftError::InvalidIdToken("issuer"));
        }
        if self.tenant != COMMON && !tid.eq_ignore_ascii_case(&self.tenant) {
            return Err(MicrosoftError::InvalidIdToken("tenant"));
        }
        if claims.nonce.as_deref() != Some(nonce) {
            return Err(MicrosoftError::InvalidIdToken("nonce"));
        }
        let oid = claims
            .oid
            .filter(|o| !o.is_empty())
            .ok_or(MicrosoftError::InvalidIdToken("no object id"))?;
        let email = claims
            .preferred_username
            .map(|u| u.trim().to_ascii_lowercase())
            .filter(|u| u.contains('@'))
            .ok_or(MicrosoftError::InvalidIdToken("no sign-in name"))?;
        Ok(SignedIn {
            email,
            identity: Identity { tid, oid },
        })
    }
}

#[cfg(test)]
mod tests {
    use wiremock::MockServer;

    use super::*;
    use crate::test_support::{MockMicrosoft, ms_id_token};

    #[test]
    fn the_authorize_url_asks_for_openid_only_with_pkce_state_and_nonce() {
        let ms = Microsoft::new("cid", LOGIN_BASE);
        let url = url::Url::parse(&ms.authorize_url("https://s.test/callback", "ch", "st", "no"))
            .unwrap();
        assert_eq!(
            url.path(),
            "/common/oauth2/v2.0/authorize",
            "work, school and personal accounts"
        );
        let q: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(q["client_id"], "cid");
        assert_eq!(q["scope"], "openid email profile");
        assert_eq!(q["code_challenge"], "ch");
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["state"], "st");
        assert_eq!(q["nonce"], "no");
        assert_eq!(q["redirect_uri"], "https://s.test/callback");
    }

    async fn verify(
        server: &MockServer,
        claims: serde_json::Value,
        kid: &str,
    ) -> Result<SignedIn, MicrosoftError> {
        let ms = Microsoft::new("cid", server.uri());
        ms.verify_id_token(&ms_id_token(claims, kid), "the-nonce")
            .await
    }

    #[tokio::test]
    async fn a_valid_id_token_yields_the_principal_name_and_identity() {
        let mock = MockMicrosoft::start().await;
        let base = mock.server.uri();
        let ok = |patch: serde_json::Value| {
            let mut c = serde_json::json!({
                "iss": format!("{base}/t1/v2.0"), "aud": "cid", "tid": "t1", "oid": "o1",
                "nonce": "the-nonce", "preferred_username": "Jane@Example.com",
                "email": "someone-else@example.com",
                "exp": chrono::Utc::now().timestamp() + 600,
            });
            for (k, v) in patch.as_object().unwrap() {
                if v.is_null() {
                    c.as_object_mut().unwrap().remove(k);
                } else {
                    c[k] = v.clone();
                }
            }
            c
        };
        let signed = verify(&mock.server, ok(serde_json::json!({})), "k1")
            .await
            .unwrap();
        assert_eq!(signed.email, "jane@example.com", "never the email claim");
        assert_eq!(
            signed.identity,
            Identity {
                tid: "t1".into(),
                oid: "o1".into()
            }
        );

        for (patch, why) in [
            (serde_json::json!({"aud": "other"}), "audience"),
            (serde_json::json!({"nonce": "replayed"}), "nonce"),
            (serde_json::json!({"nonce": null}), "no nonce"),
            (
                serde_json::json!({"iss": format!("{base}/t2/v2.0")}),
                "issuer of another tenant",
            ),
            (
                serde_json::json!({"iss": "https://evil.test/t1/v2.0"}),
                "foreign issuer",
            ),
            (
                serde_json::json!({"exp": chrono::Utc::now().timestamp() - 3600}),
                "expired",
            ),
            (serde_json::json!({"oid": null}), "no oid"),
            (serde_json::json!({"tid": null}), "no tid"),
            (serde_json::json!({"preferred_username": null}), "no name"),
        ] {
            assert!(
                verify(&mock.server, ok(patch), "k1").await.is_err(),
                "{why}"
            );
        }
        assert!(
            verify(&mock.server, ok(serde_json::json!({})), "unknown-kid")
                .await
                .is_err(),
            "a key Microsoft does not publish"
        );
        // Signed by someone else: right shape, wrong key.
        let ms = Microsoft::new("cid", base.clone());
        let forged = crate::test_support::forged_id_token(ok(serde_json::json!({})));
        assert!(ms.verify_id_token(&forged, "the-nonce").await.is_err());
    }

    #[tokio::test]
    async fn a_pinned_tenant_refuses_other_tenants() {
        let mock = MockMicrosoft::start().await;
        let base = mock.server.uri();
        let ms = Microsoft::new("cid", base.clone()).with_tenant("t2");
        let url = ms.authorize_url("https://s.test/callback", "ch", "st", "no");
        assert!(url.starts_with(&format!("{base}/t2/oauth2/v2.0/authorize")));
        let claims = |tid: &str| {
            serde_json::json!({
                "iss": format!("{base}/{tid}/v2.0"), "aud": "cid", "tid": tid, "oid": "o1",
                "nonce": "the-nonce", "preferred_username": "jane@example.com",
                "exp": chrono::Utc::now().timestamp() + 600,
            })
        };
        assert!(matches!(
            ms.verify_id_token(&ms_id_token(claims("t1"), "k1"), "the-nonce")
                .await,
            Err(MicrosoftError::InvalidIdToken("tenant"))
        ));
        assert!(
            ms.verify_id_token(&ms_id_token(claims("t2"), "k1"), "the-nonce")
                .await
                .is_ok()
        );
    }
}
