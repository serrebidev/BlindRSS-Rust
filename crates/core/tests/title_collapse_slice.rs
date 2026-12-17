//! Collapse duplicate article titles (Python PR #159,
//! `_apply_duplicate_title_filter`): an opt-in, display-time
//! filter that collapses rows sharing a normalized title down
//! to the newest copy. Mirrors the Python test cases in
//! `tests/test_duplicate_title_collapse.py`, adapted to the
//! Rust shape: the pure collapse lives in core, and the paged
//! view query applies it over the whole view when
//! `ArticleQuery::collapse_duplicate_titles` is set. (Python's
//! "default config ships the key off" case has no core
//! counterpart here: the Rust default lives at the call sites,
//! `get_bool("collapse_duplicate_titles", false)` in the app's
//! state load and Settings.)

use blindrss_core::Article;
use blindrss_core::Db;
use blindrss_core::db::{ArticleQuery, ViewScope, collapse_duplicate_titles, duplicate_title_key};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

fn article(id: &str, title: &str, date: Option<&str>) -> Article {
    Article {
        id: id.into(),
        feed_id: "f1".into(),
        title: title.into(),
        url: format!("https://example.com/{id}"),
        content: None,
        description: None,
        date: date.map(str::to_string),
        author: None,
        is_read: false,
        is_favorite: false,
        media_url: None,
        media_type: None,
    }
}

fn ids(articles: &[Article]) -> Vec<&str> {
    articles.iter().map(|a| a.id.as_str()).collect()
}

#[test]
fn keeps_newest_of_a_duplicate_group() {
    let out = collapse_duplicate_titles(vec![
        article("old", "Same Story", Some("2026-01-01T09:00:00+00:00")),
        article("new", "Same Story", Some("2026-01-03T09:00:00+00:00")),
        article("mid", "Same Story", Some("2026-01-02T09:00:00+00:00")),
    ]);
    assert_eq!(ids(&out), ["new"]);
}

#[test]
fn preserves_input_order_of_survivors() {
    let out = collapse_duplicate_titles(vec![
        article("b1", "Beta", Some("2026-01-01T09:00:00+00:00")),
        article("a1", "Alpha", Some("2026-01-01T09:00:00+00:00")),
        article("b2", "Beta", Some("2026-01-02T09:00:00+00:00")),
        article("c1", "Gamma", Some("2026-01-01T09:00:00+00:00")),
    ]);
    // b2 survives for Beta and keeps its own input position.
    assert_eq!(ids(&out), ["a1", "b2", "c1"]);
}

#[test]
fn title_comparison_ignores_case_and_whitespace() {
    let out = collapse_duplicate_titles(vec![
        article("a", "  The   Big Story ", Some("2026-01-01T09:00:00+00:00")),
        article("b", "the big story", Some("2026-01-02T09:00:00+00:00")),
        article("c", "THE BIG STORY", Some("2026-01-03T09:00:00+00:00")),
    ]);
    assert_eq!(ids(&out), ["c"]);
    assert_eq!(duplicate_title_key("  The   Big Story "), "the big story");
    assert_eq!(duplicate_title_key(""), "");
    assert_eq!(duplicate_title_key("   "), "");
}

#[test]
fn untitled_articles_are_never_grouped() {
    let out = collapse_duplicate_titles(vec![
        article("a", "", Some("2026-01-01T09:00:00+00:00")),
        article("b", "", Some("2026-01-03T09:00:00+00:00")),
        article("c", "   ", Some("2026-01-02T09:00:00+00:00")),
    ]);
    assert_eq!(ids(&out), ["a", "b", "c"]);
}

#[test]
fn distinct_titles_are_untouched() {
    let out = collapse_duplicate_titles(vec![
        article("a", "One", Some("2026-01-01T09:00:00+00:00")),
        article("b", "Two", Some("2026-01-02T09:00:00+00:00")),
        article("c", "Three", Some("2026-01-03T09:00:00+00:00")),
    ]);
    assert_eq!(ids(&out), ["a", "b", "c"]);
}

#[test]
fn equal_timestamps_break_the_tie_stably() {
    // Same date: the larger id wins, whichever order the rows
    // arrive in, so the survivor is the same on every rebuild.
    let forward = collapse_duplicate_titles(vec![
        article("a", "Same", Some("2026-01-01T09:00:00+00:00")),
        article("b", "Same", Some("2026-01-01T09:00:00+00:00")),
    ]);
    let reverse = collapse_duplicate_titles(vec![
        article("b", "Same", Some("2026-01-01T09:00:00+00:00")),
        article("a", "Same", Some("2026-01-01T09:00:00+00:00")),
    ]);
    assert_eq!(ids(&forward), ["b"]);
    assert_eq!(ids(&reverse), ["b"]);
}

