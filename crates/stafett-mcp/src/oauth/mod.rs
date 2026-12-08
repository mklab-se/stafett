//! The server's own OAuth 2.1 authorization server.
//!
//! MCP clients (Claude, ChatGPT, Copilot, MCP Inspector, ...) discover it
//! through RFC 9728 protected-resource metadata and RFC 8414 authorization
//! server metadata, register themselves with RFC 7591 dynamic client
//! registration, and run an authorization-code + PKCE (S256) flow. The
//! *user* authenticates at Microsoft: `/authorize` shows a consent page
//! naming the client and where it will be sent, its Continue
//! (`/authorize/go`) bounces to Microsoft sign-in, and `/callback` validates
//! the returned ID token ([`crate::microsoft`]) and checks the account
//! against the allowlist.
//!
//! An account is identified by its principal name (never the editable mail
//! attribute) and pinned to the immutable tenant and object id from the ID
//! token the first time it is seen.
//!
//! Each flow is pinned to one browser twice over: the consent page's
//! Continue only works with the cookie that page set, and `/callback` only
//! completes with the cookie the Continue step set when it sent the browser
//! to Microsoft. So a Microsoft sign-in URL taken from one browser and
//! opened in another (a victim's) issues nothing.
//!
//! No database: clients, codes and tokens are all signed JWTs (see [`jwt`]).
//! The only in-memory state is the minutes-long window between `/authorize`
//! and `/callback`, and the set of already-redeemed codes. Refresh tokens
//! rotate: the user record keeps each client's current refresh token id,
//! and a retired one presented again revokes that client's chain (see
//! [`rotate_refresh`]).
//!
//! Redirect URIs are limited to an allowlist of hosts
//! ([`crate::config::Config::redirect_uri_allowed`]), and nothing redirects
//! to the client before the user has seen the consent page.

pub mod bearer;
#[cfg(test)]
mod flow_tests;
pub mod jwt;
pub(crate) mod pages;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use url::Url;

use crate::microsoft::{MicrosoftError, SignedIn};
use crate::state::{PENDING_TTL, PendingAuthorization, SharedState};
use crate::users::{RefreshCheck, UserRecord, log_store_error, user_hash};

pub const SCOPE: &str = "memory";

/// The endpoints an MCP client may call from a web page (claude.ai checks a
/// server from the browser): discovery, registration, the token endpoint
/// and `/mcp`. None of them uses cookies, so any origin may read them; the
/// browser-facing consent pages stay same-origin.
pub fn cors() -> tower_http::cors::CorsLayer {
    use axum::http::{HeaderName, Method};
    tower_http::cors::CorsLayer::new()
        .allow_origin(tower_http::cors::Any)
        .allow_methods([Method::GET, Method::POST, Method::DELETE, Method::OPTIONS])
        .allow_headers(tower_http::cors::Any)
        .expose_headers([
            header::WWW_AUTHENTICATE,
            HeaderName::from_static("mcp-session-id"),
            HeaderName::from_static("mcp-protocol-version"),
        ])
}

pub fn router() -> Router<SharedState> {
    Router::new()
        .merge(open_router().layer(cors()))
        .merge(consent_router())
}

/// Discovery, registration and token: callable cross-origin.
fn open_router() -> Router<SharedState> {
    Router::new()
        .route(
            "/.well-known/oauth-protected-resource",
            get(protected_resource),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(protected_resource),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(authorization_server),
        )
        .route(
            "/.well-known/openid-configuration",
            get(authorization_server),
        )
        .route("/register", post(register))
        .route("/token", post(token))
}

/// The pages and redirects a person's browser walks through.
fn consent_router() -> Router<SharedState> {
    Router::new()
        .route("/authorize", get(authorize))
        .route("/authorize/go", get(authorize_go))
        .route("/callback", get(callback))
}

// ---------------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------------

async fn protected_resource(State(state): State<SharedState>) -> Json<serde_json::Value> {
    Json(json!({
        "resource": state.config.resource_url(),
        "authorization_servers": [state.config.base_url()],
        "bearer_methods_supported": ["header"],
        "scopes_supported": [SCOPE],
        "resource_name": "stafett",
    }))
}

