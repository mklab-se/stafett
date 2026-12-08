//! One user's memories in an Azure Blob container, over the Blob REST API
//! with the server's managed identity: [`BlobStore`] implements
//! [`MemoryStore`] for the keys under `<user hash>/`.
//!
//! The user's folder is fixed when the store is built (from the bearer
//! identity, never from tool input), and every key is checked with
//! [`check_key`] before a URL is built from it, so a key can never leave
//! the folder. Writes are conditional on the blob's ETag, so two harnesses
//! writing at once can't overwrite each other.

use std::sync::Arc;

use async_trait::async_trait;
use reqwest::StatusCode;
use stafett_core::store::{Cond, MemoryStore, StoreError, Stored, check_key};
use url::Url;

/// The Blob service REST version every request asks for.
pub const BLOB_API_VERSION: &str = "2021-08-06";
/// The scope of a storage access token.
const STORAGE_SCOPE: &str = "https://storage.azure.com/.default";

/// Where bearer tokens for Blob storage come from.
#[async_trait]
pub trait StorageToken: Send + Sync {
    async fn token(&self) -> Result<String, String>;
}

/// The ambient Azure identity (managed identity on Azure, `az login`
/// locally); `azure_identity` caches and renews its tokens.
pub struct AzureToken(pub Arc<dyn azure_core::credentials::TokenCredential>);

#[async_trait]
impl StorageToken for AzureToken {
    async fn token(&self) -> Result<String, String> {
        self.0
            .get_token(&[STORAGE_SCOPE], None)
            .await
            .map(|t| t.token.secret().to_string())
            // The error names the identity endpoint, nothing secret, but
            // keep it short.
            .map_err(|_| "could not get a storage token".to_string())
    }
}

/// One user's memories: the blobs `<container>/<prefix>/<key>`.
pub struct BlobStore {
    http: reqwest::Client,
    container: Url,
    prefix: String,
    tokens: Arc<dyn StorageToken>,
}

impl BlobStore {
    /// `container` is the container URL without a trailing slash;
    /// `user_prefix` the user's folder (a hash, so `[0-9a-f]` only).
    pub fn new(
        http: reqwest::Client,
        container: Url,
        user_prefix: &str,
        tokens: Arc<dyn StorageToken>,
    ) -> Result<Self, StoreError> {
        check_key(user_prefix)?;
        if user_prefix.contains('/') {
            return Err(StoreError::BadKey(user_prefix.to_string()));
        }
        Ok(Self {
            http,
            container,
            prefix: user_prefix.to_string(),
            tokens,
        })
    }

    fn blob_url(&self, key: &str) -> Result<Url, StoreError> {
        check_key(key)?;
        // Keys are `[a-z0-9-_./]` only: nothing to escape.
        format!(
            "{}/{}/{key}",
            self.container.as_str().trim_end_matches('/'),
            self.prefix
        )
        .parse()
        .map_err(|_| StoreError::BadKey(key.chars().take(80).collect()))
    }

    async fn request(
        &self,
        method: reqwest::Method,
        url: Url,
    ) -> Result<reqwest::RequestBuilder, StoreError> {
        let token = self.tokens.token().await.map_err(StoreError::Other)?;
        Ok(self
            .http
            .request(method, url)
            .bearer_auth(token)
            .header("x-ms-version", BLOB_API_VERSION))
    }
}

fn unavailable(what: &str, status: Option<StatusCode>) -> StoreError {
    StoreError::Other(match status {
        Some(s) => format!("blob storage answered {} to {what}", s.as_u16()),
        None => format!("blob storage could not be reached for {what}"),
    })
}

fn etag(resp: &reqwest::Response) -> Result<String, StoreError> {
    resp.headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .ok_or_else(|| StoreError::Other("blob storage sent no ETag".into()))
}

/// A list prefix: `""` or key characters, no `..` segment.
fn check_prefix(prefix: &str) -> Result<(), StoreError> {
    let ok = prefix.len() <= 200
        && prefix.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.' | b'/')
        })
        && !prefix.starts_with('/')
        && !prefix.split('/').any(|s| s == "..");
    if ok {
        Ok(())
    } else {
        Err(StoreError::BadKey(prefix.chars().take(80).collect()))
    }
}

