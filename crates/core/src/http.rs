//! Shared HTTP client state: one ureq agent carrying the
//! configured User-Agent (core/user_agents.rs) and the feed
//! timeout (`feed_timeout_seconds`, Python default 15).
//!
//! The app initializes this at startup and after Settings
//! changes; before that, the defaults apply (auto UA, 15s).
//! Per-host connection caps (`per_host_max_connections`) are
//! enforced by the refresh scheduler's worker pool shape, not
//! here — ureq has no per-host pool knob.

use std::sync::Mutex;
use std::time::Duration;

struct HttpState {
    agent: ureq::Agent,
    user_agent: String,
    timeout_secs: u64,
    ignore_feed_ssl_errors: bool,
}

static STATE: Mutex<Option<HttpState>> = Mutex::new(None);

fn build(user_agent: String, timeout_secs: u64, ignore_feed_ssl_errors: bool) -> HttpState {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(timeout_secs.max(1))))
        .user_agent(user_agent.clone())
        .build();
    HttpState {
        agent: ureq::Agent::new_with_config(config),
        user_agent,
        timeout_secs,
        ignore_feed_ssl_errors,
    }
}

fn state() -> std::sync::MutexGuard<'static, Option<HttpState>> {
    let mut guard = STATE.lock().unwrap_or_else(|p| p.into_inner());
    if guard.is_none() {
        let ua = crate::user_agents::resolve("auto", "");
        *guard = Some(build(ua, 15, true));
    }
    guard
}

/// (Re)configure the shared agent from the app config:
/// user_agent_mode / user_agent_custom / feed_timeout_seconds /
/// ignore_feed_ssl_errors.
pub fn init_from_config(cfg: &crate::config::Config) {
    crate::extract::configure_text_structure(cfg);
    crate::extract::configure_recovery(cfg);
    let ua = crate::user_agents::resolve_from_config(cfg);
    let timeout = cfg.get_i64("feed_timeout_seconds", 15).max(1) as u64;
    // Python default is True (issue #42): broken-cert feeds still
    // load via a one-time unverified retry.
    let ignore_ssl = cfg.get_bool("ignore_feed_ssl_errors", true);
    let mut guard = STATE.lock().unwrap_or_else(|p| p.into_inner());
    *guard = Some(build(ua, timeout, ignore_ssl));
}

/// The shared agent (carries UA + timeout on every request).
pub fn agent() -> ureq::Agent {
    state().as_ref().unwrap().agent.clone()
}

/// The User-Agent the shared agent sends, for call sites that
/// build their own requests (yt-dlp --user-agent, raw headers).
pub fn user_agent() -> String {
    state().as_ref().unwrap().user_agent.clone()
}

/// The configured global timeout in seconds (for call sites
/// that must build a sibling agent, e.g. status-aware calls).
pub fn timeout_secs() -> u64 {
    state().as_ref().unwrap().timeout_secs
}

/// An agent that does NOT turn HTTP error statuses into
/// transport errors, for callers that need the status and
/// headers themselves (rate-limit backoff reads Retry-After).
pub fn status_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(timeout_secs().max(1))))
        .user_agent(user_agent())
        .http_status_as_error(false)
        .build();
    ureq::Agent::new_with_config(config)
}

/// TLS configuration that verifies certificates against the
/// operating system trust store (ureq `platform-verifier`):
/// hostname and certificate validation stay fully enabled, but
/// a locally trusted private CA is honoured, matching the
/// Python client's system-store behaviour for self-hosted
/// providers. Never a substitute for the feed-only insecure
/// retry below, and never disabled verification.
pub fn system_trust_tls_config() -> ureq::tls::TlsConfig {
    ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build()
}

/// An agent like the shared one (configured User-Agent and
/// global timeout) that trusts the operating system store.
pub fn system_trust_agent() -> ureq::Agent {
    system_trust_agent_with(timeout_secs().max(1), None, true)
}