async fn authorization_server(State(state): State<SharedState>) -> Json<serde_json::Value> {
    let base = state.config.base_url();
    Json(json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/authorize"),
        "token_endpoint": format!("{base}/token"),
        "registration_endpoint": format!("{base}/register"),
        "response_types_supported": ["code"],
        "response_modes_supported": ["query"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "scopes_supported": [SCOPE],
        "service_documentation": "https://github.com/mklab-se/stafett",
    }))
}

// ---------------------------------------------------------------------------
// Dynamic client registration (RFC 7591)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct RegisterRequest {
    #[serde(default)]
    redirect_uris: Vec<String>,
    #[serde(default)]
    client_name: Option<String>,
    #[serde(default)]
    grant_types: Option<Vec<String>>,
    #[serde(default)]
    response_types: Option<Vec<String>>,
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Debug, Serialize)]
struct RegisterResponse {
    client_id: String,
    client_id_issued_at: i64,
    client_secret_expires_at: i64,
    redirect_uris: Vec<String>,
    token_endpoint_auth_method: &'static str,
    grant_types: Vec<String>,
    response_types: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    client_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<String>,
}

fn oauth_error(status: StatusCode, error: &str, description: impl Into<String>) -> Response {
    (
        status,
        Json(json!({ "error": error, "error_description": description.into() })),
    )
        .into_response()
}

/// Most redirect URIs one client may register.
const MAX_REDIRECT_URIS: usize = 10;
/// Characters of a client's self-chosen name that reach the log or a page.
const MAX_NAME_CHARS: usize = 80;

/// Client-chosen text as it may appear in a log line: one line (control
/// characters and runs of whitespace become one space), capped.
fn logged(text: &str) -> String {
    text.split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_NAME_CHARS)
        .collect()
}

/// The host of `uri`, for logs and the consent page; empty if it has none.
fn redirect_host(uri: &str) -> String {
    Url::parse(uri)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default()
}

async fn register(State(state): State<SharedState>, Json(req): Json<RegisterRequest>) -> Response {
    if req.redirect_uris.is_empty() {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            "redirect_uris is required",
        );
    }
    if req.redirect_uris.len() > MAX_REDIRECT_URIS {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            format!("at most {MAX_REDIRECT_URIS} redirect URIs"),
        );
    }
    // Anyone may register, so only redirects to the known clients' hosts
    // (and loopback) are accepted: a sign-in can't be sent anywhere else.
    if let Some(bad) = req
        .redirect_uris
        .iter()
        .find(|u| !state.config.redirect_uri_allowed(u))
    {
        tracing::info!(
            host = %logged(&redirect_host(bad)),
            "registration refused: redirect host not allowed"
        );
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            "redirect URI not allowed: this server accepts redirects only to the hosts it knows (and loopback)",
        );
    }
    let client_name = req
        .client_name
        .as_deref()
        .map(logged)
        .filter(|n| !n.is_empty());

    let client_id = match state
        .signer
        .issue_client(req.redirect_uris.clone(), client_name.clone())
    {
        Ok(id) => id,
        Err(e) => {
            tracing::error!(error = %e, "issuing client id");
            return oauth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "could not register",
            );
        }
    };

    let hosts: Vec<String> = req.redirect_uris.iter().map(|u| redirect_host(u)).collect();
    tracing::info!(
        client_name = ?client_name,
        redirect_uris = req.redirect_uris.len(),
        hosts = ?hosts,
        "registered client"
    );

    (
        StatusCode::CREATED,
        Json(RegisterResponse {
            client_id,
            client_id_issued_at: chrono::Utc::now().timestamp(),
            client_secret_expires_at: 0,
            redirect_uris: req.redirect_uris,
            token_endpoint_auth_method: "none",
            grant_types: req
                .grant_types
                .unwrap_or_else(|| vec!["authorization_code".into(), "refresh_token".into()]),
            response_types: req.response_types.unwrap_or_else(|| vec!["code".into()]),
            client_name,
            scope: req.scope,
        }),
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// Authorization endpoint → consent → Microsoft
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct AuthorizeParams {
    response_type: Option<String>,
    client_id: Option<String>,
    redirect_uri: Option<String>,
    state: Option<String>,
    code_challenge: Option<String>,
    code_challenge_method: Option<String>,
    resource: Option<String>,
}

fn redirect_with_error(
    redirect_uri: &str,
    client_state: Option<&str>,
    error: &str,
    description: &str,
) -> Response {
    let mut url = Url::parse(redirect_uri).expect("validated at registration");
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("error", error);
        q.append_pair("error_description", description);
        if let Some(s) = client_state {
            q.append_pair("state", s);
        }
    }
    Redirect::to(url.as_str()).into_response()
}

