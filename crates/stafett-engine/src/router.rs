//! Which memories an intent needs. The decision model (Microsoft
//! Decision-1.1 through Ailloy `eval`) answers one yes/no question per
//! candidate memory, all in one call per batch; the memories it is sure
//! about come back, best first. "None of them" is a fine answer. Without a
//! model, or when it fails, a keyword scorer over name, description and
//! earlier names stands in.

use std::collections::BTreeSet;
use std::time::Duration;

use ailloy::{Question, Questions};
use serde_json::json;

use crate::index::Entry;

/// Candidates per eval call.
pub const BATCH: usize = 40;
/// A memory is picked at this probability or above.
pub const THRESHOLD: f64 = 0.5;
/// How long the model may take per batch.
pub const TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq)]
pub struct Pick {
    pub name: String,
    pub score: f64,
}

/// The memories among `candidates` that help with `intent`, best first, at
/// most `max`.
pub async fn route(
    ai: Option<&ailloy::Client>,
    intent: &str,
    candidates: &[&Entry],
    max: usize,
) -> Vec<Pick> {
    if candidates.is_empty() || intent.trim().is_empty() {
        return Vec::new();
    }
    let mut picks = match ai {
        Some(client) => match by_model(client, intent, candidates).await {
            Some(p) => p,
            None => by_keywords(intent, candidates),
        },
        None => by_keywords(intent, candidates),
    };
    picks.sort_by(|a, b| b.score.total_cmp(&a.score));
    picks.truncate(max);
    picks
}

async fn by_model(
    client: &ailloy::Client,
    intent: &str,
    candidates: &[&Entry],
) -> Option<Vec<Pick>> {
    let batches = candidates.chunks(BATCH).map(|batch| async move {
        let mut questions = Questions::new();
        for (i, e) in batch.iter().enumerate() {
            questions.insert(
                format!("m{i}"),
                Question::yes_no(format!(
                    "The user's AI assistant is about to work on the request. Would the shared \
                     memory named '{}' help it? The memory says it is for: {}",
                    e.name, e.description
                ))
                .yes("The memory is clearly relevant to the request and should be read now.")
                .no("The memory is unrelated, or only loosely related, to the request."),
            );
        }
        let state = json!({ "request": intent });
        match tokio::time::timeout(TIMEOUT, client.eval(state, &questions)).await {
            Ok(Ok(resp)) => Some(
                batch
                    .iter()
                    .enumerate()
                    .filter_map(|(i, e)| {
                        let p = resp.answers.get(&format!("m{i}"))?.as_yes_no()?;
                        (p >= THRESHOLD).then(|| Pick {
                            name: e.name.clone(),
                            score: p,
                        })
                    })
                    .collect::<Vec<_>>(),
            ),
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "router model failed; using keywords");
                None
            }
            Err(_) => {
                tracing::warn!("router model timed out; using keywords");
                None
            }
        }
    });
    let results = futures::future::join_all(batches).await;
    let mut picks = Vec::new();
    for r in results {
        picks.extend(r?);
    }
    Some(picks)
}

const STOPWORDS: &[&str] = &[
    "the", "and", "for", "with", "about", "that", "this", "what", "when", "where", "how", "from",
    "into", "your", "you", "use", "used", "using", "doing", "want", "wants", "need", "needs",
    "help", "please", "some", "any", "are", "was", "were", "has", "have", "had", "can", "could",
    "should", "would", "will", "just", "now", "today", "user", "users", "my", "me", "our", "its",
    "not", "but", "all", "out", "get", "got", "let", "lets", "make", "made", "work", "working",
    "och", "att", "det", "som", "med", "för", "jag", "mig", "min", "mitt", "den", "har", "kan",
    "ska", "vill", "inte", "eller", "till", "från", "om", "på", "en", "ett",
];

/// Lowercase words of three letters or more, without stopwords, cut to a
/// six-letter stem so "reports" meets "reporting".
pub fn stems(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|w| w.chars().count() >= 3 && !STOPWORDS.contains(&w.as_str()))
        .map(|w| w.chars().take(6).collect())
        .collect()
}

/// Share of the intent's words found in the memory's name, description and
/// earlier names. Picked at a third or more.
pub fn by_keywords(intent: &str, candidates: &[&Entry]) -> Vec<Pick> {
    let wanted = stems(intent);
    if wanted.is_empty() {
        return Vec::new();
    }
    candidates
        .iter()
        .filter_map(|e| {
            let have = stems(&format!(
                "{} {} {}",
                e.name.replace('-', " "),
                e.description,
                e.aliases.join(" ").replace('-', " ")
            ));
            let hits = wanted.intersection(&have).count();
            let score = hits as f64 / wanted.len() as f64;
            (hits > 0 && score >= 0.34).then(|| Pick {
                name: e.name.clone(),
                score,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use stafett_core::Kind;

    fn e(name: &str, description: &str) -> Entry {
        Entry {
            name: name.into(),
            description: description.into(),
            kind: Kind::Lasting,
            due: None,
            repeat: None,
            notice_days: None,
            expires: None,
            verbatim: false,
            detail: false,
            links: vec![],
            aliases: vec![],
            updated: Utc::now(),
            last_harness: String::new(),
            size: 0,
        }
    }

    #[tokio::test]
    async fn keywords_find_the_right_memory_and_nothing_else() {
        let a = e(
            "bookkeeping-reporting",
            "Use when doing MKLab bookkeeping, VAT returns or monthly reporting.",
        );
        let b = e(
            "car-lease",
            "Use when dealing with the leased car or its contract.",
        );
        let picks = route(None, "about to do the monthly bookkeeping", &[&a, &b], 6).await;
        assert_eq!(picks.len(), 1);
        assert_eq!(picks[0].name, "bookkeeping-reporting");
        assert!(
            route(None, "write a haiku about autumn", &[&a, &b], 6)
                .await
                .is_empty()
        );
        assert!(route(None, "", &[&a], 6).await.is_empty());
    }

    #[test]
    fn stems_cut_and_skip_stopwords() {
        let s = stems("Reports for the reporting, och bokföring");
        assert!(s.contains("report"));
        assert!(s.contains("bokför"));
        assert!(!s.contains("for"));
        assert!(!s.contains("och"));
    }
}
