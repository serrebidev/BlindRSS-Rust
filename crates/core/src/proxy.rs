//! Local HTTP proxy for playback and casting (Python
//! `core/stream_proxy.py` + `core/range_cache_proxy.py`).
//!
//! Cast devices and some players need a plain HTTP URL on the
//! LAN for media that is local, behind a resolver, or in a
//! format they cannot take directly. One server per process,
//! started on demand:
//!
//!   GET /stream?url=<enc>   relay a remote URL (Range passed
//!                           through so devices can seek)
//!   GET /file?path=<enc>    serve a local file with Range
//!   GET /hls?url=<enc>      ffmpeg-transcoded HLS playlist +
//!                           segments for picky renderers
//!
//! The base URL uses the machine's LAN address so other
//! devices can reach it.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::OnceLock;

static BASE: OnceLock<String> = OnceLock::new();

/// The LAN IPv4 address other devices can reach us at (the
/// UDP-connect trick: no traffic is sent).
pub fn lan_ip() -> String {
    let Ok(socket) = std::net::UdpSocket::bind("0.0.0.0:0") else {
        return "127.0.0.1".to_string();
    };
    if socket.connect("8.8.8.8:80").is_ok()
        && let Ok(addr) = socket.local_addr()
    {
        return addr.ip().to_string();
    }
    "127.0.0.1".to_string()
}

/// Start the proxy if needed and return its base URL
/// (http://<lan-ip>:<port>).
pub fn ensure_started() -> String {
    if let Some(base) = BASE.get() {
        return base.clone();
    }
    let listener = TcpListener::bind("0.0.0.0:0").expect("proxy bind");
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    let base = format!("http://{}:{port}", lan_ip());
    let _ = BASE.set(base.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    std::thread::spawn(move || handle(stream));
                }
                Err(_) => break,
            }
        }
    });
    base
}

/// A proxy URL relaying `target` (for cast devices).
pub fn stream_url(target: &str) -> String {
    format!("{}/stream?url={}", ensure_started(), url_encode(target))
}

/// A proxy URL serving a local file.
pub fn file_url(path: &std::path::Path) -> String {
    format!(
        "{}/file?path={}",
        ensure_started(),
        url_encode(&path.to_string_lossy())
    )
}

/// A proxy URL for the HLS rendition of `target`.
pub fn hls_url(target: &str) -> String {
    hls_url_for(target, crate::castmedia::RelayMode::Copy)
}

/// A proxy URL for the HLS rendition of `target` in `mode`:
/// a transcoded rendition carries `transcode=1` so the serving
/// route finds (or produces) the right segment directory.
pub fn hls_url_for(target: &str, mode: crate::castmedia::RelayMode) -> String {
    let mut url = format!("{}/hls?url={}", ensure_started(), url_encode(target));
    if mode == crate::castmedia::RelayMode::Transcode {
        url.push_str("&transcode=1");
    }
    url
}

/// A proxy URL for the LIVE HLS relay of `target` (Audit 8
/// Task 28, C01): the relay serves a windowed, still-growing
/// playlist (Caster's `HlsRelay` shape: 2 s segments, a short
/// trail, old segments deleted) instead of a completed VOD
/// transcode.
pub fn hls_relay_url(target: &str) -> String {
    hls_relay_url_for(target, crate::castmedia::RelayMode::Copy)
}

/// The live-relay URL for `target` in `mode`.
pub fn hls_relay_url_for(target: &str, mode: crate::castmedia::RelayMode) -> String {
    let mut url = format!(
        "{}/hls?url={}&mode=live",
        ensure_started(),
        url_encode(target)
    );
    if mode == crate::castmedia::RelayMode::Transcode {
        url.push_str("&transcode=1");
    }
    url
}

