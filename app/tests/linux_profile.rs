#![cfg(target_os = "linux")]

use std::{fs, path::PathBuf, process::Command};

#[test]
fn first_linux_launch_uses_the_user_config_directory() {
    let scratch = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("blindrss-fresh-profile-{}", std::process::id()));
    fs::create_dir(&scratch).unwrap();
    let app = scratch.join("blindrss");
    let binary = env!("CARGO_BIN_EXE_blindrss");
    fs::hard_link(binary, &app).unwrap_or_else(|_| {
        fs::copy(binary, &app).unwrap();
    });
    let config_home = scratch.join("user");
    let output = Command::new(app)
        .env("XDG_CONFIG_HOME", &config_home)
        .env("XDG_RUNTIME_DIR", &scratch)
        .env_remove("BLINDRSS_CONFIG")
        .env_remove("BLINDRSS_DB")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .output()
        .unwrap();
    // The startup diagnostic is written before wx checks for a display.
    let log = fs::read_to_string(config_home.join("BlindRSS/blindrss.log"));
    fs::remove_dir_all(scratch).unwrap();
    assert!(
        log.is_ok_and(|text| text.contains("config=")),
        "startup did not write to the user profile: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
