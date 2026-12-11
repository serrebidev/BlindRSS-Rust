//! RSS Log (0.1.143): a failed refresh is recorded through
//! the one shared refresh path, sanitized, without network.

use blindrss_core::{Db, Feed};

#[test]
fn refresh_failure_is_logged_sanitized() {
    let db_path = std::env::temp_dir().join(format!(
        "blindrss-rsslog-refresh-{}.db",
        uuid::Uuid::new_v4()
    ));
    let log_path = std::env::temp_dir().join(format!(
        "blindrss-rsslog-refresh-{}.jsonl",
        uuid::Uuid::new_v4()
    ));
    blindrss_core::rss_log::init(log_path.clone(), vec![]);
    let db = Db::open_or_create(&db_path).unwrap();
    let cancellation = std::sync::atomic::AtomicBool::new(false);
    // A cancelled refresh is a user stop, not a failure: it
    // must log nothing.
    let feed = Feed {
        id: "broken".to_string(),
        url: "https://user:p%40ss@127.0.0.1:1/feed?token=tok12345&lang=en".to_string(),
        title: "Broken Feed".to_string(),
        title_is_custom: false,
        category: None,
        icon_url: None,
    };
    cancellation.store(true, std::sync::atomic::Ordering::Relaxed);
    let cancelled = blindrss_core::refresh::refresh_feed_with_options(
        &db,
        &feed,
        "deleted",
        None,
        false,
        &cancellation,
    );
    assert_eq!(cancelled.unwrap_err(), "refresh cancelled");
    assert!(blindrss_core::rss_log::load(&log_path).is_empty());

    cancellation.store(false, std::sync::atomic::Ordering::Relaxed);
    let failed = blindrss_core::refresh::refresh_feed_with_options(
        &db,
        &feed,
        "deleted",
        None,
        false,
        &cancellation,
    );
    assert!(failed.is_err());
    let entries = blindrss_core::rss_log::load(&log_path);
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].category, "refresh");
    assert_eq!(entries[0].feed_title, "Broken Feed");
    let raw = std::fs::read_to_string(&log_path).unwrap();
    for needle in ["tok12345", "p%40ss"] {
        assert!(!raw.contains(needle), "log stored {needle}: {raw}");
    }
    assert!(raw.contains("lang=en"), "{raw}");
    // The identical failure again is deduped, not flooded.
    let _ = blindrss_core::refresh::refresh_feed_with_options(
        &db,
        &feed,
        "deleted",
        None,
        false,
        &cancellation,
    );
    assert_eq!(blindrss_core::rss_log::load(&log_path).len(), 1);
    let _ = std::fs::remove_file(&db_path);
    let _ = std::fs::remove_file(&log_path);
}
