//! New-article notification payload policy (Python
//! `gui/mainframe.py`'s notification assembly:
//! `_queue_new_article_notifications_from_state`,
//! `_notification_preview_text`, `_build_notification_body`,
//! `_build_notification_activation_payload`,
//! `_load_recent_notification_items`,
//! `_resolve_notification_article`).
//!
//! Core owns the policy — which articles notify, the title /
//! body text of each notification, the shared per-refresh cap,
//! dedupe, and the capped summary's suppressed count — so it
//! is testable without a window. The app supplies one
//! [`FeedBatch`] per refreshed feed (its articles already
//! rule-filtered: `StoreOutcome::new_articles` holds exactly
//! the notification-eligible ones, Python's D13 semantics) and
//! sends the planned notifications through the platform
//! surface, routing clicks back through
//! [`resolve_payload_article`] into normal article activation.

use crate::config::Config;
use crate::db::{Article, Db};
use std::collections::VecDeque;

/// One new article as a notification candidate (Python's
/// per-article summary dict from
/// `providers/local.py::_record_new_article`). `preview_source`
/// is the raw text the preview is derived from (article content,
/// falling back to the description); the planner runs
/// [`preview_text`] over it, as Python's queue applies
/// `_notification_preview_text` to the recorded preview.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NewArticleNote {
    pub id: String,
    pub title: String,
    pub preview_source: String,
    pub url: String,
    pub media_url: String,
    pub media_type: String,
}

impl From<&Article> for NewArticleNote {
    fn from(article: &Article) -> Self {
        NewArticleNote {
            id: article.id.clone(),
            title: article.title.clone(),
            preview_source: article
                .content
                .clone()
                .filter(|c| !c.trim().is_empty())
                .or_else(|| article.description.clone())
                .unwrap_or_default(),
            url: article.url.clone(),
            media_url: article.media_url.clone().unwrap_or_default(),
            media_type: article.media_type.clone().unwrap_or_default(),
        }
    }
}

/// One feed's new items in a refresh, in refresh order.
/// `articles` is the normal path; when a producer can only
/// report a count, `generic_count` + `resolved` drive Python's
/// generic branch: `resolved` holds the recent unread items
/// the app loaded for the feed (Python
/// `_load_recent_notification_items`, newest view order,
/// already skipping ids in `notified`), and any count beyond
/// what resolved covers falls back to generic bodies.
#[derive(Debug, Clone, Default)]
pub struct FeedBatch {
    pub feed_id: String,
    pub feed_title: String,
    pub articles: Vec<NewArticleNote>,
    pub generic_count: usize,
    pub resolved: Vec<NewArticleNote>,
}

/// The click payload a notification carries (Python
/// `_build_notification_activation_payload`): enough to
/// resolve and open the article through the normal activation
/// path when the user activates the notification.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ActivationPayload {
    pub article_id: String,
    pub title: String,
    pub url: String,
    pub feed_id: String,
    pub media_url: String,
    pub media_type: String,
}

/// How many shown notifications keep a live activation
/// target (Python's `_active_notifications` deque,
/// `maxlen=500`): enough that a refresh burst stays
/// clickable in the Action Center, bounded so a long
/// session cannot accumulate notification objects forever.
pub const MAX_PENDING_NOTIFICATIONS: usize = 500;

/// Per-notification activation targets (#6). Every shown
/// notification registers under its own identity, so a
/// click resolves exactly the article that notification
/// named — in any order, and however many notifications
/// (including a payload-free overflow summary) were shown
/// after it. The single latest-payload slot this replaces
/// lost every earlier target, and the summary cleared
/// even the latest one.
///
/// Entries stay until the [`MAX_PENDING_NOTIFICATIONS`]
/// cap evicts the oldest: dismissal is deliberately not
/// pruning, as in Python, because a timed-out Windows
/// notification can still sit in the Action Center and be
/// activated from there. Taking a payload empties only
/// that entry, so a second click on the same notification
/// opens nothing and the entry is still reported when the
/// cap evicts it (the app drops the platform object then).
#[derive(Debug)]
pub struct PendingNotifications {
    next_id: u64,
    entries: VecDeque<(u64, Option<ActivationPayload>)>,
    cap: usize,
}

