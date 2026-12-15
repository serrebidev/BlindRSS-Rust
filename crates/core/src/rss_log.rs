//! Persistent RSS Log: a bounded, always-on record of import,
//! feed-refresh and full-text recovery outcomes that a user can
//! open in the app (Tools > RSS Log).
//!
//! Storage is one JSON-lines file in the data directory
//! (`rss-log.jsonl`), separate from `rss.db`/`config.json` so the
//! Python app sharing the data dir simply ignores it. The bound
//! is 500 entries and 30 days, pruned deterministically on every
//! append and load. A corrupt file is tolerated: unreadable
//! lines are skipped on load and the next append rewrites a
//! clean file. Recording never fails the caller — an
//! unwritable file is silently dropped.
//!
//! Every stored field is sanitized before it lands: URL
//! userinfo is stripped, sensitive query parameters (token,
//! key, password, signature, session and kin) are removed, the
//! fragment is dropped, the stored URL then runs through the
//! diagnostics redactor (`diagnostics::redact_line`) with any
//! configured secret values (so a secret in the path or in a
//! non-sensitive-named query value is scrubbed too), and
//! messages/titles run through the same redactor. Credentials
//! therefore never reach the stored log text. Timestamps are
//! stored as UTC epoch seconds; formatting for display takes
//! an explicit UTC offset (the app passes its local offset).

use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Entry categories (stored literally).
pub const CATEGORY_IMPORT: &str = "import";
pub const CATEGORY_REFRESH: &str = "refresh";
pub const CATEGORY_FULL_TEXT: &str = "full-text";

/// All categories, in filter order.
pub const CATEGORIES: &[&str] = &[CATEGORY_IMPORT, CATEGORY_REFRESH, CATEGORY_FULL_TEXT];

/// Maximum stored entries.
pub const MAX_ENTRIES: usize = 500;
/// Maximum entry age in seconds (30 days).
pub const MAX_AGE_SECS: i64 = 30 * 24 * 60 * 60;

/// One log entry.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// Unix seconds.
    pub ts: i64,
    pub category: String,
    pub feed_title: String,
    /// Already sanitized.
    pub feed_url: String,
    pub message: String,
}

struct State {
    path: PathBuf,
    secrets: Vec<String>,
    last_key: Option<(String, String, String)>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// Point the process-wide recorder at `path` (the app does this
/// once at startup with `<data dir>/rss-log.jsonl`). Optional:
/// without init, `record` is a no-op and tests/library callers
/// are unaffected.
pub fn init(path: PathBuf, secrets: Vec<String>) {
    if let Ok(mut slot) = STATE.lock() {
        *slot = Some(State {
            path,
            secrets,
            last_key: None,
        });
    }
}

/// Record one entry through the process-wide recorder.
/// Sanitizes everything, suppresses an exact repeat of the
/// immediately previous entry (a failing feed refreshed again
/// does not flood the log), and never reports failure.
pub fn record(category: &str, feed_title: &str, feed_url: &str, message: &str) {
    let mut slot = match STATE.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    let Some(state) = slot.as_mut() else { return };
    let secrets: Vec<&str> = state.secrets.iter().map(|s| s.as_str()).collect();
    let clean_url = clean_feed_url(feed_url, &secrets);
    let clean_msg = sanitize_text(message, &secrets);
    let clean_title = sanitize_text(feed_title, &secrets);
    let key = (category.to_string(), clean_url.clone(), clean_msg.clone());
    if state.last_key.as_ref() == Some(&key) {
        return;
    }
    state.last_key = Some(key);
    let entry = Entry {
        ts: now_secs(),
        category: category.to_string(),
        feed_title: clean_title,
        feed_url: clean_url,
        message: clean_msg,
    };
    let _ = append_entry(&state.path, &entry);
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Whether a query parameter name is sensitive.
fn is_sensitive_param(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "token",
        "key",
        "password",
        "passwd",
        "pwd",
        "secret",
        "signature",
        "sig",
        "session",
        "auth",
        "credential",
        "api",
    ]
    .iter()
    .any(|needle| n.contains(needle))
        || n == "x-amz-signature"
        || n == "x-amz-credential"
}

/// Sanitize one URL for storage: drop userinfo, sensitive
/// query parameters and the fragment. Non-URL text passes
/// through with sensitive `name=value` assignments scrubbed by
/// the diagnostics redactor.
pub fn sanitize_url(url: &str) -> String {
    let url = url.trim();
    if url.is_empty() {
        return String::new();
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return sanitize_text(url, &[]);
    };
    // Authority runs to the first /, ? or #.
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(auth_end);
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    // Drop the fragment entirely, then filter the query.
    let tail = tail.split('#').next().unwrap_or_default();
    let (path, query) = match tail.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (tail, None),
    };
    let mut out = format!("{scheme}://{host}{path}");
    if let Some(q) = query {
        let kept: Vec<&str> = q
            .split('&')
            .filter(|pair| {
                let name = pair.split('=').next().unwrap_or_default();
                !name.is_empty() && !is_sensitive_param(name)
            })
            .collect();
        if !kept.is_empty() {
            out.push('?');
            out.push_str(&kept.join("&"));
        }
    }
    out
}

