use blindrss_core::extract::{ExtractOutcome, extract_article};

const URL: &str = "https://www.npr.org/2026/11/11/nx-s1-6037497/a-kennedy-relative-talks-about-his-familys-lawsuit-against-trumps-250-foot-arch";
const SUMMARY: &str = "NPR's Scott Detrow speaks with Max Kennedy, son of Robert Kennedy Sr., about the Kennedy family's lawsuit to halt the construction of President Trump's 250-foot arch near Arlington National Cemetery.";

#[test]
fn short_npr_text_edition_keeps_only_story_body() {
    let html = include_str!("fixtures/npr_short_text.html");
    let ExtractOutcome::Article { text, .. } = extract_article(html, URL, None) else {
        panic!("NPR's short summary is a complete article body");
    };
    assert_eq!(text, SUMMARY);
}

#[test]
fn short_npr_main_page_excludes_player_and_disclaimer() {
    let html = format!(
        r#"<html><head><title>Kennedy lawsuit</title></head><body>
        <article><h1>Kennedy lawsuit</h1><div class="audio-module">Download Embed
        <textarea>&lt;iframe title="NPR embedded audio player"&gt;</textarea></div>
        <div id="storytext"><p>{SUMMARY}</p><aside>Sponsor Message</aside></div>
        <div class="anti-fraud-message"><p>NPR does not offer or accept money for coverage or interviews.
        Anyone who makes such an offer or request is not an NPR employee and does not represent NPR.</p></div>
        </article></body></html>"#
    );
    let ExtractOutcome::Article { text, .. } = extract_article(&html, URL, None) else {
        panic!("NPR summary must survive without a transcript");
    };
    assert_eq!(text, SUMMARY);
}

#[test]
fn npr_transcript_keeps_all_paragraphs() {
    let html = r#"<html><head><title>Interview</title></head><body>
        <div class="paragraphs-container"><p>SCOTT DETROW, HOST:</p>
        <p>Today we discuss the lawsuit.</p><p>MAX KENNEDY: Here is our response.</p></div>
        <footer>Terms of Use</footer></body></html>"#;
    let ExtractOutcome::Article { text, .. } = extract_article(html, URL, None) else {
        panic!("transcript must remain readable");
    };
    assert_eq!(
        text,
        "SCOTT DETROW, HOST:\n\nToday we discuss the lawsuit.\n\nMAX KENNEDY: Here is our response."
    );
}

#[test]
fn npr_summary_does_not_replace_fuller_feed() {
    let feed =
        "The feed already contains a complete transcript with additional reporting. ".repeat(20);
    let html = include_str!("fixtures/npr_short_text.html");
    let ExtractOutcome::Article { text, .. } = extract_article(html, URL, Some(&feed)) else {
        panic!("fuller feed must survive");
    };
    assert_eq!(text, feed.trim());
}

#[test]
fn empty_npr_body_keeps_normal_feed_fallback() {
    let feed =
        "Complete reporting from the feed remains available when NPR returns an empty shell. "
            .repeat(20);
    let html = "<html><head><title>Story</title></head><body><div class=\"paragraphs-container\"></div></body></html>";
    let ExtractOutcome::Article { text, source, .. } = extract_article(html, URL, Some(&feed))
    else {
        panic!("empty NPR shell must not discard the feed");
    };
    assert_eq!(text, feed.trim());
    assert_eq!(source, "feed");
}

#[test]
fn npr_body_rule_is_host_scoped() {
    let html = include_str!("fixtures/npr_short_text.html");
    let outcome = extract_article(html, "https://example.org/nx-s1-6037497/story", None);
    assert!(!matches!(
        outcome,
        ExtractOutcome::Article { source: "npr", .. }
    ));
}

const SHORT_WAVE: &str = "https://www.npr.org/2026/12/18/nx-s1-6080216/dune-three-planet-aliens";
const ONE_A: &str =
    "https://www.npr.org/2026/12/17/nx-s1-6083898/remembering-those-we-lost-in-2026";
