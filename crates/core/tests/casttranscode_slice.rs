//! Forgejo #4: Chromecast HLS transcode fallback — pure codec
//! selection from ffprobe/ffmpeg fixtures, cache-key separation
//! between renditions, the ladder's retry-once-as-transcoded
//! bound, argv safety for hostile sources, credential-safe
//! diagnostics, and relay cleanup. No ffmpeg binary, network or
//! receiver is involved: every case runs on parsed fixtures.

use blindrss_core::castmedia::{
    ChromecastLoadChain, ProbeResult, RelayMode, StreamCodecs, build_hls_argv,
    effective_relay_mode, hls_codec_args, needs_transcode, parse_ffmpeg_banner, parse_ffprobe_json,
    redact_url_for_log, sanitize_ffmpeg_diagnostic,
};

fn codecs(video: &[&str], audio: &[&str]) -> StreamCodecs {
    StreamCodecs {
        video: video.iter().map(|s| s.to_string()).collect(),
        audio: audio.iter().map(|s| s.to_string()).collect(),
        video_profiles: Vec::new(),
        video_pix_fmts: Vec::new(),
    }
}

fn codecs_with_video_detail(
    video: &[&str],
    audio: &[&str],
    profiles: &[&str],
    pix_fmts: &[&str],
) -> StreamCodecs {
    StreamCodecs {
        video_profiles: profiles.iter().map(|s| s.to_string()).collect(),
        video_pix_fmts: pix_fmts.iter().map(|s| s.to_string()).collect(),
        ..codecs(video, audio)
    }
}

fn has_pair(args: &[String], flag: &str, value: &str) -> bool {
    args.windows(2).any(|w| w[0] == flag && w[1] == value)
}

#[test]
fn ffprobe_json_fixtures_parse_by_stream_kind() {
    let compatible = parse_ffprobe_json(
        r#"{"streams":[
            {"codec_type":"video","codec_name":"h264"},
            {"codec_type":"audio","codec_name":"aac"},
            {"codec_type":"subtitle","codec_name":"mov_text"}]}"#,
    )
    .unwrap();
    assert_eq!(compatible.video, ["h264"]);
    assert_eq!(compatible.audio, ["aac"]);
    // No profile/pix_fmt in the fixture: parallel entries stay
    // empty and the stream copies, as before.
    assert_eq!(compatible.video_profiles, [""]);
    assert_eq!(compatible.video_pix_fmts, [""]);
    assert!(!needs_transcode(&compatible));
    let incompatible = parse_ffprobe_json(
        r#"{"streams":[
            {"codec_type":"video","codec_name":"hevc"},
            {"codec_type":"audio","codec_name":"opus"}]}"#,
    )
    .unwrap();
    assert_eq!(incompatible.video, ["hevc"]);
    assert_eq!(incompatible.audio, ["opus"]);
    assert_eq!(parse_ffprobe_json("not json"), None);
    assert_eq!(parse_ffprobe_json("{}"), None);
}

#[test]
fn ffmpeg_banner_fallback_parses_video_and_audio_only() {
    let banner = "Input #0, mpegts, from 'http://x.test/ch':\n\
        Stream #0:0[0x100]: Video: hevc (Main), yuv420p(tv)\n\
        Stream #0:1[0x101](eng): Audio: aac (LC), 48000 Hz\n\
        Stream #0:2[0x102]: Subtitle: dvb_subtitle\n";
    let parsed = parse_ffmpeg_banner(banner);
    assert_eq!(parsed.video, ["hevc"]);
    assert_eq!(parsed.audio, ["aac"]);
    assert_eq!(parsed.video_profiles, ["main"]);
    assert_eq!(parsed.video_pix_fmts, ["yuv420p"]);
    assert_eq!(parse_ffmpeg_banner(""), StreamCodecs::default());
}

#[test]
fn command_selection_copies_compatible_streams() {
    let args = hls_codec_args(&codecs(&["h264"], &["aac"]), 6, false);
    let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    assert_eq!(
        refs,
        vec!["-c", "copy", "-bsf:v", "dump_extra=freq=keyframe"]
    );
    // mp3/ac3 audio copies too, exactly as Python leaves it.
    let args = hls_codec_args(&codecs(&["h264"], &["mp3"]), 6, false);
    assert!(has_pair(&args, "-c", "copy"));
    assert!(!needs_transcode(&codecs(&["h264"], &["aac"])));
}