async fn authorize(State(state): State<SharedState>, Query(p): Query<AuthorizeParams>) -> Response {
    // Errors in client identity or redirect URI must never redirect (RFC 6749 §4.1.2.1).
    let Some(client_id) = p.client_id.as_deref() else {
        return pages::error(StatusCode::BAD_REQUEST, "Missing client_id.");
    };
    let Ok(client) = state.signer.verify_client(client_id) else {
        return pages::error(StatusCode::BAD_REQUEST, "Unknown client_id.");
    };
    let Some(redirect_uri) = p.redirect_uri.as_deref() else {
        return pages::error(StatusCode::BAD_REQUEST, "Missing redirect_uri.");
    };
    if !client.redirect_uris.iter().any(|u| u == redirect_uri) {
        return pages::error(
            StatusCode::BAD_REQUEST,
            "redirect_uri is not registered for this client.",
        );
    }
    // Checked again here: the allowlist may have shrunk since registration.
    if !state.config.redirect_uri_allowed(redirect_uri) {
        tracing::info!(
            host = %logged(&redirect_host(redirect_uri)),
            "authorization refused: redirect host not allowed"
        );
        return pages::error(
            StatusCode::BAD_REQUEST,
            "This app's redirect address is not allowed on this Stafett server.",
        );
    }

    // Nothing is redirected before the user has seen the consent page: a
    // request crafted to fail here would otherwise bounce the browser
    // straight to whatever URI the (self-registered) client named.
    if p.response_type.as_deref() != Some("code") {
        return pages::error(
            StatusCode::BAD_REQUEST,
            "The app asked for an unsupported response_type (only code is supported).",
        );
    }
    let Some(code_challenge) = p.code_challenge.as_deref().filter(|c| !c.is_empty()) else {
        return pages::error(
            StatusCode::BAD_REQUEST,
            "The app did not send a PKCE code_challenge.",
        );
    };
    if p.code_challenge_method.as_deref().unwrap_or("plain") != "S256" {
        return pages::error(
            StatusCode::BAD_REQUEST,
            "The app asked for an unsupported code_challenge_method (only S256 is supported).",
        );
    }
    if let Some(resource) = p.resource.as_deref()
        && !state.config.accepts_resource(resource)
    {
        return pages::error(
            StatusCode::BAD_REQUEST,
            "The app asked for a resource this server does not serve.",
        );
    }

    // Anyone can register a client with an allowed redirect and hand a user
    // this link, so before going to Microsoft (which would show only an
    // account picker) the user is told which client and host will receive
    // the sign-in. The Continue step is bound to this browser by a cookie.
    let microsoft_state = jwt::random_id();
    let nonce = jwt::random_id();
    state.insert_pending(
        microsoft_state.clone(),
        PendingAuthorization {
            client_id: client_id.to_string(),
            client_redirect_uri: redirect_uri.to_string(),
            client_state: p.state.clone(),
            code_challenge: code_challenge.to_string(),
            microsoft_verifier: jwt::random_id() + &jwt::random_id(),
            microsoft_nonce: jwt::random_id(),
            consent_nonce: Some(nonce.clone()),
            callback_nonce: None,
            created_at: chrono::Utc::now(),
        },
    );

    let go = format!(
        "{}/authorize/go?state={}",
        state.config.base_url(),
        urlencode(&microsoft_state)
    );
    tracing::info!(client_name = ?client.client_name, "authorization started, asking for consent");
    let resp = pages::confirm_sign_in(
        client.client_name.as_deref(),
        &redirect_host(redirect_uri),
        &go,
    );
    with_cookie(resp, &SIGN_IN_CONSENT, &nonce, &state)
}

#[derive(Debug, Deserialize)]
struct GoParams {
    state: Option<String>,
}

