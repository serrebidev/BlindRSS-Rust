//! Miniflux system-trust integration tests (#5): a real local
//! TLS server, a private CA made at test time, and the exact
//! agent the Miniflux paths use
//! (`http::system_trust_agent_with`, ureq's platform
//! verifier). Nothing here is a mock verifier.
//!
//! What each leg proves, stated plainly:
//!
//! - Every platform, every run: a certificate from a CA the
//!   system does not trust is rejected, and the diagnostic
//!   says so without credentials. This also proves the agent
//!   never falls back to disabled verification.
//! - Linux, every run: the platform verifier loads the
//!   operating system store through rustls-native-certs,
//!   which honours `SSL_CERT_FILE` as that store's location.
//!   A child process whose store file holds only the test CA
//!   connects successfully, still rejects a second untrusted
//!   CA, and rejects a trusted-CA certificate issued for a
//!   different name. No machine store is touched.
//! - Windows and macOS, GitHub Actions runners only: the
//!   test CA is installed in the ephemeral runner's system
//!   store (CryptoAPI Root / the System keychain), the same
//!   child-process checks run against the real platform
//!   verifier, and the CA is removed again. The
//!   `GITHUB_ACTIONS` plus `RUNNER_ENVIRONMENT=github-hosted`
//!   gate is load-bearing: `GITHUB_ACTIONS` alone is also true
//!   on a self-hosted runner, and a developer, user or
//!   self-hosted machine must never have its trust store
//!   modified, so outside an ephemeral GitHub-hosted runner
//!   those legs report themselves skipped instead of
//!   pretending to cover the platform store.
//!
//! The trusted checks run in a child process (this test
//! binary re-executed) so the verifier is built fresh
//! against the store as installed, with no in-process cache
//! from the untrusted leg able to answer first.

use blindrss_core::http;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

const CHILD_ENV: &str = "BLINDRSS_SYSTEM_TRUST_CHILD";
const BODY: &str = "{\"version\":\"test\"}";

fn url(port: &str) -> String {
    format!("https://127.0.0.1:{port}/v1/me")
}

/// One GET through the Miniflux system-trust agent shape.
/// Errors come back as the user-facing diagnostic, so the
/// assertions cover the classification the app would show.
fn get(port: &str) -> Result<String, String> {
    let endpoint = url(port);
    let mut response = http::system_trust_agent_with(15, Some(5), true)
        .get(&endpoint)
        .header("X-Auth-Token", "test-api-key")
        .call()
        .map_err(|e| {
            http::connection_diagnostic("Miniflux", "GET /v1/me", &endpoint, "test-api-key", &e)
        })?;
    response
        .body_mut()
        .read_to_string()
        .map_err(|e| e.to_string())
}

fn ports(spec: &str) -> (String, String, String) {
    let mut parts = spec.split(',');
    let good = parts.next().expect("good port").to_string();
    let wrong_name = parts.next().expect("wrong-name port").to_string();
    let untrusted = parts.next().expect("untrusted port").to_string();
    (good, wrong_name, untrusted)
}

/// The child half: the store already trusts the test CA.
fn trusted_child(spec: &str) {
    let (good, wrong_name, untrusted) = ports(spec);
    assert_eq!(
        get(&good).expect("a locally trusted private CA must connect"),
        BODY
    );
    let error = get(&wrong_name).expect_err("a mismatched hostname must be rejected");
    assert!(
        error.contains("not valid for this hostname"),
        "hostname diagnostic misclassified the failure: {error}"
    );
    assert!(!error.contains("test-api-key"), "{error}");
    let error = get(&untrusted).expect_err("a second, untrusted CA must stay rejected");
    assert!(error.contains("certificate"), "{error}");
    assert!(!error.contains("test-api-key"), "{error}");
}

/// The current UTC year, enough to date test certificates
/// without a date crate. Leaf validity must stay inside
/// Apple's TLS rules (825 days at most, enforced even for a
/// locally trusted root: a ten-year leaf was rejected on the
/// macOS runner as "not standards compliant", -67901), so
/// leaves run from this January to the January after next.
fn current_year() -> i32 {
    let days = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() / 86_400)
        .unwrap_or(0) as i64;
    // Civil-from-days (Howard Hinnant's algorithm), year only.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    // The algorithm's year starts in March; January and
    // February belong to the next civil year.
    (if doy >= 306 { year + 1 } else { year }) as i32
}

struct Ca {
    cert: rcgen::Certificate,
    key: rcgen::KeyPair,
}

fn make_ca(name: &str) -> Ca {
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).expect("CA params");
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, name);
    params.key_usages = vec![
        rcgen::KeyUsagePurpose::KeyCertSign,
        rcgen::KeyUsagePurpose::CrlSign,
    ];
    params.not_before = rcgen::date_time_ymd(current_year() - 1, 1, 1);
    params.not_after = rcgen::date_time_ymd(current_year() + 10, 1, 1);
    let key = rcgen::KeyPair::generate().expect("CA key");
    let cert = params.self_signed(&key).expect("CA certificate");
    Ca { cert, key }
}