#[test]
fn read_state_does_not_decide_the_survivor() {
    let mut newer_read = article("new", "Same", Some("2026-01-03T09:00:00+00:00"));
    newer_read.is_read = true;
    let out = collapse_duplicate_titles(vec![
        article("old", "Same", Some("2026-01-01T09:00:00+00:00")),
        newer_read,
    ]);
    assert_eq!(ids(&out), ["new"]);
}

#[test]
fn missing_timestamp_is_treated_as_oldest() {
    let out = collapse_duplicate_titles(vec![
        article("nodate", "Same", None),
        article("dated", "Same", Some("2026-01-01T09:00:00+00:00")),
    ]);
    assert_eq!(ids(&out), ["dated"]);
    // Two undated copies still collapse deterministically, by id.
    let out =
        collapse_duplicate_titles(vec![article("a", "Same", None), article("b", "Same", None)]);
    assert_eq!(ids(&out), ["b"]);
}

#[test]
fn empty_and_single_item_lists() {
    assert!(collapse_duplicate_titles(Vec::new()).is_empty());
    let out = collapse_duplicate_titles(vec![article("a", "One", None)]);
    assert_eq!(ids(&out), ["a"]);
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch(tag: &str) -> (Db, PathBuf) {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "blindrss_title_collapse_{tag}_{}_{nanos}_{n}.db",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    let db = Db::open_or_create(&path).unwrap();
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(
        "INSERT INTO feeds (id, url, title, title_is_custom, category, icon_url) \
         VALUES ('f1','https://example.com/f1','Feed',0,NULL,NULL);
         INSERT INTO articles (id, feed_id, title, url, content, description, date, \
         author, is_read, is_favorite, media_url, media_type) VALUES \
         ('x1','f1','Same Story','https://example.com/x1',NULL,NULL,'2026-01-01',NULL,0,0,NULL,NULL), \
         ('x2','f1','Same Story','https://example.com/x2',NULL,NULL,'2026-01-03',NULL,0,0,NULL,NULL), \
         ('x3','f1','same story','https://example.com/x3',NULL,NULL,'2026-01-02',NULL,0,0,NULL,NULL), \
         ('y1','f1','Other','https://example.com/y1',NULL,NULL,'2026-01-04',NULL,0,0,NULL,NULL), \
         ('z1','f1','','https://example.com/z1',NULL,NULL,'2026-01-05',NULL,0,0,NULL,NULL);",
    )
    .unwrap();
    (db, path)
}

fn query(collapse: bool) -> ArticleQuery {
    ArticleQuery {
        scope: ViewScope::All,
        read_filter: 0,
        media_filter: 0,
        sort_by: "date".to_string(),
        ascending: false,
        search_terms: Vec::new(),
        search_title_only: false,
        collapse_duplicate_titles: collapse,
    }
}

#[test]
fn view_page_and_count_keep_every_row_when_disabled() {
    let (db, _path) = scratch("off");
    let q = query(false);
    assert_eq!(db.articles_view_count(&q).unwrap(), 5);
    assert_eq!(db.articles_view_page(&q, 400, 0).unwrap().len(), 5);
}

#[test]
fn view_page_and_count_collapse_when_enabled() {
    let (db, _path) = scratch("on");
    let q = query(true);
    // x2 survives its group (newest), y1 and the untitled z1
    // stay: 3 rows, in display (date DESC) order.
    assert_eq!(db.articles_view_count(&q).unwrap(), 3);
    let page: Vec<String> = db
        .articles_view_page(&q, 400, 0)
        .unwrap()
        .into_iter()
        .map(|a| a.id)
        .collect();
    assert_eq!(page, ["z1", "y1", "x2"]);
    // Paging slices the collapsed list, across the whole view.
    let first: Vec<String> = db
        .articles_view_page(&q, 2, 0)
        .unwrap()
        .into_iter()
        .map(|a| a.id)
        .collect();
    let rest: Vec<String> = db
        .articles_view_page(&q, 2, 2)
        .unwrap()
        .into_iter()
        .map(|a| a.id)
        .collect();
    assert_eq!(first, ["z1", "y1"]);
    assert_eq!(rest, ["x2"]);
}
