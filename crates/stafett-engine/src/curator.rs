//! The curator: a language model (GPT-6.2 Sol through Ailloy `chat`) that
//! decides where new information goes, merges near-duplicates (newest wins
//! on conflict), removes what the user takes back, and restructures
//! everything when the structure stops fitting. It answers with a JSON plan;
//! [`apply`] checks the plan against the rules before anything is written:
//! valid names, verbatim text untouched, secrets masked, every change logged.

use std::collections::BTreeMap;
use std::time::Duration;

use ailloy::Message;
use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Value, json};
use stafett_core::mask::mask_secrets;
use stafett_core::memory::{slugify, valid_name};
use stafett_core::{Cond, Front, Kind, LogLine, Memory, Repeat};

use crate::Engine;
use crate::index::Index;
use crate::ops::OpError;

/// How long one curator call may take.
pub const TIMEOUT: Duration = Duration::from_secs(180);
/// Longest body the curator may write (verbatim documents are not limited
/// here; they come in through `remember` with a document).
pub const MAX_BODY: usize = 30_000;
/// The most text sent to the curator about existing memories.
pub const CONTEXT_BUDGET: usize = 400_000;

const SYSTEM: &str = r#"You are the curator of Stafett, a memory that several AI assistants ("harnesses": Claude, ChatGPT, Gemini, Copilot, ...) share on behalf of ONE person. Harnesses keep their own memories; Stafett only holds what is worth another harness knowing: agreements and preferences, how things are done, work in progress that another harness could pick up, and reminders.

Each memory is a Markdown file with SKILL.md-style frontmatter:
- name: lowercase slug (a-z, 0-9, single dashes, at most 64 characters), naming the topic, not the harness.
- description: one sentence starting with "Use when ...". It is the routing key: a decision model reads ONLY the descriptions to decide which memories a future request needs, so make it specific about the situations and words that should bring the memory back.
- kind: "lasting" (kept until replaced), "fading" (what happened, open threads, hand-offs; set expires, default 14 days ahead) or "reminder" (shown to the user unasked: either due (YYYY-MM-DD) with optional repeat yearly|monthly|weekly and notice_days, or no date and a description that says in which situation to remind).
- links: names of related memories. A detail memory (a whole document) is linked from its summary memory.

Rules:
1. Keep each body coherent, current and easy to read, as if written fresh: integrate new information where it belongs, never append a diary. Do not mention which harness said what in the body (the change log records that).
2. One topic per memory. If the new information fits an existing memory, update that memory. If two memories cover the same thing, merge them (update one, archive the other, and put the archived name in the survivor's aliases).
3. When facts conflict, the newest information wins; keep the older value only if it is still useful context ("was X until 2026-12").
4. Never store passwords, keys or card numbers.
5. Never change the body of a memory marked verbatim. You may change its description and links, or archive it.
6. Prefer few, well-described memories over many small ones. Restructure boldly when asked to reorganize: rename (with rename_from), split, merge, sharpen descriptions.
7. Be faithful: never invent facts that are not in the input.
8. Refer to people by name, or as "the user"; never guess anyone's pronouns.

Answer with ONLY a JSON object, no prose, no code fences:
{"actions": [
  {"op": "create" | "update" | "archive",
   "name": "slug",
   "rename_from": "old-slug (optional, when an update renames a memory)",
   "description": "Use when ...",
   "kind": "lasting" | "fading" | "reminder",
   "due": "YYYY-MM-DD or null", "repeat": "yearly|monthly|weekly or null", "notice_days": null, "expires": "YYYY-MM-DD or null",
   "links": [], "aliases": [],
   "body": "the complete new Markdown body (not a diff); omit for archive",
   "change": "a few words for the change log, e.g. 'added mileage cap'"}
 ],
 "tell_user": "One short sentence the harness can show the user, e.g. 'Shared with Stafett: the lease terms and the open insurance question.'"}
Use {"actions": [], "tell_user": "..."} when nothing should change."#;

/// What the curator is asked to do.
pub enum Task<'a> {
    Remember {
        content: &'a str,
        kind: Option<Kind>,
        about: &'a [String],
        due: Option<NaiveDate>,
        repeat: Option<Repeat>,
    },
    Forget {
        what: &'a str,
    },
    Reorganize,
}

#[derive(Debug, Deserialize)]
pub struct Plan {
    #[serde(default)]
    pub actions: Vec<Action>,
    #[serde(default)]
    pub tell_user: String,
}

#[derive(Debug, Deserialize)]
pub struct Action {
    pub op: String,
    pub name: String,
    #[serde(default)]
    pub rename_from: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub due: Option<String>,
    #[serde(default)]
    pub repeat: Option<String>,
    #[serde(default)]
    pub notice_days: Option<u32>,
    #[serde(default)]
    pub expires: Option<String>,
    #[serde(default)]
    pub links: Option<Vec<String>>,
    #[serde(default)]
    pub aliases: Option<Vec<String>>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub change: Option<String>,
}