/// The consent page's Continue: sends the browser to Microsoft with the
/// pending sign-in's state, but only from the browser shown the page. A
/// fresh nonce goes onto the pending entry and into a cookie the callback
/// must present.
async fn authorize_go(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Query(p): Query<GoParams>,
) -> Response {
    let Some((key, pending)) = p
        .state
        .as_deref()
        .and_then(|key| Some((key, state.peek_pending(key)?)))
    else {
        return pages::error(
            StatusCode::BAD_REQUEST,
            "This sign-in link has expired or is not valid. Start again from your AI client.",
        );
    };
    let presented = cookie_value(&headers, &SIGN_IN_CONSENT.wire_name(secure_cookies(&state)));
    if pending.consent_nonce.is_none() || presented != pending.consent_nonce {
        return pages::error(
            StatusCode::BAD_REQUEST,
            "Start the sign-in from your AI client and confirm it on the Stafett page that opens.",
        );
    }
    let microsoft_url = state.microsoft.authorize_url(
        &state.config.microsoft_callback_url(),
        &jwt::pkce_challenge(&pending.microsoft_verifier),
        key,
        &pending.microsoft_nonce,
    );
    let nonce = jwt::random_id();
    state.set_callback_nonce(key, nonce.clone());
    with_cookie(
        Redirect::to(&microsoft_url).into_response(),
        &CALLBACK_COOKIE,
        &nonce,
        &state,
    )
}

// ---------------------------------------------------------------------------
// Microsoft callback → allowlist → authorization code for the client
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct CallbackParams {
    code: Option<String>,
    state: Option<String>,
    /// Microsoft's error code. Its `error_description` is deliberately not
    /// read: free text that would otherwise reach the log.
    error: Option<String>,
}

/// The one answer for a Microsoft account that can't be tied to a stable
/// identity, or whose identity differs from the one pinned for its address.
fn unverified_account() -> Response {
    pages::error(
        StatusCode::FORBIDDEN,
        "Stafett could not verify the Microsoft account.",
    )
}

/// Microsoft's `error` code as logged: its word characters only, capped, so
/// a crafted callback can't inject free text into the log.
fn error_code(err: &str) -> String {
    err.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .take(64)
        .collect()
}

async fn callback(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Query(p): Query<CallbackParams>,
) -> Response {
    let Some(pending) = p.state.as_deref().and_then(|s| state.take_pending(s)) else {
        return pages::error(
            StatusCode::BAD_REQUEST,
            "This sign-in link has expired or was already used. Start again from your AI client.",
        );
    };

    // Only the browser that clicked Continue may finish the flow. Anyone
    // can start one and pass its Microsoft URL to someone else; without
    // this, that someone's sign-in would land in the starter's client. The
    // pending entry is already consumed, so the lifted URL is burnt either
    // way. Nothing is redirected to the waiting client: it may be the
    // attacker's.
    let presented = cookie_value(&headers, &CALLBACK_COOKIE.wire_name(secure_cookies(&state)));
    if pending.callback_nonce.is_none() || presented != pending.callback_nonce {
        tracing::warn!("callback refused: not from the browser that started the sign-in");
        return pages::error(
            StatusCode::BAD_REQUEST,
            "This sign-in was started in a different browser, so nothing was signed in. \
             Start again from your AI client and finish in the browser it opens.",
        );
    }

    let fail = |error: &str, description: &str| {
        redirect_with_error(
            &pending.client_redirect_uri,
            pending.client_state.as_deref(),
            error,
            description,
        )
    };
    if let Some(err) = p.error.as_deref() {
        tracing::warn!(error = %error_code(err), "Microsoft sign-in failed");
        return fail("access_denied", "Microsoft sign-in was not completed");
    }
    let Some(code) = p.code.as_deref() else {
        return fail("server_error", "Microsoft returned no code");
    };

    let signed_in = match state
        .microsoft
        .sign_in(
            code,
            &pending.microsoft_verifier,
            &state.config.microsoft_callback_url(),
            &pending.microsoft_nonce,
        )
        .await
    {
        Ok(s) => s,
        Err(e @ MicrosoftError::Http(_)) => {
            // Only the status: Microsoft's error text can echo the request.
            tracing::error!(error = %e, "redeeming Microsoft code failed");
            return fail("server_error", "could not complete Microsoft sign-in");
        }
        Err(e) => {
            tracing::warn!(error = %e, "sign-in refused");
            return unverified_account();
        }
    };
    sign_in_complete(&state, &pending, signed_in).await
}