// ---------------------------------------------------------------------------
// HLS relay processes (C01): a relay is an ffmpeg child turning
// one source (usually MPEG-TS, which Chromecast/Roku cannot
// demux) into HLS under the per-source directory. Relays are
// registered so a cast can stop exactly the relay it started —
// stop/cancel tears relays down, nothing runs when idle
// (Caster's relay rule).
// ---------------------------------------------------------------------------

struct RelayEntry {
    child: std::process::Child,
}

static RELAYS: OnceLock<std::sync::Mutex<std::collections::HashMap<String, RelayEntry>>> =
    OnceLock::new();

fn relays() -> &'static std::sync::Mutex<std::collections::HashMap<String, RelayEntry>> {
    RELAYS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Registry key for one (source, rendition) relay: its segment
/// directory path, unique per source hash and mode.
fn relay_key(source: &str, mode: crate::castmedia::RelayMode) -> String {
    hls_dir_for(source, mode).to_string_lossy().into_owned()
}

fn relay_running_key(key: &str) -> bool {
    let mut map = relays().lock().unwrap_or_else(|p| p.into_inner());
    match map.get_mut(key) {
        Some(entry) => matches!(entry.child.try_wait(), Ok(None)),
        None => false,
    }
}

fn relay_running_for(source: &str, mode: crate::castmedia::RelayMode) -> bool {
    relay_running_key(&relay_key(source, mode))
}

/// The rendition of `source` that currently has a running relay.
fn running_relay_mode(source: &str) -> Option<crate::castmedia::RelayMode> {
    use crate::castmedia::RelayMode;
    if relay_running_for(source, RelayMode::Copy) {
        Some(RelayMode::Copy)
    } else if relay_running_for(source, RelayMode::Transcode) {
        Some(RelayMode::Transcode)
    } else {
        None
    }
}

/// Whether a relay is currently producing HLS for `url` (either
/// rendition).
pub fn hls_relay_active(url: &str) -> bool {
    running_relay_mode(url).is_some()
}

/// Stop one rendition's relay for `source`: kill its ffmpeg and
/// drop its segment directory. A no-op when nothing is running.
fn stop_hls_relay_mode(source: &str, mode: crate::castmedia::RelayMode) {
    let entry = relays()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(&relay_key(source, mode));
    if let Some(mut entry) = entry {
        let _ = entry.child.kill();
        let _ = entry.child.wait();
    }
    let _ = std::fs::remove_dir_all(hls_dir_for(source, mode));
}

/// Stop every relay rendition for `url` (if any): kill its
/// ffmpeg processes and drop their segment directories. A
/// no-op when nothing is running.
pub fn stop_hls_relay(url: &str) {
    stop_hls_relay_mode(url, crate::castmedia::RelayMode::Copy);
    stop_hls_relay_mode(url, crate::castmedia::RelayMode::Transcode);
}

/// Drain a relay child's stderr into `diag`, keeping only the
/// last 8 KiB so a flooding encoder cannot grow memory.
fn drain_relay_stderr(
    reader: impl std::io::Read + Send + 'static,
    diag: std::sync::Arc<std::sync::Mutex<String>>,
) {
    std::thread::spawn(move || {
        use std::io::Read as _;
        let mut reader = reader;
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let chunk = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let mut guard = diag.lock().unwrap_or_else(|p| p.into_inner());
                    guard.push_str(&chunk);
                    if guard.len() > 8192 {
                        let mut cut = guard.len() - 8192;
                        while cut < guard.len() && !guard.is_char_boundary(cut) {
                            cut += 1;
                        }
                        guard.replace_range(..cut, "");
                    }
                }
            }
        }
    });
}

/// Start (or reuse) the HLS relay for `source` in the requested
/// rendition, waiting until its playlist and first segment
/// exist, and return the playlist URL to hand a receiver. A
/// copy request still transcodes when the codec probe proves a
/// stream incompatible (the returned URL then names the
/// transcoded rendition); a transcode request always
/// re-encodes. A live relay restarts fresh — a re-load must
/// not inherit a stale window. Errors never carry the source
/// URL (feed URLs bear credentials): a failed relay reports its
/// rendition and a sanitized tail of ffmpeg's stderr, is
/// deregistered, and its directory is removed.
pub fn start_hls_relay(
    source: &str,
    live: bool,
    requested: crate::castmedia::RelayMode,
) -> Result<String, String> {
    Ok(start_hls_relay_effective(source, live, requested)?.1)
}

