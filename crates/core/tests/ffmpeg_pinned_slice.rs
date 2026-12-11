//! Pinned ffmpeg runtime downloads (0.1.144): the direct
//! Windows/Linux downloads are version-pinned BtbN builds,
//! SHA-256-verified before extraction, and staged so a bad
//! download never destroys an existing install.

use blindrss_core::dependency::{
    install_ffmpeg_zip_verified, linux_ffmpeg_download, sha256_hex, verify_ffmpeg_download,
    windows_ffmpeg_download,
};

fn unique_suffix() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    format!(
        "{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("blindrss-ffmpeg-pin-{tag}-{}", unique_suffix()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A zip shaped like the BtbN shared archive: the pair nested
/// under <version>/bin, DLLs beside them, LICENSE.txt at the
/// archive root level of the version folder.
fn btbn_like_zip() -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut zw = zip::ZipWriter::new(&mut buf);
        let opts = zip::write::SimpleFileOptions::default();
        for (path, body) in [
            ("ffmpeg-n9.1-win64/bin/ffmpeg.exe", &b"ffmpeg-bytes"[..]),
            ("ffmpeg-n9.1-win64/bin/ffprobe.exe", &b"ffprobe-bytes"[..]),
            ("ffmpeg-n9.1-win64/bin/avcodec.dll", &b"dll-bytes"[..]),
            ("ffmpeg-n9.1-win64/LICENSE.txt", &b"GPL text"[..]),
        ] {
            zw.start_file(path, opts).unwrap();
            std::io::Write::write_all(&mut zw, body).unwrap();
        }
        zw.finish().unwrap();
    }
    buf.into_inner()
}

/// Pad the archive past the install path's 1 MB truncation
/// floor without changing its zip structure validity: append
/// a zip comment-free tail is not possible, so store one large
/// extra file instead.
fn btbn_like_zip_large() -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut zw = zip::ZipWriter::new(&mut buf);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (path, body) in [
            ("ffmpeg-n9.1-win64/bin/ffmpeg.exe", &b"ffmpeg-bytes"[..]),
            ("ffmpeg-n9.1-win64/bin/ffprobe.exe", &b"ffprobe-bytes"[..]),
            ("ffmpeg-n9.1-win64/bin/avcodec.dll", &b"dll-bytes"[..]),
            ("ffmpeg-n9.1-win64/LICENSE.txt", &b"GPL text"[..]),
        ] {
            zw.start_file(path, opts).unwrap();
            std::io::Write::write_all(&mut zw, body).unwrap();
        }
        zw.start_file("ffmpeg-n9.1-win64/bin/big.dll", opts)
            .unwrap();
        std::io::Write::write_all(&mut zw, &vec![7u8; 1_100_000]).unwrap();
        zw.finish().unwrap();
    }
    buf.into_inner()
}

fn seed_existing_install(data: &std::path::Path) -> std::path::PathBuf {
    let bin = data
        .join("ffmpeg")
        .join("extract")
        .join("ffmpeg-old")
        .join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("ffmpeg.exe"), b"old ffmpeg").unwrap();
    std::fs::write(bin.join("ffprobe.exe"), b"old ffprobe").unwrap();
    std::fs::write(bin.join("keep.txt"), b"do not delete").unwrap();
    bin
}