/// A sign-in finished at Microsoft as `email` with the immutable
/// `identity`. The address must be allowlisted; a user record pinned to
/// another identity refuses (403, nothing stored); a new user is pinned now.
async fn sign_in_complete(
    state: &SharedState,
    pending: &PendingAuthorization,
    SignedIn { email, identity }: SignedIn,
) -> Response {
    let fail = |error: &str, description: &str| {
        redirect_with_error(
            &pending.client_redirect_uri,
            pending.client_state.as_deref(),
            error,
            description,
        )
    };
    if !state.config.is_allowed(&email) {
        tracing::warn!(user = %user_hash(&email), "sign-in refused: not on allowlist");
        return pages::error(
            StatusCode::FORBIDDEN,
            &format!("{email} is not allowed to use this Stafett server."),
        );
    }

    let existing = match state.users.load(&email).await {
        Ok(rec) => rec,
        Err(e) => {
            log_store_error("loading user record", &email, &e);
            return fail("server_error", "could not load the user profile");
        }
    };
    match existing.as_ref().and_then(|r| r.identity.as_ref()) {
        Some(pinned) if *pinned != identity => {
            tracing::warn!(
                user = %user_hash(&email),
                "sign-in refused: a different Microsoft account than the one pinned"
            );
            return unverified_account();
        }
        Some(_) => {}
        None => {
            let mut record = existing.unwrap_or_else(|| UserRecord::new(&email));
            record.identity = Some(identity);
            if let Err(e) = state.users.save(&record).await {
                log_store_error("saving user record", &email, &e);
                return fail("server_error", "could not create the user profile");
            }
        }
    }

    let code = match state.signer.issue_code(
        &email,
        &pending.client_id,
        &pending.client_redirect_uri,
        &pending.code_challenge,
    ) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!(error = %e, "issuing authorization code");
            return fail("server_error", "could not issue code");
        }
    };

    tracing::info!(user = %user_hash(&email), "sign-in complete");
    let mut url = Url::parse(&pending.client_redirect_uri).expect("validated at registration");
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("code", &code);
        if let Some(s) = pending.client_state.as_deref() {
            q.append_pair("state", s);
        }
    }
    Redirect::to(url.as_str()).into_response()
}

// ---------------------------------------------------------------------------
// One-browser cookies
// ---------------------------------------------------------------------------

/// A cookie carrying a nonce from one step of a flow to the next, scoped to
/// that flow's path.
struct FlowCookie {
    name: &'static str,
    path: &'static str,
}

/// For a client's sign-in: `/authorize` → `/authorize/go`.
const SIGN_IN_CONSENT: FlowCookie = FlowCookie {
    name: "stafett_authorize",
    path: "/authorize",
};

/// For the last leg: `/authorize/go` → Microsoft → `/callback`.
/// `SameSite=Lax` still sends it on Microsoft's top-level redirect back.
const CALLBACK_COOKIE: FlowCookie = FlowCookie {
    name: "stafett_callback",
    path: "/callback",
};

impl FlowCookie {
    /// The name on the wire. Over https it carries the `__Host-` prefix, so
    /// the browser only accepts it `Secure`, for `Path=/` and without a
    /// `Domain`: nothing on a sibling or parent domain can plant or shadow
    /// it. Plain http (loopback development) can't use the prefix, so the
    /// bare name is kept there.
    fn wire_name(&self, secure: bool) -> String {
        if secure {
            format!("__Host-{}", self.name)
        } else {
            self.name.to_string()
        }
    }
}

/// `Set-Cookie` value for a flow nonce, gone with the pending entry's
/// lifetime.
fn flow_cookie(cookie: &FlowCookie, nonce: &str, secure: bool) -> String {
    format!(
        "{}={nonce}; HttpOnly;{} SameSite=Lax; Max-Age={}; Path={}",
        cookie.wire_name(secure),
        if secure { " Secure;" } else { "" },
        PENDING_TTL.num_seconds(),
        if secure { "/" } else { cookie.path }
    )
}

