//! One memory: a Markdown file with SKILL.md-style frontmatter, a body that
//! is always the coherent current truth, and a change log appendix that says
//! who did what.
//!
//! ```markdown
//! ---
//! name: bookkeeping-reporting
//! description: Use when doing MKLab bookkeeping or monthly reporting.
//! kind: lasting
//! ---
//! How reports are done ...
//!
//! ## Change log
//! - 2026-12-08T10:00:00Z · Claude Cowork · agree on reporting format · created
//! ```

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// The heading that starts the change log appendix.
pub const LOG_HEADING: &str = "## Change log";
/// Change-log lines kept per memory (newest last in the file).
pub const MAX_LOG_LINES: usize = 50;
/// Longest memory name.
pub const MAX_NAME_LEN: usize = 64;
/// Separator between the fields of a change-log line.
const SEP: &str = " · ";

/// What kind of memory this is, which decides its lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Knowledge, preferences, agreements: kept until replaced.
    #[default]
    Lasting,
    /// What happened, open threads, hand-offs: fades after `expires`.
    Fading,
    /// Shown to the user unasked: on a date (`due`) or in a situation
    /// (matched on the description).
    Reminder,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Lasting => "lasting",
            Kind::Fading => "fading",
            Kind::Reminder => "reminder",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "lasting" => Some(Kind::Lasting),
            "fading" => Some(Kind::Fading),
            "reminder" => Some(Kind::Reminder),
            _ => None,
        }
    }
}

/// How a dated reminder comes back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Repeat {
    Yearly,
    Monthly,
    Weekly,
}

impl Repeat {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "yearly" | "annually" | "every year" => Some(Repeat::Yearly),
            "monthly" | "every month" => Some(Repeat::Monthly),
            "weekly" | "every week" => Some(Repeat::Weekly),
            _ => None,
        }
    }

    /// The next occurrence after `date`.
    pub fn next(self, date: NaiveDate) -> NaiveDate {
        match self {
            Repeat::Yearly => date
                .checked_add_months(chrono::Months::new(12))
                .unwrap_or(date),
            Repeat::Monthly => date
                .checked_add_months(chrono::Months::new(1))
                .unwrap_or(date),
            Repeat::Weekly => date + chrono::Duration::days(7),
        }
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// The frontmatter: `name` and `description` as in a SKILL.md, plus what
/// Stafett needs to manage the memory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Front {
    pub name: String,
    /// "Use when ...": the routing key the router matches intents against.
    pub description: String,
    #[serde(default)]
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<NaiveDate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<Repeat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice_days: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<NaiveDate>,
    /// The text is kept exactly as stored (a contract): never rewritten.
    #[serde(default, skip_serializing_if = "is_false")]
    pub verbatim: bool,
    /// Only returned when asked for (`details`), through a link.
    #[serde(default, skip_serializing_if = "is_false")]
    pub detail: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<String>,
    /// Earlier names, so references survive a restructure.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    pub created: DateTime<Utc>,
    pub updated: DateTime<Utc>,
}

impl Front {
    /// A new memory's frontmatter, created and updated `now`.
    pub fn new(name: &str, description: &str, kind: Kind, now: DateTime<Utc>) -> Self {
        Self {
            name: name.to_string(),
            description: description.to_string(),
            kind,
            due: None,
            repeat: None,
            notice_days: None,
            expires: None,
            verbatim: false,
            detail: false,
            links: Vec::new(),
            aliases: Vec::new(),
            created: now,
            updated: now,
        }
    }
}

/// One line of the change log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogLine {
    pub at: DateTime<Utc>,
    /// Which harness did it ("Claude Cowork", "ChatGPT Dot", "stafett").
    pub harness: String,
    /// What the user asked, in the harness's words.
    pub intent: String,
    /// What happened to the memory ("created", "updated: lease signed").
    pub action: String,
}

impl LogLine {
    pub fn new(at: DateTime<Utc>, harness: &str, intent: &str, action: &str) -> Self {
        Self {
            at,
            harness: one_line(harness, 60),
            intent: one_line(intent, 200),
            action: one_line(action, 300),
        }
    }

    fn render(&self) -> String {
        format!(
            "- {}{SEP}{}{SEP}{}{SEP}{}",
            self.at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            self.harness,
            self.intent,
            self.action
        )
    }

    fn parse(line: &str) -> Option<Self> {
        let rest = line.trim().strip_prefix("- ")?;
        let mut parts = rest.splitn(4, SEP);
        let at = DateTime::parse_from_rfc3339(parts.next()?.trim())
            .ok()?
            .with_timezone(&Utc);
        Some(Self {
            at,
            harness: parts.next()?.trim().to_string(),
            intent: parts.next()?.trim().to_string(),
            action: parts.next().unwrap_or("").trim().to_string(),
        })
    }
}