impl Default for PendingNotifications {
    fn default() -> Self {
        Self::new()
    }
}

impl PendingNotifications {
    pub fn new() -> Self {
        Self::with_cap(MAX_PENDING_NOTIFICATIONS)
    }

    fn with_cap(cap: usize) -> Self {
        PendingNotifications {
            next_id: 1,
            entries: VecDeque::new(),
            cap: cap.max(1),
        }
    }

    /// Register one shown notification. Returns its
    /// identity and the identities the cap evicted, oldest
    /// first, so the caller can drop those platform
    /// notification objects.
    pub fn register(&mut self, payload: Option<ActivationPayload>) -> (u64, Vec<u64>) {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.entries.push_back((id, payload));
        let mut evicted = Vec::new();
        while self.entries.len() > self.cap {
            if let Some((old, _)) = self.entries.pop_front() {
                evicted.push(old);
            }
        }
        (id, evicted)
    }

    /// The payload bound to `id`, consumed so the same
    /// notification cannot activate twice. `None` for a
    /// summary or generic notification, an already
    /// consumed one, or an evicted identity.
    pub fn take(&mut self, id: u64) -> Option<ActivationPayload> {
        self.entries
            .iter_mut()
            .find(|(entry, _)| *entry == id)
            .and_then(|(_, payload)| payload.take())
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// One notification to show, in show order.
#[derive(Debug, Clone, PartialEq)]
pub struct PlannedNotification {
    pub title: String,
    pub body: String,
    pub payload: Option<ActivationPayload>,
}

/// The planner's result for one refresh: the notifications to
/// show, how many article notifications the cap suppressed,
/// and the summary notification to append at the end of the
/// refresh when the cap suppressed any and the summary setting
/// is on (Python's `windows_notifications_show_summary_when_capped`
/// tail in the refresh drivers).
#[derive(Debug, Clone, Default)]
pub struct NotifyPlan {
    pub notifications: Vec<PlannedNotification>,
    pub suppressed: usize,
    pub summary: Option<PlannedNotification>,
}

/// Python `_notification_preview_text` /
/// `providers/local.py::_plain_text_preview`: strip markup to
/// plain text (tags become spaces, entities decoded),
/// collapse whitespace to single spaces, and truncate to
/// `max_len` characters with an ellipsis.
pub fn preview_text(raw: &str) -> String {
    preview_text_limited(raw, 180)
}

fn preview_text_limited(raw: &str, max_len: usize) -> String {
    let text = raw.trim();
    if text.is_empty() {
        return String::new();
    }
    // The queue's `_notification_preview_text` always runs
    // the markup strip (BeautifulSoup decodes entities even
    // in otherwise plain text), so this does too.
    let stripped = strip_tags(text);
    let collapsed = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > max_len {
        let keep: String = collapsed.chars().take(max_len.saturating_sub(3)).collect();
        format!("{}...", keep.trim_end())
    } else {
        collapsed
    }
}

/// Tag-stripping in the shape of BeautifulSoup's
/// `get_text(" ", strip=True)` (Python's parser path) / its
/// regex fallback (`<[^>]+>` → " "): every tag becomes a
/// space, text between tags is kept, entities are decoded.
fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut chars = html.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '<' => {
                // Consume through the closing '>'; a '<' with
                // no '>' ahead is literal text, so what was
                // scanned is put back.
                let mut scanned = String::new();
                let mut closed = false;
                for inner in chars.by_ref() {
                    if inner == '>' {
                        closed = true;
                        break;
                    }
                    scanned.push(inner);
                }
                if closed {
                    out.push(' ');
                } else {
                    out.push('<');
                    out.push_str(&scanned);
                }
            }
            '&' => {
                let mut entity = String::new();
                let mut terminated = false;
                for inner in chars.by_ref() {
                    if inner == ';' {
                        terminated = true;
                        break;
                    }
                    if !inner.is_alphanumeric() && inner != '#' {
                        // Not an entity: emit what we saw.
                        out.push('&');
                        out.push_str(&entity);
                        out.push(inner);
                        entity.clear();
                        break;
                    }
                    entity.push(inner);
                    if entity.len() > 10 {
                        out.push('&');
                        out.push_str(&entity);
                        entity.clear();
                        break;
                    }
                }
                if terminated {
                    match decode_entity(&entity) {
                        Some(decoded) => out.push(decoded),
                        None => {
                            out.push('&');
                            out.push_str(&entity);
                            out.push(';');
                        }
                    }
                } else if !entity.is_empty() {
                    out.push('&');
                    out.push_str(&entity);
                }
            }
            _ => out.push(ch),
        }
    }
    out
}