/// System-trust agent for call sites with their own timeout or
/// status handling, so routing a provider through the platform
/// verifier never changes its timing or HTTP-status behaviour.
pub fn system_trust_agent_with(
    global_timeout_secs: u64,
    connect_timeout_secs: Option<u64>,
    http_status_as_error: bool,
) -> ureq::Agent {
    let mut builder = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(global_timeout_secs.max(1))))
        .user_agent(user_agent())
        .http_status_as_error(http_status_as_error)
        .tls_config(system_trust_tls_config());
    if let Some(secs) = connect_timeout_secs {
        builder = builder.timeout_connect(Some(Duration::from_secs(secs.max(1))));
    }
    ureq::Agent::new_with_config(builder.build())
}

/// Scheme and authority of an endpoint with any embedded
/// credentials removed, for diagnostics: the path, query and
/// userinfo of a configured server URL are never shown.
fn redacted_endpoint(endpoint: &str) -> String {
    let Some((scheme, rest)) = endpoint.split_once("://") else {
        return "the configured server".to_string();
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if host.is_empty() {
        "the configured server".to_string()
    } else {
        format!("{scheme}://{host}")
    }
}

/// Remove a secret and any URL userinfo from an error detail
/// before it reaches the user. Provider tokens travel in
/// headers, but a transport error must never be able to echo
/// one back, whatever a server or proxy puts in its text.
fn redact_detail(detail: &str, secret: &str) -> String {
    let mut text = if secret.is_empty() {
        detail.to_string()
    } else {
        detail.replace(secret, "[redacted]")
    };
    // Blank `scheme://userinfo@` wherever it appears.
    let mut out = String::with_capacity(text.len());
    while let Some(pos) = text.find("://") {
        let (head, tail) = text.split_at(pos + 3);
        out.push_str(head);
        let authority_end = tail
            .find(['/', '?', '#', ' ', '"', '\''])
            .unwrap_or(tail.len());
        let (authority, rest) = tail.split_at(authority_end);
        match authority.rsplit_once('@') {
            Some((_, host)) => {
                out.push_str("[redacted]@");
                out.push_str(host);
            }
            None => out.push_str(authority),
        }
        text = rest.to_string();
    }
    out.push_str(&text);
    out
}

/// One actionable, credential-safe diagnostic for a provider
/// connection failure, classified as certificate, hostname,
/// authentication, network, or a plain HTTP status.
pub fn connection_diagnostic(
    service: &str,
    action: &str,
    endpoint: &str,
    secret: &str,
    error: &ureq::Error,
) -> String {
    let status = match error {
        ureq::Error::StatusCode(code) => Some(*code),
        _ => None,
    };
    connection_diagnostic_text(
        service,
        action,
        endpoint,
        secret,
        status,
        &error.to_string(),
    )
}

fn connection_diagnostic_text(
    service: &str,
    action: &str,
    endpoint: &str,
    secret: &str,
    status: Option<u16>,
    detail: &str,
) -> String {
    let server = redacted_endpoint(endpoint);
    let detail = redact_detail(detail, secret);
    let lower = detail.to_lowercase();
    let any = |markers: &[&str]| markers.iter().any(|m| lower.contains(m));
    let what = if let Some(code @ (401 | 403)) = status {
        format!(
            "authentication or access was rejected (HTTP {code}); check the API key and that this account may use the API"
        )
    } else if any(&[
        "notvalidforname",
        "not valid for name",
        "certificate name mismatch",
        "hostname mismatch",
        "cert not valid for",
    ]) {
        "the certificate is not valid for this hostname; use the name the certificate was issued for, or reissue it for this host".to_string()
    } else if looks_like_ssl_cert_error(&detail)
        || any(&[
            "invalid peer certificate",
            "unknown issuer",
            "untrusted",
            "bad certificate",
            "certificate",
        ])
    {
        "the certificate could not be verified against the system trust store; install the server CA in the operating system store and check the certificate chain and dates".to_string()
    } else if let Some(code) = status {
        format!("the server returned HTTP {code}")
    } else if any(&[
        "timed out",
        "timeout",
        "dns",
        "failed to lookup",
        "name or service not known",
        "connection refused",
        "connection reset",
        "unreachable",
        "network",
        "connect",
    ]) {
        "the server could not be reached; check the address, port, DNS, and that the service is running".to_string()
    } else {
        "the connection failed".to_string()
    };
    format!("{service} {action} failed for {server}: {what}. Detail: {detail}")
}

/// Whether the feed SSL fallback is enabled (config
/// `ignore_feed_ssl_errors`, Python default true).
pub fn ssl_fallback_allowed() -> bool {
    state().as_ref().unwrap().ignore_feed_ssl_errors
}

/// An agent with certificate verification disabled, for the
/// feed-fetch retry only (Python issue #42 semantics: feeds
/// behind broken certificates still load; every other network
/// operation keeps full verification).
pub fn insecure_agent() -> ureq::Agent {
    let tls = ureq::tls::TlsConfig::builder()
        .disable_verification(true)
        .build();
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(timeout_secs().max(1))))
        .user_agent(user_agent())
        .tls_config(tls)
        .build();
    ureq::Agent::new_with_config(config)
}

