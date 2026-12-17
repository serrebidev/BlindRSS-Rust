//! Forgejo #6 regressions: the Deleted Articles view as a real
//! `ViewScope` over `deleted_articles` tombstone snapshots —
//! paged, filtered, sorted and searched through the ordinary
//! view pipeline (Python `providers/local.py`
//! `_get_deleted_articles_page` + gui/mainframe.py display
//! sort/search; the read filter never wraps `deleted:` views),
//! with atomic restore, purge suppression, and the
//! never-a-feed Mark All guard.

use blindrss_core::db::{ArticleQuery, ViewScope, is_deleted_view_id};
use blindrss_core::{Article, Db, Feed, ParsedEntry, ParsedFeed, store_parsed};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch(tag: &str) -> (Db, PathBuf) {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "blindrss_deleted_view_{tag}_{}_{nanos}_{n}.db",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    (Db::open_or_create(&path).unwrap(), path)
}

fn article(id: &str, feed_id: &str) -> Article {
    Article {
        id: id.into(),
        feed_id: feed_id.into(),
        title: format!("Title {id}"),
        url: format!("https://example.com/{id}"),
        content: Some("body".into()),
        description: Some("desc".into()),
        date: Some("2026-01-01".into()),
        author: Some("Author".into()),
        is_read: false,
        is_favorite: false,
        media_url: None,
        media_type: None,
    }
}

fn query() -> ArticleQuery {
    ArticleQuery {
        scope: ViewScope::Deleted,
        read_filter: 0,
        media_filter: 0,
        sort_by: "date".to_string(),
        ascending: false,
        search_terms: Vec::new(),
        search_title_only: false,
        collapse_duplicate_titles: false,
    }
}

fn page_ids(db: &Db, q: &ArticleQuery, limit: usize, offset: usize) -> Vec<String> {
    db.articles_view_page(q, limit, offset)
        .unwrap()
        .into_iter()
        .map(|a| a.id)
        .collect()
}

/// Seed two feeds and five visible tombstones (d1..d3 deleted
/// through the ordinary delete path so their snapshots are
/// real, d5/d6 identity-only rows written raw like Python
/// fixtures) plus one purged tombstone (d4) that must stay out
/// of the view. Returns (db, path, f1_id, f2_id).
fn seeded(tag: &str) -> (Db, PathBuf, String, String) {
    let (db, path) = scratch(tag);
    let f1 = db
        .add_feed("https://example.com/f1", "Alpha Feed", None)
        .unwrap();
    let f2 = db
        .add_feed("https://example.com/f2", "Beta Feed", None)
        .unwrap();

    let mut d1 = article("d1", &f1.id);
    d1.title = "Zebra Story".into();
    d1.content = Some("body about telescopes".into());
    d1.description = Some("first desc".into());
    d1.author = Some("Ann".into());
    d1.date = Some("2026-01-03".into());
    db.insert_article_if_new(&d1).unwrap();

    let mut d2 = article("d2", &f1.id);
    d2.title = "Apple Episode".into();
    d2.content = Some("podcast body".into());
    d2.description = Some("second desc".into());
    d2.author = Some("Bob".into());
    d2.date = Some("2026-01-02".into());
    d2.media_url = Some("https://example.com/ep.mp3".into());
    db.insert_article_if_new(&d2).unwrap();

    let mut d3 = article("d3", &f2.id);
    d3.title = "Middle Story".into();
    d3.content = Some("telescope weekly".into());
    d3.description = Some("third desc".into());
    d3.author = Some("Ann".into());
    d3.date = Some("2026-01-01".into());
    d3.is_read = true;
    d3.is_favorite = true;
    db.insert_article_if_new(&d3).unwrap();

    for id in ["d1", "d2", "d3"] {
        assert!(db.delete_article(id).unwrap(), "delete {id}");
    }

    // Identity-only tombstones (no snapshot title): d5 keeps
    // its URL, d6 has neither.
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute(
        "INSERT INTO deleted_articles (feed_id, article_id, url, deleted_at, purged) \
         VALUES (?1, 'd5', 'https://example.com/d5', 10.0, 0)",
        rusqlite::params![f2.id],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO deleted_articles (feed_id, article_id, url, deleted_at, purged) \
         VALUES (?1, 'd6', NULL, 20.0, 0)",
        rusqlite::params![f1.id],
    )
    .unwrap();
    drop(conn);

    // A purged tombstone: suppressed identity, no snapshot.
    let d4 = article("d4", &f2.id);
    db.insert_article_if_new(&d4).unwrap();
    assert!(db.purge_article("d4").unwrap());

    (db, path, f1.id, f2.id)
}