fn decode_entity(entity: &str) -> Option<char> {
    match entity {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        _ => {
            let num = entity.strip_prefix('#')?;
            let code = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
                u32::from_str_radix(hex, 16).ok()?
            } else {
                num.parse::<u32>().ok()?
            };
            char::from_u32(code)
        }
    }
}

/// Python `_build_notification_body`.
pub fn notification_body(preview: &str, feed_title: &str, include_feed: bool) -> String {
    let preview = preview.trim();
    let feed = feed_title.trim();
    if include_feed && !feed.is_empty() && !preview.is_empty() {
        return format!("{feed} - {preview}");
    }
    if include_feed && !feed.is_empty() {
        return feed.to_string();
    }
    if !preview.is_empty() {
        return preview.to_string();
    }
    "New article available.".to_string()
}

fn display_title(raw: &str) -> String {
    let title = raw.trim();
    if title.is_empty() {
        "New article".to_string()
    } else {
        title.to_string()
    }
}

/// Python `_build_notification_activation_payload`: None when
/// the item carries nothing activatable (no id, url or media
/// url).
pub fn activation_payload(item: &NewArticleNote, feed_id: &str) -> Option<ActivationPayload> {
    let article_id = item.id.trim().to_string();
    let url = item.url.trim().to_string();
    let media_url = item.media_url.trim().to_string();
    if article_id.is_empty() && url.is_empty() && media_url.is_empty() {
        return None;
    }
    Some(ActivationPayload {
        article_id,
        title: display_title(&item.title),
        url,
        feed_id: feed_id.trim().to_string(),
        media_url,
        media_type: item.media_type.trim().to_string(),
    })
}