/// The stored feed URL: `sanitize_url` first (userinfo,
/// sensitive query parameters and fragment stripped, URL shape
/// preserved), then `diagnostics::redact_line` with the
/// configured secrets. Redacting after sanitizing scrubs a
/// configured secret anywhere it survives sanitizing — in the
/// path or in a non-sensitive-named query value such as
/// `?u=<secret>` — which `sanitize_url` alone would store.
fn clean_feed_url(url: &str, secrets: &[&str]) -> String {
    crate::diagnostics::redact_line(&sanitize_url(url), secrets)
}

/// Sanitize free text: diagnostics redaction (known secrets,
/// Authorization/Cookie/Bearer, `token=`-style assignments)
/// plus URL userinfo/sensitive-query stripping for any URL
/// embedded in the text.
pub fn sanitize_text(text: &str, secrets: &[&str]) -> String {
    let redacted = crate::diagnostics::redact_line(text, secrets);
    // Rewrite each scheme://... run through sanitize_url. The
    // run ends at whitespace or a quote/bracket.
    let mut out = String::with_capacity(redacted.len());
    let mut rest = redacted.as_str();
    loop {
        match rest.find("://") {
            None => {
                out.push_str(rest);
                break;
            }
            Some(pos) => {
                // Back up over the scheme letters before "://".
                let mut start = pos;
                while start > 0 && rest.as_bytes()[start - 1].is_ascii_alphanumeric() {
                    start -= 1;
                }
                // A scheme needs a letter first; otherwise this
                // is not a URL start — emit through "://" as-is.
                let scheme_ok = start < pos && rest.as_bytes()[start].is_ascii_alphabetic();
                out.push_str(&rest[..start.min(pos)]);
                if !scheme_ok {
                    out.push_str(&rest[start..=pos + 2.min(rest.len() - pos - 1)]);
                    rest = &rest[(pos + 3).min(rest.len())..];
                    continue;
                }
                out.push_str(&rest[start..pos]);
                let after = &rest[pos..];
                let end = after
                    .find(|c: char| {
                        c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | ')' | ']')
                    })
                    .unwrap_or(after.len());
                out.push_str(&sanitize_url(&after[..end]));
                rest = &after[end..];
            }
        }
    }
    out
}

/// Prune to the bound: drop entries older than `MAX_AGE_SECS`
/// relative to `now`, then keep the newest `MAX_ENTRIES`.
/// Input order is oldest-first (file order).
pub fn prune(entries: Vec<Entry>, now: i64) -> Vec<Entry> {
    let mut kept: Vec<Entry> = entries
        .into_iter()
        .filter(|e| now.saturating_sub(e.ts) <= MAX_AGE_SECS)
        .collect();
    if kept.len() > MAX_ENTRIES {
        kept.drain(..kept.len() - MAX_ENTRIES);
    }
    kept
}

fn entry_to_line(e: &Entry) -> String {
    serde_json::json!({
        "ts": e.ts,
        "category": e.category,
        "feed_title": e.feed_title,
        "feed_url": e.feed_url,
        "message": e.message,
    })
    .to_string()
}

fn line_to_entry(line: &str) -> Option<Entry> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    Some(Entry {
        ts: v.get("ts")?.as_i64()?,
        category: v.get("category")?.as_str()?.to_string(),
        feed_title: v
            .get("feed_title")
            .and_then(|x| x.as_str())
            .unwrap_or_default()
            .to_string(),
        feed_url: v
            .get("feed_url")
            .and_then(|x| x.as_str())
            .unwrap_or_default()
            .to_string(),
        message: v
            .get("message")
            .and_then(|x| x.as_str())
            .unwrap_or_default()
            .to_string(),
    })
}

