//! End-to-end tests of the authorization server with Microsoft mocked:
//! register, authorize (consent page), authorize/go, callback, token, then
//! MCP requests.

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
use url::Url;

use crate::app::build_router;
use crate::oauth::jwt::pkce_challenge;
use crate::test_support::{PUBLIC, TestServer, forged_id_token};
use crate::users::{Identity, UserRecord, UserStore, user_secret_name};

const CLIENT_REDIRECT: &str = "http://localhost:9999/cb";
const TENANT: &str = "tenant-1";
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";

struct Harness {
    app: Router,
    server: TestServer,
    /// The account Microsoft signs in as, and its object id.
    upn: String,
    oid: String,
}

impl std::ops::Deref for Harness {
    type Target = TestServer;
    fn deref(&self) -> &TestServer {
        &self.server
    }
}

/// The object id the mocked Microsoft gives the account `upn`.
fn oid_for(upn: &str) -> String {
    format!("oid-{}", upn.to_ascii_lowercase())
}

fn identity_for(upn: &str) -> Identity {
    Identity {
        tid: TENANT.into(),
        oid: oid_for(upn),
    }
}

/// Microsoft signs in as `upn` (its principal name) with its usual oid.
async fn harness(upn: &str) -> Harness {
    harness_with(upn, &oid_for(upn)).await
}

/// Microsoft signs in as `upn` with object id `oid`.
async fn harness_with(upn: &str, oid: &str) -> Harness {
    let server = TestServer::new().await;
    Harness {
        app: build_router(server.state.clone(), CancellationToken::new()),
        server,
        upn: upn.into(),
        oid: oid.into(),
    }
}

