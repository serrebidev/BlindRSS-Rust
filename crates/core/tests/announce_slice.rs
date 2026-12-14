//! Announcements model tests (PARITY 7.4): mode resolution must
//! match Python's normalize_modes — defaults are "both" (the
//! refresh family defaults to "none" per Brandon's 2026-11-07
//! opt-in order, and the player events since v0.1.146), unknown
//! events dropped, invalid values fall back per event.

use blindrss_core::announce::{Announcements, EVENTS, Mode};
use serde_json::json;

#[test]
fn defaults_are_both_except_the_refresh_family() {
    // Brandon's order (2026-11-07): spoken refresh alerts are
    // opt-in — start, stop and result default to none; every
    // other event keeps Python's "both" default. Since
    // v0.1.146 the player events (playback status, seek
    // position, volume) join the opt-in set at the owner's
    // request.
    let a = Announcements::from_value(None);
    for ev in EVENTS.iter() {
        let want = match ev.id {
            "start_update" | "stop_update" | "refresh_complete" => Mode::None,
            "playback_state" | "seek_position" | "volume_change" => Mode::None,
            _ => Mode::Both,
        };
        assert_eq!(a.mode(ev.id), want, "{}", ev.id);
    }
    assert_eq!(a.mode("no_such_event"), Mode::Both);
}

#[test]
fn refresh_results_event_exists_and_is_opt_in() {
    assert!(EVENTS.iter().any(|e| e.id == "refresh_complete"));
    let a = Announcements::from_value(None);
    assert_eq!(a.mode("refresh_complete"), Mode::None);
    assert!(!a.announce("refresh_complete", "Refresh complete: 3 new articles"));
    // A stored choice turns it back on (mode resolution only;
    // emission itself depends on the platform speech path).
    let raw = json!({ "refresh_complete": "speech", "start_update": "both" });
    let b = Announcements::from_value(Some(&raw));
    assert_eq!(b.mode("refresh_complete"), Mode::Speech);
    assert_eq!(b.mode("start_update"), Mode::Both);
}

#[test]
fn stored_map_merges_over_defaults() {
    let raw = json!({
        "start_update": "speech",
        "favorite_toggle": "none",
        "bogus_event": "braille",
        "general": "loud",
    });
    let a = Announcements::from_value(Some(&raw));
    assert_eq!(a.mode("start_update"), Mode::Speech);
    assert_eq!(a.mode("favorite_toggle"), Mode::None);
    assert_eq!(a.mode("general"), Mode::Both, "invalid value falls back");
    assert_eq!(a.mode("stop_update"), Mode::None, "missing stays default");
    // Round trip: only known events persist, plus the
    // v0.1.146 player-default migration marker.
    let out = a.to_json();
    let obj = out.as_object().unwrap();
    assert_eq!(obj.len(), EVENTS.len() + 1);
    assert_eq!(obj["player_default_off_v146"], json!("true"));
    assert_eq!(obj["start_update"], json!("speech"));
    assert!(!obj.contains_key("bogus_event"));
}

#[test]
fn none_mode_and_empty_text_never_emit() {
    let raw = json!({ "general": "none" });
    let a = Announcements::from_value(Some(&raw));
    assert!(!a.announce("general", "hello"));
    assert!(!a.announce("general", "   "));
    // On platforms without a speech backend (this test runner),
    // even a "both" announcement reports false rather than
    // panicking; on Windows/macOS it reaches the screen reader.
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    assert!(!a.announce("start_update", "Refresh Feeds"));
}

#[test]
fn player_announcements_are_opt_in_and_old_both_saves_migrate() {
    // Owner request 2026-11-14 gave playback status, seek
    // position and volume their own Settings rows. Since
    // v0.1.146 (owner request: the elapsed/remaining/total
    // summary on every seek, the volume on every volume key
    // and Playing/Paused talked over the audio; the status
    // bar already shows them) they default to none.
    let a = Announcements::from_value(None);
    for id in ["playback_state", "seek_position", "volume_change"] {
        assert!(EVENTS.iter().any(|e| e.id == id), "{id}");
        assert_eq!(a.mode(id), Mode::None, "{id}");
        assert!(!a.announce(id, "anything"), "{id}");
    }
    // A pre-v0.1.146 save (no marker) wrote the old "both"
    // factory default for untouched rows: it migrates to
    // none, so upgrading silences the player confirmations
    // without opening Settings. A deliberate "speech" pick
    // in such a save is not the factory default and stays.
    let raw = json!({
        "playback_state": "both",
        "seek_position": "both",
        "volume_change": "speech",
        "general": "both",
    });
    let b = Announcements::from_value(Some(&raw));
    assert_eq!(b.mode("playback_state"), Mode::None);
    assert_eq!(b.mode("seek_position"), Mode::None);
    assert_eq!(b.mode("volume_change"), Mode::Speech);
    assert_eq!(b.mode("general"), Mode::Both, "non-player both untouched");
    // Once saved by a current build (marker present), a
    // stored "both" is the user's deliberate re-enable in
    // Settings and is honoured. Round-trip through to_json
    // proves the marker is what carries that distinction.
    let mut c = Announcements::from_value(Some(&raw));
    c.set_mode("seek_position", "both");
    let saved = c.to_json();
    let d = Announcements::from_value(Some(&saved));
    assert_eq!(d.mode("seek_position"), Mode::Both);
    assert_eq!(d.mode("volume_change"), Mode::Speech);
    // And turning one back off still silences it.
    let raw = json!({ "player_default_off_v146": "true", "playback_state": "none" });
    let e = Announcements::from_value(Some(&raw));
    assert!(!e.announce("playback_state", "Paused"));
    assert!(!e.announce("seek_position", "Elapsed 0:00"));
}