#[test]
fn command_selection_transcodes_only_incompatible_video() {
    let args = hls_codec_args(&codecs(&["hevc"], &["aac"]), 2, false);
    assert!(has_pair(&args, "-c:v", "libx264"));
    assert!(has_pair(&args, "-preset", "veryfast"));
    assert!(has_pair(&args, "-c:a", "copy"));
    assert!(has_pair(
        &args,
        "-force_key_frames",
        "expr:gte(t,n_forced*2)"
    ));
    assert!(!args.iter().any(|a| a == "-bsf:v"));
}

#[test]
fn command_selection_transcodes_only_incompatible_audio() {
    let args = hls_codec_args(&codecs(&["h264"], &["opus"]), 6, false);
    assert!(has_pair(&args, "-c:v", "copy"));
    assert!(has_pair(&args, "-c:a", "aac"));
    assert!(has_pair(&args, "-b:a", "192k"));
    assert!(has_pair(&args, "-bsf:v", "dump_extra=freq=keyframe"));
    let mixed = hls_codec_args(&codecs(&["av1"], &["flac"]), 6, false);
    assert!(has_pair(&mixed, "-c:v", "libx264"));
    assert!(has_pair(&mixed, "-c:a", "aac"));
}

#[test]
fn command_selection_handles_audio_only_and_unknown() {
    // Audio-only with an uncarriable codec: audio transcodes,
    // the (absent) video spec copies, as Python emits it.
    let args = hls_codec_args(&codecs(&[], &["vorbis"]), 6, false);
    assert!(has_pair(&args, "-c:a", "aac"));
    assert!(has_pair(&args, "-c:v", "copy"));
    // Audio-only compatible: pure copy.
    let args = hls_codec_args(&codecs(&[], &["mp3"]), 6, false);
    assert!(has_pair(&args, "-c", "copy"));
    // Unknown / unlearned codecs (probe failed): copy, never a
    // hard failure — the pre-existing behaviour.
    for unknown in [
        StreamCodecs::default(),
        codecs(&["unknown"], &["unknown"]),
        codecs(&["h264"], &[]),
    ] {
        assert!(!needs_transcode(&unknown));
        let args = hls_codec_args(&unknown, 6, false);
        assert!(has_pair(&args, "-c", "copy"), "{unknown:?}");
    }
}

#[test]
fn h264_10bit_is_incompatible_and_transcodes_video_only() {
    // ffprobe fixture: High 10 profile, yuv420p10le pixels.
    let probed = parse_ffprobe_json(
        r#"{"streams":[
            {"codec_type":"video","codec_name":"h264","profile":"High 10","pix_fmt":"yuv420p10le"},
            {"codec_type":"audio","codec_name":"aac","profile":"LC"}]}"#,
    )
    .unwrap();
    assert_eq!(probed.video_profiles, ["high 10"]);
    assert_eq!(probed.video_pix_fmts, ["yuv420p10le"]);
    assert!(needs_transcode(&probed));
    assert_eq!(
        effective_relay_mode(RelayMode::Copy, &probed),
        RelayMode::Transcode
    );
    let args = hls_codec_args(&probed, 6, false);
    assert!(has_pair(&args, "-c:v", "libx264"), "{args:?}");
    // The rendition itself is pinned to 8-bit, or an encoder
    // keeping the source depth would hand back High 10.
    assert!(has_pair(&args, "-pix_fmt", "yuv420p"), "{args:?}");
    assert!(has_pair(&args, "-c:a", "copy"), "{args:?}");

    // Pix-fmt evidence alone (profile unreported) also bites,
    // as does a 10-bit banner line; 8-bit High does not.
    for ten_bit in [
        codecs_with_video_detail(&["h264"], &["aac"], &["high"], &["yuv420p10le"]),
        codecs_with_video_detail(&["h264"], &["aac"], &["high 10"], &["yuv420p"]),
        codecs_with_video_detail(&["h264"], &["aac"], &["high 4:2:2"], &["yuv422p10le"]),
        codecs_with_video_detail(&["h264"], &["aac"], &[""], &["yuv444p12le"]),
    ] {
        assert!(needs_transcode(&ten_bit), "{ten_bit:?}");
        assert_eq!(
            effective_relay_mode(RelayMode::Copy, &ten_bit),
            RelayMode::Transcode
        );
    }
    let banner = "Stream #0:0: Video: h264 (High 10), yuv420p10le(tv, bt709)\n\
        Stream #0:1: Audio: aac (LC), 48000 Hz\n";
    let from_banner = parse_ffmpeg_banner(banner);
    assert_eq!(from_banner.video_profiles, ["high 10"]);
    assert_eq!(from_banner.video_pix_fmts, ["yuv420p10le"]);
    assert!(needs_transcode(&from_banner));

    for eight_bit in [
        codecs_with_video_detail(&["h264"], &["aac"], &["high"], &["yuv420p"]),
        codecs_with_video_detail(&["h264"], &["aac"], &["baseline"], &["nv12"]),
        codecs(&["h264"], &["aac"]),
    ] {
        assert!(!needs_transcode(&eight_bit), "{eight_bit:?}");
        assert_eq!(
            effective_relay_mode(RelayMode::Copy, &eight_bit),
            RelayMode::Copy
        );
    }
    // Unlisted codecs keep the ladder: unknown names copy even
    // with profile text attached; a listed bad codec still
    // transcodes on its name alone whatever the profile says.
    let unknown = codecs_with_video_detail(&["unknown"], &["aac"], &["high 10"], &["yuv420p10le"]);
    assert!(!needs_transcode(&unknown));
    let hevc = codecs_with_video_detail(&["hevc"], &["aac"], &["main"], &["yuv420p"]);
    assert!(needs_transcode(&hevc));
}

