//! Caster media preparation (Audit 8 Task 28, C01): the port of
//! `caster_engine.probe_media`, `_native_hls_url`, `guess_mime` /
//! `roku_mime`, the `_play_chromecast` load ladder from
//! `core/casting.py`, and the live-stall watchdog policy.
//!
//! A cast starts by PROBING the stream: what a URL claims to be and
//! what it is differ too often, so the caller-supplied MIME is never
//! trusted — magic bytes win over headers, MPEG-TS is relayed
//! through HLS, live loads are marked LIVE, and a load the receiver
//! rejects is retried the way Caster retries it (native HLS first,
//! then the relay, then the flipped stream type, then a conversion
//! relay), with a hard bound. This module is the decision layer;
//! the wire work lives in `castsession` / `castupnp` / `proxy`.

/// The User-Agent Caster's engine sends when it probes or talks to
/// receivers (`caster_engine` / `caster_devices` use it verbatim).
use std::sync::OnceLock;

pub const CASTER_UA: &str = "caster/1.0";

/// Bytes read to classify a stream (`caster_engine.PROBE_BYTES`).
pub const PROBE_BYTES: usize = 2048;
/// Probe attempt budget (`caster_engine.PROBE_TOTAL_TIMEOUT`).
pub const PROBE_TOTAL_TIMEOUT: f64 = 8.0;
/// Longest one native-HLS segment may run before the sibling
/// playlist stops counting as the low-latency original
/// (`caster_engine.NATIVE_HLS_SEGMENT_LIMIT`).
pub const NATIVE_HLS_SEGMENT_LIMIT: f64 = 8.0;

/// Live watchdog cadence and bounds (`core/casting.py`).
pub const WATCHDOG_SECONDS: f64 = 5.0;
pub const CAST_STALL_TIMEOUT: f64 = 20.0;
pub const CAST_RECOVERY_INTERVAL: f64 = 30.0;
/// Load settle budget (`core/casting.py` LOAD_TIMEOUT).
pub const LOAD_TIMEOUT: f64 = 12.0;

pub const HLS_MIME: &str = "application/vnd.apple.mpegurl";
pub const TS_MIME: &str = "video/mp2t";

/// What the probe learned about a stream. `is_audio` is tri-state:
/// `None` means the evidence did not decide (Caster keeps the same
/// distinction — several decisions hinge on "unknown", not "video").
#[derive(Debug, Clone, PartialEq)]
pub struct ProbeResult {
    pub mime: String,
    pub is_audio: Option<bool>,
    pub is_live: bool,
}

impl ProbeResult {
    pub fn is_ts(&self) -> bool {
        self.mime == TS_MIME
    }
}

/// MPEG-TS sync bytes repeating at the packet stride. An aligned
/// buffer is proved at byte 0 with a single stride; a capture that
/// started mid-packet is searched at every offset and needs FOUR
/// consecutive strides (two hits coincide on random bytes about
/// once in 340, four effectively never). Port of
/// `caster_engine._looks_like_mpegts`.
pub fn looks_like_mpegts(head: &[u8]) -> bool {
    fn strides_at(head: &[u8], start: usize, stride: usize, hits: usize) -> bool {
        (0..hits).all(|k| head.get(start + k * stride) == Some(&0x47))
    }
    // Aligned: sync at byte 0 AND one full stride later.
    for stride in [188usize, 192] {
        if head.len() > stride && head[0] == 0x47 && head[stride] == 0x47 {
            return true;
        }
    }
    let limit = head.len().min(188);
    for start in 1..limit {
        if head[start] != 0x47 {
            continue;
        }
        for stride in [188usize, 192] {
            if head.len() > start + 3 * stride && strides_at(head, start, stride, 4) {
                return true;
            }
        }
    }
    false
}

/// The extension/mimetype subset of Python's `mimetypes` table the
/// probe paths consult. Unknown extensions guess nothing.
fn extension_mime(path: &str) -> Option<&'static str> {
    let lower = path.to_ascii_lowercase();
    let ext = lower.rsplit('.').next()?;
    if ext.len() == lower.len() {
        return None; // no dot at all
    }
    Some(match ext {
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "wav" => "audio/x-wav",
        "flac" => "audio/flac",
        "ogg" | "oga" => "audio/ogg",
        "opus" => "audio/opus",
        "wma" => "audio/x-ms-wma",
        "mp4" | "m4v" => "video/mp4",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "mov" => "video/quicktime",
        "mpg" | "mpeg" => "video/mpeg",
        "ts" => "video/mp2t",
        "m3u8" | "m3u" => "application/vnd.apple.mpegurl",
        _ => return None,
    })
}

fn url_path(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(u) => u.path().to_string(),
        Err(_) => url.split(['?', '#']).next().unwrap_or(url).to_string(),
    }
}

/// Port of `caster_engine.guess_mime`: the mimetype of the path,
/// audio/aac when the URL mentions aac, else the audio/mpeg guess.
pub fn guess_mime(url: &str) -> String {
    if let Some(mime) = extension_mime(&url_path(url)) {
        return mime.to_string();
    }
    if url.to_ascii_lowercase().contains("aac") {
        return "audio/aac".to_string();
    }
    "audio/mpeg".to_string()
}