/// Ask the curator for a plan. `None` when there is no curator or it
/// failed; the caller falls back.
pub async fn plan(
    engine: &Engine,
    index: &Index,
    task: &Task<'_>,
    context: &[Memory],
    harness: &str,
    intent: &str,
) -> Option<Plan> {
    let client = engine.ai.curator.as_ref()?;
    let request = request(engine, index, task, context, harness, intent);
    let messages = [Message::system(SYSTEM), Message::user(request.to_string())];
    let reply = match tokio::time::timeout(TIMEOUT, client.chat(&messages)).await {
        Ok(Ok(r)) => r.content,
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "curator failed");
            return None;
        }
        Err(_) => {
            tracing::warn!("curator timed out");
            return None;
        }
    };
    match parse_plan(&reply) {
        Some(p) => Some(p),
        None => {
            tracing::warn!("curator answered without a readable plan");
            None
        }
    }
}

fn request(
    engine: &Engine,
    index: &Index,
    task: &Task<'_>,
    context: &[Memory],
    harness: &str,
    intent: &str,
) -> Value {
    let mut budget = CONTEXT_BUDGET;
    let existing: Vec<Value> = context
        .iter()
        .map(|m| {
            let body = if m.front.verbatim {
                format!(
                    "[verbatim document, {} characters, not shown]",
                    m.body.chars().count()
                )
            } else {
                let take = budget.min(m.body.len());
                budget -= take;
                m.body.chars().take(take).collect()
            };
            json!({
                "name": m.front.name, "description": m.front.description,
                "kind": m.front.kind.as_str(), "due": m.front.due, "repeat": m.front.repeat,
                "expires": m.front.expires, "verbatim": m.front.verbatim, "links": m.front.links,
                "aliases": m.front.aliases, "updated": m.front.updated, "body": body,
            })
        })
        .collect();
    let all: Vec<Value> = index
        .entries
        .iter()
        .map(|e| json!({ "name": e.name, "description": e.description, "kind": e.kind.as_str() }))
        .collect();
    let task = match task {
        Task::Remember {
            content,
            kind,
            about,
            due,
            repeat,
        } => json!({
            "task": "remember",
            "new_information": content,
            "kind_hint": kind.map(Kind::as_str),
            "about_memories": about,
            "due": due, "repeat": repeat,
        }),
        Task::Forget { what } => json!({
            "task": "forget",
            "remove_this_information": what,
            "note": "Remove only this information. Archive a memory only if nothing useful is left.",
        }),
        Task::Reorganize => json!({
            "task": "reorganize",
            "note": "Look at all memories and restructure where it makes them easier to find and read. Return no actions if the structure is already good.",
        }),
    };
    json!({
        "today": engine.now().date_naive(),
        "harness": harness,
        "user_intent": intent,
        "request": task,
        "relevant_memories": existing,
        "all_memory_names": all,
    })
}

/// The JSON object in a reply, with or without code fences around it.
pub fn parse_plan(reply: &str) -> Option<Plan> {
    let start = reply.find('{')?;
    let end = reply.rfind('}')?;
    serde_json::from_str(reply.get(start..=end)?).ok()
}

/// What applying a plan did.
#[derive(Debug, Default)]
pub struct Applied {
    pub lines: Vec<String>,
    pub masked: Vec<&'static str>,
    pub changed: u32,
}

fn date(s: &Option<String>) -> Option<NaiveDate> {
    s.as_deref()
        .and_then(|s| NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok())
}

fn clean_names(names: &Option<Vec<String>>) -> Option<Vec<String>> {
    names.as_ref().map(|v| {
        let mut out: Vec<String> = v.iter().filter(|n| valid_name(n)).cloned().collect();
        out.sort();
        out.dedup();
        out
    })
}