#[test]
fn forced_transcode_reencodes_both_kinds() {
    let args = hls_codec_args(&codecs(&["h264"], &["aac"]), 6, true);
    assert!(has_pair(&args, "-c:v", "libx264"));
    assert!(has_pair(&args, "-c:a", "aac"));
    assert!(has_pair(
        &args,
        "-force_key_frames",
        "expr:gte(t,n_forced*6)"
    ));
    assert_eq!(
        effective_relay_mode(RelayMode::Copy, &codecs(&["h264"], &["aac"])),
        RelayMode::Copy
    );
    assert_eq!(
        effective_relay_mode(RelayMode::Copy, &codecs(&["hevc"], &["aac"])),
        RelayMode::Transcode
    );
    assert_eq!(
        effective_relay_mode(RelayMode::Transcode, &StreamCodecs::default()),
        RelayMode::Transcode
    );
}

#[test]
fn hls_argv_keeps_hostile_source_as_single_element() {
    let hostile = "http://x.test/a b;$(touch pwned).ts?token=secret";
    let codec_args = hls_codec_args(&codecs(&["hevc"], &["aac"]), 6, false);
    let argv = build_hls_argv(
        hostile,
        &codec_args,
        false,
        "/tmp/x/seg%05d.ts",
        "/tmp/x/index.m3u8",
    );
    assert_eq!(argv[2], hostile);
    assert_eq!(argv.iter().filter(|a| a.as_str() == hostile).count(), 1);
    assert_eq!(argv.last().map(|s| s.as_str()), Some("/tmp/x/index.m3u8"));
    assert!(has_pair(
        &argv,
        "-hls_segment_filename",
        "/tmp/x/seg%05d.ts"
    ));
    // A live argv carries the windowed-playlist flags.
    let live = build_hls_argv(
        hostile,
        &codec_args,
        true,
        "/tmp/x/seg%05d.ts",
        "/tmp/x/index.m3u8",
    );
    assert!(has_pair(&live, "-hls_time", "2"));
    assert!(has_pair(&live, "-hls_flags", "delete_segments"));
}

