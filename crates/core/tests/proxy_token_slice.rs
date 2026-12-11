//! Proxy token gate (0.1.142 security slice): the LAN-bound
//! proxy requires its per-process token on every route.
//! Builders all carry it, unauthorized requests (missing or
//! wrong token) get a bare 401 on each route shape, authorized
//! requests reach the handlers, and HLS segment URLs rewritten
//! into a served playlist carry the token so a receiver
//! following them stays authenticated. Deterministic: loopback
//! servers and pre-produced HLS directories only, no encode.

use blindrss_core::castmedia::RelayMode;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};

fn unique(tag: &str) -> String {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("proxy-token-{tag}-{}-{nanos}-{n}", std::process::id())
}

/// The (port, full path, token) of a built proxy URL.
fn port_path_token(url: &str) -> (u16, String, String) {
    let after_host = url.split_once("://").unwrap().1;
    let (host_port, path) = after_host.split_once('/').unwrap();
    let port: u16 = host_port.rsplit(':').next().unwrap().parse().unwrap();
    let token = path
        .strip_prefix("/t/")
        .and_then(|rest| rest.split('/').next())
        .unwrap_or("")
        .to_string();
    (port, format!("/{path}"), token)
}

/// One raw HTTP GET against the proxy on loopback; returns the
/// full response text (head + body).
fn get(port: u16, path: &str) -> String {
    let mut s = std::net::TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
    s.set_read_timeout(Some(std::time::Duration::from_secs(20)))
        .unwrap();
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").as_bytes())
        .unwrap();
    let mut resp = Vec::new();
    let _ = s.read_to_end(&mut resp);
    String::from_utf8_lossy(&resp).into_owned()
}

fn wrong_token(token: &str) -> String {
    match token.strip_prefix('0') {
        Some(rest) => format!("1{rest}"),
        None => format!("0{}", &token[1..]),
    }
}

/// Path variants of a built URL: (authorized, missing-token, wrong-token).
fn variants(url: &str) -> (u16, String, String, String) {
    let (port, path, token) = port_path_token(url);
    assert_eq!(token.len(), 64, "builder token shape: {url}");
    assert!(
        token
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
        "builder token is lowercase hex: {url}"
    );
    let unauthed = path
        .strip_prefix(&format!("/t/{token}"))
        .unwrap()
        .to_string();
    let wrong = path.replace(
        &format!("/t/{token}/"),
        &format!("/t/{}/", wrong_token(&token)),
    );
    (port, path, unauthed, wrong)
}

/// Serve one fixed body on a loopback port, forever.
fn spawn_upstream(body: &'static [u8]) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { break };
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = s.write_all(head.as_bytes());
            let _ = s.write_all(body);
            let _ = s.flush();
        }
    });
    port
}

fn assert_rejected(port: u16, path: &str) {
    let resp = get(port, path);
    assert!(
        resp.starts_with("HTTP/1.1 401"),
        "expected bare 401 for {path}, got: {resp}"
    );
}

#[test]
fn every_builder_carries_the_token_prefix() {
    let urls = [
        blindrss_core::proxy::stream_url("https://cdn.example.com/ep.mp3"),
        blindrss_core::proxy::file_url(std::path::Path::new("/tmp/ep.mp3")),
        blindrss_core::proxy::hls_url("http://x.test/ch.ts"),
        blindrss_core::proxy::hls_url_for("http://x.test/ch.ts", RelayMode::Transcode),
        blindrss_core::proxy::hls_relay_url("http://x.test/ch.ts"),
        blindrss_core::proxy::hls_relay_url_for("http://x.test/ch.ts", RelayMode::Transcode),
        blindrss_core::proxy::eq_url("https://cdn.example.com/ep.mp3", "volume=2"),
        blindrss_core::proxy::play_url("https://cdn.example.com/ep.mp3"),
    ];
    let mut tokens: Vec<String> = Vec::new();
    for url in &urls {
        let (_, _, token) = port_path_token(url);
        assert_eq!(token.len(), 64, "{url}");
        tokens.push(token);
    }
    // One token per process: every builder agrees.
    assert!(tokens.iter().all(|t| t == &tokens[0]), "{tokens:?}");
}

