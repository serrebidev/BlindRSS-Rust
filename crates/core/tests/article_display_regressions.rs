use blindrss_core::{Db, Feed};

#[test]
fn bluesky_missing_titles_use_post_text_for_new_and_cached_articles() {
    let path = std::env::temp_dir().join(format!("blindrss-bluesky-{}.db", uuid::Uuid::new_v4()));
    let db = Db::open_or_create(&path).unwrap();
    let feed = Feed {
        id: "bluesky".into(),
        url: "https://bsky.app/profile/example/rss".into(),
        title: "Bluesky".into(),
        title_is_custom: false,
        category: None,
        icon_url: None,
    };
    db.insert_feed_if_missing(&feed).unwrap();
    let parsed = blindrss_core::feeds::parse_feed(br#"<rss version="2.0"><channel><title>Bluesky</title><item><guid>post</guid><link>https://bsky.app/profile/example/post/one</link><description><![CDATA[<p>Radical comes from a Latin word meaning &quot;root.&quot;</p><p>New paragraph.</p>]]></description></item></channel></rss>"#).unwrap();
    blindrss_core::refresh::store_parsed(&db, &feed, &parsed, "deleted").unwrap();
    assert_eq!(
        db.article_by_id("post").unwrap().unwrap().title,
        "Radical comes from a Latin word meaning \"root.\" New paragraph."
    );

    let stored: String = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row("SELECT title FROM articles WHERE id = 'post'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(
        stored,
        "Radical comes from a Latin word meaning \"root.\" New paragraph."
    );

    rusqlite::Connection::open(&path).unwrap().execute("UPDATE articles SET title = 'No Title', is_read = 1, is_favorite = 1 WHERE id = 'post'", []).unwrap();
    let cached = db.article_by_id("post").unwrap().unwrap();
    assert_eq!(
        cached.title,
        "Radical comes from a Latin word meaning \"root.\" New paragraph."
    );
    assert!(cached.is_read && cached.is_favorite);
    let rows = db.articles_light(Some("bluesky"), 10).unwrap();
    assert_eq!(
        rows[0].title,
        "Radical comes from a Latin word meaning \"root.\" New paragraph."
    );
    assert!(rows[0].is_read && rows[0].is_favorite);
    drop(db);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn title_previews_preserve_real_titles_and_bound_unicode_text() {
    use blindrss_core::feeds::article_title;
    assert_eq!(
        article_title("Real episode title", "<a>Footer</a>"),
        "Real episode title"
    );
    assert_eq!(article_title("No Title", ""), "No Title");
    assert_eq!(article_title("", ""), "No Title");
    assert_eq!(article_title("No title", "<p>A &amp; B</p>"), "A & B");
    assert_eq!(article_title("", &"é".repeat(83)), "é".repeat(83));
    assert_eq!(
        article_title("", &"é".repeat(84)),
        format!("{}...", "é".repeat(80))
    );
}

#[test]
fn title_preview_html_keeps_text_nodes_without_reader_annotations() {
    use blindrss_core::feeds::article_title;
    assert_eq!(
        article_title("", "<span>Hello</span><span>world</span>"),
        "Hello world"
    );
    assert_eq!(
        article_title("", "<script>\u{130}\u{e9}</script><p>Hello</p>"),
        "Hello"
    );
    assert_eq!(
        article_title(
            "",
            "<h2>Heading</h2><blockquote>Words</blockquote><a href='https://example.com'>Link</a>"
        ),
        "Heading Words Link"
    );
}

#[test]
fn reader_html_skips_unicode_script_without_panicking() {
    assert_eq!(
        blindrss_core::extract::html_to_text("<script>\u{130}\u{e9}</script><p>Hello</p>"),
        "Hello"
    );
}

/// Hard-wrapped HTML inside a table-based page layout (the
/// netmeister.org blog shape): every paragraph must reach the
/// plain reader as ONE line (Ctrl+Up/Down paragraph navigation),
/// a pre-wrap quote's blank line stays a paragraph break, `<pre>`
/// code keeps its lines, and the layout cell holding the article
/// is never re-appended as "Table data".
#[test]
fn hard_wrapped_table_layout_page_reads_one_paragraph_per_line() {
    let para = |n: usize| {
        format!(
            "<p>\n            Paragraph {n} starts here and keeps going\n            across several source lines with a <a\n            href=\"https://example.com/{n}\">link in it</a>\n            and then it continues for a while longer so the\n            extractor sees real prose and not a stub.\n          </p>\n\n"
        )
    };
    let body: String = (1..=8).map(para).collect();
    let page = format!(
        "<!DOCTYPE html><html><head><title>Wrapped</title></head><body>\
         <h1>Site name</h1><h2>Wrapped</h2>\
         <table style=\"border-style:none; width:100%\"><tr><td>\n{body}\
         <blockquote style=\"white-space: pre-wrap;\">Quoted first line goes\nonto a second line here.\n\nSecond quoted paragraph\nalso wraps.</blockquote>\n\
         <pre>fn main() {{\n    run();\n}}</pre>\n\
         {more}</td></tr></table></body></html>",
        more = (9..=12).map(para).collect::<String>()
    );
    let text = match blindrss_core::extract::extract_article(
        &page,
        "https://example.com/blog/wrapped.html",
        None,
    ) {
        blindrss_core::ExtractOutcome::Article { text, .. } => text,
        other => panic!("expected an article, got {other:?}"),
    };
    for n in 1..=12 {
        let line = text
            .lines()
            .find(|l| l.starts_with(&format!("Paragraph {n} ")))
            .unwrap_or_else(|| panic!("paragraph {n} missing:\n{text}"));
        assert!(
            line.ends_with("not a stub."),
            "paragraph {n} split across lines:\n{text}"
        );
        assert!(line.contains("with a link in it and then"), "{line}");
    }
    assert!(
        text.lines()
            .any(|l| l == "Quoted first line goes onto a second line here."),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|l| l == "Second quoted paragraph also wraps."),
        "{text}"
    );
    assert!(
        text.contains("fn main() {\nrun();\n}"),
        "pre lost its lines:\n{text}"
    );
    assert!(
        !text.contains("Table data"),
        "layout cell re-appended:\n{text}"
    );
}

#[test]
fn collapse_source_whitespace_keeps_markup_and_verbatim_blocks() {
    use blindrss_core::extract::collapse_source_whitespace as c;
    assert_eq!(
        c("<p>a\n  b <a\n href=\"x\">c</a>\n d</p>"),
        "<p>a b <a\n href=\"x\">c</a> d</p>"
    );
    assert_eq!(c("<pre>a\n  b</pre> x\n y"), "<pre>a\n  b</pre> x y");
    assert_eq!(
        c("<pre>a<pre>b\n</pre>c\n</pre>d\n e"),
        "<pre>a<pre>b\n</pre>c\n</pre>d e"
    );
    assert_eq!(
        c("<script>var a=1; // x\nb()</script>"),
        "<script>var a=1; // x\nb()</script>"
    );
    assert_eq!(c("<!-- a\n b -->x\n\ny"), "<!-- a\n b -->x y");
    assert_eq!(
        c("<div style=\"white-space:pre-wrap\">a\nb\n\nc<div>d</div>\ne</div>f\n\ng"),
        "<div style=\"white-space:pre-wrap\">a b\nc<div>d</div> e</div>f g"
    );
    assert_eq!(
        c("<img style=\"white-space:pre\">a\n b"),
        "<img style=\"white-space:pre\">a b"
    );
    assert_eq!(c("x < y\n z"), "x < y z");
}

#[test]
fn gsmarena_battery_table_reads_one_row_per_line() {
    // v0.1.112 report: the 370-row battery table blew the 100-row
    // layout cap and reached the reader as one "Table data: a | b"
    // line. Python lifts the cap for this table (max_rows=None).
    let rows: String = (1..=150)
        .map(|i| format!("<tr><td>Phone {i}</td><td>{}:00h</td></tr>", 200 - i))
        .collect();
    let html = format!(
        "<html><head><title>Battery life test results v2.0</title></head><body><article>\
         <p>This page puts together the stats for all phones we have tested in our most recent \
         Battery life test 2.0. Our former battery test is now discontinued, and the endurance \
         ratings are archived here. Find all about our battery life testing procedure here.</p>\
         <table id=\"battery-table\"><thead><tr><th>Phone</th><th>Your score</th></tr></thead>\
         <tbody>{rows}</tbody></table></article></body></html>"
    );
    let url = "https://www.gsmarena.com/battery-test-v2.php3";
    let blindrss_core::ExtractOutcome::Article { text, .. } =
        blindrss_core::extract::extract_article(&html, url, None)
    else {
        panic!("battery page did not extract");
    };
    assert!(!text.contains("Table data:"), "{text}");
    assert!(text.contains("Table with 150 rows and 2 columns."));
    assert!(text.contains("Row 1: Phone: Phone 1; Your score: 199:00h."));
    assert!(text.contains("Row 150: Phone: Phone 150; Your score: 50:00h."));
}

#[test]
fn android_authority_credits_and_google_promo_are_dropped() {
    // v0.1.112 report: full text opened with "Kaitlyn Cimino /
    // Android Authority" and "Add Android Authority on Google:".
    // Credits sit in hashed-class divs after each <picture>; the
    // page JSON names every one.
    let html = "<div class=\"e_a\"><picture><img alt=\"A watch\" src=\"a.jpg\"/></picture>\
        <div class=\"e_TI e_8G\"><div class=\"e_HC\">Kaitlyn Cimino / Android Authority</div></div></div>\
        <div class=\"e_mi\"><div class=\"e_hi\"><div class=\"e_li\">Add Android Authority on Google: </div>\
        <div class=\"e_ii\"><a href=\"https://andauth.co/x\">Google</a></div></div></div>\
        <p>Fitness trackers are having a moment.</p><h2>Amazfit Bip Max</h2>\
        <div class=\"e_a\"><picture><img alt=\"Bip\" src=\"b.jpg\"/></picture>\
        <div class=\"e_TI\"><div class=\"e_HC\">Amazfit</div></div></div>\
        <p>Amazfit makes cheap watches.</p>\
        <script>window.d={\"image\":{\"credits\":[{\"title\":\"Kaitlyn Cimino / Android Authority\",\"pLink\":null}]},\
        \"b\":{\"credits\":[{\"title\":\"Amazfit\",\"pLink\":null}]}}</script>";
    let out = blindrss_core::extract::drop_image_credits(html);
    assert!(
        !out.contains(">Kaitlyn Cimino / Android Authority<"),
        "{out}"
    );
    assert!(!out.contains("Add Android Authority on Google"), "{out}");
    assert!(!out.contains(">Amazfit<"), "{out}");
    assert!(out.contains("<h2>Amazfit Bip Max</h2>"));
    assert!(out.contains("<p>Fitness trackers are having a moment.</p>"));
    assert!(out.contains("<p>Amazfit makes cheap watches.</p>"));
}

#[test]
fn android_authority_teardown_note_stays_out_of_the_readers() {
    let url = "https://www.androidauthority.com/android-advanced-protection-private-dns-3747479/";
    let html = "<article><p>Before the note.</p><div role='note' data-container-type='content'>\
        <div><p>APK teardown</p><p>This reporting is based on work-in-progress code. These features may not ship.</p>\
        <div hidden=''><div>You&#x27;re reading an <em>Android Authority</em> exclusive story you won’t find anywhere else. An \
        <strong>APK teardown</strong> helps predict features that may arrive on a service in the future based on work-in-progress code. \
        However, it is possible that such predicted features may not make it to a public release. \
        <a href='https://andauth.co/AuthorityInsights'>More Authority Insights</a></div></div>\
        <button>Read more</button></div></div><div role='note'>After the note. An APK teardown found new settings.</div></article>";
    let plain = "Before the note.\n\nAndroid Authorityexclusive story you won’t find anywhere else. An\n\
        APK teardownhelps predict features that may arrive on a service in the future based on work-in-progress code. \
        However, it is possible that such predicted features may not make it to a public release. More Authority Insights\n\n\
        After the note. An APK teardown found new settings.";
    for body in [
        blindrss_core::extract::html_to_text_opts(html, true),
        blindrss_core::article_html::clean_article_html(html, url, false),
        blindrss_core::extract::apply_site_cleaners(plain, url),
    ] {
        assert!(body.contains("Before the note."), "{body}");
        assert!(
            body.contains("After the note. An APK teardown found new settings."),
            "{body}"
        );
        for unwanted in [
            "exclusive story",
            "work-in-progress",
            "Authority Insights",
            "Read more",
        ] {
            assert!(!body.contains(unwanted), "{body}");
        }
    }
    assert!(
        blindrss_core::extract::apply_site_cleaners(plain, "https://example.org/")
            .contains("exclusive story")
    );
}

#[test]
fn android_authority_preferred_source_promo_stays_out_of_the_readers() {
    let url = "https://www.androidauthority.com/oneplus-bootloader-unlocking-restriction-coloros-16-3587810/";
    let html = "<article><p>OnePlus is placing additional restrictions on bootloader unlocking. \
                Applicants must request permission to unlock a device, and OnePlus limits how \
                often they can send a request.</p>\
                <div class='e_Hb e_bD' data-container-type='content'><div class='e_Hb e_hc'>\
                <img alt='OnePlus comparison chart' src='/comparison.png'>\
                <p><strong>Don’t want to miss the best from <em>Android Authority</em>?</strong></p>\
                <ul><li>Set us as a <strong><a href='/android-authority-preferred-source-google-search-3586296/'>p</a>\
                <a href='/android-authority-preferred-source-google-search-3586296/'>referred</a>\
                <a href='/android-authority-preferred-source-google-search-3586296/'>&nbsp;source in Google Search</a>\
                </strong> to support us and make sure you never miss our latest exclusive reports, \
                expert analysis, and much more.</li></ul></div></div>\
                <p>The rule applies to users in China with ColorOS 16. OnePlus also says unlocking \
                does not void the warranty if users can restore the original firmware. \
                Google Search is unrelated to these new rules.</p></article>";
    let blindrss_core::ExtractOutcome::Article { text, .. } =
        blindrss_core::extract::extract_article(html, url, Some(html))
    else {
        panic!("expected full text");
    };
    for body in [
        text,
        blindrss_core::extract::html_to_text(html),
        blindrss_core::article_html::clean_article_html(html, url, false),
        blindrss_core::extract::apply_site_cleaners(
            "OnePlus is placing additional restrictions.\n\n\
             Don’t want to miss the best from Android Authority?\n\
             - Set us as a preferred\u{a0}source in Google Search to support us and make sure \
             you never miss our latest exclusive reports, expert analysis, and much more.\n\n\
             Google Search is unrelated.",
            url,
        ),
    ] {
        assert!(!body.contains("want to miss the best"), "{body}");
        assert!(!body.contains("latest exclusive reports"), "{body}");
        assert!(
            body.contains("OnePlus is placing additional restrictions"),
            "{body}"
        );
        assert!(body.contains("Google Search is unrelated"), "{body}");
    }
    let quoted_heading = "<p>Don’t want to miss the best from Android Authority?</p>";
    assert!(blindrss_core::extract::html_to_text(quoted_heading).contains("want to miss the best"));
    assert!(
        blindrss_core::extract::html_to_text_opts(html, true).contains("OnePlus comparison chart")
    );
    assert!(
        blindrss_core::article_html::clean_article_html(html, url, false)
            .contains("comparison.png")
    );
}

/// Windows Latest report (2026-11-30): WordPress `[video]` shortcodes
/// put a bare `<a href=x.mp4>x.mp4</a>` fallback inside `<video>`, and
/// the feed body (which wins the full-text view when it is longer) read
/// it as a URL line mid-article.
#[test]
fn wordpress_video_fallback_link_is_not_read() {
    let mp4 =
        "https://www.windowslatest.com/wp-content/uploads/2026/09/Code-in-the-new-Copilot-app.mp4";
    let html = format!(
        "<p>Microsoft says the new app lets everyone build their own solutions.</p>\
         <div style=\"width: 696px;\" class=\"wp-video\"><!--[if lt IE 9]><script>document.createElement('video');</script><![endif]-->\n\
         <video class=\"wp-video-shortcode\" id=\"video-97917-2\" preload=\"metadata\" controls=\"controls\">\
         <source type=\"video/mp4\" src=\"{mp4}?_=2\" /><a href=\"{mp4}\">{mp4}</a></video></div>\n\
         <p>Being able to read and write individual lines of code, that era is behind us.</p>\
         <audio controls><source src=\"https://example.com/a.mp3\"><a href=\"https://example.com/a.mp3\">https://example.com/a.mp3</a></audio>\
         <p>Closing paragraph.</p>"
    );
    let text = blindrss_core::extract::html_to_text(&html);
    assert!(!text.contains(".mp4"), "{text}");
    assert!(!text.contains(".mp3"), "{text}");
    assert!(text.contains("build their own solutions."), "{text}");
    assert!(text.contains("that era is behind us."), "{text}");
    assert!(text.contains("Closing paragraph."), "{text}");

    // An unclosed <video> must not swallow the rest of the article.
    let broken = blindrss_core::extract::html_to_text(
        "<p>Before.</p><video src=\"x.mp4\"><p>After the video.</p>",
    );
    assert!(broken.contains("After the video."), "{broken}");
}