/// Port of `caster_engine.roku_mime`: playlists are HLS, audio
/// files keep their type (wav normalized), everything else is
/// treated as MP4 video.
pub fn roku_mime(url: &str) -> String {
    let path = url_path(url).to_ascii_lowercase();
    if path.ends_with(".m3u8") || path.ends_with(".m3u") {
        return HLS_MIME.to_string();
    }
    if let Some(mime) = extension_mime(&path)
        && mime.starts_with("audio/")
    {
        return if mime == "audio/x-wav" {
            "audio/wav".to_string()
        } else {
            mime.to_string()
        };
    }
    "video/mp4".to_string()
}

const CT_AUDIO: &[&str] = &[
    "audio/mpeg",
    "audio/mp4",
    "audio/aac",
    "audio/ogg",
    "audio/wav",
    "audio/x-wav",
    "audio/flac",
    "audio/opus",
    "audio/x-ms-wma",
    "application/ogg",
];
const CT_VIDEO: &[&str] = &[
    "video/mp4",
    "video/mp2t",
    "video/webm",
    "video/x-matroska",
    "video/quicktime",
    "video/mpeg",
    "video/x-msvideo",
    "application/vnd.apple.mpegurl",
    "application/x-mpegurl",
];

fn is_playlist_ct(content_type: &str) -> bool {
    content_type == "application/vnd.apple.mpegurl" || content_type == "application/x-mpegurl"
}

/// Classify a probed head + Content-Type the way
/// `caster_engine.probe_media` does once it has bytes. Magic bytes
/// win over headers because IPTV servers lie about Content-Type.
pub fn classify_head(head: &[u8], content_type: Option<&str>, url: &str) -> (String, Option<bool>) {
    let ts = looks_like_mpegts(head);
    let magic_audio: Option<&str> = if head.starts_with(b"ID3")
        || head.starts_with(&[0xff, 0xfb])
        || head.starts_with(&[0xff, 0xf3])
    {
        Some("audio/mpeg")
    } else if head.starts_with(b"OggS") {
        Some("audio/ogg")
    } else if head.starts_with(b"fLaC") {
        Some("audio/flac")
    } else if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"WAVE" {
        Some("audio/wav")
    } else {
        None
    };
    if ts && magic_audio.is_none() {
        return (TS_MIME.to_string(), Some(false));
    }
    if let Some(mime) = magic_audio {
        return (mime.to_string(), Some(true));
    }
    if head.len() >= 8 && &head[4..8] == b"ftyp" {
        return ("video/mp4".to_string(), Some(false));
    }
    let ct = content_type.unwrap_or("");
    if CT_AUDIO.contains(&ct) {
        return (ct.to_string(), Some(true));
    }
    if CT_VIDEO.contains(&ct) {
        return (ct.to_string(), Some(false));
    }
    if ts {
        return (TS_MIME.to_string(), Some(false));
    }
    let guess = guess_mime(url);
    let is_audio = if guess.starts_with("audio/") {
        Some(true)
    } else {
        None
    };
    (guess, is_audio)
}

/// One probe response as the transport saw it.
pub struct ProbeResponse {
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

/// Probe a stream, deciding MIME / audio / live from its first
/// bytes. The transport and the backoff sleep are injected so the
/// retry policy is testable without a network; `probe_media` is
/// the production entry point.
pub fn probe_media_with(
    url: &str,
    fetch: &dyn Fn(&str) -> Result<ProbeResponse, String>,
    sleep: &dyn Fn(std::time::Duration),
) -> ProbeResult {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        // Local path (or file://): extension and magic bytes only;
        // a file is never live.
        let path = match url::Url::parse(url) {
            Ok(u) if u.scheme() == "file" => u
                .to_file_path()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            _ => url.to_string(),
        };
        let head = std::fs::File::open(&path)
            .and_then(|mut f| {
                use std::io::Read;
                let mut buf = vec![0u8; PROBE_BYTES];
                let n = f.read(&mut buf)?;
                buf.truncate(n);
                Ok(buf)
            })
            .unwrap_or_default();
        let (mime, is_audio) = classify_head(&head, None, url);
        return ProbeResult {
            mime,
            is_audio,
            is_live: false,
        };
    }
    let mut best: Vec<u8> = Vec::new();
    let mut content_type: Option<String> = None;
    for attempt in 0..5 {
        if let Ok(resp) = fetch(url) {
            if resp.body.len() > best.len() {
                best = resp.body;
                content_type = resp.content_type;
            }
            // A playlist Content-Type decides the probe at once.
            if let Some(ct) = content_type.as_deref()
                && is_playlist_ct(ct)
            {
                return ProbeResult {
                    mime: ct.to_string(),
                    is_audio: Some(false),
                    is_live: true,
                };
            }
        }
        if best.len() > 3 * 188 {
            break; // enough bytes to prove TS; more cannot change it
        }
        if attempt < 4 {
            let backoff = 0.3 * 2f64.powi(attempt);
            sleep(std::time::Duration::from_secs_f64(backoff));
        }
    }
    if best.is_empty() && content_type.is_none() {
        // Every attempt failed: calling a stream VOD on no evidence
        // is the expensive mistake (a live channel cut off), so an
        // unanswered probe is treated as live.
        return ProbeResult {
            mime: guess_mime(url),
            is_audio: None,
            is_live: true,
        };
    }
    let (mime, is_audio) = classify_head(&best, content_type.as_deref(), url);
    let is_live = mime == TS_MIME;
    ProbeResult {
        mime,
        is_audio,
        is_live,
    }
}