/// Serve `BODY` over TLS on a loopback port with a leaf for
/// `name` issued by `ca`. The thread outlives the test
/// process by design; failed handshakes (the rejection legs)
/// are expected and simply end that connection.
fn serve(ca: &Ca, name: &str) -> u16 {
    let mut params = rcgen::CertificateParams::new(vec![name.to_string()]).expect("leaf params");
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, name);
    params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    params.use_authority_key_identifier_extension = true;
    params.not_before = rcgen::date_time_ymd(current_year(), 1, 1);
    params.not_after = rcgen::date_time_ymd(current_year() + 2, 1, 1);
    let key = rcgen::KeyPair::generate().expect("leaf key");
    let leaf = params
        .signed_by(&key, &ca.cert, &ca.key)
        .expect("leaf certificate");
    // Explicit ring provider: ServerConfig::builder() is deprecated in
    // rustls 0.23.49; ring is the only provider the dev-dependency enables.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("TLS protocol versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![
                rustls::pki_types::CertificateDer::from(leaf.der().to_vec()),
                rustls::pki_types::CertificateDer::from(ca.cert.der().to_vec()),
            ],
            rustls::pki_types::PrivateKeyDer::Pkcs8(key.serialize_der().into()),
        )
        .expect("TLS server config");
    let config = Arc::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").expect("loopback listener");
    let port = listener.local_addr().expect("listener address").port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let config = config.clone();
            std::thread::spawn(move || {
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(15)));
                let Ok(mut conn) = rustls::ServerConnection::new(config) else {
                    return;
                };
                let mut tls = rustls::Stream::new(&mut conn, &mut stream);
                let mut request = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    match tls.read(&mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            request.extend_from_slice(&buf[..n]);
                            if request.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{BODY}",
                    BODY.len()
                );
                let _ = tls.write_all(response.as_bytes());
                let _ = tls.flush();
            });
        }
    });
    port
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blindrss-system-trust-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir.join(name)
}

fn run_child(spec: &str, extra_env: &[(&str, &std::ffi::OsStr)]) {
    let mut command = Command::new(std::env::current_exe().expect("test binary"));
    command
        .args([
            "system_trust_private_ca",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_ENV, spec);
    for (key, value) in extra_env {
        command.env(key, value);
    }
    let output = command.output().expect("child test process");
    assert!(
        output.status.success(),
        "trusted child checks failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn sha1_hex(der: &[u8]) -> String {
    use sha1::Digest;
    sha1::Sha1::digest(der)
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect()
}

/// Install the test CA in the ephemeral runner's system
/// store, returning the command that removes it again.
#[cfg(target_os = "windows")]
fn install_runner_ca(ca: &Ca) -> (String, Vec<String>) {
    let file = scratch("ca.cer");
    std::fs::write(&file, ca.cert.der()).expect("CA file");
    let status = Command::new("certutil")
        .args(["-addstore", "-f", "Root"])
        .arg(&file)
        .status()
        .expect("certutil");
    assert!(status.success(), "certutil -addstore Root failed");
    (
        "certutil".to_string(),
        vec![
            "-delstore".to_string(),
            "Root".to_string(),
            sha1_hex(ca.cert.der()),
        ],
    )
}

#[cfg(target_os = "macos")]
fn install_runner_ca(ca: &Ca) -> (String, Vec<String>) {
    let file = scratch("ca.pem");
    std::fs::write(&file, ca.cert.pem()).expect("CA file");
    let status = Command::new("sudo")
        .args([
            "security",
            "add-trusted-cert",
            "-d",
            "-r",
            "trustRoot",
            "-k",
            "/Library/Keychains/System.keychain",
        ])
        .arg(&file)
        .status()
        .expect("security add-trusted-cert");
    assert!(status.success(), "security add-trusted-cert failed");
    (
        "sudo".to_string(),
        vec![
            "security".to_string(),
            "delete-certificate".to_string(),
            "-Z".to_string(),
            sha1_hex(ca.cert.der()),
            "/Library/Keychains/System.keychain".to_string(),
        ],
    )
}

#[test]
fn system_trust_private_ca() {
    if let Ok(spec) = std::env::var(CHILD_ENV) {
        trusted_child(&spec);
        return;
    }
    let ca = make_ca("BlindRSS test private CA");
    let other = make_ca("BlindRSS test untrusted CA");
    let good = serve(&ca, "127.0.0.1");
    let wrong_name = serve(&ca, "rss.example.invalid");
    let untrusted = serve(&other, "127.0.0.1");
    let spec = format!("{good},{wrong_name},{untrusted}");

    // Before anything is trusted, both private CAs are
    // rejected as certificate failures on every platform.
    for port in [good, untrusted] {
        let error = get(&port.to_string()).expect_err("an untrusted CA must be rejected");
        assert!(error.contains("certificate"), "{error}");
        assert!(!error.contains("test-api-key"), "{error}");
    }

    #[cfg(target_os = "linux")]
    {
        // The store file the platform verifier reads, holding
        // only the test CA; no machine store is modified.
        let store = scratch("ca.pem");
        std::fs::write(&store, ca.cert.pem()).expect("store file");
        run_child(&spec, &[("SSL_CERT_FILE", store.as_os_str())]);
    }
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        if std::env::var("GITHUB_ACTIONS").as_deref() != Ok("true")
            || std::env::var("RUNNER_ENVIRONMENT").as_deref() != Ok("github-hosted")
        {
            eprintln!(
                "system_trust_private_ca: trusted-store leg skipped outside an \
                 ephemeral GitHub-hosted runner; a real or self-hosted machine's trust store \
                 is never modified by tests"
            );
            return;
        }
        let (program, remove) = install_runner_ca(&ca);
        let result = std::panic::catch_unwind(|| run_child(&spec, &[]));
        let status = Command::new(&program).args(&remove).status();
        assert!(
            matches!(status, Ok(s) if s.success()),
            "removing the test CA from the runner store failed: {status:?}"
        );
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        let _ = &spec;
        eprintln!("system_trust_private_ca: no trusted-store leg for this platform");
    }
}
