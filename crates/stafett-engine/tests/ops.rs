//! The operations end to end over a folder, without AI (keyword routing and
//! plain filing), plus curator plans applied directly.

use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::json;
use stafett_core::{DirStore, Kind, MemoryStore};
use stafett_engine::curator::{self, Plan};
use stafett_engine::{Ai, Engine};

struct Setup {
    engine: Engine,
    now: Arc<Mutex<DateTime<Utc>>>,
    _dir: tempfile::TempDir,
    store: Arc<DirStore>,
}

fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(DirStore::new(dir.path()));
    let now = Arc::new(Mutex::new(
        Utc.with_ymd_and_hms(2026, 12, 8, 9, 0, 0).unwrap(),
    ));
    let clock = now.clone();
    let engine =
        Engine::new(store.clone(), Ai::none()).with_clock(Arc::new(move || *clock.lock().unwrap()));
    Setup {
        engine,
        now,
        _dir: dir,
        store,
    }
}

impl Setup {
    fn advance(&self, days: i64) {
        let mut n = self.now.lock().unwrap();
        *n += Duration::days(days);
    }
}

#[tokio::test]
async fn remember_then_another_harness_finds_it() {
    let s = setup();
    let out = s
        .engine
        .run(
            "remember",
            json!({
                "intent": "agree on bookkeeping reporting",
                "harness": "Claude Cowork",
                "content": "Monthly bookkeeping reports group transactions by VAT code and list receipts missing.",
                "kind": "lasting"
            }),
        )
        .await
        .unwrap();
    assert!(
        out.contains("created `monthly-bookkeeping-reports-group-transactions-by`"),
        "{out}"
    );
    assert!(out.contains("Tell the user in one line"), "{out}");

    let checkin = s
        .engine
        .run(
            "checkin",
            json!({ "intent": "do the monthly bookkeeping report", "harness": "ChatGPT" }),
        )
        .await
        .unwrap();
    assert!(checkin.contains("Shared memories that fit"), "{checkin}");
    assert!(checkin.contains("VAT code"), "{checkin}");

    let recall = s
        .engine
        .run(
            "recall",
            json!({ "intent": "monthly bookkeeping report", "harness": "ChatGPT", "log": true }),
        )
        .await
        .unwrap();
    assert!(
        recall.contains("group transactions by VAT code"),
        "{recall}"
    );
    assert!(recall.contains("Claude Cowork"), "{recall}");

    let nothing = s
        .engine
        .run(
            "recall",
            json!({ "intent": "write a poem about autumn", "harness": "x" }),
        )
        .await
        .unwrap();
    assert!(nothing.starts_with("No shared memory fits"), "{nothing}");

    let log = s
        .engine
        .run("log", json!({ "intent": "who did what", "harness": "x" }))
        .await
        .unwrap();
    assert!(log.contains("Claude Cowork"), "{log}");
    assert!(log.contains("agree on bookkeeping reporting"), "{log}");
}

#[tokio::test]
async fn about_appends_to_an_existing_memory() {
    let s = setup();
    s.engine
        .run(
            "remember",
            json!({ "intent": "car", "harness": "ChatGPT Dot", "content": "Leasing a car from XYZ.", "kind": "fading" }),
        )
        .await
        .unwrap();
    let list = s.engine.run("list", json!({})).await.unwrap();
    assert!(list.contains("`leasing-a-car-from-xyz` (fading)"), "{list}");
    s.engine
        .run(
            "remember",
            json!({ "intent": "car", "harness": "Claude", "content": "Insurance excess is open.", "about": ["leasing-a-car-from-xyz"] }),
        )
        .await
        .unwrap();
    let recall = s
        .engine
        .run(
            "recall",
            json!({ "intent": "x", "harness": "y", "names": ["leasing-a-car-from-xyz"] }),
        )
        .await
        .unwrap();
    assert!(
        recall.contains("Leasing a car from XYZ.\n\nInsurance excess is open."),
        "{recall}"
    );
    assert!(recall.contains("last change by Claude"), "{recall}");
}

