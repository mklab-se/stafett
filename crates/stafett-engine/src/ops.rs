//! Every operation, once: `checkin`, `recall`, `remember`, `forget`, `log`,
//! `list` and `reorganize`. The CLI commands and both MCP servers are built
//! from [`all`]. Every call carries the harness's `intent` (what the user
//! asked) and which `harness` it is; every answer starts with the reminders
//! that are due.

use std::collections::BTreeSet;

use base64::Engine as _;
use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Value, json};
use stafett_core::mask::mask_secrets;
use stafett_core::memory::{slugify, valid_name};
use stafett_core::{Cond, Front, Kind, LogLine, Memory, Repeat};

use crate::Engine;
use crate::curator::{self, Task};
use crate::index::{Entry, Index};
use crate::reminders::{self, Housekeeping};
use crate::router;

/// Who Stafett itself is in change logs.
pub const SELF: &str = "stafett";
/// Changes after which the curator reorganizes on its own.
pub const REORGANIZE_EVERY: u32 = 20;
/// Longest text a `remember` takes (documents included).
pub const MAX_CONTENT: usize = 400_000;
/// Hand-offs this recent show in a check-in.
pub const HANDOFF_DAYS: i64 = 3;

#[derive(Debug, thiserror::Error)]
pub enum OpError {
    #[error("{0}")]
    Bad(String),
    #[error("{0}")]
    NotFound(String),
    #[error("the memory '{0}' changed while it was being written; try again")]
    Conflict(String),
    #[error("memory store: {0}")]
    Store(String),
}

/// One operation: its tool name, description and input schema.
pub struct OpDef {
    pub name: &'static str,
    pub description: &'static str,
    pub schema: fn() -> Value,
    pub read_only: bool,
}

fn base(props: Value, required: &[&str]) -> Value {
    let mut p = json!({
        "intent": { "type": "string", "description": "What the user asked or is doing, in a few words (e.g. 'monthly bookkeeping', 'reply to the car dealer')." },
        "harness": { "type": "string", "description": "Which assistant is calling, e.g. 'Claude Code', 'Claude Cowork', 'ChatGPT Dot', 'Codex', 'Gemini', 'Microsoft Copilot', 'GitHub Copilot'." }
    });
    if let (Some(p), Some(extra)) = (p.as_object_mut(), props.as_object()) {
        for (k, v) in extra {
            p.insert(k.clone(), v.clone());
        }
    }
    let mut req = vec!["intent", "harness"];
    req.extend_from_slice(required);
    json!({ "type": "object", "properties": p, "required": req, "additionalProperties": false })
}

fn names_prop(what: &str) -> Value {
    json!({ "type": "array", "items": { "type": "string" }, "description": what })
}