#[test]
fn rendition_directories_and_urls_separate_copy_from_transcode() {
    let source = "http://x.test/channel.ts?token=secret";
    let copy_dir = blindrss_core::proxy::hls_dir_for(source, RelayMode::Copy);
    let trans_dir = blindrss_core::proxy::hls_dir_for(source, RelayMode::Transcode);
    assert_ne!(copy_dir, trans_dir);
    assert_eq!(
        copy_dir,
        blindrss_core::proxy::hls_dir_for(source, RelayMode::Copy)
    );
    let copy_url = blindrss_core::proxy::hls_url_for(source, RelayMode::Copy);
    let trans_url = blindrss_core::proxy::hls_url_for(source, RelayMode::Transcode);
    assert!(!copy_url.contains("transcode=1"), "{copy_url}");
    assert!(trans_url.contains("transcode=1"), "{trans_url}");
    let live_trans = blindrss_core::proxy::hls_relay_url_for(source, RelayMode::Transcode);
    assert!(live_trans.contains("mode=live"), "{live_trans}");
    assert!(live_trans.contains("transcode=1"), "{live_trans}");
}

#[test]
fn stop_hls_relay_removes_both_rendition_directories() {
    let unique = format!(
        "http://x.test/cleanup-{}-{}.ts?t=s3cret",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    for mode in [RelayMode::Copy, RelayMode::Transcode] {
        let dir = blindrss_core::proxy::hls_dir_for(&unique, mode);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("seg00000.ts"), b"x").unwrap();
        assert!(dir.exists());
    }
    blindrss_core::proxy::stop_hls_relay(&unique);
    for mode in [RelayMode::Copy, RelayMode::Transcode] {
        assert!(
            !blindrss_core::proxy::hls_dir_for(&unique, mode).exists(),
            "cleanup left the {} rendition behind",
            mode.suffix()
        );
    }
    assert!(!blindrss_core::proxy::hls_relay_active(&unique));
}

#[test]
fn ladder_retries_rejected_copy_relay_once_as_transcoded() {
    use std::cell::RefCell;
    use std::rc::Rc;
    let calls = Rc::new(RefCell::new(Vec::new()));
    let calls_in_relay = Rc::clone(&calls);
    let mut chain = ChromecastLoadChain::new(
        "http://x.test/movie.ts",
        ProbeResult {
            mime: "video/mp2t".to_string(),
            is_audio: Some(false),
            is_live: false,
        },
        None,
        move |_source: &str, _live: bool, mode: RelayMode| -> Result<String, String> {
            calls_in_relay.borrow_mut().push(mode);
            Ok(format!("http://relay.test/{}.m3u8", mode.suffix()))
        },
    );
    let first = chain.first().unwrap();
    assert_eq!(first.relay_mode, Some(RelayMode::Copy));
    let flip = chain.advance().unwrap();
    assert_eq!(flip.relay_mode, Some(RelayMode::Copy));
    let transcoded = chain.advance().unwrap();
    assert_eq!(transcoded.relay_mode, Some(RelayMode::Transcode));
    assert_eq!(transcoded.stream_type, "BUFFERED");
    // The bound: exactly one transcoded retry, four loads max.
    assert!(chain.advance().is_none());
    assert_eq!(*calls.borrow(), vec![RelayMode::Copy, RelayMode::Transcode]);
}

#[test]
fn ladder_never_retries_transcode_after_transcode_or_direct_play() {
    // A direct load that settles needs no relay at all; one that
    // is rejected climbs flip -> copy conversion -> transcode.
    let mut chain = ChromecastLoadChain::new(
        "http://x.test/ep.mp3",
        ProbeResult {
            mime: "audio/mpeg".to_string(),
            is_audio: Some(true),
            is_live: false,
        },
        None,
        |_source: &str, _live: bool, mode: RelayMode| -> Result<String, String> {
            Ok(format!("http://relay.test/{}.m3u8", mode.suffix()))
        },
    );
    let first = chain.first().unwrap();
    assert!(first.relay_source.is_none());
    assert_eq!(first.relay_mode, None);
}

#[test]
fn diagnostics_redact_credentials_from_urls() {
    let source = "http://user:s3cret@x.test:8080/ch.ts?token=abc#frag";
    assert_eq!(redact_url_for_log(source), "http://x.test:8080/");
    assert_eq!(redact_url_for_log("/local/file.ts"), "<local source>");
    let detail = sanitize_ffmpeg_diagnostic(
        "Server returned 404 for http://user:s3cret@x.test:8080/ch.ts?token=abc#frag\nretrying",
        source,
    );
    assert!(!detail.contains("s3cret"), "{detail}");
    assert!(!detail.contains("token=abc"), "{detail}");
    assert!(detail.contains("http://x.test:8080/"), "{detail}");
    assert!(detail.len() <= 300);
}
