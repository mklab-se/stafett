//! Dated reminders and fading memories: plain code, no model.

use chrono::NaiveDate;
use stafett_core::Kind;

use crate::index::Entry;

/// Days ahead a dated reminder shows up when it says nothing itself.
pub const DEFAULT_NOTICE_DAYS: u32 = 7;
/// Days a one-off reminder keeps showing after its date.
pub const GRACE_DAYS: i64 = 2;
/// Days a fading memory lives after its last update when it says nothing.
pub const DEFAULT_FADE_DAYS: i64 = 14;

/// Whether a reminder is due on `today`: from `notice_days` before its date
/// until [`GRACE_DAYS`] after it.
pub fn is_due(e: &Entry, today: NaiveDate) -> bool {
    if e.kind != Kind::Reminder {
        return false;
    }
    let Some(due) = e.due else {
        return false;
    };
    let notice = i64::from(e.notice_days.unwrap_or(DEFAULT_NOTICE_DAYS));
    let from = due - chrono::Duration::days(notice);
    let until = due + chrono::Duration::days(GRACE_DAYS);
    from <= today && today <= until
}

/// "today", "tomorrow", "in 5 days", "3 days ago".
pub fn when(due: NaiveDate, today: NaiveDate) -> String {
    match (due - today).num_days() {
        0 => "today".into(),
        1 => "tomorrow".into(),
        -1 => "yesterday".into(),
        n if n > 1 => format!("in {n} days"),
        n => format!("{} days ago", -n),
    }
}

/// What housekeeping should do with a memory on `today`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Housekeeping {
    /// A repeating reminder past its grace: move it to the next date.
    Roll(NaiveDate),
    /// A one-off reminder past its grace, or a fading memory past its date.
    Archive,
}

pub fn housekeeping(e: &Entry, today: NaiveDate) -> Option<Housekeeping> {
    match e.kind {
        Kind::Reminder => {
            let due = e.due?;
            if today <= due + chrono::Duration::days(GRACE_DAYS) {
                return None;
            }
            match e.repeat {
                Some(r) => {
                    let mut next = r.next(due);
                    while today > next + chrono::Duration::days(GRACE_DAYS) {
                        next = r.next(next);
                    }
                    Some(Housekeeping::Roll(next))
                }
                None => Some(Housekeeping::Archive),
            }
        }
        Kind::Fading => {
            let expires = e
                .expires
                .unwrap_or(e.updated.date_naive() + chrono::Duration::days(DEFAULT_FADE_DAYS));
            (today > expires).then_some(Housekeeping::Archive)
        }
        Kind::Lasting => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use stafett_core::Repeat;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn entry(kind: Kind, due: Option<&str>, repeat: Option<Repeat>) -> Entry {
        Entry {
            name: "x".into(),
            description: "d".into(),
            kind,
            due: due.map(d),
            repeat,
            notice_days: None,
            expires: None,
            verbatim: false,
            detail: false,
            links: vec![],
            aliases: vec![],
            updated: Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap(),
            last_harness: String::new(),
            size: 0,
        }
    }

    #[test]
    fn due_window() {
        let e = entry(Kind::Reminder, Some("2026-12-20"), None);
        assert!(!is_due(&e, d("2026-12-12")));
        assert!(is_due(&e, d("2026-12-13")));
        assert!(is_due(&e, d("2026-12-22")));
        assert!(!is_due(&e, d("2026-12-23")));
        assert!(!is_due(
            &entry(Kind::Lasting, Some("2026-12-20"), None),
            d("2026-12-20")
        ));
        assert!(!is_due(&entry(Kind::Reminder, None, None), d("2026-12-20")));
    }

    #[test]
    fn one_offs_archive_and_repeats_roll() {
        let once = entry(Kind::Reminder, Some("2026-12-01"), None);
        assert_eq!(housekeeping(&once, d("2026-12-03")), None);
        assert_eq!(
            housekeeping(&once, d("2026-12-04")),
            Some(Housekeeping::Archive)
        );
        let yearly = entry(Kind::Reminder, Some("2024-06-10"), Some(Repeat::Yearly));
        assert_eq!(
            housekeeping(&yearly, d("2026-12-08")),
            Some(Housekeeping::Roll(d("2027-06-10")))
        );
    }

    #[test]
    fn fading_memories_expire() {
        let f = entry(Kind::Fading, None, None);
        assert_eq!(housekeeping(&f, d("2026-12-15")), None);
        assert_eq!(
            housekeeping(&f, d("2026-12-16")),
            Some(Housekeeping::Archive)
        );
        assert_eq!(
            housekeeping(&entry(Kind::Lasting, None, None), d("2030-01-01")),
            None
        );
    }

    #[test]
    fn when_reads_naturally() {
        assert_eq!(when(d("2026-12-08"), d("2026-12-08")), "today");
        assert_eq!(when(d("2026-12-09"), d("2026-12-08")), "tomorrow");
        assert_eq!(when(d("2026-12-13"), d("2026-12-08")), "in 5 days");
        assert_eq!(when(d("2026-12-05"), d("2026-12-08")), "3 days ago");
    }
}