static OPS: &[OpDef] = &[
    OpDef {
        name: "checkin",
        description: "Call once at the start of every conversation, before answering. Returns due reminders (tell the user), recent work handed over from other assistants (offer to continue it), and short summaries of shared memories that fit what the user is doing. Cheap and fast.",
        schema: || base(json!({}), &[]),
        read_only: false,
    },
    OpDef {
        name: "recall",
        description: "Read shared memories in full: the ones that fit the intent, or the ones named. Use before work where agreements, preferences or earlier progress from other assistants may matter. `details` also returns linked full documents (e.g. a contract); `log` adds who changed what.",
        schema: || {
            base(
                json!({
                    "names": names_prop("Memory names to read (optional; otherwise picked from the intent)."),
                    "details": { "type": "boolean", "description": "Also return linked detail documents in full." },
                    "log": { "type": "boolean", "description": "Include each memory's change log." }
                }),
                &[],
            )
        },
        read_only: true,
    },
    OpDef {
        name: "remember",
        description: "Share something another assistant should know: an agreement or preference, how something is done, work in progress or a hand-off, or a reminder. Stafett files it (updating, merging or creating memories). Then tell the user in one line what you shared (the answer gives the line). Do not share passwords, keys or card numbers. To keep a whole document (the user asked, or it is clearly important), pass it in `document`.",
        schema: || {
            base(
                json!({
                    "content": { "type": "string", "description": "What to remember, written so another assistant understands it without this conversation." },
                    "kind": { "type": "string", "enum": ["lasting", "fading", "reminder"], "description": "lasting: knowledge and agreements; fading: what happened or open threads (fades in about two weeks); reminder: to be shown to the user unasked (with due, or in a situation the content describes)." },
                    "about": names_prop("Names of existing memories this belongs to (optional)."),
                    "due": { "type": "string", "description": "For a dated reminder: YYYY-MM-DD." },
                    "repeat": { "type": "string", "enum": ["yearly", "monthly", "weekly"], "description": "For a repeating dated reminder." },
                    "notice_days": { "type": "integer", "description": "Days ahead a dated reminder starts showing (default 7)." },
                    "document": {
                        "type": "object",
                        "description": "A whole document to keep verbatim as a detail memory: Markdown in `markdown`, or a file in `base64` with its `filename` (converted to Markdown).",
                        "properties": {
                            "title": { "type": "string" },
                            "markdown": { "type": "string" },
                            "base64": { "type": "string" },
                            "filename": { "type": "string" }
                        },
                        "required": ["title"]
                    }
                }),
                &[],
            )
        },
        read_only: false,
    },
    OpDef {
        name: "forget",
        description: "Take something back: archive the named memories, or remove a described piece of information (for example when the user says 'don't share that').",
        schema: || {
            base(
                json!({
                    "names": names_prop("Memories to archive."),
                    "what": { "type": "string", "description": "Information to remove from the memories, described in words." }
                }),
                &[],
            )
        },
        read_only: false,
    },
    OpDef {
        name: "log",
        description: "Who did what in the shared memory, newest first: which assistant changed which memory, when and why.",
        schema: || {
            base(
                json!({
                    "names": names_prop("Only these memories (optional)."),
                    "since": { "type": "string", "description": "Only changes on or after this date, YYYY-MM-DD." },
                    "limit": { "type": "integer", "description": "At most this many lines (default 30)." }
                }),
                &[],
            )
        },
        read_only: true,
    },
    OpDef {
        name: "list",
        description: "Every shared memory by name, kind and description.",
        schema: || base(json!({}), &[]),
        read_only: true,
    },
    OpDef {
        name: "reorganize",
        description: "Have Stafett restructure all memories (merge, split, rename, sharpen descriptions). Runs on its own now and then; call it only when the user asks.",
        schema: || base(json!({}), &[]),
        read_only: false,
    },
];

pub fn all() -> &'static [OpDef] {
    OPS
}

#[derive(Debug, Deserialize, Default)]
struct Common {
    #[serde(default)]
    intent: String,
    #[serde(default)]
    harness: String,
}

#[derive(Debug, Deserialize, Default)]
struct RecallArgs {
    #[serde(default)]
    names: Vec<String>,
    #[serde(default)]
    details: bool,
    #[serde(default)]
    log: bool,
}