/// True for certificate-validation failures (Python
/// `_looks_like_ssl_certificate_error`): Python's text markers
/// plus the rustls/ureq phrasings for the same failures.
pub fn looks_like_ssl_cert_error(message: &str) -> bool {
    let text = message.to_lowercase();
    const MARKERS: &[&str] = &[
        // Python's marker list (requests / curl_cffi wording).
        "ssl certificate problem",
        "certificate verify failed",
        "certificate_verify_failed",
        "unable to get local issuer certificate",
        "self-signed certificate",
        "self signed certificate",
        "certificate has expired",
        "curl: (60)",
        "curl: (77)",
        // rustls / ureq wording for the same failures.
        "unknownissuer",
        "certexpired",
        "invalid peer certificate",
        "notvalidforname",
        "certificate name mismatch",
    ];
    MARKERS.iter().any(|m| text.contains(m))
}

/// Run a request with one rate-limit retry: when the response
/// is 429, wait Retry-After (capped at 30s) and try once more.
/// The closure performs the request on the status agent and
/// returns the response for inspection.
pub fn with_rate_limit_backoff<T>(
    mut attempt: impl FnMut() -> Result<(u16, Option<String>, T), String>,
) -> Result<T, String> {
    let (status, retry_after, value) = attempt()?;
    if status != 429 {
        return Ok(value);
    }
    let wait = retry_after
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(5)
        .min(30);
    std::thread::sleep(Duration::from_secs(wait));
    let (status2, _, value2) = attempt()?;
    if status2 == 429 {
        return Err("rate limited by the provider (429)".to_string());
    }
    Ok(value2)
}

#[cfg(test)]
mod diagnostic_tests {
    use super::*;

    fn diag(status: Option<u16>, detail: &str) -> String {
        connection_diagnostic_text(
            "Miniflux",
            "GET /v1/feeds",
            "https://user:pass@rss.example.test:8443/miniflux?token=abc",
            "sekret-key",
            status,
            detail,
        )
    }

    #[test]
    fn classifies_certificate_hostname_auth_and_network() {
        assert!(
            diag(None, "invalid peer certificate: UnknownIssuer").contains("system trust store")
        );
        assert!(
            diag(None, "invalid peer certificate: NotValidForName")
                .contains("not valid for this hostname")
        );
        assert!(diag(Some(401), "http: 401").contains("authentication"));
        assert!(diag(Some(403), "http: 403").contains("authentication"));
        assert!(diag(Some(500), "http: 500").contains("HTTP 500"));
        assert!(diag(None, "connection refused").contains("could not be reached"));
        assert!(diag(None, "failed to lookup address").contains("could not be reached"));
    }

    #[test]
    fn never_shows_credentials_path_or_query() {
        let text = diag(
            None,
            "connect https://user:pass@rss.example.test:8443/x failed with sekret-key",
        );
        assert!(text.contains("https://rss.example.test:8443"), "{text}");
        for leaked in ["pass", "sekret-key", "token=abc", "/miniflux"] {
            assert!(!text.contains(leaked), "{leaked} leaked in {text}");
        }
    }

    #[test]
    fn system_trust_agents_build_with_each_shape() {
        // Construction only: no network. The platform verifier
        // must be selectable for the shared, worker and
        // status-aware shapes the providers use.
        std::hint::black_box(system_trust_agent());
        std::hint::black_box(system_trust_agent_with(18, None, true));
        std::hint::black_box(system_trust_agent_with(90, Some(3), false));
    }
}