/// Text squeezed onto one line for a log field: no newlines, no field
/// separator, at most `max` characters.
pub fn one_line(text: &str, max: usize) -> String {
    let flat: String = text
        .replace(SEP.trim(), "-")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if flat.chars().count() > max {
        let mut cut: String = flat.chars().take(max.saturating_sub(1)).collect();
        cut.push('…');
        cut
    } else {
        flat
    }
}

/// A whole memory file.
#[derive(Debug, Clone, PartialEq)]
pub struct Memory {
    pub front: Front,
    /// The current truth, Markdown, without the change log.
    pub body: String,
    /// Oldest first.
    pub log: Vec<LogLine>,
}

impl Memory {
    pub fn new(front: Front, body: &str) -> Self {
        Self {
            front,
            body: body.trim().to_string(),
            log: Vec::new(),
        }
    }

    pub fn name(&self) -> &str {
        &self.front.name
    }

    /// Record what happened, keeping the newest [`MAX_LOG_LINES`].
    pub fn record(&mut self, line: LogLine) {
        self.log.push(line);
        if self.log.len() > MAX_LOG_LINES {
            let drop = self.log.len() - MAX_LOG_LINES;
            self.log.drain(..drop);
        }
    }

    /// Parse a memory file.
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.replace("\r\n", "\n");
        let rest = text
            .strip_prefix("---\n")
            .ok_or_else(|| Error::Format("a memory starts with '---' frontmatter".into()))?;
        let end = rest
            .find("\n---\n")
            .or_else(|| rest.strip_suffix("\n---").map(|r| r.len()))
            .ok_or_else(|| Error::Format("the frontmatter is not closed with '---'".into()))?;
        let yaml = &rest[..end];
        let after = rest.get(end + 5..).unwrap_or("");
        let front: Front =
            serde_norway::from_str(yaml).map_err(|e| Error::Format(format!("frontmatter: {e}")))?;
        let (body, log) = match after.rfind(&format!("\n{LOG_HEADING}\n")) {
            Some(at) => (&after[..at], &after[at + LOG_HEADING.len() + 2..]),
            None if after.starts_with(&format!("{LOG_HEADING}\n")) => {
                ("", &after[LOG_HEADING.len() + 1..])
            }
            None => (after, ""),
        };
        Ok(Self {
            front,
            body: body.trim().to_string(),
            log: log.lines().filter_map(LogLine::parse).collect(),
        })
    }

    /// The file as stored.
    pub fn render(&self) -> String {
        let yaml = serde_norway::to_string(&self.front).unwrap_or_default();
        let mut out = format!("---\n{}---\n{}\n", yaml, self.body.trim());
        if !self.log.is_empty() {
            out.push('\n');
            out.push_str(LOG_HEADING);
            out.push('\n');
            for line in &self.log {
                out.push_str(&line.render());
                out.push('\n');
            }
        }
        out
    }

    /// The memory as a harness reads it: frontmatter fields that matter, the
    /// body and, when asked, the change log.
    pub fn for_harness(&self, with_log: bool) -> String {
        let f = &self.front;
        let mut head = format!("### {}\n_{}_", f.name, f.description);
        let mut facts = vec![format!("kind: {}", f.kind.as_str())];
        if let Some(due) = f.due {
            facts.push(format!("due: {due}"));
        }
        if let Some(r) = f.repeat {
            facts.push(format!("repeats: {r:?}").to_lowercase());
        }
        if let Some(e) = f.expires {
            facts.push(format!("fades: {e}"));
        }
        if f.verbatim {
            facts.push("verbatim document".into());
        }
        if !f.links.is_empty() {
            facts.push(format!("links: {}", f.links.join(", ")));
        }
        facts.push(format!(
            "updated: {}",
            f.updated.format("%Y-%m-%d %H:%M UTC")
        ));
        if let Some(last) = self.log.last() {
            facts.push(format!("last change by {}", last.harness));
        }
        head.push_str(&format!("\n({})\n\n", facts.join(" · ")));
        head.push_str(self.body.trim());
        if with_log && !self.log.is_empty() {
            head.push_str(&format!("\n\n{LOG_HEADING}\n"));
            for line in self.log.iter().rev() {
                head.push_str(&line.render());
                head.push('\n');
            }
        }
        head
    }
}

/// A valid memory name: lowercase ASCII letters, digits and single dashes,
/// 1 to [`MAX_NAME_LEN`] characters, not starting or ending with a dash.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_LEN
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
}