/// Whether cookies are set `Secure` (with `__Host-` names): whenever the
/// server is reached over https.
fn secure_cookies(state: &SharedState) -> bool {
    state.config.public_url.scheme() == "https"
}

fn with_cookie(
    mut resp: Response,
    cookie: &FlowCookie,
    nonce: &str,
    state: &SharedState,
) -> Response {
    resp.headers_mut().insert(
        header::SET_COOKIE,
        flow_cookie(cookie, nonce, secure_cookies(state))
            .parse()
            .expect("cookie is ASCII"),
    );
    resp
}

/// The value of the cookie called `name` in the request's `Cookie`
/// header(s), if any.
fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(n, _)| *n == name)
        .map(|(_, value)| value.to_string())
}

fn urlencode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

// ---------------------------------------------------------------------------
// Token endpoint
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct TokenParams {
    grant_type: Option<String>,
    code: Option<String>,
    redirect_uri: Option<String>,
    code_verifier: Option<String>,
    client_id: Option<String>,
    refresh_token: Option<String>,
    resource: Option<String>,
}

/// Public clients send `client_id` in the body; some libraries put it in a
/// Basic header with an empty secret instead. Accept both.
fn client_id_from(headers: &HeaderMap, form: &TokenParams) -> Option<String> {
    if let Some(id) = form.client_id.as_deref().filter(|s| !s.is_empty()) {
        return Some(id.to_string());
    }
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let encoded = value.strip_prefix("Basic ")?;
    let decoded =
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded).ok()?;
    let decoded = String::from_utf8(decoded).ok()?;
    let (id, _secret) = decoded.split_once(':')?;
    let id = url::form_urlencoded::parse(id.as_bytes())
        .map(|(k, _)| k.into_owned())
        .next()
        .unwrap_or_default();
    (!id.is_empty()).then_some(id)
}

/// Issues an access/refresh pair stamped with the user's current token
/// `generation`; the refresh token's id is `refresh_jti`, as recorded in
/// the user's refresh chain for `client_id`.
fn token_response(
    state: &SharedState,
    sub: &str,
    client_id: &str,
    generation: u32,
    refresh_jti: &str,
) -> Response {
    let access = state.signer.issue_access(sub, SCOPE, generation);
    let refresh = state
        .signer
        .issue_refresh_with_jti(sub, client_id, generation, refresh_jti);
    match (access, refresh) {
        (Ok(access_token), Ok(refresh_token)) => (
            StatusCode::OK,
            [
                (header::CACHE_CONTROL, "no-store"),
                (header::PRAGMA, "no-cache"),
            ],
            Json(json!({
                "access_token": access_token,
                "token_type": "Bearer",
                "expires_in": jwt::ACCESS_TOKEN_TTL.num_seconds(),
                "refresh_token": refresh_token,
                "scope": SCOPE,
            })),
        )
            .into_response(),
        (Err(e), _) | (_, Err(e)) => {
            tracing::error!(error = %e, "issuing tokens");
            oauth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "could not issue tokens",
            )
        }
    }
}

/// `sub`'s user record for a refresh-chain update.
async fn chain_record(state: &SharedState, sub: &str) -> Result<UserRecord, ()> {
    match state.users.load(sub).await {
        Ok(rec) => Ok(rec.unwrap_or_else(|| UserRecord::new(sub))),
        Err(e) => {
            log_store_error("loading refresh chain", sub, &e);
            Err(())
        }
    }
}

/// Records `jti` as `client_id`'s current refresh token after a sign-in.
/// The caller holds [`crate::state::AppState::refresh_lock`].
async fn start_refresh_chain(
    state: &SharedState,
    sub: &str,
    client_id: &str,
    jti: &str,
) -> Result<(), ()> {
    let mut record = chain_record(state, sub).await?;
    record.set_refresh(client_id, jti, None, chrono::Utc::now());
    state.users.save(&record).await.map(|_| ()).map_err(|e| {
        log_store_error("saving refresh chain", sub, &e);
    })
}