#[test]
fn deleted_view_pages_every_snapshot_in_display_order() {
    let (db, path, _f1, _f2) = seeded("paging");
    let q = query();
    // Purged d4 is out; the rest page in date order (undated
    // snapshots last, id-descending inside the tie).
    assert_eq!(db.articles_view_count(&q).unwrap(), 5);
    assert_eq!(page_ids(&db, &q, 2, 0), ["d1", "d2"]);
    assert_eq!(page_ids(&db, &q, 2, 2), ["d3", "d6"]);
    assert_eq!(page_ids(&db, &q, 2, 4), ["d5"]);
    assert!(page_ids(&db, &q, 2, 5).is_empty());
    // The snapshot body rides along for the reader (Python's
    // deleted page returns content; the row is not in
    // `articles` for a later lookup).
    let first = db.articles_view_page(&q, 1, 0).unwrap();
    assert_eq!(first[0].content.as_deref(), Some("body about telescopes"));
    std::fs::remove_file(&path).ok();
}

#[test]
fn deleted_view_title_fallbacks_like_python() {
    let (db, path, _f1, _f2) = seeded("titles");
    let rows = db.articles_view_page(&query(), 50, 0).unwrap();
    let by_id: std::collections::HashMap<&str, &Article> =
        rows.iter().map(|a| (a.id.as_str(), a)).collect();
    assert_eq!(by_id["d5"].title, "https://example.com/d5");
    assert_eq!(by_id["d6"].title, "(deleted article)");
    assert_eq!(by_id["d1"].title, "Zebra Story");
    std::fs::remove_file(&path).ok();
}

#[test]
fn deleted_view_ignores_read_filter_but_applies_media_filter() {
    let (db, path, _f1, _f2) = seeded("filters");
    // Python never wraps `deleted:` views with the read
    // filter: both unread (d1) and read (d3) snapshots show.
    let mut q = query();
    q.read_filter = 1;
    assert_eq!(db.articles_view_count(&q).unwrap(), 5);
    q.read_filter = 2;
    assert_eq!(db.articles_view_count(&q).unwrap(), 5);
    // The media filter still applies (media_url presence, the
    // ordinary pipeline's predicate).
    let mut q = query();
    q.media_filter = 1;
    assert_eq!(page_ids(&db, &q, 50, 0), ["d2"]);
    q.media_filter = 2;
    assert_eq!(db.articles_view_count(&q).unwrap(), 4);
    std::fs::remove_file(&path).ok();
}

#[test]
fn deleted_view_search_covers_snapshot_fields_and_title_only() {
    let (db, path, _f1, _f2) = seeded("search");
    let search = |terms: &[&str], title_only: bool| {
        let mut q = query();
        q.search_terms = terms.iter().map(|s| s.to_string()).collect();
        q.search_title_only = title_only;
        page_ids(&db, &q, 50, 0)
    };
    // Content (snapshot body), feed title, media URL, and
    // EVERY-term AND across fields.
    assert_eq!(search(&["telescope"], false), ["d1", "d3"]);
    assert_eq!(search(&["alpha"], false), ["d1", "d2", "d6"]);
    assert_eq!(search(&["ep.mp3"], false), ["d2"]);
    assert_eq!(search(&["ann", "telescope"], false), ["d1", "d3"]);
    assert_eq!(search(&["ann", "zebra"], false), ["d1"]);
    // Title-only mode drops the body leg entirely.
    assert!(search(&["telescope"], true).is_empty());
    assert_eq!(search(&["zebra"], true), ["d1"]);
    // LIKE wildcards in a term are literal.
    assert!(search(&["%"], false).is_empty());
    std::fs::remove_file(&path).ok();
}

#[test]
fn deleted_view_sorts_by_name_ascending() {
    let (db, path, _f1, _f2) = seeded("sort");
    let mut q = query();
    q.sort_by = "name".to_string();
    q.ascending = true;
    // "(deleted article)" < "Apple Episode" < the d5 URL title
    // < "Middle Story" < "Zebra Story" (case-insensitive).
    assert_eq!(page_ids(&db, &q, 50, 0), ["d6", "d2", "d5", "d3", "d1"]);
    std::fs::remove_file(&path).ok();
}