const HERE_NOW: &str = "https://www.npr.org/2026/12/18/nx-s1-6084120/why-utilities-want-to-put-a-battery-in-your-backyard";
const PLANET_MONEY: &str =
    "https://www.npr.org/2026/12/18/nx-s1-6084341/voupre-skincare-predatory-salespeople-warning";
const ADSWIZZ: &str = r#"See <a href="https://pcm.adswizz.com">pcm.adswizz.com</a> for information about our collection and use of personal data for sponsorship and to manage your podcast sponsorship preferences.<br/><br/><a href="/about-npr/179878450/privacy-policy">NPR Privacy Policy</a>"#;

#[test]
fn short_wave_drops_mid_article_promos_and_keeps_credits() {
    // Live shape (nx-s1-6080216): intro, three promo paragraphs, then credits.
    // The NPR+ variant here omits "bonus episodes and".
    let html = r#"<div class="paragraphs-container"><p>Two scientists take us through the many ways science fiction mirrors reality. This episode was an encore from March 2024.</p><p><em>Interested in more science in pop culture? Email us your question at </em><a href="mailto:shortwave@npr.org"><em>shortwave@npr.org</em></a><em>.</em></p><p><em>Support public media with NPR+ and enjoy perks for over 25 podcasts like this one. This show's perks include sponsor-free listening. Learn more at </em><a href="http://plus.npr.org"><em>plus.npr.org</em></a><em>.</em></p><p><em>Listen to Short Wave on </em><a href="https://n.pr/3HOQKeK"><em>Spotify</em></a><em> and </em><a href="https://n.pr/3WA9vqh"><em>Apple Podcasts</em></a><em>.</em></p><p><em>This episode was produced by Rachel Carlson and Luis Gallo. It was edited by Rachel Carlson.</em></p></div>"#;
    let ExtractOutcome::Article { text, .. } = extract_article(html, SHORT_WAVE, None) else {
        panic!("Short Wave story body must survive");
    };
    assert!(text.contains("Two scientists take us through"));
    assert!(text.contains("This episode was produced by Rachel Carlson"));
    for junk in [
        "Interested in more",
        "shortwave@npr.org",
        "Support public media",
        "sponsor-free",
        "Listen to Short Wave",
        "Spotify",
        "Apple Podcasts",
    ] {
        assert!(!text.contains(junk), "{junk} leaked into the plain reader");
    }
    let rich = blindrss_core::article_html::clean_article_html(html, SHORT_WAVE, false);
    assert!(rich.contains("This episode was produced by Rachel Carlson"));
    for junk in [
        "shortwave@npr.org",
        "Support public media",
        "Listen to Short Wave",
    ] {
        assert!(!rich.contains(junk), "{junk} leaked into Rich View");
    }
    // Feed/JSON-LD shape: the same lines separated by <br> in one block.
    let feed = r#"Dune reporting starts here.<br><br><em>Interested in more science in pop culture? Email us your question at </em><a href="mailto:shortwave@npr.org"><em>shortwave@npr.org</em></a><em>.</em><br><br><em>Support public media with NPR+ and enjoy perks for over 25 podcasts like this one. This show's perks include sponsor-free listening. Learn more at </em><a href="http://plus.npr.org"><em>plus.npr.org</em></a><em>.</em>"#;
    assert_eq!(
        blindrss_core::extract::article_body_to_text(feed, SHORT_WAVE, false),
        "Dune reporting starts here."
    );
    let unrelated =
        blindrss_core::article_html::clean_article_html(html, "https://example.org/story", false);
    assert!(unrelated.contains("Listen to Short Wave"));
}

#[test]
fn hidden_brain_skip_link_lines_are_dropped() {
    // hiddenbrain.org carries WordPress skip links; a whole-page
    // flattening leaves them as standalone lines in the article text.
    let url = "https://hiddenbrain.org/";
    let text = "Skip to content\nSkip to footer\nThe story of modern American life is a story of stuff.\nOur houses are bigger than ever.\nHe taped a Skip to content sign to the door.";
    let cleaned = blindrss_core::postprocess::postprocess_extracted_text(text, url, "");
    assert!(cleaned.contains("The story of modern American life"));
    assert!(cleaned.contains("He taped a Skip to content sign to the door."));
    assert!(!cleaned.lines().any(|l| l.trim() == "Skip to content"));
    assert!(!cleaned.lines().any(|l| l.trim() == "Skip to footer"));
}