#[test]
fn unauthorized_requests_are_rejected_on_each_route() {
    // /file: a real local file must never leak unauthenticated.
    let dir = std::env::temp_dir().join(unique("files"));
    std::fs::create_dir_all(&dir).unwrap();
    let secret = dir.join("secret.txt");
    std::fs::write(&secret, b"topsecret").unwrap();
    let (port, ok, bare, bad) = variants(&blindrss_core::proxy::file_url(&secret));
    assert_rejected(port, &bare);
    assert_rejected(port, &bad);
    let resp = get(port, &ok);
    assert!(resp.starts_with("HTTP/1.1 200"), "{resp}");
    assert!(resp.ends_with("topsecret"), "{resp}");

    // /stream, /play, /eq against an instant loopback upstream.
    // Unauthorized never reaches a handler (401); authorized
    // gets some non-401 answer (200, or 502/503 when ffmpeg is
    // absent or cannot decode the stub body — the gate is the
    // point, and the upstream answers at once either way).
    let upstream = spawn_upstream(b"hello podcast");
    let target = format!("http://127.0.0.1:{upstream}/ep.mp3");
    for url in [
        blindrss_core::proxy::stream_url(&target),
        blindrss_core::proxy::play_url(&target),
        blindrss_core::proxy::eq_url(&target, "volume=2"),
    ] {
        let (port, ok, bare, bad) = variants(&url);
        assert_rejected(port, &bare);
        assert_rejected(port, &bad);
        let resp = get(port, &ok);
        assert!(
            !resp.starts_with("HTTP/1.1 401"),
            "authorized {url} must pass the gate, got: {resp}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hls_playlist_and_segment_urls_carry_auth() {
    // Pre-produce a completed VOD rendition so serving needs
    // no encode, no probe and no ffmpeg.
    let source = format!("http://127.0.0.1:9/{}", unique("vod"));
    let dir = blindrss_core::proxy::hls_dir_for(&source, RelayMode::Copy);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("index.m3u8"),
        "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6.0,\nseg00000.ts\n#EXT-X-ENDLIST\n",
    )
    .unwrap();
    std::fs::write(dir.join("seg00000.ts"), b"segment-bytes").unwrap();

    let playlist_url = blindrss_core::proxy::hls_url_for(&source, RelayMode::Copy);
    let (port, ok, bare, bad) = variants(&playlist_url);
    assert_rejected(port, &bare);
    assert_rejected(port, &bad);
    let resp = get(port, &ok);
    assert!(resp.starts_with("HTTP/1.1 200"), "{resp}");
    // The rewritten segment reference is an absolute URL under
    // the same token prefix: a receiver following it verbatim
    // stays authenticated with no query to drop.
    let token = port_path_token(&playlist_url).2;
    let seg_line = resp
        .lines()
        .find(|l| l.contains("/hlsseg/"))
        .expect("segment line rewritten");
    assert!(
        seg_line.contains(&format!("/t/{token}/hlsseg/")),
        "segment URL inherits auth: {seg_line}"
    );
    let (_, seg_path, seg_token) = port_path_token(seg_line.trim());
    assert_eq!(seg_token, token);
    // Bare and wrong-token segment requests: 401. Authorized: the bytes.
    let seg_bare = seg_path
        .strip_prefix(&format!("/t/{token}"))
        .unwrap()
        .to_string();
    assert_rejected(port, &seg_bare);
    let seg_bad = seg_path.replace(
        &format!("/t/{token}/"),
        &format!("/t/{}/", wrong_token(&token)),
    );
    assert_rejected(port, &seg_bad);
    let seg_resp = get(port, &seg_path);
    assert!(seg_resp.starts_with("HTTP/1.1 200"), "{seg_resp}");
    assert!(seg_resp.ends_with("segment-bytes"), "{seg_resp}");

    blindrss_core::proxy::stop_hls_relay(&source);
    assert!(!dir.exists());
}