/// The `name=value` of the first cookie `resp` sets.
fn set_cookie(resp: &axum::response::Response) -> String {
    resp.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

async fn body_json(resp: axum::response::Response) -> serde_json::Value {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
}

async fn body_text(resp: axum::response::Response) -> String {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn query(url: &str, key: &str) -> Option<String> {
    Url::parse(url)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

fn urlenc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

async fn get(h: &Harness, uri: &str) -> axum::response::Response {
    h.app
        .clone()
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn get_with_cookie(h: &Harness, uri: &str, cookie: &str) -> axum::response::Response {
    h.app
        .clone()
        .oneshot(
            Request::get(uri)
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn register(app: &Router) -> String {
    register_named(app, "test").await
}

/// Registration is deterministic for identical metadata, so a distinct
/// client needs distinct metadata.
async fn register_named(app: &Router, name: &str) -> String {
    let (status, body) = register_body(
        app,
        serde_json::json!({"redirect_uris":[CLIENT_REDIRECT],"client_name":name}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    body["client_id"].as_str().unwrap().to_string()
}

async fn register_uris(app: &Router, uris: &[&str]) -> (StatusCode, serde_json::Value) {
    register_body(
        app,
        serde_json::json!({"redirect_uris": uris, "client_name": "x"}),
    )
    .await
}

async fn register_body(app: &Router, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::post("/register")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    (status, body_json(resp).await)
}

fn authorize_uri(client_id: &str, verifier: &str) -> String {
    format!(
        "/authorize?response_type=code&client_id={}&redirect_uri={}&state=client-state&code_challenge={}&code_challenge_method=S256",
        urlenc(client_id),
        urlenc(CLIENT_REDIRECT),
        pkce_challenge(verifier)
    )
}

/// Opens `/authorize` and returns the consent page's Continue path and the
/// cookie it set (`name=value`).
async fn consent(h: &Harness, client_id: &str, verifier: &str) -> (String, String) {
    let resp = get(h, &authorize_uri(client_id, verifier)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp.headers().get(header::LOCATION).is_none());
    let cookie = set_cookie(&resp);
    let page = body_text(resp).await;
    let at = page.find("/authorize/go?state=").expect("Continue link");
    let go = page[at..].split('"').next().unwrap().to_string();
    (go, cookie)
}

/// Continue on the consent page: returns Microsoft's authorize URL and the
/// callback cookie. The mocked Microsoft is primed to answer the code
/// redemption with an ID token for the harness account carrying the
/// flow's nonce.
async fn go_to_microsoft(h: &Harness, client_id: &str, verifier: &str) -> (String, String) {
    let (go, cookie) = consent(h, client_id, verifier).await;
    let resp = get_with_cookie(h, &go, &cookie).await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let location = resp.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        location.starts_with(&h.microsoft.server.uri()),
        "redirects to Microsoft: {location}"
    );
    assert_eq!(
        query(&location, "redirect_uri").unwrap(),
        format!("{PUBLIC}/callback")
    );
    assert_eq!(query(&location, "scope").unwrap(), "openid email profile");
    let nonce = query(&location, "nonce").expect("nonce sent to Microsoft");
    h.microsoft
        .will_answer(Some(h.microsoft.id_token(&h.upn, TENANT, &h.oid, &nonce)))
        .await;
    let callback_cookie = set_cookie(&resp);
    assert!(
        callback_cookie.starts_with("stafett_callback="),
        "{callback_cookie}"
    );
    (location, callback_cookie)
}

/// Runs authorize, consent, authorize/go and callback, and returns the
/// callback's response (a redirect carrying the client's code on success).
async fn sign_in(h: &Harness, client_id: &str, verifier: &str) -> axum::response::Response {
    let (location, callback_cookie) = go_to_microsoft(h, client_id, verifier).await;
    let ms_state = query(&location, "state").unwrap();
    get_with_cookie(
        h,
        &format!("/callback?code=ms-code&state={ms_state}"),
        &callback_cookie,
    )
    .await
}

async fn redeem(app: &Router, form: &str) -> (StatusCode, serde_json::Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::post("/token")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(form.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    (status, body_json(resp).await)
}

fn code_form(client_id: &str, code: &str, verifier: &str) -> String {
    format!(
        "grant_type=authorization_code&client_id={}&code={}&code_verifier={verifier}&redirect_uri={}",
        urlenc(client_id),
        urlenc(code),
        urlenc(CLIENT_REDIRECT)
    )
}

async fn refresh_grant(
    h: &Harness,
    client_id: &str,
    refresh: &str,
) -> (StatusCode, serde_json::Value) {
    redeem(
        &h.app,
        &format!(
            "grant_type=refresh_token&client_id={}&refresh_token={}",
            urlenc(client_id),
            urlenc(refresh)
        ),
    )
    .await
}

async fn mcp_initialize(app: &Router, bearer: Option<&str>) -> StatusCode {
    mcp_initialize_with_host(app, bearer, "localhost:8080").await
}

async fn mcp_initialize_with_host(app: &Router, bearer: Option<&str>, host: &str) -> StatusCode {
    let mut req = Request::post("/mcp")
        .header(header::HOST, host)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream");
    if let Some(b) = bearer {
        req = req.header(header::AUTHORIZATION, format!("Bearer {b}"));
    }
    let body = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}});
    app.clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap()
        .status()
}

/// Signs in through a fresh client registered as `name`, redeems the code,
/// and returns the client id and the access and refresh tokens.
async fn sign_in_and_redeem_as(h: &Harness, name: &str) -> (String, String, String) {
    let client_id = register_named(&h.app, name).await;
    let resp = sign_in(h, &client_id, VERIFIER).await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let location = resp.headers()[header::LOCATION].to_str().unwrap();
    let code = query(location, "code").expect("code in redirect");
    let (status, body) = redeem(&h.app, &code_form(&client_id, &code, VERIFIER)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    (
        client_id,
        body["access_token"].as_str().unwrap().to_string(),
        body["refresh_token"].as_str().unwrap().to_string(),
    )
}

async fn sign_in_and_redeem(h: &Harness) -> (String, String, String) {
    sign_in_and_redeem_as(h, "test").await
}

/// No user record and no memories for any of `addresses`.
fn assert_nothing_stored(h: &Harness, addresses: &[&str]) {
    for a in addresses {
        assert!(
            !h.secrets_dir().join(user_secret_name(a)).exists(),
            "user record for {a}"
        );
        assert!(
            !h.memory_dir()
                .join(crate::users::user_hash_long(a))
                .exists(),
            "memories for {a}"
        );
    }
}

// ---------------------------------------------------------------------------
// The whole flow
// ---------------------------------------------------------------------------

#[tokio::test]
async fn full_flow_for_allowed_user() {
    let h = harness("Jane@Example.com").await;
    let client_id = register(&h.app).await;

    let resp = sign_in(&h, &client_id, VERIFIER).await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let location = resp.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .to_string();
    assert!(location.starts_with(CLIENT_REDIRECT));
    assert_eq!(query(&location, "state").as_deref(), Some("client-state"));
    let code = query(&location, "code").expect("code in redirect");

    // The sign-in pinned the lower-cased principal name to tid + oid.
    let users = UserStore::new(h.secrets.clone());
    let rec = users.load("jane@example.com").await.unwrap().unwrap();
    assert_eq!(
        rec,
        UserRecord {
            identity: Some(Identity {
                tid: TENANT.into(),
                oid: oid_for("Jane@Example.com"),
            }),
            ..UserRecord::new("jane@example.com")
        }
    );

    // Wrong verifier fails, right verifier succeeds, replay fails.
    let (status, body) = redeem(&h.app, &code_form(&client_id, &code, "wrong")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid_grant");

    let form = code_form(&client_id, &code, VERIFIER);
    let (status, body) = redeem(&h.app, &form).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let access = body["access_token"].as_str().unwrap().to_string();
    let refresh = body["refresh_token"].as_str().unwrap().to_string();
    assert_eq!(body["token_type"], "Bearer");
    assert_eq!(body["scope"], "memory");

    let (status, body) = redeem(&h.app, &form).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error_description"], "code already used");

    // The access token opens the MCP endpoint; garbage and nothing do not.
    assert_eq!(mcp_initialize(&h.app, Some(&access)).await, StatusCode::OK);
    assert_eq!(
        mcp_initialize(&h.app, Some("garbage")).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(mcp_initialize(&h.app, None).await, StatusCode::UNAUTHORIZED);
    assert_eq!(
        mcp_initialize(&h.app, Some(&refresh)).await,
        StatusCode::UNAUTHORIZED,
        "refresh token is not a bearer"
    );

    // Refresh grant issues a new pair; another client's id is rejected.
    let (status, body) = refresh_grant(&h, &client_id, &refresh).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["access_token"].as_str().is_some());

    let other_client = register_named(&h.app, "other").await;
    assert_ne!(other_client, client_id);
    let new_refresh = body["refresh_token"].as_str().unwrap();
    let (status, body) = refresh_grant(&h, &other_client, new_refresh).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid_grant");
}

#[tokio::test]
async fn discovery_documents_name_stafett_and_the_memory_scope() {
    let h = harness("jane@example.com").await;
    let prm = body_json(get(&h, "/.well-known/oauth-protected-resource/mcp").await).await;
    assert_eq!(prm["resource"], format!("{PUBLIC}/mcp"));
    assert_eq!(prm["authorization_servers"][0], PUBLIC);
    assert_eq!(prm["scopes_supported"][0], "memory");
    let asm = body_json(get(&h, "/.well-known/oauth-authorization-server").await).await;
    assert_eq!(asm["issuer"], PUBLIC);
    assert_eq!(asm["code_challenge_methods_supported"][0], "S256");
    assert_eq!(
        body_text(get(&h, "/").await).await,
        "stafett-mcp: connect your MCP client to /mcp"
    );
    assert_eq!(body_text(get(&h, "/healthz").await).await, "ok");
}

#[tokio::test]
async fn user_not_on_allowlist_is_refused_and_nothing_is_stored() {
    let h = harness("mallory@example.com").await;
    let client_id = register(&h.app).await;
    let resp = sign_in(&h, &client_id, VERIFIER).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert!(resp.headers().get(header::LOCATION).is_none());
    assert!(body_text(resp).await.contains("is not allowed"));
    assert_nothing_stored(&h, &["mallory@example.com"]);
}

#[tokio::test]
async fn microsoft_callback_state_is_single_use() {
    let h = harness("jane@example.com").await;
    let client_id = register(&h.app).await;
    let (location, cookie) = go_to_microsoft(&h, &client_id, VERIFIER).await;
    let uri = format!(
        "/callback?code=ms-code&state={}",
        query(&location, "state").unwrap()
    );
    let resp = get_with_cookie(&h, &uri, &cookie).await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let resp = get_with_cookie(&h, &uri, &cookie).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let resp = get_with_cookie(&h, "/callback?code=x&state=unknown", &cookie).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn unregistered_redirect_uri_never_redirects() {
    let h = harness("jane@example.com").await;
    let client_id = register(&h.app).await;
    let uri = format!(
        "/authorize?response_type=code&client_id={}&redirect_uri={}&code_challenge=abc&code_challenge_method=S256",
        urlenc(&client_id),
        urlenc("http://localhost:9999/other")
    );
    let resp = get(&h, &uri).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(resp.headers().get(header::LOCATION).is_none());
}

// ---------------------------------------------------------------------------
// Consent page and one-browser cookies
// ---------------------------------------------------------------------------

#[tokio::test]
async fn authorize_shows_a_consent_page_naming_the_client_and_host() {
    let h = harness("jane@example.com").await;
    let client_id = register_named(&h.app, "Sneaky <b>App</b>").await;
    let resp = get(&h, &authorize_uri(&client_id, VERIFIER)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp.headers().get(header::LOCATION).is_none());
    let set_cookie = resp.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .to_string();
    assert!(set_cookie.starts_with("stafett_authorize="), "{set_cookie}");
    assert!(set_cookie.contains("HttpOnly"), "{set_cookie}");
    assert!(set_cookie.contains("SameSite=Lax"), "{set_cookie}");
    assert!(set_cookie.contains("Max-Age=600"), "{set_cookie}");
    assert!(set_cookie.contains("Path=/authorize"), "{set_cookie}");
    let headers = resp.headers().clone();
    assert_eq!(
        headers[header::CONTENT_SECURITY_POLICY],
        crate::oauth::pages::CONTENT_SECURITY_POLICY
    );
    assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let page = body_text(resp).await;
    assert!(
        page.contains("Sign in to Stafett for Sneaky &lt;b&gt;App&lt;/b&gt; at localhost?"),
        "{page}"
    );
    assert!(page.contains("Continue only if you started this from that app."));
    assert!(
        page.contains(&format!("{PUBLIC}/authorize/go?state=")),
        "{page}"
    );
}

#[tokio::test]
async fn authorize_go_needs_the_consent_cookie() {
    let h = harness("jane@example.com").await;
    let client_id = register(&h.app).await;
    let (go, cookie) = consent(&h, &client_id, VERIFIER).await;
    let key = query(&format!("{PUBLIC}{go}"), "state").unwrap();

    // Handed the Continue URL directly, never having seen the page.
    let resp = get(&h, &go).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(resp.headers().get(header::LOCATION).is_none());
    let resp = get_with_cookie(&h, &go, "stafett_authorize=guess").await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(resp.headers().get(header::LOCATION).is_none());
    // The callback cookie name does not stand in for it.
    let other = cookie.replacen("stafett_authorize", "stafett_callback", 1);
    let resp = get_with_cookie(&h, &go, &other).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let resp = get_with_cookie(&h, &go, &cookie).await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let location = resp.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        location.starts_with(&h.microsoft.server.uri()),
        "{location}"
    );
    assert_eq!(query(&location, "state").as_deref(), Some(key.as_str()));
    let pending = h.state.peek_pending(&key).expect("still pending");
    assert_eq!(
        query(&location, "code_challenge").unwrap(),
        pkce_challenge(&pending.microsoft_verifier)
    );
    assert_eq!(
        query(&location, "nonce").unwrap(),
        pending.microsoft_nonce,
        "the ID token must echo the flow's nonce"
    );

    for uri in ["/authorize/go", "/authorize/go?state=nope"] {
        let resp = get_with_cookie(&h, uri, &cookie).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{uri}");
        assert!(resp.headers().get(header::LOCATION).is_none(), "{uri}");
    }
}

#[tokio::test]
async fn a_sign_in_finished_in_another_browser_stores_nothing_and_issues_no_code() {
    let h = harness("jane@example.com").await;
    let client_id = register(&h.app).await;
    let (go, cookie) = consent(&h, &client_id, VERIFIER).await;
    let resp = get_with_cookie(&h, &go, &cookie).await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let set = resp.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(set.contains("Path=/callback"), "{set}");
    assert!(set.contains("HttpOnly"), "{set}");
    assert!(set.contains("SameSite=Lax"), "{set}");
    let location = resp.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .to_string();
    let callback_cookie = set_cookie(&resp);
    let nonce = query(&location, "nonce").unwrap();
    h.microsoft
        .will_answer(Some(h.microsoft.id_token(
            "jane@example.com",
            TENANT,
            &oid_for("jane@example.com"),
            &nonce,
        )))
        .await;
    let ms_state = query(&location, "state").unwrap();

    // The victim's browser has no cookie for this flow...
    let resp = get(&h, &format!("/callback?code=ms-code&state={ms_state}")).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(
        resp.headers().get(header::LOCATION).is_none(),
        "never redirects to the (possibly hostile) client"
    );
    assert!(body_text(resp).await.contains("different browser"));
    assert_nothing_stored(&h, &["jane@example.com"]);

    // ...and the state was consumed, so even the starter can't finish it now.
    let resp = get_with_cookie(
        &h,
        &format!("/callback?code=ms-code&state={ms_state}"),
        &callback_cookie,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_nothing_stored(&h, &["jane@example.com"]);

    // A guessed cookie is no better than none.
    let (location, _) = go_to_microsoft(&h, &client_id, VERIFIER).await;
    let ms_state = query(&location, "state").unwrap();
    let resp = get_with_cookie(
        &h,
        &format!("/callback?code=ms-code&state={ms_state}"),
        "stafett_callback=guess",
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_nothing_stored(&h, &["jane@example.com"]);
}

#[tokio::test]
async fn a_callback_for_a_flow_that_never_went_through_continue_is_refused() {
    let h = harness("jane@example.com").await;
    let client_id = register(&h.app).await;
    let (go, _) = consent(&h, &client_id, VERIFIER).await;
    let key = query(&format!("{PUBLIC}{go}"), "state").unwrap();
    let resp = get_with_cookie(
        &h,
        &format!("/callback?code=x&state={key}"),
        "stafett_callback=",
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_nothing_stored(&h, &["jane@example.com"]);
}

#[tokio::test]
async fn a_microsoft_error_goes_back_to_the_client_without_its_text_in_the_log() {
    let (logs, _guard) = crate::test_support::LogCapture::start();
    let h = harness("jane@example.com").await;
    let client_id = register(&h.app).await;
    let (location, cookie) = go_to_microsoft(&h, &client_id, VERIFIER).await;
    let ms_state = query(&location, "state").unwrap();
    let resp = get_with_cookie(
        &h,
        &format!(
            "/callback?state={ms_state}&error=access_denied%20secret-text&error_description=jane%40example.com"
        ),
        &cookie,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let to = resp.headers()[header::LOCATION].to_str().unwrap();
    assert!(to.starts_with(CLIENT_REDIRECT), "{to}");
    assert_eq!(query(to, "error").as_deref(), Some("access_denied"));
    assert_eq!(query(to, "state").as_deref(), Some("client-state"));
    let logged = logs.text();
    assert!(!logged.contains("secret-text"), "{logged}");
    crate::test_support::assert_no_address("log", &logged);
}

// ---------------------------------------------------------------------------
// Identity: principal name only, pinned to tid + oid
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sign_in_with_a_different_object_id_than_the_pinned_one_is_refused() {
    let h = harness_with("jane@example.com", "oid-impostor").await;
    let users = UserStore::new(h.secrets.clone());
    let rec = UserRecord {
        identity: Some(identity_for("jane@example.com")),
        ..UserRecord::new("jane@example.com")
    };
    users.save(&rec).await.unwrap();
    let client_id = register(&h.app).await;
    let resp = sign_in(&h, &client_id, VERIFIER).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert!(resp.headers().get(header::LOCATION).is_none());
    assert!(
        body_text(resp)
            .await
            .contains("could not verify the Microsoft account")
    );
    assert_eq!(users.load("jane@example.com").await.unwrap().unwrap(), rec);
}

#[tokio::test]
async fn the_same_identity_signs_in_again() {
    let h = harness("jane@example.com").await;
    sign_in_and_redeem(&h).await;
    let (_, access, _) = sign_in_and_redeem_as(&h, "second").await;
    assert_eq!(mcp_initialize(&h.app, Some(&access)).await, StatusCode::OK);
}

/// Each of these answers from Microsoft's token endpoint is refused with
/// the same page, and nothing is stored.
#[tokio::test]
async fn sign_in_without_a_valid_id_token_is_refused() {
    let h = harness("jane@example.com").await;
    let client_id = register(&h.app).await;
    let now = chrono::Utc::now().timestamp();
    let iss = format!("{}/{TENANT}/v2.0", h.microsoft.server.uri());
    let claims = move |nonce: &str| {
        serde_json::json!({
            "iss": iss.clone(),
            "aud": crate::test_support::TEST_CLIENT_ID,
            "tid": TENANT, "oid": "oid-jane@example.com", "nonce": nonce,
            "preferred_username": "jane@example.com",
            "exp": now + 3600, "iat": now,
        })
    };
    type Answer = Box<dyn Fn(&str) -> Option<String>>;
    let tweak = |f: fn(&mut serde_json::Value), kid: &'static str| -> Answer {
        let claims = claims.clone();
        Box::new(move |nonce: &str| {
            let mut c = claims(nonce);
            f(&mut c);
            Some(crate::test_support::ms_id_token(c, kid))
        })
    };
    let answers: Vec<(&str, Answer)> = vec![
        ("no id_token", Box::new(|_: &str| None)),
        (
            "forged signature",
            Box::new({
                let claims = claims.clone();
                move |nonce: &str| Some(forged_id_token(claims(nonce)))
            }),
        ),
        ("unknown key", tweak(|_| {}, "nope")),
        (
            "wrong audience",
            tweak(|c| c["aud"] = "someone-else".into(), "k1"),
        ),
        (
            "wrong nonce",
            tweak(|c| c["nonce"] = "other-nonce".into(), "k1"),
        ),
        (
            "issuer of another tenant",
            tweak(
                |c| {
                    let iss = c["iss"].as_str().unwrap().replace(TENANT, "tenant-2");
                    c["iss"] = iss.into();
                },
                "k1",
            ),
        ),
        (
            "expired",
            tweak(
                |c| c["exp"] = (chrono::Utc::now().timestamp() - 3600).into(),
                "k1",
            ),
        ),
        (
            "no oid",
            tweak(|c| c["oid"] = serde_json::Value::Null, "k1"),
        ),
        (
            "no principal name",
            tweak(
                |c| {
                    c.as_object_mut().unwrap().remove("preferred_username");
                },
                "k1",
            ),
        ),
    ];
    for (what, answer) in answers {
        let (location, cookie) = go_to_microsoft(&h, &client_id, VERIFIER).await;
        let nonce = query(&location, "nonce").unwrap();
        h.microsoft.will_answer(answer(&nonce)).await;
        let ms_state = query(&location, "state").unwrap();
        let resp = get_with_cookie(
            &h,
            &format!("/callback?code=ms-code&state={ms_state}"),
            &cookie,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{what}");
        assert!(resp.headers().get(header::LOCATION).is_none(), "{what}");
        assert!(
            body_text(resp)
                .await
                .contains("could not verify the Microsoft account"),
            "{what}"
        );
        assert_nothing_stored(&h, &["jane@example.com"]);
    }
}

// ---------------------------------------------------------------------------
// Redirect allowlist, no redirect before consent
// ---------------------------------------------------------------------------

#[tokio::test]
async fn register_accepts_only_allowlisted_redirect_hosts() {
    let h = harness("jane@example.com").await;
    for ok in [
        "https://claude.ai/api/mcp/auth_callback",
        "https://chatgpt.com/connector_platform_oauth_redirect",
        "http://127.0.0.1:33418/callback",
        "http://[::1]:9000/cb",
    ] {
        let (status, body) = register_uris(&h.app, &[ok]).await;
        assert_eq!(status, StatusCode::CREATED, "{ok}: {body}");
    }
    for bad in [
        "https://evil.example/cb",
        "https://claude.ai.evil.example/cb",
        "http://claude.ai/cb",
    ] {
        let (status, body) = register_uris(&h.app, &[CLIENT_REDIRECT, bad]).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(body["error"], "invalid_redirect_uri");
    }
}

#[tokio::test]
async fn a_client_registered_before_the_allowlist_cannot_authorize() {
    let h = harness("jane@example.com").await;
    let evil = "https://evil.example/cb";
    let client_id = h
        .state
        .signer
        .issue_client(vec![evil.into()], Some("Old".into()))
        .unwrap();
    let uri = format!(
        "/authorize?response_type=code&client_id={}&redirect_uri={}&state=s&code_challenge=abc&code_challenge_method=S256",
        urlenc(&client_id),
        urlenc(evil)
    );
    let resp = get(&h, &uri).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(resp.headers().get(header::LOCATION).is_none());
    assert!(resp.headers().get(header::SET_COOKIE).is_none());
    assert!(body_text(resp).await.contains("not allowed"));
}

#[tokio::test]
async fn authorize_errors_render_a_page_instead_of_redirecting() {
    let h = harness("jane@example.com").await;
    let client_id = register(&h.app).await;
    let base = format!(
        "/authorize?client_id={}&redirect_uri={}&state=s",
        urlenc(&client_id),
        urlenc(CLIENT_REDIRECT)
    );
    for rest in [
        "&response_type=token&code_challenge=abc&code_challenge_method=S256",
        "&response_type=code",
        "&response_type=code&code_challenge=abc",
        "&response_type=code&code_challenge=abc&code_challenge_method=plain",
        "&response_type=code&code_challenge=abc&code_challenge_method=S256&resource=https%3A%2F%2Fevil.test%2Fmcp",
    ] {
        let resp = get(&h, &format!("{base}{rest}")).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{rest}");
        assert!(resp.headers().get(header::LOCATION).is_none(), "{rest}");
        assert_eq!(
            resp.headers()[header::CONTENT_SECURITY_POLICY],
            crate::oauth::pages::CONTENT_SECURITY_POLICY,
            "{rest}"
        );
    }
}

// ---------------------------------------------------------------------------
// Refresh tokens and generations
// ---------------------------------------------------------------------------

fn refresh_jti(h: &Harness, token: &str) -> String {
    h.state.signer.verify_refresh(token).unwrap().jti
}

#[tokio::test]
async fn refresh_tokens_rotate_and_a_reused_one_revokes_that_clients_chain() {
    let h = harness("jane@example.com").await;
    let (client_id, _, r1) = sign_in_and_redeem(&h).await;
    let (other_client, _, other_refresh) = sign_in_and_redeem_as(&h, "other app").await;

    let (status, body) = refresh_grant(&h, &client_id, &r1).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let r2 = body["refresh_token"].as_str().unwrap().to_string();
    assert_ne!(refresh_jti(&h, &r1), refresh_jti(&h, &r2), "rotated");
    let (status, body) = refresh_grant(&h, &client_id, &r2).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let r3 = body["refresh_token"].as_str().unwrap().to_string();

    // r1 is two rotations old: someone else has a copy of it.
    let (status, body) = refresh_grant(&h, &client_id, &r1).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid_grant");
    assert!(body.get("access_token").is_none());

    // That client's chain is gone, the legitimate token included...
    let (status, body) = refresh_grant(&h, &client_id, &r3).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    // ...but the other client goes on, and nobody was signed out.
    let rec = UserStore::new(h.secrets.clone())
        .load("jane@example.com")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rec.token_generation, 0);
    let (status, body) = refresh_grant(&h, &other_client, &other_refresh).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn the_same_refresh_sent_twice_at_once_continues_one_chain() {
    let h = harness("jane@example.com").await;
    let (client_id, _, r1) = sign_in_and_redeem(&h).await;
    let (a, b) = tokio::join!(
        refresh_grant(&h, &client_id, &r1),
        refresh_grant(&h, &client_id, &r1)
    );
    assert_eq!(a.0, StatusCode::OK, "{}", a.1);
    assert_eq!(b.0, StatusCode::OK, "{}", b.1);
    let (ra, rb) = (
        a.1["refresh_token"].as_str().unwrap().to_string(),
        b.1["refresh_token"].as_str().unwrap().to_string(),
    );
    assert_eq!(refresh_jti(&h, &ra), refresh_jti(&h, &rb));
    let (status, body) = refresh_grant(&h, &client_id, &rb).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test(flavor = "current_thread")]
async fn a_refresh_the_store_cannot_record_keeps_the_presented_token_current() {
    let (logs, _guard) = crate::test_support::LogCapture::start();
    let h = harness("jane@example.com").await;
    let (client_id, _, r1) = sign_in_and_redeem(&h).await;
    h.flaky
        .fail_writes_to(Some(user_secret_name("jane@example.com")));
    let (status, body) = refresh_grant(&h, &client_id, &r1).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(body.get("refresh_token").is_none());
    h.flaky.fail_writes_to(None);
    let (status, body) = refresh_grant(&h, &client_id, &r1).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let logged = logs.text();
    assert!(logged.contains("saving refresh chain"), "{logged}");
    crate::test_support::assert_no_address("log", &logged);
}

#[tokio::test]
async fn a_signed_out_generation_refuses_old_tokens() {
    let h = harness("jane@example.com").await;
    let (client_id, access, refresh) = sign_in_and_redeem(&h).await;
    assert_eq!(mcp_initialize(&h.app, Some(&access)).await, StatusCode::OK);

    // Signing out everywhere: the record's generation moves on.
    let users = UserStore::new(h.secrets.clone());
    let mut rec = users.load("jane@example.com").await.unwrap().unwrap();
    rec.token_generation = 1;
    users.save(&rec).await.unwrap();
    h.state.set_generation("jane@example.com", 1);

    assert_eq!(
        mcp_initialize(&h.app, Some(&access)).await,
        StatusCode::UNAUTHORIZED
    );
    let (status, body) = refresh_grant(&h, &client_id, &refresh).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error_description"], "session was signed out");

    // A fresh sign-in gets tokens of the new generation, which work.
    let (client_id, access, refresh) = sign_in_and_redeem_as(&h, "again").await;
    assert_eq!(mcp_initialize(&h.app, Some(&access)).await, StatusCode::OK);
    let (status, body) = refresh_grant(&h, &client_id, &refresh).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn token_generation_lookups_fail_closed_while_the_store_is_down() {
    let h = harness("jane@example.com").await;
    let anna = "anna@example.com";
    let client_id = register(&h.app).await;
    let access = h.state.signer.issue_access(anna, "memory", 0).unwrap();
    let refresh = h.state.signer.issue_refresh(anna, &client_id, 0).unwrap();
    let code = h
        .state
        .signer
        .issue_code(anna, &client_id, CLIENT_REDIRECT, &pkce_challenge(VERIFIER))
        .unwrap();
    let form = code_form(&client_id, &code, VERIFIER);

    h.flaky.fail_reads(true);
    assert_eq!(
        mcp_initialize(&h.app, Some(&access)).await,
        StatusCode::UNAUTHORIZED,
        "no token is accepted while the generation is unknown"
    );
    for (status, body) in [
        refresh_grant(&h, &client_id, &refresh).await,
        redeem(&h.app, &form).await,
    ] {
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(body["error"], "temporarily_unavailable");
        assert!(body.get("access_token").is_none());
    }

    // Recovered: everything works, the code included (it wasn't burnt).
    h.flaky.fail_reads(false);
    assert_eq!(mcp_initialize(&h.app, Some(&access)).await, StatusCode::OK);
    let (status, body) = redeem(&h.app, &form).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn a_token_for_an_address_no_longer_allowlisted_is_refused() {
    let h = harness("jane@example.com").await;
    let access = h
        .state
        .signer
        .issue_access("mallory@example.com", "memory", 0)
        .unwrap();
    assert_eq!(
        mcp_initialize(&h.app, Some(&access)).await,
        StatusCode::UNAUTHORIZED
    );
}

// ---------------------------------------------------------------------------
// CORS, logging, MCP over HTTP
// ---------------------------------------------------------------------------

#[tokio::test]
async fn mcp_and_discovery_answer_browsers_cross_origin_but_consent_pages_do_not() {
    let h = harness("jane@example.com").await;
    let send = |req: Request<Body>| {
        let app = h.app.clone();
        async move { app.oneshot(req).await.unwrap() }
    };
    let pre = send(
        Request::builder()
            .method("OPTIONS")
            .uri("/mcp")
            .header(header::ORIGIN, "https://claude.ai")
            .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
            .header(
                header::ACCESS_CONTROL_REQUEST_HEADERS,
                "authorization,content-type",
            )
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert!(pre.status().is_success(), "{}", pre.status());
    assert_eq!(pre.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
    let challenge = send(
        Request::post("/mcp")
            .header(header::ORIGIN, "https://claude.ai")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(challenge.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        challenge.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN],
        "*"
    );
    let www = challenge.headers()[header::WWW_AUTHENTICATE]
        .to_str()
        .unwrap();
    assert!(
        www.contains(&format!(
            "{PUBLIC}/.well-known/oauth-protected-resource/mcp"
        )),
        "{www}"
    );
    let exposed = challenge.headers()[header::ACCESS_CONTROL_EXPOSE_HEADERS]
        .to_str()
        .unwrap()
        .to_ascii_lowercase();
    assert!(exposed.contains("www-authenticate"), "{exposed}");
    let discovery = send(
        Request::get("/.well-known/oauth-protected-resource/mcp")
            .header(header::ORIGIN, "https://claude.ai")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(
        discovery.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN],
        "*"
    );
    let page = send(
        Request::get("/authorize/go?state=x")
            .header(header::ORIGIN, "https://evil.example")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert!(
        page.headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .is_none()
    );
}

#[tokio::test]
async fn alternate_hosts_are_accepted() {
    let mut server = TestServer::new().await;
    let state = std::sync::Arc::get_mut(&mut server.state).unwrap();
    state.config.alt_hosts = vec!["alt.test".into()];
    let app = build_router(server.state.clone(), CancellationToken::new());
    let access = server
        .state
        .signer
        .issue_access("jane@example.com", "memory", 0)
        .unwrap();
    assert_eq!(
        mcp_initialize_with_host(&app, Some(&access), "alt.test").await,
        StatusCode::OK
    );
    let blocked = mcp_initialize_with_host(&app, Some(&access), "evil.test").await;
    assert!(blocked.is_client_error(), "{blocked}");
}

#[tokio::test]
async fn http_request_log_lines_name_the_route_template_and_no_secrets() {
    let (logs, _guard) = crate::test_support::LogCapture::start();
    let h = harness("jane@example.com").await;

    assert_eq!(get(&h, "/healthz").await.status(), StatusCode::OK);
    let _ = get(&h, "/made-up/secret-token-1").await;
    let _ = get(&h, "/authorize?client_id=secret-token-2").await;
    let _ = get(&h, "/callback?code=secret-token-3&state=s").await;
    assert_eq!(mcp_initialize(&h.app, None).await, StatusCode::UNAUTHORIZED);

    let logged = logs.text();
    let lines: Vec<&str> = logged
        .lines()
        .filter(|l| l.contains("http_request"))
        .collect();
    assert_eq!(lines.len(), 5, "{logged}");
    assert!(lines[0].contains("route=/healthz "), "{}", lines[0]);
    assert!(lines[0].contains("status=200"), "{}", lines[0]);
    assert!(lines[0].contains("latency_ms"), "{}", lines[0]);
    assert!(lines[1].contains("<unmatched>"), "{}", lines[1]);
    assert!(lines[2].contains("route=/authorize "), "{}", lines[2]);
    assert!(lines[3].contains("route=/callback "), "{}", lines[3]);
    assert!(lines[4].contains("route=/mcp"), "{}", lines[4]);
    assert!(!logged.contains("secret-token"), "{logged}");
    assert!(!logged.contains("made-up"), "{logged}");
}

/// One MCP request over HTTP, without a session.
async fn mcp_request(
    app: &Router,
    bearer: &str,
    version: &str,
    method: &str,
    mut params: serde_json::Value,
) -> (StatusCode, bool, serde_json::Value) {
    let mut req = Request::post("/mcp")
        .header(header::HOST, "localhost:8080")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream")
        .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
        .header("mcp-protocol-version", version);
    if version == "2026-07-28" {
        params["_meta"] = serde_json::json!({
            "io.modelcontextprotocol/protocolVersion": version,
            "io.modelcontextprotocol/clientInfo": {"name": "t", "version": "0"},
            "io.modelcontextprotocol/clientCapabilities": {},
        });
        req = req.header("mcp-method", method);
        if let Some(name) = params["name"].as_str()
            && method == "tools/call"
        {
            req = req.header("mcp-name", name);
        }
    }
    let body = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    let resp = app
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let session = resp.headers().contains_key("mcp-session-id");
    let text = body_text(resp).await;
    let json = text
        .lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .chain([text.as_str()])
        .find_map(|l| serde_json::from_str(l.trim()).ok())
        .unwrap_or_default();
    (status, session, json)
}

#[tokio::test]
async fn every_protocol_version_works_without_a_session() {
    let h = harness("jane@example.com").await;
    let (_, access, _) = sign_in_and_redeem(&h).await;
    for version in ["2025-03-26", "2025-06-18", "2025-11-25", "2026-07-28"] {
        if version != "2026-07-28" {
            let params = serde_json::json!({
                "protocolVersion": version, "capabilities": {},
                "clientInfo": {"name": "t", "version": "0"}
            });
            let (status, session, v) =
                mcp_request(&h.app, &access, version, "initialize", params).await;
            assert_eq!(status, StatusCode::OK, "{version}");
            assert!(!session, "{version}: no session to lose on a deploy");
            assert_eq!(v["result"]["protocolVersion"], version);
        }
        let (status, _, v) = mcp_request(
            &h.app,
            &access,
            version,
            "tools/list",
            serde_json::json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{version}: {v}");
        assert_eq!(
            v["result"]["tools"].as_array().unwrap().len(),
            stafett_engine::ops::all().len(),
            "{version}"
        );
        let call = serde_json::json!({
            "name": "checkin",
            "arguments": {"intent": "test", "harness": "Claude Code"}
        });
        let (status, _, v) = mcp_request(&h.app, &access, version, "tools/call", call).await;
        assert_eq!(status, StatusCode::OK, "{version}: {v}");
        assert!(
            v["result"]["content"][0]["text"].as_str().is_some(),
            "{version}: {v}"
        );
        assert_ne!(v["result"]["isError"], true, "{version}: {v}");
    }
}