/// The config's notification-excluded feed ids (Python
/// `_get_notification_excluded_feed_ids`).
fn excluded_feed_ids(cfg: &Config) -> std::collections::HashSet<String> {
    cfg.raw()
        .get("windows_notifications_excluded_feeds")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Plan one refresh's notifications (Python
/// `_queue_new_article_notifications_from_state` applied to
/// each feed state in order, plus the refresh drivers'
/// capped-summary tail). Pure: no I/O beyond reading `cfg`.
fn unread_parts(unread_articles: i64, unread_podcasts: i64) -> Vec<String> {
    let mut parts = Vec::new();
    if unread_articles > 0 {
        parts.push(format!(
            "{unread_articles} unread article{}",
            if unread_articles == 1 { "" } else { "s" }
        ));
    }
    if unread_podcasts > 0 {
        parts.push(format!(
            "{unread_podcasts} unread podcast{}",
            if unread_podcasts == 1 { "" } else { "s" }
        ));
    }
    parts
}

/// The tray icon's text (Forgejo BlindRSS-Rust #2): the
/// app name plus the unread split next to it when there
/// is anything unread; the plain name when there is not,
/// so nothing unread is displayed then.
pub fn tray_tooltip(unread_articles: i64, unread_podcasts: i64) -> String {
    let parts = unread_parts(unread_articles, unread_podcasts);
    if parts.is_empty() {
        "BlindRSS".to_string()
    } else {
        format!("BlindRSS - {}", parts.join(", "))
    }
}

/// The spoken unread summary for the Announce Unread
/// shortcut (Forgejo BlindRSS-Rust #2).
pub fn unread_announcement(unread_articles: i64, unread_podcasts: i64) -> String {
    let parts = unread_parts(unread_articles, unread_podcasts);
    if parts.is_empty() {
        "No unread articles or podcasts.".to_string()
    } else if parts.len() == 2 {
        format!("{} and {}.", parts[0], parts[1])
    } else {
        format!("{}.", parts[0])
    }
}

pub fn plan_notifications(cfg: &Config, batches: &[FeedBatch]) -> NotifyPlan {
    let mut plan = NotifyPlan::default();
    if !cfg.get_bool("windows_notifications_enabled", false) {
        return plan;
    }
    let excluded = excluded_feed_ids(cfg);
    let include_feed = cfg.get_bool("windows_notifications_include_feed_name", true);
    let max = cfg.get_i64("windows_notifications_max_per_refresh", 0);
    // Python: remaining None means unlimited (cap <= 0).
    let mut remaining: Option<usize> = if max <= 0 { None } else { Some(max as usize) };
    let mut notified: std::collections::HashSet<String> = std::collections::HashSet::new();

    for batch in batches {
        let feed_id = batch.feed_id.trim();
        if !feed_id.is_empty() && excluded.contains(feed_id) {
            continue;
        }
        let feed_title = batch.feed_title.trim();
        // Python returns from the queue for this state when
        // the budget is already spent: its items are neither
        // shown nor counted as suppressed.
        if remaining == Some(0) {
            continue;
        }
        if batch.articles.is_empty() {
            plan_generic(
                batch,
                feed_id,
                feed_title,
                include_feed,
                &mut remaining,
                &mut notified,
                &mut plan,
            );
        } else {
            for item in &batch.articles {
                if remaining == Some(0) {
                    plan.suppressed += 1;
                    continue;
                }
                let id = item.id.trim();
                if !id.is_empty() {
                    if notified.contains(id) {
                        continue;
                    }
                    notified.insert(id.to_string());
                }
                let body = notification_body(
                    &preview_text(&item.preview_source),
                    feed_title,
                    include_feed,
                );
                plan.notifications.push(PlannedNotification {
                    title: display_title(&item.title),
                    body,
                    payload: activation_payload(item, feed_id),
                });
                if let Some(rem) = remaining {
                    remaining = Some(rem - 1);
                }
            }
        }
    }

    if plan.suppressed > 0 && cfg.get_bool("windows_notifications_show_summary_when_capped", true) {
        let hidden = plan.suppressed;
        let body = if hidden == 1 {
            format!("{hidden} new article notification was suppressed by your cap.")
        } else {
            format!("{hidden} new article notifications were suppressed by your cap.")
        };
        plan.summary = Some(PlannedNotification {
            title: "BlindRSS".to_string(),
            body,
            payload: None,
        });
    }
    plan
}

/// Python's generic branch: the state carried only a count.
/// Resolved items notify per-article first; the unresolved
/// remainder falls back to generic bodies.
#[allow(clippy::too_many_arguments)]
fn plan_generic(
    batch: &FeedBatch,
    feed_id: &str,
    feed_title: &str,
    include_feed: bool,
    remaining: &mut Option<usize>,
    notified: &mut std::collections::HashSet<String>,
    plan: &mut NotifyPlan,
) {
    let mut generic = batch.generic_count;
    if generic == 0 {
        return;
    }
    if let Some(rem) = *remaining
        && generic > rem
    {
        plan.suppressed += generic - rem;
        generic = rem;
    }
    let mut sent = 0usize;
    // Python's loader returns at most `generic` items.
    for item in batch.resolved.iter().take(generic) {
        let id = item.id.trim();
        if !id.is_empty() {
            if notified.contains(id) {
                continue;
            }
            notified.insert(id.to_string());
        }
        let body = notification_body(
            &preview_text(&item.preview_source),
            feed_title,
            include_feed,
        );
        plan.notifications.push(PlannedNotification {
            title: display_title(&item.title),
            body,
            payload: activation_payload(item, feed_id),
        });
        sent += 1;
        if let Some(rem) = *remaining {
            *remaining = Some(rem - 1);
        }
    }
    for _ in 0..generic.saturating_sub(sent) {
        let body = if include_feed && !feed_title.is_empty() {
            feed_title.to_string()
        } else {
            "New article available.".to_string()
        };
        plan.notifications.push(PlannedNotification {
            title: "New article".to_string(),
            body,
            payload: None,
        });
        if let Some(rem) = *remaining {
            *remaining = Some(rem - 1);
        }
    }
}

/// Resolve a clicked notification's payload to an article
/// (Python `_resolve_notification_article`): the currently
/// displayed articles first (by id, then by url), then the
/// store by id, then an article constructed from the payload
/// itself when it carries a url or media url to open.
pub fn resolve_payload_article(
    payload: &ActivationPayload,
    current: &[Article],
    db: Option<&Db>,
) -> Option<Article> {
    let article_id = payload.article_id.trim();
    let article_url = payload.url.trim();
    for article in current {
        if !article_id.is_empty() && article.id.trim() == article_id {
            return Some(article.clone());
        }
        if !article_url.is_empty() && article.url.trim() == article_url {
            return Some(article.clone());
        }
    }
    if !article_id.is_empty()
        && let Some(db) = db
        && let Ok(Some(article)) = db.article_by_id(article_id)
    {
        return Some(article);
    }
    let media_url = payload.media_url.trim();
    if article_url.is_empty() && media_url.is_empty() {
        return None;
    }
    let id = if !article_id.is_empty() {
        article_id.to_string()
    } else if !article_url.is_empty() {
        article_url.to_string()
    } else {
        media_url.to_string()
    };
    Some(Article {
        id,
        feed_id: payload.feed_id.trim().to_string(),
        title: display_title(&payload.title),
        url: article_url.to_string(),
        content: Some(String::new()),
        description: None,
        date: None,
        author: None,
        is_read: false,
        is_favorite: false,
        media_url: if media_url.is_empty() {
            None
        } else {
            Some(media_url.to_string())
        },
        media_type: if payload.media_type.trim().is_empty() {
            None
        } else {
            Some(payload.media_type.trim().to_string())
        },
    })
}

/// Arguments for a macOS `osascript` notification (#6).
/// Title and body are feed-controlled, so they travel as
/// `argv` items, never interpolated into the script: the
/// old string form escaped only double quotes, so a
/// trailing backslash broke (or bent) the AppleScript.
/// Verified on macOS that `on run argv` passes quotes and
/// trailing backslashes through verbatim.
pub fn osascript_notification_args(title: &str, body: &str) -> Vec<String> {
    vec![
        "-e".to_string(),
        "on run argv".to_string(),
        "-e".to_string(),
        "display notification (item 1 of argv) with title (item 2 of argv)".to_string(),
        "-e".to_string(),
        "end run".to_string(),
        "--".to_string(),
        body.to_string(),
        title.to_string(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unread_texts_match_issue_2() {
        // Forgejo #2: nothing unread shows/says nothing
        // extra; the split names articles and podcasts
        // with correct plurals.
        assert_eq!(tray_tooltip(0, 0), "BlindRSS");
        assert_eq!(tray_tooltip(1, 0), "BlindRSS - 1 unread article");
        assert_eq!(tray_tooltip(0, 2), "BlindRSS - 2 unread podcasts");
        assert_eq!(
            tray_tooltip(3, 1),
            "BlindRSS - 3 unread articles, 1 unread podcast"
        );
        assert_eq!(unread_announcement(0, 0), "No unread articles or podcasts.");
        assert_eq!(unread_announcement(1, 0), "1 unread article.");
        assert_eq!(unread_announcement(0, 1), "1 unread podcast.");
        assert_eq!(
            unread_announcement(2, 3),
            "2 unread articles and 3 unread podcasts."
        );
    }

    #[test]
    fn preview_strips_tags_and_collapses_whitespace() {
        assert_eq!(
            preview_text("<p>Hello <b>wide</b>   world</p>\n<p>again</p>"),
            "Hello wide world again"
        );
        assert_eq!(preview_text("plain   text\nhere"), "plain text here");
        assert_eq!(preview_text(""), "");
        assert_eq!(preview_text("a &amp; b &lt;ok&gt;"), "a & b <ok>");
    }

    #[test]
    fn preview_truncates_at_180_with_ellipsis() {
        let raw = "x".repeat(200);
        let out = preview_text(&raw);
        assert_eq!(out.chars().count(), 180);
        assert!(out.ends_with("..."));
        let exact = "y".repeat(180);
        assert_eq!(preview_text(&exact), exact);
    }

    #[test]
    fn body_combines_feed_and_preview() {
        assert_eq!(notification_body("prev", "Feed", true), "Feed - prev");
        assert_eq!(notification_body("", "Feed", true), "Feed");
        assert_eq!(notification_body("prev", "Feed", false), "prev");
        assert_eq!(notification_body("", "", true), "New article available.");
    }

    #[test]
    fn osascript_args_never_interpolate_feed_text() {
        // #6: quotes, trailing backslashes, and AppleScript
        // syntax in feed text must stay inert argv items.
        let title = r#"Feed \"; do shell script "id\"#;
        let body = r#"a"b\"#;
        let args = osascript_notification_args(title, body);
        assert_eq!(args.len(), 9);
        assert_eq!(args[6], "--");
        assert_eq!(args[7], body);
        assert_eq!(args[8], title);
        for script in &args[..6] {
            assert!(!script.contains(title));
            assert!(!script.contains(body));
            assert!(!script.contains("do shell script"));
        }
    }
    fn payload(id: &str) -> ActivationPayload {
        ActivationPayload {
            article_id: id.to_string(),
            title: format!("Article {id}"),
            url: format!("https://example.test/{id}"),
            feed_id: "feed".to_string(),
            media_url: String::new(),
            media_type: String::new(),
        }
    }

    #[test]
    fn reverse_order_clicks_open_the_exact_article() {
        // #6 acceptance: two notifications shown in order,
        // clicked in reverse, resolve their own article
        // both times.
        let mut pending = PendingNotifications::new();
        let (first, evicted) = pending.register(Some(payload("a")));
        assert!(evicted.is_empty());
        let (second, _) = pending.register(Some(payload("b")));
        assert_ne!(first, second);
        assert_eq!(pending.take(second), Some(payload("b")));
        assert_eq!(pending.take(first), Some(payload("a")));
        // A consumed notification cannot activate again,
        // and an unknown identity resolves nothing.
        assert_eq!(pending.take(first), None);
        assert_eq!(pending.take(9999), None);
    }

    #[test]
    fn overflow_summary_keeps_other_targets() {
        // #6 acceptance: the capped summary has its own
        // payload-free identity and clears nothing — the
        // exact failure of the old single slot, which the
        // summary set to None.
        let mut pending = PendingNotifications::new();
        let (first, _) = pending.register(Some(payload("a")));
        let (second, _) = pending.register(Some(payload("b")));
        let (summary, _) = pending.register(None);
        assert_eq!(pending.take(summary), None);
        assert_eq!(pending.take(first), Some(payload("a")));
        assert_eq!(pending.take(second), Some(payload("b")));
        // A later refresh replaces nothing either.
        let (third, _) = pending.register(Some(payload("c")));
        let (fourth, _) = pending.register(Some(payload("d")));
        assert_eq!(pending.take(third), Some(payload("c")));
        assert_eq!(pending.take(fourth), Some(payload("d")));
    }

    #[test]
    fn cap_evicts_oldest_and_reports_it() {
        let mut pending = PendingNotifications::with_cap(3);
        let (a, _) = pending.register(Some(payload("a")));
        let (b, _) = pending.register(Some(payload("b")));
        let (c, _) = pending.register(None);
        // Clicking b first must not stop b being reported
        // when the cap reaches it: the app still holds its
        // platform object.
        assert_eq!(pending.take(b), Some(payload("b")));
        let (d, evicted) = pending.register(Some(payload("d")));
        assert_eq!(evicted, vec![a]);
        assert_eq!(pending.len(), 3);
        assert_eq!(pending.take(a), None);
        let (_, evicted) = pending.register(Some(payload("e")));
        assert_eq!(evicted, vec![b]);
        assert_eq!(pending.take(c), None);
        assert_eq!(pending.take(d), Some(payload("d")));
        assert!(!pending.is_empty());
    }
}