#[test]
fn indicator_drops_connect_block_and_subscribe_promo() {
    // Live shape (nx-s1-6083959): one <p>, <br>-separated lines. The
    // "Your Next Listen" lines are not in scope and must stay.
    let url = "https://www.npr.org/2026/12/18/nx-s1-6083959/holiday-spending-dunesday-and-trump-media-goes-nuclear";
    let html = r#"<div class="paragraphs-container"><p>On Indicators of the week we recap our favorite numbers from the news!<br><br>Fact checking by Leyla Doss<br><br><strong>Your Next Listen</strong><br>-<a href="http://lnk.to/2maD23">Trump's new Truth Social plan: pay $100K</a><br><br><strong>Connect with The Indicator from Planet Money</strong> <br>-<a href="https://npr.org/indicatornewsletter">The Indicator newsletter</a> - a weekly roundup of news, ideas and staff picks <br>-<a href="https://www.instagram.com/planetmoney/">Instagram</a>, <a href="https://www.tiktok.com/@planetmoney">TikTok</a> and <a href="https://www.youtube.com/playlist">YouTube</a> <br>-Find the <a href="https://lnk.to/i3AukBdDWE">Planet Money book</a> <br>-Find the <a href="https://shopnpr.org/products/game">Planet Money game, Sell Me A Sasquatch</a>, and other merch at the <a href="https://shopnpr.org/search">NPR Shop</a>!<br><br>Support public media by <a href="https://plus.npr.org/planetmoney">subscribing to NPR+</a> and enjoy perks for over 25 podcasts like this one. This show's perks include sponsor-free listening. Learn more at <a href="http://plus.npr.org">plus.npr.org</a>. <br></p></div>"#;
    let ExtractOutcome::Article { text, .. } = extract_article(html, url, None) else {
        panic!("Indicator story body must survive");
    };
    assert!(text.contains("On Indicators of the week"));
    assert!(text.contains("Fact checking by Leyla Doss"));
    assert!(text.contains("Your Next Listen"));
    for junk in [
        "Connect with The Indicator",
        "Indicator newsletter",
        "Instagram, TikTok and YouTube",
        "Planet Money book",
        "Sell Me A Sasquatch",
        "Support public media",
        "sponsor-free",
    ] {
        assert!(!text.contains(junk), "{junk} leaked into the plain reader");
    }
    let rich = blindrss_core::article_html::clean_article_html(html, url, false);
    assert!(rich.contains("Fact checking by Leyla Doss"));
    for junk in [
        "Connect with The Indicator",
        "Sell Me A Sasquatch",
        "Support public media",
    ] {
        assert!(!rich.contains(junk), "{junk} leaked into Rich View");
    }
    // Em-dash bullet variant, as pasted from the feed.
    let feed = "Indicators reporting.<br>–The Indicator newsletter — a weekly roundup of news, ideas and staff picks<br>–Instagram, TikTok and YouTube";
    assert_eq!(
        blindrss_core::extract::article_body_to_text(feed, url, false),
        "Indicators reporting."
    );
}

#[test]
fn one_a_drops_caption_controls_and_repeated_promo() {
    let promo = r#"<em>Find more of our programs </em><a href="https://the1a.org/shows"><em>online</em></a><em>. Listen to 1A sponsor-free by signing up for 1A+ at</em><a href="https://plus.npr.org/1a"><em> </em></a><a href="https://plus.npr.org/the1a"><em>plus.npr.org/the1a</em></a><em>.</em>"#;
    let html = format!(
        r#"<div id="storytext"><p>The opening.</p><div class="image"><img alt="Bob Mackie" src="/photo.jpg"><div class="credit-caption"><div class="caption-wrap"><div class="caption"><p>Photo caption <b class="credit">Kevin Winter/Getty Images</b><b class="hide-caption"><b>hide caption</b></b></p></div><button class="toggle-caption"><b>toggle caption</b><abbr>i</abbr></button></div><span class="credit">Kevin Winter/Getty Images</span></div></div><p>The story continues.<br><br>{promo}<br><br>The reporting ends here.<br><br>{promo}</p></div>"#
    );
    let ExtractOutcome::Article { text, .. } =
        blindrss_core::extract::extract_article_opts(&html, ONE_A, None, true)
    else {
        panic!("1A story body must survive");
    };
    assert_eq!(
        text,
        "The opening.\n\n[Image: Bob Mackie]\n\nThe story continues.\n\nThe reporting ends here."
    );
}