/// A memory name made from free text: "Car lease (XYZ)!" becomes
/// `car-lease-xyz`. Swedish letters fold to their plain forms.
pub fn slugify(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars().flat_map(char::to_lowercase) {
        let c = match c {
            'å' | 'ä' | 'à' | 'á' | 'â' => 'a',
            'ö' | 'ø' | 'ó' | 'ò' | 'ô' => 'o',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'ü' | 'ú' | 'ù' => 'u',
            'í' | 'ì' | 'ï' => 'i',
            c => c,
        };
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let mut out = out.trim_end_matches('-').to_string();
    if out.len() > MAX_NAME_LEN {
        out.truncate(MAX_NAME_LEN);
        out = out.trim_end_matches('-').to_string();
    }
    if out.is_empty() { "memory".into() } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn sample() -> Memory {
        let mut front = Front::new(
            "bookkeeping-reporting",
            "Use when doing MKLab bookkeeping or monthly reporting.",
            Kind::Lasting,
            at("2026-12-08T10:00:00Z"),
        );
        front.links = vec!["mklab-accounts".into()];
        let mut m = Memory::new(front, "Reports are grouped by VAT code.\n\n- Monthly");
        m.record(LogLine::new(
            at("2026-12-08T10:00:00Z"),
            "Claude Cowork",
            "agree on reporting format",
            "created",
        ));
        m
    }

    #[test]
    fn round_trips() {
        let m = sample();
        let text = m.render();
        assert!(text.starts_with("---\nname: bookkeeping-reporting\n"));
        assert!(text.contains("\n## Change log\n- 2026-12-08T10:00:00Z · Claude Cowork · "));
        assert_eq!(Memory::parse(&text).unwrap(), m);
    }

    #[test]
    fn a_body_without_log_parses() {
        let text = "---\nname: a\ndescription: d\ncreated: 2026-12-08T10:00:00Z\nupdated: 2026-12-08T10:00:00Z\n---\nHello\n";
        let m = Memory::parse(text).unwrap();
        assert_eq!(m.body, "Hello");
        assert_eq!(m.front.kind, Kind::Lasting);
        assert!(m.log.is_empty());
    }

    #[test]
    fn a_heading_in_the_body_is_not_the_log() {
        let mut m = sample();
        m.body = "## Change log of the car\nnot a log".into();
        m.log.clear();
        m.record(LogLine::new(at("2026-12-08T11:00:00Z"), "x", "y", "z"));
        let parsed = Memory::parse(&m.render()).unwrap();
        assert_eq!(parsed.body, m.body);
        assert_eq!(parsed.log.len(), 1);
    }

    #[test]
    fn missing_frontmatter_is_an_error() {
        assert!(Memory::parse("hello").is_err());
        assert!(Memory::parse("---\nname: a\n").is_err());
    }

    #[test]
    fn log_keeps_the_newest_lines() {
        let mut m = sample();
        for i in 0..(MAX_LOG_LINES + 5) {
            m.record(LogLine::new(Utc::now(), "h", &format!("i{i}"), "a"));
        }
        assert_eq!(m.log.len(), MAX_LOG_LINES);
        assert_eq!(
            m.log.last().unwrap().intent,
            format!("i{}", MAX_LOG_LINES + 4)
        );
    }

    #[test]
    fn log_fields_stay_on_one_line() {
        let l = LogLine::new(Utc::now(), "a\nb", "x · y", "ok");
        assert_eq!(l.harness, "a b");
        assert_eq!(l.intent, "x - y");
    }

    #[test]
    fn names() {
        assert!(valid_name("car-lease"));
        assert!(valid_name("a1"));
        for bad in ["", "-a", "a-", "a--b", "Car", "a b", "a/b", "../x"] {
            assert!(!valid_name(bad), "{bad}");
        }
        assert_eq!(slugify("Car lease (XYZ)!"), "car-lease-xyz");
        assert_eq!(slugify("Bokföring årsvis"), "bokforing-arsvis");
        assert_eq!(slugify("!!!"), "memory");
        assert!(valid_name(&slugify(&"x y ".repeat(40))));
    }

    #[test]
    fn repeats() {
        let d = NaiveDate::from_ymd_opt(2026, 12, 8).unwrap();
        assert_eq!(
            Repeat::Yearly.next(d),
            NaiveDate::from_ymd_opt(2027, 12, 8).unwrap()
        );
        assert_eq!(
            Repeat::Weekly.next(d),
            NaiveDate::from_ymd_opt(2026, 12, 15).unwrap()
        );
        assert_eq!(Repeat::parse("every year"), Some(Repeat::Yearly));
    }

    #[test]
    fn harness_view_mentions_the_facts() {
        let v = sample().for_harness(true);
        assert!(v.starts_with("### bookkeeping-reporting\n"));
        assert!(v.contains("links: mklab-accounts"));
        assert!(v.contains("last change by Claude Cowork"));
        assert!(v.contains("## Change log"));
        assert!(!sample().for_harness(false).contains("## Change log"));
    }
}