/// Production probe: HTTP Range requests for the first
/// [`PROBE_BYTES`] with Caster's UA, per-attempt timeout shrinking
/// against the total budget.
pub fn probe_media(url: &str) -> ProbeResult {
    let started = std::time::Instant::now();
    let fetch = |u: &str| -> Result<ProbeResponse, String> {
        let remaining = PROBE_TOTAL_TIMEOUT - started.elapsed().as_secs_f64();
        let timeout = remaining.clamp(0.5, 3.0);
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(std::time::Duration::from_secs_f64(timeout)))
            .build()
            .into();
        let mut resp = agent
            .get(u)
            .header("User-Agent", CASTER_UA)
            .header("Range", format!("bytes=0-{}", PROBE_BYTES - 1))
            .call()
            .map_err(|e| e.to_string())?;
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(|v| v.split(';').next().unwrap_or(v).trim().to_ascii_lowercase());
        let body = resp
            .body_mut()
            .with_config()
            .limit(PROBE_BYTES as u64)
            .read_to_vec()
            .unwrap_or_default();
        Ok(ProbeResponse { content_type, body })
    };
    probe_media_with(url, &fetch, &|d| std::thread::sleep(d))
}

/// Whether a segment URL path has Caster's native-HLS shape:
/// `/(live/)?<seg>/<seg>/<digits>.ts` (`caster_engine` matches the
/// same shape with a regex over the path).
fn native_hls_candidate(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return None;
    }
    let path = parsed.path();
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.len() < 3 {
        return None;
    }
    let last = segments[segments.len() - 1];
    let digits = last.strip_suffix(".ts")?;
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let mut candidate = parsed.clone();
    candidate.set_path(&format!("{}.m3u8", &path[..path.len() - 3]));
    Some(candidate.to_string())
}

/// Validate a fetched sibling playlist the way
/// `caster_engine._native_hls_url` does: a live playlist (no
/// ENDLIST) whose longest listed segment runs at most
/// [`NATIVE_HLS_SEGMENT_LIMIT`] seconds.
pub fn native_playlist_is_live(text: &str) -> bool {
    let mut lines = text.lines();
    match lines.next() {
        Some(first) if first.trim() == "#EXTM3U" => {}
        _ => return false,
    }
    let mut has_target = false;
    let mut has_segment_line = false;
    let mut longest = 0.0f64;
    let mut has_inf = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("#EXT-X-TARGETDURATION") {
            has_target = true;
        } else if line.starts_with("#EXT-X-ENDLIST") {
            return false; // a finished playlist is VOD, not the live original
        } else if let Some(rest) = line.strip_prefix("#EXTINF:") {
            has_inf = true;
            if let Some(dur) = rest
                .split(',')
                .next()
                .and_then(|d| d.trim().parse::<f64>().ok())
            {
                longest = longest.max(dur);
            }
        } else if !line.is_empty() && !line.starts_with('#') {
            has_segment_line = true;
        }
    }
    has_target && has_inf && has_segment_line && longest <= NATIVE_HLS_SEGMENT_LIMIT
}

/// Port of `caster_engine._native_hls_url`: some bundled IPTV
/// playlists serve one long TS segment per program chunk, and the
/// sibling playlist is the less-buffered original when it is
/// genuinely live with short segments. The text fetch is injected
/// for tests.
pub fn native_hls_url_with(
    url: &str,
    fetch_text: &dyn Fn(&str) -> Result<String, String>,
) -> Option<String> {
    let candidate = native_hls_candidate(url)?;
    let text = fetch_text(&candidate).ok()?;
    if native_playlist_is_live(&text) {
        Some(candidate)
    } else {
        None
    }
}

/// Production native-HLS check (5 s budget, 64 KiB cap, like
/// Caster).
pub fn native_hls_url(url: &str) -> Option<String> {
    native_hls_url_with(url, &|u| {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(std::time::Duration::from_secs(5)))
            .build()
            .into();
        let mut resp = agent
            .get(u)
            .header("User-Agent", CASTER_UA)
            .call()
            .map_err(|e| e.to_string())?;
        resp.body_mut()
            .with_config()
            .limit(64 * 1024)
            .read_to_string()
            .map_err(|e| e.to_string())
    })
}

/// Which rendition of a relayed source to produce: a stream
/// copy (remux only) or an H.264/AAC transcode. The proxy keys
/// relay processes and segment directories by this mode, so the
/// two renditions of one source never collide.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayMode {
    Copy,
    Transcode,
}

impl RelayMode {
    /// Short label for cache keys and diagnostics (never a URL).
    pub fn suffix(self) -> &'static str {
        match self {
            RelayMode::Copy => "copy",
            RelayMode::Transcode => "transcode",
        }
    }

    pub fn other(self) -> Self {
        match self {
            RelayMode::Copy => RelayMode::Transcode,
            RelayMode::Transcode => RelayMode::Copy,
        }
    }
}