#[derive(Debug, Deserialize, Default)]
struct Document {
    #[serde(default)]
    title: String,
    #[serde(default)]
    markdown: Option<String>,
    #[serde(default)]
    base64: Option<String>,
    #[serde(default)]
    filename: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct RememberArgs {
    #[serde(default)]
    content: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    about: Vec<String>,
    #[serde(default)]
    due: Option<String>,
    #[serde(default)]
    repeat: Option<String>,
    #[serde(default)]
    notice_days: Option<u32>,
    #[serde(default)]
    document: Option<Document>,
}

#[derive(Debug, Deserialize, Default)]
struct ForgetArgs {
    #[serde(default)]
    names: Vec<String>,
    #[serde(default)]
    what: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct LogArgs {
    #[serde(default)]
    names: Vec<String>,
    #[serde(default)]
    since: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

fn args<T: for<'de> Deserialize<'de> + Default>(v: &Value) -> Result<T, OpError> {
    if v.is_null() {
        return Ok(T::default());
    }
    serde_json::from_value(v.clone()).map_err(|e| OpError::Bad(format!("arguments: {e}")))
}

fn harness_of(c: &Common) -> String {
    let h = c.harness.trim();
    if h.is_empty() {
        "an assistant".into()
    } else {
        h.chars().take(60).collect()
    }
}

/// Run an operation by name.
pub async fn run(engine: &Engine, op: &str, raw: Value) -> Result<String, OpError> {
    let common: Common = args(&raw)?;
    let harness = harness_of(&common);
    let intent = common.intent.trim().to_string();
    let answer = match op {
        "checkin" => return checkin(engine, &harness, &intent).await,
        "recall" => recall(engine, &harness, &intent, args(&raw)?).await?,
        "remember" => {
            let _guard = engine.write.lock().await;
            remember(engine, &harness, &intent, args(&raw)?).await?
        }
        "forget" => {
            let _guard = engine.write.lock().await;
            forget(engine, &harness, &intent, args(&raw)?).await?
        }
        "log" => log(engine, args(&raw)?).await?,
        "list" => list(engine).await?,
        "reorganize" => {
            let _guard = engine.write.lock().await;
            reorganize(engine, &harness, &intent).await?
        }
        other => return Err(OpError::Bad(format!("unknown operation '{other}'"))),
    };
    let index = engine.index().await?;
    let due = due_block(engine, &index);
    Ok(if due.is_empty() {
        answer
    } else {
        format!("{due}\n{answer}")
    })
}

/// Whether enough has changed for the curator to look at everything again.
pub async fn needs_reorganize(engine: &Engine) -> bool {
    engine.ai.curator.is_some()
        && engine
            .index()
            .await
            .is_ok_and(|i| i.changes_since_reorganize >= REORGANIZE_EVERY)
}

fn due_block(engine: &Engine, index: &Index) -> String {
    let today = engine.now().date_naive();
    let mut due: Vec<&Entry> = index
        .entries
        .iter()
        .filter(|e| reminders::is_due(e, today))
        .collect();
    if due.is_empty() {
        return String::new();
    }
    due.sort_by_key(|e| e.due);
    let mut out = String::from("## Reminders due (tell the user)\n");
    for e in due {
        let d = e.due.unwrap_or(today);
        out.push_str(&format!(
            "- **{}** ({}, {}): {}\n",
            e.name,
            reminders::when(d, today),
            d,
            e.description
        ));
    }
    out
}

async fn housekeeping(engine: &Engine) -> Result<(), OpError> {
    let today = engine.now().date_naive();
    let index = engine.index().await?;
    for e in &index.entries {
        match reminders::housekeeping(e, today) {
            Some(Housekeeping::Archive) => {
                engine.archive(&e.name).await?;
            }
            Some(Housekeeping::Roll(next)) => {
                if let Some((mut m, etag)) = engine.read_file(&e.name).await? {
                    m.front.due = Some(next);
                    m.record(LogLine::new(
                        engine.now(),
                        SELF,
                        "housekeeping",
                        &format!("next reminder {next}"),
                    ));
                    match engine.write(&m, Cond::IfMatch(etag)).await {
                        Ok(()) | Err(OpError::Conflict(_)) => {}
                        Err(e) => return Err(e),
                    }
                }
            }
            None => {}
        }
    }
    Ok(())
}

fn summary(body: &str, max: usize) -> String {
    let flat = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max {
        let cut: String = flat.chars().take(max).collect();
        format!("{cut}…")
    } else {
        flat
    }
}

async fn checkin(engine: &Engine, harness: &str, intent: &str) -> Result<String, OpError> {
    {
        let _guard = engine.write.lock().await;
        housekeeping(engine).await?;
    }
    let index = engine.index().await?;
    let now = engine.now();
    let today = now.date_naive();
    let mut out = due_block(engine, &index);

    let mut shown: BTreeSet<String> = index
        .entries
        .iter()
        .filter(|e| reminders::is_due(e, today))
        .map(|e| e.name.clone())
        .collect();

    let mut handoffs: Vec<&Entry> = index
        .entries
        .iter()
        .filter(|e| {
            e.kind == Kind::Fading
                && !e.detail
                && now - e.updated <= chrono::Duration::days(HANDOFF_DAYS)
                && !shown.contains(&e.name)
        })
        .collect();
    handoffs.sort_by_key(|e| (e.last_harness == harness, std::cmp::Reverse(e.updated)));
    handoffs.truncate(5);
    if !handoffs.is_empty() {
        out.push_str("\n## Recent work from assistants (offer to continue where it fits)\n");
        for e in &handoffs {
            out.push_str(&format!(
                "- `{}`: {} (by {}, {})\n",
                e.name,
                e.description,
                if e.last_harness.is_empty() {
                    "an assistant"
                } else {
                    &e.last_harness
                },
                e.updated.format("%Y-%m-%d %H:%M UTC")
            ));
            shown.insert(e.name.clone());
        }
    }

    let candidates: Vec<&Entry> = index
        .entries
        .iter()
        .filter(|e| !e.detail && e.due.is_none() && !shown.contains(&e.name))
        .collect();
    let picks = router::route(engine.ai.router.as_deref(), intent, &candidates, 4).await;
    if !picks.is_empty() {
        out.push_str("\n## Shared memories that fit this conversation\n");
        for p in &picks {
            let Some(m) = engine.read(&index, &p.name).await? else {
                continue;
            };
            let label = if m.front.kind == Kind::Reminder {
                " (reminder: tell the user)"
            } else {
                ""
            };
            out.push_str(&format!(
                "- `{}`{label}: {} {}\n",
                m.front.name,
                m.front.description,
                summary(&m.body, 300)
            ));
        }
        out.push_str(
            "\nCall `recall` with these names to read them in full before relying on them.\n",
        );
    }
    if out.trim().is_empty() {
        out = "Nothing in Stafett for this conversation yet.\n".into();
    }
    out.push_str(&format!(
        "\n({} shared memories in all. When you learn something another assistant should know, `remember` it and tell the user in one line.)",
        index.entries.len()
    ));
    Ok(out.trim_start().to_string())
}

async fn recall(
    engine: &Engine,
    _harness: &str,
    intent: &str,
    a: RecallArgs,
) -> Result<String, OpError> {
    let index = engine.index().await?;
    let mut names: Vec<String> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    if a.names.is_empty() {
        let candidates: Vec<&Entry> = index.entries.iter().filter(|e| !e.detail).collect();
        names = router::route(engine.ai.router.as_deref(), intent, &candidates, 6)
            .await
            .into_iter()
            .map(|p| p.name)
            .collect();
    } else {
        for n in &a.names {
            match index.resolve(n.trim()) {
                Some(e) => names.push(e.name.clone()),
                None => missing.push(n.clone()),
            }
        }
    }
    names.dedup();
    let mut out = String::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut details: Vec<String> = Vec::new();
    for name in &names {
        let Some(m) = engine.read(&index, name).await? else {
            continue;
        };
        seen.insert(m.front.name.clone());
        for l in &m.front.links {
            if index.get(l).is_some_and(|e| e.detail) && !details.contains(l) {
                details.push(l.clone());
            }
        }
        out.push_str(&m.for_harness(a.log));
        out.push_str("\n\n");
    }
    if a.details {
        for d in &details {
            if seen.contains(d) {
                continue;
            }
            if let Some(m) = engine.read(&index, d).await? {
                seen.insert(d.clone());
                out.push_str(&m.for_harness(a.log));
                out.push_str("\n\n");
            }
        }
    } else {
        let more: Vec<&String> = details.iter().filter(|d| !seen.contains(*d)).collect();
        if !more.is_empty() {
            out.push_str(&format!(
                "Full documents linked: {}. Recall them by name (or with details=true) when you need the exact text.\n",
                more.iter().map(|d| format!("`{d}`")).collect::<Vec<_>>().join(", ")
            ));
        }
    }
    if !missing.is_empty() {
        out.push_str(&format!("No memory named: {}.\n", missing.join(", ")));
    }
    if out.trim().is_empty() {
        out = "No shared memory fits this. Go ahead without one.".into();
    }
    Ok(out.trim_end().to_string())
}

async fn markdown_of(engine: &Engine, doc: &Document) -> Result<String, OpError> {
    if let Some(md) = &doc.markdown {
        return Ok(md.clone());
    }
    let Some(b64) = &doc.base64 else {
        return Err(OpError::Bad(
            "a document needs `markdown` or `base64` with `filename`".into(),
        ));
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|_| OpError::Bad("document.base64 is not valid base64".into()))?;
    let filename = doc.filename.as_deref().unwrap_or("").to_ascii_lowercase();
    let texty = [
        ".md",
        ".markdown",
        ".txt",
        ".csv",
        ".json",
        ".yaml",
        ".yml",
        ".html",
        ".htm",
        ".xml",
    ];
    if texty.iter().any(|ext| filename.ends_with(ext)) || filename.is_empty() {
        return String::from_utf8(bytes).map_err(|_| {
            OpError::Bad("the document is not text; convert it to Markdown (markitdown) and pass it in `markdown`".into())
        });
    }
    match &engine.converter {
        Some(c) => c.to_markdown(&filename, &bytes).await.map_err(|e| {
            OpError::Bad(format!(
                "could not convert '{filename}' to Markdown ({e}); convert it yourself and pass it in `document.markdown`"
            ))
        }),
        None => Err(OpError::Bad(format!(
            "Stafett cannot convert '{filename}' itself here: convert it to Markdown first (for example with markitdown) and pass it in `document.markdown`"
        ))),
    }
}

/// Store a whole document as a verbatim detail memory; its name.
async fn store_document(
    engine: &Engine,
    harness: &str,
    intent: &str,
    doc: &Document,
) -> Result<(String, Vec<&'static str>), OpError> {
    let text = markdown_of(engine, doc).await?;
    if text.chars().count() > MAX_CONTENT {
        return Err(OpError::Bad(format!(
            "the document is longer than {MAX_CONTENT} characters; keep only the part that matters"
        )));
    }
    let title = if doc.title.trim().is_empty() {
        doc.filename.clone().unwrap_or_else(|| "document".into())
    } else {
        doc.title.trim().to_string()
    };
    let index = engine.index().await?;
    let base = slugify(&format!("{title} document"));
    let mut name = base.clone();
    let mut n = 2;
    while index.resolve(&name).is_some() {
        name = slugify(&format!("{base} {n}"));
        n += 1;
    }
    let (masked, found) = mask_secrets(&text);
    let mut front = Front::new(
        &name,
        &format!("Use when the exact full text of '{title}' is needed (verbatim document)."),
        Kind::Lasting,
        engine.now(),
    );
    front.verbatim = true;
    front.detail = true;
    let mut m = Memory::new(front, &masked);
    m.record(LogLine::new(
        engine.now(),
        harness,
        intent,
        &format!("stored verbatim document '{title}'"),
    ));
    engine.write(&m, Cond::IfNoneMatch).await?;
    Ok((name, found))
}

async fn remember(
    engine: &Engine,
    harness: &str,
    intent: &str,
    a: RememberArgs,
) -> Result<String, OpError> {
    let content = a.content.trim().to_string();
    if content.is_empty() && a.document.is_none() {
        return Err(OpError::Bad(
            "`content` is empty: say what to remember".into(),
        ));
    }
    if content.chars().count() > MAX_CONTENT {
        return Err(OpError::Bad(
            "`content` is too long; pass long texts as a `document`".into(),
        ));
    }
    let kind = match a.kind.as_deref() {
        Some(k) => Some(Kind::parse(k).ok_or_else(|| OpError::Bad(format!("unknown kind '{k}'")))?),
        None => None,
    };
    let due = match a.due.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
        Some(d) => Some(
            NaiveDate::parse_from_str(d, "%Y-%m-%d")
                .map_err(|_| OpError::Bad(format!("due '{d}' is not YYYY-MM-DD")))?,
        ),
        None => None,
    };
    let repeat = a.repeat.as_deref().and_then(Repeat::parse);
    let kind = if due.is_some() {
        Some(Kind::Reminder)
    } else {
        kind
    };

    let mut masked_kinds: Vec<&'static str> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    let mut about = a.about.clone();
    let mut detail: Option<String> = None;
    let mut content = content;
    let mut note = String::new();
    if let Some(doc) = &a.document {
        let (name, found) = store_document(engine, harness, intent, doc).await?;
        masked_kinds.extend(found);
        lines.push(format!("stored the full document as `{name}`"));
        if content.is_empty() {
            content = format!("A document '{}' was shared.", doc.title.trim());
        }
        note = format!(
            "\n\n(The full document is kept verbatim as the detail memory `{name}`: link to it from the memory that summarizes it.)"
        );
        about.push(name.clone());
        detail = Some(name);
    }
    let (content, found) = mask_secrets(&content);
    for f in found {
        if !masked_kinds.contains(&f) {
            masked_kinds.push(f);
        }
    }

    let index = engine.index().await?;
    let mut context_names: Vec<String> = about
        .iter()
        .filter_map(|n| index.resolve(n).map(|e| e.name.clone()))
        .collect();
    let candidates: Vec<&Entry> = index.entries.iter().filter(|e| !e.detail).collect();
    for p in router::route(
        engine.ai.router.as_deref(),
        &format!("{intent}\n{content}"),
        &candidates,
        8,
    )
    .await
    {
        if !context_names.contains(&p.name) {
            context_names.push(p.name);
        }
    }
    let mut context = Vec::new();
    for n in &context_names {
        if let Some(m) = engine.read(&index, n).await? {
            context.push(m);
        }
    }

    let for_curator = format!("{content}{note}");
    let task = Task::Remember {
        content: &for_curator,
        kind,
        about: &about,
        due,
        repeat,
    };
    let mut tell = String::new();
    let mut touched: Vec<String> = Vec::new();
    match curator::plan(engine, &index, &task, &context, harness, intent).await {
        Some(plan) if !plan.actions.is_empty() => {
            let applied = curator::apply(engine, &plan, harness, intent).await?;
            for w in applied.masked {
                if !masked_kinds.contains(&w) {
                    masked_kinds.push(w);
                }
            }
            touched = plan.actions.iter().map(|a| a.name.clone()).collect();
            lines.extend(applied.lines);
            tell = plan.tell_user.clone();
            bump(engine, applied.changed).await?;
        }
        Some(plan) => {
            tell = plan.tell_user.clone();
            if detail.is_some() {
                touched = fallback(
                    engine,
                    harness,
                    intent,
                    &content,
                    kind,
                    &about,
                    due,
                    repeat,
                    a.notice_days,
                    &mut lines,
                )
                .await?;
            }
        }
        None => {
            touched = fallback(
                engine,
                harness,
                intent,
                &content,
                kind,
                &about,
                due,
                repeat,
                a.notice_days,
                &mut lines,
            )
            .await?;
            bump(engine, 1).await?;
        }
    }
    if let Some(d) = &detail {
        ensure_linked(engine, harness, intent, d, &touched, &mut lines).await?;
    }
    if tell.trim().is_empty() {
        tell = format!("Shared with Stafett: {}", summary(&content, 100));
    }
    let mut out = String::from("Done in Stafett:\n");
    for l in &lines {
        out.push_str(&format!("- {l}\n"));
    }
    if !masked_kinds.is_empty() {
        out.push_str(&format!(
            "- masked before storing: {} (Stafett never keeps these)\n",
            masked_kinds.join(", ")
        ));
    }
    out.push_str(&format!(
        "\nTell the user in one line: \"{}\" If they say not to share it, call `forget` with what to remove.",
        tell.trim()
    ));
    Ok(out)
}

async fn bump(engine: &Engine, changed: u32) -> Result<(), OpError> {
    if changed > 0 {
        engine
            .update_index(move |i| {
                i.changes_since_reorganize = i.changes_since_reorganize.saturating_add(changed)
            })
            .await?;
    }
    Ok(())
}

/// Without a curator: append to the memory named in `about`, or save a new
/// memory named from the content. The next curator run tidies it up.
#[allow(clippy::too_many_arguments)]
async fn fallback(
    engine: &Engine,
    harness: &str,
    intent: &str,
    content: &str,
    kind: Option<Kind>,
    about: &[String],
    due: Option<NaiveDate>,
    repeat: Option<Repeat>,
    notice_days: Option<u32>,
    lines: &mut Vec<String>,
) -> Result<Vec<String>, OpError> {
    let now = engine.now();
    let index = engine.index().await?;
    let target = about
        .iter()
        .filter_map(|n| index.resolve(n))
        .find(|e| !e.verbatim)
        .map(|e| e.name.clone());
    if let Some(name) = target
        && let Some((mut m, etag)) = engine.read_file(&name).await?
    {
        m.body = format!("{}\n\n{}", m.body.trim(), content.trim());
        m.front.updated = now;
        if let Some(k) = kind {
            m.front.kind = k;
        }
        if due.is_some() {
            m.front.due = due;
            m.front.repeat = repeat;
            m.front.notice_days = notice_days;
        }
        m.record(LogLine::new(
            now,
            harness,
            intent,
            "updated: added new information",
        ));
        engine.write(&m, Cond::IfMatch(etag)).await?;
        lines.push(format!("added to `{name}`"));
        return Ok(vec![name]);
    }
    let words: Vec<&str> = content.split_whitespace().take(6).collect();
    let mut name = slugify(&words.join(" "));
    let mut n = 2;
    while index.resolve(&name).is_some() {
        name = slugify(&format!("{} {n}", words.join(" ")));
        n += 1;
    }
    let description = if intent.is_empty() {
        format!("Use when the topic is {}.", summary(content, 120))
    } else {
        format!(
            "Use when the topic is {} ({}).",
            summary(intent, 80),
            summary(content, 80)
        )
    };
    let mut front = Front::new(&name, &description, kind.unwrap_or(Kind::Lasting), now);
    front.due = due;
    front.repeat = repeat;
    front.notice_days = notice_days;
    if front.kind == Kind::Fading {
        front.expires =
            Some(now.date_naive() + chrono::Duration::days(reminders::DEFAULT_FADE_DAYS));
    }
    front.links = about.iter().filter(|n| valid_name(n)).cloned().collect();
    let mut m = Memory::new(front, content);
    m.record(LogLine::new(now, harness, intent, "created"));
    engine.write(&m, Cond::IfNoneMatch).await?;
    lines.push(format!("created `{name}`"));
    Ok(vec![name])
}

/// A stored document must be reachable from a summary memory.
async fn ensure_linked(
    engine: &Engine,
    harness: &str,
    intent: &str,
    detail: &str,
    touched: &[String],
    lines: &mut Vec<String>,
) -> Result<(), OpError> {
    let index = engine.index().await?;
    if index
        .entries
        .iter()
        .any(|e| e.name != detail && e.links.iter().any(|l| l == detail))
    {
        return Ok(());
    }
    let Some(target) = touched
        .iter()
        .filter_map(|n| index.resolve(n))
        .find(|e| e.name != detail)
        .map(|e| e.name.clone())
    else {
        return Ok(());
    };
    if let Some((mut m, etag)) = engine.read_file(&target).await? {
        m.front.links.push(detail.to_string());
        m.front.updated = engine.now();
        m.record(LogLine::new(
            engine.now(),
            harness,
            intent,
            &format!("linked {detail}"),
        ));
        engine.write(&m, Cond::IfMatch(etag)).await?;
        lines.push(format!("linked `{detail}` from `{target}`"));
    }
    Ok(())
}

async fn forget(
    engine: &Engine,
    harness: &str,
    intent: &str,
    a: ForgetArgs,
) -> Result<String, OpError> {
    let mut lines = Vec::new();
    let index = engine.index().await?;
    for n in &a.names {
        match index.resolve(n.trim()) {
            Some(e) => {
                let name = e.name.clone();
                if engine.archive(&name).await? {
                    lines.push(format!("archived `{name}`"));
                }
            }
            None => lines.push(format!("no memory named `{n}`")),
        }
    }
    if let Some(what) = a.what.as_deref().map(str::trim).filter(|w| !w.is_empty()) {
        if engine.ai.curator.is_none() {
            return Err(OpError::Bad(
                "removing described information needs the curator (AI); name the memories to archive instead".into(),
            ));
        }
        let index = engine.index().await?;
        let candidates: Vec<&Entry> = index.entries.iter().collect();
        let mut context = Vec::new();
        for p in router::route(engine.ai.router.as_deref(), what, &candidates, 8).await {
            if let Some(m) = engine.read(&index, &p.name).await? {
                context.push(m);
            }
        }
        if context.is_empty() {
            lines.push("nothing in Stafett holds that".into());
        } else {
            match curator::plan(
                engine,
                &index,
                &Task::Forget { what },
                &context,
                harness,
                intent,
            )
            .await
            {
                Some(plan) => {
                    let applied = curator::apply(engine, &plan, harness, intent).await?;
                    if applied.lines.is_empty() {
                        lines.push("nothing needed removing".into());
                    }
                    lines.extend(applied.lines);
                }
                None => {
                    return Err(OpError::Bad(
                        "the curator is unavailable right now; name the memories to archive instead".into(),
                    ));
                }
            }
        }
    }
    if lines.is_empty() {
        return Err(OpError::Bad(
            "say which memories (`names`) or what (`what`) to forget".into(),
        ));
    }
    Ok(format!(
        "Done in Stafett:\n{}",
        lines.iter().map(|l| format!("- {l}\n")).collect::<String>()
    ))
}

async fn log(engine: &Engine, a: LogArgs) -> Result<String, OpError> {
    let index = engine.index().await?;
    let since = match a.since.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => Some(
            NaiveDate::parse_from_str(s, "%Y-%m-%d")
                .map_err(|_| OpError::Bad(format!("since '{s}' is not YYYY-MM-DD")))?,
        ),
        None => None,
    };
    let names: Vec<String> = if a.names.is_empty() {
        index.entries.iter().map(|e| e.name.clone()).collect()
    } else {
        a.names
            .iter()
            .filter_map(|n| index.resolve(n).map(|e| e.name.clone()))
            .collect()
    };
    let mut rows: Vec<(LogLine, String)> = Vec::new();
    for n in names {
        if let Some(m) = engine.read(&index, &n).await? {
            for l in m.log {
                if since.is_none_or(|s| l.at.date_naive() >= s) {
                    rows.push((l, n.clone()));
                }
            }
        }
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.0.at));
    rows.truncate(a.limit.unwrap_or(30).clamp(1, 500));
    if rows.is_empty() {
        return Ok("No changes logged.".into());
    }
    let mut out = String::from("Who did what (newest first):\n");
    for (l, n) in rows {
        out.push_str(&format!(
            "- {} · {} · `{}` · {} · {}\n",
            l.at.format("%Y-%m-%d %H:%M UTC"),
            l.harness,
            n,
            l.intent,
            l.action
        ));
    }
    Ok(out)
}

