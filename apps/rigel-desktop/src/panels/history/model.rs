//! History view-model: search and day grouping over
//! `rigel_app_core::state::history`. Pure logic, unit tested.

use rigel_app_core::state::history::{History, HistoryEntry};

const DAY_MS: i64 = 86_400_000;

/// Days since 1970-01-01 to `(year, month, day)` (proleptic Gregorian).
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Local day number of a timestamp given the zone offset in minutes.
pub fn day_of(at_ms: u64, tz_offset_min: i32) -> i64 {
    (at_ms as i64 + tz_offset_min as i64 * 60_000).div_euclid(DAY_MS)
}

/// `Today`, `Yesterday`, or `YYYY-MM-DD`.
pub fn day_label(day: i64, now_ms: u64, tz_offset_min: i32) -> String {
    let today = day_of(now_ms, tz_offset_min);
    match today - day {
        0 => "Today".to_owned(),
        1 => "Yesterday".to_owned(),
        _ => {
            let (y, m, d) = civil_from_days(day);
            format!("{y:04}-{m:02}-{d:02}")
        }
    }
}

/// `HH:MM` local time of a timestamp.
pub fn clock(at_ms: u64, tz_offset_min: i32) -> String {
    let ms = (at_ms as i64 + tz_offset_min as i64 * 60_000).rem_euclid(DAY_MS);
    format!("{:02}:{:02}", ms / 3_600_000, ms / 60_000 % 60)
}

/// One day's entries, newest first.
#[derive(Debug)]
pub struct DayGroup<'a> {
    /// Local day number.
    pub day: i64,
    /// `Today`, `Yesterday` or an ISO date.
    pub label: String,
    /// Entries of the day, newest first.
    pub entries: Vec<&'a HistoryEntry>,
}

/// Search `history` with `query` and group the hits by local day, newest first.
pub fn grouped<'a>(
    history: &'a History,
    query: &str,
    now_ms: u64,
    tz_offset_min: i32,
) -> Vec<DayGroup<'a>> {
    let mut out: Vec<DayGroup<'a>> = Vec::new();
    for e in history.search_str(query) {
        let day = day_of(e.at_ms, tz_offset_min);
        match out.last_mut() {
            Some(g) if g.day == day => g.entries.push(e),
            _ => out.push(DayGroup {
                day,
                label: day_label(day, now_ms, tz_offset_min),
                entries: vec![e],
            }),
        }
    }
    out
}

/// One-line summary of an entry's outcome, e.g. `200 OK` or the error text.
pub fn outcome(e: &HistoryEntry) -> String {
    match (&e.response, &e.error) {
        (Some(r), _) => format!("{} {}", r.status, r.status_text)
            .trim_end()
            .to_owned(),
        (None, Some(err)) => err.clone(),
        (None, None) => "No response".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_app_core::state::history::{ResponseMeta, Source};
    use rigel_model::Request;

    fn req(method: &str, name: &str) -> Request {
        Request::new(name, method, "")
    }

    fn meta(status: u16) -> Option<ResponseMeta> {
        Some(ResponseMeta {
            status,
            status_text: "OK".into(),
            size_bytes: 1,
            time_ms: 1,
        })
    }

    // 2024-03-15 12:00:00 UTC.
    const NOON: u64 = 1_710_504_000_000;

    #[test]
    fn civil_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(day_of(NOON, 0)), (2024, 3, 15));
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
    }

    #[test]
    fn labels_and_clock() {
        let day = day_of(NOON, 0);
        assert_eq!(day_label(day, NOON, 0), "Today");
        assert_eq!(day_label(day - 1, NOON, 0), "Yesterday");
        assert_eq!(day_label(day - 5, NOON, 0), "2024-03-10");
        assert_eq!(clock(NOON, 0), "12:00");
        assert_eq!(clock(NOON, 90), "13:30");
        assert_eq!(clock(NOON, -720), "00:00");
    }

    #[test]
    fn timezone_shifts_day() {
        // 23:30 UTC is already the next day at +60 minutes.
        let t = NOON + 11 * 3_600_000 + 30 * 60_000;
        assert_eq!(day_of(t, 0) + 1, day_of(t, 60));
    }

    #[test]
    fn grouping_and_search() {
        let mut h = History::new(100);
        let day = DAY_MS as u64;
        h.push(
            NOON - 2 * day,
            Source::User,
            req("GET", "a"),
            "http://x/old".into(),
            meta(200),
            None,
        );
        h.push(
            NOON - day,
            Source::Runner,
            req("POST", "b"),
            "http://x/login".into(),
            meta(401),
            None,
        );
        h.push(
            NOON - 1000,
            Source::User,
            req("GET", "c"),
            "http://x/users".into(),
            meta(200),
            None,
        );
        h.push(
            NOON,
            Source::User,
            req("GET", "d"),
            "http://x/fail".into(),
            None,
            Some("refused".into()),
        );

        let g = grouped(&h, "", NOON, 0);
        assert_eq!(g.len(), 3);
        assert_eq!(g[0].label, "Today");
        assert_eq!(g[0].entries.len(), 2);
        assert_eq!(g[0].entries[0].url, "http://x/fail", "newest first");
        assert_eq!(g[1].label, "Yesterday");
        assert_eq!(g[2].label, "2024-03-13");

        let g = grouped(&h, "login", NOON, 0);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].entries[0].request.name, "b");

        let g = grouped(&h, "status:failed", NOON, 0);
        assert_eq!(g[0].entries.len(), 1);
        assert_eq!(outcome(g[0].entries[0]), "refused");

        let g = grouped(&h, "source:runner method:post", NOON, 0);
        assert_eq!(g.len(), 1);
        assert_eq!(outcome(g[0].entries[0]), "401 OK");

        assert!(grouped(&h, "zzz", NOON, 0).is_empty());
    }
}
