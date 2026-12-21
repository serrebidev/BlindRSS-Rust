//! This American Life boilerplate: the podcast feed's episode
//! descriptions carry a "Become a This American Life Partner"
//! subscription pitch near the top and a transcripts/privacy/sponsor
//! footer at the bottom (Brandon's report, 2026-12-20, episode 904).
//! Both blocks live only in the feed payload; the episode pages do
//! not contain them. Fixtures quote the live episode 904 feed
//! description verbatim.

use blindrss_core::extract::{ExtractOutcome, article_body_to_text, extract_article};

const TAL: &str = "https://www.thisamericanlife.org/904/theres-a-word-for-that";

const PARTNER: &str = r##"<p><p>Become a <a href="https://thisamericanlife.supercast.com/?&utm_source=rss&utm_medium=shownotes">This American Life Partner</a> to listen ad-free and receive regular bonus episodes. A subscription also <a href="https://thisamericanlife.supercast.com/gifts/new?utm_campaign=lifepartners-gift&utm_source=rss&utm_medium=shownotes">makes a great holiday gift!</a></p></p>"##;

const TRANSCRIPTS: &str = r##"<p>Transcripts are available at <a href="https://www.thisamericanlife.org/904/transcript">thisamericanlife.org</a> / This American Life <a href='https://www.thisamericanlife.org/page/privacy-policy'>privacy policy</a>.  / Learn more about <a href='https://podcastchoices.com/adchoices'>sponsor message choices</a>.</p>"##;

const SUMMARY: &str = "The chaos, or the magic, that can come from a single word.";
const ACT_ONE: &str = "Guest host Tobin Low talks to producer Valerie Kipnis about the word her mother mistakenly said instead of \u{201c}blowout\u{201d} for years, which led to very awkward consequences. (6 minutes)";
const ACT_TWO: &str = "From a young age, Sabrina Wu was their grandmother\u{2019}s imperfect translator. After their grandmother got in a car accident, Sabrina decided it was time to come out to her. (24 minutes)";

fn feed_description() -> String {
    format!("<p>{SUMMARY}</p>{PARTNER}<p>{ACT_ONE}</p><p>{ACT_TWO}</p>{TRANSCRIPTS}")
}

const JUNK: [&str; 6] = [
    "Become a This American Life Partner",
    "listen ad-free",
    "holiday gift",
    "Transcripts are available",
    "privacy policy",
    "sponsor message choices",
];

#[test]
fn tal_feed_description_drops_boilerplate_and_keeps_body() {
    let text = article_body_to_text(&feed_description(), TAL, false);
    for keep in [SUMMARY, ACT_ONE, ACT_TWO] {
        assert!(text.contains(keep), "body text lost: {keep}");
    }
    for junk in JUNK {
        assert!(!text.contains(junk), "{junk} leaked into the plain reader");
    }
}

#[test]
fn tal_partner_block_without_gift_sentence_still_drops() {
    // Older episodes carry the pitch without the seasonal gift
    // sentence; the stable core must still catch it.
    let feed = format!(
        "<p>{SUMMARY}</p><p>Become a <a href=\"https://thisamericanlife.supercast.com/\">This American Life Partner</a> to listen ad-free and receive regular bonus episodes.</p><p>{ACT_ONE}</p>{TRANSCRIPTS}"
    );
    let text = article_body_to_text(&feed, TAL, false);
    assert!(text.contains(SUMMARY));
    assert!(text.contains(ACT_ONE));
    for junk in JUNK {
        assert!(!text.contains(junk), "{junk} leaked into the plain reader");
    }
}

#[test]
fn tal_extract_article_drops_boilerplate_from_feed() {
    let page = format!(
        r##"<html><head><title>There&rsquo;s a Word for That</title></head><body><article class="node node-episode"><div class="field-name-body"><p>{SUMMARY}</p></div></article></body></html>"##
    );
    let ExtractOutcome::Article { text, .. } =
        extract_article(&page, TAL, Some(&feed_description()))
    else {
        panic!("TAL episode must remain readable");
    };
    assert!(text.contains(ACT_TWO), "feed body must survive: {text}");
    for junk in JUNK {
        assert!(!text.contains(junk), "{junk} leaked into the plain reader");
    }
}

#[test]
fn tal_rich_view_drops_boilerplate() {
    let rich = blindrss_core::article_html::clean_article_html(&feed_description(), TAL, false);
    assert!(rich.contains("Sabrina Wu"), "body lost in Rich View");
    for junk in JUNK {
        assert!(!rich.contains(junk), "{junk} leaked into Rich View");
    }
}

#[test]
fn tal_stored_text_postprocess_drops_boilerplate_lines() {
    let plain = format!(
        "{SUMMARY}\nBecome a This American Life Partner to listen ad-free and receive regular bonus episodes. A subscription also makes a great holiday gift!\n{ACT_ONE}\n{ACT_TWO}\nTranscripts are available at thisamericanlife.org / This American Life privacy policy. / Learn more about sponsor message choices."
    );
    let cleaned = blindrss_core::postprocess::postprocess_extracted_text(&plain, TAL, "");
    for keep in [SUMMARY, ACT_ONE, ACT_TWO] {
        assert!(cleaned.contains(keep), "body text lost: {keep}");
    }
    for junk in JUNK {
        assert!(!cleaned.contains(junk), "{junk} leaked into stored text");
    }
}

#[test]
fn tal_cleanup_is_host_scoped() {
    let feed = feed_description();
    let text = article_body_to_text(&feed, "https://example.org/904/episode", false);
    assert!(text.contains("Become a This American Life Partner"));
    assert!(text.contains("Transcripts are available"));
    let rich =
        blindrss_core::article_html::clean_article_html(&feed, "https://example.org/904", false);
    assert!(rich.contains("Become a"));
    assert!(rich.contains("Transcripts are available"));
}