/// `start_hls_relay` plus the rendition actually produced.
fn start_hls_relay_effective(
    source: &str,
    live: bool,
    requested: crate::castmedia::RelayMode,
) -> Result<(crate::castmedia::RelayMode, String), String> {
    use crate::castmedia::RelayMode;
    if source.starts_with('-') {
        return Err("HLS relay source rejected".into());
    }
    // Probe once (cached in castmedia); a copy request upgrades
    // to a transcode only for proven-incompatible streams.
    let codecs = if requested == RelayMode::Copy {
        crate::castmedia::probe_source_codecs(source)
    } else {
        crate::castmedia::StreamCodecs::default()
    };
    let mode = crate::castmedia::effective_relay_mode(requested, &codecs);
    let url_for = |m: RelayMode| {
        if live {
            hls_relay_url_for(source, m)
        } else {
            hls_url_for(source, m)
        }
    };
    // One relay per source: starting this rendition replaces the
    // other (kill + directory cleanup), so a receiver-driven
    // retry never leaves two encoders running.
    stop_hls_relay_mode(source, mode.other());
    if live {
        stop_hls_relay_mode(source, mode);
    } else {
        if relay_running_for(source, mode) {
            return Ok((mode, url_for(mode)));
        }
        // A completed rendition from the player path serves a
        // cast just as well; don't produce it twice.
        let playlist = hls_dir_for(source, mode).join("index.m3u8");
        if playlist.exists()
            && std::fs::read_to_string(&playlist)
                .map(|t| t.contains("#EXT-X-ENDLIST"))
                .unwrap_or(false)
        {
            return Ok((mode, url_for(mode)));
        }
    }
    let ffmpeg = crate::silence::find_ffmpeg().ok_or("ffmpeg not found")?;
    let dir = hls_dir_for(source, mode);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("relay dir: {e}"))?;
    let playlist = dir.join("index.m3u8");
    let hls_time: u32 = if live { 2 } else { 6 };
    let codec_args =
        crate::castmedia::hls_codec_args(&codecs, hls_time, requested == RelayMode::Transcode);
    let args = crate::castmedia::build_hls_argv(
        source,
        &codec_args,
        live,
        &dir.join("seg%05d.ts").to_string_lossy(),
        &playlist.to_string_lossy(),
    );
    let diag = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let mut child = std::process::Command::new(&ffmpeg)
        .args(&args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("relay spawn: {e}"))?;
    if let Some(stderr) = child.stderr.take() {
        drain_relay_stderr(stderr, diag.clone());
    }
    relays()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(relay_key(source, mode), RelayEntry { child });
    // Wait for the playlist and a first segment (the receiver
    // loads the URL as soon as we return it). Bounded: 15 s.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let has_segment = std::fs::read_dir(&dir)
            .map(|mut entries| {
                entries.any(|e| {
                    e.map(|e| e.file_name().to_string_lossy().starts_with("seg"))
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false);
        if playlist.exists() && has_segment {
            return Ok((mode, url_for(mode)));
        }
        if !relay_running_for(source, mode) {
            let tail = diag.lock().unwrap_or_else(|p| p.into_inner()).clone();
            stop_hls_relay_mode(source, mode);
            let detail = crate::castmedia::sanitize_ffmpeg_diagnostic(&tail, source);
            return Err(if detail.is_empty() {
                format!("HLS relay failed to start ({})", mode.suffix())
            } else {
                format!("HLS relay failed to start ({}): {}", mode.suffix(), detail)
            });
        }
        if std::time::Instant::now() >= deadline {
            stop_hls_relay_mode(source, mode);
            return Err(format!(
                "HLS relay did not produce a playlist in time ({})",
                mode.suffix()
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// A proxy URL that plays `target` through the ffmpeg audio
/// filter chain `af` (the equalizer path for the built-in
/// player: MediaCtrl has no EQ, so when the EQ is enabled the
/// player loads this stream instead — a live transcode, which
/// means seeking inside it is limited).
pub fn eq_url(target: &str, af: &str) -> String {
    format!(
        "{}/eq?url={}&af={}",
        ensure_started(),
        url_encode(target),
        url_encode(af)
    )
}

/// A proxy URL that plays any media URL by transcoding it to
/// a live MP3 stream with ffmpeg. The player's last-resort
/// path for sources the native media backend cannot open
/// (podcast CDNs with redirect chains and modern TLS are the
/// common case: libVLC in Python opens them, wx MediaCtrl's
/// DirectShow backend often does not).
pub fn play_url(target: &str) -> String {
    format!("{}/play?url={}", ensure_started(), url_encode(target))
}

/// Serve `url` transcoded through the ffmpeg `-af` chain as a
/// live MP3 stream.
fn serve_eq(stream: &mut std::net::TcpStream, url: &str, af: &str) {
    serve_ffmpeg_mp3(stream, url, Some(af));
}

/// Serve `url` as a live MP3 stream transcoded by ffmpeg,
/// with an optional `-af` filter chain (None = plain decode,
/// the /play route).
fn serve_ffmpeg_mp3(stream: &mut std::net::TcpStream, url: &str, af: Option<&str>) {
    use std::io::Read as _;
    let Some(ffmpeg) = crate::silence::find_ffmpeg() else {
        return respond(stream, "503 Unavailable", &[], b"ffmpeg not found");
    };
    let mut cmd = std::process::Command::new(&ffmpeg);
    cmd.args(["-v", "error"])
        .args(crate::silence::ffmpeg_http_reconnect_args(url))
        .args(["-i", url]);
    if let Some(af) = af {
        cmd.args(["-af", af]);
    }
    cmd.args(["-vn", "-f", "mp3", "-"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let Ok(mut child) = cmd.spawn() else {
        return respond(stream, "502 Bad Gateway", &[], b"ffmpeg failed to start");
    };
    let Some(mut out) = child.stdout.take() else {
        let _ = child.kill();
        return respond(stream, "502 Bad Gateway", &[], b"ffmpeg failed");
    };
    let head = "HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nConnection: close\r\n\r\n";
    if stream.write_all(head.as_bytes()).is_err() {
        let _ = child.kill();
        return;
    }
    let mut buf = [0u8; 16384];
    loop {
        match out.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if stream.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let _ = child.kill();
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(v) = u8::from_str_radix(hex, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(url_decode(v));
        }
    }
    None
}

fn respond(
    stream: &mut std::net::TcpStream,
    status: &str,
    headers: &[(&str, String)],
    body: &[u8],
) {
    let mut head = format!("HTTP/1.1 {status}\r\n");
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    head.push_str("Connection: close\r\n\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn handle(mut stream: std::net::TcpStream) {
    let mut buf = [0u8; 8192];
    let Ok(n) = stream.read(&mut buf) else { return };
    let request = String::from_utf8_lossy(&buf[..n]).to_string();
    let Some(line) = request.lines().next() else {
        return;
    };
    let mut parts = line.split_whitespace();
    let _method = parts.next();
    let Some(target) = parts.next() else { return };
    let range = request
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            if k.trim().eq_ignore_ascii_case("range") {
                Some(v.trim().to_string())
            } else {
                None
            }
        })
        .unwrap_or_default();
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    match path {
        "/file" => {
            let Some(p) = query_param(query, "path") else {
                return respond(&mut stream, "400 Bad Request", &[], b"missing path");
            };
            serve_file(&mut stream, std::path::Path::new(&p), &range);
        }
        "/stream" => {
            let Some(u) = query_param(query, "url") else {
                return respond(&mut stream, "400 Bad Request", &[], b"missing url");
            };
            serve_stream(&mut stream, &u, &range);
        }
        "/hls" => {
            let Some(u) = query_param(query, "url") else {
                return respond(&mut stream, "400 Bad Request", &[], b"missing url");
            };
            let live = query_param(query, "mode").as_deref() == Some("live");
            let transcode = query_param(query, "transcode").as_deref() == Some("1");
            serve_hls(&mut stream, &u, live, transcode);
        }
        "/eq" => {
            let (Some(u), Some(af)) = (query_param(query, "url"), query_param(query, "af")) else {
                return respond(&mut stream, "400 Bad Request", &[], b"missing url/af");
            };
            serve_eq(&mut stream, &u, &af);
        }
        "/play" => {
            let Some(u) = query_param(query, "url") else {
                return respond(&mut stream, "400 Bad Request", &[], b"missing url");
            };
            serve_ffmpeg_mp3(&mut stream, &u, None);
        }
        _ => {
            if let Some(rest) = path.strip_prefix("/hlsseg/") {
                serve_hls_segment(&mut stream, rest);
            } else {
                respond(&mut stream, "404 Not Found", &[], b"not found");
            }
        }
    }
}

fn serve_file(stream: &mut std::net::TcpStream, path: &std::path::Path, range: &str) {
    let Ok(data) = std::fs::read(path) else {
        return respond(stream, "404 Not Found", &[], b"no such file");
    };
    let mime = mime_for(path);
    serve_bytes(stream, &data, mime, range);
}

fn serve_bytes(stream: &mut std::net::TcpStream, data: &[u8], mime: &str, range: &str) {
    if let Some((start, end)) = parse_range(range, data.len()) {
        let slice = &data[start..=end];
        respond(
            stream,
            "206 Partial Content",
            &[
                ("Content-Type", mime.to_string()),
                (
                    "Content-Range",
                    format!("bytes {start}-{end}/{}", data.len()),
                ),
                ("Accept-Ranges", "bytes".to_string()),
            ],
            slice,
        );
    } else {
        respond(
            stream,
            "200 OK",
            &[
                ("Content-Type", mime.to_string()),
                ("Accept-Ranges", "bytes".to_string()),
            ],
            data,
        );
    }
}

/// Parse a single "bytes=start-end" Range header against a
/// body length. None = serve the whole body.
pub fn parse_range(range: &str, len: usize) -> Option<(usize, usize)> {
    let spec = range.strip_prefix("bytes=")?;
    let (start, end) = spec.split_once('-')?;
    if start.is_empty() {
        // Suffix range: last N bytes.
        let n: usize = end.parse().ok()?;
        if n == 0 || len == 0 {
            return None;
        }
        return Some((len.saturating_sub(n), len - 1));
    }
    let start: usize = start.parse().ok()?;
    if start >= len {
        return None;
    }
    let end: usize = if end.is_empty() {
        len - 1
    } else {
        end.parse::<usize>().ok()?.min(len - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

fn serve_stream(stream: &mut std::net::TcpStream, url: &str, range: &str) {
    let req = crate::http::agent().get(url);
    let req = if range.is_empty() {
        req
    } else {
        req.header("Range", range)
    };
    match req.call() {
        Ok(mut resp) => {
            let status = resp.status().as_u16();
            let mime = resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/octet-stream")
                .to_string();
            // Stream the body through as it arrives instead of
            // buffering the whole file first: a podcast episode
            // can be 100 MB, and playback through this proxy
            // must start on the first bytes, not the last.
            use std::io::Read as _;
            let content_range = resp
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let content_length = resp
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let mut head = format!(
                "HTTP/1.1 {}\r\nContent-Type: {mime}\r\nAccept-Ranges: bytes\r\n",
                if status == 206 {
                    "206 Partial Content"
                } else {
                    "200 OK"
                }
            );
            if !content_range.is_empty() {
                head.push_str(&format!("Content-Range: {content_range}\r\n"));
            }
            if !content_length.is_empty() {
                head.push_str(&format!("Content-Length: {content_length}\r\n"));
            }
            head.push_str("Connection: close\r\n\r\n");
            if stream.write_all(head.as_bytes()).is_err() {
                return;
            }
            let mut reader = resp.body_mut().as_reader();
            let mut buf = [0u8; 16384];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if stream.write_all(&buf[..n]).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = stream.flush();
        }
        Err(e) => respond(
            stream,
            "502 Bad Gateway",
            &[],
            format!("upstream: {e}").as_bytes(),
        ),
    }
}

fn mime_for(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase()
        .as_str()
    {
        "mp3" => "audio/mpeg",
        "m4a" | "aac" => "audio/aac",
        "ogg" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "m3u8" => "application/vnd.apple.mpegurl",
        "ts" => "video/mp2t",
        _ => "application/octet-stream",
    }
}

/// Directory holding HLS renditions, one subdir per source
/// hash and rendition mode: a copy rendition keeps the legacy
/// URL-only hash, a transcoded rendition hashes the URL with
/// its mode suffix so the two never collide.
pub fn hls_dir_for(url: &str, mode: crate::castmedia::RelayMode) -> std::path::PathBuf {
    use crate::castmedia::RelayMode;
    let mut hash: u64 = 0xcbf29ce484222325;
    let mut mix = |bytes: &[u8]| {
        for b in bytes {
            hash ^= *b as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
    };
    mix(url.as_bytes());
    if mode == RelayMode::Transcode {
        mix(b"\x01transcode");
    }
    std::env::temp_dir()
        .join("blindrss-hls")
        .join(format!("{hash:x}"))
}

fn serve_hls(stream: &mut std::net::TcpStream, url: &str, live: bool, transcode: bool) {
    use crate::castmedia::RelayMode;
    let requested = if transcode {
        RelayMode::Transcode
    } else {
        RelayMode::Copy
    };
    // Resolve which rendition's directory serves this request
    // without probing on the poll fast path: a running relay or
    // a completed playlist wins first; only a cold request pays
    // for the codec probe (through the relay starter, cached).
    let mut dir = hls_dir_for(url, requested);
    let mut playlist = dir.join("index.m3u8");
    if live {
        // The live relay produces the playlist in the
        // background; start it on demand if a receiver asks
        // before the cast layer did.
        if let Some(running) = running_relay_mode(url) {
            dir = hls_dir_for(url, running);
            playlist = dir.join("index.m3u8");
        } else {
            match start_hls_relay_effective(url, true, requested) {
                Ok((mode, _)) => {
                    dir = hls_dir_for(url, mode);
                    playlist = dir.join("index.m3u8");
                }
                Err(_) => return respond(stream, "502 Bad Gateway", &[], b"relay failed"),
            }
        }
    } else if let Some(running) = running_relay_mode(url) {
        // A running cast relay owns its rendition's directory;
        // serve its current playlist below instead of starting
        // a second encode into it.
        dir = hls_dir_for(url, running);
        playlist = dir.join("index.m3u8");
    } else if !playlist.exists() {
        // The other rendition may already hold a completed
        // playlist (the probe upgraded it earlier); reuse it
        // rather than producing the source twice.
        let other = hls_dir_for(url, requested.other());
        let other_playlist = other.join("index.m3u8");
        let other_complete = other_playlist.exists()
            && std::fs::read_to_string(&other_playlist)
                .map(|t| t.contains("#EXT-X-ENDLIST"))
                .unwrap_or(false);
        if other_complete {
            dir = other;
            playlist = other_playlist;
        } else {
            // Cold VOD request (the player path): produce the
            // rendition synchronously, exactly as the relay
            // starter does — probe once, copy compatible
            // streams, transcode incompatible ones.
            let codecs = if requested == RelayMode::Copy {
                crate::castmedia::probe_source_codecs(url)
            } else {
                crate::castmedia::StreamCodecs::default()
            };
            let mode = crate::castmedia::effective_relay_mode(requested, &codecs);
            dir = hls_dir_for(url, mode);
            playlist = dir.join("index.m3u8");
            if !playlist.exists() {
                let Some(ffmpeg) = crate::silence::find_ffmpeg() else {
                    return respond(stream, "503 Unavailable", &[], b"ffmpeg not found");
                };
                if url.starts_with('-') {
                    return respond(stream, "400 Bad Request", &[], b"bad source");
                }
                let _ = std::fs::create_dir_all(&dir);
                let codec_args =
                    crate::castmedia::hls_codec_args(&codecs, 6, requested == RelayMode::Transcode);
                let args = crate::castmedia::build_hls_argv(
                    url,
                    &codec_args,
                    false,
                    &dir.join("seg%05d.ts").to_string_lossy(),
                    &playlist.to_string_lossy(),
                );
                let output = std::process::Command::new(&ffmpeg)
                    .args(&args)
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::piped())
                    .output();
                match output {
                    Ok(out) if out.status.success() => {}
                    Ok(out) => {
                        let detail = crate::castmedia::sanitize_ffmpeg_diagnostic(
                            &String::from_utf8_lossy(&out.stderr),
                            url,
                        );
                        let body = if detail.is_empty() {
                            b"ffmpeg failed".to_vec()
                        } else {
                            format!("ffmpeg failed ({}): {}", mode.suffix(), detail).into_bytes()
                        };
                        return respond(stream, "502 Bad Gateway", &[], &body);
                    }
                    Err(_) => return respond(stream, "502 Bad Gateway", &[], b"ffmpeg failed"),
                }
            }
        }
    }
    match std::fs::read(&playlist) {
        Ok(mut text) => {
            // Rewrite segment references to our segment route.
            let base = BASE.get().cloned().unwrap_or_default();
            let body = String::from_utf8_lossy(&text).to_string();
            let mut out = String::new();
            for line in body.lines() {
                if line.starts_with("seg") {
                    out.push_str(&format!(
                        "{base}/hlsseg/{}/{line}\n",
                        dir.file_name().unwrap().to_string_lossy()
                    ));
                } else {
                    out.push_str(line);
                    out.push('\n');
                }
            }
            text = out.into_bytes();
            respond(
                stream,
                "200 OK",
                &[("Content-Type", "application/vnd.apple.mpegurl".to_string())],
                &text,
            );
        }
        Err(_) => respond(stream, "404 Not Found", &[], b"no playlist"),
    }
}

fn serve_hls_segment(stream: &mut std::net::TcpStream, rest: &str) {
    // rest = "<hash>/<file>"
    let Some((hash, file)) = rest.split_once('/') else {
        return respond(stream, "400 Bad Request", &[], b"bad segment path");
    };
    if file.contains("..") || hash.contains("..") {
        return respond(stream, "400 Bad Request", &[], b"bad segment path");
    }
    let path = std::env::temp_dir()
        .join("blindrss-hls")
        .join(hash)
        .join(file);
    match std::fs::read(&path) {
        Ok(data) => respond(
            stream,
            "200 OK",
            &[("Content-Type", "video/mp2t".to_string())],
            &data,
        ),
        Err(_) => respond(stream, "404 Not Found", &[], b"no segment"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_parsing() {
        assert_eq!(parse_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_range("bytes=500-", 1000), Some((500, 999)));
        assert_eq!(parse_range("bytes=-100", 1000), Some((900, 999)));
        assert_eq!(parse_range("bytes=2000-3000", 1000), None);
        assert_eq!(parse_range("", 1000), None);
        assert_eq!(url_decode("a%20b+c"), "a b c");
    }
}