/// Checks a refresh token against its client's chain and returns the id
/// the new refresh token gets. The caller holds
/// [`crate::state::AppState::refresh_lock`], so concurrent grants are
/// judged against what the previous one stored.
///
/// - The client's current token (or one with no chain): a new id becomes
///   current and the presented one is kept as `previous`.
/// - The previous token within [`crate::users::REFRESH_GRACE`]: a client
///   that sent the same refresh twice at once. It gets a fresh pair whose
///   refresh token carries the *current* id; nothing is stored.
/// - Anything else is a retired token used again: someone else holds a
///   copy. That client's chain is revoked (every refresh token of it is
///   refused until it signs in again) and the grant refused. The user's
///   other clients keep working.
///
/// Store failures refuse with 503 and store nothing, so the presented token
/// stays current and the client can retry.
async fn rotate_refresh(
    state: &SharedState,
    claims: &jwt::RefreshClaims,
    client_id: &str,
) -> Result<String, Box<Response>> {
    let sub = claims.sub.as_str();
    let mut record = chain_record(state, sub)
        .await
        .map_err(|()| Box::new(store_unavailable()))?;
    let now = chrono::Utc::now();
    match record.refresh_check(client_id, &claims.jti, now) {
        RefreshCheck::Current | RefreshCheck::Unchained => {
            let jti = jwt::random_id();
            record.set_refresh(client_id, &jti, Some(&claims.jti), now);
            state.users.save(&record).await.map_err(|e| {
                log_store_error("saving refresh chain", sub, &e);
                Box::new(store_unavailable())
            })?;
            Ok(jti)
        }
        RefreshCheck::Grace(current) => {
            tracing::info!(user = %user_hash(sub), "repeated refresh inside the grace window");
            Ok(current)
        }
        RefreshCheck::Reused => {
            record.revoke_refresh(client_id, now);
            if let Err(e) = state.users.save(&record).await {
                log_store_error("revoking a reused refresh chain", sub, &e);
            }
            tracing::warn!(
                user = %user_hash(sub),
                "refresh token reused: this client's refresh tokens are revoked"
            );
            Err(Box::new(oauth_error(
                StatusCode::BAD_REQUEST,
                "invalid_grant",
                "refresh token was already used; sign in again",
            )))
        }
    }
}

/// The user's record couldn't be read, so no token may be issued.
fn store_unavailable() -> Response {
    oauth_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "temporarily_unavailable",
        "try again shortly",
    )
}