#[tokio::test]
async fn dated_reminders_show_on_every_answer_then_roll() {
    let s = setup();
    s.engine
        .run(
            "remember",
            json!({
                "intent": "remind me of our anniversary",
                "harness": "ChatGPT Dot",
                "content": "Wedding anniversary with Anna",
                "due": "2026-12-12",
                "repeat": "yearly"
            }),
        )
        .await
        .unwrap();
    let list = s
        .engine
        .run("list", json!({ "intent": "x", "harness": "Claude" }))
        .await
        .unwrap();
    assert!(
        list.starts_with("## Reminders due (tell the user)"),
        "{list}"
    );
    assert!(list.contains("in 4 days, 2026-12-12"), "{list}");

    s.advance(10); // 2026-12-18: past the grace days
    let checkin = s
        .engine
        .run("checkin", json!({ "intent": "hello", "harness": "Claude" }))
        .await
        .unwrap();
    assert!(!checkin.contains("Reminders due"), "{checkin}");
    let list = s.engine.run("list", json!({})).await.unwrap();
    assert!(list.contains("due 2027-12-12"), "{list}");
}

#[tokio::test]
async fn fading_memories_show_as_handoffs_then_expire() {
    let s = setup();
    s.engine
        .run(
            "remember",
            json!({ "intent": "read mail", "harness": "ChatGPT Dot", "content": "Waiting for a reply from XYZ about the lease.", "kind": "fading" }),
        )
        .await
        .unwrap();
    let checkin = s
        .engine
        .run(
            "checkin",
            json!({ "intent": "morning", "harness": "Microsoft Copilot" }),
        )
        .await
        .unwrap();
    assert!(checkin.contains("Recent work from assistants"), "{checkin}");
    assert!(checkin.contains("by ChatGPT Dot"), "{checkin}");

    s.advance(15);
    s.engine
        .run("checkin", json!({ "intent": "morning", "harness": "x" }))
        .await
        .unwrap();
    let list = s.engine.run("list", json!({})).await.unwrap();
    assert_eq!(list, "Stafett holds no memories yet.");
    assert_eq!(s.store.list("archive/").await.unwrap().len(), 1);
}

#[tokio::test]
async fn documents_are_kept_verbatim_linked_and_masked() {
    let s = setup();
    let out = s
        .engine
        .run(
            "remember",
            json!({
                "intent": "keep the lease contract",
                "harness": "ChatGPT Dot",
                "content": "Car lease contract from XYZ, 36 months.",
                "document": {
                    "title": "Car lease contract",
                    "markdown": "# Contract\n\n36 months, 1 500 mil per year.\nPaid with 4111 1111 1111 1111."
                }
            }),
        )
        .await
        .unwrap();
    assert!(
        out.contains("stored the full document as `car-lease-contract-document`"),
        "{out}"
    );
    assert!(out.contains("masked before storing: card number"), "{out}");
    assert!(
        out.contains("created `car-lease-contract-from-xyz-36`"),
        "{out}"
    );

    let raw = s
        .store
        .get("car-lease-contract-document.md")
        .await
        .unwrap()
        .unwrap();
    let raw = String::from_utf8(raw.bytes).unwrap();
    assert!(raw.contains("verbatim: true"));
    assert!(raw.contains("[masked: card number]"));
    assert!(!raw.contains("4111"));

    let summary = s
        .engine
        .run(
            "recall",
            json!({ "intent": "car lease contract", "harness": "Claude" }),
        )
        .await
        .unwrap();
    assert!(
        summary.contains("Full documents linked: `car-lease-contract-document`"),
        "{summary}"
    );
    assert!(!summary.contains("1 500 mil"), "{summary}");
    let full = s
        .engine
        .run(
            "recall",
            json!({ "intent": "car lease contract", "harness": "Claude", "details": true }),
        )
        .await
        .unwrap();
    assert!(full.contains("1 500 mil per year"), "{full}");
}