#[test]
fn restore_is_atomic_and_replaces_an_existing_row() {
    let (db, path) = scratch("atomic");
    let f1 = db.add_feed("https://example.com/f1", "One", None).unwrap();
    let f2 = db.add_feed("https://example.com/f2", "Two", None).unwrap();
    let mut snap = article("a1", &f1.id);
    snap.title = "Snapshot Title".into();
    db.insert_article_if_new(&snap).unwrap();
    assert!(db.delete_article("a1").unwrap());
    // A live row with the same id under another feed appears.
    let mut live = article("a1", &f2.id);
    live.title = "Live Other".into();
    db.insert_article_if_new(&live).unwrap();

    // Force the tombstone DELETE to fail mid-restore: the
    // transaction must roll the snapshot insert back, leaving
    // the live row untouched and the tombstone in place.
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_deleted_delete BEFORE DELETE ON deleted_articles \
             BEGIN SELECT RAISE(ABORT, 'boom'); END;",
        )
        .unwrap();
    }
    assert!(db.restore_deleted_article(&f1.id, "a1").is_err());
    let still = db.article_by_id("a1").unwrap().unwrap();
    assert_eq!(still.title, "Live Other");
    assert_eq!(still.feed_id, f2.id);
    assert!(
        db.deleted_articles()
            .unwrap()
            .iter()
            .any(|a| a.id == "a1" && a.feed_id == f1.id),
        "rolled-back restore keeps its tombstone"
    );

    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("DROP TRIGGER fail_deleted_delete;")
            .unwrap();
    }
    assert!(db.restore_deleted_article(&f1.id, "a1").unwrap());
    let back = db.article_by_id("a1").unwrap().unwrap();
    assert_eq!(back.title, "Snapshot Title");
    assert_eq!(back.feed_id, f1.id);
    assert!(db.deleted_articles().unwrap().is_empty());
    assert!(!db.restore_deleted_article(&f1.id, "a1").unwrap());
    std::fs::remove_file(&path).ok();
}

#[test]
fn purge_hides_the_row_but_keeps_refresh_suppression() {
    let (db, path, f1, _f2) = seeded("purgesuppress");
    assert!(db.purge_deleted_article(&f1, "d2").unwrap());
    let q = query();
    assert_eq!(db.articles_view_count(&q).unwrap(), 4);
    assert!(!page_ids(&db, &q, 50, 0).contains(&"d2".to_string()));
    // The purged identity still suppresses refresh — by URL
    // even under a fresh publisher GUID.
    let (ids, urls) = db.deleted_tombstones_for_feed(&f1).unwrap();
    assert!(ids.contains("d2"));
    assert!(urls.contains("https://example.com/d2"));
    let feed = Feed {
        id: f1.clone(),
        url: "https://example.com/f1".into(),
        title: "Alpha Feed".into(),
        title_is_custom: false,
        category: None,
        icon_url: None,
    };
    let parsed = ParsedFeed {
        title: "Alpha Feed".into(),
        entries: vec![ParsedEntry {
            id: "brand-new-guid".into(),
            title: "Apple Episode".into(),
            url: "https://example.com/d2".into(),
            content_text: "body".into(),
            summary: String::new(),
            date: Some("2026-01-02".into()),
            author: None,
            media_url: None,
            media_type: None,
            tags: Vec::new(),
            duration: None,
        }],
    };
    assert_eq!(
        store_parsed(&db, &feed, &parsed, "deleted")
            .unwrap()
            .inserted,
        0,
        "purged URL must not resurrect on refresh"
    );
    // And a purged tombstone can never be restored back.
    assert!(!db.restore_deleted_article(&f1, "d2").unwrap());
    std::fs::remove_file(&path).ok();
}

#[test]
fn deleted_view_id_is_never_a_feed_scope_for_mark_all() {
    assert!(is_deleted_view_id("deleted:all"));
    assert!(is_deleted_view_id("deleted:anything"));
    assert!(!is_deleted_view_id("favorites:all"));
    assert!(!is_deleted_view_id(""));
    let (db, path) = scratch("markguard");
    let feed = db.add_feed("https://example.com/f", "Feed", None).unwrap();
    db.insert_article_if_new(&article("live1", &feed.id))
        .unwrap();
    for view in ["deleted:all", "deleted:some-feed"] {
        assert_eq!(db.mark_view_read(Some(view)).unwrap(), 0, "{view}");
    }
    assert_eq!(db.unread_count(None).unwrap(), 1);
    std::fs::remove_file(&path).ok();
}