/// Video codecs Cast receivers reject in a TS/HLS rendition
/// (`caster_engine`'s `bad_video` set, verbatim).
pub const BAD_VIDEO_CODECS: &[&str] = &[
    "hevc",
    "h265",
    "av1",
    "mpeg2video",
    "mpeg4",
    "vp9",
    "vp8",
    "theora",
    "wmv1",
    "wmv2",
    "wmv3",
    "vc1",
    "msmpeg4v2",
    "msmpeg4v3",
    "mjpeg",
];

/// Audio codecs receivers will not decode from (or that
/// MPEG-TS cannot carry) (`caster_engine`'s `bad_audio` set,
/// verbatim).
pub const BAD_AUDIO_CODECS: &[&str] = &[
    "opus",
    "vorbis",
    "flac",
    "alac",
    "wmav1",
    "wmav2",
    "wmapro",
    "pcm_s16le",
    "pcm_s24le",
    "dts",
    "truehd",
];

/// Codec names learned about one source, split by stream kind.
/// An empty entry means "not learned" (no ffprobe/ffprobe output
/// or a failed probe) and selects the stream-copy fallback —
/// exactly the pre-transcode behaviour, never a hard failure.
///
/// `video_profiles` / `video_pix_fmts` run parallel to `video`
/// (one entry per video stream, empty string when the probe
/// did not report one): codec name alone cannot tell a plain
/// H.264 stream from a 10-bit one, and cast receivers that
/// happily decode High profile reject High 10 / `yuv420p10le`
/// in a TS/HLS rendition. Old probes without profile/pix_fmt
/// evidence leave both empty and keep the copy behaviour.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamCodecs {
    pub video: Vec<String>,
    pub audio: Vec<String>,
    pub video_profiles: Vec<String>,
    pub video_pix_fmts: Vec<String>,
}

/// Parse ffprobe's JSON stream listing (`-show_entries
/// stream=codec_type,codec_name,profile,pix_fmt -of json`).
/// Returns `None` on unparseable input. Listings without
/// profile/pix_fmt fields parse with empty parallel entries
/// (the pre-10-bit-detection behaviour).
pub fn parse_ffprobe_json(text: &str) -> Option<StreamCodecs> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let mut codecs = StreamCodecs::default();
    for stream in value.get("streams")?.as_array()? {
        let Some(name) = stream
            .get("codec_name")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        match stream.get("codec_type").and_then(|v| v.as_str()) {
            Some("video") => {
                codecs.video.push(name);
                let norm = |key: &str| {
                    stream
                        .get(key)
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_ascii_lowercase())
                        .unwrap_or_default()
                };
                codecs.video_profiles.push(norm("profile"));
                codecs.video_pix_fmts.push(norm("pix_fmt"));
            }
            Some("audio") => codecs.audio.push(name),
            _ => {}
        }
    }
    Some(codecs)
}

/// Parse codec names from ffmpeg's `-i` banner (Python
/// `_probe_codecs`'s fallback shape: `Stream #0:1[...]: Video: hevc`).
/// Only video and audio streams are collected. Video lines also
/// lend their profile (`h264 (High 10)`) and pixel format
/// (`yuv420p10le(tv, ...)`) to the parallel profile/pix_fmt
/// vectors, when the banner carries them.
pub fn parse_ffmpeg_banner(text: &str) -> StreamCodecs {
    let mut codecs = StreamCodecs::default();
    for line in text.lines() {
        if !line.contains("Stream #") {
            continue;
        }
        for (kind, marker) in [("video", ": Video: "), ("audio", ": Audio: ")] {
            if let Some((_, rest)) = line.split_once(marker) {
                let trimmed = rest.trim_start();
                let name_end = trimmed
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .unwrap_or(trimmed.len());
                let name = trimmed[..name_end].to_ascii_lowercase();
                if !name.is_empty() {
                    if kind == "video" {
                        codecs.video.push(name);
                        let mut after = trimmed[name_end..].trim_start();
                        let mut profile = String::new();
                        if let Some(stripped) = after.strip_prefix('(')
                            && let Some((inner, tail)) = stripped.split_once(')')
                        {
                            profile = inner.trim().to_ascii_lowercase();
                            after = tail.trim_start();
                        }
                        codecs.video_profiles.push(profile);
                        let after = after.trim_start_matches([',', ' ']);
                        let pix_fmt: String = after
                            .chars()
                            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                            .collect::<String>()
                            .to_ascii_lowercase();
                        codecs.video_pix_fmts.push(pix_fmt);
                    } else {
                        codecs.audio.push(name);
                    }
                }
                break;
            }
        }
    }
    codecs
}