#[test]
fn here_and_now_ignores_sponsorship_in_feed_length() {
    let article_text =
        "Cities and utilities are linking home batteries to ease strain on the grid.";
    let html = format!(r#"<div class="paragraphs-container"><p>{article_text}</p></div>"#);
    let feed = format!("A shorter overview.<br/><br/>{ADSWIZZ}");
    let ExtractOutcome::Article { text, source, .. } =
        extract_article(&html, HERE_NOW, Some(&feed))
    else {
        panic!("Here and Now story body must survive");
    };
    assert_eq!(source, "npr");
    assert_eq!(text, article_text);
    assert_eq!(
        blindrss_core::extract::article_body_to_text(&feed, HERE_NOW, false),
        "A shorter overview."
    );
    let rich = blindrss_core::article_html::clean_article_html(&feed, HERE_NOW, false);
    assert!(rich.contains("A shorter overview."));
    assert!(!rich.contains("adswizz"));
    assert!(!rich.contains("Privacy Policy"));
}

#[test]
fn planet_money_keeps_reporting_book_link_and_production_credits() {
    let promo = r#"<em>Support public media with NPR+ and enjoy perks for over 25 podcasts like this one. This show’s perks include bonus episodes and sponsor-free listening. Learn more at</em><a href="https://plus.npr.org/"><em> plus.npr.org</em></a><em>.</em>"#;
    let common = r#"<p>Our reporting starts here.</p><p>Read:<br><a href="https://example.org/book">Our book</a>"#;
    let end =
        "<p>This episode was produced by James Sneed. Instagram appears in the reporting.</p>";
    let feed = format!(
        r#"{common}</p><ul><li>Our weekly longform <a href="/newsletter">Planet Money newsletter</a></li><li>Our weekly <a href="/indicator">Indicator round-up newsletter</a></li></ul><em>Follow:</em><br/><ul><li><a href="/instagram">Instagram</a></li><li>TikTok</li><li>YouTube</li><li>Facebook</li></ul><em>Merch:</em><br/><ul><li>NPR Shop</li></ul>{promo}{end}"#
    );
    let page = format!(
        r#"<div class="paragraphs-container">{common}<br><em>- Our weekly longform </em><a href="/newsletter">Planet Money newsletter</a><br><em>- Our weekly </em><a href="/indicator">Indicator round-up newsletter</a></p><p><strong>Follow:</strong><br>- Instagram<br>- TikTok<br>- YouTube<br>- Facebook</p><p><strong>Merch:</strong><br>- NPR Shop</p><p>{promo}</p>{end}</div>"#
    );
    let ExtractOutcome::Article { text, .. } = extract_article(&page, PLANET_MONEY, None) else {
        panic!("Planet Money story body must survive");
    };
    assert!(text.contains("Our reporting starts here."));
    assert!(text.contains("Our book"));
    assert!(text.contains("This episode was produced by James Sneed."));
    for junk in ["newsletter", "Follow:", "Merch:", "TikTok", "sponsor-free"] {
        assert!(!text.contains(junk), "{junk} leaked into the plain reader");
    }
    let rich = blindrss_core::article_html::clean_article_html(&feed, PLANET_MONEY, false);
    assert!(rich.contains("https://example.org/book"));
    assert!(rich.contains("This episode was produced by James Sneed."));
    for junk in ["newsletter", "Follow:", "Merch:", "TikTok", "sponsor-free"] {
        assert!(!rich.contains(junk), "{junk} leaked into Rich View");
    }
    let unrelated =
        blindrss_core::article_html::clean_article_html(&feed, "https://example.org/story", false);
    assert!(unrelated.contains("Planet Money newsletter"));
}
