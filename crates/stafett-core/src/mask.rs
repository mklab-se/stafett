//! Secrets never go into a memory, whatever a harness sends: passwords,
//! private keys, API keys and tokens, and card numbers are masked before any
//! write, verbatim documents included.

use std::sync::LazyLock;

use regex::Regex;

struct Rule {
    what: &'static str,
    re: Regex,
    /// Keep this capture group (the label) and mask the rest of the match.
    keep: Option<usize>,
}

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    let r = |what, pattern: &str, keep| Rule {
        what,
        re: Regex::new(pattern).expect("valid mask pattern"),
        keep,
    };
    vec![
        r(
            "private key",
            r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?-----END [A-Z ]*PRIVATE KEY-----",
            None,
        ),
        r(
            "password",
            r#"(?i)\b((?:password|passwd|pwd|lösenord|losenord|passcode|pin(?:-?kod)?)\s*[:=]\s*)[^\s,;"']{3,}"#,
            Some(1),
        ),
        r(
            "secret",
            r#"(?i)\b((?:api[_ -]?key|secret|client[_ -]?secret|access[_ -]?token|auth[_ -]?token|bearer)\s*[:=]?\s*)[A-Za-z0-9_\-\.=/+]{16,}"#,
            Some(1),
        ),
        r("api key", r"\b(?:sk|pk|rk)-[A-Za-z0-9_\-]{20,}", None),
        r("access token", r"\bgh[pousr]_[A-Za-z0-9]{30,}", None),
        r("access token", r"\bxox[abpr]-[A-Za-z0-9\-]{10,}", None),
        r("access key", r"\bAKIA[0-9A-Z]{16}\b", None),
        r(
            "token",
            r"\beyJ[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}",
            None,
        ),
    ]
});

static CARD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:\d[ \-]?){12,18}\d\b").expect("valid card pattern"));

/// `text` with every secret replaced by `[masked: <what>]`, and what was
/// masked (one entry per kind, in order of first appearance).
pub fn mask_secrets(text: &str) -> (String, Vec<&'static str>) {
    let mut out = text.to_string();
    let mut found: Vec<&'static str> = Vec::new();
    let mut note = |what: &'static str| {
        if !found.contains(&what) {
            found.push(what);
        }
    };
    for rule in RULES.iter() {
        if !rule.re.is_match(&out) {
            continue;
        }
        note(rule.what);
        out = rule
            .re
            .replace_all(&out, |c: &regex::Captures| match rule.keep {
                Some(g) => format!(
                    "{}[masked: {}]",
                    c.get(g).map_or("", |m| m.as_str()),
                    rule.what
                ),
                None => format!("[masked: {}]", rule.what),
            })
            .into_owned();
    }
    let mut card = false;
    out = CARD
        .replace_all(&out, |c: &regex::Captures| {
            let digits: String = c[0].chars().filter(char::is_ascii_digit).collect();
            if (13..=19).contains(&digits.len()) && luhn(&digits) {
                card = true;
                "[masked: card number]".to_string()
            } else {
                c[0].to_string()
            }
        })
        .into_owned();
    if card {
        note("card number");
    }
    (out, found)
}

fn luhn(digits: &str) -> bool {
    let mut sum = 0;
    for (i, d) in digits.bytes().rev().enumerate() {
        let mut n = u32::from(d - b'0');
        if i % 2 == 1 {
            n *= 2;
            if n > 9 {
                n -= 9;
            }
        }
        sum += n;
    }
    sum % 10 == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_card_numbers_that_pass_luhn() {
        let (out, found) = mask_secrets("Paid with 4111 1111 1111 1111 yesterday.");
        assert_eq!(out, "Paid with [masked: card number] yesterday.");
        assert_eq!(found, vec!["card number"]);
    }

    #[test]
    fn leaves_other_long_numbers() {
        // An order number that fails Luhn, and a Swedish personal number:
        // both are kept (personal numbers stay when the user stores a document).
        let text = "Order 1234567890123 for 19800101-1234.";
        assert_eq!(mask_secrets(text).0, text);
    }

    #[test]
    fn masks_passwords_but_keeps_the_label() {
        let (out, found) = mask_secrets("wifi password: hunter22 and lösenord=abc123");
        assert_eq!(
            out,
            "wifi password: [masked: password] and lösenord=[masked: password]"
        );
        assert_eq!(found, vec!["password"]);
    }

    #[test]
    fn masks_keys_and_tokens() {
        let text =
            "key sk-abcdefghijklmnopqrstuvwxyz123 and ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        let (out, found) = mask_secrets(text);
        assert!(!out.contains("sk-abc"));
        assert!(!out.contains("ghp_"));
        assert_eq!(found, vec!["api key", "access token"]);
    }

    #[test]
    fn masks_private_keys() {
        let text =
            "x\n-----BEGIN RSA PRIVATE KEY-----\nMIIE\nabc\n-----END RSA PRIVATE KEY-----\ny";
        assert_eq!(mask_secrets(text).0, "x\n[masked: private key]\ny");
    }

    #[test]
    fn plain_text_is_untouched() {
        let text = "The lease runs 36 months, 1 500 mil per year, from 2027-01-15.";
        let (out, found) = mask_secrets(text);
        assert_eq!(out, text);
        assert!(found.is_empty());
    }
}