#[test]
fn checksum_mismatch_is_refused_and_install_untouched() {
    let data = temp_dir("mismatch");
    let bin = seed_existing_install(&data);
    let zip = btbn_like_zip_large();
    let wrong = "0000000000000000000000000000000000000000000000000000000000000000";
    let err = install_ffmpeg_zip_verified(&zip, wrong, &data)
        .expect_err("a wrong pinned hash must refuse the download");
    assert!(err.contains("SHA-256"), "plain error expected: {err}");
    // The existing install is byte-for-byte where it was.
    assert_eq!(
        std::fs::read(bin.join("ffmpeg.exe")).unwrap(),
        b"old ffmpeg"
    );
    assert_eq!(
        std::fs::read(bin.join("ffprobe.exe")).unwrap(),
        b"old ffprobe"
    );
    assert_eq!(
        std::fs::read(bin.join("keep.txt")).unwrap(),
        b"do not delete"
    );
    // Nothing was staged or extracted anywhere under ffmpeg/.
    assert!(!data.join("ffmpeg").join("staging").exists());
    let names: Vec<String> = std::fs::read_dir(data.join("ffmpeg"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["extract".to_string()]);
    let _ = std::fs::remove_dir_all(&data);
}

#[test]
fn verified_zip_installs_pair_dlls_and_license() {
    let data = temp_dir("ok");
    seed_existing_install(&data);
    let zip = btbn_like_zip_large();
    let sha = sha256_hex(&zip);
    let bin = install_ffmpeg_zip_verified(&zip, &sha, &data).expect("verified install succeeds");
    assert_eq!(
        std::fs::read(bin.join("ffmpeg.exe")).unwrap(),
        b"ffmpeg-bytes"
    );
    assert_eq!(
        std::fs::read(bin.join("ffprobe.exe")).unwrap(),
        b"ffprobe-bytes"
    );
    assert!(
        bin.join("avcodec.dll").is_file(),
        "shared DLLs land beside the binaries"
    );
    assert_eq!(
        std::fs::read(bin.join("LICENSE.txt")).unwrap(),
        b"GPL text",
        "LICENSE.txt is kept beside the binaries"
    );
    // The old install was replaced only after the new one staged.
    assert!(!data.join("ffmpeg").join("staging").exists());
    assert!(!bin.join("keep.txt").exists());
    let _ = std::fs::remove_dir_all(&data);
}

#[test]
fn verify_accepts_only_the_pinned_hash() {
    let bytes = b"archive bytes";
    assert!(verify_ffmpeg_download(bytes, &sha256_hex(bytes)).is_ok());
    assert!(verify_ffmpeg_download(bytes, &sha256_hex(b"other bytes")).is_err());
    assert!(verify_ffmpeg_download(bytes, "not-a-hash").is_err());
}

#[test]
fn linux_arch_mapping_uses_matching_pinned_builds() {
    let (url, sha) = linux_ffmpeg_download("x86_64").expect("x86_64 has a pinned build");
    assert!(url.contains("linux64-gpl-shared"), "{url}");
    assert!(url.contains("autobuild-2026-11-30-12-45"), "{url}");
    assert_eq!(sha.len(), 64);
    let (url, sha) = linux_ffmpeg_download("aarch64").expect("aarch64 has a pinned build");
    assert!(url.contains("linuxarm64-gpl-shared"), "{url}");
    assert_eq!(sha.len(), 64);
    // Anything else gets no build at all, never a wrong-arch one.
    for arch in ["arm", "riscv64", "i686", "ppc64le", ""] {
        assert!(linux_ffmpeg_download(arch).is_none(), "{arch}");
    }
}

#[test]
fn windows_download_is_the_pinned_shared_build() {
    let (url, sha) = windows_ffmpeg_download();
    assert!(url.contains("autobuild-2026-11-30-12-45"), "{url}");
    assert!(
        url.ends_with("ffmpeg-n9.1-7-gb19b76de55-win64-gpl-shared-9.1.zip"),
        "{url}"
    );
    assert_eq!(
        sha, "65b78c3dd8e2885e1ac98f8ff39ae04fde4d88e9373fe30f24b87a4644ff3df4",
        "hash must match the tag's checksums.sha256"
    );
}

#[test]
fn small_archive_still_rejected_as_truncated() {
    // A structurally fine zip under the truncation floor is
    // refused even with a matching hash, and nothing installs.
    let data = temp_dir("small");
    let zip = btbn_like_zip();
    assert!(zip.len() < 1_000_000);
    let sha = sha256_hex(&zip);
    assert!(install_ffmpeg_zip_verified(&zip, &sha, &data).is_err());
    assert!(!data.join("ffmpeg").join("extract").exists());
    let _ = std::fs::remove_dir_all(&data);
}
