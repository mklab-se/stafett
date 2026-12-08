//! The HTML pages a person can see: an error, and the consent page before a
//! sign-in goes to Microsoft. A sign-in's success never renders here: it
//! redirects back to the MCP client.

use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Response};

pub fn error(status: StatusCode, message: &str) -> Response {
    render(status, "Stafett could not sign you in", message, "")
}

/// The interstitial before a client's sign-in goes to Microsoft: names the
/// client (as it registered itself) and the host the sign-in will be sent
/// to, with a Continue link to `go_url`.
pub fn confirm_sign_in(client_name: Option<&str>, redirect_host: &str, go_url: &str) -> Response {
    let name: String = client_name
        .map(|n| n.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|n| !n.is_empty())
        .map(|n| n.chars().take(80).collect())
        .unwrap_or_else(|| "an unnamed client".to_string());
    let message = format!(
        "Sign in to Stafett for {name} at {redirect_host}? It will read and write your shared memories. \
         Continue only if you started this from that app."
    );
    let action = format!(
        r#"<p><a class="go" href="{}">Continue to Microsoft sign-in</a></p>"#,
        html_escape(go_url)
    );
    render(StatusCode::OK, "Sign in to Stafett", &message, &action)
}

/// `extra_html` goes after the message verbatim; its builder escapes what
/// it inserts.
fn render(status: StatusCode, heading: &str, message: &str, extra_html: &str) -> Response {
    let body = format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Stafett</title>
<style>
  body{{font-family:-apple-system,system-ui,sans-serif;background:#0b0b0c;color:#eee;display:grid;place-items:center;min-height:100vh;margin:0;padding:16px}}
  main{{width:100%;max-width:36rem;border:1px solid #2a2a2e;border-radius:12px;padding:2rem}}
  .brand{{font-size:.8rem;letter-spacing:.2em;text-transform:uppercase;color:#ff4d1c;margin:0 0 1rem}}
  h1{{font-size:1.25rem;margin:0 0 .5rem}} p{{color:#bbb;line-height:1.5}}
  a.go{{display:inline-block;background:#eee;color:#111;padding:.5rem 1rem;border-radius:6px;text-decoration:none}}
</style></head>
<body><main><p class="brand">Stafett</p><h1>{}</h1><p>{}</p>{}</main></body></html>"#,
        html_escape(heading),
        html_escape(message),
        extra_html
    );
    (status, SECURITY_HEADERS, Html(body)).into_response()
}

/// The policy every page is served with. No scripts, images, fonts or
/// frames load at all (`default-src 'none'`), only the inline stylesheet;
/// forms post only back here; no other site may frame the page. Plain links
/// (Continue to Microsoft) are navigation, which CSP leaves alone.
pub const CONTENT_SECURITY_POLICY: &str =
    "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'";

/// Sent with every page: the CSP above, framing refused for older
/// browsers too, nothing cached (pages carry one-time links and nonces),
/// and no `Referer` (their URLs carry flow state) on the way out.
const SECURITY_HEADERS: [(header::HeaderName, &str); 4] = [
    (header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY),
    (header::X_FRAME_OPTIONS, "DENY"),
    (header::CACHE_CONTROL, "no-store"),
    (header::REFERRER_POLICY, "no-referrer"),
];

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_is_sent_with_the_security_headers() {
        for resp in [
            error(StatusCode::BAD_REQUEST, "no"),
            confirm_sign_in(Some("App"), "claude.ai", "https://x.test/authorize/go"),
        ] {
            let h = resp.headers();
            assert_eq!(h[header::CONTENT_SECURITY_POLICY], CONTENT_SECURITY_POLICY);
            assert_eq!(h[header::X_FRAME_OPTIONS], "DENY");
            assert_eq!(h[header::CACHE_CONTROL], "no-store");
            assert_eq!(h[header::REFERRER_POLICY], "no-referrer");
            assert!(
                h[header::CONTENT_TYPE]
                    .to_str()
                    .unwrap()
                    .starts_with("text/html")
            );
        }
    }
}
