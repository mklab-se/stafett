//! Process configuration, read once from the environment at startup.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use url::Url;

/// Where the server keeps its secrets (signing key, user records).
#[derive(Debug, Clone)]
pub enum SecretsBackend {
    /// Azure Key Vault, authenticated with the ambient Azure identity
    /// (managed identity on Azure, `az login` on a workstation).
    KeyVault { vault_url: Url },
    /// One file per secret under a directory. Development only.
    File { dir: PathBuf },
}

/// Where users' memories live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryBackend {
    /// An Azure Blob container, authenticated with the ambient Azure
    /// identity; each user's memories are the blobs under `<user hash>/`.
    Blob(Url),
    /// One folder per user (`<dir>/<user hash>/`). Development.
    Dir(PathBuf),
}

/// How `main` configures the tracing subscriber. `STAFETT_MCP_LOG_FORMAT`,
/// default `json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFormat {
    /// One JSON object per line, for Container Apps / Log Analytics.
    Json,
    /// `tracing-subscriber`'s human-readable default, for local development.
    Text,
}

/// Shared by [`Config::from_map`] and [`log_format_from_env`]: `None` (the
/// variable unset) defaults to `Json`; any value other than `json`/`text` is
/// a startup error naming it.
fn parse_log_format(value: Option<&str>) -> Result<LogFormat> {
    match value {
        None | Some("json") => Ok(LogFormat::Json),
        Some("text") => Ok(LogFormat::Text),
        Some(other) => {
            bail!("STAFETT_MCP_LOG_FORMAT must be \"json\" or \"text\", got {other:?}")
        }
    }
}

/// `STAFETT_MCP_LOG_FORMAT`, read directly from the process environment so
/// `main` can pick the tracing subscriber before [`Config`] (which may
/// itself fail to load, and needs a subscriber installed to log that
/// failure) exists.
pub fn log_format_from_env() -> Result<LogFormat> {
    parse_log_format(std::env::var("STAFETT_MCP_LOG_FORMAT").ok().as_deref())
}

/// The server's configuration. Every environment variable the running
/// server reads is listed on [`Config::from_env`].
#[derive(Debug, Clone)]
pub struct Config {
    /// TCP port to listen on.
    pub port: u16,
    /// The externally visible origin: OAuth issuer, protected-resource base
    /// and Microsoft redirect base.
    pub public_url: Url,
    /// Lower-cased sign-in addresses allowed to sign in and use a token.
    pub allowed_emails: HashSet<String>,
    /// The Entra app registration users sign in to Microsoft through.
    pub microsoft_client_id: String,
    /// `STAFETT_MCP_MICROSOFT_TENANT`: the one Entra tenant id whose accounts
    /// may sign in. Unset: any account (`common`), the allowlist decides.
    pub microsoft_tenant: Option<String>,
    pub secrets: SecretsBackend,
    pub memory: MemoryBackend,
    /// Additional `Host` values accepted alongside `public_url`'s host.
    pub alt_hosts: Vec<String>,
    pub log_format: LogFormat,
    /// Extra hosts an OAuth client may register as its https redirect
    /// target, besides [`DEFAULT_REDIRECT_HOSTS`] and loopback.
    pub redirect_hosts: Vec<String>,
    /// The router's and curator's models, as an Ailloy config.
    pub ai: Option<ailloy::config::Config>,
    /// Ailloy node ids overriding the router's and the curator's default.
    pub router_node: Option<String>,
    pub curator_node: Option<String>,
}

/// The hosts OAuth clients may redirect to over https with no
/// configuration: Claude, ChatGPT and Microsoft 365 Copilot (declarative
/// agents redirect to Teams, Copilot Studio to its connector consent host).
/// `STAFETT_MCP_REDIRECT_HOSTS` adds more.
pub const DEFAULT_REDIRECT_HOSTS: &[&str] = &[
    "claude.ai",
    "claude.com",
    "chatgpt.com",
    "teams.microsoft.com",
    "global.consent.azure-apim.net",
];

/// `STAFETT_MCP_AI_CONFIG`: an Ailloy config with no key written into it.
fn parse_ai_config(yaml: &str) -> Result<ailloy::config::Config> {
    let config: ailloy::config::Config = serde_norway::from_str(yaml)
        .context("STAFETT_MCP_AI_CONFIG is not a valid Ailloy config")?;
    if config
        .nodes
        .values()
        .any(|n| matches!(n.auth, Some(ailloy::config::Auth::ApiKey(_))))
    {
        bail!(
            "STAFETT_MCP_AI_CONFIG must not hold keys: use auth: {{ env: ... }} or the managed identity"
        );
    }
    Ok(config)
}