/// Whether one learned video stream is a 10-bit (or otherwise
/// receiver-hostile pixel format) H.264 stream: receivers take
/// 8-bit High profile but reject High 10 / 422 / 444 and
/// `*10le` pixel formats in TS renditions. Only H.264 gets
/// this test — other codecs already ride the `BAD_VIDEO_CODECS`
/// ladder, and an unlisted codec keeps the copy behaviour.
fn video_stream_needs_transcode(codec: &str, profile: &str, pix_fmt: &str) -> bool {
    if BAD_VIDEO_CODECS.contains(&codec) {
        return true;
    }
    if codec != "h264" && codec != "avc" && codec != "h.264" {
        return false;
    }
    let profile = profile.trim().to_ascii_lowercase();
    let pix_fmt = pix_fmt.trim().to_ascii_lowercase();
    // 10-bit (the reported case) plus the other H.264 profiles
    // Tier-2 decoders in cast devices do not accept.
    profile.contains("10")
        || profile.contains("4:2:2")
        || profile.contains("4:4:4")
        || profile.contains("422")
        || profile.contains("444")
        || pix_fmt.contains("10le")
        || pix_fmt.contains("10be")
        || pix_fmt.ends_with("10")
        || pix_fmt.contains("p10")
        || pix_fmt.contains("12le")
        || pix_fmt.contains("12be")
}

fn video_needs_transcode(codecs: &StreamCodecs) -> bool {
    codecs.video.iter().enumerate().any(|(i, codec)| {
        let profile = codecs
            .video_profiles
            .get(i)
            .map(String::as_str)
            .unwrap_or("");
        let pix_fmt = codecs
            .video_pix_fmts
            .get(i)
            .map(String::as_str)
            .unwrap_or("");
        video_stream_needs_transcode(codec, profile, pix_fmt)
    })
}

fn audio_needs_transcode(codecs: &StreamCodecs) -> bool {
    codecs
        .audio
        .iter()
        .any(|c| BAD_AUDIO_CODECS.contains(&c.as_str()))
}

/// Whether any learned stream is one a receiver cannot take:
/// a listed bad codec, or an H.264 stream whose probed
/// profile/pixel format proves a 10-bit (High 10 /
/// `yuv420p10le`-shaped) rendition. Unlisted codecs and
/// streams with no profile evidence keep the copy behaviour.
pub fn needs_transcode(codecs: &StreamCodecs) -> bool {
    video_needs_transcode(codecs) || audio_needs_transcode(codecs)
}

/// The rendition a request selects given what the probe learned:
/// an explicit transcode request always transcodes; a copy
/// request transcodes only the streams the probe proved
/// incompatible, and copies everything else (unknown codecs
/// included).
pub fn effective_relay_mode(requested: RelayMode, codecs: &StreamCodecs) -> RelayMode {
    if requested == RelayMode::Transcode || needs_transcode(codecs) {
        RelayMode::Transcode
    } else {
        RelayMode::Copy
    }
}

/// The ffmpeg codec arguments for one HLS rendition, as a pure
/// selection mirroring `caster_engine._ffmpeg_cmd`: compatible
/// streams copy bit-exact and only incompatible ones re-encode
/// (video to H.264, audio to AAC 192k); a transcoded video gets
/// a keyframe forced at every segment boundary so the HLS
/// muxer can cut there. `force_transcode` re-encodes both kinds
/// regardless (the ladder's last retry). Python picks a hardware
/// encoder by timing; the port uses libx264 at `veryfast` — the
/// preset is the bound that keeps a live relay real-time on a
/// loaded CPU, and libx264 is in every managed ffmpeg build.
pub fn hls_codec_args(
    codecs: &StreamCodecs,
    hls_time_secs: u32,
    force_transcode: bool,
) -> Vec<String> {
    let video_transcode = force_transcode || video_needs_transcode(codecs);
    let audio_transcode = force_transcode || audio_needs_transcode(codecs);
    if !video_transcode && !audio_transcode {
        return vec![
            "-c".into(),
            "copy".into(),
            "-bsf:v".into(),
            "dump_extra=freq=keyframe".into(),
        ];
    }
    let mut args: Vec<String> = Vec::new();
    let mut push_all = |items: &[&str]| args.extend(items.iter().map(|s| s.to_string()));
    if video_transcode {
        // Pin the output to 8-bit yuv420p: a 10-bit source
        // (HEVC Main 10, H.264 High 10) must not re-encode into
        // a 10-bit H.264 rendition the receiver rejects the
        // same way — the encoder's format negotiation alone
        // would happily keep the depth.
        push_all(&[
            "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p",
        ]);
    } else {
        push_all(&["-c:v", "copy"]);
    }
    if audio_transcode {
        push_all(&["-c:a", "aac", "-b:a", "192k"]);
    } else {
        push_all(&["-c:a", "copy"]);
    }
    if video_transcode {
        args.push("-force_key_frames".into());
        args.push(format!("expr:gte(t,n_forced*{hls_time_secs})"));
    } else {
        push_all(&["-bsf:v", "dump_extra=freq=keyframe"]);
    }
    args
}

/// Build the full ffmpeg argv for one HLS relay rendition. The
/// source stays exactly one argv element however hostile its
/// contents (spaces, shell metacharacters, a leading dash is
/// rejected by the caller before this is reached): ffmpeg is
/// spawned with an argument list, never a shell.
pub fn build_hls_argv(
    source: &str,
    codec_args: &[String],
    live: bool,
    segment_pattern: &str,
    playlist: &str,
) -> Vec<String> {
    let mut args: Vec<String> = vec!["-y".into(), "-i".into(), source.to_string()];
    args.extend(codec_args.iter().cloned());
    args.extend([
        "-f".to_string(),
        "hls".to_string(),
        "-hls_time".to_string(),
        if live { "2".into() } else { "6".into() },
    ]);
    if live {
        args.extend([
            "-hls_list_size".to_string(),
            "8".to_string(),
            "-hls_flags".to_string(),
            "delete_segments".to_string(),
        ]);
    }
    args.push("-hls_segment_filename".into());
    args.push(segment_pattern.to_string());
    args.push(playlist.to_string());
    args
}