/// The text of every `<tag>...</tag>` in `xml`, unescaped.
fn elements<'a>(xml: &'a str, tag: &str) -> Vec<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut out = Vec::new();
    let mut rest: &'a str = xml;
    while let Some(start) = rest.find(&open) {
        let after = &rest[start + open.len()..];
        let Some(end) = after.find(&close) else {
            break;
        };
        out.push(unescape(&after[..end]));
        rest = &after[end + close.len()..];
    }
    out
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn content_type(key: &str) -> &'static str {
    if key.ends_with(".md") {
        "text/markdown; charset=utf-8"
    } else if key.ends_with(".json") {
        "application/json"
    } else {
        "application/octet-stream"
    }
}

/// Most list pages followed for one `list` call (5000 blobs each).
const MAX_LIST_PAGES: usize = 100;

#[async_trait]
impl MemoryStore for BlobStore {
    async fn list(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        check_prefix(prefix)?;
        let folder = format!("{}/", self.prefix);
        let mut keys = Vec::new();
        let mut marker: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let mut url = self.container.clone();
            {
                let mut q = url.query_pairs_mut();
                q.append_pair("restype", "container")
                    .append_pair("comp", "list")
                    .append_pair("prefix", &format!("{folder}{prefix}"));
                if let Some(m) = &marker {
                    q.append_pair("marker", m);
                }
            }
            let resp = self
                .request(reqwest::Method::GET, url)
                .await?
                .send()
                .await
                .map_err(|e| unavailable("a list", e.status()))?;
            if resp.status() != StatusCode::OK {
                return Err(unavailable("a list", Some(resp.status())));
            }
            let xml = resp.text().await.map_err(|_| unavailable("a list", None))?;
            for name in elements(&xml, "Name") {
                if let Some(key) = name.strip_prefix(&folder)
                    && check_key(key).is_ok()
                {
                    keys.push(key.to_string());
                }
            }
            marker = elements(&xml, "NextMarker")
                .into_iter()
                .next()
                .filter(|m| !m.is_empty());
            if marker.is_none() {
                keys.sort();
                keys.dedup();
                return Ok(keys);
            }
        }
        Err(StoreError::Other("too many memories to list".into()))
    }

    async fn get(&self, key: &str) -> Result<Option<Stored>, StoreError> {
        let url = self.blob_url(key)?;
        let resp = self
            .request(reqwest::Method::GET, url)
            .await?
            .send()
            .await
            .map_err(|e| unavailable("a read", e.status()))?;
        match resp.status() {
            StatusCode::NOT_FOUND => Ok(None),
            StatusCode::OK => {
                let etag = etag(&resp)?;
                let bytes = resp
                    .bytes()
                    .await
                    .map_err(|_| unavailable("a read", None))?;
                Ok(Some(Stored {
                    bytes: bytes.to_vec(),
                    etag,
                }))
            }
            s => Err(unavailable("a read", Some(s))),
        }
    }

    async fn put(&self, key: &str, bytes: &[u8], cond: Cond) -> Result<String, StoreError> {
        let url = self.blob_url(key)?;
        let mut req = self
            .request(reqwest::Method::PUT, url)
            .await?
            .header("x-ms-blob-type", "BlockBlob")
            .header(reqwest::header::CONTENT_TYPE, content_type(key))
            .body(bytes.to_vec());
        req = match &cond {
            Cond::Any => req,
            Cond::IfMatch(etag) => req.header(reqwest::header::IF_MATCH, etag),
            Cond::IfNoneMatch => req.header(reqwest::header::IF_NONE_MATCH, "*"),
        };
        let resp = req
            .send()
            .await
            .map_err(|e| unavailable("a write", e.status()))?;
        match resp.status() {
            StatusCode::CREATED | StatusCode::OK => etag(&resp),
            // 412: the ETag moved on (or, for If-None-Match, the blob
            // exists); 409: a concurrent writer holds it.
            StatusCode::PRECONDITION_FAILED | StatusCode::CONFLICT => Err(StoreError::Conflict),
            // If-Match on a blob that has gone away.
            StatusCode::NOT_FOUND if matches!(cond, Cond::IfMatch(_)) => Err(StoreError::Conflict),
            s => Err(unavailable("a write", Some(s))),
        }
    }

    async fn delete(&self, key: &str) -> Result<(), StoreError> {
        let url = self.blob_url(key)?;
        let resp = self
            .request(reqwest::Method::DELETE, url)
            .await?
            .send()
            .await
            .map_err(|e| unavailable("a delete", e.status()))?;
        match resp.status() {
            StatusCode::ACCEPTED | StatusCode::OK | StatusCode::NOT_FOUND => Ok(()),
            s => Err(unavailable("a delete", Some(s))),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use wiremock::matchers::{body_bytes, header, header_exists, method, path, query_param};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    use super::*;

    pub(crate) struct FixedToken;

    #[async_trait]
    impl StorageToken for FixedToken {
        async fn token(&self) -> Result<String, String> {
            Ok("test-token".into())
        }
    }

    const USER: &str = "0123456789abcdef0123456789abcdef";

    async fn store() -> (MockServer, BlobStore) {
        let server = MockServer::start().await;
        let container: Url = format!("{}/memories", server.uri()).parse().unwrap();
        let store = BlobStore::new(
            reqwest::Client::new(),
            container,
            USER,
            Arc::new(FixedToken),
        )
        .unwrap();
        (server, store)
    }

    fn blob(key: &str) -> String {
        format!("/memories/{USER}/{key}")
    }

    #[tokio::test]
    async fn get_returns_the_bytes_and_etag_or_none() {
        let (server, s) = store().await;
        Mock::given(method("GET"))
            .and(path(blob("car.md")))
            .and(header("authorization", "Bearer test-token"))
            .and(header("x-ms-version", BLOB_API_VERSION))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("ETag", "\"0x8D1\"")
                    .set_body_bytes(b"# Car".to_vec()),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(blob("gone.md")))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(blob("broken.md")))
            .respond_with(ResponseTemplate::new(503).set_body_string("secret detail"))
            .mount(&server)
            .await;

        let got = s.get("car.md").await.unwrap().unwrap();
        assert_eq!(got.bytes, b"# Car");
        assert_eq!(got.etag, "\"0x8D1\"");
        assert!(s.get("gone.md").await.unwrap().is_none());
        let e = s.get("broken.md").await.unwrap_err().to_string();
        assert!(e.contains("503") && !e.contains("secret detail"), "{e}");
    }

    #[tokio::test]
    async fn put_sends_the_condition_and_maps_412_and_409_to_conflict() {
        let (server, s) = store().await;
        Mock::given(method("PUT"))
            .and(path(blob("new.md")))
            .and(header("if-none-match", "*"))
            .and(header("x-ms-blob-type", "BlockBlob"))
            .and(body_bytes(b"hello".to_vec()))
            .respond_with(ResponseTemplate::new(201).insert_header("ETag", "\"e1\""))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path(blob("car.md")))
            .and(header("if-match", "\"e1\""))
            .respond_with(ResponseTemplate::new(201).insert_header("ETag", "\"e2\""))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path(blob("car.md")))
            .and(header("if-match", "\"stale\""))
            .respond_with(ResponseTemplate::new(412))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path(blob("busy.md")))
            .respond_with(ResponseTemplate::new(409))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path(blob("_index.json")))
            .and(header("content-type", "application/json"))
            .respond_with(ResponseTemplate::new(201).insert_header("ETag", "\"i1\""))
            .mount(&server)
            .await;

        assert_eq!(
            s.put("new.md", b"hello", Cond::IfNoneMatch).await.unwrap(),
            "\"e1\""
        );
        assert_eq!(
            s.put("car.md", b"x", Cond::IfMatch("\"e1\"".into()))
                .await
                .unwrap(),
            "\"e2\""
        );
        assert!(matches!(
            s.put("car.md", b"x", Cond::IfMatch("\"stale\"".into()))
                .await,
            Err(StoreError::Conflict)
        ));
        assert!(matches!(
            s.put("busy.md", b"x", Cond::Any).await,
            Err(StoreError::Conflict)
        ));
        assert_eq!(
            s.put("_index.json", b"{}", Cond::Any).await.unwrap(),
            "\"i1\""
        );
        // An unconditional write sends no condition header.
        let puts: Vec<Request> = server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.url.path() == blob("busy.md"))
            .collect();
        assert_eq!(puts.len(), 1);
        assert!(!puts[0].headers.contains_key("if-match"));
        assert!(!puts[0].headers.contains_key("if-none-match"));
    }

    #[tokio::test]
    async fn delete_accepts_a_missing_blob() {
        let (server, s) = store().await;
        Mock::given(method("DELETE"))
            .and(path(blob("car.md")))
            .respond_with(ResponseTemplate::new(202))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path(blob("gone.md")))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path(blob("locked.md")))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        s.delete("car.md").await.unwrap();
        s.delete("gone.md").await.unwrap();
        assert!(s.delete("locked.md").await.is_err());
    }

    #[tokio::test]
    async fn list_follows_next_markers_and_strips_the_user_folder() {
        let (server, s) = store().await;
        let page = |names: &[&str], next: &str| {
            let blobs: String = names
                .iter()
                .map(|n| format!("<Blob><Name>{USER}/{n}</Name><Properties/></Blob>"))
                .collect();
            format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?><EnumerationResults ContainerName=\"memories\"><Prefix>{USER}/</Prefix><Blobs>{blobs}</Blobs><NextMarker>{next}</NextMarker></EnumerationResults>"
            )
        };
        Mock::given(method("GET"))
            .and(path("/memories"))
            .and(query_param("restype", "container"))
            .and(query_param("comp", "list"))
            .and(query_param("prefix", format!("{USER}/").as_str()))
            .and(query_param("marker", "page2"))
            .respond_with(ResponseTemplate::new(200).set_body_string(page(&["b.md"], "")))
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/memories"))
            .and(query_param("prefix", format!("{USER}/").as_str()))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(page(&["c.md", "archive/a-1.md", "Bad Name.md"], "page2")),
            )
            .with_priority(2)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/memories"))
            .and(query_param("prefix", format!("{USER}/archive/").as_str()))
            .and(header_exists("authorization"))
            .respond_with(ResponseTemplate::new(200).set_body_string(page(&["archive/a-1.md"], "")))
            .mount(&server)
            .await;

        assert_eq!(
            s.list("").await.unwrap(),
            vec!["archive/a-1.md", "b.md", "c.md"]
        );
        assert_eq!(s.list("archive/").await.unwrap(), vec!["archive/a-1.md"]);
    }

    #[tokio::test]
    async fn keys_and_prefixes_that_could_leave_the_folder_never_reach_storage() {
        let (server, s) = store().await;
        for key in [
            "../other/car.md",
            "/car.md",
            "a//b.md",
            "Car.md",
            "a?b",
            "a%2f",
        ] {
            assert!(
                matches!(s.get(key).await, Err(StoreError::BadKey(_))),
                "{key}"
            );
            assert!(s.put(key, b"x", Cond::Any).await.is_err(), "{key}");
            assert!(s.delete(key).await.is_err(), "{key}");
        }
        for prefix in ["../", "/x", "a/../../", "A", "x?y"] {
            assert!(s.list(prefix).await.is_err(), "{prefix}");
        }
        assert!(server.received_requests().await.unwrap().is_empty());
        for bad in ["", "a/b", "..", "UP"] {
            assert!(
                BlobStore::new(
                    reqwest::Client::new(),
                    "https://x.test/c".parse().unwrap(),
                    bad,
                    Arc::new(FixedToken)
                )
                .is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn xml_elements_are_found_and_unescaped() {
        let xml = "<a><Name>x&amp;y</Name><Name>z</Name><NextMarker/></a>";
        assert_eq!(elements(xml, "Name"), vec!["x&y", "z"]);
        assert!(elements(xml, "NextMarker").is_empty());
    }
}
