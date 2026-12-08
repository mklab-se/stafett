//! Test-only helpers shared across modules: secret stores that fail on
//! demand, an in-memory capture of this thread's tracing output, a mocked
//! Microsoft (token endpoint and signing keys), and a ready server state.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow};
use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use tracing_subscriber::fmt::MakeWriter;
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::secrets::{SecretStore, SharedSecrets};

/// Fails every call with an error that names the secret and spells out the
/// address it was derived from, the worst case for log leakage.
pub struct FailingSecrets;

#[async_trait]
impl SecretStore for FailingSecrets {
    async fn get(&self, name: &str) -> Result<Option<String>> {
        Err(anyhow!(
            "reading secret {name} (jane@example.com): vault unavailable"
        ))
    }
    async fn set(&self, name: &str, _value: &str) -> Result<()> {
        Err(anyhow!(
            "writing secret {name} (jane@example.com): vault unavailable"
        ))
    }
}

/// Passes through to `inner` until told to fail: every read while
/// `fail_reads` is set, and writes to the one secret named in `fail_writes_to`.
pub struct FlakySecrets {
    inner: SharedSecrets,
    fail_reads: AtomicBool,
    fail_writes_to: Mutex<Option<String>>,
}

impl FlakySecrets {
    pub fn new(inner: SharedSecrets) -> Arc<Self> {
        Arc::new(Self {
            inner,
            fail_reads: AtomicBool::new(false),
            fail_writes_to: Mutex::new(None),
        })
    }

    pub fn fail_reads(&self, fail: bool) {
        self.fail_reads.store(fail, Ordering::SeqCst);
    }

    pub fn fail_writes_to(&self, name: Option<String>) {
        *self.fail_writes_to.lock().unwrap() = name;
    }
}

#[async_trait]
impl SecretStore for FlakySecrets {
    async fn get(&self, name: &str) -> Result<Option<String>> {
        if self.fail_reads.load(Ordering::SeqCst) {
            return FailingSecrets.get(name).await;
        }
        self.inner.get(name).await
    }
    async fn set(&self, name: &str, value: &str) -> Result<()> {
        if self.fail_writes_to.lock().unwrap().as_deref() == Some(name) {
            return FailingSecrets.set(name, value).await;
        }
        self.inner.set(name, value).await
    }
}

/// Everything logged on this thread while the guard lives. Use from a
/// current-thread `#[tokio::test]` so every poll runs under the guard.
#[derive(Clone, Default)]
pub struct LogCapture(Arc<Mutex<Vec<u8>>>);

/// Serialises every test that installs a tracing subscriber, so two
/// captures never interleave.
static LOG_LOCK: Mutex<()> = Mutex::new(());

/// Keeps one dispatcher registered with `tracing` for the whole test
/// process, so callsite interest is computed from registered subscribers
/// (which enable everything) rather than cached as "never" by a test thread
/// without one.
fn keep_registry_populated() {
    static KEEP_ALIVE: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    KEEP_ALIVE.get_or_init(|| {
        let sink = tracing_subscriber::fmt()
            .with_writer(std::io::sink)
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .finish();
        std::mem::forget(tracing::Dispatch::new(sink));
    });
}

