//! wxdragon-sys 0.9.24 link gap (Linux, media-ctrl feature): when the build
//! machine has gstreamer-player-1.0, wx's GStreamer media backend calls
//! gst_player_* but the sys crate does not link it. Workspace builds unify media-ctrl into xtask's
//! wxdragon (via ship-shape), so its binaries need the link too; app/build.rs
//! does the same for blindrss. Remove when the sys crate links it itself.
fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux")
        && std::process::Command::new("pkg-config")
            .args(["--exists", "gstreamer-player-1.0"])
            .status()
            .is_ok_and(|s| s.success())
    {
        println!("cargo:rustc-link-lib=gstplayer-1.0");
    }
}