/// A log-safe rendering of a source URL: scheme, host and port
/// only — never userinfo, path tokens, query or fragment, where
/// feed URLs carry credentials.
pub fn redact_url_for_log(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(u) => {
            let mut out = format!("{}://{}", u.scheme(), u.host_str().unwrap_or("<local>"));
            if let Some(port) = u.port() {
                out.push_str(&format!(":{port}"));
            }
            out.push('/');
            out
        }
        Err(_) => {
            if url.contains("://") {
                "<url>".to_string()
            } else {
                "<local source>".to_string()
            }
        }
    }
}

/// Make an ffmpeg diagnostic safe to show: the source URL (and
/// any other URL-shaped token, which in ffmpeg output is the
/// input it is complaining about) is replaced by its redacted
/// form, whitespace collapses, and the result is bounded. ffmpeg
/// names its input in most errors, so quoting it verbatim would
/// publish feed credentials into errors and status text.
pub fn sanitize_ffmpeg_diagnostic(text: &str, source: &str) -> String {
    let replaced = text.replace(source, &redact_url_for_log(source));
    let cleaned: Vec<String> = replaced
        .split_whitespace()
        .map(|token| {
            if token.contains("://") {
                redact_url_for_log(token)
            } else {
                token.to_string()
            }
        })
        .collect();
    let joined = cleaned.join(" ");
    if joined.len() > 300 {
        let mut start = joined.len() - 300;
        while start < joined.len() && !joined.is_char_boundary(start) {
            start += 1;
        }
        joined[start..].to_string()
    } else {
        joined
    }
}

/// Bounded codec probe budget (Python `_probe_codecs` timeout).
pub const CODEC_PROBE_TIMEOUT_SECS: u64 = 8;

static CODEC_CACHE: OnceLock<std::sync::Mutex<std::collections::HashMap<String, StreamCodecs>>> =
    OnceLock::new();

/// Probe one source's stream codecs once per process: ffprobe's
/// JSON listing when ffprobe resolves through the shared tool
/// policy, else the ffmpeg `-i` banner (Python's probe). The
/// probe is bounded by [`CODEC_PROBE_TIMEOUT_SECS`] through
/// `run_tool` (killed and reaped on timeout) and its output is
/// only ever parsed — diagnostics built from it are redacted
/// before they leave this module. Any failure (tool missing,
/// unparseable, timed out) yields empty codecs, which select
/// stream copy: the pre-existing behaviour, not a hard failure.
pub fn probe_source_codecs(source: &str) -> StreamCodecs {
    if source.starts_with('-') {
        return StreamCodecs::default();
    }
    let cache = CODEC_CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    {
        let guard = cache.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(hit) = guard.get(source) {
            return hit.clone();
        }
    }
    let codecs = probe_source_codecs_uncached(source);
    let mut guard = cache.lock().unwrap_or_else(|p| p.into_inner());
    if guard.len() >= 64 {
        guard.clear();
    }
    guard.insert(source.to_string(), codecs.clone());
    codecs
}