/// Keeps a captured subscriber installed (and the [`LOG_LOCK`] held) until
/// dropped. Field order matters: the subscriber guard drops first.
pub struct LogGuard {
    _subscriber: tracing::subscriber::DefaultGuard,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl LogCapture {
    pub fn start() -> (Self, LogGuard) {
        let capture = Self::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .finish();
        let guard = Self::install(subscriber);
        (capture, guard)
    }

    pub fn install<S>(subscriber: S) -> LogGuard
    where
        S: tracing::Subscriber + Send + Sync + 'static,
    {
        let lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        keep_registry_populated();
        let subscriber = tracing::subscriber::set_default(subscriber);
        LogGuard {
            _subscriber: subscriber,
            _lock: lock,
        }
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

impl std::io::Write for LogCapture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for LogCapture {
    type Writer = LogCapture;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Asserts no part of `jane@example.com` appears in `text`.
pub fn assert_no_address(what: &str, text: &str) {
    for part in ["jane", "example"] {
        assert!(!text.contains(part), "{what} leaks `{part}`: {text}");
    }
}

// ---------------------------------------------------------------------------
// A mocked Microsoft
// ---------------------------------------------------------------------------

/// A 2048-bit RSA key (PKCS#1 DER, base64), generated for these tests only:
/// it signs the mocked Microsoft's ID tokens.
const TEST_RSA_DER: &str = "MIIEowIBAAKCAQEApt+IM5Q99YG4WRxQKqTXljXT3YuSAab5XOsmN/xkXfyBXQx59FVgcI5rQDPq/mpiTmpQtjPmBhTaCQC+SpS0PRy868IA5ftE7eCKTOEsUQ+zOnKa2To+9m3bk3GrGrWOrXTJfWkDTzxGvxJw4S0nIvC4ML57KVH1z4OHqdnBXd7Hk1/FAKc5809L7wwqYSMgC0rvS97vGUYwVFd+zqX+w5VHaGEUxRuLDDp/3d3u0RRf3dKQVkC8ituHxGGzptMO5KThzXcZ/PXmkuX6ZZPXJAWJUgJ9g2jhj1K+HHH5NYb7jKH+E3g0ONRlv3dD4OQ9imzurlQxG6JmGx65zJfoAQIDAQABAoIBAAKwv6zKNvIEfoUER3gaioXH1iPAJnFboHFasrXsHi+kPK8z/mrdrgV+jFTfiWpC65UVUnoPjeW69BV5UzgXW+0Qz6xy5yoOEitOJ5ir+DeR29tFQgEe1ulI9eVzi5VNiFB8XavFk8m1IHRf7x04ScVe0W9qwMhWo5KODbPDuKIDaPQhKW2ZwWo68xnctcOcqQP2dcex3+wsJomVFhNmcGKZkpxs4H74QdkvV0Rcz/urSR5fI470Z2Sv9E2UONzcNGMUnxPvqxPRow+Olmgll9gfNuq0mZxzW9+gCmKgw4rFbIC9ScZE9+bqaab79tw8Yx9LxlWriS+FrrXB1QkSmGECgYEA1P2504eeHtd73FgppO+GWtM/SAnk8Q0Dltbmj34WlirRLSnYvQih8gxv3L4QKPBbt5DSq67jiUPIovKaj1IpMI68fbvXnTEnT4aFPGODnuZ2cmS7kJ35VTFt/3+6L4psPFcE5PJeCidhXQa2wPa3vPWfqlDqotETKXUizvBVSDECgYEAyJHN59bQeA6fx7Q/IgAXg+y7fYxCOWUwlvNAIzJFgR5F4jehaFbeILDDG5wTGklxU60nKN0J1PpeRpobl0Xl/DArpWE+VF5dgRrwe+4DvpA5GcsFQEoFFASDQRmjXVxAFSY4CIyldu34RaZmuTKdzY1JKXwu3jMXGadGrlfxeNECgYAH891PX53wytzuEkCjzum2VHLlbrEkqva6WBXNv8h6HOkohYp5LGxXjE1U8afKz4atKPQkwufuBSDlrKdGuKufC4VQMIZRcTdlicFJyvFsKnC7vrUeJjfcDXds9cju4309F4awQbhvKp9BCPIj7FJZ9NXcVx8bqzDK+HuvPFwC0QKBgA289vafXy4qCkW6kex5RyMRLxJ9bffSd46PYOBITDx4316MYvDrqlFg6ixU93YAe9O4c4s4ALlm4NhDLAqjjgpFHmg4jfVndU4nkztZ5UXDSTX8EwMBTvG9EWR/JhJ6BCWutX3YbGkGCdBzgmvDDM4MlGtUBz3PEBEAxTWh7ndRAoGBAIQ7wT3eo7YC/EmD8CKbwkvRekHF9d+gxWt73/AMGNRsWOpe9m3Nk6psFyZ3GwSNG6M+NZn2Ne7o3n1cnY5LFb2NfXx//tnChJTypCAameN7Hb8yIDnmUCqcPg6xBrc4h4euKA5iXWJmghOMhml/52rsYIwSjnA/7pKJgwRDyDov";
/// Its public modulus (base64url) as published in the mocked JWKS.
const TEST_RSA_N: &str = "pt-IM5Q99YG4WRxQKqTXljXT3YuSAab5XOsmN_xkXfyBXQx59FVgcI5rQDPq_mpiTmpQtjPmBhTaCQC-SpS0PRy868IA5ftE7eCKTOEsUQ-zOnKa2To-9m3bk3GrGrWOrXTJfWkDTzxGvxJw4S0nIvC4ML57KVH1z4OHqdnBXd7Hk1_FAKc5809L7wwqYSMgC0rvS97vGUYwVFd-zqX-w5VHaGEUxRuLDDp_3d3u0RRf3dKQVkC8ituHxGGzptMO5KThzXcZ_PXmkuX6ZZPXJAWJUgJ9g2jhj1K-HHH5NYb7jKH-E3g0ONRlv3dD4OQ9imzurlQxG6JmGx65zJfoAQ";

/// `claims` as an RS256 ID token signed with the test key under `kid`.
pub fn ms_id_token(claims: serde_json::Value, kid: &str) -> String {
    let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
    header.kid = Some(kid.to_string());
    let der = STANDARD.decode(TEST_RSA_DER).unwrap();
    jsonwebtoken::encode(
        &header,
        &claims,
        &jsonwebtoken::EncodingKey::from_rsa_der(&der),
    )
    .unwrap()
}

/// A token whose payload is `claims` but whose signature belongs to other
/// claims: what a forger without the key can make.
pub fn forged_id_token(claims: serde_json::Value) -> String {
    let genuine = ms_id_token(serde_json::json!({ "sub": "someone" }), "k1");
    let parts: Vec<&str> = genuine.split('.').collect();
    format!(
        "{}.{}.{}",
        parts[0],
        URL_SAFE_NO_PAD.encode(claims.to_string()),
        parts[2]
    )
}

/// A wiremock standing in for `login.microsoftonline.com`: it publishes the
/// test key as `k1`. The token endpoint is mounted per flow (see
/// [`MockMicrosoft::will_sign_in`]), since the ID token must carry the
/// flow's nonce.
pub struct MockMicrosoft {
    pub server: MockServer,
}

impl MockMicrosoft {
    pub async fn start() -> Self {
        let server = MockServer::start().await;
        Self::mount_keys(&server).await;
        Self { server }
    }

    async fn mount_keys(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path_regex(r"^/[^/]+/discovery/v2\.0/keys$"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "keys": [
                    { "kid": "other", "kty": "RSA", "n": "AQAB", "e": "AQAB" },
                    { "kid": "k1", "kty": "RSA", "use": "sig", "n": TEST_RSA_N, "e": "AQAB" }
                ]
            })))
            .mount(server)
            .await;
    }

    /// The ID token Microsoft would issue to client `cid` for `upn` with
    /// object id `oid` in tenant `tid`, for a flow that sent `nonce`.
    pub fn id_token(&self, upn: &str, tid: &str, oid: &str, nonce: &str) -> String {
        ms_id_token(
            serde_json::json!({
                "iss": format!("{}/{tid}/v2.0", self.server.uri()),
                "aud": TEST_CLIENT_ID,
                "tid": tid,
                "oid": oid,
                "nonce": nonce,
                "preferred_username": upn,
                "exp": chrono::Utc::now().timestamp() + 3600,
                "iat": chrono::Utc::now().timestamp(),
            }),
            "k1",
        )
    }

    /// The next code redemption answers with `id_token` (none: no ID
    /// token at all), replacing any earlier answer.
    pub async fn will_answer(&self, id_token: Option<String>) {
        self.server.reset().await;
        Self::mount_keys(&self.server).await;
        let mut body = serde_json::json!({
            "access_token": "MS_AT", "token_type": "Bearer", "expires_in": 3600,
        });
        if let Some(t) = id_token {
            body["id_token"] = t.into();
        }
        Mock::given(method("POST"))
            .and(path("/common/oauth2/v2.0/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&self.server)
            .await;
    }
}

/// The Entra client id the test server signs in with.
pub const TEST_CLIENT_ID: &str = "cid";
pub const PUBLIC: &str = "http://localhost:8080";

// ---------------------------------------------------------------------------
// A ready server
// ---------------------------------------------------------------------------

/// An `AppState` over file secrets (behind [`FlakySecrets`]), memories in a
/// temp folder, the fake markitdown, and a [`MockMicrosoft`]; `jane@` and
/// `anna@example.com` are allowlisted.
pub struct TestServer {
    pub state: crate::state::SharedState,
    pub secrets: SharedSecrets,
    pub flaky: Arc<FlakySecrets>,
    pub microsoft: MockMicrosoft,
    pub dir: tempfile::TempDir,
}

impl TestServer {
    pub async fn new() -> Self {
        use crate::config::{Config, LogFormat, MemoryBackend, SecretsBackend};
        let microsoft = MockMicrosoft::start().await;
        let dir = tempfile::tempdir().unwrap();
        let secrets_dir = dir.path().join("secrets");
        let secrets: SharedSecrets =
            Arc::new(crate::secrets::FileSecrets::new(&secrets_dir).unwrap());
        let config = Config {
            port: 8080,
            public_url: url::Url::parse(PUBLIC).unwrap(),
            allowed_emails: ["jane@example.com", "anna@example.com"]
                .into_iter()
                .map(str::to_string)
                .collect(),
            microsoft_client_id: TEST_CLIENT_ID.into(),
            microsoft_tenant: None,
            secrets: SecretsBackend::File { dir: secrets_dir },
            memory: MemoryBackend::Dir(dir.path().join("memories")),
            alt_hosts: Vec::new(),
            log_format: LogFormat::Text,
            redirect_hosts: Vec::new(),
            ai: None,
            router_node: None,
            curator_node: None,
        };
        let key = crate::oauth::jwt::random_bytes(32);
        let signer = crate::oauth::jwt::Signer::new(&key, PUBLIC, format!("{PUBLIC}/mcp")).unwrap();
        let engines = crate::engine::Engines::new(
            crate::engine::Stores::Dir(dir.path().join("memories")),
            stafett_engine::Ai::none(),
            Some(Arc::new(crate::markitdown::Markitdown::new(
                crate::markitdown::tests::FAKE,
            ))),
        );
        let flaky = FlakySecrets::new(secrets.clone());
        let state = Arc::new(crate::state::AppState::new(
            config,
            signer,
            crate::microsoft::Microsoft::new(TEST_CLIENT_ID, microsoft.server.uri()),
            flaky.clone(),
            engines,
        ));
        Self {
            state,
            secrets,
            flaky,
            microsoft,
            dir,
        }
    }

    pub fn memory_dir(&self) -> std::path::PathBuf {
        self.dir.path().join("memories")
    }

    pub fn secrets_dir(&self) -> std::path::PathBuf {
        self.dir.path().join("secrets")
    }

    /// The MCP server as `/mcp` runs it.
    pub fn mcp(&self) -> stafett_engine::mcp::StafettServer<crate::engine::HttpSource> {
        stafett_engine::mcp::StafettServer::new(crate::engine::HttpSource {
            state: self.state.clone(),
        })
    }
}

/// Answers nothing; exists only so rmcp hands us a real `Peer`.
struct NoopServer;
impl rmcp::ServerHandler for NoopServer {}

/// A `RequestContext` whose extensions carry `http::request::Parts` with an
/// `AuthenticatedUser`, as the bearer middleware and rmcp's HTTP transport
/// produce for a real call. Must run inside a Tokio runtime.
pub fn request_context(email: &str) -> rmcp::service::RequestContext<rmcp::RoleServer> {
    use rmcp::model::{Extensions, NumberOrString};
    let (transport, _unused) = tokio::io::duplex(64);
    let running = rmcp::service::serve_directly(NoopServer, transport, None);
    let mut ctx =
        rmcp::service::RequestContext::new(NumberOrString::Number(1), running.peer().clone());
    let (mut parts, ()) = http::Request::builder().body(()).unwrap().into_parts();
    parts
        .extensions
        .insert(crate::oauth::bearer::AuthenticatedUser {
            email: email.to_ascii_lowercase(),
        });
    let mut extensions = Extensions::new();
    extensions.insert(parts);
    ctx.extensions = extensions;
    ctx
}