/// Load entries from `path` (oldest first), skipping corrupt
/// lines and pruning to the bound. A missing/unreadable file
/// loads as empty.
pub fn load(path: &Path) -> Vec<Entry> {
    load_at(path, now_secs())
}

/// `load` at a fixed time (tests).
pub fn load_at(path: &Path, now: i64) -> Vec<Entry> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let entries: Vec<Entry> = text.lines().filter_map(line_to_entry).collect();
    prune(entries, now)
}

/// Append one (already sanitized) entry and rewrite the file
/// pruned. Rewrite-under-lock keeps the file clean even when
/// it started corrupt. Errors are returned for tests; the
/// recorder ignores them.
pub fn append_entry(path: &Path, entry: &Entry) -> std::io::Result<()> {
    let mut entries = load_at(path, entry.ts);
    entries.push(entry.clone());
    let entries = prune(entries, entry.ts);
    let mut text = String::new();
    for e in &entries {
        text.push_str(&entry_to_line(e));
        text.push('\n');
    }
    // Swap in a complete file: a plain truncate-then-write let a
    // concurrent reader (the RSS Log dialog) see it empty.
    crate::config::atomic_write(path, &text)
}

/// Clear the log file (missing file is fine).
pub fn clear(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// The configured log path's live entries through the
/// process-wide recorder, if initialized.
pub fn current_entries() -> Vec<Entry> {
    let slot = match STATE.lock() {
        Ok(g) => g,
        Err(_) => return Vec::new(),
    };
    match slot.as_ref() {
        Some(state) => load(&state.path),
        None => Vec::new(),
    }
}

/// Clear through the process-wide recorder, if initialized.
pub fn clear_current() {
    let slot = match STATE.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    if let Some(state) = slot.as_ref() {
        let _ = clear(&state.path);
    }
}

/// Entries in `category` (None = all), oldest first.
pub fn filter<'a>(entries: &'a [Entry], category: Option<&str>) -> Vec<&'a Entry> {
    entries
        .iter()
        .filter(|e| category.is_none_or(|c| e.category == c))
        .collect()
}

/// Format entries (newest first) as plain text for
/// copy/export, at `offset_secs` east of UTC (the app passes
/// its local offset, so displayed times are local, never
/// unlabeled UTC).
pub fn format_entries_at(entries: &[Entry], offset_secs: i64) -> String {
    let mut out = String::new();
    for e in entries.iter().rev() {
        out.push_str(&format!(
            "[{}] {} — {}\n",
            format_ts_at(e.ts, offset_secs),
            e.category,
            if e.feed_title.is_empty() {
                e.feed_url.as_str()
            } else {
                e.feed_title.as_str()
            }
        ));
        if !e.feed_url.is_empty() && e.feed_url != e.feed_title {
            out.push_str(&format!("    {}\n", e.feed_url));
        }
        out.push_str(&format!("    {}\n", e.message));
    }
    out
}

/// One entry as plain text (copy/details of a single row) at
/// `offset_secs` east of UTC.
pub fn format_entry_at(e: &Entry, offset_secs: i64) -> String {
    format_entries_at(std::slice::from_ref(e), offset_secs)
}