fn probe_source_codecs_uncached(source: &str) -> StreamCodecs {
    let timeout = std::time::Duration::from_secs(CODEC_PROBE_TIMEOUT_SECS);
    if let Some(ffprobe) = crate::dependency::find_ffprobe() {
        let owned: Vec<String> = [
            "-v",
            "error",
            "-analyzeduration",
            "2000000",
            "-probesize",
            "2000000",
            "-show_entries",
            "stream=codec_type,codec_name,profile,pix_fmt",
            "-of",
            "json",
            source,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let refs: Vec<&str> = owned.iter().map(|s| s.as_str()).collect();
        if let Ok(run) = crate::dependency::run_tool(&ffprobe, &refs, timeout)
            && let Some(codecs) = parse_ffprobe_json(&run.stdout)
            && (!codecs.video.is_empty() || !codecs.audio.is_empty())
        {
            return codecs;
        }
    }
    if let Some(ffmpeg) = crate::silence::find_ffmpeg() {
        let owned: Vec<String> = [
            "-hide_banner",
            "-analyzeduration",
            "2000000",
            "-probesize",
            "2000000",
            "-i",
            source,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let refs: Vec<&str> = owned.iter().map(|s| s.as_str()).collect();
        if let Ok(run) = crate::dependency::run_tool(&ffmpeg, &refs, timeout) {
            return parse_ffmpeg_banner(&run.stderr);
        }
    }
    StreamCodecs::default()
}

/// One load the Chromecast chain wants attempted.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadAttempt {
    pub url: String,
    pub mime: String,
    /// "LIVE" or "BUFFERED" (CAST `streamType`).
    pub stream_type: &'static str,
    /// The source URL whose HLS relay this attempt plays through,
    /// when it plays through one — the relay must be stopped when
    /// the load is replaced or the cast ends.
    pub relay_source: Option<String>,
    /// The rendition this attempt requested from the relay
    /// (`None` for a direct load). A copy relay the receiver
    /// rejected is retried once as a transcoded relay.
    pub relay_mode: Option<RelayMode>,
}

/// Relay URL maker injected into the load chain: (source URL,
/// live, rendition) -> the relay URL to load, or an error when
/// no relay can be started.
pub type RelayUrlMaker = dyn FnMut(&str, bool, RelayMode) -> Result<String, String>;

/// The `_play_chromecast` retry ladder as a state machine: the
/// caller attempts each load, reports whether the receiver settled,
/// and the chain produces the next attempt or gives up. The relay
/// URL maker is injected: production starts the real relay in
/// `proxy`, tests substitute a fake URL.
pub struct ChromecastLoadChain {
    source_url: String,
    probe: ProbeResult,
    native: Option<String>,
    relay_url: Box<RelayUrlMaker>,
    /// Index of the next retry step: 0 = native-relay fallback,
    /// 1 = stream-type flip, 2 = conversion relay,
    /// 3 = transcoded-relay retry (once).
    step: u8,
    current: Option<LoadAttempt>,
    relay_used: bool,
    relay_mode: Option<RelayMode>,
    transcode_retried: bool,
    used_native: bool,
}

impl ChromecastLoadChain {
    pub fn new(
        source_url: &str,
        probe: ProbeResult,
        native: Option<String>,
        relay_url: impl FnMut(&str, bool, RelayMode) -> Result<String, String> + 'static,
    ) -> Self {
        Self {
            source_url: source_url.to_string(),
            probe,
            native,
            relay_url: Box::new(relay_url),
            step: 0,
            current: None,
            relay_used: false,
            relay_mode: None,
            transcode_retried: false,
            used_native: false,
        }
    }

    fn stream_type(&self) -> &'static str {
        if self.probe.is_live {
            "LIVE"
        } else {
            "BUFFERED"
        }
    }

    fn flipped(&self) -> &'static str {
        if self.current.as_ref().map(|c| c.stream_type) == Some("LIVE") {
            "BUFFERED"
        } else {
            "LIVE"
        }
    }

    fn relay_attempt(
        &mut self,
        live: bool,
        stream_type: &'static str,
        mode: RelayMode,
    ) -> Option<LoadAttempt> {
        match (self.relay_url)(&self.source_url, live, mode) {
            Ok(url) => {
                self.relay_used = true;
                self.relay_mode = Some(mode);
                Some(LoadAttempt {
                    url,
                    mime: HLS_MIME.to_string(),
                    stream_type,
                    relay_source: Some(self.source_url.clone()),
                    relay_mode: Some(mode),
                })
            }
            Err(_) => None,
        }
    }

    /// The first load to attempt.
    pub fn first(&mut self) -> Option<LoadAttempt> {
        let attempt = if self.probe.is_ts() && self.probe.is_live {
            if let Some(native) = self.native.clone() {
                self.used_native = true;
                LoadAttempt {
                    url: native,
                    mime: HLS_MIME.to_string(),
                    stream_type: "LIVE",
                    relay_source: None,
                    relay_mode: None,
                }
            } else {
                self.relay_attempt(true, "LIVE", RelayMode::Copy)?
            }
        } else if self.probe.is_ts() {
            // A transport stream the receiver cannot demux: relay
            // it (remux to HLS) from the start. The relay producer
            // upgrades incompatible codecs to a transcode on its
            // own probe; the copy request is the cheap first try.
            self.relay_attempt(self.probe.is_live, self.stream_type(), RelayMode::Copy)?
        } else {
            LoadAttempt {
                url: self.source_url.clone(),
                mime: self.probe.mime.clone(),
                stream_type: self.stream_type(),
                relay_source: None,
                relay_mode: None,
            }
        };
        self.current = Some(attempt.clone());
        Some(attempt)
    }

    /// The current attempt did not settle; produce the next one,
    /// or `None` when the ladder is exhausted (Caster raises
    /// "did not start playing" at that point). The steps run in
    /// `_play_chromecast`'s order: a rejected native playlist falls
    /// back to the live relay, then the stream type flips
    /// LIVE <-> BUFFERED on the same URL, then — only for a direct
    /// load of on-demand media — the conversion relay, and finally
    /// a copy relay the receiver rejected is retried once as a
    /// transcoded relay (the TS-with-bad-codecs case). At most
    /// four loads are ever attempted for one cast.
    pub fn advance(&mut self) -> Option<LoadAttempt> {
        while self.step < 4 {
            let step = self.step;
            self.step += 1;
            match step {
                0 => {
                    if self.used_native
                        && let Some(attempt) = self.relay_attempt(true, "LIVE", RelayMode::Copy)
                    {
                        self.current = Some(attempt.clone());
                        return Some(attempt);
                    }
                }
                1 => {
                    let cur = self.current.clone()?;
                    let attempt = LoadAttempt {
                        stream_type: self.flipped(),
                        ..cur
                    };
                    self.current = Some(attempt.clone());
                    return Some(attempt);
                }
                2 => {
                    if !self.relay_used
                        && !self.probe.is_live
                        && self.current.as_ref().map(|c| c.url.as_str())
                            == Some(self.source_url.as_str())
                        && let Some(attempt) =
                            self.relay_attempt(false, "BUFFERED", RelayMode::Copy)
                    {
                        self.current = Some(attempt.clone());
                        return Some(attempt);
                    }
                }
                _ => {
                    if self.relay_used
                        && self.relay_mode == Some(RelayMode::Copy)
                        && !self.transcode_retried
                    {
                        self.transcode_retried = true;
                        let stream_type = self.stream_type();
                        if let Some(attempt) = self.relay_attempt(
                            self.probe.is_live,
                            stream_type,
                            RelayMode::Transcode,
                        ) {
                            self.current = Some(attempt.clone());
                            return Some(attempt);
                        }
                    }
                }
            }
        }
        None
    }

    /// Source URL of the relay the current attempt plays through,
    /// if any (teardown bookkeeping for the caller).
    pub fn active_relay_source(&self) -> Option<&str> {
        self.current
            .as_ref()
            .and_then(|c| c.relay_source.as_deref())
    }
}