async fn list(engine: &Engine) -> Result<String, OpError> {
    let index = engine.index().await?;
    if index.entries.is_empty() {
        return Ok("Stafett holds no memories yet.".into());
    }
    let mut out = format!("{} shared memories:\n", index.entries.len());
    for e in &index.entries {
        let mut tags = vec![e.kind.as_str().to_string()];
        if let Some(d) = e.due {
            tags.push(format!("due {d}"));
        }
        if e.verbatim {
            tags.push("verbatim".into());
        }
        out.push_str(&format!(
            "- `{}` ({}): {}\n",
            e.name,
            tags.join(", "),
            e.description
        ));
    }
    Ok(out)
}

async fn reorganize(engine: &Engine, harness: &str, intent: &str) -> Result<String, OpError> {
    if engine.ai.curator.is_none() {
        return Err(OpError::Bad(
            "reorganizing needs the curator (AI), which is not configured".into(),
        ));
    }
    let index = engine.index().await?;
    let mut context = Vec::new();
    for e in &index.entries {
        if let Some(m) = engine.read(&index, &e.name).await? {
            context.push(m);
        }
    }
    let intent = if intent.is_empty() {
        "reorganize"
    } else {
        intent
    };
    let Some(plan) =
        curator::plan(engine, &index, &Task::Reorganize, &context, harness, intent).await
    else {
        return Err(OpError::Bad(
            "the curator is unavailable right now; try again later".into(),
        ));
    };
    let applied = curator::apply(engine, &plan, harness, intent).await?;
    let now = engine.now();
    engine
        .update_index(move |i| {
            i.changes_since_reorganize = 0;
            i.reorganized = Some(now);
        })
        .await?;
    if applied.lines.is_empty() {
        return Ok("Stafett looked at every memory: the structure is fine as it is.".into());
    }
    Ok(format!(
        "Stafett reorganized the memories:\n{}",
        applied
            .lines
            .iter()
            .map(|l| format!("- {l}\n"))
            .collect::<String>()
    ))
}

/// Reorganize in the background when enough has changed (called by the MCP
/// layer after a change, with the engine shared).
pub async fn reorganize_if_due(engine: std::sync::Arc<Engine>) {
    if !needs_reorganize(&engine).await {
        return;
    }
    let _guard = engine.write.lock().await;
    if !needs_reorganize(&engine).await {
        return;
    }
    if let Err(e) = reorganize(&engine, SELF, "periodic reorganize").await {
        tracing::warn!(error = %e, "periodic reorganize failed");
    }
}
