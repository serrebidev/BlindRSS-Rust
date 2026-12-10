//! Full-text parity/recovery regressions (issues #61-#63):
//! recovery URL sanitizing, the large-challenge gate, and the
//! short complete JSON-LD story. Offline only: no test here
//! touches the network (the disabled-recovery test returns
//! before any request is built).

use blindrss_core::extract::{ExtractOutcome, extract_article, recovery_url};

#[test]
fn recovery_url_strips_credentials_tracking_query_and_fragment() {
    assert_eq!(
        recovery_url("https://reader:hunter2@example.com:8443/story?utm_source=x#top").as_deref(),
        Some("https://example.com:8443/story")
    );
    assert_eq!(
        recovery_url("https://reader@example.com/story?fbclid=abc").as_deref(),
        Some("https://example.com/story")
    );
    // A public trailing-dot host stays public.
    assert!(recovery_url("https://example.com./story").is_some());
}

#[test]
fn recovery_url_refuses_non_tracking_and_signed_queries() {
    // Stripping ?id=42 would fetch a different page; recovery
    // must refuse rather than store the wrong article.
    assert_eq!(recovery_url("https://example.com/story?id=42"), None);
    assert_eq!(recovery_url("https://example.com/story?sig=abc123"), None);
    assert_eq!(
        recovery_url("https://example.com/story?utm_source=x&page=2"),
        None
    );
    // Google News: the selecting token is in the path, so the
    // locale query may be stripped (documented route).
    assert_eq!(
        recovery_url("https://news.google.com/read/CBMiTOKEN?hl=en&gl=US").as_deref(),
        Some("https://news.google.com/read/CBMiTOKEN")
    );
}

#[test]
fn recovery_url_refuses_intranet_and_address_spellings() {
    for bad in [
        "https://192.168.1.10/story",
        "https://10.0.0.5/story",
        "https://172.16.3.4/story",
        "https://127.0.0.1/story",
        "https://169.254.1.1/story",
        "https://[::1]/story",
        "https://[fe80::1]/story",
        "https://[fd00::1]/story",
        "http://localhost/story",
        "http://localhost./story",
        "http://app.localhost/story",
        "https://printer.local/story",
        "https://printer.local./story",
        "http://nas/story",
        "https://1.2.3.999/story",
        "https://2130706433/story",
        "file:///etc/passwd",
        "ftp://example.com/story",
    ] {
        assert_eq!(recovery_url(bad), None, "{bad}");
    }
}

#[test]
fn short_complete_jsonld_story_is_accepted() {
    // Issue #61: the publisher's complete short copy, served
    // only as JSON-LD on a script-rendered page, must survive
    // the length floors. This body is over the lowered 40-char
    // floor and under the old 120-char floor.
    let body = "The council voted on Tuesday to repair the harbour wall this spring.";
    assert!(body.chars().count() >= 40 && body.chars().count() < 120);
    let html = format!(
        "<html><head><title>Harbour vote</title>\
         <script type=\"application/ld+json\">{}</script></head>\
         <body><div id=\"root\"></div></body></html>",
        serde_json::json!({"@type": "NewsArticle", "articleBody": body})
    );
    let outcome = extract_article(&html, "https://example.com/harbour-vote", None);
    let ExtractOutcome::Article { text, .. } = outcome else {
        panic!("short JSON-LD story lost: {outcome:?}");
    };
    assert!(text.contains(body), "{text}");
}

#[test]
fn recovery_setting_off_blocks_third_party_fetch() {
    let mut config = blindrss_core::config::Config::default();
    config.set_path("full_text_third_party_recovery", serde_json::json!(false));
    blindrss_core::extract::configure_recovery(&config);
    // Returns None before any network request is built.
    assert_eq!(
        blindrss_core::extract::fetch_via_jina_text("https://example.com/story"),
        None
    );
    blindrss_core::extract::configure_recovery(&blindrss_core::config::Config::default());
}