/// The `_play_upnp` target decision: TS and non-HTTP sources go
/// through the relay; an HTTP source plays directly with the
/// PROBED mime. Returns (play_url, mime, relay_source).
pub fn prepare_upnp_target(
    url: &str,
    probe: &ProbeResult,
    relay_url: &dyn Fn(&str, bool, RelayMode) -> Result<String, String>,
) -> Result<(String, String, Option<String>), String> {
    if probe.is_ts() || !(url.starts_with("http://") || url.starts_with("https://")) {
        let play = relay_url(url, probe.is_live, RelayMode::Copy)?;
        Ok((play, HLS_MIME.to_string(), Some(url.to_string())))
    } else {
        Ok((url.to_string(), probe.mime.clone(), None))
    }
}

/// The `_play_roku` target decision: Roku has no MPEG-TS, so TS is
/// relayed; everything else plays directly with `roku_mime`.
/// Returns (play_url, mime, relay_source).
pub fn prepare_roku_target(
    url: &str,
    probe: &ProbeResult,
    relay_url: &dyn Fn(&str, bool, RelayMode) -> Result<String, String>,
) -> Result<(String, String, Option<String>), String> {
    if probe.is_ts() {
        let play = relay_url(url, probe.is_live, RelayMode::Copy)?;
        Ok((play, HLS_MIME.to_string(), Some(url.to_string())))
    } else {
        Ok((url.to_string(), roku_mime(url), None))
    }
}

/// The live-stall watchdog from `core/casting.py`
/// (`_recover_live_cast`), as a clock-injected policy: it is armed
/// only for loads recorded as live; a stall is
/// [`CAST_STALL_TIMEOUT`] seconds with neither a new status nor
/// position movement on a live session, an idle live session is
/// recovered, a pause is the user's and is left alone, and
/// recoveries are at most one per [`CAST_RECOVERY_INTERVAL`].
#[derive(Debug, Default)]
pub struct LiveWatchdog {
    armed: bool,
    progress: Option<(i64, f64)>,
    progress_since: f64,
    last_recovery: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchdogAction {
    None,
    Reload,
}

impl LiveWatchdog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a load as live (or clear the record for a VOD load).
    pub fn arm(&mut self, live: bool) {
        self.armed = live;
        self.progress = None;
    }

    pub fn disarm(&mut self) {
        self.armed = false;
        self.progress = None;
    }

    pub fn is_armed(&self) -> bool {
        self.armed
    }

    /// One status observation at time `now` (seconds, any
    /// monotonic clock). `state` is the receiver's player state;
    /// `session_id` / `position` identify progress.
    pub fn note(
        &mut self,
        state: Option<&str>,
        session_id: Option<i64>,
        position: Option<f64>,
        now: f64,
    ) -> WatchdogAction {
        if !self.armed {
            return WatchdogAction::None;
        }
        match state {
            Some("PLAYING") | Some("BUFFERING") => {
                let key = (session_id.unwrap_or(0), position.unwrap_or(0.0));
                match self.progress {
                    None => {
                        self.progress = Some(key);
                        self.progress_since = now;
                        WatchdogAction::None
                    }
                    Some(prev) if prev != key => {
                        self.progress = Some(key);
                        self.progress_since = now;
                        WatchdogAction::None
                    }
                    Some(_) => {
                        if now - self.progress_since >= CAST_STALL_TIMEOUT {
                            self.recover(now)
                        } else {
                            WatchdogAction::None
                        }
                    }
                }
            }
            Some("IDLE") => self.recover(now),
            // A pause (or anything else) is the user's, not a stall.
            _ => {
                self.progress = None;
                WatchdogAction::None
            }
        }
    }

    fn recover(&mut self, now: f64) -> WatchdogAction {
        if self.last_recovery > 0.0 && now - self.last_recovery < CAST_RECOVERY_INTERVAL {
            return WatchdogAction::None;
        }
        self.last_recovery = now;
        self.progress = None;
        WatchdogAction::Reload
    }
}