/// A comma-separated list, trimmed, empty entries dropped.
fn list(vars: &HashMap<String, String>, name: &str) -> Vec<String> {
    vars.get(name)
        .map(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// A set, non-empty variable's value.
fn nonempty<'a>(vars: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    vars.get(name).map(|v| v.trim()).filter(|v| !v.is_empty())
}

/// An https container URL without a trailing slash.
fn container_url(value: &str, name: &str) -> Result<Url> {
    let url: Url = value
        .trim_end_matches('/')
        .parse()
        .with_context(|| format!("{name} must be an absolute URL"))?;
    if url.scheme() != "https" {
        bail!("{name} must use https");
    }
    if url.query().is_some() || url.fragment().is_some() {
        bail!("{name} must be a plain container URL (no query, no SAS token)");
    }
    Ok(url)
}

impl Config {
    /// Reads the configuration from the process environment:
    ///
    /// | Variable | Required | Meaning |
    /// |---|---|---|
    /// | `STAFETT_MCP_PUBLIC_URL` | yes | External origin, e.g. `https://stafett.mklab.se`: OAuth issuer, resource base (`<url>/mcp`) and Microsoft redirect base (`<url>/callback`). https except for `localhost`. |
    /// | `STAFETT_MCP_ALLOWED_EMAILS` | yes | Comma-separated sign-in allowlist (at least one address, compared lower-cased). Only these may sign in or use a token. |
    /// | `STAFETT_MCP_MICROSOFT_CLIENT_ID` | yes | Application (client) id of the Entra app registration users sign in through; its redirect URI is `<public url>/callback`. |
    /// | `STAFETT_MCP_KEYVAULT_URL` | one of | Key Vault for the signing key and user records (Azure). |
    /// | `STAFETT_MCP_SECRETS_DIR` | one of | Plaintext files for the same (development only). |
    /// | `STAFETT_MCP_MEMORY_URL` | with Key Vault | Azure Blob container for memories, e.g. `https://<account>.blob.core.windows.net/memories`, written with the managed identity; one `<user hash>/` folder per user. |
    /// | `STAFETT_MCP_MEMORY_DIR` | no | Memories as files instead (development): `<dir>/<user hash>/`. Only one of the two; with neither, `<secrets dir>/memories` when `STAFETT_MCP_SECRETS_DIR` is used. |
    /// | `STAFETT_MCP_AI_CONFIG` | no | An Ailloy config (YAML or one-line JSON) naming the router (Decision-1.1) and curator nodes. No keys inline: `auth: { env: ... }` (Ailloy 4 has no managed-identity auth; with Ailloy 5 use `auth: { managed_identity: true }`). Without it the engine runs without AI (keyword routing, plain appending). |
    /// | `STAFETT_MCP_ROUTER_NODE` | no | Ailloy node id to use as the router instead of the engine's default. |
    /// | `STAFETT_MCP_CURATOR_NODE` | no | Ailloy node id to use as the curator instead of the engine's default. |
    /// | `STAFETT_MCP_ALT_HOSTS` | no | Comma-separated extra `Host` values (`host` or `host:port`) accepted besides the public URL's host, e.g. the Container Apps FQDN once a custom domain is the public URL. |
    /// | `STAFETT_MCP_REDIRECT_HOSTS` | no | Comma-separated extra hosts an OAuth client may use as its https redirect target (exact match, no scheme, port or wildcard). Always allowed: [`DEFAULT_REDIRECT_HOSTS`] and loopback. |
    /// | `STAFETT_MCP_LOG_FORMAT` | no | `json` (default) or `text`. |
    /// | `PORT` | no | Listen port, default 8080. |
    /// | `AZURE_CLIENT_ID` | Azure | Client id of the user-assigned managed identity used for Key Vault and Blob storage (read by [`crate::secrets::azure_credential`]); without it, `az login` is used. |
    /// | `STAFETT_MCP_MARKITDOWN` | no | Path of the `markitdown` binary used to convert uploaded documents, default `markitdown` on `PATH` (read in `main`, so `--convert-check` needs nothing else). |
    /// | `RUST_LOG` | no | Log filter, default `info`. |
    pub fn from_env() -> Result<Self> {
        let vars: HashMap<String, String> = std::env::vars().collect();
        Self::from_map(&vars)
    }

    /// All the parsing `from_env` does, over an explicit map instead of the
    /// process environment, so tests can exercise it without `set_var`.
    pub fn from_map(vars: &HashMap<String, String>) -> Result<Self> {
        let port = match vars.get("PORT") {
            Some(v) => v.parse().context("PORT must be a number")?,
            None => 8080,
        };

        let public_url = vars.get("STAFETT_MCP_PUBLIC_URL").context(
            "STAFETT_MCP_PUBLIC_URL is required (e.g. https://host or http://localhost:8080)",
        )?;
        let public_url: Url = public_url
            .trim_end_matches('/')
            .parse()
            .context("STAFETT_MCP_PUBLIC_URL must be an absolute URL")?;
        if public_url.scheme() != "https" && public_url.host_str() != Some("localhost") {
            bail!("STAFETT_MCP_PUBLIC_URL must use https (http is only allowed for localhost)");
        }

        let allowed_emails: HashSet<String> = vars
            .get("STAFETT_MCP_ALLOWED_EMAILS")
            .context("STAFETT_MCP_ALLOWED_EMAILS is required (comma-separated)")?
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        if allowed_emails.is_empty() {
            bail!("STAFETT_MCP_ALLOWED_EMAILS must list at least one address");
        }

        let microsoft_client_id = nonempty(vars, "STAFETT_MCP_MICROSOFT_CLIENT_ID")
            .context("STAFETT_MCP_MICROSOFT_CLIENT_ID is required (the Entra app's client id)")?
            .to_string();
        let microsoft_tenant = match nonempty(vars, "STAFETT_MCP_MICROSOFT_TENANT") {
            None => None,
            Some(t) if t.len() == 36 && t.chars().all(|c| c.is_ascii_hexdigit() || c == '-') => {
                Some(t.to_ascii_lowercase())
            }
            Some(_) => bail!("STAFETT_MCP_MICROSOFT_TENANT must be a tenant id (a GUID)"),
        };

        let secrets = match (
            nonempty(vars, "STAFETT_MCP_KEYVAULT_URL"),
            nonempty(vars, "STAFETT_MCP_SECRETS_DIR"),
        ) {
            (Some(vault), None) => SecretsBackend::KeyVault {
                vault_url: vault
                    .parse()
                    .context("STAFETT_MCP_KEYVAULT_URL must be a URL")?,
            },
            (None, Some(dir)) => SecretsBackend::File { dir: dir.into() },
            (Some(_), Some(_)) => {
                bail!("set only one of STAFETT_MCP_KEYVAULT_URL and STAFETT_MCP_SECRETS_DIR")
            }
            (None, None) => {
                bail!("set STAFETT_MCP_KEYVAULT_URL (Azure) or STAFETT_MCP_SECRETS_DIR (dev)")
            }
        };

        let memory = match (
            nonempty(vars, "STAFETT_MCP_MEMORY_URL"),
            nonempty(vars, "STAFETT_MCP_MEMORY_DIR"),
        ) {
            (Some(url), None) => MemoryBackend::Blob(container_url(url, "STAFETT_MCP_MEMORY_URL")?),
            (None, Some(dir)) => MemoryBackend::Dir(PathBuf::from(dir)),
            (Some(_), Some(_)) => {
                bail!("set only one of STAFETT_MCP_MEMORY_URL and STAFETT_MCP_MEMORY_DIR")
            }
            (None, None) => match &secrets {
                SecretsBackend::File { dir } => MemoryBackend::Dir(dir.join("memories")),
                SecretsBackend::KeyVault { .. } => bail!(
                    "set STAFETT_MCP_MEMORY_URL (the Blob container for memories) or STAFETT_MCP_MEMORY_DIR"
                ),
            },
        };

        let alt_hosts = list(vars, "STAFETT_MCP_ALT_HOSTS");
        let log_format = parse_log_format(vars.get("STAFETT_MCP_LOG_FORMAT").map(String::as_str))?;

        let redirect_hosts: Vec<String> = list(vars, "STAFETT_MCP_REDIRECT_HOSTS")
            .into_iter()
            .map(|h| h.to_ascii_lowercase())
            .collect();
        if let Some(bad) = redirect_hosts
            .iter()
            .find(|h| h.contains(|c: char| matches!(c, '/' | ':' | '@' | '*') || c.is_whitespace()))
        {
            bail!(
                "STAFETT_MCP_REDIRECT_HOSTS: {bad:?} must be a bare host name (no scheme, port, path or wildcard)"
            );
        }

        let ai = match nonempty(vars, "STAFETT_MCP_AI_CONFIG") {
            Some(yaml) => Some(parse_ai_config(yaml)?),
            None => None,
        };

        Ok(Self {
            port,
            public_url,
            allowed_emails,
            microsoft_client_id,
            microsoft_tenant,
            secrets,
            memory,
            alt_hosts,
            log_format,
            redirect_hosts,
            ai,
            router_node: nonempty(vars, "STAFETT_MCP_ROUTER_NODE").map(str::to_string),
            curator_node: nonempty(vars, "STAFETT_MCP_CURATOR_NODE").map(str::to_string),
        })
    }

    /// The public origin without a trailing slash, for building URLs.
    pub fn base_url(&self) -> &str {
        self.public_url.as_str().trim_end_matches('/')
    }

    /// The OAuth protected resource identifier: the MCP endpoint URL.
    pub fn resource_url(&self) -> String {
        format!("{}/mcp", self.base_url())
    }

    /// Whether a client's RFC 8707 `resource` names this server (a trailing
    /// slash is ignored).
    pub fn accepts_resource(&self, resource: &str) -> bool {
        resource.trim_end_matches('/') == self.resource_url()
    }

    /// Where Microsoft sends the user back after sign-in.
    pub fn microsoft_callback_url(&self) -> String {
        format!("{}/callback", self.base_url())
    }

    pub fn is_allowed(&self, email: &str) -> bool {
        self.allowed_emails.contains(&email.to_ascii_lowercase())
    }

    /// Whether an OAuth client may be sent to `uri` after sign-in: https to
    /// one of [`DEFAULT_REDIRECT_HOSTS`] or [`Self::redirect_hosts`] (exact
    /// host match), or http/https to loopback on any port, never with a
    /// fragment. Checked at `/register` and again at `/authorize`.
    pub fn redirect_uri_allowed(&self, uri: &str) -> bool {
        let Ok(url) = Url::parse(uri) else {
            return false;
        };
        if url.fragment().is_some() {
            return false;
        }
        let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
            return false;
        };
        let loopback = matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]");
        match url.scheme() {
            "http" => loopback,
            "https" => {
                loopback
                    || DEFAULT_REDIRECT_HOSTS.contains(&host.as_str())
                    || self.redirect_hosts.contains(&host)
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_map() -> HashMap<String, String> {
        HashMap::from([
            (
                "STAFETT_MCP_PUBLIC_URL".to_string(),
                "http://localhost:8080".to_string(),
            ),
            (
                "STAFETT_MCP_ALLOWED_EMAILS".to_string(),
                " Jane@Example.com ,".to_string(),
            ),
            (
                "STAFETT_MCP_MICROSOFT_CLIENT_ID".to_string(),
                "cid".to_string(),
            ),
            (
                "STAFETT_MCP_SECRETS_DIR".to_string(),
                "/tmp/stafett-mcp-secrets".to_string(),
            ),
        ])
    }

    #[test]
    fn the_minimal_development_config_parses_with_defaults() {
        let c = Config::from_map(&base_map()).unwrap();
        assert_eq!(c.port, 8080);
        assert_eq!(c.base_url(), "http://localhost:8080");
        assert_eq!(c.resource_url(), "http://localhost:8080/mcp");
        assert!(c.is_allowed("JANE@example.com"));
        assert!(!c.is_allowed("mallory@example.com"));
        assert_eq!(
            c.memory,
            MemoryBackend::Dir(PathBuf::from("/tmp/stafett-mcp-secrets/memories"))
        );
        assert_eq!(c.log_format, LogFormat::Json);
        assert!(c.ai.is_none());
        assert!(c.accepts_resource("http://localhost:8080/mcp/"));
        assert!(!c.accepts_resource("https://evil.test/mcp"));
    }

    #[test]
    fn required_variables_are_required() {
        for name in [
            "STAFETT_MCP_PUBLIC_URL",
            "STAFETT_MCP_ALLOWED_EMAILS",
            "STAFETT_MCP_MICROSOFT_CLIENT_ID",
            "STAFETT_MCP_SECRETS_DIR",
        ] {
            let mut vars = base_map();
            vars.remove(name);
            let e = Config::from_map(&vars).unwrap_err().to_string();
            assert!(e.contains(name), "{name}: {e}");
        }
        let mut vars = base_map();
        vars.insert("STAFETT_MCP_ALLOWED_EMAILS".into(), " , ".into());
        assert!(Config::from_map(&vars).is_err());
        let mut vars = base_map();
        vars.insert("STAFETT_MCP_PUBLIC_URL".into(), "http://example.com".into());
        assert!(Config::from_map(&vars).is_err());
    }

    #[test]
    fn production_needs_a_memory_container_over_https() {
        let mut vars = base_map();
        vars.remove("STAFETT_MCP_SECRETS_DIR");
        vars.insert(
            "STAFETT_MCP_KEYVAULT_URL".into(),
            "https://kv.vault.azure.net/".into(),
        );
        let e = Config::from_map(&vars).unwrap_err().to_string();
        assert!(e.contains("STAFETT_MCP_MEMORY_URL"), "{e}");
        vars.insert(
            "STAFETT_MCP_MEMORY_URL".into(),
            "https://acct.blob.core.windows.net/memories/".into(),
        );
        let c = Config::from_map(&vars).unwrap();
        assert_eq!(
            c.memory,
            MemoryBackend::Blob(
                "https://acct.blob.core.windows.net/memories"
                    .parse()
                    .unwrap()
            )
        );
        for bad in [
            "http://acct.blob.core.windows.net/memories",
            "https://acct.blob.core.windows.net/memories?sv=1&sig=x",
        ] {
            vars.insert("STAFETT_MCP_MEMORY_URL".into(), bad.into());
            assert!(Config::from_map(&vars).is_err(), "{bad}");
        }
        vars.insert("STAFETT_MCP_MEMORY_DIR".into(), "/tmp/m".into());
        assert!(Config::from_map(&vars).is_err(), "only one of the two");
    }

    #[test]
    fn the_ai_config_is_read_and_holds_no_keys() {
        let ok = "nodes:\n  openai/gpt:\n    provider: openai\n    model: gpt-5\n    auth: { env: OPENAI_API_KEY }\n    capabilities: [chat]\ndefaults:\n  chat: openai/gpt\n";
        let mut vars = base_map();
        vars.insert("STAFETT_MCP_AI_CONFIG".into(), ok.into());
        vars.insert("STAFETT_MCP_CURATOR_NODE".into(), "openai/gpt".into());
        let c = Config::from_map(&vars).unwrap();
        assert!(c.ai.is_some());
        assert_eq!(c.curator_node.as_deref(), Some("openai/gpt"));
        assert_eq!(c.router_node, None);

        let inline = ok.replace("{ env: OPENAI_API_KEY }", "{ api_key: sk-secret }");
        vars.insert("STAFETT_MCP_AI_CONFIG".into(), inline);
        let e = Config::from_map(&vars).unwrap_err().to_string();
        assert!(
            e.contains("must not hold keys") && !e.contains("sk-secret"),
            "{e}"
        );

        vars.insert("STAFETT_MCP_AI_CONFIG".into(), "nodes: [".into());
        assert!(Config::from_map(&vars).is_err());
    }

    #[test]
    fn log_format_defaults_to_json_and_names_a_bad_value() {
        let mut vars = base_map();
        vars.insert("STAFETT_MCP_LOG_FORMAT".into(), "text".into());
        assert_eq!(Config::from_map(&vars).unwrap().log_format, LogFormat::Text);
        vars.insert("STAFETT_MCP_LOG_FORMAT".into(), "yaml".into());
        let e = Config::from_map(&vars).unwrap_err().to_string();
        assert!(e.contains("yaml"), "{e}");
    }

    #[test]
    fn redirect_uris_are_limited_to_the_allowlisted_hosts_and_loopback() {
        let config = Config::from_map(&base_map()).unwrap();
        for ok in [
            "https://claude.ai/api/mcp/auth_callback",
            "https://chatgpt.com/connector_platform_oauth_redirect",
            "https://teams.microsoft.com/api/platform/v1.0/oAuthRedirect",
            "https://CLAUDE.AI/cb",
            "http://localhost:6274/oauth/callback",
            "http://127.0.0.1:8123/cb",
            "http://[::1]:9000/cb",
        ] {
            assert!(config.redirect_uri_allowed(ok), "{ok}");
        }
        for bad in [
            "https://evil.example/cb",
            "https://claude.ai.evil.example/cb",
            "https://evil.claude.ai/cb",
            "http://claude.ai/cb",
            "https://claude.ai/cb#frag",
            "myapp://callback",
            "not a url",
        ] {
            assert!(!config.redirect_uri_allowed(bad), "{bad}");
        }
        let mut vars = base_map();
        vars.insert(
            "STAFETT_MCP_REDIRECT_HOSTS".into(),
            " Inspector.Example.com ,, other.test".into(),
        );
        let config = Config::from_map(&vars).unwrap();
        assert!(config.redirect_uri_allowed("https://inspector.example.com/cb"));
        assert!(!config.redirect_uri_allowed("http://inspector.example.com/cb"));
        for bad in ["https://x.test", "x.test:443", "*.x.test", "x.test/cb"] {
            let mut vars = base_map();
            vars.insert("STAFETT_MCP_REDIRECT_HOSTS".into(), bad.into());
            let e = Config::from_map(&vars).unwrap_err().to_string();
            assert!(e.contains(bad), "{e}");
        }
    }
}