/// `YYYY-MM-DD HH:MM:SS` for an epoch second at
/// `offset_secs` east of UTC (no date dependency;
/// civil-from-days algorithm). Callers displaying the result
/// pass the local offset; there is deliberately no UTC-only
/// wrapper, so no user-visible path can show unlabeled UTC.
pub fn format_ts_at(ts: i64, offset_secs: i64) -> String {
    let ts = ts.saturating_add(offset_secs);
    let days = ts.div_euclid(86_400);
    let secs = ts.rem_euclid(86_400);
    let (h, mi, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02} {h:02}:{mi:02}:{s:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        static CTR: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = CTR.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "blindrss-rsslog-{tag}-{}-{nanos}-{n}.jsonl",
            std::process::id()
        ))
    }

    fn entry(ts: i64, msg: &str) -> Entry {
        Entry {
            ts,
            category: CATEGORY_IMPORT.to_string(),
            feed_title: "Feed".to_string(),
            feed_url: "https://example.com/feed".to_string(),
            message: msg.to_string(),
        }
    }

    #[test]
    fn sanitize_url_strips_userinfo_and_sensitive_params() {
        let out = sanitize_url(
            "https://user:p%40ssw0rd@feeds.example.com/rss?token=tok12345&lang=en&sig=abc123&x-amz-signature=zzz",
        );
        assert!(!out.contains("user"), "{out}");
        assert!(!out.contains("p%40ssw0rd"), "{out}");
        assert!(!out.contains("tok12345"), "{out}");
        assert!(!out.contains("abc123"), "{out}");
        assert!(!out.contains("zzz"), "{out}");
        assert!(out.contains("lang=en"), "{out}");
        assert!(out.starts_with("https://feeds.example.com/rss"), "{out}");
    }

    #[test]
    fn sanitize_url_drops_fragment_and_keeps_plain() {
        let out = sanitize_url("https://example.com/feed?a=1#access_token=fragtok");
        assert!(!out.contains("fragtok"), "{out}");
        assert!(!out.contains('#'), "{out}");
        assert!(out.contains("a=1"), "{out}");
        assert_eq!(sanitize_url(""), "");
        assert_eq!(sanitize_url("not a url"), "not a url");
    }

    #[test]
    fn sanitize_text_redacts_embedded_credentials() {
        let out = sanitize_text(
            "failed https://u:pw@h.test/x?password=hunter2&ok=1 Authorization: Bearer [REDACTED] token=tok999",
            &[],
        );
        assert!(!out.contains("pw@"), "{out}");
        assert!(!out.contains("hunter2"), "{out}");
        assert!(!out.contains("abc.def"), "{out}");
        assert!(!out.contains("tok999"), "{out}");
        assert!(out.contains("ok=1"), "{out}");
    }

    #[test]
    fn sanitize_text_redacts_known_secrets() {
        let out = sanitize_text("key is supersecretvalue here", &["supersecretvalue"]);
        assert!(!out.contains("supersecretvalue"), "{out}");
    }

    #[test]
    fn append_load_round_trip() {
        let path = temp_path("roundtrip");
        let now = 1_700_000_000;
        append_entry(&path, &entry(now, "first")).unwrap();
        append_entry(&path, &entry(now + 5, "second")).unwrap();
        let loaded = load_at(&path, now + 10);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].message, "first");
        assert_eq!(loaded[1].message, "second");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn concurrent_reader_never_sees_a_truncated_file() {
        // CI flake (v0.1.148 gate): opml_parity read the log
        // empty while a parallel test's record rewrote it.
        let path = temp_path("atomic");
        let now = now_secs();
        append_entry(&path, &entry(now, "seed")).unwrap();
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reader = {
            let (path, done) = (path.clone(), done.clone());
            std::thread::spawn(move || {
                let mut empties = 0;
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    if std::fs::read_to_string(&path).is_ok_and(|t| t.is_empty()) {
                        empties += 1;
                    }
                }
                empties
            })
        };
        for i in 0..200 {
            append_entry(&path, &entry(now, &format!("m{i}"))).unwrap();
        }
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(reader.join().unwrap(), 0, "reader saw an empty log");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn corrupt_file_is_tolerated_and_recovered() {
        let path = temp_path("corrupt");
        std::fs::write(&path, "not json\n{\"ts\":1,,bad}\n").unwrap();
        assert!(load(&path).is_empty());
        append_entry(&path, &entry(now_secs(), "ok")).unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].message, "ok");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn prune_enforces_age_and_count() {
        let now = 1_700_000_000;
        let old = entry(now - MAX_AGE_SECS - 1, "old");
        let edge = entry(now - MAX_AGE_SECS, "edge");
        let aged = prune(vec![old, edge], now);
        assert_eq!(aged.len(), 1);
        assert_eq!(aged[0].message, "edge");
        let many: Vec<Entry> = (0..600).map(|i| entry(now - 1000 + i, "m")).collect();
        let pruned = prune(many, now);
        assert_eq!(pruned.len(), MAX_ENTRIES);
    }

    #[test]
    fn prune_on_append_keeps_newest_500() {
        let path = temp_path("bound");
        let now = 1_700_000_000;
        for i in 0..505 {
            append_entry(&path, &entry(now + i as i64, &format!("m{i}"))).unwrap();
        }
        let loaded = load_at(&path, now + 600);
        assert_eq!(loaded.len(), MAX_ENTRIES);
        assert_eq!(loaded[0].message, "m5");
        assert_eq!(loaded[MAX_ENTRIES - 1].message, "m504");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn format_and_filter() {
        let now = 1_700_000_000;
        let mut e2 = entry(now + 1, "b");
        e2.category = CATEGORY_REFRESH.to_string();
        let entries = vec![entry(now, "a"), e2];
        let imp = filter(&entries, Some(CATEGORY_IMPORT));
        assert_eq!(imp.len(), 1);
        assert_eq!(imp[0].message, "a");
        assert_eq!(filter(&entries, None).len(), 2);
        let text = format_entries_at(&entries, 3600);
        // Newest first.
        assert!(
            text.find("\n    b\n").unwrap() < text.find("\n    a\n").unwrap(),
            "{text}"
        );
        // 22:13:20 UTC at +01:00 is 23:13:20 local.
        assert!(text.contains("2023-11-14 23:13:20"), "{text}");
        assert!(text.contains("] import "), "{text}");
        assert!(text.contains("] refresh "), "{text}");
        // format_entry_at agrees for a single row.
        assert!(
            format_entry_at(&entries[0], 3600).contains("2023-11-14 23:13:20"),
            "{}",
            format_entry_at(&entries[0], 3600)
        );
    }

    #[test]
    fn format_ts_at_matches_known_epoch() {
        assert_eq!(format_ts_at(0, 0), "1970-01-01 00:00:00");
        assert_eq!(format_ts_at(1_700_000_000, 0), "2023-11-14 22:13:20");
        assert_eq!(format_ts_at(951_782_400, 0), "2000-02-29 00:00:00");
    }

    #[test]
    fn format_ts_at_crosses_midnight_with_each_offset_sign() {
        // 2023-11-14 22:13:20 UTC.
        let ts = 1_700_000_000;
        // Positive offset crosses forward into the next day.
        assert_eq!(format_ts_at(ts, 2 * 3600), "2023-11-15 00:13:20");
        assert_eq!(format_ts_at(ts, 3600), "2023-11-14 23:13:20");
        // Negative offset crosses back into the previous day.
        assert_eq!(format_ts_at(ts, -23 * 3600), "2023-11-13 23:13:20");
        assert_eq!(format_ts_at(ts, -5 * 3600), "2023-11-14 17:13:20");
        // The epoch itself crosses the year boundary backwards.
        assert_eq!(format_ts_at(0, -3600), "1969-12-31 23:00:00");
        assert_eq!(format_ts_at(0, 3600), "1970-01-01 01:00:00");
    }

    #[test]
    fn clean_feed_url_redacts_secret_in_path_and_query() {
        let secret = "configuredsecret";
        let out = clean_feed_url(
            &format!("https://h.test/{secret}/feed?u={secret}&lang=en"),
            &[secret],
        );
        assert!(!out.contains(secret), "{out}");
        assert!(out.contains("lang=en"), "{out}");
        assert!(out.starts_with("https://h.test/"), "{out}");
    }

    #[test]
    fn clear_removes_file() {
        let path = temp_path("clear");
        append_entry(&path, &entry(now_secs(), "x")).unwrap();
        clear(&path).unwrap();
        assert!(load(&path).is_empty());
        clear(&path).unwrap(); // missing is fine
    }

    #[test]
    fn recorded_entry_never_stores_credentials() {
        let path = temp_path("cred");
        init(path.clone(), vec!["configuredsecret".to_string()]);
        record(
            CATEGORY_IMPORT,
            "My Feed",
            // A configured secret in the URL path and in a
            // non-sensitive-named query value (`?u=`) must be
            // scrubbed from the stored URL field too, not only
            // from the message/title.
            "https://user:p%40ss@h.test/configuredsecret/feed?token=tok12345&sig=sigval&u=configuredsecret&lang=en",
            "import failed for configuredsecret at https://a:b@h.test/x?password=hunter2",
        );
        let raw = std::fs::read_to_string(&path).unwrap();
        for needle in [
            "tok12345",
            "sigval",
            "hunter2",
            "configuredsecret",
            "p%40ss",
        ] {
            assert!(!raw.contains(needle), "log stored {needle}: {raw}");
        }
        assert!(raw.contains("lang=en"), "{raw}");
        let _ = std::fs::remove_file(&path);
    }
}