async fn token(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Form(p): Form<TokenParams>,
) -> Response {
    let Some(client_id) = client_id_from(&headers, &p) else {
        return oauth_error(
            StatusCode::UNAUTHORIZED,
            "invalid_client",
            "client_id is required",
        );
    };
    if state.signer.verify_client(&client_id).is_err() {
        return oauth_error(StatusCode::UNAUTHORIZED, "invalid_client", "unknown client");
    }
    if let Some(resource) = p.resource.as_deref()
        && !state.config.accepts_resource(resource)
    {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_target",
            "unknown resource",
        );
    }

    match p.grant_type.as_deref() {
        Some("authorization_code") => {
            let (Some(code), Some(verifier)) = (p.code.as_deref(), p.code_verifier.as_deref())
            else {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "code and code_verifier are required",
                );
            };
            let Ok(claims) = state.signer.verify_code(code) else {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "code is invalid or expired",
                );
            };
            if claims.client_id != client_id {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "code was issued to another client",
                );
            }
            if let Some(uri) = p.redirect_uri.as_deref()
                && uri != claims.redirect_uri
            {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "redirect_uri mismatch",
                );
            }
            if jwt::pkce_challenge(verifier) != claims.code_challenge {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "PKCE verification failed",
                );
            }
            if !state.config.is_allowed(&claims.sub) {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "user is no longer allowed",
                );
            }
            // Before burning the code, so a store hiccup leaves it redeemable.
            let Ok(generation) = state.generation_for(&claims.sub).await else {
                return store_unavailable();
            };
            if !state.mark_code_used(&claims.jti, claims.exp) {
                tracing::warn!(user = %user_hash(&claims.sub), "authorization code replayed");
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "code already used",
                );
            }
            // A fresh sign-in starts the client's refresh chain over.
            let jti = jwt::random_id();
            let started = {
                let _chain = state.refresh_lock.lock().await;
                start_refresh_chain(&state, &claims.sub, &client_id, &jti).await
            };
            if started.is_err() {
                state.unmark_code_used(&claims.jti);
                return store_unavailable();
            }
            tracing::info!(user = %user_hash(&claims.sub), "issued tokens (authorization_code)");
            token_response(&state, &claims.sub, &client_id, generation, &jti)
        }
        Some("refresh_token") => {
            let Some(refresh) = p.refresh_token.as_deref() else {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "refresh_token is required",
                );
            };
            let Ok(claims) = state.signer.verify_refresh(refresh) else {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "refresh token is invalid or expired",
                );
            };
            if claims.client_id != client_id {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "refresh token was issued to another client",
                );
            }
            // The user may have been removed from the allowlist since.
            if !state.config.is_allowed(&claims.sub) {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "user is no longer allowed",
                );
            }
            let Ok(generation) = state.generation_for(&claims.sub).await else {
                return store_unavailable();
            };
            if claims.r#gen != generation {
                tracing::info!(user = %user_hash(&claims.sub), "refused signed-out refresh token");
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "session was signed out",
                );
            }
            let jti = {
                let _chain = state.refresh_lock.lock().await;
                match rotate_refresh(&state, &claims, &client_id).await {
                    Ok(jti) => jti,
                    Err(resp) => return *resp,
                }
            };
            tracing::info!(user = %user_hash(&claims.sub), "issued tokens (refresh_token)");
            token_response(&state, &claims.sub, &client_id, generation, &jti)
        }
        _ => oauth_error(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "use authorization_code or refresh_token",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flow_cookie_attributes_and_parsing() {
        assert_eq!(
            flow_cookie(&SIGN_IN_CONSENT, "abc_-1", false),
            "stafett_authorize=abc_-1; HttpOnly; SameSite=Lax; Max-Age=600; Path=/authorize"
        );
        assert_eq!(
            flow_cookie(&SIGN_IN_CONSENT, "n", true),
            "__Host-stafett_authorize=n; HttpOnly; Secure; SameSite=Lax; Max-Age=600; Path=/"
        );
        assert_eq!(
            flow_cookie(&CALLBACK_COOKIE, "n", true),
            "__Host-stafett_callback=n; HttpOnly; Secure; SameSite=Lax; Max-Age=600; Path=/"
        );
        for secure in [false, true] {
            assert!(!flow_cookie(&CALLBACK_COOKIE, "n", secure).contains("Domain"));
        }

        let mut headers = HeaderMap::new();
        assert_eq!(cookie_value(&headers, "stafett_callback"), None);
        headers.append(
            header::COOKIE,
            "other=1; stafett_callback=n1; __Host-stafett_authorize=s1"
                .parse()
                .unwrap(),
        );
        assert_eq!(
            cookie_value(&headers, &CALLBACK_COOKIE.wire_name(false)).as_deref(),
            Some("n1")
        );
        assert_eq!(
            cookie_value(&headers, &SIGN_IN_CONSENT.wire_name(true)).as_deref(),
            Some("s1")
        );
        assert_eq!(
            cookie_value(&headers, &SIGN_IN_CONSENT.wire_name(false)),
            None,
            "the bare name is not the prefixed one"
        );
    }

    #[test]
    fn logged_text_is_one_capped_line_and_error_codes_are_word_characters() {
        assert_eq!(logged("a\nb\t c\u{7}d"), "a b c d");
        assert_eq!(logged(&"x".repeat(200)).len(), MAX_NAME_CHARS);
        assert_eq!(error_code("access_denied"), "access_denied");
        assert_eq!(
            error_code("x\nuser jane@example.com logged in"),
            "xuserjaneexamplecomloggedin"
        );
        assert_eq!(error_code(&"a".repeat(100)).len(), 64);
    }

    #[test]
    fn client_id_from_basic_header() {
        let mut headers = HeaderMap::new();
        let encoded =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, "abc%2Bdef:");
        headers.insert(
            header::AUTHORIZATION,
            format!("Basic {encoded}").parse().unwrap(),
        );
        let form = TokenParams {
            grant_type: None,
            code: None,
            redirect_uri: None,
            code_verifier: None,
            client_id: None,
            refresh_token: None,
            resource: None,
        };
        assert_eq!(client_id_from(&headers, &form).as_deref(), Some("abc+def"));
    }
}