/// Check and carry out a plan. Every write is logged on the memory it
/// touches; nothing is hard deleted.
pub async fn apply(
    engine: &Engine,
    plan: &Plan,
    harness: &str,
    intent: &str,
) -> Result<Applied, OpError> {
    let mut out = Applied::default();
    let now = engine.now();
    let mut archived_names: BTreeMap<String, Vec<String>> = BTreeMap::new();
    // Archives first, so a merge can take over the archived memory's name.
    let (archives, writes): (Vec<&Action>, Vec<&Action>) =
        plan.actions.iter().partition(|a| a.op == "archive");
    for a in archives {
        let index = engine.index().await?;
        let Some(entry) = index.resolve(&a.name) else {
            continue;
        };
        let name = entry.name.clone();
        let mut aliases = entry.aliases.clone();
        aliases.push(name.clone());
        if engine.archive(&name).await? {
            archived_names.insert(name.clone(), aliases);
            out.lines.push(format!("archived `{name}`"));
            out.changed += 1;
        }
    }
    for a in writes {
        if a.op != "create" && a.op != "update" {
            continue;
        }
        let name = if valid_name(&a.name) {
            a.name.clone()
        } else {
            slugify(&a.name)
        };
        let index = engine.index().await?;
        let from = a
            .rename_from
            .as_deref()
            .and_then(|f| index.resolve(f))
            .map(|e| e.name.clone())
            .filter(|f| *f != name);
        let existing_name = index
            .resolve(&name)
            .map(|e| e.name.clone())
            .or_else(|| from.clone());
        let existing = match &existing_name {
            Some(n) => engine.read_file(n).await?,
            None => None,
        };
        let (mut m, cond, created) = match existing {
            Some((m, etag)) if Some(m.name()) == existing_name.as_deref() && m.name() == name => {
                (m, Cond::IfMatch(etag), false)
            }
            Some((old, _)) => {
                // A rename: a new file under the new name keeps the old one's
                // content, log and names.
                let mut m = old.clone();
                m.front.name = name.clone();
                if !m.front.aliases.contains(&old.front.name) {
                    m.front.aliases.push(old.front.name.clone());
                }
                (m, Cond::IfNoneMatch, false)
            }
            None => (
                Memory::new(
                    Front::new(
                        &name,
                        a.description.as_deref().unwrap_or(""),
                        Kind::Lasting,
                        now,
                    ),
                    "",
                ),
                Cond::IfNoneMatch,
                true,
            ),
        };
        let renamed_from = if m.front.aliases.iter().any(|x| Some(x) == from.as_ref()) {
            from.clone()
        } else {
            None
        };
        let f = &mut m.front;
        if let Some(d) = a.description.as_deref().filter(|d| !d.trim().is_empty()) {
            f.description = d.trim().to_string();
        }
        if f.description.is_empty() {
            f.description = format!("Use when the topic is {}.", name.replace('-', " "));
        }
        if let Some(k) = a.kind.as_deref().and_then(Kind::parse) {
            f.kind = k;
        }
        if a.due.is_some() {
            f.due = date(&a.due);
        }
        if a.repeat.is_some() {
            f.repeat = a.repeat.as_deref().and_then(Repeat::parse);
        }
        if a.notice_days.is_some() {
            f.notice_days = a.notice_days;
        }
        if a.expires.is_some() {
            f.expires = date(&a.expires);
        }
        if f.kind == Kind::Fading && f.expires.is_none() {
            f.expires = Some(
                now.date_naive() + chrono::Duration::days(crate::reminders::DEFAULT_FADE_DAYS),
            );
        }
        if let Some(links) = clean_names(&a.links) {
            f.links = links.into_iter().filter(|l| *l != name).collect();
        }
        if let Some(aliases) = clean_names(&a.aliases) {
            for alias in aliases {
                if alias != name && !f.aliases.contains(&alias) {
                    f.aliases.push(alias);
                }
            }
        }
        for (old, names) in &archived_names {
            if f.aliases.contains(old) || a.aliases.as_ref().is_some_and(|v| v.contains(old)) {
                for n in names {
                    if *n != name && !f.aliases.contains(n) {
                        f.aliases.push(n.clone());
                    }
                }
            }
        }
        f.updated = now;
        if let Some(body) = &a.body {
            if m.front.verbatim {
                // The text of a verbatim document is never rewritten.
            } else {
                let body: String = body.chars().take(MAX_BODY).collect();
                let (masked, found) = mask_secrets(&body);
                for w in found {
                    if !out.masked.contains(&w) {
                        out.masked.push(w);
                    }
                }
                m.body = masked.trim().to_string();
            }
        }
        if m.body.trim().is_empty() && !m.front.verbatim {
            continue;
        }
        let verb = match (created, &renamed_from) {
            (true, _) => "created".to_string(),
            (false, Some(old)) => format!("renamed from {old}"),
            (false, None) => "updated".to_string(),
        };
        let change = a.change.as_deref().unwrap_or("").trim();
        let action = if change.is_empty() {
            verb.clone()
        } else {
            format!("{verb}: {change}")
        };
        m.record(LogLine::new(now, harness, intent, &action));
        engine.write(&m, cond).await?;
        if let Some(old) = &renamed_from {
            engine.archive(old).await?;
        }
        out.lines.push(if change.is_empty() {
            format!("{verb} `{}`", m.name())
        } else {
            format!("{verb} `{}`: {change}", m.name())
        });
        out.changed += 1;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_parse_with_or_without_fences() {
        let p = parse_plan(
            "```json\n{\"actions\":[{\"op\":\"create\",\"name\":\"a\",\"body\":\"b\"}],\"tell_user\":\"ok\"}\n```",
        )
        .unwrap();
        assert_eq!(p.actions.len(), 1);
        assert_eq!(p.tell_user, "ok");
        assert!(parse_plan("no json here").is_none());
    }
}