#[tokio::test]
async fn curator_plans_merge_rename_and_respect_verbatim() {
    let s = setup();
    for (content, kind) in [
        ("The car lease runs 36 months.", "lasting"),
        ("Car lease: 1500 mil per year.", "lasting"),
    ] {
        s.engine
            .run(
                "remember",
                json!({ "intent": "car", "harness": "Dot", "content": content, "kind": kind }),
            )
            .await
            .unwrap();
    }
    s.engine
        .run(
            "remember",
            json!({ "intent": "contract", "harness": "Dot", "content": "x", "document": { "title": "Lease", "markdown": "ORIGINAL TEXT" } }),
        )
        .await
        .unwrap();

    let plan: Plan = serde_json::from_value(json!({
        "actions": [
            { "op": "archive", "name": "car-lease-1500-mil-per-year" },
            { "op": "update", "name": "car-lease", "rename_from": "the-car-lease-runs-36-months",
              "description": "Use when dealing with the leased car: terms, mileage, contract.",
              "aliases": ["car-lease-1500-mil-per-year"],
              "body": "Lease: 36 months, 1500 mil per year. Card 4111 1111 1111 1111.",
              "change": "merged the two lease notes" },
            { "op": "update", "name": "lease-document", "body": "REWRITTEN", "description": "Use when the exact lease text is needed." }
        ],
        "tell_user": "Tidied the lease notes."
    }))
    .unwrap();
    let applied = curator::apply(&s.engine, &plan, "stafett", "reorganize")
        .await
        .unwrap();
    assert_eq!(applied.masked, vec!["card number"]);

    let index = s.engine.index().await.unwrap();
    let names: Vec<&str> = index.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["car-lease", "lease-document", "x"], "{names:?}");
    let merged = index.resolve("car-lease-1500-mil-per-year").unwrap();
    assert_eq!(merged.name, "car-lease");
    assert_eq!(
        index.resolve("the-car-lease-runs-36-months").unwrap().name,
        "car-lease"
    );

    let recall = s
        .engine
        .run(
            "recall",
            json!({ "intent": "x", "harness": "y", "names": ["car-lease"], "log": true }),
        )
        .await
        .unwrap();
    assert!(recall.contains("[masked: card number]"), "{recall}");
    assert!(
        recall.contains("renamed from the-car-lease-runs-36-months: merged the two lease notes"),
        "{recall}"
    );

    let doc = s
        .engine
        .run(
            "recall",
            json!({ "intent": "x", "harness": "y", "names": ["lease-document"] }),
        )
        .await
        .unwrap();
    assert!(doc.contains("ORIGINAL TEXT"), "{doc}");
    assert!(!doc.contains("REWRITTEN"), "{doc}");
    assert!(
        doc.contains("Use when the exact lease text is needed."),
        "{doc}"
    );
    let e = index.get("lease-document").unwrap();
    assert!(e.verbatim && e.detail);
    assert_eq!(e.kind, Kind::Lasting);
}

#[tokio::test]
async fn forget_archives_and_the_index_rebuilds() {
    let s = setup();
    s.engine
        .run(
            "remember",
            json!({ "intent": "a", "harness": "h", "content": "Alpha note here" }),
        )
        .await
        .unwrap();
    s.store.delete("_index.json").await.unwrap();
    let list = s.engine.run("list", json!({})).await.unwrap();
    assert!(list.contains("`alpha-note-here`"), "{list}");
    let out = s
        .engine
        .run("forget", json!({ "intent": "don't share", "harness": "h", "names": ["alpha-note-here", "nope"] }))
        .await
        .unwrap();
    assert!(out.contains("archived `alpha-note-here`"), "{out}");
    assert!(out.contains("no memory named `nope`"), "{out}");
    assert_eq!(
        s.engine.run("list", json!({})).await.unwrap(),
        "Stafett holds no memories yet."
    );
    let err = s
        .engine
        .run(
            "forget",
            json!({ "intent": "x", "harness": "h", "what": "the alpha note" }),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("needs the curator"), "{err}");
}

#[tokio::test]
async fn bad_input_is_explained() {
    let s = setup();
    for (op, args, says) in [
        (
            "remember",
            json!({ "intent": "x", "harness": "h" }),
            "content` is empty",
        ),
        (
            "remember",
            json!({ "intent": "x", "harness": "h", "content": "a", "due": "tomorrow" }),
            "not YYYY-MM-DD",
        ),
        (
            "remember",
            json!({ "intent": "x", "harness": "h", "content": "a", "kind": "forever" }),
            "unknown kind",
        ),
        ("nope", json!({}), "unknown operation"),
        (
            "reorganize",
            json!({ "intent": "x", "harness": "h" }),
            "needs the curator",
        ),
    ] {
        let err = s.engine.run(op, args).await.unwrap_err().to_string();
        assert!(err.contains(says), "{op}: {err}");
    }
}
