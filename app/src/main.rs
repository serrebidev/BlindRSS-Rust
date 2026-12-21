// No console window beside the app on Windows release builds;
// debug builds keep the console for development output (and
// the --blindrss-runtime-self-test diagnostics). Same line
// as BlindRadio and Blind Designer.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! BlindRSS (Rust) — main window over the existing Python database.
//! Slice 2: Refresh All (worker-thread fetch, main-thread store),
//! feed filtering via the tree, mark-read on open.
//! Screen-reader behaviour is NOT yet verified (manual NVDA/JAWS pass
//! is a Stage 0/6 acceptance item); layout follows BlindFB's proven
//! patterns: sizer-based, labelled controls, status bar announcements.

#[cfg(target_os = "linux")]
mod a11y_tree;
mod article_window;
mod casting;
mod dialogs;
mod help;
mod hotkey;
mod keys;
#[cfg(target_os = "linux")]
mod linux_tray;
mod media_backend;
mod msaa_names;
mod player;
mod rich_view;
mod settings;
mod startup;
mod update;

use blindrss_core::{Article, Db, Feed};
use patois::t;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use wxdragon::event::webview_events::WebViewEvents;
use wxdragon::event::window_events::WindowEvents;
use wxdragon::prelude::*;
// GTK screen readers cannot read wxTreeCtrl; see a11y_tree.
#[cfg(target_os = "linux")]
use crate::a11y_tree::{TreeCtrl, TreeItemId};
use wxdragon::widgets::webview::{WebView, WebViewBackend, WebViewUserScriptInjectionTime};

fn home_dir() -> PathBuf {
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

/// Per-user data directory, mirroring Python's `_user_data_dir`:
/// Windows %APPDATA%\BlindRSS, macOS ~/Library/Application
/// Support/BlindRSS, Linux $XDG_CONFIG_HOME/BlindRSS (or ~/.config).
fn user_data_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        std::env::var("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| home_dir().join("AppData").join("Roaming"))
            .join("BlindRSS")
    }
    #[cfg(target_os = "macos")]
    {
        home_dir()
            .join("Library")
            .join("Application Support")
            .join("BlindRSS")
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        std::env::var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| home_dir().join(".config"))
            .join("BlindRSS")
    }
}

/// The folder the executable runs from (Python's APP_DIR).
fn app_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Folders that may hold bundled resources (locale/,
/// sounds/, docs/), best first: the executable's own folder
/// (the flat release layout), then — when the executable
/// runs from inside a macOS .app bundle
/// (`Contents/MacOS/blindrss`, Audit 8 B14) — the bundle's
/// `Contents/Resources`, which is where the bundle builder
/// places them.
pub(crate) fn resource_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        dirs.push(dir.to_path_buf());
        if dir.file_name().is_some_and(|n| n == "MacOS")
            && let Some(contents) = dir.parent()
            && contents.file_name().is_some_and(|n| n == "Contents")
        {
            dirs.push(contents.join("Resources"));
        }
    }
    dirs
}

/// True when running from an MSIX package, which is how the Microsoft
/// Store installs BlindRSS. Its app folder is read-only, its registry
/// writes are private to the package, and the Store delivers updates.
pub(crate) fn store_install() -> bool {
    #[cfg(target_os = "windows")]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentPackageFullName(length: *mut u32, name: *mut u16) -> i32;
        }
        const ERROR_INSUFFICIENT_BUFFER: i32 = 122;
        let mut length = 0;
        // SAFETY: a zero length with a null buffer only asks for the size.
        let result = unsafe { GetCurrentPackageFullName(&mut length, std::ptr::null_mut()) };
        result == ERROR_INSUFFICIENT_BUFFER
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// True for a Windows install whose app folder is read-only: the
/// Program Files distribution (Python's `is_windows_installed_build`,
/// the `.windows-installed` marker beside the executable) or a
/// Microsoft Store package. The Rust binary is always a built
/// executable, so `sys.frozen` has no separate counterpart.
fn windows_installed_build() -> bool {
    #[cfg(target_os = "windows")]
    {
        store_install() || app_dir().join(".windows-installed").is_file()
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// Resolve the data directory the way Python's ConfigManager does
/// (`core/config.py::_resolve_config_path`): installed Windows
/// builds always use user data; when config.json exists in both
/// locations the newer one wins; a single existing config wins;
/// otherwise the platform default (user data on installed Windows
/// builds, Linux and macOS, the app folder elsewhere). Installed Windows
/// builds first seed the user location from a legacy app-folder
/// config (Python's `_prepare_windows_installed_data`).
fn data_dir() -> PathBuf {
    let user_config = user_data_dir().join("config.json");
    let app_config = app_dir().join("config.json");
    if windows_installed_build() {
        blindrss_core::config::copy_file_if_missing(&app_config, &user_config);
    }
    let default_is_user =
        windows_installed_build() || cfg!(any(target_os = "linux", target_os = "macos"));
    let resolved = blindrss_core::config::resolve_config_path(
        &user_config,
        &app_config,
        windows_installed_build(),
        default_is_user,
    );
    resolved
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(user_data_dir)
}

fn config_path() -> PathBuf {
    std::env::var("BLINDRSS_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|_| data_dir().join("config.json"))
}

/// Native search-panel traversal needs an explicit exit across the splitter.
fn search_leaves_panel(
    code: i32,
    mods: blindrss_core::shortcuts::KeyModifiers,
    edit_focused: bool,
    button_focused: bool,
) -> bool {
    !(mods.ctrl || mods.alt || mods.cmd)
        && (edit_focused || button_focused)
        && (code == 27
            || (code == 9 && ((mods.shift && edit_focused) || (!mods.shift && button_focused))))
}

/// Map a stored `last_selected_feed` value (shared Python format,
/// Audit 8 G20) to the startup state: the Rust tree selection and
/// the read filter. Favorites and Deleted both have real tree
/// nodes (Audit 8 G06; Forgejo #6), so a stored `deleted:all` —
/// including one migrated from Python — restores onto the
/// Deleted Articles node like any other built-in view.
fn restored_view_state(raw: &str) -> (Option<String>, u8) {
    let view = blindrss_core::config::decode_remembered_view(raw);
    (
        view.view_id.as_deref().map(|s| s.to_string()),
        view.read_filter,
    )
}

/// The shared-format value to store for a tree selection (Audit 8
/// G20): the inverse of [`restored_view_state`]'s decode, via
/// core's Python-compatible encoder.
fn remembered_view_value(selected: Option<&str>, read_filter: u8) -> String {
    blindrss_core::config::encode_remembered_view(selected, read_filter)
}

/// Subscribe worker body (Audit 8 F01/D22): resolve, insert and
/// store a new feed on the calling (worker) thread, through its
/// own DB connection. Returns the created feed row.
fn subscribe_on_worker(url: &str, category: Option<&str>) -> Result<Feed, String> {
    let db = Db::open(&db_path()).map_err(|e| format!("Database: {e}"))?;
    let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
    blindrss_core::refresh::subscribe_url(
        &db,
        url,
        category,
        cfg.get_str("delete_behavior", "deleted"),
        article_retention_cutoff().as_deref(),
    )
}

/// The ONE provider-aware subscribe action (Audit 8 G09 +
/// F05): Add Feed, Feed Search, Video Search and Detect
/// Feeds on Page all subscribe through here. A hosted
/// provider subscribes on the server (its result lands as
/// a ProviderAction, whose drain reloads the cache from
/// the DB and runs the post-sync side effects, so the
/// subscription persists remotely); the local provider
/// resolves and stores on a worker through
/// `subscribe_on_worker`.
fn spawn_subscribe(tx: &std::sync::mpsc::Sender<RefreshMsg>, url: &str, category: Option<String>) {
    let url = url.to_string();
    let tx = tx.clone();
    let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
    if blindrss_core::provider::active_name(&cfg) != "local" {
        std::thread::spawn(move || {
            let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
            let provider = blindrss_core::provider::get_provider(&cfg, db_path());
            // The dialog's category files the server-side
            // subscription too (Python's add_feed(url, category));
            // "" is the Uncategorized identity.
            let category = category.filter(|c| !c.trim().is_empty());
            let _ = tx.send(RefreshMsg::ProviderAction(
                provider.add_feed(&url, category.as_deref()),
            ));
        });
        return;
    }
    std::thread::spawn(move || {
        // "" is the Uncategorized identity; the stored
        // form is no category (NULL), as before.
        let category = category.filter(|c| !c.trim().is_empty());
        let result = subscribe_on_worker(&url, category.as_deref());
        let _ = tx.send(RefreshMsg::Added(url, result, category));
    });
}

/// The retention boundary ingestion must not insert past (Python
/// issue #106): the `YYYY-MM-DD` cutoff for the configured
/// `article_retention`, or None when retention is unlimited.
fn article_retention_cutoff() -> Option<String> {
    let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
    blindrss_core::retention::retention_cutoff_date(blindrss_core::retention::retention_days(
        cfg.get_str("article_retention", "unlimited"),
    ))
}

/// Debug-mode diagnostics state (Audit 8 S18): the rotating
/// log + the secret values its redactor scrubs, installed by
/// diag_init when (and only when) config `debug_mode` is on.
static DIAG_LOG: std::sync::Mutex<Option<blindrss_core::diagnostics::RotatingLog>> =
    std::sync::Mutex::new(None);
static DIAG_SECRETS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Install the debug diagnostics (Python main.py's debug
/// mode): the rotating blindrss.log (5 MiB, three backups)
/// with secret redaction, and on Windows the console window
/// Python allocates. Called once at the very start of main;
/// with debug mode off it does nothing at all — no file, no
/// console, no extra writes.
fn diag_init() {
    let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
    if !cfg.get_bool("debug_mode", false) {
        return;
    }
    #[cfg(windows)]
    show_debug_console();
    let path = data_dir().join("blindrss.log");
    if let Ok(log) = blindrss_core::diagnostics::RotatingLog::open(&path) {
        if let Ok(mut slot) = DIAG_LOG.lock() {
            *slot = Some(log);
        }
        if let Ok(mut secrets) = DIAG_SECRETS.lock() {
            *secrets = blindrss_core::diagnostics::secrets_from_config(&cfg);
        }
        log_line(&format!("Debug logging to {}", path.display()));
    }
}

/// Windows only (Python main.py:109): when debug mode is on
/// and no console window exists, allocate one and point the
/// standard handles at it (the Win32 equivalent of Python's
/// CONOUT$/CONIN$ rebinding). Raw API loading follows the
/// house pattern (hotkey.rs) — no extra dependency.
#[cfg(windows)]
fn show_debug_console() {
    use std::os::raw::{c_char, c_void};
    // Signatures match the house declarations in hotkey.rs
    // exactly: a second declaration of the same symbol with
    // a different signature is a hard error on Windows.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryA(name: *const u8) -> usize;
        fn GetProcAddress(module: usize, name: *const u8) -> usize;
    }
    unsafe {
        let module = LoadLibraryA(c"kernel32.dll".as_ptr() as *const u8);
        if module == 0 {
            return;
        }
        type GetConsoleWindowFn = unsafe extern "system" fn() -> *mut c_void;
        type AllocConsoleFn = unsafe extern "system" fn() -> i32;
        type CreateFileFn = unsafe extern "system" fn(
            *const c_char,
            u32,
            u32,
            *mut c_void,
            u32,
            u32,
            *mut c_void,
        ) -> *mut c_void;
        type SetStdHandleFn = unsafe extern "system" fn(u32, *mut c_void) -> i32;
        let resolve = |name: &std::ffi::CStr| GetProcAddress(module, name.as_ptr() as *const u8);
        fn as_fn<T>(addr: usize) -> Option<T> {
            if addr == 0 {
                None
            } else {
                Some(unsafe { std::mem::transmute_copy(&addr) })
            }
        }
        let get_console: Option<GetConsoleWindowFn> = as_fn(resolve(c"GetConsoleWindow"));
        let alloc: Option<AllocConsoleFn> = as_fn(resolve(c"AllocConsole"));
        let create_file: Option<CreateFileFn> = as_fn(resolve(c"CreateFileA"));
        let set_std: Option<SetStdHandleFn> = as_fn(resolve(c"SetStdHandle"));
        let (Some(get_console), Some(alloc), Some(create_file), Some(set_std)) =
            (get_console, alloc, create_file, set_std)
        else {
            return;
        };
        if !get_console().is_null() {
            return; // A console already exists.
        }
        if alloc() == 0 {
            return;
        }
        const GENERIC_READ: u32 = 0x8000_0000;
        const GENERIC_WRITE: u32 = 0x4000_0000;
        const OPEN_EXISTING: u32 = 3;
        const STD_INPUT: u32 = 0xFFFF_FFF6; // -10
        const STD_OUTPUT: u32 = 0xFFFF_FFF5; // -11
        const STD_ERROR: u32 = 0xFFFF_FFF4; // -12
        let out = create_file(
            c"CONOUT$".as_ptr(),
            GENERIC_WRITE,
            0,
            std::ptr::null_mut(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        );
        if !out.is_null() && out as isize != -1 {
            set_std(STD_OUTPUT, out);
            set_std(STD_ERROR, out);
        }
        let input = create_file(
            c"CONIN$".as_ptr(),
            GENERIC_READ,
            0,
            std::ptr::null_mut(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        );
        if !input.is_null() && input as isize != -1 {
            set_std(STD_INPUT, input);
        }
    }
}

/// Append one line to blindrss.log in the data dir (startup and
/// panic diagnostics, the BlindFB startup.log pattern). Never fails
/// the caller. When debug mode installed the rotating log
/// (diag_init), the line goes through it REDACTED (Audit 8
/// S18: the diagnostics path itself never carries secrets);
/// disabled mode keeps the plain startup/panic append and
/// writes nothing extra.
fn log_line(msg: &str) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut slot) = DIAG_LOG.lock()
        && let Some(log) = slot.as_mut()
    {
        let secrets = DIAG_SECRETS.lock().map(|s| s.clone()).unwrap_or_default();
        let secret_refs: Vec<&str> = secrets.iter().map(|s| s.as_str()).collect();
        let clean = blindrss_core::diagnostics::redact_line(msg, &secret_refs);
        let _ = log.write_line(&format!("[{secs}] {clean}"));
        return;
    }
    let path = data_dir().join("blindrss.log");
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        use std::io::Write;
        let _ = writeln!(f, "[{secs}] {msg}");
    }
}

/// Best-effort remote read-state propagation for hosted-provider
/// articles (Python providers push mark_read/mark_unread to the
/// server the same way). Runs on a worker thread; failures are
/// silent because the local state is already correct.
/// Full-text arbitration (PARITY 7.6): when the active
/// provider is Miniflux and the article is one of its entries,
/// the server's fetch-content result competes with the local
/// cascade outcome; the more complete text wins. Runs on the
/// full-text worker thread.
/// Automatic translation inside the full-text worker
/// (Python's worker-side `_translate_rendered_text_if_enabled`,
/// Audit 8 O07): when a translation runtime config exists,
/// the extracted text is translated before it is cached or
/// shown; any failure keeps the original text, so a blank or
/// failing translation never replaces the article.
fn auto_translate_text(text: String) -> String {
    if text.trim().is_empty() {
        return text;
    }
    let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
    let Some(settings) = blindrss_core::translate::settings_from_config(&cfg) else {
        return text;
    };
    match blindrss_core::translate::translate_text(&cfg, &text, &settings.target_language) {
        Ok(translated) if !translated.trim().is_empty() => translated,
        _ => text,
    }
}

fn arbitrate_full_text(
    outcome: blindrss_core::extract::ExtractOutcome,
    article_id: &str,
    article_url: &str,
) -> blindrss_core::extract::ExtractOutcome {
    use blindrss_core::extract::ExtractOutcome as EO;
    let Some(entry) = article_id
        .strip_prefix("miniflux-entry:")
        .and_then(|s| s.parse::<i64>().ok())
    else {
        return outcome;
    };
    let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
    if blindrss_core::provider::active_name(&cfg) != "miniflux" {
        return outcome;
    }
    let (url, key) = (
        cfg.raw()
            .get("providers")
            .and_then(|p| p.get("miniflux"))
            .and_then(|s| s.get("url"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        cfg.raw()
            .get("providers")
            .and_then(|p| p.get("miniflux"))
            .and_then(|s| s.get("api_key"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
    );
    if url.is_empty() || key.is_empty() {
        return outcome;
    }
    let Ok(html) =
        blindrss_core::providers::MinifluxClient::new(&url, &key).fetch_content_remote(entry)
    else {
        return outcome;
    };
    let remote_text = blindrss_core::extract::article_body_to_text(
        &html,
        article_url,
        cfg.get_bool("show_image_alt", false),
    );
    // The server scrape is extraction output, so it runs the
    // same site postprocess as the local cascade before the
    // length comparison: page chrome must count toward
    // neither "more complete" nor the adopted text
    // (MacRumors footer/rail surviving arbitration,
    // Brandon's report, 2026-11-09).
    let remote_text =
        blindrss_core::postprocess::postprocess_extracted_text(&remote_text, article_url, "");
    let local_len = match &outcome {
        EO::Article { text, .. } => text.chars().count(),
        _ => 0,
    };
    if remote_text.chars().count() > local_len {
        EO::Article {
            title: String::new(),
            text: remote_text,
            source: "miniflux",
        }
    } else {
        outcome
    }
}

/// Cast one resolved stream to one device, dispatching on
/// its protocol. Non-Cast devices receive the stream through
/// the local proxy (they cannot take resolver URLs or local
/// paths); Chromecast takes the URL directly.
/// The running AirPlay cast's stop flag (RAOP streams FROM
/// this app, unlike the other protocols, so it needs an
/// explicit stop).
static RAOP_STOP: std::sync::OnceLock<
    std::sync::Mutex<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>>,
> = std::sync::OnceLock::new();

fn raop_stop_registry()
-> &'static std::sync::Mutex<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>> {
    RAOP_STOP.get_or_init(|| std::sync::Mutex::new(None))
}

pub(crate) fn playback_headers_for(
    article: &Article,
    media_url: &str,
    path: &std::path::Path,
) -> Vec<(String, String)> {
    let channel = Db::open(path)
        .ok()
        .and_then(|db| db.feed_settings(&article.feed_id).ok())
        .unwrap_or_default();
    let cookies = blindrss_core::cookies::load_jar_beside(&config_path());
    blindrss_core::http_headers::playback_headers(
        &channel,
        media_url,
        &article.url,
        article.media_url.as_deref().unwrap_or(&article.url),
        &cookies,
    )
}

/// Python `_default_download_dir` (core/config.py): an
/// installed Windows build downloads into
/// `<Downloads>/BlindRSS`; every other layout uses the app
/// folder's `podcasts` directory.
fn default_download_dir() -> PathBuf {
    if windows_installed_build() {
        home_dir().join("Downloads").join("BlindRSS")
    } else {
        app_dir().join("podcasts")
    }
}

/// The download root (Python `_download_dir_for_article`'s
/// root): the configured `download_path`, else the default.
pub(crate) fn download_root(cfg: &blindrss_core::config::Config) -> PathBuf {
    let configured = cfg.get_str("download_path", "");
    if configured.trim().is_empty() {
        default_download_dir()
    } else {
        PathBuf::from(configured)
    }
}

/// The configured download retention in seconds (None =
/// unlimited), via core's stable-identifier policy.
pub(crate) fn download_retention_seconds(cfg: &blindrss_core::config::Config) -> Option<i64> {
    blindrss_core::retention::retention_days(cfg.get_str("download_retention", "unlimited"))
        .map(|days| days * 86_400)
}

/// The on-disk file for an article, if any: the
/// `downloaded_media` index first, then the legacy scan of
/// the download folders (Audit 8 Task 22, M19 — files Python
/// or an older build wrote before the index tracked them).
pub(crate) fn downloaded_path_for(
    cfg: &blindrss_core::config::Config,
    article: &Article,
) -> Option<PathBuf> {
    blindrss_core::download::downloaded_media_path_or_legacy(cfg, article, &download_root(cfg))
}

/// The play-cache step (youtube_play_via_download): when a
/// YouTube stream was resolved through yt-dlp and the cache
/// is enabled, download the audio once and play the file.
/// Any failure keeps the streamed URL.
fn maybe_cache_youtube(article: &Article, stream_url: &str, via_ytdlp: bool) -> String {
    if !via_ytdlp {
        return stream_url.to_string();
    }
    let is_youtube = article.url.contains("youtube.com") || article.url.contains("youtu.be");
    if !is_youtube {
        return stream_url.to_string();
    }
    let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
    if !cfg.get_bool("youtube_play_via_download", false) {
        return stream_url.to_string();
    }
    let configured_dir = cfg.get_str("youtube_play_cache_dir", "");
    let dir = blindrss_core::play_cache::cache_dir(
        if configured_dir.trim().is_empty() {
            None
        } else {
            Some(std::path::Path::new(configured_dir))
        },
        &data_dir(),
    );
    let max_mb = cfg.get_i64("youtube_play_cache_max_mb", 500);
    match blindrss_core::play_cache::fetch_youtube_audio(&article.url, &dir, max_mb) {
        Ok(path) => path.to_string_lossy().to_string(),
        Err(_) => stream_url.to_string(),
    }
}

/// The video id of a recommendation article id
/// ("youtube-account:recommendations:<account>:<video_id>").
fn recommendation_video_id(article_id: &str) -> Option<&str> {
    article_id
        .strip_prefix(blindrss_core::youtube_account::RECOMMENDATIONS_FEED_ID)?
        .strip_prefix(':')?
        .split_once(':')
        .map(|(_, video)| video)
}

/// Read/favorite writes route to the recommendations table for
/// virtual-feed articles (their ids are not in `articles`).
/// Read state is SHARED with the local feed article for the
/// same video (Audit 8 D17, Python's v2.5.8 twin rule): marking
/// either copy marks the other. The twin rule is local-provider
/// only — hosted account article state is never merged.
pub(crate) fn mark_article_read(
    db: &blindrss_core::db::Db,
    article: &blindrss_core::db::Article,
    read: bool,
) {
    let is_rec = article.feed_id == blindrss_core::youtube_account::RECOMMENDATIONS_FEED_ID;
    if is_rec {
        let _ = db.set_recommendation_state(&article.id, Some(read), None);
    } else {
        let _ = db.mark_read(&article.id, read);
    }
    let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
    if blindrss_core::provider::active_name(&cfg) != "local" {
        return;
    }
    if is_rec {
        if let Some(video_id) = recommendation_video_id(&article.id) {
            let _ = db.mark_read(&format!("yt:video:{video_id}"), read);
        }
    } else if let Some(video_id) = article.id.strip_prefix("yt:video:") {
        let token = cfg.get_str("youtube_account_refresh_token", "");
        let account = blindrss_core::youtube_account::account_key(token);
        if !account.is_empty() {
            let rec_id = format!(
                "{}:{account}:{video_id}",
                blindrss_core::youtube_account::RECOMMENDATIONS_FEED_ID
            );
            let _ = db.set_recommendation_state(&rec_id, Some(read), None);
        }
    }
}

/// Mark the currently selected article read and opened —
/// Python's two mark triggers are the reader gaining focus
/// (`on_content_focus`) and activation (`on_article_activate`);
/// list selection alone only previews (Audit 8 G01). Opened is
/// recorded unconditionally (it backs the Smart Folders
/// "opened" criterion); read only flips when the article was
/// unread. Returns the article when its read state changed,
/// so the caller can propagate to a hosted provider after
/// releasing the state borrow.
fn mark_selected_read_opened(st: &mut State, frame: &Frame) -> Option<Article> {
    // Deleted view: the row is a tombstone snapshot, not a live
    // article — reading it here must not mark anything (the
    // snapshot keeps its deletion-time read state until a
    // restore makes it live again).
    if state_is_deleted_view(st) {
        return None;
    }
    let idx = st.selected_article?;
    let a = st.articles.get(idx)?.clone();
    if let Some(db) = st.db.as_ref() {
        let _ = db.mark_opened(&a.id);
    }
    if a.is_read {
        return None;
    }
    if let Some(db) = st.db.as_ref() {
        mark_article_read(db, &a, true);
    }
    if let Some(slot) = st.articles.get_mut(idx) {
        slot.is_read = true;
    }
    frame.set_status_text(
        &t("Read: {title}").replace("{title}", &a.title.to_string()),
        0,
    );
    Some(a)
}

pub(crate) fn mark_article_favorite(
    db: &blindrss_core::db::Db,
    article: &blindrss_core::db::Article,
    favorite: bool,
) {
    if article.feed_id == blindrss_core::youtube_account::RECOMMENDATIONS_FEED_ID {
        let _ = db.set_recommendation_state(&article.id, None, Some(favorite));
    } else {
        let _ = db.set_favorite(&article.id, favorite);
    }
}

/// Build the GReader client for the ACTIVE hosted account
/// (theoldreader / bazqux / inoreader), or None when another
/// provider is active or its credentials are unset. Mirrors
/// the client construction in propagate_read_state.
fn active_greader_client(
    cfg: &blindrss_core::config::Config,
) -> Option<blindrss_core::providers::GReaderClient> {
    use blindrss_core::providers::{GReaderClient, GReaderService};
    let providers = cfg.raw().get("providers")?;
    let get = |obj: &serde_json::Value, key: &str| -> String {
        obj.get(key)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    match blindrss_core::provider::active_name(cfg).as_str() {
        "theoldreader" | "bazqux" => {
            let key = blindrss_core::provider::active_name(cfg);
            let service = if key == "bazqux" {
                GReaderService::BazQux
            } else {
                GReaderService::TheOldReader
            };
            let section = providers.get(&key)?;
            let (email, password) = (get(section, "email"), get(section, "password"));
            if email.is_empty() || password.is_empty() {
                return None;
            }
            Some(GReaderClient::new(service, &email, &password))
        }
        "inoreader" => {
            let section = providers.get("inoreader")?;
            let token = get(section, "token");
            if token.is_empty() {
                return None;
            }
            Some(GReaderClient::with_oauth(GReaderService::Inoreader, &token))
        }
        _ => None,
    }
}

/// Mirror a category rename/delete to the hosted server when a
/// hosted provider is active (Python's provider methods):
/// Miniflux renames/deletes its server category, the GReader
/// family renames/disables the label. A refusal surfaces as a
/// status note rather than a phantom local-only success.
fn mirror_hosted_category(
    tx: &std::sync::mpsc::Sender<RefreshMsg>,
    rename: Option<(String, String)>,
    delete: Option<String>,
) {
    let tx = tx.clone();
    std::thread::spawn(move || {
        let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
        // GReader family: labels are the categories.
        if let Some(client) = active_greader_client(&cfg) {
            let (label, result) = if let Some((old, new)) = &rename {
                (old.clone(), client.rename_label_remote(old, new))
            } else if let Some(title) = &delete {
                (title.clone(), client.disable_label_remote(title))
            } else {
                return;
            };
            if let Err(e) = result {
                let _ = tx.send(RefreshMsg::StatusNote(format!(
                    "Category {label} sync failed: {e}"
                )));
            }
            return;
        }
        if blindrss_core::provider::active_name(&cfg) != "miniflux" {
            return;
        }
        let get = |key: &str| -> String {
            cfg.raw()
                .get("providers")
                .and_then(|p| p.get("miniflux"))
                .and_then(|s| s.get(key))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        let (url, key) = (get("url"), get("api_key"));
        if url.is_empty() || key.is_empty() {
            return;
        }
        let client = blindrss_core::providers::MinifluxClient::new(&url, &key);
        let (label, result) = if let Some((old, new)) = &rename {
            (old.clone(), client.rename_category_remote(old, new))
        } else if let Some(title) = &delete {
            (title.clone(), client.delete_category_remote(title))
        } else {
            return;
        };
        match result {
            Ok(true) => {}
            Ok(false) => {
                let _ = tx.send(RefreshMsg::StatusNote(format!(
                    "Miniflux: category {label} was not changed on the server"
                )));
            }
            Err(e) => {
                let _ = tx.send(RefreshMsg::StatusNote(format!(
                    "Miniflux category sync failed: {e}"
                )));
            }
        }
    });
}

/// Mirror a category creation to Miniflux when it is the
/// active provider: Miniflux categories are flat, so only the
/// leaf of the local path is created (Python's add_category
/// ignores the parent the same way). The GReader family needs
/// no call — Python's add_category there is a no-op because
/// labels come into existence when a feed is assigned one
/// (see act_set_cat / push_feed_update).
fn mirror_hosted_category_create(tx: &std::sync::mpsc::Sender<RefreshMsg>, full_path: String) {
    let tx = tx.clone();
    std::thread::spawn(move || {
        let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
        if blindrss_core::provider::active_name(&cfg) != "miniflux" {
            return;
        }
        let get = |key: &str| -> String {
            cfg.raw()
                .get("providers")
                .and_then(|p| p.get("miniflux"))
                .and_then(|s| s.get(key))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        let (url, key) = (get("url"), get("api_key"));
        if url.is_empty() || key.is_empty() {
            return;
        }
        let leaf = blindrss_core::category_display_leaf(full_path.trim());
        if leaf.is_empty() {
            return;
        }
        if let Err(e) =
            blindrss_core::providers::MinifluxClient::new(&url, &key).create_category_remote(&leaf)
        {
            let _ = tx.send(RefreshMsg::StatusNote(format!(
                "Miniflux category sync failed: {e}"
            )));
        }
    });
}

/// Push a feed edit (properties dialog, Edit Feed, Set Feed
/// Category) through the active hosted provider on a worker:
/// provider.update_feed does the remote edit first and then
/// re-applies the cache writes the GUI already made, so the
/// re-apply is idempotent. A remote failure arrives as a
/// ProviderAction error and surfaces in the status bar.
/// `before` is the pre-edit snapshot — the GReader path needs
/// its category to remove the old label. Only changed fields
/// are passed (None = unchanged); a category of Some("") means
/// the category was cleared.
fn push_feed_update(
    tx: &std::sync::mpsc::Sender<RefreshMsg>,
    before: blindrss_core::Feed,
    title: Option<String>,
    url: Option<String>,
    category: Option<String>,
) {
    if title.is_none() && url.is_none() && category.is_none() {
        return;
    }
    let tx = tx.clone();
    std::thread::spawn(move || {
        let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
        if blindrss_core::provider::active_name(&cfg) == "local" {
            return;
        }
        let provider = blindrss_core::provider::get_provider(&cfg, db_path());
        let result = provider
            .update_feed(
                &before,
                title.as_deref(),
                url.as_deref(),
                category.as_deref(),
            )
            .map(|_| format!("Feed {} updated on the server", before.title));
        let _ = tx.send(RefreshMsg::ProviderAction(result));
    });
}

pub(crate) fn propagate_read_state(article: &blindrss_core::db::Article, read: bool) {
    // Recommendations are local-only state.
    if article.feed_id == blindrss_core::youtube_account::RECOMMENDATIONS_FEED_ID {
        return;
    }
    let article = article.clone();
    std::thread::spawn(move || {
        let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
        let Some(providers) = cfg.raw().get("providers").cloned() else {
            return;
        };
        let get = |obj: &serde_json::Value, key: &str| -> String {
            obj.get(key)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        if article.feed_id.starts_with("miniflux:")
            && blindrss_core::provider::active_name(&cfg) == "miniflux"
        {
            if let Some(section) = providers.get("miniflux") {
                let (url, key) = (get(section, "url"), get(section, "api_key"));
                if let Some(entry) = article
                    .id
                    .strip_prefix("miniflux-entry:")
                    .and_then(|s| s.parse::<i64>().ok())
                    && !url.is_empty()
                    && !key.is_empty()
                {
                    let status = if read { "read" } else { "unread" };
                    let _ = blindrss_core::providers::MinifluxClient::new(&url, &key)
                        .set_status_remote(&[entry], status);
                }
            }
            return;
        }
        if article.feed_id.starts_with("feed/") {
            use blindrss_core::providers::{GReaderClient, GReaderService};
            // The article belongs to the ACTIVE account (its
            // cache is the open database); write only there.
            // Spraying every configured GReader service leaked
            // read state into the user's other accounts when
            // the same item id existed on both.
            match blindrss_core::provider::active_name(&cfg).as_str() {
                "theoldreader" | "bazqux" => {
                    let key = blindrss_core::provider::active_name(&cfg);
                    let service = if key == "bazqux" {
                        GReaderService::BazQux
                    } else {
                        GReaderService::TheOldReader
                    };
                    if let Some(section) = providers.get(&key) {
                        let (email, password) = (get(section, "email"), get(section, "password"));
                        if !email.is_empty() && !password.is_empty() {
                            let _ = GReaderClient::new(service, &email, &password)
                                .set_read_remote(&article.id, read);
                        }
                    }
                }
                "inoreader" => {
                    if let Some(section) = providers.get("inoreader") {
                        let token = get(section, "token");
                        if !token.is_empty() {
                            let _ = GReaderClient::with_oauth(GReaderService::Inoreader, &token)
                                .set_read_remote(&article.id, read);
                        }
                    }
                }
                _ => {}
            }
        }
    });
}

/// Favorite counterpart of propagate_read_state: push a
/// favorite toggle to the ACTIVE hosted provider only (the
/// Batch 39 isolation rule). GReader favorites are the
/// server's starred state; Miniflux favorites are bookmarks,
/// set to the requested state (set_bookmark_remote reads the
/// server state and toggles only when it differs). The local
/// cache write already happened in mark_article_favorite.
pub(crate) fn propagate_favorite_state(article: &blindrss_core::db::Article, favorite: bool) {
    // Recommendations are local-only state.
    if article.feed_id == blindrss_core::youtube_account::RECOMMENDATIONS_FEED_ID {
        return;
    }
    let article = article.clone();
    std::thread::spawn(move || {
        let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
        let Some(providers) = cfg.raw().get("providers").cloned() else {
            return;
        };
        let get = |obj: &serde_json::Value, key: &str| -> String {
            obj.get(key)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        if article.feed_id.starts_with("miniflux:")
            && blindrss_core::provider::active_name(&cfg) == "miniflux"
        {
            if let Some(section) = providers.get("miniflux") {
                let (url, key) = (get(section, "url"), get(section, "api_key"));
                if let Some(entry) = article
                    .id
                    .strip_prefix("miniflux-entry:")
                    .and_then(|s| s.parse::<i64>().ok())
                    && !url.is_empty()
                    && !key.is_empty()
                {
                    let _ = blindrss_core::providers::MinifluxClient::new(&url, &key)
                        .set_bookmark_remote(entry, favorite);
                }
            }
            return;
        }
        if article.feed_id.starts_with("feed/")
            && let Some(client) = active_greader_client(&cfg)
        {
            let _ = client.set_starred_remote(&article.id, favorite);
        }
    });
}

/// Build an article stub from a play-queue entry (config
/// "play_queue" object). The entry's media_url is both the
/// playback target and, for page URLs, the yt-dlp input.
fn queue_entry_article(e: &serde_json::Value) -> Article {
    let media_url = e
        .get("media_url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    Article {
        id: e
            .get("article_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&media_url)
            .to_string(),
        feed_id: e
            .get("feed_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        title: e
            .get("title")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&media_url)
            .to_string(),
        url: media_url.clone(),
        content: None,
        description: None,
        date: None,
        author: None,
        is_read: true,
        is_favorite: false,
        media_url: Some(media_url),
        media_type: e
            .get("media_type")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string()),
    }
}

/// Apply the fetch-identity config to the shared HTTP agent
/// and to the environment yt-dlp reads (cookies file + UA).
/// Called at startup and after Settings changes.
fn apply_http_config() {
    let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
    blindrss_core::http::init_from_config(&cfg);
    blindrss_core::forum_sources::configure(&cfg, &config_path());
    blindrss_core::feeds::configure_cookies(&config_path());
    blindrss_core::extract::configure_cookies(&config_path());
    blindrss_core::browser::configure(&cfg, &config_path());
    blindrss_core::youtube_session::configure(&config_path());
    blindrss_core::dependency::init_tool_paths_from_config(&cfg);
    blindrss_core::dependency::set_managed_ytdlp_dir(&data_dir());
    blindrss_core::source_feeds::configure(&config_path());
    // SAFETY: called on the UI thread before workers that read
    // these variables are spawned for a new action; this is the
    // same trade-off the process env always carries.
    unsafe {
        std::env::set_var(
            "BLINDRSS_YTDLP_COOKIES",
            cfg.get_str("ytdlp_cookies_file", ""),
        );
        std::env::set_var("BLINDRSS_USER_AGENT", blindrss_core::http::user_agent());
        // The resolved UI language for core consumers that rank by
        // it (YouTube subtitle track selection in ytfull).
        std::env::set_var("BLINDRSS_UI_LANGUAGE", ui_language());
        // Same for the managed ffmpeg/ffprobe install: point the
        // finders at its bin dir when the user has not pinned
        // their own binaries.
        if let Some(bin) = blindrss_core::dependency::managed_ffmpeg_bin_dir(&data_dir()) {
            let exe = |tool: &str| {
                if cfg!(windows) {
                    bin.join(format!("{tool}.exe"))
                } else {
                    bin.join(tool)
                }
            };
            if std::env::var_os("BLINDRSS_FFMPEG").is_none() {
                std::env::set_var("BLINDRSS_FFMPEG", exe("ffmpeg"));
            }
            if std::env::var_os("BLINDRSS_FFPROBE").is_none() {
                std::env::set_var("BLINDRSS_FFPROBE", exe("ffprobe"));
            }
        }
    }
}

/// Play a sound file in-process (Python `_play_sound`:
/// `wx.adv.Sound(path).Play(wx.adv.SOUND_ASYNC)`). The previous
/// implementation spawned PowerShell on Windows to run
/// SoundPlayer; powershell.exe is a console application and the
/// app has no console, so every failure sound flashed a console
/// window and stole focus — NVDA announced the powershell.exe
/// window and kept it in its speech history.
fn play_sound_file(path: &std::path::Path) {
    if !path.exists() {
        return;
    }
    let p = path.to_string_lossy().to_string();
    let sound = wxdragon::prelude::Sound::new(&p, false);
    if sound.is_ok() {
        sound.play(wxdragon::prelude::SoundFlags::Async);
    }
}

/// Current unix time in seconds (0 when the clock is unusable).
fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// The local UTC offset in seconds right now. Neither std nor
/// the wxdragon surface used here exposes it, so it is derived
/// by comparing the wall-clock fields wx reports for this
/// instant against the unix clock. Python formats article dates
/// with the offset in effect at the article's own date; across
/// a DST boundary this value can differ by an hour (recorded in
/// PARITY).
pub(crate) fn local_utc_offset_secs() -> i64 {
    let now = wxdragon::prelude::DateTime::now();
    // Days from civil (Hinnant), matching core's conversion.
    let (y, m, d) = (
        i64::from(now.year()),
        i64::from(now.month()),
        i64::from(now.day()),
    );
    let yy = if m <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let days =
        era * 146_097 + (yoe * 365 + yoe / 4 - yoe / 100 + (153 * mp + 2) / 5 + d - 1) - 719_468;
    let pseudo = days * 86_400
        + i64::from(now.hour()) * 3600
        + i64::from(now.minute()) * 60
        + i64::from(now.second());
    let offset = pseudo - now_unix();
    // Round to the nearest minute; real offsets are whole
    // minutes and the two clocks are read a breath apart.
    ((offset + 30).div_euclid(60)).clamp(-14 * 60, 14 * 60) * 60
}

/// Miniflux stored bodies are server content: when the
/// server scrapes full article text ("fetch original
/// content"), page chrome lands in the stored body — 17 of
/// 25 stored MacRumors bodies carry the "Popular Stories"
/// rail (2026-11-09) — and the extraction postprocess never
/// sees stored bodies. Run the evidenced site strip here at
/// display time; the database keeps the raw server text.
/// MacRumors' own RSS
/// bodies (any provider, local too) end with linkback lines
/// and a "first appeared on MacRumors.com" trailer (owner's
/// report, 2026-12-14), so its strip runs for every feed.
///
/// The Atlantic's own feed bodies (any provider, local too)
/// carry its "[Read: ...]" / "[Author: headline]" cards
/// mid-text; the text view showed them raw because a feed
/// body never reaches the extraction postprocess (Brandon's
/// report, 2026-11-13).
pub(crate) fn hosted_body_for_display(
    _feed_id: &str,
    article_url: &str,
    body_html: &str,
    keep_alt: bool,
) -> String {
    let body = blindrss_core::extract::article_body_to_text(body_html, article_url, keep_alt);
    let body_text = body.as_str();
    if blindrss_core::postprocess::host_matches(article_url, "theatlantic.com") {
        blindrss_core::postprocess::strip_atlantic_cards_keep_layout(body_text)
    } else if blindrss_core::postprocess::host_matches(article_url, "windowslatest.com") {
        // Feed bodies end "The post ... appeared first on Windows
        // Latest" (Brandon's report, 2026-11-13).
        blindrss_core::postprocess::strip_windowslatest_footer_keep_layout(body_text)
    } else if article_url.contains("macrumors.com") {
        blindrss_core::postprocess::strip_macrumors_boilerplate(body_text)
    } else if blindrss_core::postprocess::host_matches(article_url, "androidauthority.com") {
        blindrss_core::postprocess::strip_android_authority_promo_text(body_text, article_url)
            .into_owned()
    } else {
        body
    }
}

/// The reader's last-known reading place: the text the
/// caret/selection belongs to, the caret, the selection,
/// and a placement sequence bumped by every programmatic
/// write (set_value, Find placement) so a deferred
/// focus-restore never clobbers a newer placement. Lives in
/// `State` so every reader writer shares it.
#[derive(Clone, Default)]
struct ReaderPlace {
    text: String,
    pos: i64,
    from: i64,
    to: i64,
    seq: u64,
}

/// Status field showing the reading position (Python's field 3).
const READING_STATUS_FIELD: i32 = 3;

/// Python `_update_reading_position`: "Line N of M" for the reader on
/// status field 3. Lines are the control's display lines, the ones
/// Up/Down move through; wx's PositionToXY gives (column, line).
fn update_reading_position(frame: &Frame, reader: &TextCtrl) {
    let total = reader.get_number_of_lines();
    if total <= 0 {
        return;
    }
    if let Some((_column, line)) = reader.position_to_xy(reader.get_insertion_point()) {
        let line = (line + 1).min(i64::from(total));
        frame.set_status_text(
            &t("Line {line} of {total}")
                .replace("{line}", &line.to_string())
                .replace("{total}", &total.to_string()),
            READING_STATUS_FIELD,
        );
    }
}

/// Restore a reading place into the reader: the selection
/// when one was kept, else the caret.
fn apply_reader_place(reader: &TextCtrl, place: &ReaderPlace) {
    if place.from != place.to {
        reader.set_selection(place.from, place.to);
    } else if place.pos > 0 {
        reader.set_insertion_point(place.pos);
    }
}

/// Write reader text unless the identical text is already
/// displayed (Python `_set_article_reader_text`'s memo): a
/// redundant write resets the caret to 0 for no reason. A
/// real write resets the tracked place to the top of the
/// new document and bumps the placement sequence. Returns
/// true when the control was written.
fn set_reader_text(reader: &TextCtrl, place: &mut ReaderPlace, text: &str) -> bool {
    if place.text == text && reader.get_value() == text {
        return false;
    }
    reader.set_value(text);
    let seq = place.seq.wrapping_add(1);
    *place = ReaderPlace {
        text: text.to_string(),
        pos: 0,
        from: 0,
        to: 0,
        seq,
    };
    true
}

/// The plain reader text for a selected article (Python
/// `_update_content_view`'s plain path): the title, a
/// Date/Author/Link header with the humanized date, a rule of
/// 40 dashes, a blank line, then the feed body with blank lines
/// collapsed (Python's `_reader_body` runs the body through
/// `_strip_html`, which applies `collapse_blank_lines`).
fn selection_reader_text(a: &blindrss_core::db::Article, body_text: &str) -> String {
    let human = blindrss_core::postprocess::humanize_article_date(
        a.date.as_deref().unwrap_or(""),
        now_unix(),
        local_utc_offset_secs(),
    );
    format!(
        "{}\n{} {}\n{} {}\n{} {}\n{}\n\n{}",
        a.title,
        t("Date:"),
        human,
        t("Author:"),
        a.author.as_deref().unwrap_or(""),
        t("Link:"),
        a.url,
        "-".repeat(40),
        blindrss_core::postprocess::collapse_blank_lines(body_text),
    )
}

/// The reader text for a full-text render (Python
/// `render_full_article`'s `_render`): "Title:"/"Author:" lines
/// with "(unknown)" fallbacks, a blank line, and the body with
/// blank lines collapsed, whitespace-normalized, one trailing
/// newline.
pub(crate) fn fulltext_reader_text(title: &str, author: &str, body: &str) -> String {
    let unknown = t("(unknown)");
    let title = title.trim();
    let author = author.trim();
    let composed = format!(
        "{} {}\n{} {}\n\n{}",
        t("Title:"),
        if title.is_empty() {
            unknown.as_str()
        } else {
            title
        },
        t("Author:"),
        if author.is_empty() {
            unknown.as_str()
        } else {
            author
        },
        blindrss_core::postprocess::collapse_blank_lines(body),
    );
    format!(
        "{}\n",
        blindrss_core::postprocess::normalize_whitespace(&composed)
    )
}

/// Resolve a configured sound path ("sounds/refresh_complete.
/// wav" in Python's config): beside the executable first (the
/// release zips carry a sounds/ folder), then the data dir,
/// then as given.
fn resolve_sound(
    cfg: &blindrss_core::config::Config,
    key: &str,
    default: &str,
) -> std::path::PathBuf {
    let raw = cfg.get_str(key, default);
    let rel = std::path::Path::new(raw);
    if rel.is_absolute() {
        return rel.to_path_buf();
    }
    for dir in resource_dirs() {
        let candidate = dir.join(rel);
        if candidate.exists() {
            return candidate;
        }
    }
    let in_data = data_dir().join(rel);
    if in_data.exists() {
        return in_data;
    }
    rel.to_path_buf()
}

/// Startup maintenance on a worker: automatic backup when due
/// (24h, keep newest 7) and download-folder retention pruning.
fn startup_maintenance() {
    std::thread::spawn(move || {
        let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
        if cfg.get_bool("auto_backup_enabled", false) {
            let last = cfg
                .raw()
                .get("auto_backup_last")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            if blindrss_core::maintenance::auto_backup_due(last, now) {
                let raw_dir = cfg.get_str("auto_backup_dir", "").trim().to_string();
                let dir = if raw_dir.is_empty() {
                    data_dir().join("backups")
                } else {
                    PathBuf::from(raw_dir)
                };
                // Python's run_auto_backup: timestamped
                // `BlindRSS-auto-backup-YYYY-MM-DD-HHMMSS.zip` name
                // plus rotation over prefix+`.zip` names only, so
                // Rust and Python backups in one folder rotate
                // together and nothing else is ever deleted.
                if blindrss_core::maintenance::run_auto_backup(
                    &dir,
                    &data_dir(),
                    &config_path(),
                    &db_path(),
                    blindrss_core::maintenance::AUTO_BACKUP_KEEP,
                )
                .is_ok()
                {
                    let mut cfg2 =
                        blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                    cfg2.set_path("auto_backup_last", serde_json::json!(now));
                    let _ = cfg2.save(&config_path());
                }
            }
        }
        // Download retention: delete files older than the
        // policy, in the download root AND its feed
        // subfolders (Audit 8 Task 22, M19 — downloads land
        // in per-feed folders now, as Python's do).
        if let Some(seconds) = download_retention_seconds(&cfg) {
            let dir = download_root(&cfg);
            blindrss_core::download::sweep_download_retention(&dir, Some(seconds));
        }
    });
}

/// Side effects at the end of a refresh (Python's Sounds +
/// Notifications pages): completion/error sounds and desktop
/// notifications for feeds with new articles. The
/// notification set is planned by core (Audit 8 B09): one
/// notification per eligible article with its title, preview
/// and click payload — never a bare feed count — under the
/// shared per-refresh cap, with an honest suppressed-count
/// summary. Each shown notification keeps its own
/// activation target in the notification center (#6), so a
/// click opens exactly the article that notification named,
/// in any order.
/// The tray icon bitmap (a plain orange square), rebuilt
/// on demand so the drain tick can re-set the icon when
/// only its tooltip text changes.
fn tray_icon_bitmap() -> Option<Bitmap> {
    let mut rgba = Vec::with_capacity(32 * 32 * 4);
    for _ in 0..32 * 32 {
        rgba.extend_from_slice(&[240, 130, 20, 255]);
    }
    Bitmap::from_rgba(&rgba, 32, 32)
}

/// Live desktop notifications and their activation targets
/// (#6, Python's `_active_notifications` +
/// `_notification_payloads`): core's registry keys every
/// payload by its own identity, and on Windows the platform
/// notification object for each identity is kept alive here
/// until the registry cap evicts it, exactly as Python keeps
/// its wx NotificationMessage objects so Windows retains
/// interactive Action Center entries. `activate` is filled
/// once the article activation action exists. Only Windows
/// has click routing today, so the registry and action are
/// carried but unread elsewhere.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
struct NotificationCenter {
    pending: blindrss_core::notify::PendingNotifications,
    activate: Option<Rc<dyn Fn(blindrss_core::notify::ActivationPayload)>>,
    #[cfg(target_os = "windows")]
    shown: Vec<(u64, NotificationMessage)>,
}

impl NotificationCenter {
    fn new() -> Self {
        NotificationCenter {
            pending: blindrss_core::notify::PendingNotifications::new(),
            activate: None,
            #[cfg(target_os = "windows")]
            shown: Vec::new(),
        }
    }
}

/// Python's `ACTIONABLE_NOTIFICATION_TIMEOUT_SECONDS`: a
/// long, finite timeout for notifications that carry an
/// article, because on some backends a never-timeout is
/// treated as immediate dismissal.
#[cfg(target_os = "windows")]
const ACTIONABLE_NOTIFICATION_TIMEOUT_SECONDS: i32 = 25;

/// Activate the article bound to one notification identity.
/// The payload is only consumed when an activation action
/// exists to run it.
#[cfg(target_os = "windows")]
fn activate_pending_notification(center: &Rc<RefCell<NotificationCenter>>, id: u64) {
    let (payload, action) = {
        let mut center = center.borrow_mut();
        match center.activate.clone() {
            Some(action) => (center.pending.take(id), Some(action)),
            None => (None, None),
        }
    };
    if let (Some(payload), Some(action)) = (payload, action) {
        action(payload);
    }
}

/// Show one planned notification. On Windows this is a
/// native wx NotificationMessage per notification, as in
/// Python, never the tray balloon: a balloon carries no
/// identity, shows one notification at a time, and its
/// click cannot say which article was named. The native
/// backend is requested explicitly because wxDragon
/// defaults to a generic custom overlay on Windows, which
/// is not an Action Center notification a screen reader
/// can reach. Click and action events are bound to this
/// notification's own registry identity, so reverse-order
/// clicks and a payload-free summary behave exactly as
/// core's registry tests state. MSWUseToasts is deliberately
/// not called, matching Python: it requires a Start Menu
/// shortcut carrying an Application User Model ID, which a
/// portable BlindRSS may not have, and Windows 10 and later
/// display these native notifications as toasts either way.
/// If the native notification cannot be created or shown,
/// the tray balloon still displays the text, display-only,
/// and that identity's payload is discarded rather than
/// left for some other click to open by mistake.
///
/// macOS and Linux keep their command surfaces, which have
/// no click routing.
fn show_planned_notification(
    tray: &TaskBarIcon,
    frame: &Frame,
    center: &Rc<RefCell<NotificationCenter>>,
    note: &blindrss_core::notify::PlannedNotification,
) {
    #[cfg(target_os = "windows")]
    {
        let actionable = note.payload.is_some();
        let (id, evicted) = center.borrow_mut().pending.register(note.payload.clone());
        if !evicted.is_empty() {
            center
                .borrow_mut()
                .shown
                .retain(|(shown, _)| !evicted.contains(shown));
        }
        // Feed text reaches C strings in the wx bindings; a
        // NUL would make the notification unbuildable.
        let title = note.title.replace('\0', "");
        let body = note.body.replace('\0', "");
        let built = NotificationMessage::builder()
            .with_title(&title)
            .with_message(&body)
            .with_parent(frame)
            .with_style(NotificationStyle::Information)
            .with_generic(false)
            .build();
        let Ok(notification) = built else {
            center.borrow_mut().pending.take(id);
            notify_desktop(tray, &title, &body);
            return;
        };
        if actionable {
            let click_center = center.clone();
            let _ = notification.on_click(move |_| {
                activate_pending_notification(&click_center, id);
            });
            let action_center = center.clone();
            let _ = notification.on_action(move |_| {
                activate_pending_notification(&action_center, id);
            });
        }
        let timeout = if actionable {
            ACTIONABLE_NOTIFICATION_TIMEOUT_SECONDS
        } else {
            TIMEOUT_AUTO
        };
        if notification.show(timeout) {
            center.borrow_mut().shown.push((id, notification));
        } else {
            center.borrow_mut().pending.take(id);
            notify_desktop(tray, &title, &body);
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (frame, center);
        notify_desktop(tray, &note.title, &note.body);
    }
}

fn refresh_side_effects(
    tray: &TaskBarIcon,
    frame: &Frame,
    batches: &[blindrss_core::notify::FeedBatch],
    failed: bool,
    center: &Rc<RefCell<NotificationCenter>>,
) {
    let mut cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
    if cfg.get_bool("sounds_enabled", true) {
        let (key, default) = if failed {
            ("sound_refresh_error", "sounds/refresh_error.wav")
        } else {
            ("sound_refresh_complete", "sounds/refresh_complete.wav")
        };
        play_sound_file(&resolve_sound(&cfg, key, default));
    }
    let plan = blindrss_core::notify::plan_notifications(&cfg, batches);
    // Notify-once history (Python PR #160): persist before
    // showing, so a crash mid-refresh cannot re-notify the
    // same titles next time. The config was loaded fresh
    // above, so this writes back current settings plus the
    // history and nothing stale.
    if let Some(history) = &plan.notified_fingerprints {
        cfg.set_path("notified_article_fingerprints", serde_json::json!(history));
        let _ = cfg.save(&config_path());
    }
    for note in &plan.notifications {
        show_planned_notification(tray, frame, center, note);
    }
    if let Some(summary) = &plan.summary {
        // Its own payload-free notification: it clears no
        // article target (#6).
        show_planned_notification(tray, frame, center, summary);
    }
}

/// One desktop notification: the tray balloon on Windows
/// (wxTaskBarIcon::ShowBalloon), notify-send on Linux,
/// osascript on macOS.
fn notify_desktop(tray: &TaskBarIcon, title: &str, body: &str) {
    #[cfg(target_os = "windows")]
    {
        tray.show_balloon(title, body, 5000, 0, None);
    }
    #[cfg(target_os = "macos")]
    {
        let _ = tray;
        // Feed text as argv, never script text (#6).
        let _ = std::process::Command::new("osascript")
            .args(blindrss_core::notify::osascript_notification_args(
                title, body,
            ))
            .spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = tray;
        let _ = std::process::Command::new("notify-send")
            .args([title, body])
            .spawn();
    }
}

/// Modal text prompt; None when cancelled.
/// Speak/braille a configured announcement for an event
/// (PARITY 7.4). Config is re-read per event so Settings changes
/// apply live, as in Python.
fn announce(event: &str, message: &str) {
    let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
    let _ = blindrss_core::announce::Announcements::from_config(&cfg).announce(event, message);
}

/// Copy text to the clipboard so it SURVIVES the app
/// closing (Brandon's report, 2026-11-15): wxdragon's bare
/// set_text leaves the data owned by this process, and
/// Windows drops it when the process exits — a copied feed
/// URL was gone by the time he went to paste it. The
/// BlindRadio pattern: open, set, FLUSH (hands the data to
/// the system for good), close. Every copy site goes
/// through here.
pub(crate) fn copy_to_clipboard(text: &str) -> bool {
    let clipboard = Clipboard::get();
    if !clipboard.open() {
        return false;
    }
    let set = clipboard.set_text(text);
    clipboard.flush();
    clipboard.close();
    set
}

pub(crate) fn open_in_browser(url: &str) {
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

/// Open an article link using the configured method (Python
/// `_open_article_url`, issue #31): with the "custom" method, run
/// the user's command template (%1 = URL); on any failure, warn
/// and fall back to the default browser so the user still gets
/// their article.
/// The rich reader's document skeleton: the WebView owns the
/// document (Python's design), the cleaned fragment drops into the
/// body, and the fragment's `<article lang="...">` carries the
/// content language for assistive tech.
fn open_reader_link(reader: &TextCtrl, frame: &Frame) -> bool {
    let Some((x, y)) = reader.position_to_xy(reader.get_insertion_point()) else {
        return false;
    };
    let line = reader.get_line_text(y);
    let mut units = 0;
    let cursor = line
        .char_indices()
        .find_map(|(byte, ch)| {
            if units >= x.max(0) as usize {
                Some(byte)
            } else {
                units += if cfg!(windows) { ch.len_utf16() } else { 1 };
                None
            }
        })
        .unwrap_or(line.len());
    if let Some(url) = blindrss_core::article_html::inline_link_at(&line, cursor) {
        open_article_link(frame, &url);
        true
    } else {
        false
    }
}

pub(crate) fn rich_document(fragment: &str) -> String {
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\">\
         <style>body {{ font-family: sans-serif; line-height: 1.5; margin: 1em; }} \
         img, iframe, video {{ max-width: 100%; }}</style></head>\
         <body><div id=\"content\" tabindex=\"-1\">{fragment}</div></body></html>"
    )
}

/// In-page key bridge for the rich reader (port of Python's
/// `_RICH_VIEW_KEYS_JS`, mainframe.py): WebView2 swallows ALT /
/// F6 / Shift+Tab before wx sees them, so document-level listeners
/// catch them and post to the script-message handler, handled in
/// the frame's `on_script_message_received` below.
/// - Escape -> `__escape` (main window: the article list; the
///   article window closes)
/// - F6 -> focus the article list
/// - Shift+F6 -> focus the category tree
/// - Shift+Tab at the top of the article (on the body or the
///   FIRST tab stop) -> focus the article list
/// - Tab on the LAST tab stop (or with none) -> `__tab_out`
/// - Ctrl+Shift+H -> toggle the rich view
///
/// The tab-stop edges are owned here because WebView2's own
/// tab-out (MoveFocusRequested) is unhandled by wx: Shift+Tab off
/// the first link (where Tab from the list lands) moved focus out
/// of the page into nowhere, and F6 / Escape went dead with it
/// (Brandon's report, 2026-11-15).
/// - bare ALT / F10 -> swallowed, nothing happens (Brandon's
///   report, 2026-11-13): opening the native menu bar while the
///   WebView owns focus leaves NVDA silent until the menu is
///   closed, so the stranded user never reaches the menus anyway —
///   they get there through Escape / F6 back to the list.
pub(crate) const RICH_VIEW_KEYS_JS: &str = r#"
(function(){
  if(window.__blindrssKeys) return;
  window.__blindrssKeys = true;
  function content(){ return document.getElementById('content'); }
  var STOPS = 'a[href],area[href],button,input:not([type=hidden]),select,textarea,iframe,summary,audio[controls],video[controls],[contenteditable=""],[contenteditable="true"],[tabindex]';
  function stops(){
    return Array.prototype.filter.call(document.querySelectorAll(STOPS), function(el){
      return el.tabIndex >= 0 && !el.disabled && el.getClientRects().length > 0;
    });
  }
  function post(t){ try{ if(window.blindrssKeyBridge && window.blindrssKeyBridge.postMessage){ window.blindrssKeyBridge.postMessage(t); } }catch(e){} }
  var altAlone = false;
  window.addEventListener('keyup', function(e){
    if(e.key==='Alt'){ if(altAlone){ e.stopPropagation(); e.preventDefault(); } altAlone=false; }
  }, true);
  window.addEventListener('keydown', function(e){
    if(e.key==='Alt' && !e.ctrlKey && !e.shiftKey && !e.metaKey){ altAlone=true; e.stopPropagation(); e.preventDefault(); return; }
    altAlone = false;
    if(e.key==='F10' && !e.ctrlKey && !e.altKey && !e.shiftKey && !e.metaKey){ e.stopPropagation(); e.preventDefault(); return; }
    if(e.key==='F6' && e.shiftKey && !e.ctrlKey && !e.altKey && !e.metaKey){ e.stopPropagation(); e.preventDefault(); post('__focus_tree'); return; }
    if(e.key==='F6' && !e.ctrlKey && !e.altKey && !e.shiftKey && !e.metaKey){ e.stopPropagation(); e.preventDefault(); post('__focus_list'); return; }
    if((e.key==='H'||e.key==='h'||e.code==='KeyH') && (e.ctrlKey||e.metaKey) && !(e.ctrlKey&&e.metaKey) && e.shiftKey && !e.altKey){ e.stopPropagation(); e.preventDefault(); post('__toggle_rich'); return; }
    if(e.key==='Escape' && !e.ctrlKey && !e.altKey && !e.shiftKey && !e.metaKey){ e.stopPropagation(); e.preventDefault(); post('__escape'); return; }
    if(e.key==='Tab' && !e.ctrlKey && !e.altKey && !e.metaKey){
      var c = content(); var a = document.activeElement; var s = stops();
      if(e.shiftKey){
        if(!c || a===c || a===document.body || a===null || !c.contains(a) || a===s[0]){
          e.stopPropagation(); e.preventDefault(); post('__focus_list');
        }
      } else if(s.length===0 || a===s[s.length-1]){
        e.stopPropagation(); e.preventDefault(); post('__tab_out');
      }
    }
  }, true);
})();
"#;

/// Python rich_view_links.external_url: a plain HTTP(S) URL safe to
/// hand to the OS (host present, no credentials, no whitespace,
/// control characters, or backslashes).
fn rich_external_url(href: &str) -> Option<String> {
    if href.is_empty() || href.contains('\\') {
        return None;
    }
    if href
        .chars()
        .any(|c| c.is_whitespace() || (c as u32) < 32 || (127..=159).contains(&(c as u32)))
    {
        return None;
    }
    let lower = href.to_lowercase();
    let rest = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host = authority.split(':').next().unwrap_or("");
    if host.is_empty() {
        return None;
    }
    Some(href.to_string())
}

/// True for social/player embed URLs, which only ever appear as
/// iframe sources and must load inside the WebView (Python issue
/// #102). YouTube/Vimeo iframe sources are normalized to watch pages
/// by the cleaner, so they are absent here on purpose: if one ever
/// navigates, the browser is the right home for it.
fn rich_embed_url(url: &str) -> bool {
    let low = url.to_lowercase();
    low.contains("platform.twitter.com/embed/")
        || low.contains("embed.bsky.app/embed/")
        || low.contains("facebook.com/plugins/")
        || low.contains("tiktok.com/embed/")
        || (low.contains("instagram.com/") && low.contains("/embed"))
        || ((low.contains("threads.net/") || low.contains("threads.com/"))
            && low.contains("/embed"))
}

/// Fetch + render the full rich article on a worker (the rich
/// counterpart of the full-text fetch).
/// Spawn the asynchronous chapter fetch for a fresh playback
/// (Audit 8 M12, Python's `_fetch_chapters_for_player` thread):
/// the fetch is stamped by the player session's chapter gate,
/// runs the core pipeline on a worker with its own database
/// handle (the pipeline stores what it finds), and reports
/// back as `RefreshMsg::ChaptersReady`. A stamp of 0 means the
/// session no longer holds this article — nothing to fetch.
fn spawn_chapter_fetch(tx: &Sender<RefreshMsg>, generation: u64, article: &Article) {
    let stamp = player::begin_chapter_fetch(&article.id);
    if stamp == 0 {
        return;
    }
    let tx = tx.clone();
    let article_id = article.id.clone();
    let path = db_path();
    std::thread::spawn(move || {
        let chapters = Db::open_or_create(&path)
            .map(|db| {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(0.0);
                blindrss_core::chapters::get_article_chapters(
                    &db,
                    &blindrss_core::chapters::HttpChapterTransport,
                    &article_id,
                    now,
                )
            })
            .unwrap_or_default();
        let _ = tx.send(RefreshMsg::ChaptersReady(
            generation, article_id, stamp, chapters,
        ));
    });
}

fn spawn_rich_fetch(
    tx: &Sender<RefreshMsg>,
    request: blindrss_core::reader_cache::ReaderRequest,
    article: &blindrss_core::db::Article,
) {
    let tx = tx.clone();
    let url = article.url.clone();
    let fallback = article
        .content
        .clone()
        .filter(|c| !c.trim().is_empty())
        .or_else(|| article.description.clone())
        .unwrap_or_default();
    let title = article.title.clone();
    let author = article.author.clone().unwrap_or_default();
    let language = ui_language();
    let date = article
        .date
        .clone()
        .unwrap_or_default()
        .split('T')
        .next()
        .unwrap_or("")
        .to_string();
    std::thread::spawn(move || {
        // Always settle the request: a failed worker must not leave its cache
        // key permanently in flight and suppress every later retry.
        let frag = std::panic::catch_unwind(|| {
            let jar = blindrss_core::cookies::load_jar_beside(&config_path());
            let header = blindrss_core::cookies::cookie_header_for(&jar, &url);
            blindrss_core::article_html::render_rich_article(
                &url, &fallback, &title, &author, &date, &header, "", "", &language,
            )
        })
        .ok()
        .flatten();
        let _ = tx.send(RefreshMsg::RichHtml(request, frag));
    });
}

fn rich_cache_key(article: &Article) -> String {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    (&article.title, &article.author, &article.date).hash(&mut hash);
    format!(
        "{}:{:016x}",
        reader_cache_key(article, false, "::rich"),
        hash.finish()
    )
}

/// Revisited articles render immediately; selection changes share one debounced request.
fn request_rich_article(
    state: &mut State,
    frame: &Frame,
    view: &rich_view::RichView,
    article: &Article,
) -> bool {
    if let Some(row) = state
        .selected_article
        .and_then(|i| state.articles.get_mut(i))
        && row.id == article.id
        && row.url == article.url
    {
        row.content = article.content.clone();
    }
    let request = blindrss_core::reader_cache::ReaderRequest {
        key: rich_cache_key(article),
        article_id: article.id.clone(),
        url: article.url.clone(),
        generation: state.reader_generation,
    };
    if let Some(html) = state.rich_reader.select(request, std::time::Instant::now()) {
        view.render(&html, &article.url);
        frame.set_status_text(&t("Rich HTML retrieved from cache"), 0);
        true
    } else {
        false
    }
}

fn open_article_link(frame: &Frame, url: &str) {
    let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
    if cfg
        .get_str("article_open_method", "default")
        .eq_ignore_ascii_case("custom")
    {
        let template = cfg.get_str("article_open_command", "").to_string();
        if !template.trim().is_empty() {
            let failure: Option<String> =
                match blindrss_core::opencmd::build_open_command(&template, url) {
                    Ok(argv) => match std::process::Command::new(&argv[0])
                        .args(&argv[1..])
                        .spawn()
                    {
                        Ok(_) => None,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                            Some(format!("Command not found: {}", argv[0]))
                        }
                        Err(e) => Some(e.to_string()),
                    },
                    Err(e) => Some(e),
                };
            match failure {
                None => return,
                Some(err) => {
                    let dlg = MessageDialog::builder(
                        frame,
                        &format!(
                            "Could not open the article with your custom command:\n\n{err}\n\nOpening in the default browser instead. You can change this in Settings > Article opening method."
                        ),
                        "Custom command failed",
                    )
                    .build();
                    dlg.show_modal();
                }
            }
        }
    }
    open_in_browser(url);
}

/// Resolve image-alt display for a feed (Python
/// `_show_images_for_feed`): the per-feed override wins, else
/// the global `show_image_alt` setting (default off).
fn show_image_alt_for(cfg: &blindrss_core::config::Config, db: Option<&Db>, feed_id: &str) -> bool {
    if let Some(db) = db
        && let Ok(Some(override_)) = db.feed_show_images(feed_id)
    {
        return override_;
    }
    cfg.get_bool("show_image_alt", false)
}

/// Re-render the selected article in place after a display
/// setting changed (Audit 8 G16; Python's
/// `on_set_feed_images` re-runs `_update_content_view`): the
/// article's cached renderings are invalidated, the reader
/// generation moves on so in-flight results retire, and the
/// feed body is shown again under the new setting — plain and
/// rich outputs alike — without moving the selection.
#[allow(clippy::too_many_arguments)]
fn rerender_current_article(
    state: &Rc<RefCell<State>>,
    frame: &Frame,
    reader: &TextCtrl,
    rich_view: &Rc<Option<rich_view::RichView>>,
) {
    let mut st = state.borrow_mut();
    let Some(idx) = st.selected_article else {
        return;
    };
    let Some(mut a) = st.articles.get(idx).cloned() else {
        return;
    };
    ensure_content(st.db.as_ref(), &mut a);
    if let Some(row) = st.articles.get_mut(idx) {
        row.content = a.content.clone();
    }
    st.reader_generation = st.reader_generation.wrapping_add(1);
    st.pending_fulltext = None;
    st.auto_load = None;
    st.reader_cache.remove_prefix(&format!("{}:", a.id));
    st.rich_reader.remove_prefix(&format!("{}:", a.id));
    let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
    let keep_alt = show_image_alt_for(&cfg, st.db.as_ref(), &a.feed_id);
    let raw_body = a
        .content
        .clone()
        .filter(|c| !c.trim().is_empty())
        .or_else(|| a.description.clone())
        .unwrap_or_else(|| "(no stored text)".to_string());
    let body = hosted_body_for_display(&a.feed_id, &a.url, &raw_body, keep_alt);
    set_reader_text(
        reader,
        &mut st.reader_place,
        &selection_reader_text(&a, &body),
    );
    if cfg.get_bool("full_text_rich_view", false)
        && let Some(wv) = rich_view.as_ref()
    {
        {
            let frag = blindrss_core::article_html::rich_article_from_feed(
                &a.url,
                &raw_body,
                &a.title,
                a.author.as_deref().unwrap_or(""),
                a.date
                    .as_deref()
                    .unwrap_or("")
                    .split('T')
                    .next()
                    .unwrap_or(""),
                "",
                "",
                &ui_language(),
            );
            match frag {
                Some(frag) => {
                    wv.render(&frag, &a.url);
                    wv.show(true);
                    reader.show(false);
                    frame.layout();
                    request_rich_article(&mut st, frame, wv, &a);
                }
                None => {
                    wv.show(false);
                    reader.show(true);
                }
            }
            return;
        }
    }
    if let Some(wv) = rich_view.as_ref() {
        wv.show(false);
    }
    reader.show(true);
}

/// The config's notification-excluded feed ids (Python
/// `_get_notification_excluded_feed_ids`).
fn notification_excluded_ids(cfg: &blindrss_core::config::Config) -> Vec<String> {
    cfg.raw()
        .get("windows_notifications_excluded_feeds")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

/// Add or remove a feed from the notification exclusion list
/// (Python `_set_notification_excluded_feed_ids`; stored sorted).
fn set_notification_excluded(feed_id: &str, excluded: bool) {
    let mut cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
    let mut ids = notification_excluded_ids(&cfg);
    ids.retain(|id| id != feed_id);
    if excluded {
        ids.push(feed_id.to_string());
    }
    ids.sort();
    cfg.set_path(
        "windows_notifications_excluded_feeds",
        serde_json::json!(ids),
    );
    let _ = cfg.save(&config_path());
}

fn prompt_text(
    parent: &impl WxWidget,
    message: &str,
    caption: &str,
    default: &str,
) -> Option<String> {
    let dlg = TextEntryDialog::builder(parent, message, caption)
        .with_default_value(default)
        .build();
    if dlg.show_modal() == 5100 {
        dlg.get_value()
    } else {
        None
    }
}

/// Put keyboard focus back on the surface the user was working in
/// after a modal dialog closes. Python returns focus to the tree
/// or the article list by context whenever a panel/dialog closes;
/// without this the screen reader lands nowhere useful.
fn restore_focus(state: &State, tree: &TreeCtrl, list: &ListCtrl) {
    if state.focus_reader
        && let Some(reader) = MAIN_READER.with(|r| r.get())
    {
        reader.set_focus();
    } else if state.focus_list {
        list.set_focus();
    } else {
        tree.set_focus();
    }
}

thread_local! {
    /// The main window's reader pane, for restore_focus (its
    /// ~40 dialog call sites hold only the tree and list).
    static MAIN_READER: std::cell::Cell<Option<TextCtrl>> = const { std::cell::Cell::new(None) };
}

/// Working surface that held keyboard focus before a background
/// tree/list rebuild (refresh completion, hosted sync, live
/// per-feed updates).
#[derive(Clone, Copy)]
enum FocusedSurface {
    List,
    Tree,
    Reader,
    Search,
}

/// Capture leg of the background-rebuild focus guard. A rebuild
/// on wxMSW drops focus into the feed tree (Brandon's NVDA logs,
/// 2026-11-09 list, 2026-11-10 reader during a Miniflux sync):
/// every drain path that rebuilds the tree or list captures
/// before and restores after.
fn focused_surface(
    tree: &TreeCtrl,
    list: &ListCtrl,
    reader: &TextCtrl,
    search: &TextCtrl,
) -> Option<FocusedSurface> {
    if list.has_focus() {
        Some(FocusedSurface::List)
    } else if tree.has_focus() {
        Some(FocusedSurface::Tree)
    } else if reader.has_focus() {
        Some(FocusedSurface::Reader)
    } else if search.has_focus() {
        Some(FocusedSurface::Search)
    } else {
        None
    }
}

/// Restore leg: only a surface that held focus and lost it is
/// refocused. Call after the State borrow drops — set_focus
/// fires focus handlers synchronously.
fn restore_surface(
    was: Option<FocusedSurface>,
    tree: &TreeCtrl,
    list: &ListCtrl,
    reader: &TextCtrl,
    search: &TextCtrl,
) {
    match was {
        Some(FocusedSurface::List) if !list.has_focus() => list.set_focus(),
        Some(FocusedSurface::Tree) if !tree.has_focus() => tree.set_focus(),
        Some(FocusedSurface::Reader) if !reader.has_focus() => reader.set_focus(),
        Some(FocusedSurface::Search) if !search.has_focus() => search.set_focus(),
        _ => {}
    }
}

/// prompt_text + focus restore to the working surface.
/// Takes the cell, not a borrow: the prompt is modal, and the
/// drain and refresh timers borrow `State` while it is open.
/// A borrow held across it panicked every 150 ms tick.
fn prompt_focus(
    parent: &impl WxWidget,
    message: &str,
    caption: &str,
    default: &str,
    state: &RefCell<State>,
    tree: &TreeCtrl,
    list: &ListCtrl,
) -> Option<String> {
    let value = prompt_text(parent, message, caption, default);
    restore_focus(&state.borrow(), tree, list);
    value
}

fn db_path() -> PathBuf {
    let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
    blindrss_core::provider::active_db_path(&cfg, &base_db_path())
}

fn base_db_path() -> PathBuf {
    if let Ok(p) = std::env::var("BLINDRSS_DB") {
        return PathBuf::from(p);
    }
    // Python parity: rss.db lives in the resolved data dir. When it
    // is missing there but exists in the other location (user dir vs
    // app folder), copy it across so a data-location switch never
    // starts the user with an empty database.
    let dir = data_dir();
    let target = dir.join("rss.db");
    if !target.exists() {
        let user = user_data_dir();
        let alt = if dir == user {
            app_dir().join("rss.db")
        } else {
            user.join("rss.db")
        };
        if alt.exists() {
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::copy(&alt, &target);
        }
    }
    target
}

/// The translation variant identity of a config (Python's
/// `_translation_fulltext_cache_suffix`): empty when no
/// translation runtime config exists, so untranslated and
/// translated renderings never share a cache entry (Audit 8
/// O07/O08).
fn translation_variant(cfg: &blindrss_core::config::Config) -> String {
    blindrss_core::translate::settings_from_config(cfg)
        .map(|s| s.cache_suffix())
        .unwrap_or_default()
}

fn reader_cache_key(article: &Article, keep_alt: bool, tr_variant: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    (
        &article.id,
        &article.url,
        &article.content,
        &article.description,
        keep_alt,
        ui_language(),
        tr_variant,
    )
        .hash(&mut hash);
    // The article id prefixes the key so per-article
    // invalidation (image-alt changes, G16) can find every
    // variant of one article's entries.
    format!("{}:{:016x}", article.id, hash.finish())
}

/// Whether selecting an article starts the automatic
/// full-text load (Python `on_article_selected`): translation
/// is on (the pane must end up translated without a focus
/// action), or the platform is macOS (VoiceOver never fires
/// the reader focus event), or the article is a forum thread
/// or YouTube video whose feed body is only a stub (Audit 8
/// G02).
fn auto_fulltext_on_select(
    translation_ready: bool,
    platform_macos: bool,
    forum_thread: bool,
    youtube_video: bool,
) -> bool {
    translation_ready || platform_macos || forum_thread || youtube_video
}

/// The selection-settle delay before an automatic full-text
/// load (Python `_fulltext_debounce_ms_for`, v2.5.9 #151):
/// a YouTube row launches the yt-dlp CLI — on Windows the
/// packaged binary unpacks itself to %TEMP% on every run
/// (~3 s and ~4 CPU-seconds before it fetches anything), so
/// a Windows YouTube selection must settle for 3000 ms;
/// every other case uses the generic 350 ms. macOS is
/// excluded from the long delay (VoiceOver never focuses
/// the reader, so selection is the only trigger there).
fn auto_fulltext_delay_ms(force: bool, windows: bool, youtube_video: bool) -> u64 {
    if force {
        0
    } else if windows && youtube_video {
        3000
    } else {
        350
    }
}

/// Queue the automatic full-text load for the drain timer:
/// immediate when forced (reader focus), debounced
/// otherwise (Python `_fulltext_debounce_ms_for`), and tied
/// to the current reader generation so a selection change
/// cancels it.
fn schedule_auto_fulltext(st: &mut State, force: bool, youtube_video: bool) {
    let delay = std::time::Duration::from_millis(auto_fulltext_delay_ms(
        force,
        cfg!(target_os = "windows"),
        youtube_video,
    ));
    st.auto_load = Some((st.reader_generation, std::time::Instant::now() + delay));
}

/// Precomputed article-row annotations (Audit 8 G11,
/// Python's `_playback_states_cache` + per-article chapter
/// knowledge): refreshed from ONE playback-state scan and ONE
/// grouped chapter-count query per render, then reused by the
/// refill and by every appended Load More page — the row
/// insertion itself never touches the database.
#[derive(Default)]
struct RowAnnotations {
    states: std::collections::HashMap<String, blindrss_core::PlaybackState>,
    chapter_counts: std::collections::HashMap<String, i64>,
}

impl RowAnnotations {
    fn state_for(&self, a: &Article) -> Option<&blindrss_core::PlaybackState> {
        blindrss_core::playback::state_for_article(
            &self.states,
            &a.id,
            a.media_url.as_deref(),
            &a.url,
        )
    }

    fn has_chapters(&self, a: &Article) -> bool {
        self.chapter_counts.get(&a.id).copied().unwrap_or(0) > 0
    }

    /// The row's title cell (Python `_get_display_title`).
    fn title_for(&self, a: &Article) -> String {
        blindrss_core::playback::display_title(&a.title, self.state_for(a), self.has_chapters(a))
    }

    /// The row's Media cell (Python `_article_media_label`).
    fn media_for(&self, a: &Article) -> String {
        blindrss_core::playback::article_media_label(
            blindrss_core::media::article_has_playable_media(a),
            self.state_for(a),
        )
    }
}

/// Whether a live title-cell rewrite of `row` must be deferred
/// (Python `_update_article_chapter_indicator`): column 0 is
/// the row's accessible name, and rewriting it on the selected
/// row makes NVDA stop and read the whole row again. The poll
/// keeps the write pending and applies it once the selection
/// has moved off, on a later tick — never inside the selection
/// handler, where NVDA still has the row being left as its
/// focus object (Python posts the flush with wx.CallAfter,
/// after the new row's focus event settles).
fn title_write_deferred(selected: Option<usize>, row: usize) -> bool {
    selected == Some(row)
}

struct State {
    db: Option<Db>,
    store_path: PathBuf,
    feeds: Vec<Feed>,
    articles: Vec<Article>,
    selected_feed: Option<String>,
    selected_article: Option<usize>,
    refreshing: bool,
    /// Surface the user is working in: false = feed tree,
    /// true = article list. Modal dialogs restore focus to it.
    focus_list: bool,
    /// The reader pane had focus last (set on reader focus,
    /// cleared when the tree, list or search box take it):
    /// modal dialogs opened while reading return to the reader,
    /// as wx's own focus restore does in the Python app.
    focus_reader: bool,
    /// Config opt-in: persist/reopen the last selected feed.
    remember_last_feed: bool,
    /// Cooperative refresh cancellation, shared with the refresh
    /// worker thread (Python's cancel_refresh).
    cancel_refresh: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Set by the worker when a refresh ended early on cancel;
    /// the drain reads it on AllDone to announce the stop.
    refresh_stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// When the last refresh finished (scheduled-refresh timer).
    last_refresh_end: Option<std::time::Instant>,
    /// Per-feed scheduled-refresh attempt times (epoch
    /// seconds) for feeds with a refresh-interval override
    /// (Audit 8 G08; Python's `_scheduled_attempts`).
    sched_attempts: std::collections::HashMap<String, f64>,
    refresh_paused_until: Option<std::time::Instant>,
    /// Article view filters (Python's Ctrl+1..6): read filter
    /// 0 = all, 1 = unread only, 2 = read only; media filter
    /// 0 = all, 1 = with media, 2 = without media.
    read_filter: u8,
    media_filter: u8,
    /// Article sort (config article_sort_by / article_sort_ascending).
    sort_by: String,
    sort_ascending: bool,
    /// Collapse duplicate article titles (config
    /// `collapse_duplicate_titles`, Python PR #159): display-time
    /// only, applied by the view query and the whole-load
    /// pipeline.
    collapse_duplicate_titles: bool,
    /// Article-list paging (Audit 7 Finding A): total rows in
    /// the current view when the view pages, -1 when it does
    /// not. While `articles.len() < view_total` the list carries
    /// one extra trailing row, Python's "Load more items
    /// (Enter)" placeholder, at index `articles.len()`.
    view_total: i64,
    /// Active in-view search (Audit 8 G04): whitespace-split AND
    /// terms over the CURRENT view, empty = no search. Python
    /// keeps the filter applied across refills and view switches
    /// until the user clears it, so it lives in state rather
    /// than being a one-shot list replacement.
    search_terms: Vec<String>,
    /// Search mode at the time the search was run (config
    /// `search_mode`): true = titles only.
    search_title_only: bool,
    /// Tree context menu's Mark All Read target (Audit 8 G05):
    /// the (view, prompt) the context builder stashed for the
    /// node the menu was opened on, consumed by the scoped
    /// mark-all handler. The main command never reads this —
    /// its scope is global by construction.
    ctx_mark: Option<(Option<String>, String)>,
    /// Last find-in-article query (Ctrl+F / F3 repeat it).
    find_query: String,
    /// True while the search text box has keyboard focus; the
    /// Backspace toggle-read shortcut must not eat its editing.
    search_focused: bool,
    /// Category tree expansion memory (Python issue #33): the
    /// user's explicit expand/collapse choices, re-applied across
    /// rebuilds; category_tree_default_expanded covers the rest.
    expanded_cats: std::collections::HashSet<String>,
    collapsed_cats: std::collections::HashSet<String>,
    /// Signature of the article-column layout currently built
    /// in the list; a refill rebuilds columns only when this
    /// changes (clear_all + re-insert per refill was a freeze
    /// source — Python only rebuilds on layout changes too).
    cols_sig: String,
    /// A tree selection asked for a refill; the drain timer
    /// runs it once for the node the user lands on instead of
    /// refilling for every node arrowed past.
    refill_pending: bool,
    /// Cell text for every row of the (virtual) article list,
    /// shared with its text callback. Kept outside the State
    /// borrow so the callback never collides with one.
    list_rows: ListRows,
    /// The view whose rows the article list shows, and each left
    /// view's place (Python's per-view state): returning to All
    /// Articles restores ITS place, not the article another folder
    /// was on.
    shown_view: Option<Option<String>>,
    view_places: std::collections::HashMap<Option<String>, ListPlace>,
    /// Base labels of registry-backed menu items, captured at
    /// menu build so shortcut suffixes can be re-rendered when
    /// bindings change (Python `_refresh_shortcut_menu_labels`).
    menu_label_bases: std::collections::HashMap<i32, String>,
    /// Per-feed new articles for the running refresh
    /// (sounds/notifications at AllDone consume them): the
    /// notification-eligible articles themselves, so
    /// notifications carry per-article payloads (Audit 8 B09).
    refresh_new: Vec<blindrss_core::notify::FeedBatch>,
    /// Notification-eligible new articles in the running
    /// refresh, summed across every drain tick (the old
    /// per-tick local undercounted whenever a refresh
    /// spanned ticks). Reset wherever `refresh_new` is;
    /// AllDone takes it for the completion figure.
    refresh_new_total: usize,
    /// Any feed failed in the running refresh (error sound).
    refresh_failed: bool,
    /// Per-feed progress for the running refresh batch
    /// (Python's `_refresh_progress_total` / `_seen`,
    /// issue #85 there): how many feeds the batch holds and
    /// which feed ids have finished, so the status line can
    /// count "Checked X out of Y" as feeds complete instead
    /// of only naming the batch size at the start (Brandon's
    /// report, 2026-11-08).
    refresh_total: usize,
    refresh_seen: std::collections::HashSet<String>,
    /// Article stub for an in-flight queue playback resolve (the
    /// article may not be in the current list).
    pending_play: Option<Article>,
    /// Queue context for the in-flight queue playback: the
    /// entry articles and the index being started.
    pending_queue: Option<(Vec<Article>, usize)>,
    /// Player-session generation of the in-flight playback
    /// resolve (Audit 8 M11): a MediaReady stamped with any
    /// other generation is stale — a newer activation, a queue
    /// advance or a close superseded it — and is dropped.
    /// Zero is never a live generation.
    pending_play_gen: u64,
    reader_cache: blindrss_core::reader_cache::ReaderCache,
    rich_reader: blindrss_core::reader_cache::RichReaderCache,
    reader_generation: u64,
    pending_fulltext: Option<(u64, String)>,
    /// A scheduled automatic full-text load (Audit 8 G02):
    /// (reader generation, when it comes due). The drain
    /// timer fires it through the Read Full Text action once
    /// due; a generation change cancels it.
    auto_load: Option<(u64, std::time::Instant)>,
    /// Precomputed row annotations for the current list
    /// (Audit 8 G11): refreshed per render, reused per page.
    row_annotations: RowAnnotations,
    /// A row whose title cell a live annotation update wanted
    /// to rewrite while it was the selected row: changing the
    /// focused row's name makes NVDA re-read the whole row, so
    /// Python defers it until the selection moves (its
    /// `_flush_deferred_title_cells`, posted with wx.CallAfter).
    /// The live poll applies it once the selection has moved
    /// off the row — never in the selection handler.
    deferred_title_row: Option<usize>,
    /// The live playback status text currently shown in
    /// status field 2 (Audit 8 M15), so the poll writes only
    /// on change.
    live_status_shown: String,
    /// Display index of the "media" column in the current
    /// list layout (None when the layout hides it), tracked
    /// by the render so the live-progress poll can rewrite
    /// the playing row's Media cell without rebuilding the
    /// layout per poll.
    media_column: Option<usize>,
    /// The reader's last-known reading place (caret +
    /// selection + the text they belong to), tracked across
    /// focus changes so Tab away and back keeps the reading
    /// position. Updated by caret moves (key/mouse),
    /// focus-out, and every programmatic reader write.
    reader_place: ReaderPlace,
    /// A focus-gain caret restore waiting on the deferred
    /// one-shot timer: the place snapshot to re-apply after
    /// native focus handling settles, dropped when a newer
    /// placement lands first.
    pending_restore: Option<ReaderPlace>,
    /// What the tree currently shows (Python
    /// `_tree_content_signatures`): the node structure
    /// (feeds, categories, smart folders, recommendations
    /// presence) and the unread counts, recorded by every
    /// rebuild. A refresh completion skips the rebuild when
    /// both match — a full rebuild disturbs screen-reader
    /// focus — and patches labels in place when only the
    /// counts moved.
    tree_struct_sig: String,
    tree_counts_sig: String,
}

/// Registry dispatch shared by the main frame's char hook and
/// the player window: (accelerator, apply_text_guard) -> handled.
type ShortcutDispatch = std::rc::Rc<dyn Fn(&str, bool) -> bool>;

/// A resolved playback stream: URL and request headers. The
/// yt-dlp metadata lookup is NOT part of the resolution any
/// more (Audit 8 M11): it travels separately as
/// `RefreshMsg::MediaInfoReady` so it can never delay the audio.
type MediaResolution = (String, Vec<(String, String)>);

enum RefreshMsg {
    /// One feed's worker refresh finished: the committed store
    /// outcome (Audit 8 D22 — the drain never stores).
    FeedDone(PathBuf, Feed, Result<blindrss_core::StoreOutcome, String>),
    AllDone(PathBuf),
    /// Result of adding a feed by URL: the created feed row (the
    /// worker resolved, inserted and stored — Audit 8 F01/D22).
    Added(String, Result<Feed, String>, Option<String>),
    /// Result of a hosted-provider sync: (provider name, (feeds, new)).
    ProviderDone(String, Result<(usize, usize), String>),
    /// Fetched article page HTML for full-text extraction.
    FullText(
        blindrss_core::reader_cache::ReaderRequest,
        blindrss_core::extract::ExtractOutcome,
        Option<String>,
    ),
    /// Rich (WebView) full article: stamped request and fragment if any.
    RichHtml(blindrss_core::reader_cache::ReaderRequest, Option<String>),
    /// yt-dlp resolution for playback: (player generation,
    /// article id, stream + headers). Deliveries stamped with
    /// a generation that is no longer current are dropped.
    MediaReady(u64, String, Result<MediaResolution, String>),
    /// yt-dlp metadata for an already-delivered playback
    /// (chapters): (player generation, article id, info). Kept
    /// off the playback critical path (M11); applied only
    /// while its generation is still the session's.
    MediaInfoReady(u64, String, Option<blindrss_core::media::MediaInfo>),
    /// An asynchronous chapter fetch finished (Audit 8 M12):
    /// (player generation, article id, fetch stamp, chapters).
    /// The fetch pipeline already stored the rows; the drain
    /// hands the set to the player through the gate, which
    /// refuses it when a newer activation or fetch superseded
    /// it.
    ChaptersReady(u64, String, u64, Vec<blindrss_core::db::Chapter>),
    /// A finished download: description of what landed where.
    DownloadDone(Article, Result<PathBuf, String>),
    /// A finished manual backup (worker): the saved path or error.
    BackupDone(Result<PathBuf, String>),
    /// Detect Audio finished for an article: the detected
    /// (media URL, media type), or None when no audio was found
    /// on the article's page (Python's on_detect_audio).
    AudioDetected(String, Option<(String, Option<String>)>),
    /// YouTube full text for an article.
    YoutubeText(
        blindrss_core::reader_cache::ReaderRequest,
        Result<String, String>,
    ),
    /// Archive rescan for a feed: (feed title, new count).
    ArchiveDone(String, Result<usize, String>),
    /// A finished cast attempt.
    CastDone(Result<String, String>),
    /// Cast discovery finished: the devices found plus the
    /// article and its resolved stream URL, for the picker.
    CastDevices(Vec<blindrss_core::cast::CastDevice>, Article, String),
    /// A finished active-provider action (hosted refresh,
    /// subscribe, unsubscribe): a human summary or an error.
    ProviderAction(Result<String, String>),
    /// Detect Feeds on Page finished (Audit 8 F10): the
    /// detected feeds, or the page-fetch error (challenge
    /// errors carry the Import Site Cookies guidance).
    DetectedPageFeeds(
        Result<
            Vec<blindrss_core::discovery::DetectedFeed>,
            blindrss_core::discovery::PageFetchError,
        >,
    ),
    /// A finished article translation: the request identity
    /// it was started under (article, generation, variant —
    /// Audit 8 O08) plus the result.
    Translated(
        blindrss_core::reader_cache::TranslationRequest,
        Result<String, String>,
    ),
    /// A second copy asked this one to come to the front.
    ActivateWindow,
    /// The Windows global show/hide hotkey fired.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    ToggleWindow,
    /// F1 pressed inside a native Windows menu (WM_HELP,
    /// captured by the hotkey.rs subclass): the tracked menu
    /// session plus the item Windows named in the request.
    /// Sent to the drain, never shown from the subclass — the
    /// menu's modal loop still owns input until WM_CANCELMODE
    /// lands, and a help dialog created inside it would open
    /// behind the menu.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    MenuHelp {
        context: blindrss_core::help_topics::MenuHelpContext,
        named_id: Option<i32>,
        named_label: Option<String>,
    },
    /// Background watcher (cookie auto-import, translation
    /// updates) reporting through the status bar.
    StatusNote(String),
    /// Startup dependency check found missing tools (names).
    DepsMissing(Vec<String>),
    /// Managed yt-dlp download finished.
    YtdlpUpdated(Result<std::path::PathBuf, String>),
    /// Automatic ffmpeg/ffprobe install finished (bin dir).
    FfmpegInstalled(Result<std::path::PathBuf, String>),
    /// YouTube Takeout prepared on a worker (Audit 8 Task
    /// 27, F11): the parsed import plus the active
    /// provider's category names for the destination prompt.
    TakeoutParsed(Result<(blindrss_core::takeout::TakeoutImport, Vec<String>), String>),
    /// YouTube Takeout import finished on a worker: the
    /// completion report (Python's `_post_import_youtube_
    /// takeout` message figures) or the error text.
    TakeoutImported(Result<TakeoutReport, String>),
}

/// The figures in Python's Takeout completion message.
struct TakeoutReport {
    new_feeds: usize,
    subscriptions: usize,
    history: usize,
    owned: usize,
    playlists: usize,
}

const ID_OK: i32 = 5100;
const ID_YES: i32 = 5103;

// Menu bar command ids (2100s; wx stock ids live below 6000 but the
// app dialog ids 5100+ are modal results, so keep menus clear of the
// button range and of each other).
const M_ADD_FEED: i32 = 2101;
const M_IMPORT_OPML: i32 = 2102;
const M_EXPORT_OPML: i32 = 2103;
const M_TAKEOUT: i32 = 2104;
const M_BACKUP: i32 = 2105;
const M_RESTORE: i32 = 2106;
const M_EXIT: i32 = 2107;
const M_REFRESH: i32 = 2111;
const M_REFRESH_FEED: i32 = 2120;
const M_SYNC: i32 = 2112;
const M_REMOVE_FEED: i32 = 2113;
const M_EDIT_FEED: i32 = 2114;
// M_RENAME_CAT (2115) retired with the button panel,
// 2026-11-09 — Edit Category covers the rename.
const M_SET_CAT: i32 = 2116;
const M_NEW_SF: i32 = 2117;
const M_DEL_SF: i32 = 2118;
const M_ARCHIVE: i32 = 2119;
const M_TOGGLE_READ: i32 = 2121;
const M_FULLTEXT: i32 = 2122;
const M_FAVORITE: i32 = 2123;
const M_MARKALL: i32 = 2124;
const M_DELETE_ARTICLE: i32 = 2125;
const M_DELETED: i32 = 2126;
const M_RESTORE_ARTICLE: i32 = 2253;
const M_RSS_LOG: i32 = 2254;
const M_PLAY: i32 = 2127;
const M_DOWNLOAD: i32 = 2128;
const M_CAST: i32 = 2129;
const M_STOP_CAST: i32 = 2207;
const M_FEED_NOTIF: i32 = 2208;
const M_IMGALT_DEFAULT: i32 = 2209;
const M_IMGALT_ALWAYS: i32 = 2210;
const M_IMGALT_NEVER: i32 = 2211;
const M_DEL_CAT_FEEDS: i32 = 2212;
const M_VIEW_DESC: i32 = 2213;
const M_TOGGLE_SEARCH: i32 = 2214;
const M_SEARCH: i32 = 2130;
const M_HISTORY: i32 = 2131;
const M_SETTINGS: i32 = 2141;
const M_KEYS: i32 = 2142;
const M_PRUNE: i32 = 2143;
const M_UPDATE: i32 = 2144;
const M_HELP: i32 = 2151;
const M_CHANGELOG: i32 = 2251;
const M_REPORT_ISSUE: i32 = 2252;
const M_COPY_URL: i32 = 2152;
const M_COPY_MEDIA: i32 = 2153;
const M_COPY_FEED_URL: i32 = 2154;
const M_REFRESH_CAT: i32 = 2155;
const M_STOP_REFRESH: i32 = 2156;
const M_ADD_CAT: i32 = 2157;
const M_DEL_CAT: i32 = 2158;
const M_IMPORT_HERE: i32 = 2159;
const M_EXPORT_CAT: i32 = 2160;
const M_FEED_ERRORS: i32 = 2161;
const M_EDIT_SF: i32 = 2190;
const M_FILTER_RULES: i32 = 2191;
const M_FEED_PROPS: i32 = 2192;
const M_OPEN_ARTICLE: i32 = 2193;
const M_OPEN_MEDIA: i32 = 2194;
const M_VIDEO_SEARCH: i32 = 2195;
const M_PERSISTENT: i32 = 2205;
const M_ADD_SHORTCUTS: i32 = 2246;
const M_IMPORT_COOKIES: i32 = 2206;
const M_ABOUT: i32 = 2196;
const M_ARTICLE_WINDOW: i32 = 2197;
const M_PODCAST_ARCHIVE: i32 = 2198;
const M_QUEUE_TOGGLE: i32 = 2199;
const M_QUEUE_OPEN: i32 = 2200;
const M_QUEUE_NEXT: i32 = 2201;
const M_QUEUE_PREV: i32 = 2202;
const M_FEED_SEARCH: i32 = 2203;
const M_TRANSLATE: i32 = 2204;
// 2222, not 2207: 2207 is M_STOP_CAST, and the frame's menu
// handler dispatches by first match — the collision made
// Feeds > Detect Feeds on Page run Stop AirPlay Cast (a
// silent no-op with no cast running), so the feature looked
// dead (Brandon's report, 2026-11-13).
const M_DETECT_PAGE: i32 = 2222;
const M_FILTER_ALL: i32 = 2170;
const M_FILTER_UNREAD: i32 = 2171;
const M_FILTER_READ: i32 = 2172;
const M_MEDIA_ALL: i32 = 2173;
const M_MEDIA_WITH: i32 = 2174;
const M_MEDIA_WITHOUT: i32 = 2175;
const M_SORT_DATE: i32 = 2176;
const M_SORT_NAME: i32 = 2177;
const M_SORT_AUTHOR: i32 = 2178;
const M_SORT_FEED: i32 = 2179;
const M_SORT_DIR: i32 = 2180;
const M_FIND: i32 = 2181;
const M_FIND_NEXT: i32 = 2182;
const M_COPY_TEXT: i32 = 2215;
const M_SORT_DESC: i32 = 2216;
const M_SORT_STATUS: i32 = 2217;
const M_RICH_VIEW: i32 = 2218;
const M_OPEN_BROWSER: i32 = 2219;
const M_DOWNLOAD_AS: i32 = 2220;
const M_EDIT_SELECTED: i32 = 2221;
// Batch 41a (Audit 6 G1): ids added for the Python-shaped
// menus. Player transport ids dispatch through
// player::dispatch_command; the seek/volume command names
// still need their arms in player.rs (see PARITY Batch 41a).
const M_MARK_READ_SEL: i32 = 2223;
const M_MARK_UNREAD_SEL: i32 = 2224;
const M_QUEUE_ADD_SEL: i32 = 2225;
const M_QUEUE_REMOVE_SEL: i32 = 2226;
const M_DETECT_AUDIO: i32 = 2227;
const M_COPY_IMAGE: i32 = 2228;
const M_ACTIVATE: i32 = 2229;
const M_PLAYER_SHOW_HIDE: i32 = 2230;
const M_PLAYER_PLAY_PAUSE: i32 = 2231;
const M_PLAYER_STOP: i32 = 2232;
const M_PLAYER_REWIND: i32 = 2233;
const M_PLAYER_FF: i32 = 2234;
const M_PLAYER_VOL_UP: i32 = 2235;
const M_PLAYER_VOL_DOWN: i32 = 2236;
const M_SPEED_UP: i32 = 2237;
const M_SPEED_DOWN: i32 = 2238;
const M_SPEED_RESET: i32 = 2239;
const M_PLAYER_CHAPTERS: i32 = 2240;
const M_YOUTUBE_ACCOUNT: i32 = 2241;
const M_ANNOUNCE_VERSION: i32 = 2242;
const M_RESET_TITLE: i32 = 2243;
const M_EDIT_CAT: i32 = 2244;
const M_EQUALIZER: i32 = 2245;
const M_MARKALL_CTX: i32 = 2247;
const M_PLAYER_SEEK_START: i32 = 2248;
const M_ANNOUNCE_UNREAD: i32 = 2249;
/// Chapter Links submenu ids (Audit 8 G19): the article list
/// context menu fills `chapter_link_urls` with the selected
/// article's chapter links and gives item N the id BASE + N;
/// the frame's menu handler resolves the range dynamically,
/// so EVERY link is exposed — Python binds one item per link
/// with no cap (the old 16-slot table silently dropped
/// chapter 17+). The range sits above the fixed ids (which
/// top out at 2248) and below the dialog range (5100+).
const M_CHAPTER_LINK_BASE: i32 = 2900;
const M_CHAPTER_LINK_COUNT: i32 = 1000;

/// Shortcut command id -> native menu item id, ONE table for
/// both directions: dispatch routes a remappable command
/// through the menu action, and menu F1 help inverts it to
/// find the command (and so the guide section) a highlighted
/// item runs. Two hand-kept matches would drift.
const SHORTCUT_MENU_IDS: &[(&str, i32)] = &[
    ("feeds.add", M_ADD_FEED),
    ("feeds.remove", M_REMOVE_FEED),
    ("feeds.refresh_all", M_REFRESH),
    ("feeds.stop_refresh", M_STOP_REFRESH),
    ("feeds.refresh_selected", M_REFRESH_FEED),
    ("feeds.edit_selected", M_EDIT_SELECTED),
    ("feeds.mark_all_read", M_MARKALL),
    ("feeds.view_errors", M_FEED_ERRORS),
    ("feeds.copy_url", M_COPY_FEED_URL),
    ("feeds.add_category", M_ADD_CAT),
    ("feeds.remove_category", M_DEL_CAT),
    ("feeds.import_opml", M_IMPORT_OPML),
    ("feeds.import_youtube_takeout", M_TAKEOUT),
    ("feeds.export_opml", M_EXPORT_OPML),
    ("feeds.find_podcast", M_FEED_SEARCH),
    ("feeds.detect_page", M_DETECT_PAGE),
    ("feeds.podcast_archive", M_PODCAST_ARCHIVE),
    ("feeds.video_search", M_VIDEO_SEARCH),
    ("media.open_url", M_OPEN_MEDIA),
    ("article.open_url", M_OPEN_ARTICLE),
    ("article.open_browser", M_OPEN_BROWSER),
    ("article.copy_link", M_COPY_URL),
    ("article.copy_media_link", M_COPY_MEDIA),
    ("article.copy_text", M_COPY_TEXT),
    ("article.toggle_read", M_TOGGLE_READ),
    ("article.toggle_favorite", M_FAVORITE),
    ("article.delete", M_DELETE_ARTICLE),
    ("article.download", M_DOWNLOAD),
    ("article.download_as", M_DOWNLOAD_AS),
    ("article.toggle_queue", M_QUEUE_TOGGLE),
    ("article.view_description", M_VIEW_DESC),
    ("view.toggle_search", M_TOGGLE_SEARCH),
    ("view.rich_view", M_RICH_VIEW),
    ("filter.read_all", M_FILTER_ALL),
    ("filter.read_unread", M_FILTER_UNREAD),
    ("filter.read_read", M_FILTER_READ),
    ("filter.media_all", M_MEDIA_ALL),
    ("filter.media_with", M_MEDIA_WITH),
    ("filter.media_without", M_MEDIA_WITHOUT),
    ("sort.date", M_SORT_DATE),
    ("sort.name", M_SORT_NAME),
    ("sort.author", M_SORT_AUTHOR),
    ("sort.description", M_SORT_DESC),
    ("sort.feed", M_SORT_FEED),
    ("sort.status", M_SORT_STATUS),
    ("sort.ascending", M_SORT_DIR),
    ("queue.open", M_QUEUE_OPEN),
    ("queue.next", M_QUEUE_NEXT),
    ("queue.prev", M_QUEUE_PREV),
    ("tools.filter_rules", M_FILTER_RULES),
    ("tools.backup_data", M_BACKUP),
    ("tools.restore_data", M_RESTORE),
    ("tools.persistent_search", M_PERSISTENT),
    ("tools.keyboard_shortcuts", M_KEYS),
    ("tools.settings", M_SETTINGS),
    ("tools.check_updates", M_UPDATE),
    ("tools.import_site_cookies", M_IMPORT_COOKIES),
    ("tools.youtube_account", M_YOUTUBE_ACCOUNT),
    ("tools.announce_unread", M_ANNOUNCE_UNREAD),
    ("player.equalizer", M_EQUALIZER),
    ("help.user_guide", M_HELP),
    ("help.view_changelog", M_CHANGELOG),
];

/// Route remappable commands through the same actions as native menus.
fn shortcut_menu_id(command: &str) -> Option<i32> {
    SHORTCUT_MENU_IDS
        .iter()
        .find(|(c, _)| *c == command)
        .map(|(_, id)| *id)
}

/// The shortcut command a native menu item runs, if it is
/// registry-backed.
fn command_for_menu_id(id: i32) -> Option<&'static str> {
    SHORTCUT_MENU_IDS
        .iter()
        .find(|(_, mid)| *mid == id)
        .map(|(c, _)| *c)
}

/// Guide section for a fixed menu item id (context-sensitive
/// F1, Python `gui/help_context.py`). Registry-backed items
/// answer through the shared table above and core's command
/// topics; every other fixed id the menu bar, the context
/// menus and the tray build is mapped here, including the wx
/// stock Edit ids and the generated Chapter Links range.
/// Resolving by id is what makes the path locale-independent
/// and immune to dynamic labels ("Delete 12 Articles", live
/// shortcut suffixes); shown labels are only the fallback for
/// id-less submenu titles (core `topic_for_menu_label`).
fn topic_for_menu_id(id: i32) -> Option<&'static str> {
    use blindrss_core::help_topics::topic_for_command;
    if (M_CHAPTER_LINK_BASE..M_CHAPTER_LINK_BASE + M_CHAPTER_LINK_COUNT).contains(&id) {
        return Some("chapters");
    }
    if let Some(command) = command_for_menu_id(id) {
        return Some(topic_for_command(command));
    }
    Some(match id {
        // wx stock Edit items (5031 cut, 5032 copy, 5033
        // paste, 5037 select all), as Python registers them.
        5031 | 5032 | 5033 | 5037 => "clipboard",
        M_EXIT => "main-window",
        M_SYNC => "providers",
        M_EDIT_FEED | M_FEED_PROPS | M_RESET_TITLE => "feed-properties",
        M_SET_CAT | M_EDIT_CAT => "category-properties",
        M_NEW_SF | M_EDIT_SF | M_DEL_SF => "smart-folders",
        M_ARCHIVE | M_HISTORY => "podcast-archive",
        M_FULLTEXT => "full-text",
        M_DELETED => "deleted-articles",
        M_PLAY | M_DETECT_AUDIO => "player",
        M_CAST | M_STOP_CAST => "casting",
        M_FEED_NOTIF => "notifications",
        M_IMGALT_DEFAULT | M_IMGALT_ALWAYS | M_IMGALT_NEVER => "reading-pane",
        M_DEL_CAT_FEEDS => "categories",
        M_SEARCH => "search-field",
        M_PRUNE => "settings-advanced",
        M_REPORT_ISSUE | M_ABOUT => "about",
        M_REFRESH_CAT => "refreshing",
        M_IMPORT_HERE => "import-opml",
        M_EXPORT_CAT => "export-opml",
        M_ADD_SHORTCUTS => "desktop-shortcuts",
        M_RSS_LOG => "rss-log",
        M_ARTICLE_WINDOW => "article-window",
        M_TRANSLATE => "translation",
        M_FIND | M_FIND_NEXT => "reading-pane",
        M_MARK_READ_SEL | M_MARK_UNREAD_SEL | M_MARKALL_CTX => "read-status",
        M_QUEUE_ADD_SEL | M_QUEUE_REMOVE_SEL => "play-queue",
        // Deleted view purge/restore (Forgejo #6): Restore is
        // not registry-backed, so it maps here like Delete's
        // command topic does.
        M_RESTORE_ARTICLE => "deleted-articles",
        M_COPY_IMAGE => "clipboard",
        M_ACTIVATE => "opening-articles",
        M_PLAYER_SHOW_HIDE => "player",
        M_PLAYER_PLAY_PAUSE | M_PLAYER_STOP | M_PLAYER_REWIND | M_PLAYER_FF | M_PLAYER_VOL_UP
        | M_PLAYER_VOL_DOWN | M_PLAYER_SEEK_START => "player-controls",
        M_SPEED_UP | M_SPEED_DOWN | M_SPEED_RESET => "playback-speed",
        M_PLAYER_CHAPTERS => "chapters",
        M_ANNOUNCE_VERSION => "version",
        // Player window menus (player.rs PCM_*): the Chapters
        // menu bar (2960-2963), its popup's open-link/none
        // items (2964-2965) and the per-chapter jump items
        // from PCM_CHAPTER_BASE (3000) upward. The overlap
        // with the Chapter Links range above is harmless:
        // both answer "chapters".
        2960..=2965 => "chapters",
        3000..4000 => "chapters",
        // Tray menu (2301 restore, 2302 refresh, 2303 exit,
        // 2304 unread label, 2305-2311 player transport).
        2301 | 2303 | 2304 => "tray",
        2302 => "refreshing",
        2305 => "player",
        2306..=2311 => "player-controls",
        _ => return None,
    })
}

/// Menu-bar titles in bar order, for the open-menu F1
/// fallback. Python registers six of the seven; Feeds answers
/// with the feed tree section here rather than nothing.
#[cfg(target_os = "windows")]
const MENU_BAR_TOPICS: &[&str] = &[
    "feed-tree",   // &File
    "feed-tree",   // Fee&ds
    "clipboard",   // &Edit
    "main-window", // &View
    "player",      // &Player
    "settings",    // &Tools
    "help-window", // &Help
];

/// Render the registry bindings into the main window's menu
/// labels (Python `_refresh_shortcut_menu_labels`): each
/// registry-backed item's label gains its live binding as a
/// "(Ctrl+N)" text suffix, so screen readers announce the
/// shortcut. The base label is captured on first sight and
/// kept in `state.menu_label_bases`, so re-renders after a
/// binding edit start from the clean label. Called once after
/// the menu bar is built and again whenever the shortcuts
/// dialog closes (Python re-renders on the same occasions).
fn refresh_shortcut_menu_labels(frame: &Frame, state: &mut State) {
    let Some(menubar) = frame.get_menu_bar() else {
        return;
    };
    let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
    let bindings =
        blindrss_core::shortcuts::effective(&blindrss_core::shortcuts::overrides_from_config(&cfg));
    for command in blindrss_core::shortcuts::commands() {
        let Some(id) = shortcut_menu_id(&command.id) else {
            continue;
        };
        let Some(item) = menubar.find_item(id) else {
            continue;
        };
        let base = state
            .menu_label_bases
            .entry(id)
            .or_insert_with(|| item.get_label())
            .clone();
        let label = blindrss_core::shortcuts::menu_item_label(
            &base,
            bindings.get(&command.id).map(|s| s.as_str()),
        );
        item.set_label(&label);
    }
}

fn selected_article_indices(list: &ListCtrl, state: &State) -> Vec<usize> {
    let mut indices = Vec::new();
    let mut index = list.get_first_selected_item();
    while index >= 0 {
        if (index as usize) < state.articles.len() {
            indices.push(index as usize);
        }
        index = list.get_next_item(index as i64, ListNextItemFlag::All, ListItemState::Selected);
    }
    if indices.is_empty() {
        indices.extend(state.selected_article.filter(|i| *i < state.articles.len()));
    }
    indices
}

/// Deleted Articles dialog policy (Audit 8 G07): after a
/// restore/purge pass, only the rows whose operation SUCCEEDED
/// leave the list. A failed row stays visible — removing it
/// anyway (the old dialog's behavior) told the user a restore
/// happened when nothing was restored. `succeeded` carries
/// (feed_id, article_id) pairs, the tombstone identity.
fn retain_failed_deleted_rows(rows: Vec<Article>, succeeded: &[(String, String)]) -> Vec<Article> {
    rows.into_iter()
        .filter(|a| {
            !succeeded
                .iter()
                .any(|(feed_id, id)| feed_id == &a.feed_id && id == &a.id)
        })
        .collect()
}

/// Whether the state's current view is the Deleted Articles
/// built-in view (`deleted:all` / `deleted:*`, core
/// `is_deleted_view_id`). Checked by every feed-scoped
/// action below: the view is never a feed, so hosted-archive
/// refill, Mark All Read scopes, per-feed tree actions and
/// live-article state changes (read/favorite) must not route
/// through it as one.
fn state_is_deleted_view(state: &State) -> bool {
    state
        .selected_feed
        .as_deref()
        .is_some_and(blindrss_core::db::is_deleted_view_id)
}

/// Status text for a live-article state change attempted from
/// the Deleted view: the tombstone snapshot keeps the state it
/// had at deletion time, so the change can only apply after a
/// restore. Spoken instead of pretending it happened.
fn state_guard_deleted_view(state: &State, frame: &Frame) -> bool {
    if state_is_deleted_view(state) {
        frame.set_status_text(&t("This is a deleted article. Restore it first."), 0);
        true
    } else {
        false
    }
}

/// Display title for a Deleted Articles row (Python falls back
/// to the URL, then a placeholder, for identity-only tombstones
/// with no snapshot title).
fn deleted_display_title(a: &Article) -> String {
    if !a.title.trim().is_empty() {
        a.title.clone()
    } else if !a.url.trim().is_empty() {
        a.url.clone()
    } else {
        "(deleted article)".to_string()
    }
}

fn has_direct_media_link(article: &Article) -> bool {
    article.media_url.as_deref().is_some_and(|u| {
        !u.trim().is_empty() && u != article.url && !blindrss_core::media::is_ytdlp_supported(u)
    })
}

/// First `<img src>` in article HTML (Python's
/// utils.first_image_url, for Copy Image Link).
fn first_image_url(content: Option<&str>) -> Option<String> {
    let html = content?;
    let lower = html.to_ascii_lowercase();
    let mut search = 0;
    while let Some(pos) = lower[search..].find("<img") {
        let tag_start = search + pos;
        let tag_end = lower[tag_start..]
            .find('>')
            .map(|e| tag_start + e)
            .unwrap_or(lower.len());
        let tag = &html[tag_start..tag_end];
        let tag_lower = &lower[tag_start..tag_end];
        if let Some(sp) = tag_lower.find("src=") {
            let rest = tag[sp + 4..].trim_start();
            let value = if let Some(stripped) = rest.strip_prefix('"') {
                stripped.split('"').next().unwrap_or("")
            } else if let Some(stripped) = rest.strip_prefix('\'') {
                stripped.split('\'').next().unwrap_or("")
            } else {
                rest.split(|c: char| c.is_whitespace() || c == '>')
                    .next()
                    .unwrap_or("")
            };
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
        search = tag_end;
    }
    None
}

fn article_copy_url(article: &Article) -> &str {
    let url = article.url.trim();
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let bare_root = without_query
        .split_once("://")
        .is_some_and(|(_, rest)| rest.split_once('/').is_none_or(|(_, path)| path.is_empty()));
    if has_direct_media_link(article) && (url.is_empty() || bare_root) {
        article.media_url.as_deref().unwrap_or("").trim()
    } else {
        url
    }
}

/// Format a unix timestamp as "YYYY-MM-DD HH:MM" in the
/// computer's local time, as Python's `time.localtime` does.
/// It was UTC until v0.1.105: a feed error at 07:30 local
/// (UTC+3:30) read "04:00" (Brandon's report, 2026-11-13).
fn fmt_ts(ts: Option<f64>) -> String {
    fmt_ts_at(ts, local_utc_offset_secs())
}

/// A tree command run without the item it needs (Remove Feed
/// with no feed focused, Remove Category with no category)
/// says so in a message box (Brandon's reports, 2026-11-13:
/// these did nothing audible; the status bar alone is silent
/// for a screen reader). The box opens from a one-shot timer,
/// after the menu handler returns, so callers may still hold a
/// State borrow (a modal pumps the drain timer, which borrows
/// State mutably).
fn tell_user(frame: &Frame, msg: &str) {
    frame.set_status_text(msg, 0);
    let frame = *frame;
    let msg = msg.to_string();
    // ponytail: one leaked Timer per notice; these fire only on
    // a user mistake, so the leak stays a few bytes per session.
    let timer = Box::leak(Box::new(Timer::new(&frame)));
    timer.on_tick(move |_| {
        MessageDialog::builder(&frame, &msg, "BlindRSS")
            .with_style(MessageDialogStyle::OK | MessageDialogStyle::IconInformation)
            .build()
            .show_modal();
    });
    timer.start(1, true);
}

fn tell_no_feed_selected(frame: &Frame) {
    tell_user(
        frame,
        &t("No feed is selected. Select a feed in the tree first."),
    );
}

fn tell_no_category_selected(frame: &Frame) {
    tell_user(
        frame,
        &t("No category is selected. Select a category in the tree first."),
    );
}

/// fmt_ts with an explicit UTC offset (testable; civil-date
/// conversion, no date crate needed at this precision).
fn fmt_ts_at(ts: Option<f64>, offset_secs: i64) -> String {
    let Some(ts) = ts.filter(|t| *t > 0.0) else {
        return "never".to_string();
    };
    let secs = ts as i64 + offset_secs;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (h, m) = (rem / 3600, (rem % 3600) / 60);
    // Howard Hinnant's civil-from-days algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let yr = if mo <= 2 { y + 1 } else { y };
    format!("{yr:04}-{mo:02}-{d:02} {h:02}:{m:02}")
}

/// Python core.categories.is_uncategorized: no category, blank,
/// or the "Uncategorized" sentinel (any case).
fn is_uncategorized_cat(category: Option<&str>) -> bool {
    let c = category.unwrap_or("").trim();
    c.is_empty() || c.eq_ignore_ascii_case("uncategorized")
}

/// Python `gui/mainframe.py::_is_protected_uncategorized` (Audit
/// 8 D11): the sentinel is protected only when the active
/// provider treats it as the synthetic "no category" bucket.
/// On Miniflux it is a real category and the rename/remove
/// guards step aside.
fn is_protected_uncategorized(category: Option<&str>) -> bool {
    if !is_uncategorized_cat(category) {
        return false;
    }
    let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
    !blindrss_core::provider::uncategorized_is_real_category(&cfg)
}

/// Remap the global config `delete_behavior` category target
/// through a category path mapping (Python
/// `LocalProvider._update_category_delete_behavior`).
fn remap_global_delete_behavior(mapping: &[(String, String)]) {
    if mapping.is_empty() {
        return;
    }
    let mut cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
    let current = cfg.get_str("delete_behavior", "").to_string();
    if let Some(new) = blindrss_core::remap_delete_behavior(&current, mapping) {
        cfg.set_path("delete_behavior", serde_json::json!(new));
        let _ = cfg.save(&config_path());
    }
}

/// The category path of the current tree selection, if any.
fn selected_category(st: &State) -> Option<String> {
    st.selected_feed
        .as_deref()
        .and_then(|f| f.strip_prefix("cat:"))
        .map(str::to_string)
}

/// True when newly stored articles from one feed can appear in
/// the current view, so a feed finishing mid-refresh refills the
/// article list at once (Brandon's report, 2026-11-09: Python
/// shows each feed's articles as it finishes; the port held
/// everything until AllDone). Fresh rows are never favorites and
/// never YouTube recommendations; a category view takes the feed
/// under the same predicate as `feeds_in_category`.
fn feed_affects_view(selected: Option<&str>, feed_id: &str, category: Option<&str>) -> bool {
    match selected {
        None => true,
        Some("favorites:all") => false,
        // Fresh articles never enter the Deleted view (refresh
        // inserts live rows; tombstones only grow by deleting).
        Some(view) if blindrss_core::db::is_deleted_view_id(view) => false,
        Some(view) if view == blindrss_core::youtube_account::RECOMMENDATIONS_FEED_ID => false,
        Some(view) => {
            if let Some(path) = view.strip_prefix("cat:") {
                if is_uncategorized_cat(Some(path)) {
                    return is_uncategorized_cat(category);
                }
                let prefix = format!("{path}{}", blindrss_core::CATEGORY_PATH_SEP);
                category == Some(path) || category.is_some_and(|c| c.starts_with(&prefix))
            } else if view.starts_with("smart:") {
                true
            } else {
                view == feed_id
            }
        }
    }
}

/// Feeds inside a category path, subcategories included.
fn feeds_in_category(feeds: &[Feed], path: &str) -> Vec<Feed> {
    if is_uncategorized_cat(Some(path)) {
        return feeds
            .iter()
            .filter(|f| is_uncategorized_cat(f.category.as_deref()))
            .cloned()
            .collect();
    }
    let prefix = format!("{path}{}", blindrss_core::CATEGORY_PATH_SEP);
    feeds
        .iter()
        .filter(|f| {
            f.category.as_deref() == Some(path)
                || f.category
                    .as_deref()
                    .is_some_and(|c| c.starts_with(&prefix))
        })
        .cloned()
        .collect()
}

/// Build the live shortcut map: canonical accelerator string ->
/// command id, from the registry plus the user's
/// `keyboard_shortcuts` overrides (core's resolve + invert, in
/// command-table order so conflicts resolve as Python's do).
fn build_keymap() -> std::collections::HashMap<String, String> {
    let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
    blindrss_core::shortcuts::accel_map(&blindrss_core::shortcuts::overrides_from_config(&cfg))
}

// Reader/guide substring search lives in core
// (`blindrss_core::textfind`, the `_find_in_text` port —
// Audit 8 G14/S07).
fn feed_label(counts: &std::collections::HashMap<String, i64>, feed: &Feed) -> String {
    match counts.get(&feed.id) {
        Some(&n) if n > 0 => format!("{} ({n})", feed.title),
        _ => feed.title.clone(),
    }
}

/// Unread total of every feed in a category scope: feeds
/// filed exactly at `cur` plus feeds in paths below it.
fn category_unread_total(
    feeds: &[Feed],
    counts: &std::collections::HashMap<String, i64>,
    cur: &str,
) -> i64 {
    let prefix = format!("{cur}{}", blindrss_core::CATEGORY_PATH_SEP);
    feeds
        .iter()
        .filter(|f| {
            f.category.as_deref() == Some(cur)
                || f.category
                    .as_deref()
                    .is_some_and(|c| c.starts_with(&prefix))
        })
        .map(|f| counts.get(&f.id).copied().unwrap_or(0))
        .sum()
}

/// Category node label: leaf name plus the unread total,
/// Python-style.
fn category_node_label(seg: &str, unread: i64) -> String {
    if unread > 0 {
        format!("{seg} ({unread})")
    } else {
        seg.to_string()
    }
}

/// Unread total of the uncategorized feeds (None when there
/// are no uncategorized feeds at all — the node is absent
/// then, not zero-labelled).
fn uncategorized_unread(
    feeds: &[Feed],
    counts: &std::collections::HashMap<String, i64>,
) -> Option<i64> {
    let mut any = false;
    let mut unread = 0;
    for f in feeds {
        if is_uncategorized_cat(f.category.as_deref()) {
            any = true;
            unread += counts.get(&f.id).copied().unwrap_or(0);
        }
    }
    any.then_some(unread)
}

fn uncategorized_node_label(unread: i64) -> String {
    if unread > 0 {
        t("Uncategorized ({count})").replace("{count}", &unread.to_string())
    } else {
        t("Uncategorized")
    }
}

/// Whether the YouTube Recommendations node renders: signed
/// in AND a recommendations snapshot exists (Python's
/// `_has_snapshot`).
fn recommendations_node_present(db: &Db) -> bool {
    let token = blindrss_core::config::Config::load(&config_path())
        .unwrap_or_default()
        .get_str("youtube_account_refresh_token", "")
        .to_string();
    if token.is_empty() {
        return false;
    }
    let account = blindrss_core::youtube_account::account_key(&token);
    db.has_recommendation_snapshot(&account).unwrap_or(false)
}

/// What the tree would show for these feeds (Python
/// `_tree_content_signatures`): the node structure and the
/// unread counts, each as one sorted string. Sorted so row
/// order can never fake a change.
fn tree_signatures(feeds: &[Feed], db: &Db) -> (String, String) {
    let mut feed_part: Vec<String> = feeds
        .iter()
        .map(|f| {
            format!(
                "{}\u{1f}{}\u{1f}{}",
                f.id,
                f.title,
                f.category.as_deref().unwrap_or("")
            )
        })
        .collect();
    feed_part.sort();
    let mut paths: Vec<String> = db
        .categories()
        .unwrap_or_default()
        .into_iter()
        .map(|c| c.title)
        .filter(|t| !is_uncategorized_cat(Some(t)))
        .collect();
    for f in feeds {
        if let Some(cat) = &f.category
            && !cat.trim().is_empty()
            && !is_uncategorized_cat(Some(cat))
            && !paths.contains(cat)
        {
            paths.push(cat.clone());
        }
    }
    paths.sort();
    let mut smarts: Vec<String> = db
        .smart_folders()
        .unwrap_or_default()
        .into_iter()
        .map(|(id, name, _, _)| format!("{id}\u{1f}{name}"))
        .collect();
    smarts.sort();
    let structural = format!(
        "f:{}\nc:{}\ns:{}\nr:{}",
        feed_part.join("\n"),
        paths.join("\n"),
        smarts.join("\n"),
        recommendations_node_present(db)
    );
    let mut count_part: Vec<String> = db
        .unread_counts()
        .unwrap_or_default()
        .iter()
        .map(|(id, n)| format!("{id}:{n}"))
        .collect();
    count_part.sort();
    (structural, count_part.join("\n"))
}

/// Counts-only tree refresh (Python
/// `_patch_tree_unread_labels`): rewrite the unread counts
/// in feed, category and Uncategorized labels in place. No
/// node is deleted or recreated and no selection event
/// fires, so the screen reader sits still. Returns false
/// when any expected node is missing — the caller falls
/// back to a full rebuild.
fn patch_tree_labels(state: &State, tree: &TreeCtrl) -> bool {
    let Some(db) = state.db.as_ref() else {
        return false;
    };
    let Some(root) = tree.get_root_item() else {
        return false;
    };
    let set_label = |tree: &TreeCtrl, data: &str, label: &str| -> bool {
        let Some(item) = find_item_by_data(tree, &root, data) else {
            return false;
        };
        if tree.get_item_text(&item).as_deref() != Some(label) {
            tree.set_item_text(&item, label);
        }
        true
    };
    let counts = db.unread_counts().unwrap_or_default();
    let feeds = &state.feeds;
    for f in feeds {
        if !set_label(tree, &f.id, &feed_label(&counts, f)) {
            return false;
        }
    }
    let mut paths: Vec<String> = db
        .categories()
        .unwrap_or_default()
        .into_iter()
        .map(|c| c.title)
        .filter(|t| !is_uncategorized_cat(Some(t)))
        .collect();
    for f in feeds {
        if let Some(cat) = &f.category
            && !cat.trim().is_empty()
            && !is_uncategorized_cat(Some(cat))
            && !paths.contains(cat)
        {
            paths.push(cat.clone());
        }
    }
    paths.sort();
    let mut patched: std::collections::HashSet<String> = std::collections::HashSet::new();
    for path in &paths {
        let mut cur = String::new();
        for seg in path
            .split(blindrss_core::CATEGORY_PATH_SEP)
            .filter(|s| !s.trim().is_empty())
        {
            if !cur.is_empty() {
                cur.push_str(blindrss_core::CATEGORY_PATH_SEP);
            }
            cur.push_str(seg.trim());
            if !patched.insert(cur.clone()) {
                continue;
            }
            let label =
                category_node_label(seg.trim(), category_unread_total(feeds, &counts, &cur));
            if !set_label(tree, &format!("cat:{cur}"), &label) {
                return false;
            }
        }
    }
    // No uncategorized feeds: with an unchanged
    // structure the node is absent, nothing to do.
    if let Some(unread) = uncategorized_unread(feeds, &counts)
        && !set_label(tree, "cat:Uncategorized", &uncategorized_node_label(unread))
    {
        return false;
    }
    true
}

/// Fill a list row's missing article body from the database.
/// The list loads are light (`Db::articles_light`: no bodies);
/// anything that actually reads a body resolves it here, once,
/// through the primary-key lookup.
fn ensure_content(db: Option<&Db>, a: &mut Article) {
    if a.content.is_none()
        && let Some(db) = db
        && let Ok(Some(full)) = db.article_by_id(&a.id)
    {
        a.content = full.content;
    }
}

/// Find a tree item by its filter data, depth-first from `item`.
fn find_item_by_data(tree: &TreeCtrl, item: &TreeItemId, data: &str) -> Option<TreeItemId> {
    let mine = tree
        .get_custom_data_direct(item)
        .and_then(|d| d.downcast_ref::<String>().cloned());
    if mine.as_deref() == Some(data) {
        return Some(item.clone());
    }
    let (mut child, mut cookie) = tree.get_first_child(item)?;
    loop {
        if let Some(found) = find_item_by_data(tree, &child, data) {
            return Some(found);
        }
        child = tree.get_next_child(item, &mut cookie)?;
    }
}

fn rebuild_tree(state: &mut State, tree: &TreeCtrl) {
    // Python's tree rebuild always ends with a selection (the saved
    // feed, else All Feeds): a focused tree with no selected item
    // gives NVDA nothing to announce. Preserve the current selection
    // by its filter data; fall back to state, then to the root.
    let previous = tree
        .get_selection()
        .and_then(|sel| {
            tree.get_custom_data_direct(&sel)
                .and_then(|d| d.downcast_ref::<String>().cloned())
        })
        .or_else(|| state.selected_feed.clone())
        .unwrap_or_default();
    tree.delete_all_items();
    // Python's shape (Brandon's report, 2026-11-08): the wx
    // root is invisible (HideRoot) and holds NO view of its
    // own — "All Articles", "Favorites", the categories and
    // the rest sit side by side as top-level items. The old
    // port made the root a visible "Feeds" parent that itself
    // meant "all articles", which read as a folder containing
    // everything. The root keeps the all-articles filter data
    // ("") only so programmatic fallbacks land somewhere sane;
    // the visible all-articles entry is the first child.
    let Some(root) = tree.add_root(&t("All Articles"), None, None) else {
        return;
    };
    // Item data carries the feed filter: empty string = all feeds,
    // otherwise the feed id. (TreeItemId has no PartialEq, so data is
    // the reliable way to identify the selected item.)
    tree.set_custom_data_direct(&root, String::new());
    let all_item = tree.append_item_with_data(&root, &t("All Articles"), String::new(), None, None);
    let Some(db) = state.db.as_ref() else { return };
    // One grouped count query for the whole tree (Python's
    // shape). Per-feed COUNTs here were the ~30 s startup on
    // large libraries: every feed was counted once for its
    // category node, again for its own label, and the counts
    // ran as full table scans (2026-11-02 perf audit).
    let counts = db.unread_counts().unwrap_or_default();
    let feeds = state.feeds.clone();
    // Category grouping (Python parity): a node per category path
    // ("News", "News / Tech"), feeds under their category node,
    // uncategorized feeds at the root. Node data is "cat:<path>".
    let expand_cats = blindrss_core::config::Config::load(&config_path())
        .unwrap_or_default()
        .get_bool("category_tree_default_expanded", false);
    let mut paths: Vec<String> = db
        .categories()
        .unwrap_or_default()
        .into_iter()
        .map(|c| c.title)
        .filter(|t| !is_uncategorized_cat(Some(t)))
        .collect();
    for f in &feeds {
        if let Some(cat) = &f.category
            && !cat.trim().is_empty()
            && !is_uncategorized_cat(Some(cat))
            && !paths.contains(cat)
        {
            paths.push(cat.clone());
        }
    }
    paths.sort();
    let mut cat_items: std::collections::HashMap<String, TreeItemId> =
        std::collections::HashMap::new();
    // Built-in Favorites view (Audit 8 G06): Python adds the
    // node whenever the provider supports favorites, which
    // every backend does. Item data is the shared view id.
    tree.append_item_with_data(
        &root,
        &t("Favorites"),
        "favorites:all".to_string(),
        None,
        None,
    );
    // Deleted Articles view (Forgejo #6): Python appends the
    // node right after Favorites whenever the provider supports
    // restoring deleted articles (every backend here does, as
    // with Favorites above). Item data is the shared view id;
    // the label is the node's accessible name in the tree.
    tree.append_item_with_data(
        &root,
        &t("Deleted Articles"),
        blindrss_core::db::DELETED_VIEW_ID.to_string(),
        None,
        None,
    );
    // Uncategorized is a real node (Python's local provider):
    // feeds with no category — or carrying the sentinel — group
    // under it, and selecting it lists only their articles. The
    // node itself is appended LAST, after every category and the
    // Smart Folders root (owner's direction: it belongs at the
    // bottom of the tree, not pinned under Favorites); only its
    // label is computed here.
    let uncat_label: Option<String> =
        uncategorized_unread(&feeds, &counts).map(uncategorized_node_label);
    for path in &paths {
        let mut cur = String::new();
        for seg in path
            .split(blindrss_core::CATEGORY_PATH_SEP)
            .filter(|s| !s.trim().is_empty())
        {
            let parent = if cur.is_empty() {
                root.clone()
            } else {
                cat_items.get(&cur).cloned().unwrap_or_else(|| root.clone())
            };
            if !cur.is_empty() {
                cur.push_str(blindrss_core::CATEGORY_PATH_SEP);
            }
            cur.push_str(seg.trim());
            if !cat_items.contains_key(&cur) {
                // Node label: leaf name plus the unread total of
                // every feed in scope, Python-style.
                let label = category_node_label(
                    seg.trim(),
                    category_unread_total(&feeds, &counts, cur.as_str()),
                );
                if let Some(item) =
                    tree.append_item_with_data(&parent, &label, format!("cat:{cur}"), None, None)
                {
                    cat_items.insert(cur.clone(), item);
                }
            }
        }
    }
    // YouTube Recommendations virtual feed (the account
    // provider wrapper injects it whenever signed in AND a
    // recommendations snapshot exists — Python's _has_snapshot).
    if recommendations_node_present(db) {
        tree.append_item_with_data(
            &root,
            &t("Recommendations"),
            blindrss_core::youtube_account::RECOMMENDATIONS_FEED_ID.to_string(),
            None,
            None,
        );
    }
    // Smart folders: item data is "smart:<id>".
    if let Ok(folders) = db.smart_folders()
        && !folders.is_empty()
    {
        let Some(sf_root) = tree.append_item_with_data(
            &root,
            &t("Smart Folders"),
            "smart:".to_string(),
            None,
            None,
        ) else {
            return;
        };
        for (id, name, _rule, _pos) in &folders {
            tree.append_item_with_data(&sf_root, name, format!("smart:{id}"), None, None);
        }
    }
    // Uncategorized goes at the very bottom of the tree (see
    // the label computation above), then the feeds are filed
    // under their category nodes.
    if let Some(label) = &uncat_label
        && let Some(item) =
            tree.append_item_with_data(&root, label, "cat:Uncategorized".to_string(), None, None)
    {
        cat_items.insert("Uncategorized".to_string(), item);
    }
    for f in &feeds {
        let label = feed_label(&counts, f);
        let parent = if is_uncategorized_cat(f.category.as_deref()) {
            cat_items
                .get("Uncategorized")
                .cloned()
                .unwrap_or_else(|| root.clone())
        } else {
            f.category
                .as_ref()
                .and_then(|c| cat_items.get(c))
                .cloned()
                .unwrap_or_else(|| root.clone())
        };
        tree.append_item_with_data(&parent, &label, f.id.clone(), None, None);
    }
    // Expansion (Python issue #33): the user's explicit choices
    // survive rebuilds; the configured default covers the rest.
    for (path, item) in &cat_items {
        let expanded = if state.collapsed_cats.contains(path) {
            false
        } else if state.expanded_cats.contains(path) {
            true
        } else {
            expand_cats
        };
        if expanded {
            tree.expand(item);
        }
    }
    tree.expand(&root);
    // Restore (or default) the selection, mirroring Python's
    // SelectItem(selection_target) at the end of every tree build.
    // The all-articles view restores onto its visible node, not
    // the hidden root (find_item_by_data would match the root's
    // identical "" data first).
    let found = if previous.is_empty() {
        all_item
            .clone()
            .or_else(|| find_item_by_data(tree, &root, &previous))
    } else {
        find_item_by_data(tree, &root, &previous)
    };
    let keep = found.is_some() && !previous.is_empty();
    let target = found.unwrap_or_else(|| all_item.clone().unwrap_or(root));
    tree.select_item(&target);
    tree.set_focused_item(&target);
    tree.ensure_visible(&target);
    state.selected_feed = if keep { Some(previous) } else { None };
    // Record what this build shows so refresh completion can
    // skip (or patch) instead of rebuilding: computed over
    // the same feeds the nodes above were filed from.
    let (struct_sig, counts_sig) = tree_signatures(&feeds, db);
    state.tree_struct_sig = struct_sig;
    state.tree_counts_sig = counts_sig;
}

/// Tree gate shared by the per-feed live update and the AllDone
/// completion (Python's fast paths): a no-change batch skips the
/// rebuild entirely — a full rebuild disturbs screen-reader
/// focus — and a counts-only change patches the labels in place.
/// Anything structural rebuilds. Callers reload `state.feeds`
/// first so the signatures compare against current data.
fn refresh_tree_gate(state: &mut State, tree: &TreeCtrl) {
    let gate = match state.db.as_ref() {
        Some(db) => Some(tree_signatures(&state.feeds, db)),
        None => None,
    };
    match gate {
        Some((struct_now, counts_now))
            if struct_now == state.tree_struct_sig && counts_now == state.tree_counts_sig => {}
        Some((struct_now, counts_now))
            if struct_now == state.tree_struct_sig && patch_tree_labels(state, tree) =>
        {
            state.tree_counts_sig = counts_now;
        }
        _ => {
            rebuild_tree(state, tree);
        }
    }
}

/// (Re)build the article list's columns from a layout
/// (core/article_columns.rs). Title is pinned first. Header
/// labels pass through t() (Audit 8 S10).
fn set_list_columns(list: &ListCtrl, layout: &[blindrss_core::article_columns::ColumnLayout]) {
    list.clear_all();
    for (i, col) in blindrss_core::article_columns::visible_columns(layout)
        .iter()
        .enumerate()
    {
        list.insert_column(i as i64, &t(&col.label), ListColumnFormat::Left, col.width);
    }
}

/// Columns from the global configured layout.
fn setup_article_columns(list: &ListCtrl) {
    let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
    let layout = blindrss_core::article_columns::layout_from_config(&cfg);
    set_list_columns(list, &layout);
}

/// The feed id when the current view is exactly one feed
/// (Python's `_feed_column_override` gate: the view id must be
/// a plain feed id present in the feed map).
fn single_feed_view_id(state: &State) -> Option<String> {
    let sel = state.selected_feed.as_deref()?;
    if sel == "favorites:all"
        || sel.starts_with("cat:")
        || sel.starts_with("smart:")
        || blindrss_core::db::is_deleted_view_id(sel)
    {
        return None;
    }
    if state.feeds.iter().any(|f| f.id == sel) {
        Some(sel.to_string())
    } else {
        None
    }
}

/// The column layout effective for the current view (Audit 8
/// S03): a single-feed view uses the feed's own layout when
/// the feed has one; every other view (All, category,
/// favorites, smart, virtual) uses the global layout.
fn effective_column_layout(state: &State) -> Vec<blindrss_core::article_columns::ColumnLayout> {
    let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
    let global = blindrss_core::article_columns::layout_from_config(&cfg);
    let feed_layout = single_feed_view_id(state).and_then(|fid| {
        let db = state.db.as_ref()?;
        let settings = db.feed_settings(&fid).ok()?;
        blindrss_core::article_columns::feed_layout_from_settings(&settings)
    });
    blindrss_core::article_columns::resolve_for_view(&global, feed_layout)
}

/// Columns for the current view (per-feed override aware).
fn setup_article_columns_for_view(state: &State, list: &ListCtrl) {
    let layout = effective_column_layout(state);
    set_list_columns(list, &layout);
}

/// One article cell for a column key.
fn article_cell(
    a: &Article,
    key: &str,
    feed_titles: &std::collections::HashMap<&str, &str>,
    date_clock: (i64, i64),
) -> String {
    match key {
        "author" => a.author.clone().unwrap_or_default(),
        "media" => a
            .media_type
            .clone()
            .filter(|t| !t.is_empty())
            .or_else(|| {
                if a.media_url.as_deref().is_some_and(|m| !m.is_empty()) {
                    Some(t("Media"))
                } else {
                    None
                }
            })
            .unwrap_or_default(),
        "date" => blindrss_core::postprocess::humanize_article_date(
            a.date.as_deref().unwrap_or(""),
            date_clock.0,
            date_clock.1,
        ),
        "feed" => feed_titles
            .get(a.feed_id.as_str())
            .copied()
            .unwrap_or(&a.feed_id)
            .to_string(),
        "description" => a
            .description
            .as_deref()
            .map(blindrss_core::extract::html_to_text)
            .map(|d| d.split_whitespace().collect::<Vec<_>>().join(" "))
            .unwrap_or_default(),
        "status" => {
            let mut parts = vec![if a.is_read { t("Read") } else { t("Unread") }];
            if a.is_favorite {
                parts.push(t("Favorite"));
            }
            parts.join(", ")
        }
        _ => a.title.clone(),
    }
}

/// Article-list page size (Python's `article_page_size`).
const ARTICLE_PAGE: usize = 400;

/// The current article-list view as a core query (Audit 8
/// Task 11): tree scope + read/media filters + display sort +
/// active search, composed in SQL by
/// `Db::articles_view_page`, so every view pages in actual
/// display order — the Audit 7 gate that only let the
/// unfiltered date-descending view page is gone (G03/G04).
fn view_query(state: &State) -> blindrss_core::db::ArticleQuery {
    use blindrss_core::db::ViewScope;
    let scope = match state.selected_feed.as_deref() {
        None => ViewScope::All,
        Some("favorites:all") => ViewScope::Favorites,
        Some(f) if blindrss_core::db::is_deleted_view_id(f) => ViewScope::Deleted,
        Some(f) => match f.strip_prefix("cat:") {
            Some(path) => ViewScope::Category(path.to_string()),
            None => match f.strip_prefix("smart:") {
                Some(id) => ViewScope::Smart(id.to_string()),
                None => ViewScope::Feed(f.to_string()),
            },
        },
    };
    blindrss_core::db::ArticleQuery {
        scope,
        read_filter: state.read_filter,
        media_filter: state.media_filter,
        sort_by: state.sort_by.clone(),
        ascending: state.sort_ascending,
        search_terms: state.search_terms.clone(),
        search_title_only: state.search_title_only,
        collapse_duplicate_titles: state.collapse_duplicate_titles,
    }
}

/// Python's `_article_search_text` + `_filter_articles` as an
/// in-memory predicate, for the whole-load views (merged
/// recommendations, the recommendations view) that bypass the
/// SQL view query: EVERY term must appear in the title, body,
/// description, author, article/media URLs or feed title —
/// titles only in title_only mode.
fn article_matches_terms(
    a: &Article,
    terms: &[String],
    title_only: bool,
    feed_titles: &std::collections::HashMap<&str, &str>,
) -> bool {
    if terms.is_empty() {
        return true;
    }
    let title = a.title.to_lowercase();
    if title_only {
        return terms.iter().all(|t| title.contains(t.as_str()));
    }
    let mut text = title;
    for part in [
        a.content.as_deref(),
        a.description.as_deref(),
        a.author.as_deref(),
        Some(a.url.as_str()),
        a.media_url.as_deref(),
        feed_titles.get(a.feed_id.as_str()).copied(),
    ]
    .into_iter()
    .flatten()
    {
        text.push(' ');
        text.push_str(&part.to_lowercase());
    }
    terms.iter().all(|t| text.contains(t.as_str()))
}

/// Display-order sort for whole-load views (merged
/// recommendations, the recommendations view): Python's
/// `_sort_articles_for_display` — stabilize by recency
/// (date DESC, id DESC), then a STABLE primary-key sort whose
/// direction flips only the key comparison, so ties keep
/// recency order in both directions. (The old code reversed
/// the whole vec for descending, flipping ties too.) Paged
/// views never come through here: their order is the SQL
/// ORDER BY in core, which encodes the same rule.
fn sort_for_display(
    loaded: &mut [Article],
    sort_by: &str,
    ascending: bool,
    feed_titles: &std::collections::HashMap<&str, &str>,
) {
    loaded.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| b.id.cmp(&a.id)));
    fn keyed(loaded: &mut [Article], ascending: bool, key: impl Fn(&Article) -> String) {
        if ascending {
            loaded.sort_by_key(&key);
        } else {
            loaded.sort_by_key(|a| std::cmp::Reverse(key(a)));
        }
    }
    match sort_by {
        "date" => {
            if ascending {
                loaded.sort_by(|a, b| a.date.cmp(&b.date).then_with(|| a.id.cmp(&b.id)));
            }
        }
        "name" => keyed(loaded, ascending, |a| a.title.trim().to_lowercase()),
        "author" => keyed(loaded, ascending, |a| {
            a.author.as_deref().unwrap_or("").trim().to_lowercase()
        }),
        "description" => keyed(loaded, ascending, |a| {
            article_cell(a, "description", feed_titles, (0, 0)).to_lowercase()
        }),
        "status" => keyed(loaded, ascending, |a| {
            if a.is_read { "read" } else { "unread" }.to_string()
        }),
        "feed" => keyed(loaded, ascending, |a| {
            feed_titles
                .get(a.feed_id.as_str())
                .copied()
                .unwrap_or("")
                .trim()
                .to_lowercase()
        }),
        _ => {}
    }
}

/// Insert list rows for `rows` starting at display index
/// `start` (shared by the refill fill and Load More appends).
/// The title cell carries Python's display title and the Media
/// cell its playback annotation (Audit 8 G11), both composed
/// from the precomputed `annotations` — no database work
/// happens here.
/// The article list's row store: one Vec of cell strings per row
/// (column 0 = title). The list is virtual (lag report,
/// 2026-11-30): inserting 400 rows x 7 columns was ~2,800 native
/// calls, each an accessibility event NVDA had to process, which
/// cost 0.2-0.4 s per refill hidden and over 0.6 s with NVDA
/// tracking the window. Now a refill sets one item count and the
/// control asks for the cells it shows.
type ListRows = Rc<RefCell<Vec<Vec<String>>>>;

/// Wire the article list's text callback to the row store.
fn attach_list_rows(list: &ListCtrl, rows: &ListRows) {
    let rows = rows.clone();
    list.set_virtual_text_callback(move |item, col| {
        // try_borrow: a write in progress shows an empty cell for
        // one paint instead of panicking; writers never call into
        // the control while holding the borrow.
        rows.try_borrow()
            .ok()
            .and_then(|r| {
                r.get(item.max(0) as usize)
                    .and_then(|row| row.get(col.max(0) as usize))
                    .cloned()
            })
            .unwrap_or_default()
    });
}

/// Replace every row. Count 0 first drops the old rows'
/// selection/focus states, as deleting real items did.
fn list_replace_rows(state: &State, list: &ListCtrl, rows: Vec<Vec<String>>) {
    let n = rows.len() as i64;
    list.set_item_count(0);
    *state.list_rows.borrow_mut() = rows;
    list.set_item_count(n);
    if n > 0 {
        list.refresh_items(0, n - 1);
    }
}

/// Truncate to `len` rows, then append `rows`.
fn list_splice_rows(state: &State, list: &ListCtrl, len: usize, rows: Vec<Vec<String>>) {
    let n = {
        let mut store = state.list_rows.borrow_mut();
        store.truncate(len);
        store.extend(rows);
        store.len() as i64
    };
    list.set_item_count(n);
    if n > len as i64 {
        list.refresh_items(len as i64, n - 1);
    }
}

fn list_cell(state: &State, row: usize, col: usize) -> String {
    state
        .list_rows
        .borrow()
        .get(row)
        .and_then(|r| r.get(col))
        .cloned()
        .unwrap_or_default()
}

fn list_set_cell(state: &State, list: &ListCtrl, row: usize, col: usize, text: &str) {
    {
        let mut store = state.list_rows.borrow_mut();
        let Some(cells) = store.get_mut(row) else {
            return;
        };
        if cells.len() <= col {
            cells.resize(col + 1, String::new());
        }
        cells[col] = text.to_string();
    }
    list.refresh_item(row as i64);
}

/// The "Load more items (Enter)" placeholder row.
fn load_more_row() -> Vec<String> {
    vec![t("Load more items (Enter)")]
}

/// Cell text for article rows, column order = `visible`.
fn article_row_cells(
    rows: &[Article],
    feed_titles: &std::collections::HashMap<&str, &str>,
    visible: &[&blindrss_core::article_columns::ColumnLayout],
    annotations: &RowAnnotations,
) -> Vec<Vec<String>> {
    let date_clock = (now_unix(), local_utc_offset_secs());
    rows.iter()
        .map(|a| {
            let mut cells = Vec::with_capacity(visible.len().max(1));
            cells.push(annotations.title_for(a));
            for col in visible.iter().skip(1) {
                cells.push(if col.key == "media" {
                    annotations.media_for(a)
                } else {
                    article_cell(a, &col.key, feed_titles, date_clock)
                });
            }
            cells
        })
        .collect()
}

/// Refresh the row-annotation cache for `ids` (Audit 8 G11):
/// one playback-state scan and one grouped chapter-count
/// query, merged into what earlier pages already computed —
/// Python's `_refresh_playback_states_cache` runs the same
/// single scan per list load.
fn refresh_row_annotations(state: &mut State, ids: &[String]) {
    let Some(db) = state.db.as_ref() else {
        return;
    };
    if let Ok(all) = db.all_playback_states() {
        state.row_annotations.states = all.into_iter().collect();
    }
    if let Ok(counts) = db.chapter_counts(ids) {
        state.row_annotations.chapter_counts.extend(counts);
    }
}

/// Append the next page of the current view (activation of
/// the "Load more items (Enter)" placeholder row).
fn load_more_articles(state: &mut State, list: &ListCtrl) {
    let offset = state.articles.len();
    if state.view_total <= offset as i64 {
        return;
    }
    let Some(db) = state.db.as_ref() else { return };
    // The same composed view query as the refill: the next page
    // continues the exact display order the first page started,
    // whatever filter/sort/search is active (Audit 8 G03/G04).
    let page = db
        .articles_view_page(&view_query(state), ARTICLE_PAGE, offset)
        .unwrap_or_default();
    if page.is_empty() {
        // The library shrank under the view (deletions since
        // the count was taken): stop offering more. The
        // placeholder row at `offset` goes.
        state.view_total = offset as i64;
        list_splice_rows(state, list, offset, Vec::new());
        return;
    }
    // Appended pages reuse the render's annotation cache,
    // extended with this page's chapter counts (G11: the
    // precompute is shared, never redone per row). Refreshed
    // before the feed-title map borrows the feed list.
    let ids: Vec<String> = page.iter().map(|a| a.id.clone()).collect();
    refresh_row_annotations(state, &ids);
    let feed_titles: std::collections::HashMap<&str, &str> = state
        .feeds
        .iter()
        .map(|f| (f.id.as_str(), f.title.as_str()))
        .collect();
    let layout = effective_column_layout(state);
    let visible = blindrss_core::article_columns::visible_columns(&layout);
    let mut cells = article_row_cells(&page, &feed_titles, &visible, &state.row_annotations);
    drop(feed_titles);
    state.articles.extend(page);
    if state.view_total > state.articles.len() as i64 {
        cells.push(load_more_row());
    }
    // The placeholder row sat at `offset`; the new rows replace it.
    list_splice_rows(state, list, offset, cells);
    // Land the user on the first new row.
    list.set_item_state(
        offset as i64,
        ListItemState::Selected | ListItemState::Focused,
        ListItemState::Selected | ListItemState::Focused,
    );
    list.ensure_visible(offset as i64);
}

/// The signed-in YouTube account key from a loaded config
/// ("" when signed out).
fn youtube_account_key(cfg: &blindrss_core::config::Config) -> String {
    blindrss_core::youtube_account::account_key(cfg.get_str("youtube_account_refresh_token", ""))
}

/// Whether a category view includes the YouTube account's
/// recommendations (Python's wrapper `_view`): the account
/// category itself, or any ancestor of it.
fn category_includes_recommendations(cfg: &blindrss_core::config::Config, path: &str) -> bool {
    let category = cfg.get_str("youtube_account_category", "YouTube");
    let category = if category.is_empty() {
        "YouTube"
    } else {
        category
    };
    category == path || category.starts_with(&format!("{path}{}", blindrss_core::CATEGORY_PATH_SEP))
}

/// Which recommendations a Mark All Read over a view covers,
/// as (account, favorites_only) — Python's wrapper
/// `mark_all_read` marks `_articles(view)` beside the provider
/// mark (Audit 8 D20). None when the view includes no
/// recommendations or no account is signed in.
fn recommendations_mark_scope(
    cfg: &blindrss_core::config::Config,
    filter: Option<&str>,
) -> Option<(String, bool)> {
    let account = youtube_account_key(cfg);
    if account.is_empty() {
        return None;
    }
    match filter {
        None => Some((account, false)),
        Some("favorites:all") => Some((account, true)),
        Some(id) if id == blindrss_core::youtube_account::RECOMMENDATIONS_FEED_ID => {
            Some((account, false))
        }
        Some(view) => {
            let path = view.strip_prefix("cat:")?;
            category_includes_recommendations(cfg, path).then_some((account, false))
        }
    }
}

/// The confirmation prompt for a Mark All Read wrapper
/// (Python's `_confirm_and_mark_all_read` call sites): the
/// main command asks globally; tree context commands name
/// their node — the feed variant falls back to "this feed"
/// when the feed has no title.
fn mark_all_prompt(view: Option<&str>, feed_title: Option<&str>) -> String {
    match view {
        None => "Mark all items in all feeds as read?".to_string(),
        Some(v) => match v.strip_prefix("cat:") {
            Some(path) => format!("Mark all items in category \"{path}\" as read?"),
            None => match feed_title {
                Some(title) if !title.trim().is_empty() => {
                    format!("Mark all items in \"{title}\" as read?")
                }
                _ => "Mark all items in this feed as read?".to_string(),
            },
        },
    }
}

/// Python's Mark All confirmation (wx.MessageBox YES_NO,
/// title "Mark All as Read"): anything but Yes cancels, and
/// the wrappers run this before touching any state, so a
/// cancel provably changes nothing (Audit 8 G05).
fn confirm_mark_all(frame: &Frame, prompt: &str) -> bool {
    let md = MessageDialog::builder(frame, prompt, "Mark All as Read")
        .with_style(MessageDialogStyle::YesNo | MessageDialogStyle::IconQuestion)
        .build();
    let answer = md.show_modal();
    md.destroy();
    answer == ID_YES
}

/// The single Mark All Read operation behind the wrappers
/// (Audit 8 G05): marks exactly the given view scope — None is
/// the global scope. Hosted providers mark remotely on a
/// worker first (feed/category/global route through the
/// provider trait, Audit 8 D23); every other scope, and the
/// local provider entirely, resolves in core
/// (`Db::mark_view_read`), with the recommendations in scope
/// marked in their own table beside it (Audit 8 D20).
fn run_mark_all(
    state: &Rc<RefCell<State>>,
    frame: &Frame,
    tx: &Sender<RefreshMsg>,
    view: Option<String>,
) {
    {
        let st = state.borrow();
        let filter = view.clone();
        let is_feed_view = filter.as_deref().is_some_and(|f| {
            !f.starts_with("cat:")
                && !f.starts_with("smart:")
                && f != "favorites:all"
                && !blindrss_core::db::is_deleted_view_id(f)
                && f != blindrss_core::youtube_account::RECOMMENDATIONS_FEED_ID
        });
        let is_cat_view = filter.as_deref().is_some_and(|f| f.starts_with("cat:"));
        if filter.is_none() || is_feed_view || is_cat_view {
            let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
            if blindrss_core::provider::active_name(&cfg) != "local" {
                // Recommendations are local-only even under a
                // hosted provider (Python's wrapper marks them
                // beside the remote mark — Audit 8 D20).
                if let Some(db) = st.db.as_ref()
                    && let Some((account, favorites_only)) =
                        recommendations_mark_scope(&cfg, filter.as_deref())
                {
                    let _ = db.mark_recommendations_read(&account, favorites_only);
                }
                drop(st);
                frame.set_status_text(&t("Marking all read..."), 0);
                let tx = tx.clone();
                std::thread::spawn(move || {
                    let cfg =
                        blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                    let provider = blindrss_core::provider::get_provider(&cfg, db_path());
                    let result = match filter.as_deref() {
                        None => provider.mark_all_read(None),
                        Some(view) if view.starts_with("cat:") => {
                            provider.mark_category_read(view.strip_prefix("cat:").unwrap_or(""))
                        }
                        Some(feed_id) => provider.mark_all_read(Some(feed_id)),
                    };
                    let _ = tx.send(RefreshMsg::ProviderAction(
                        result.map(|n| format!("Marked {n} articles read")),
                    ));
                });
                return;
            }
        }
    }
    let mut st = state.borrow_mut();
    let mut count = 0;
    if let Some(db) = st.db.as_ref() {
        count = db.mark_view_read(view.as_deref()).unwrap_or(0);
        // Recommendations in scope are marked in their own
        // table, persisted (Audit 8 D20 — Python's wrapper
        // mark_all_read).
        let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
        if let Some((account, favorites_only)) = recommendations_mark_scope(&cfg, view.as_deref()) {
            count += db
                .mark_recommendations_read(&account, favorites_only)
                .unwrap_or(0);
        }
        // The wrappers' scopes always cover the displayed view
        // (global covers everything; the context scope IS the
        // current view), so the shown rows flip with the store.
        // Exception: from the Deleted view a global Mark All
        // Read still marks live articles, but the shown
        // tombstone snapshots keep their deletion-time state —
        // flipping them here would claim a change the store
        // never made.
        if !state_is_deleted_view(&st) {
            for a in st.articles.iter_mut() {
                a.is_read = true;
            }
        }
    }
    frame.set_status_text(
        &t("Marked {count} articles read").replace("{count}", &count.to_string()),
        0,
    );
}

/// Merge recommendation rows into an article list and put the
/// whole list in the standard display order (date DESC, id
/// DESC — the order the SQL queries return). Python's wrapper
/// concatenates its rows into the provider's list and the
/// merged list sorts by the stored (first-recommended) dates.
fn merge_recommendations(mut base: Vec<Article>, extra: Vec<Article>) -> Vec<Article> {
    if extra.is_empty() {
        return base;
    }
    base.extend(extra);
    base.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| b.id.cmp(&a.id)));
    base
}

/// The user's place in the article list, captured by article
/// identity before a rebuild (Python's
/// `_capture_list_view_state`): the selected article, the
/// focused article, and whether the focus sat on the paging
/// placeholder row (which has no article).
#[derive(Clone)]
struct ListPlace {
    selected_id: Option<String>,
    focused_id: Option<String>,
    on_placeholder: bool,
    /// Unvisited top: row 0 focused with nothing selected. It anchors no
    /// article, so the newest article (the new row 0) takes the focus.
    follow_top: bool,
}

impl ListPlace {
    /// A view entered for the first time: its top row, nothing selected.
    fn unvisited() -> Self {
        ListPlace {
            selected_id: None,
            focused_id: None,
            on_placeholder: false,
            follow_top: true,
        }
    }
}

fn capture_list_place(state: &State, list: &ListCtrl) -> ListPlace {
    let id_at = |idx: i64| -> Option<String> {
        if idx < 0 {
            None
        } else {
            state.articles.get(idx as usize).map(|a| a.id.clone())
        }
    };
    let focused_idx = list.get_next_item(
        -1,
        wxdragon::prelude::ListNextItemFlag::All,
        wxdragon::prelude::ListItemState::Focused,
    );
    let selected_id = id_at(list.get_first_selected_item() as i64).or_else(|| {
        state
            .selected_article
            .and_then(|i| state.articles.get(i))
            .map(|a| a.id.clone())
    });
    // Python `_user_focused_row`: the row-0 placeholder focus is not a
    // place the user picked. Anchoring it held focus on the old top
    // article while a refresh added newer ones above it (reported
    // 2026-11-09: Python's focus follows the newest article).
    let follow_top = focused_idx == 0 && selected_id.is_none();
    ListPlace {
        focused_id: if follow_top {
            None
        } else {
            id_at(focused_idx as i64)
        },
        selected_id,
        on_placeholder: focused_idx >= 0 && focused_idx as usize == state.articles.len(),
        follow_top,
    }
}

/// Put the captured place back after a rebuild (Python's
/// `_restore_list_view`): re-select and re-focus the same
/// articles at their new indices and make the focused row
/// visible. An article that left the view restores nothing —
/// the refill's own first-row placeholder focus stands.
/// wxdragon exposes no top-item getter, so scroll position
/// follows the focused row via ensure_visible; that row is
/// the one the screen reader tracks.
fn restore_list_place(state: &mut State, list: &ListCtrl, place: &ListPlace) {
    if place.on_placeholder && state.view_total > state.articles.len() as i64 {
        // Python's _restore_load_more_focus: the placeholder
        // row is the place; keep it selected and focused.
        let at = state.articles.len() as i64;
        list.set_item_state(
            at,
            wxdragon::prelude::ListItemState::Selected | wxdragon::prelude::ListItemState::Focused,
            wxdragon::prelude::ListItemState::Selected | wxdragon::prelude::ListItemState::Focused,
        );
        list.ensure_visible(at);
        return;
    }
    if let Some(id) = &place.selected_id
        && let Some(idx) = state.articles.iter().position(|a| &a.id == id)
    {
        state.selected_article = Some(idx);
        list.set_item_state(
            idx as i64,
            wxdragon::prelude::ListItemState::Selected,
            wxdragon::prelude::ListItemState::Selected,
        );
    }
    if let Some(id) = place.focused_id.as_ref().or(place.selected_id.as_ref())
        && let Some(idx) = state.articles.iter().position(|a| &a.id == id)
    {
        list.set_item_state(
            idx as i64,
            wxdragon::prelude::ListItemState::Focused,
            wxdragon::prelude::ListItemState::Focused,
        );
        list.ensure_visible(idx as i64);
    } else if place.follow_top && !state.articles.is_empty() {
        // Unvisited top: focus follows the newest article, also while the
        // list has keyboard focus (the screen reader then reads it).
        list.set_item_state(
            0,
            wxdragon::prelude::ListItemState::Focused,
            wxdragon::prelude::ListItemState::Focused,
        );
        list.ensure_visible(0);
    }
}

/// The place to restore after a refill of `state.selected_feed`. Same
/// view: the place just captured. A different view: the captured place
/// belongs to the view being LEFT (its rows are still on screen), so it
/// is kept for that view and the new one starts at its own remembered
/// place. Capturing across views moved All Articles to whatever article
/// another folder was on (reported 2026-11-09; Python keeps a place per
/// view).
fn place_for_view(state: &mut State, captured: ListPlace) -> ListPlace {
    let view = state.selected_feed.clone();
    let (place, switched) = switch_view_place(
        &mut state.shown_view,
        &mut state.view_places,
        view,
        captured,
    );
    if switched {
        // The old index points into the previous view's rows.
        state.selected_article = None;
    }
    place
}

fn switch_view_place(
    shown: &mut Option<Option<String>>,
    places: &mut std::collections::HashMap<Option<String>, ListPlace>,
    view: Option<String>,
    captured: ListPlace,
) -> (ListPlace, bool) {
    if shown.as_ref() == Some(&view) {
        return (captured, false);
    }
    if let Some(left) = shown.replace(view.clone()) {
        places.insert(left, captured);
    }
    let place = places
        .get(&view)
        .cloned()
        .unwrap_or_else(ListPlace::unvisited);
    (place, true)
}

fn refill_articles(state: &mut State, list: &ListCtrl) {
    // Brandon's report (2026-11-07): a refresh finishing
    // while he reads through the list rebuilt the rows and
    // dumped him back at the first article. Every Python
    // rebuild captures the place first and restores it after
    // (_capture_list_view_state / _restore_list_view); the
    // port's refill did neither. Capture/restore here, in the
    // one funnel every rebuild goes through, so refresh
    // completions (and every other refill) keep the place.
    let captured = capture_list_place(state, list);
    let place = place_for_view(state, captured);
    state.reader_generation = state.reader_generation.wrapping_add(1);
    state.pending_fulltext = None;
    // Freeze/Thaw around the whole fill: without it every
    // inserted row repaints the control — arrowing between
    // categories froze for ~1s at a time on big categories.
    // Python wraps its fills the same way
    // (gui/reader_performance.py).
    list.freeze();
    refill_inner(state, list);
    list.thaw();
    restore_list_place(state, list, &place);
}

fn refill_inner(state: &mut State, list: &ListCtrl) {
    // Columns are rebuilt only when the layout config changed;
    // the common refill just clears the rows (clear_all also
    // tears down and recreates every column).
    let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
    // The signature covers the global layout AND the current
    // feed's own layout (Audit 8 S03), so switching feeds or
    // editing a feed's columns rebuilds the column set.
    let mut sig = serde_json::to_string(
        cfg.raw()
            .get("article_columns")
            .unwrap_or(&serde_json::Value::Null),
    )
    .unwrap_or_default();
    if let Some(fid) = single_feed_view_id(state) {
        let feed_cols = state
            .db
            .as_ref()
            .and_then(|db| db.feed_settings(&fid).ok())
            .and_then(|s| {
                s.get("columns")
                    .map(|c| serde_json::to_string(c).unwrap_or_default())
            })
            .unwrap_or_default();
        sig.push('|');
        sig.push_str(&fid);
        sig.push('|');
        sig.push_str(&feed_cols);
    }
    if sig != state.cols_sig {
        setup_article_columns_for_view(state, list);
        state.cols_sig = sig;
    }
    list_replace_rows(state, list, Vec::new());
    state.articles.clear();
    // Paging state belongs to the view being built; only the
    // paged paths below re-arm it.
    state.view_total = -1;
    let Some(db) = state.db.as_ref() else { return };
    let filter = state.selected_feed.as_deref();
    // YouTube Recommendations virtual feed: its rows live in
    // their own table, so it keeps the whole-load path (with
    // the in-memory filter/sort/search pipeline).
    if filter == Some(blindrss_core::youtube_account::RECOMMENDATIONS_FEED_ID) {
        let token = blindrss_core::config::Config::load(&config_path())
            .unwrap_or_default()
            .get_str("youtube_account_refresh_token", "")
            .to_string();
        let account = blindrss_core::youtube_account::account_key(&token);
        let loaded = db.recommendations(&account).unwrap_or_default();
        return finish_refill(state, list, loaded);
    }
    // Merged-recommendation views (Audit 8 D19) load whole and
    // date-sort like Python's wrapper, so they do not page; the
    // merge base is no longer capped either (Audit 8 G03) — the
    // whole view loads, then finish_refill's pipeline applies
    // search/filters/sort in memory, recommendations included.
    let account = youtube_account_key(&cfg);
    // Favorites merge whenever favorite recommendations exist
    // (Audit 8 G06/D19 — including favorites that fell out of
    // the latest snapshot, so no snapshot gate here).
    if filter == Some("favorites:all") && !account.is_empty() {
        let favs = db.favorite_recommendations(&account).unwrap_or_default();
        if !favs.is_empty() {
            let loaded = db.favorites(WHOLE_VIEW).unwrap_or_default();
            return finish_refill(state, list, merge_recommendations(loaded, favs));
        }
    }
    if !account.is_empty() && db.has_recommendation_snapshot(&account).unwrap_or(false) {
        if let Some(path) = filter.and_then(|f| f.strip_prefix("cat:"))
            && category_includes_recommendations(&cfg, path)
        {
            let loaded = db
                .articles_for_category_light(path, WHOLE_VIEW)
                .unwrap_or_default();
            let recs = db.recommendations_merged(&account).unwrap_or_default();
            return finish_refill(state, list, merge_recommendations(loaded, recs));
        }
        if filter.is_none() {
            let loaded = db.articles_light(None, WHOLE_VIEW).unwrap_or_default();
            let recs = db.recommendations_merged(&account).unwrap_or_default();
            if !recs.is_empty() {
                return finish_refill(state, list, merge_recommendations(loaded, recs));
            }
        }
    }
    // Plain subscribed-feed view under a hosted provider:
    // recovered archive episodes merge into the ordinary
    // read (Python's `_merge_hosted_archive_articles`,
    // Audit 8 Task 27, F02) — the same merge the provider
    // layer performs, applied to the window's own cache so
    // the rows the user sees carry them too. The merged
    // view loads whole and runs the in-memory pipeline,
    // like Python's provider returns; a feed with no
    // stored episodes keeps the paged path below.
    if let Some(feed_id) = filter.filter(|f| {
        *f != "favorites:all"
            && !f.starts_with("cat:")
            && !f.starts_with("smart:")
            && !blindrss_core::db::is_deleted_view_id(f)
    }) {
        let scope = blindrss_core::archive_store::scope_for_config(&cfg);
        if !scope.is_empty()
            && blindrss_core::archive_store::has_entries(&db_path(), &scope, feed_id)
                .unwrap_or(false)
            && let Ok(merged) = blindrss_core::archive_store::merge_articles(
                &db_path(),
                &scope,
                feed_id,
                db.articles_light(Some(feed_id), WHOLE_VIEW)
                    .unwrap_or_default(),
            )
        {
            return finish_refill(state, list, merged);
        }
    }
    // Every other view — All, feed, category (Python's
    // membership clause lives in the core query), favorites,
    // smart folder — pages through the unified view query in
    // actual display order (Audit 8 G03/G04).
    let query = view_query(state);
    state.view_total = db.articles_view_count(&query).unwrap_or(-1);
    let loaded = db
        .articles_view_page(&query, ARTICLE_PAGE, 0)
        .unwrap_or_default();
    finish_refill_ordered(state, list, loaded);
}

/// Whole-view load bound for the merged-recommendation paths:
/// deliberately not a display cap (Audit 8 G03 removed the
/// 300/500 ceilings) — merged views load whole by design
/// (Audit 8 D19), and this only guards against a pathological
/// unbounded read.
const WHOLE_VIEW: usize = 10_000_000;

/// Whole-load pipeline: the in-view search, the view filters
/// (read + media, Python's Ctrl+1..6) and the display sort run
/// in memory over the fully loaded view. Used by the views
/// that load whole (merged recommendations, the
/// recommendations view); paged views compose all of it in
/// SQL instead (`finish_refill_ordered`).
fn finish_refill(state: &mut State, list: &ListCtrl, mut loaded: Vec<Article>) {
    let feed_titles: std::collections::HashMap<&str, &str> = state
        .feeds
        .iter()
        .map(|f| (f.id.as_str(), f.title.as_str()))
        .collect();
    if !state.search_terms.is_empty() {
        let terms = state.search_terms.clone();
        let title_only = state.search_title_only;
        loaded.retain(|a| article_matches_terms(a, &terms, title_only, &feed_titles));
    }
    match state.read_filter {
        1 => loaded.retain(|a| !a.is_read),
        2 => loaded.retain(|a| a.is_read),
        _ => {}
    }
    match state.media_filter {
        1 => loaded.retain(|a| a.media_url.as_deref().is_some_and(|m| !m.is_empty())),
        2 => loaded.retain(|a| a.media_url.as_deref().is_none_or(|m| m.is_empty())),
        _ => {}
    }
    if state.collapse_duplicate_titles {
        loaded = blindrss_core::db::collapse_duplicate_titles(loaded);
    }
    sort_for_display(
        &mut loaded,
        &state.sort_by,
        state.sort_ascending,
        &feed_titles,
    );
    render_refill_rows(state, list, loaded);
}

/// Paged pipeline: the core view query already applied scope,
/// search, filters and display order — render rows as
/// returned, no second in-memory pass (a second pass over one
/// page would corrupt the cross-page order).
fn finish_refill_ordered(state: &mut State, list: &ListCtrl, loaded: Vec<Article>) {
    render_refill_rows(state, list, loaded);
}

/// Render a finished article set into the list and arm the
/// paging placeholder when the view has more rows.
fn render_refill_rows(state: &mut State, list: &ListCtrl, loaded: Vec<Article>) {
    let layout = effective_column_layout(state);
    let visible = blindrss_core::article_columns::visible_columns(&layout);
    // A fresh render replaces the annotation cache wholesale
    // (chapter counts for rows no longer shown are dropped,
    // like Python's per-render refresh). Refreshed before the
    // feed-title map borrows the feed list.
    state.row_annotations = RowAnnotations::default();
    state.deferred_title_row = None;
    state.media_column = visible.iter().position(|c| c.key == "media");
    let ids: Vec<String> = loaded.iter().map(|a| a.id.clone()).collect();
    refresh_row_annotations(state, &ids);
    let feed_titles: std::collections::HashMap<&str, &str> = state
        .feeds
        .iter()
        .map(|f| (f.id.as_str(), f.title.as_str()))
        .collect();
    let mut cells = article_row_cells(&loaded, &feed_titles, &visible, &state.row_annotations);
    drop(feed_titles);
    state.articles = loaded;
    // Paged view with rows still unloaded: Python's trailing
    // placeholder row. It is a display row only — selection
    // plumbing resolves articles through `articles`, where the
    // placeholder index simply has no entry.
    if state.view_total > state.articles.len() as i64 {
        cells.push(load_more_row());
    }
    list_replace_rows(state, list, cells);
    focus_first_row_if_unvisited(list);
}

/// Python `_focus_first_row_if_unvisited`: keep row 0 the
/// list's focused row until a row is selected. With no focused
/// row, Tab into the list makes NVDA say only "Articles list";
/// with row 0 focused (NOT selected — selecting would load the
/// article), the listview announces the row itself on entry.
/// Set only while the list does NOT have keyboard focus (after
/// a render): setting it from a focus handler fires a second
/// item-focus event and NVDA reads the row twice. Skipped while
/// a selection exists or a selected article is remembered (the
/// restore path owns the focused row then). The placeholder
/// focus is not a selection: command plumbing keys off
/// `selected_article`, which only real selection events set —
/// Python's `_user_focused_row` distinction.
fn focus_first_row_if_unvisited(list: &ListCtrl) {
    if list.get_item_count() <= 0 || list.get_first_selected_item() >= 0 {
        return;
    }
    if list.has_focus() {
        return;
    }
    let focused = list.get_next_item(
        -1,
        wxdragon::prelude::ListNextItemFlag::All,
        wxdragon::prelude::ListItemState::Focused,
    );
    if focused != 0 {
        list.set_item_state(
            0,
            wxdragon::prelude::ListItemState::Focused,
            wxdragon::prelude::ListItemState::Focused,
        );
    }
}

// UI translations run on patois (Brandon's order,
// 2026-11-07): the catalogs in app/po compile at build time
// and embed in the binary — no locale folder ships and
// nothing is downloaded at runtime (the old downloadable
// translation-updates lifecycle is superseded). The wx
// manager keeps wxWidgets' own stock strings on the same
// language as the app's catalog.
patois::embed_domain!();
patois::embed_wx_translations!();

/// The app's one WxTranslationManager (the patois wx docs have
/// the app own it, e.g. in a OnceLock). Initialized before any
/// UI is created; Settings reads its language list from here.
static WX_I18N: std::sync::OnceLock<std::sync::Mutex<patois::wx::WxTranslationManager>> =
    std::sync::OnceLock::new();

/// Initialize translations: the manager's initialize picks
/// the system-best language; the saved `language` choice then
/// overrides it when it isn't "auto" (the Settings picker
/// writes it; it applies at launch, Python's requires-restart
/// shape).
fn init_i18n() {
    let mut manager = patois::wx::WxTranslationManager::new("blindrss");
    manager.initialize(WxStdCatalogLoader);
    let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
    let chosen = cfg.get_str("language", "auto").to_string();
    if !chosen.is_empty() && chosen != "auto" {
        manager.set_language(&chosen, WxStdCatalogLoader);
    }
    let _ = WX_I18N.set(std::sync::Mutex::new(manager));
}

/// The UI language code for the language-keyed consumers
/// that aren't gettext: the help guides (docs/help/<code>.md,
/// full codes like pt_BR) and the BLINDRSS_UI_LANGUAGE env for
/// helper processes. The saved `language` choice verbatim, or
/// the system locale when "auto". (The old implementation
/// reduced everything to the primary subtag, which made the
/// nl_BE catalog and guide unreachable; patois' exact codes
/// fix that.)
pub fn ui_language() -> String {
    let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
    let chosen = cfg.get_str("language", "auto").to_string();
    if !chosen.is_empty() && chosen != "auto" {
        return chosen;
    }
    patois::system_locale()
}

/// The languages the Settings picker offers (codes + native
/// names from patois), or just English before init.
pub fn i18n_languages() -> Vec<patois::LanguageInfo> {
    WX_I18N
        .get()
        .and_then(|m| m.lock().ok())
        .map(|m| m.available_languages())
        .unwrap_or_else(|| {
            vec![patois::LanguageInfo {
                code: "en".to_string(),
                name: "English".to_string(),
            }]
        })
}

/// One pass of the background watcher (Python's
/// CookieImportWatcher tick): hands-free cookie imports from
/// Downloads and browser profiles. Runs on a worker thread;
/// findings land in the status bar via StatusNote.
fn run_watcher_once(tx: &std::sync::mpsc::Sender<RefreshMsg>) {
    use blindrss_core::cookies_import as ci;
    let cfg_path = config_path();
    let mut cfg = blindrss_core::config::Config::load(&cfg_path).unwrap_or_default();
    let dir = data_dir();
    let jar = dir.join(ci::SITE_JAR_FILENAME);
    let now_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let cookie_markers = |cfg: &blindrss_core::config::Config| {
        (
            cfg.raw().get("site_cookies_profile_mtimes").cloned(),
            cfg.raw().get("site_cookies_full_profile_mtimes").cloned(),
            cfg.raw().get("site_cookies_full_import_last_run").cloned(),
        )
    };
    let markers_before = cookie_markers(&cfg);
    let mut notes: Vec<String> = Vec::new();
    let mut dirty = false;
    if ci::auto_import_youtube_cookies(&mut cfg, &dir, None, now_s).is_some() {
        notes.push("YouTube cookies imported for yt-dlp".to_string());
        dirty = true;
    }
    if ci::auto_import_downloads(&mut cfg, &jar, None, now_s).is_some() {
        notes.push("Site cookies updated from a Downloads export".to_string());
        dirty = true;
    }
    let stored = ci::auto_import_browser_profiles(&mut cfg, &jar, now_s as i64);
    if stored > 0 {
        notes.push(format!(
            "Site cookies refreshed from browser profiles ({stored} cookies)"
        ));
        dirty = true;
    }
    if cookie_markers(&cfg) != markers_before {
        dirty = true;
    }
    if dirty {
        let _ = cfg.save(&cfg_path);
    }
    if !notes.is_empty() {
        let _ = tx.send(RefreshMsg::StatusNote(notes.join("; ")));
    }
}

fn main() {
    // Debug diagnostics first (Audit 8 S18): when debug_mode
    // is configured, the rotating redacted log and the Windows
    // console are in place before anything can log.
    diag_init();
    // RSS Log (0.1.143): always-on bounded record in the data
    // dir, separate from rss.db/config.json. Initialized before
    // any worker can record; failures to write are dropped.
    {
        let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
        blindrss_core::rss_log::init(
            data_dir().join("rss-log.jsonl"),
            blindrss_core::diagnostics::secrets_from_config(&cfg),
        );
    }
    // Packaged runtime smoke test (Python main.py's
    // --blindrss-runtime-self-test, core/runtime_self_test.py;
    // Audit 8 O15): verify the bundled tools resolve and run and
    // the extraction cascade is healthy, print failures, and exit
    // without opening the GUI.
    if std::env::args().any(|a| a == "--blindrss-runtime-self-test") {
        let errors = blindrss_core::dependency::runtime_smoke_test();
        if errors.is_empty() {
            println!("Runtime self-test passed.");
            return;
        }
        for e in &errors {
            eprintln!("Runtime self-test failed: {e}");
        }
        std::process::exit(1);
    }
    // Chromium v20 helper processes (B17; Python main.py's
    // dispatch of the same flags): an elevated copy of
    // this binary deriving App-Bound master keys, staging
    // locked cookie databases through VSS, or serving the
    // silent scheduled task. All exit before the GUI.
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args
            .iter()
            .any(|a| a == blindrss_core::chromium_v20::KEY_HELPER_FLAG)
        {
            std::process::exit(blindrss_core::chromium_v20::run_key_helper_cli(&args));
        }
        if args
            .iter()
            .any(|a| a == blindrss_core::chromium_v20::VSS_HELPER_FLAG)
        {
            std::process::exit(blindrss_core::chromium_v20::run_vss_copy_cli(&args));
        }
        if args
            .iter()
            .any(|a| a == blindrss_core::chromium_v20::ELEVATED_HELPER_FLAG)
        {
            std::process::exit(blindrss_core::chromium_v20::run_elevated_helper_cli());
        }
    }
    // Panics land in blindrss.log in the data dir instead of dying
    // silently (a screen reader user gets no console to read).
    std::panic::set_hook(Box::new(|info| {
        let msg = if let Some(s) = info.payload().downcast_ref::<&str>() {
            s.to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "unknown panic".to_string()
        };
        let loc = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_default();
        log_line(&format!("PANIC {msg} at {loc}"));
    }));
    log_line(&format!(
        "BlindRSS {} starting; db={} config={}",
        env!("CARGO_PKG_VERSION"),
        db_path().display(),
        config_path().display()
    ));
    // Single instance: hand activation to the running copy
    // and exit when one answers.
    if blindrss_core::single_instance::signal_existing() {
        log_line("BlindRSS already running; activation sent, exiting");
        return;
    }
    let _ = wxdragon::main(|_| {
        // Translations before any UI exists (patois' wx rule).
        init_i18n();
        apply_http_config();
        startup_maintenance();
        let language = ui_language();
        let frame = Frame::builder()
            .with_title("BlindRSS")
            .with_size(Size::new(1100, 700))
            .build();
        // Four status fields, Python's layout (widths
        // [-2, -1, -1, -1]): field 0 keeps every message the
        // app has always shown; field 2 is the live playback
        // status (Audit 8 M15) — written only by the poll in
        // the drain timer, only via set_status_text, so it
        // never moves focus or forces speech.
        let status_bar = frame.create_status_bar(4, 0, -1, "status");
        status_bar.set_status_widths(&[-2, -1, -1, -1]);

        // Tray icon (orange square placeholder artwork; the real
        // app icon ships with the release packaging) with the
        // tray behaviours: popup menu (Show / Refresh All /
        // Exit), double-click restores, close_to_tray vetoes the
        // window close into a hide, start_in_system_tray starts
        // hidden. The handle is shared with the refresh drain
        // for Windows balloon notifications.
        let tray = TaskBarIcon::builder().build();
        // The tray text carries the unread split next to
        // the name (Forgejo #2); plain "BlindRSS" when
        // nothing is unread. Refreshed by the drain tick.
        let tray_split0 = Db::open(&db_path())
            .ok()
            .and_then(|db| db.unread_split().ok())
            .unwrap_or((0, 0));
        // Linux first choice: a StatusNotifierItem (see linux_tray.rs).
        // wx's GtkStatusIcon is a nameless XEmbed plug to a screen
        // reader there, so Enter and the context menu cannot open it;
        // when an SNI host is running, it replaces the wx icon instead
        // of doubling it.
        #[cfg(target_os = "linux")]
        let linux_tray: Option<Rc<linux_tray::LinuxTray>> = linux_tray::spawn(
            linux_tray::Labels {
                unread_template: t("Unread: {count}").to_string(),
                restore: t("&Restore").to_string(),
                player_toggle: t("Show/Hide &Player").to_string(),
                refresh: t("Refresh &Feeds").to_string(),
                play_pause: t("Play/Pause").to_string(),
                stop: t("Stop").to_string(),
                rewind: t("Rewind").to_string(),
                forward: t("Fast Forward").to_string(),
                volume_up: t("Volume Up").to_string(),
                volume_down: t("Volume Down").to_string(),
                exit: t("E&xit").to_string(),
            },
            Db::open(&db_path())
                .ok()
                .and_then(|db| db.unread_count(None).ok())
                .map(|n| n as i64)
                .unwrap_or(0),
            blindrss_core::notify::tray_tooltip(tray_split0.0, tray_split0.1),
        )
        .map(Rc::new);
        #[cfg(target_os = "linux")]
        let use_sni = linux_tray.is_some();
        #[cfg(not(target_os = "linux"))]
        let use_sni = false;
        if !use_sni
            && let Some(bmp) = tray_icon_bitmap()
        {
            tray.set_icon(
                &bmp,
                &blindrss_core::notify::tray_tooltip(tray_split0.0, tray_split0.1),
            );
        }
        const TRAY_SHOW: i32 = 2301;
        const TRAY_REFRESH: i32 = 2302;
        const TRAY_EXIT: i32 = 2303;
        const TRAY_UNREAD: i32 = 2304;
        const TRAY_PLAYER_TOGGLE: i32 = 2305;
        const TRAY_PLAY_PAUSE: i32 = 2306;
        const TRAY_STOP: i32 = 2307;
        const TRAY_REWIND: i32 = 2308;
        const TRAY_FF: i32 = 2309;
        const TRAY_VOL_UP: i32 = 2310;
        const TRAY_VOL_DOWN: i32 = 2311;
        // Tray menu matches Python's gui/tray.py (Batch 41a /
        // Audit 6 G1.4): an "Unread: {count}" label, Restore,
        // Show/Hide Player, Refresh Feeds, then the player
        // transport set. The unread label is refreshed by the
        // drain tick below whenever the total changes.
        let tray_unread0 = Db::open(&db_path())
            .ok()
            .and_then(|db| db.unread_count(None).ok())
            .unwrap_or(0);
        let mut tray_menu = Menu::builder()
            .append_item(
                TRAY_UNREAD,
                &t("Unread: {count}").replace("{count}", &tray_unread0.to_string()),
                "",
            )
            .append_item(TRAY_SHOW, &t("&Restore"), "")
            .append_item(TRAY_PLAYER_TOGGLE, &t("Show/Hide &Player"), "")
            .append_separator()
            .append_item(TRAY_REFRESH, &t("Refresh &Feeds"), "")
            .append_separator()
            .append_item(TRAY_PLAY_PAUSE, &t("Play/Pause"), "")
            .append_item(TRAY_STOP, &t("Stop"), "")
            .append_item(TRAY_REWIND, &t("Rewind"), "")
            .append_item(TRAY_FF, &t("Fast Forward"), "")
            .append_item(TRAY_VOL_UP, &t("Volume Up"), "")
            .append_item(TRAY_VOL_DOWN, &t("Volume Down"), "")
            .append_separator()
            .append_item(TRAY_EXIT, &t("E&xit"), "")
            .build();
        tray_menu.enable_item(TRAY_UNREAD, false);
        if !use_sni {
            tray.set_popup_menu(&mut tray_menu);
        }
        let tray_menu = Rc::new(RefCell::new(tray_menu));
        // Set once the real actions exist (below); the tray menu
        // and close handler consult these slots.
        type ActionSlot = Rc<RefCell<Option<Rc<dyn Fn()>>>>;
        let tray_refresh_slot: ActionSlot = Rc::new(RefCell::new(None));
        let tray_play_slot: ActionSlot = Rc::new(RefCell::new(None));
        // Every shown notification's own activation target
        // (#6): refresh_side_effects registers each one here,
        // and a notification click runs the activation action
        // (filled once activate_article exists) with exactly
        // that notification's payload.
        let notification_center = Rc::new(RefCell::new(NotificationCenter::new()));
        let quit_flag = Rc::new(std::cell::Cell::new(false));
        {
            // wx has no taskbar mouse events on macOS; the tray
            // menu's Show item is the restore path there.
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            if !use_sni {
                let frame_tray = frame;
                tray.on_left_double_click(move |_| {
                    frame_tray.iconize(false);
                    frame_tray.show(true);
                    frame_tray.raise();
                });
            }
        }
        if !use_sni {
            let frame_tray = frame;
            let slot = tray_refresh_slot.clone();
            let play_slot = tray_play_slot.clone();
            let quit = quit_flag.clone();
            tray.on_menu(move |ev| match ev.get_id() {
                x if x == TRAY_SHOW => {
                    frame_tray.iconize(false);
                    frame_tray.show(true);
                    frame_tray.raise();
                }
                x if x == TRAY_REFRESH => {
                    if let Some(action) = slot.borrow().as_ref() {
                        action();
                    }
                }
                x if x == TRAY_PLAYER_TOGGLE => {
                    player::dispatch_command("player.show_hide");
                }
                x if x == TRAY_PLAY_PAUSE => {
                    if !player::dispatch_command("player.play_pause")
                        && let Some(action) = play_slot.borrow().as_ref()
                    {
                        action();
                    }
                }
                x if x == TRAY_STOP => {
                    player::dispatch_command("player.stop");
                }
                x if x == TRAY_REWIND => {
                    player::dispatch_command("player.rewind");
                }
                x if x == TRAY_FF => {
                    player::dispatch_command("player.forward");
                }
                x if x == TRAY_VOL_UP => {
                    player::dispatch_command("player.volume_up");
                }
                x if x == TRAY_VOL_DOWN => {
                    player::dispatch_command("player.volume_down");
                }
                x if x == TRAY_EXIT => {
                    quit.set(true);
                    frame_tray.close(true);
                }
                _ => {}
            });
        }
        {
            // close_to_tray: veto the close and hide instead,
            // unless the quit flag says this close is a real exit
            // (tray Exit or File > Exit).
            let frame_tray = frame;
            let quit = quit_flag.clone();
            frame.bind_internal(EventType::CLOSE_WINDOW, move |ev| {
                let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                // Veto() is only legal on a vetoable close.
                // Forced closes (File/tray Exit close(true), the
                // updater's restart, a Windows session end)
                // arrive with CanVeto() false, and vetoing one
                // breaks wx's contract — the "call to Veto()
                // ignored" debugging-check dialog Brandon hit
                // while updating (2026-11-07). Those closes
                // must simply proceed.
                if cfg.get_bool("close_to_tray", true) && !quit.get() && ev.can_veto() {
                    ev.veto();
                    frame_tray.show(false);
                }
            });
        }
        let tray = Rc::new(tray);

        // Search row on its own panel (Brandon's report,
        // 2026-11-09): the old two-row button panel (Add
        // Feed, Remove Feed, Download, ... — twenty buttons
        // in the tab order) trapped keyboard focus after
        // Alt+Tab: once focus landed on a button there was
        // no Tab path back to the feed tree or article
        // list, and only a restart recovered it. Reparenting
        // the buttons onto a panel did not fix it, so the
        // buttons are gone instead — every one of those
        // actions already lives in the menus, the tree and
        // article context menus, or the shortcut registry.
        // Only the in-view search field and its Search
        // button remain, which have no menu equivalent.
        let search_panel = Panel::builder(&frame).build();
        let search_box = TextCtrl::builder(&search_panel)
            .with_style(TextCtrlStyle::ProcessEnter)
            .build();
        msaa_names::set_name(&search_box, &t("Search"));
        let search_btn = Button::builder(&search_panel)
            .with_label(&t("Search"))
            .build();

        let (tx, rx): (Sender<RefreshMsg>, Receiver<RefreshMsg>) = channel();
        let splitter = SplitterWindow::builder(&frame).build();
        let tree = TreeCtrl::builder(&splitter)
            .with_style(TreeCtrlStyle::HideRoot)
            .build();
        msaa_names::set_name(&tree, &t("Feeds and categories"));
        let right = Panel::builder(&splitter).build();
        let list = ListCtrl::builder(&right)
            .with_style(ListCtrlStyle::Report | ListCtrlStyle::Virtual)
            .build();
        let reader = TextCtrl::builder(&right)
            .with_style(TextCtrlStyle::MultiLine | TextCtrlStyle::ReadOnly | TextCtrlStyle::Rich2)
            .build();
        // The reader's reading-place capture/restore binds
        // AFTER the mark-read focus handler further down
        // (see the "Reading place survives Tab away" block):
        // wx runs dynamically bound handlers for one event
        // in reverse connection order and stops at the first
        // that does not skip, so a focus handler bound here
        // would never run at all.
        msaa_names::set_name(&list, &t("Articles"));
        msaa_names::set_name(&reader, &t("Article text"));

        // Rich reader WebView (opt-in, config full_text_rich_view).
        // Created whenever a backend exists but only shown in rich
        // mode. wxdragon PANICS when creation fails, so the backend
        // check is the gate: no WebView2 runtime / WebKit backend
        // keeps the plain-text reader as the only reader (Python's
        // fallback). Link handling mirrors Python's
        // gui/rich_view_links.py (issue #102): main-frame link clicks
        // go to the system browser; embeds load in view. wxDragon
        // exposes neither IsTargetMainFrame nor the navigation
        // action, so document startup and pending DOM swaps, named
        // sub-frames, and embed-shaped URLs are the discriminators.
        let rich_view: std::rc::Rc<Option<rich_view::RichView>> =
            std::rc::Rc::new(if WebView::is_backend_available(WebViewBackend::Default) {
                Some(rich_view::RichView::new(WebView::builder(&right).build()))
            } else {
                None
            });
        if let Some(wv) = rich_view.as_ref() {
            wv.show(false);
            // Key bridge (Python _RICH_VIEW_KEYS_JS): without it the
            // WebView traps keyboard focus — every article link is a
            // tab stop and WebView2 swallows Shift+Tab / F6 / ALT.
            wv.add_user_script(
                RICH_VIEW_KEYS_JS,
                WebViewUserScriptInjectionTime::AtDocumentStart,
            );
            let frame_keys = frame;
            let tree_keys = tree;
            let list_keys = list;
            wv.on_script_message_received(move |data| {
                let Some(msg) = data.get_string() else { return };
                match msg.as_str() {
                    "__focus_list" | "__escape" => {
                        list_keys.set_focus();
                    }
                    // Tab past the last link wraps to the first
                    // pane, as wx's own traversal would.
                    "__focus_tree" | "__tab_out" => {
                        tree_keys.set_focus();
                    }
                    "__toggle_rich" => {
                        frame_keys.process_menu_command(M_RICH_VIEW);
                    }
                    _ => data.event.event.skip(true),
                }
            });
            let frame_nav = frame;
            let view_nav = wv.clone();
            wv.on_navigating(move |data| {
                if view_nav.is_loading() {
                    return;
                }
                let Some(url) = data.get_url() else { return };
                if !data.get_target().unwrap_or_default().is_empty() {
                    return; // named sub-frame: let it load
                }
                if rich_embed_url(&url) {
                    return; // social/player embeds render in view
                }
                if let Some(safe) = rich_external_url(&url) {
                    data.event.event.veto();
                    open_article_link(&frame_nav, &safe);
                }
            });
            let frame_win = frame;
            wv.on_new_window(move |data| {
                if let Some(url) = data.get_url()
                    && let Some(safe) = rich_external_url(&url)
                {
                    open_article_link(&frame_win, &safe);
                }
            });
        }

        let right_sizer = BoxSizer::builder(Orientation::Vertical).build();
        right_sizer.add(&list, 1, SizerFlag::Expand | SizerFlag::All, 2);
        right_sizer.add(&reader, 2, SizerFlag::Expand | SizerFlag::All, 2);
        if let Some(wv) = rich_view.as_ref() {
            right_sizer.add(&wv.view(), 2, SizerFlag::Expand | SizerFlag::All, 2);
        }
        right.set_sizer(right_sizer, true);
        splitter.split_vertically(&tree, &right, 280);

        let sizer = BoxSizer::builder(Orientation::Vertical).build();
        let search_row = BoxSizer::builder(Orientation::Horizontal).build();
        search_row.add(&search_box, 1, SizerFlag::All, 4);
        search_row.add(&search_btn, 0, SizerFlag::All, 4);
        search_panel.set_sizer(search_row, true);
        sizer.add(&search_panel, 0, SizerFlag::Expand | SizerFlag::All, 0);
        sizer.add(&splitter, 1, SizerFlag::Expand | SizerFlag::All, 0);
        frame.set_sizer(sizer, true);
        {
            // Search field visibility persists (show_search_field,
            // default shown).
            let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
            if !cfg.get_bool("show_search_field", true) {
                search_panel.show(false);
            }
        }

        let state = Rc::new(RefCell::new(State {
            db: None,
            store_path: db_path(),
            feeds: Vec::new(),
            articles: Vec::new(),
            selected_feed: None,
            selected_article: None,
            refreshing: false,
            focus_list: false,
            focus_reader: false,
            remember_last_feed: false,
            cancel_refresh: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            refresh_stopped: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            last_refresh_end: None,
            sched_attempts: std::collections::HashMap::new(),
            refresh_paused_until: None,
            read_filter: 0,
            media_filter: 0,
            sort_by: "date".to_string(),
            sort_ascending: false,
            collapse_duplicate_titles: false,
            view_total: -1,
            search_terms: Vec::new(),
            search_title_only: false,
            ctx_mark: None,
            find_query: String::new(),
            pending_play: None,
            pending_queue: None,
            pending_play_gen: 0,
            refresh_new: Vec::new(),
            refresh_new_total: 0,
            refresh_failed: false,
            refresh_total: 0,
            refresh_seen: std::collections::HashSet::new(),
            search_focused: false,
            expanded_cats: std::collections::HashSet::new(),
            collapsed_cats: std::collections::HashSet::new(),
            cols_sig: String::new(),
            refill_pending: false,
            list_rows: ListRows::default(),
            shown_view: None,
            view_places: std::collections::HashMap::new(),
            menu_label_bases: std::collections::HashMap::new(),
            reader_cache: blindrss_core::reader_cache::ReaderCache::default(),
            rich_reader: blindrss_core::reader_cache::RichReaderCache::default(),
            reader_generation: 0,
            pending_fulltext: None,
            auto_load: None,
            row_annotations: RowAnnotations::default(),
            deferred_title_row: None,
            live_status_shown: String::new(),
            media_column: None,
            reader_place: ReaderPlace::default(),
            pending_restore: None,
            tree_struct_sig: String::new(),
            tree_counts_sig: String::new(),
        }));
        attach_list_rows(&list, &state.borrow().list_rows);

        // A staged restore (Python backup.py semantics) applies
        // before the database opens; the replaced files are kept
        // as .pre-restore siblings. It swaps the database the app is
        // about to open, which need not be <data_dir>/rss.db.
        let path = db_path();
        let _ = blindrss_core::maintenance::apply_pending_restore(&data_dir(), &path);
        // Open the database and populate (creating it on a fresh
        // install, as Python does).
        {
            let mut st = state.borrow_mut();
            match Db::open_or_create(&path) {
                Ok(db) => {
                    // Hosted isolation: with Local active, the
                    // base database must not carry hosted-cache
                    // rows (older syncs wrote every account into
                    // it). Each hosted account keeps its own
                    // cache file and its server is authoritative,
                    // so the strays are dropped before the tree
                    // loads.
                    {
                        let cfg =
                            blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                        if blindrss_core::provider::active_name(&cfg) == "local" {
                            let _ = db.purge_hosted_rows();
                        }
                    }
                    st.feeds = db.feeds().unwrap_or_default();
                    st.db = Some(db);
                    frame.set_status_text(
                        &t("Loaded {path}").replace("{path}", &path.display().to_string()),
                        0,
                    );
                }
                Err(e) => {
                    frame.set_status_text(
                        &t("Could not open database: {e}").replace("{e}", &e.to_string()),
                        0,
                    );
                }
            }
        }
        // Startup state restore (Python parity): reopen on the
        // feed that was selected when the app last closed, when
        // the user opted in with remember_last_feed.
        {
            let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
            let mut st = state.borrow_mut();
            st.remember_last_feed = cfg.get_bool("remember_last_feed", false);
            st.sort_by = cfg.get_str("article_sort_by", "date").to_string();
            st.sort_ascending = cfg.get_bool("article_sort_ascending", false);
            st.collapse_duplicate_titles = cfg.get_bool("collapse_duplicate_titles", false);
            if st.remember_last_feed {
                let last = cfg.get_str("last_selected_feed", "");
                if !last.is_empty() {
                    // Shared-format decode (Audit 8 G20): a
                    // Python-written `category:` id and an
                    // `unread:`/`read:` filter prefix restore the
                    // category view and the read filter instead of
                    // being treated as a feed id / ignored.
                    let (selected, read_filter) = restored_view_state(last);
                    st.selected_feed = selected;
                    st.read_filter = read_filter;
                }
            }
        }
        {
            let mut st = state.borrow_mut();
            rebuild_tree(&mut st, &tree);
            refill_articles(&mut st, &list);
        }

        // Track search-box focus so the list's Backspace
        // shortcut never eats text editing there.
        {
            let state_sf = state.clone();
            search_box.on_set_focus(move |_| {
                let mut st = state_sf.borrow_mut();
                st.search_focused = true;
                st.focus_reader = false;
            });
            let state_kf = state.clone();
            search_box.on_kill_focus(move |_| {
                state_kf.borrow_mut().search_focused = false;
            });
        }

        // Tree selection filters the article list.
        // A borrowed State means this event fired
        // synchronously from a programmatic rebuild (the
        // rebuild holds the borrow while select_item runs),
        // which Python ignores via _updating_tree — skip it
        // instead of panicking on the RefCell, as every
        // rebuild in the log used to.
        let state_tree = state.clone();
        tree.on_selection_changed(move |ev| {
            let Some(item) = ev.get_item() else { return };
            let filter = tree
                .get_custom_data_direct(&item)
                .and_then(|d| d.downcast_ref::<String>().cloned())
                .filter(|s| !s.is_empty());
            let Ok(mut st) = state_tree.try_borrow_mut() else {
                return;
            };
            st.reader_generation = st.reader_generation.wrapping_add(1);
            st.pending_fulltext = None;
            st.selected_feed = filter;
            st.focus_list = false;
            if st.remember_last_feed {
                // Store in the shared Python format (Audit 8
                // G20), wrapping the current read filter the way
                // Python's _commit_tree_selection does.
                let value = remembered_view_value(st.selected_feed.as_deref(), st.read_filter);
                let path = config_path();
                let mut cfg = blindrss_core::config::Config::load(&path).unwrap_or_default();
                if cfg.get_str("last_selected_feed", "") != value {
                    cfg.set_path("last_selected_feed", serde_json::json!(value));
                    let _ = cfg.save(&path);
                }
            }
            // Defer the fill to the drain timer: arrowing
            // through the tree marks it pending repeatedly and
            // only the node he lands on gets filled.
            st.refill_pending = true;
        });

        // Category expansion memory (Python issue #33): record the
        // user's explicit expand/collapse so rebuilds re-apply it
        // instead of resetting to the configured default.
        let state_exp = state.clone();
        tree.on_item_expanded(move |ev| {
            let Some(item) = ev.get_item() else { return };
            if let Some(path) = tree
                .get_custom_data_direct(&item)
                .and_then(|d| d.downcast_ref::<String>().cloned())
                .and_then(|d| d.strip_prefix("cat:").map(|s| s.to_string()))
            {
                // try_borrow_mut: rebuild-time expands fire
                // while the rebuild holds State — user's
                // explicit choices only (see above).
                let Ok(mut st) = state_exp.try_borrow_mut() else {
                    return;
                };
                st.collapsed_cats.remove(&path);
                st.expanded_cats.insert(path);
            }
        });
        let state_col = state.clone();
        tree.on_item_collapsed(move |ev| {
            let Some(item) = ev.get_item() else { return };
            if let Some(path) = tree
                .get_custom_data_direct(&item)
                .and_then(|d| d.downcast_ref::<String>().cloned())
                .and_then(|d| d.strip_prefix("cat:").map(|s| s.to_string()))
            {
                let Ok(mut st) = state_col.try_borrow_mut() else {
                    return;
                };
                st.expanded_cats.remove(&path);
                st.collapsed_cats.insert(path);
            }
        });

        // Selecting an article only PREVIEWS it (Python's
        // on_article_select): no read/opened marking happens
        // here — arrowing across unread rows must leave them
        // unread. Marking belongs to reader focus and to
        // activation (Audit 8 G01).
        let state_list = state.clone();
        let frame_list = frame;
        let rich_view_sel = rich_view.clone();
        list.on_item_selected(move |ev| {
            let idx = ev.get_item_index();
            if idx < 0 {
                return;
            }
            // try_borrow_mut: refills re-select the kept row
            // programmatically while holding State — Python's
            // _updating_list ignores those; user arrowing never
            // nests, so it always processes.
            let Ok(mut st) = state_list.try_borrow_mut() else {
                return;
            };
            st.reader_generation = st.reader_generation.wrapping_add(1);
            st.pending_fulltext = None;
            st.selected_article = Some(idx as usize);
            st.focus_list = true;
            // A deferred live title rewrite stays pending for
            // the next poll (Audit 8 M15/G11): the list fires
            // the new row's focus event only after this handler
            // returns, so writing the row being left here would
            // change the name of the row NVDA still has as its
            // focus object, and NVDA would read the row being
            // left again (Python's `_flush_deferred_title_cells`
            // runs via wx.CallAfter for the same reason). The
            // poll applies it once the selection has settled.
            let Some(mut a) = st.articles.get(idx as usize).cloned() else {
                return;
            };
            // List rows are light (no bodies): resolve this
            // article's body once and cache it back into the row
            // so re-selecting it is free.
            ensure_content(st.db.as_ref(), &mut a);
            if let Some(row) = st.articles.get_mut(idx as usize) {
                row.content = a.content.clone();
            }
            let body = a
                .content
                .clone()
                .filter(|c| !c.trim().is_empty())
                .or_else(|| a.description.clone())
                .unwrap_or_else(|| "(no stored text)".to_string());
            let raw_body = body.clone();
            // Stored bodies are HTML; the reader shows clean text.
            // Image alt markers follow the per-feed / global
            // show_image_alt setting.
            let keep_alt = {
                let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                show_image_alt_for(&cfg, st.db.as_ref(), &a.feed_id)
            };
            let body = hosted_body_for_display(&a.feed_id, &a.url, &body, keep_alt);
            set_reader_text(
                &reader,
                &mut st.reader_place,
                &selection_reader_text(&a, &body),
            );
            // Rich reader (opt-in, full_text_rich_view): the WebView
            // shows the cleaned feed body now; the full rich article
            // replaces it when the worker returns (RichHtml in the
            // drain). Any failure keeps the plain-text reader.
            let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
            if cfg.get_bool("full_text_rich_view", false) {
                if let Some(wv) = rich_view_sel.as_ref() {
                    let cached = request_rich_article(&mut st, &frame_list, wv, &a);
                    let frag = (!cached)
                        .then(|| {
                            blindrss_core::article_html::rich_article_from_feed(
                                &a.url,
                                &raw_body,
                                &a.title,
                                a.author.as_deref().unwrap_or(""),
                                a.date
                                    .as_deref()
                                    .unwrap_or("")
                                    .split('T')
                                    .next()
                                    .unwrap_or(""),
                                "",
                                "",
                                &ui_language(),
                            )
                        })
                        .flatten();
                    match frag {
                        Some(frag) => {
                            wv.render(&frag, &a.url);
                            wv.show(true);
                            reader.show(false);
                            frame_list.layout();
                        }
                        None if cached => {
                            wv.show(true);
                            reader.show(false);
                            frame_list.layout();
                        }
                        None => {
                            wv.show(false);
                            reader.show(true);
                        }
                    }
                }
            } else {
                st.rich_reader.cancel_selection();
                if let Some(wv) = rich_view_sel.as_ref() {
                    wv.show(false);
                }
                reader.show(true);
            }
            // Automatic full-text load (Audit 8 G02/O07,
            // Python on_article_selected): with translation
            // on, the pane must end up translated without a
            // focus action; on macOS VoiceOver never fires
            // the reader focus event; forum threads and
            // YouTube videos syndicate only a stub. Debounced
            // and generation-guarded, so fast arrowing is
            // safe; every other article waits for reader
            // focus (the SET_FOCUS binding below).
            // Selection still marks nothing (Audit 8 G01,
            // Task 11): Task 12's mark-on-select block was
            // dropped at integration — marking belongs to
            // reader focus and activation.
            let youtube_video = blindrss_core::ytfull::is_youtube_video_url(&a.url);
            if auto_fulltext_on_select(
                blindrss_core::translate::settings_from_config(&cfg).is_some(),
                cfg!(target_os = "macos"),
                blindrss_core::forum_sources::is_forum_thread_host(&a.url),
                youtube_video,
            ) {
                schedule_auto_fulltext(&mut st, false, youtube_video);
            }
        });

        // Reader focus marks the selected article read +
        // opened (Python's on_content_focus; Audit 8 G01) and
        // restores the reading place (Brandon's reports,
        // 2026-11-08/09: Tab/Shift+Tab away and back keeps
        // the caret instead of returning to the top). ONE
        // set-focus binding does both: wxDragon dispatches
        // same-event bindings in CONNECTION order and keeps
        // going while none vetoes (WxdEventHandler dispatch;
        // the v0.1.77 comment claiming reverse order was
        // wrong), so the old two-binding shape ran both
        // halves anyway — yet the restore never held. The
        // restore now applies twice: once synchronously, and
        // once more from a 10 ms one-shot after native focus
        // handling settles (the focus_timer CallAfter pattern
        // below), so a native post-focus caret reset cannot
        // win. The deferred leg is generation-guarded: any
        // programmatic placement (reader write, Find match)
        // bumps the sequence and the pending snapshot is
        // dropped instead of clobbering it.
        let place_timer: &'static Timer<Frame> = Box::leak(Box::new(Timer::new(&frame)));
        {
            let state_pr = state.clone();
            place_timer.on_tick(move |_| {
                let snapshot = state_pr.borrow_mut().pending_restore.take();
                let Some(snapshot) = snapshot else {
                    return;
                };
                let current = state_pr.borrow().reader_place.seq;
                if current != snapshot.seq {
                    return;
                }
                if !snapshot.text.is_empty() && reader.get_value() == snapshot.text {
                    apply_reader_place(&reader, &snapshot);
                }
                update_reading_position(&frame, &reader);
            });
        }
        MAIN_READER.with(|r| r.set(Some(reader)));
        // Leaving the reader for the tree or list clears the
        // reader as the dialog-restore target (restore_focus).
        {
            let state_tf = state.clone();
            tree.on_set_focus(move |ev| {
                if let Ok(mut st) = state_tf.try_borrow_mut() {
                    st.focus_reader = false;
                }
                ev.skip(true);
            });
            // ponytail: wxDragon's ListCtrl has no generic
            // set-focus event, so the list clears the flag on its
            // first key or item focus instead. Tab into the list
            // then a dialog shortcut with no key between still
            // returns to the reader; bind SET_FOCUS if wxDragon
            // adds WindowEvents for ListCtrl.
            let state_lk = state.clone();
            list.on_key_down(move |_| {
                if let Ok(mut st) = state_lk.try_borrow_mut() {
                    st.focus_reader = false;
                }
            });
            let state_li = state.clone();
            list.on_item_focused(move |_| {
                if let Ok(mut st) = state_li.try_borrow_mut() {
                    st.focus_reader = false;
                }
            });
        }
        let state_rf = state.clone();
        let frame_rf = frame;
        reader.on_set_focus(move |ev| {
            let marked = {
                let mut st = state_rf.borrow_mut();
                st.focus_reader = true;
                mark_selected_read_opened(&mut st, &frame_rf)
            };
            if let Some(a) = marked {
                propagate_read_state(&a, true);
            }
            {
                let mut st = state_rf.borrow_mut();
                if !st.reader_place.text.is_empty() && reader.get_value() == st.reader_place.text {
                    apply_reader_place(&reader, &st.reader_place);
                }
                st.pending_restore = Some(st.reader_place.clone());
            }
            update_reading_position(&frame_rf, &reader);
            place_timer.start(10, true);
            ev.skip(true);
        });
        if let Some(wv) = rich_view.as_ref() {
            let state_wf = state.clone();
            let frame_wf = frame;
            wv.on_set_focus(move |_| {
                let marked = {
                    let mut st = state_wf.borrow_mut();
                    mark_selected_read_opened(&mut st, &frame_wf)
                };
                if let Some(a) = marked {
                    propagate_read_state(&a, true);
                }
            });
        }

        // The tracker follows every caret move — key-up and
        // left-up, like Python's caret record — not just
        // focus-out: the control is read-only, so key and
        // mouse moves change only caret/selection, never
        // text, and the record stays cheap (no text copies
        // per keystroke; writes re-record the text).
        {
            let state_ku = state.clone();
            reader.on_key_up(move |ev| {
                let (from, to) = reader.get_selection();
                {
                    let mut st = state_ku.borrow_mut();
                    st.reader_place.pos = reader.get_insertion_point();
                    st.reader_place.from = from;
                    st.reader_place.to = to;
                }
                update_reading_position(&frame, &reader);
                ev.skip(true);
            });
            let state_lu = state.clone();
            reader.on_mouse_left_up(move |ev| {
                let (from, to) = reader.get_selection();
                {
                    let mut st = state_lu.borrow_mut();
                    st.reader_place.pos = reader.get_insertion_point();
                    st.reader_place.from = from;
                    st.reader_place.to = to;
                }
                update_reading_position(&frame, &reader);
                ev.skip(true);
            });
            let state_kf = state.clone();
            reader.on_kill_focus(move |ev| {
                frame.set_status_text("", READING_STATUS_FIELD);
                let (from, to) = reader.get_selection();
                let text = reader.get_value();
                let pos = reader.get_insertion_point();
                let mut st = state_kf.borrow_mut();
                // A focus-out reading of caret-0 for the SAME
                // text the tracker already holds mid-article
                // is a focus-loss artifact, not a genuine
                // move (a real move to 0 passes through
                // key-up/left-up first, which records it) —
                // keep the good record.
                let seq = st.reader_place.seq;
                let spurious_zero = pos == 0
                    && from == 0
                    && to == 0
                    && text == st.reader_place.text
                    && st.reader_place.pos > 0;
                if !spurious_zero {
                    st.reader_place = ReaderPlace {
                        text,
                        pos,
                        from,
                        to,
                        seq,
                    };
                }
                ev.skip(true);
            });
        }

        // Refresh: worker threads fetch + parse; results return over a
        // channel; a timer drains them on the main thread, which owns
        // the database connection.
        /// Per-host connection gate (config
        /// per_host_max_connections): a counting semaphore per
        /// host so one host never takes more than its share of
        /// the refresh workers.
        struct HostGate {
            state: std::sync::Mutex<usize>,
            cond: std::sync::Condvar,
            max: usize,
        }
        impl HostGate {
            fn acquire(&self) {
                let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
                while *guard >= self.max {
                    guard = self.cond.wait(guard).unwrap_or_else(|p| p.into_inner());
                }
                *guard += 1;
            }
            fn release(&self) {
                let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
                *guard = guard.saturating_sub(1);
                self.cond.notify_one();
            }
        }

        fn spawn_refresh(
            feeds: Vec<Feed>,
            tx: Sender<RefreshMsg>,
            cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
            stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
            force_full: bool,
        ) {
            // Refresh engine knobs (Audit 3): worker pool size,
            // per-host cap, retry attempts — read once per run.
            let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
            let workers = cfg.get_i64("max_concurrent_refreshes", 16).clamp(1, 64) as usize;
            let per_host = cfg.get_i64("per_host_max_connections", 4).clamp(1, 64) as usize;
            let attempts = cfg.get_i64("feed_retry_attempts", 1).clamp(1, 10) as u32;
            // Store knobs for the worker refresh: the global delete
            // behavior and the shared retention boundary (Python
            // computes both once per refresh run).
            let global_behavior = cfg.get_str("delete_behavior", "deleted").to_string();
            let retention_cutoff = blindrss_core::retention::retention_cutoff_date(
                blindrss_core::retention::retention_days(
                    cfg.get_str("article_retention", "unlimited"),
                ),
            );
            let total = feeds.len();
            let path = db_path();
            if total == 0 {
                let _ = tx.send(RefreshMsg::AllDone(path));
                return;
            }
            let queue = std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::VecDeque::from(feeds),
            ));
            let gates = std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::<
                String,
                std::sync::Arc<HostGate>,
            >::new()));
            let workers_left =
                std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(workers.min(total)));
            for _ in 0..workers.min(total) {
                let queue = queue.clone();
                let gates = gates.clone();
                let tx = tx.clone();
                let cancel = cancel.clone();
                let stopped = stopped.clone();
                let workers_left = workers_left.clone();
                let path = path.clone();
                let global_behavior = global_behavior.clone();
                let retention_cutoff = retention_cutoff.clone();
                std::thread::spawn(move || {
                    let database = Db::open(&path);
                    loop {
                        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                            stopped.store(true, std::sync::atomic::Ordering::Relaxed);
                            break;
                        }
                        let feed = queue.lock().unwrap_or_else(|p| p.into_inner()).pop_front();
                        let Some(feed) = feed else { break };
                        let host = feed.url.split('/').nth(2).unwrap_or("").to_string();
                        let gate = gates
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .entry(host)
                            .or_insert_with(|| {
                                std::sync::Arc::new(HostGate {
                                    state: std::sync::Mutex::new(0),
                                    cond: std::sync::Condvar::new(),
                                    max: per_host,
                                })
                            })
                            .clone();
                        gate.acquire();
                        // Unified worker refresh (Audit 8 D16/D22/F01):
                        // source dispatch, fetch, store and media
                        // attachment all run here, on this worker's
                        // own DB connection; only the committed
                        // outcome is sent to the drain.
                        let work = || match &database {
                            Ok(db) => blindrss_core::refresh::refresh_feed_with_options(
                                db,
                                &feed,
                                &global_behavior,
                                retention_cutoff.as_deref(),
                                force_full,
                                &cancel,
                            )
                            .map(|w| w.outcome),
                            Err(error) => Err(format!("Database: {error}")),
                        };
                        let mut result = work();
                        for _ in 1..attempts {
                            if result.is_ok() || cancel.load(std::sync::atomic::Ordering::Relaxed) {
                                break;
                            }
                            result = work();
                        }
                        gate.release();
                        if cancel.load(std::sync::atomic::Ordering::Relaxed) && result.is_err() {
                            // A stop, not a failure: record nothing
                            // and report nothing (AllDone announces
                            // the stop, as before).
                            stopped.store(true, std::sync::atomic::Ordering::Relaxed);
                            break;
                        }
                        if let Ok(db) = &database {
                            match &result {
                                Ok(_) => {
                                    let _ = db.clear_feed_error(&feed.id);
                                }
                                Err(e) => {
                                    let _ = db.record_feed_error(&feed.id, e);
                                    // The diagnostics log carries
                                    // refresh failures (Audit 8
                                    // S18); log_line redacts when
                                    // debug mode installed it.
                                    log_line(&format!("refresh failed for {}: {e}", feed.title));
                                }
                            }
                        }
                        let _ = tx.send(RefreshMsg::FeedDone(path.clone(), feed, result));
                    }
                    if workers_left.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) == 1 {
                        let _ = tx.send(RefreshMsg::AllDone(path));
                    }
                });
            }
        }
        // Single-instance listener: a second copy's activation
        // request raises this window (via the drain).
        {
            let tx_act = tx.clone();
            blindrss_core::single_instance::serve(move || {
                let _ = tx_act.send(RefreshMsg::ActivateWindow);
            });
        }
        // Global show/hide hotkey (Windows only): subclass the
        // frame for WM_HOTKEY and register the configured combo.
        // A startup failure (combo taken) leaves config alone —
        // whoever holds it may release it later (Python semantics).
        #[cfg(target_os = "windows")]
        {
            let hwnd = frame.get_handle() as isize;
            hotkey::install(hwnd, tx.clone());
            // Context menus are owned by their control, and
            // Windows sends WM_INITMENUPOPUP / WM_MENUSELECT /
            // WM_HELP to the OWNER — the frame subclass alone
            // would never see F1 in a context menu.
            for owner in [
                tree.get_handle() as isize,
                list.get_handle() as isize,
                reader.get_handle() as isize,
            ] {
                hotkey::install_menu_owner(owner);
            }
            let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
            let accel = cfg
                .get_str("global_show_hide_hotkey", "Ctrl+Alt+B")
                .to_string();
            let _ = hotkey::apply(hwnd, &accel);
        }
        // Startup dependency check (Python mainframe parity):
        // off the UI thread because detection shells out to
        // --version probes; the drain shows the prompt.
        {
            let tx_dep = tx.clone();
            std::thread::spawn(move || {
                let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                if !cfg.get_bool("prompt_missing_dependencies_on_startup", true) {
                    return;
                }
                let missing: Vec<String> = blindrss_core::dependency::check_tools()
                    .into_iter()
                    .filter(|t| t.path.is_none())
                    .map(|t| t.name)
                    .collect();
                if !missing.is_empty() {
                    let _ = tx_dep.send(RefreshMsg::DepsMissing(missing));
                }
            });
            // Nightly yt-dlp maintenance (Audit 8 O06; Python
            // _ensure_yt_dlp_cli): an EXISTING yt-dlp is kept on
            // the nightly channel — throttled to one successful
            // check per 24 h inside core, failure-safe (a failed
            // update keeps the working copy and does not burn the
            // throttle). Off the UI thread; result only logged.
            std::thread::spawn(move || {
                if let Some(report) = blindrss_core::dependency::maintain_ytdlp(&data_dir()) {
                    log_line(&format!(
                        "yt-dlp maintenance: {:?} at {} (version {})",
                        report.action,
                        report.path.display(),
                        report.version.as_deref().unwrap_or("unknown")
                    ));
                }
            });
            // Video Search site registry (Audit 8 F06):
            // enumerate the installed yt-dlp's extractors in
            // the background, like Python's startup preload,
            // so the dialog never waits on it.
            blindrss_core::videosearch::warm_search_sites();
        }
        let rx = Rc::new(RefCell::new(rx));
        let state_btn = state.clone();
        let frame_btn = frame;
        let tx_refresh = tx.clone();
        let refresh_force = Rc::new(std::cell::Cell::new(true));
        let force_next = refresh_force.clone();
        let act_refresh: Rc<dyn Fn()> = Rc::new(move || {
            let force_full = force_next.replace(true);
            // Active-provider routing (PARITY 5A): when a hosted
            // provider is the backend, Refresh syncs that
            // provider instead of fetching local feeds.
            {
                let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                if blindrss_core::provider::active_name(&cfg) != "local" {
                    {
                        let mut st = state_btn.borrow_mut();
                        if st.refreshing {
                            return;
                        }
                        st.refresh_paused_until = None;
                        st.refreshing = true;
                    }
                    frame_btn.set_status_text(&t("Syncing provider..."), 0);
                    announce("start_update", &t("Refresh Feeds"));
                    let tx = tx_refresh.clone();
                    let path = blindrss_core::provider::active_db_path(&cfg, &base_db_path());
                    std::thread::spawn(move || {
                        let provider = blindrss_core::provider::get_provider(&cfg, path.clone());
                        let tx_late = tx.clone();
                        let result = provider.refresh_with_updates(
                            force_full,
                            Box::new(move |result| {
                                let _ = tx_late.send(RefreshMsg::ProviderAction(result));
                            }),
                        );
                        // Podcast archive (gap 6): after a
                        // hosted sync, queue archive scans for
                        // the due feeds (Python's
                        // _queue_podcast_archive_scans).
                        if result.is_ok() {
                            let settings =
                                blindrss_core::archive_store::ArchiveSettings::from_config(&cfg);
                            if settings.enabled {
                                let scope = blindrss_core::archive_store::scope_for_config(&cfg);
                                if let Ok(db) = Db::open(&path) {
                                    let pairs: Vec<(String, String)> = db
                                        .feeds()
                                        .unwrap_or_default()
                                        .iter()
                                        .map(|f| {
                                            (
                                                f.id.clone(),
                                                blindrss_core::archive_store::podcast_source_url(
                                                    &f.id, &f.url,
                                                ),
                                            )
                                        })
                                        .collect();
                                    blindrss_core::archive_store::queue_hosted_scans(
                                        &path, &scope, &settings, &pairs,
                                    );
                                }
                            }
                        }
                        let _ = tx.send(RefreshMsg::ProviderAction(result));
                    });
                    return;
                }
            }
            let (feeds, cancel, stopped) = {
                let mut st = state_btn.borrow_mut();
                if st.refreshing {
                    return;
                }
                st.refresh_paused_until = None;
                st.refreshing = true;
                st.refresh_new.clear();
                st.refresh_new_total = 0;
                st.refresh_failed = false;
                st.refresh_total = st.feeds.len();
                st.refresh_seen.clear();
                st.cancel_refresh
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                st.refresh_stopped
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                (
                    st.feeds.clone(),
                    st.cancel_refresh.clone(),
                    st.refresh_stopped.clone(),
                )
            };
            frame_btn.set_status_text(&t("Refreshing feeds..."), 0);
            announce("start_update", &t("Refresh Feeds"));
            spawn_refresh(feeds, tx_refresh.clone(), cancel, stopped, force_full);
        });
        *tray_refresh_slot.borrow_mut() = Some(act_refresh.clone());

        // Scheduled refresh of a feed subset (Audit 8 G08):
        // act_refresh's local-provider path for just the due
        // feeds, used by the scheduler when per-feed refresh
        // interval overrides exist.
        let act_refresh_subset: Rc<dyn Fn(Vec<blindrss_core::Feed>, bool)> = {
            let state_sub = state.clone();
            let frame_sub = frame;
            let tx_sub = tx.clone();
            Rc::new(move |feeds: Vec<blindrss_core::Feed>, force_full: bool| {
                if feeds.is_empty() {
                    return;
                }
                let (cancel, stopped) = {
                    let mut st = state_sub.borrow_mut();
                    if st.refreshing {
                        return;
                    }
                    st.refresh_paused_until = None;
                    st.refreshing = true;
                    st.refresh_new.clear();
                    st.refresh_new_total = 0;
                    st.refresh_failed = false;
                    st.refresh_total = feeds.len();
                    st.refresh_seen.clear();
                    st.cancel_refresh
                        .store(false, std::sync::atomic::Ordering::Relaxed);
                    st.refresh_stopped
                        .store(false, std::sync::atomic::Ordering::Relaxed);
                    (st.cancel_refresh.clone(), st.refresh_stopped.clone())
                };
                frame_sub.set_status_text(&t("Refreshing feeds..."), 0);
                announce("start_update", &t("Refresh Feeds"));
                spawn_refresh(feeds, tx_sub.clone(), cancel, stopped, force_full);
            })
        };

        // Refresh Feed (menu/context only): fetch just the feed
        // selected in the tree, reusing the same worker + channel +
        // AllDone completion path as Refresh All.
        let act_refresh_feed: Rc<dyn Fn()> = {
            let state_rf = state.clone();
            let frame_rf = frame;
            let tx_rf = tx.clone();
            Rc::new(move || {
                let feed = {
                    let mut st = state_rf.borrow_mut();
                    if st.refreshing {
                        return;
                    }
                    let found = st
                        .selected_feed
                        .as_ref()
                        .and_then(|id| st.feeds.iter().find(|f| &f.id == id).cloned());
                    if found.is_some() {
                        st.refresh_paused_until = None;
                        st.refreshing = true;
                        // Python: a single feed carries no
                        // total — its title says more than
                        // "1 out of 1".
                        st.refresh_total = 0;
                        st.refresh_seen.clear();
                    }
                    found
                };
                let Some(feed) = feed else {
                    tell_no_feed_selected(&frame_rf);
                    return;
                };
                frame_rf.set_status_text(
                    &t("Refreshing feed: {title}...").replace("{title}", &feed.title.to_string()),
                    0,
                );
                announce("start_update", &t("Refresh Feeds"));
                // Hosted feeds refresh through their provider's
                // per-feed path, not by fetching the site.
                if feed.id.starts_with("feed/") || feed.id.starts_with("miniflux:") {
                    let tx = tx_rf.clone();
                    let feed2 = feed.clone();
                    std::thread::spawn(move || {
                        let cfg =
                            blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                        let providers = cfg.raw().get("providers").cloned();
                        let get = |obj: &serde_json::Value, key: &str| -> String {
                            obj.get(key)
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string()
                        };
                        let result = (|| -> Result<usize, String> {
                            let db = Db::open(&db_path()).map_err(|e| format!("{e}"))?;
                            let Some(providers) = providers else {
                                return Err("no providers configured".to_string());
                            };
                            if let Some(mf) = feed2.id.strip_prefix("miniflux:") {
                                let section = providers.get("miniflux");
                                let (url, key) = (
                                    section.map(|s| get(s, "url")).unwrap_or_default(),
                                    section.map(|s| get(s, "api_key")).unwrap_or_default(),
                                );
                                let id: i64 = mf.parse().map_err(|_| "bad feed id")?;
                                return blindrss_core::providers::MinifluxClient::new(&url, &key)
                                    .with_refresh_config(&cfg)
                                    .refresh_feed(&db, id);
                            }
                            use blindrss_core::providers::{GReaderClient, GReaderService};
                            for (key, service) in [
                                ("theoldreader", GReaderService::TheOldReader),
                                ("bazqux", GReaderService::BazQux),
                            ] {
                                if let Some(section) = providers.get(key) {
                                    let (email, password) =
                                        (get(section, "email"), get(section, "password"));
                                    if !email.is_empty() && !password.is_empty() {
                                        return GReaderClient::new(service, &email, &password)
                                            .refresh_feed(&db, &feed2.id);
                                    }
                                }
                            }
                            if let Some(section) = providers.get("inoreader") {
                                let token = get(section, "token");
                                if !token.is_empty() {
                                    let cfg = blindrss_core::config::Config::load(&config_path())
                                        .unwrap_or_default();
                                    return GReaderClient::with_oauth(
                                        GReaderService::Inoreader,
                                        &token,
                                    )
                                    .with_article_page_size(
                                        blindrss_core::providers::page_size_from_config(&cfg),
                                    )
                                    .refresh_feed(&db, &feed2.id);
                                }
                            }
                            Err("hosted provider credentials not set".to_string())
                        })();
                        let _ = tx.send(RefreshMsg::ProviderAction(
                            result.map(|n| format!("{}: {n} new article(s)", feed2.title)),
                        ));
                    });
                    return;
                }
                let (cancel, stopped) = {
                    let st = state_rf.borrow();
                    st.cancel_refresh
                        .store(false, std::sync::atomic::Ordering::Relaxed);
                    st.refresh_stopped
                        .store(false, std::sync::atomic::Ordering::Relaxed);
                    (st.cancel_refresh.clone(), st.refresh_stopped.clone())
                };
                spawn_refresh(vec![feed], tx_rf.clone(), cancel, stopped, true);
            })
        };

        // Article actions: delete (tombstoned), favorite, mark all
        // read, restore-deleted dialog, and search.
        let state_del = state.clone();
        let frame_del = frame;
        // `confirm: false` is Shift+Del (Python on_delete_article(confirm=False)).
        let delete_articles: Rc<dyn Fn(bool)> = Rc::new(move |confirm: bool| {
            let articles: Vec<Article> = {
                let st = state_del.borrow();
                selected_article_indices(&list, &st)
                    .iter()
                    .map(|&i| st.articles[i].clone())
                    .collect()
            };
            if articles.is_empty() {
                frame_del.set_status_text(&t("Select an article first"), 0);
                return;
            }
            let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
            // Deleted view (Forgejo #6): Delete means PERMANENT
            // purge of the tombstones, not another tombstoning
            // (Python `on_delete_article` routes the Deleted
            // view to `_purge_deleted_articles`). The
            // confirmation text says so plainly, honours the
            // same confirm setting / Shift+Del skip, and a row
            // whose purge fails stays in the view, reported —
            // never pretending it succeeded.
            let in_deleted_view = state_is_deleted_view(&state_del.borrow());
            if in_deleted_view {
                if confirm && cfg.get_bool("confirm_article_delete", true) {
                    let prompt = if articles.len() == 1 {
                        t("Permanently delete this article? It cannot be restored.")
                    } else {
                        t("Permanently delete {n} articles? They cannot be restored.")
                            .replace("{n}", &articles.len().to_string())
                    };
                    let md =
                        MessageDialog::builder(&frame_del, &prompt, &t("Confirm Permanent Delete"))
                            .with_style(MessageDialogStyle::YesNo | MessageDialogStyle::IconWarning)
                            .build();
                    let answer = md.show_modal();
                    md.destroy();
                    restore_focus(&state_del.borrow(), &tree, &list);
                    if answer != ID_YES {
                        return;
                    }
                }
                let mut st = state_del.borrow_mut();
                let mut done = 0usize;
                let mut failed = 0usize;
                let mut first_error: Option<String> = None;
                if let Some(db) = st.db.as_ref() {
                    for a in &articles {
                        match db.purge_deleted_article(&a.feed_id, &a.id) {
                            Ok(true) => done += 1,
                            Ok(false) => failed += 1,
                            Err(e) => {
                                failed += 1;
                                if first_error.is_none() {
                                    first_error = Some(e.to_string());
                                }
                            }
                        }
                    }
                } else {
                    failed = articles.len();
                }
                st.selected_article = None;
                refill_articles(&mut st, &list);
                let note = if failed > 0 {
                    match &first_error {
                        Some(e) => t(
                            "Permanently deleted {done} article(s); {failed} could not be deleted and remain here: {e}",
                        )
                        .replace("{done}", &done.to_string())
                        .replace("{failed}", &failed.to_string())
                        .replace("{e}", &e.to_string()),
                        None => t(
                            "Permanently deleted {done} article(s); {failed} could not be deleted and remain here",
                        )
                        .replace("{done}", &done.to_string())
                        .replace("{failed}", &failed.to_string()),
                    }
                } else {
                    t("Permanently deleted {done} article(s)").replace("{done}", &done.to_string())
                };
                frame_del.set_status_text(&note, 0);
                announce("general", &note);
                return;
            }
            if confirm && cfg.get_bool("confirm_article_delete", true) {
                let prompt = if articles.len() == 1 {
                    format!("Delete '{}'?", articles[0].title)
                } else {
                    format!("Delete {} selected articles?", articles.len())
                };
                let md = MessageDialog::builder(&frame_del, &prompt, "Delete Article")
                    .with_style(MessageDialogStyle::YesNo | MessageDialogStyle::IconQuestion)
                    .build();
                let answer = md.show_modal();
                md.destroy();
                restore_focus(&state_del.borrow(), &tree, &list);
                if answer != ID_YES {
                    return;
                }
            }
            let mut st = state_del.borrow_mut();
            let mut done = 0;
            let mut failure = None;
            if let Some(db) = st.db.as_ref() {
                for a in &articles {
                    // Delete behaviour: one shared resolution —
                    // the feed's override wins over the global
                    // setting, parsed exactly like Python's
                    // parse_delete_behavior (Audit 8 D12).
                    let behavior = db.effective_delete_behavior(
                        &a.feed_id,
                        cfg.get_str("delete_behavior", "deleted"),
                    );
                    let result =
                        if a.feed_id == blindrss_core::youtube_account::RECOMMENDATIONS_FEED_ID {
                            db.delete_recommendation(&a.id).map(|_| ())
                        } else {
                            db.delete_article_with_behavior(&a.id, &behavior)
                                .map(|_| ())
                        };
                    match result {
                        Ok(_) => done += 1,
                        Err(e) => {
                            failure = Some(e.to_string());
                            break;
                        }
                    }
                }
            }
            st.selected_article = None;
            refill_articles(&mut st, &list);
            frame_del.set_status_text(
                &match failure {
                    Some(e) => t("Processed {done} article(s); delete failed: {e}")
                        .replace("{done}", &done.to_string())
                        .replace("{e}", &e.to_string()),
                    None => t("Processed {done} selected article(s)")
                        .replace("{done}", &done.to_string()),
                },
                0,
            );
        });
        let act_delete: Rc<dyn Fn()> = {
            let delete = delete_articles.clone();
            Rc::new(move || delete(true))
        };

        // Restore Deleted Articles (Forgejo #6; Python's
        // `on_restore_articles` from the Deleted view's context
        // menu): every selected tombstone goes back to its feed
        // with its snapshot state. A row whose restore fails
        // stays in the Deleted view and is reported — the
        // refill only drops rows the store actually restored.
        let state_res = state.clone();
        let frame_res = frame;
        let act_restore_deleted: Rc<dyn Fn()> = Rc::new(move || {
            let articles: Vec<Article> = {
                let st = state_res.borrow();
                if !state_is_deleted_view(&st) {
                    return;
                }
                selected_article_indices(&list, &st)
                    .iter()
                    .map(|&i| st.articles[i].clone())
                    .collect()
            };
            if articles.is_empty() {
                frame_res.set_status_text(&t("Select an article first"), 0);
                return;
            }
            let mut st = state_res.borrow_mut();
            let mut done = 0usize;
            let mut failed = 0usize;
            let mut first_error: Option<String> = None;
            if let Some(db) = st.db.as_ref() {
                for a in &articles {
                    match db.restore_deleted_article(&a.feed_id, &a.id) {
                        Ok(true) => done += 1,
                        Ok(false) => failed += 1,
                        Err(e) => {
                            failed += 1;
                            if first_error.is_none() {
                                first_error = Some(e.to_string());
                            }
                        }
                    }
                }
            } else {
                failed = articles.len();
            }
            if done > 0 {
                st.selected_article = None;
            }
            refill_articles(&mut st, &list);
            let note = if failed > 0 {
                match &first_error {
                    Some(e) => t(
                        "Restored {done} article(s); {failed} could not be restored and remain here: {e}",
                    )
                    .replace("{done}", &done.to_string())
                    .replace("{failed}", &failed.to_string())
                    .replace("{e}", &e.to_string()),
                    None => t(
                        "Restored {done} article(s); {failed} could not be restored and remain here",
                    )
                    .replace("{done}", &done.to_string())
                    .replace("{failed}", &failed.to_string()),
                }
            } else {
                t("Restored {done} article(s)").replace("{done}", &done.to_string())
            };
            frame_res.set_status_text(&note, 0);
            announce("general", &note);
        });

        let state_fav = state.clone();
        let frame_fav = frame;
        let act_fav: Rc<dyn Fn()> = Rc::new(move || {
            let mut st = state_fav.borrow_mut();
            if state_guard_deleted_view(&st, &frame_fav) {
                return;
            }
            let indices = selected_article_indices(&list, &st);
            if indices.is_empty() {
                frame_fav.set_status_text(&t("Select an article first"), 0);
                return;
            }
            let articles: Vec<Article> = indices.iter().map(|&i| st.articles[i].clone()).collect();
            let new_value = !articles.iter().all(|a| a.is_favorite);
            for (&i, article) in indices.iter().zip(&articles) {
                if let Some(db) = &st.db {
                    mark_article_favorite(db, article, new_value);
                }
                st.articles[i].is_favorite = new_value;
            }
            // Hosted backend: favorites are the server's
            // starred/bookmarked state — propagate to the
            // active provider only, beside the local write
            // above (propagate_read_state's pattern).
            // Recommendations are local-only.
            for article in &articles {
                propagate_favorite_state(article, new_value);
            }
            refill_articles(&mut st, &list);
            frame_fav.set_status_text(
                &if new_value {
                    t("Added to favorites")
                } else {
                    t("Removed from favorites")
                },
                0,
            );
            announce(
                "favorite_toggle",
                &if new_value {
                    t("Added to favorites")
                } else {
                    t("Removed from favorites")
                },
            );
        });

        let state_ma = state.clone();
        let frame_ma = frame;
        let tx_ma = tx.clone();
        // Mark All Read (Audit 8 G05): ONE operation
        // (run_mark_all over an explicit scope) behind distinct
        // wrappers, like Python — the main command (File menu,
        // button, feeds.mark_all_read shortcut) is GLOBAL and
        // confirms with the global prompt; the tree context
        // command is scoped to the node its menu was opened on
        // and confirms with that node's prompt. A cancelled
        // confirmation changes no state at all: the dialog runs
        // before anything is borrowed, marked or announced.
        let act_markall: Rc<dyn Fn()> = Rc::new(move || {
            if !confirm_mark_all(&frame_ma, &mark_all_prompt(None, None)) {
                return;
            }
            run_mark_all(&state_ma, &frame_ma, &tx_ma, None);
        });
        let state_mc = state.clone();
        let frame_mc = frame;
        let tx_mc = tx.clone();
        let act_markall_ctx: Rc<dyn Fn()> = Rc::new(move || {
            let Some((view, prompt)) = state_mc.borrow_mut().ctx_mark.take() else {
                return;
            };
            if !confirm_mark_all(&frame_mc, &prompt) {
                return;
            }
            run_mark_all(&state_mc, &frame_mc, &tx_mc, view);
        });

        let state_s = state.clone();
        let frame_s = frame;
        let act_search: Rc<dyn Fn()> = Rc::new(move || {
            // In-view search (Audit 8 G04): the terms become
            // state and the ordinary refill pipeline applies
            // them to the CURRENT view — scope, read/media
            // filters and sort preserved, and the results page
            // like the view itself. (The old code ran one
            // global phrase search capped at 300 and replaced
            // the list outright.) An empty box clears the
            // filter, Python's on_search_enter behaviour.
            let query = search_box.get_value();
            let mut st = state_s.borrow_mut();
            st.search_terms = blindrss_core::db::search_terms(&query);
            st.search_title_only = blindrss_core::config::Config::load(&config_path())
                .map(|c| c.get_str("search_mode", "title_content") == "title_only")
                .unwrap_or(false);
            let searching = !st.search_terms.is_empty();
            refill_articles(&mut st, &list);
            if searching {
                let n = if st.view_total >= 0 {
                    st.view_total
                } else {
                    st.articles.len() as i64
                };
                frame_s.set_status_text(&t("{n} matches").replace("{n}", &n.to_string()), 0);
            }
        });
        {
            let a = act_search.clone();
            search_btn.on_click(move |_| a());
            // Enter in the field runs the search too (Python's
            // on_search_enter on EVT_TEXT_ENTER).
            let a = act_search.clone();
            search_box.on_enter_pressed(move |_| a());
        }

        let state_deleted = state.clone();
        let frame_deleted = frame;
        let act_deleted: Rc<dyn Fn()> = Rc::new(move || {
            // Deleted Articles (Python's Deleted view, Audit 8
            // G07): normal article columns, search filtering,
            // multi-restore and confirmed permanent purge. A row
            // leaves the list only when its operation succeeded;
            // failures stay put and are reported.
            let (deleted, feed_titles_owned) = {
                let st = state_deleted.borrow();
                let Some(db) = st.db.as_ref() else { return };
                // A database read error must never read as an
                // empty Deleted list: surface it and stop, so
                // "No deleted articles" is only ever spoken
                // when the table really is empty.
                let rows = match db.deleted_articles() {
                    Ok(rows) => rows,
                    Err(e) => {
                        let note = t("Could not load deleted articles: {e}")
                            .replace("{e}", &e.to_string());
                        frame_deleted.set_status_text(&note, 0);
                        announce("general", &note);
                        return;
                    }
                };
                let titles: std::collections::HashMap<String, String> = st
                    .feeds
                    .iter()
                    .map(|f| (f.id.clone(), f.title.clone()))
                    .collect();
                (rows, titles)
            };
            if deleted.is_empty() {
                frame_deleted.set_status_text(&t("No deleted articles"), 0);
                return;
            }
            let dlg = Dialog::builder(&frame_deleted, &t("Deleted Articles")).build();
            crate::dialogs::escape_closes(&dlg);
            dlg.set_size(Size::new(820, 480));
            let search_label = StaticText::builder(&dlg).with_label("Search:").build();
            let search_box = TextCtrl::builder(&dlg).build();
            let lc = ListCtrl::builder(&dlg)
                .with_style(ListCtrlStyle::Report)
                .build();
            setup_article_columns(&lc);
            let status_lbl = StaticText::builder(&dlg).with_label("").build();
            let open_btn = Button::builder(&dlg).with_label("Open").build();
            let restore_btn = Button::builder(&dlg).with_label("Restore Selected").build();
            let purge_btn = Button::builder(&dlg)
                .with_label("Delete Permanently...")
                .build();
            let close_btn = Button::builder(&dlg)
                .with_id(ID_CANCEL)
                .with_label("Close")
                .build();
            let ds = BoxSizer::builder(Orientation::Vertical).build();
            let srow = BoxSizer::builder(Orientation::Horizontal).build();
            srow.add(&search_label, 0, SizerFlag::All, 4);
            srow.add(&search_box, 1, SizerFlag::Expand | SizerFlag::All, 4);
            ds.add_sizer(&srow, 0, SizerFlag::Expand | SizerFlag::All, 0);
            ds.add(&lc, 1, SizerFlag::Expand | SizerFlag::All, 4);
            ds.add(&status_lbl, 0, SizerFlag::Expand | SizerFlag::All, 4);
            let drow = BoxSizer::builder(Orientation::Horizontal).build();
            drow.add(&open_btn, 0, SizerFlag::All, 4);
            drow.add(&restore_btn, 0, SizerFlag::All, 4);
            drow.add(&purge_btn, 0, SizerFlag::All, 4);
            drow.add(&close_btn, 0, SizerFlag::All, 4);
            ds.add_sizer(&drow, 0, SizerFlag::All, 0);
            dlg.set_sizer(ds, true);

            let all_rows = Rc::new(std::cell::RefCell::new(deleted));
            let shown = Rc::new(std::cell::RefCell::new(all_rows.borrow().clone()));
            let feed_titles_owned = Rc::new(feed_titles_owned);
            // (Re)fill the list from the shown rows, honouring
            // the configured article columns.
            let fill: Rc<dyn Fn()> = {
                let shown_f = shown.clone();
                let titles_f = feed_titles_owned.clone();
                Rc::new(move || {
                    let cfg =
                        blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                    let layout = blindrss_core::article_columns::layout_from_config(&cfg);
                    let visible = blindrss_core::article_columns::visible_columns(&layout);
                    let date_clock = (now_unix(), local_utc_offset_secs());
                    let titles: std::collections::HashMap<&str, &str> = titles_f
                        .iter()
                        .map(|(k, v)| (k.as_str(), v.as_str()))
                        .collect();
                    lc.freeze();
                    lc.delete_all_items();
                    for (i, a) in shown_f.borrow().iter().enumerate() {
                        let mut row = a.clone();
                        row.title = deleted_display_title(a);
                        lc.insert_item(i as i64, &row.title, None);
                        for (col_idx, col) in visible.iter().enumerate().skip(1) {
                            let cell = article_cell(&row, &col.key, &titles, date_clock);
                            lc.set_item_text_by_column(i as i64, col_idx as i32, &cell);
                        }
                    }
                    lc.thaw();
                })
            };
            fill();
            // Search: the ordinary view-search pipeline
            // (`article_matches_terms`) — every term in title,
            // body, description, author, article/media URL or
            // feed title, titles only in title-only mode — so
            // the dialog matches the Deleted tree view's search
            // instead of a title/feed/author/URL subset. One
            // closure, reused after restore/purge passes.
            let refilter: Rc<dyn Fn()> = {
                let all_s = all_rows.clone();
                let shown_s = shown.clone();
                let titles_s = feed_titles_owned.clone();
                let fill_s = fill.clone();
                Rc::new(move || {
                    let query = search_box.get_value();
                    let terms = blindrss_core::db::search_terms(&query);
                    let title_only = blindrss_core::config::Config::load(&config_path())
                        .map(|c| c.get_str("search_mode", "title_content") == "title_only")
                        .unwrap_or(false);
                    let titles: std::collections::HashMap<&str, &str> = titles_s
                        .iter()
                        .map(|(k, v)| (k.as_str(), v.as_str()))
                        .collect();
                    let filtered: Vec<Article> = all_s
                        .borrow()
                        .iter()
                        .filter(|a| article_matches_terms(a, &terms, title_only, &titles))
                        .cloned()
                        .collect();
                    *shown_s.borrow_mut() = filtered;
                    fill_s();
                })
            };
            {
                let r = refilter.clone();
                search_box.on_text_updated(move |_| r());
            }
            let selected_rows: Rc<dyn Fn() -> Vec<Article>> = {
                let shown_sel = shown.clone();
                Rc::new(move || {
                    let mut out = Vec::new();
                    let mut index = lc.get_first_selected_item();
                    while index >= 0 {
                        if let Some(a) = shown_sel.borrow().get(index as usize) {
                            out.push(a.clone());
                        }
                        index = lc.get_next_item(
                            index as i64,
                            ListNextItemFlag::All,
                            ListItemState::Selected,
                        );
                    }
                    out
                })
            };
            // One pass of restore or purge over the selection;
            // only succeeded rows leave the dialog (and the
            // failure count is announced, never swallowed).
            let apply_op: Rc<dyn Fn(bool)> = {
                let all_o = all_rows.clone();
                let state_o = state_deleted.clone();
                let selected_o = selected_rows.clone();
                let refilter_o = refilter.clone();
                Rc::new(move |purge: bool| {
                    let targets = selected_o();
                    if targets.is_empty() {
                        status_lbl.set_label("Select one or more articles first");
                        return;
                    }
                    let mut succeeded: Vec<(String, String)> = Vec::new();
                    {
                        let st = state_o.borrow();
                        if let Some(db) = st.db.as_ref() {
                            for a in &targets {
                                let ok = if purge {
                                    db.purge_deleted_article(&a.feed_id, &a.id)
                                } else {
                                    db.restore_deleted_article(&a.feed_id, &a.id)
                                };
                                if matches!(ok, Ok(true)) {
                                    succeeded.push((a.feed_id.clone(), a.id.clone()));
                                }
                            }
                        }
                    }
                    let failed = targets.len() - succeeded.len();
                    let done = succeeded.len();
                    *all_o.borrow_mut() =
                        retain_failed_deleted_rows(all_o.borrow().clone(), &succeeded);
                    // Re-apply the current search filter; failed
                    // rows are still in all_rows, so they reappear.
                    refilter_o();
                    let note = if failed > 0 {
                        if purge {
                            t(
                                "Permanently deleted {done} article(s); {failed} failed and remain in the list",
                            )
                            .replace("{done}", &done.to_string())
                            .replace("{failed}", &failed.to_string())
                        } else {
                            t("Restored {done} article(s); {failed} failed and remain in the list")
                                .replace("{done}", &done.to_string())
                                .replace("{failed}", &failed.to_string())
                        }
                    } else if purge {
                        t("Permanently deleted {done} article(s)")
                            .replace("{done}", &done.to_string())
                    } else {
                        t("Restored {done} article(s)").replace("{done}", &done.to_string())
                    };
                    status_lbl.set_label(&note);
                    frame_deleted.set_status_text(&note, 0);
                    if done > 0 {
                        let mut st = state_o.borrow_mut();
                        refill_articles(&mut st, &list);
                    }
                })
            };
            {
                let a = apply_op.clone();
                restore_btn.on_click(move |_| a(false));
            }
            {
                let a = apply_op.clone();
                let selected_p = selected_rows.clone();
                purge_btn.on_click(move |_| {
                    let n = selected_p().len();
                    if n == 0 {
                        status_lbl.set_label("Select one or more articles first");
                        return;
                    }
                    let prompt = if n == 1 {
                        t("Permanently delete this article? It cannot be restored.")
                    } else {
                        t("Permanently delete {n} articles? They cannot be restored.")
                            .replace("{n}", &n.to_string())
                    };
                    let md = MessageDialog::builder(&dlg, &prompt, &t("Confirm Permanent Delete"))
                        .with_style(MessageDialogStyle::YesNo | MessageDialogStyle::IconWarning)
                        .build();
                    let answer = md.show_modal();
                    md.destroy();
                    if answer == ID_YES {
                        a(true);
                    }
                });
            }
            let open_selected: Rc<dyn Fn()> = {
                let selected_q = selected_rows.clone();
                Rc::new(move || {
                    let targets = selected_q();
                    let Some(a) = targets.first() else {
                        status_lbl.set_label(&t("Select an article first"));
                        return;
                    };
                    let body = a
                        .content
                        .clone()
                        .filter(|c| !c.trim().is_empty())
                        .or_else(|| a.description.clone())
                        .unwrap_or_default();
                    crate::article_window::open_article(
                        &deleted_display_title(a),
                        &body,
                        Some(&a.url),
                        a.author.as_deref().unwrap_or(""),
                    );
                })
            };
            {
                let o = open_selected.clone();
                open_btn.on_click(move |_| o());
            }
            {
                let o = open_selected.clone();
                lc.on_item_activated(move |_| o());
            }
            let dlg_close = dlg;
            close_btn.on_click(move |_| {
                dlg_close.end_modal(ID_OK);
            });
            dlg.show_modal();
            dlg.destroy();
            restore_focus(&state_deleted.borrow(), &tree, &list);
        });

        // Sync Providers: for each hosted provider configured in
        // config.json, run its sync on a worker thread with its own
        // database connection (SQLite allows concurrent connections;
        // the main thread reloads when the result lands).
        let frame_sync = frame;
        let tx_sync = tx.clone();
        let act_sync: Rc<dyn Fn()> = Rc::new(move || {
            let cfg_path = std::env::var("BLINDRSS_CONFIG")
                .map(PathBuf::from)
                .unwrap_or_else(|_| {
                    db_path()
                        .parent()
                        .map(|p| p.join("config.json"))
                        .unwrap_or_else(|| PathBuf::from("config.json"))
                });
            let cfg = blindrss_core::config::Config::load(&cfg_path).unwrap_or_default();
            // YouTube account wrapper (factory.py applies it
            // over every provider): sync its subscriptions as
            // feeds whenever the account is signed in.
            if !cfg.get_str("youtube_account_refresh_token", "").is_empty() {
                let tx = tx_sync.clone();
                let path = db_path();
                let cpath = cfg_path.clone();
                std::thread::spawn(move || {
                    let result = Db::open(&path)
                        .map_err(|e| format!("{e}"))
                        .and_then(|db| {
                            let mut cfg2 =
                                blindrss_core::config::Config::load(&cpath).unwrap_or_default();
                            let added = blindrss_core::youtube_account::sync_account(
                                &mut cfg2, &cpath, &db,
                            )?;
                            // Recommendations snapshot (the
                            // provider wrapper's other half);
                            // its failure does not fail the sync.
                            let token = cfg2
                                .get_str("youtube_account_refresh_token", "")
                                .to_string();
                            let client_id = {
                                let v = cfg2.get_str("youtube_account_client_id", "");
                                if v.is_empty() {
                                    blindrss_core::youtube_account::CLIENT_ID
                                } else {
                                    v
                                }
                                .to_string()
                            };
                            let secret =
                                cfg2.get_str("youtube_account_client_secret", "").to_string();
                            let recs = blindrss_core::youtube_account::list_recommendations(
                                &client_id, &secret, &token,
                            )
                            .and_then(|videos| {
                                let account =
                                    blindrss_core::youtube_account::account_key(&token);
                                db.save_recommendations(&account, &videos)
                                    .map_err(|e| format!("{e}"))?;
                                Ok(videos.len())
                            });
                            Ok(match recs {
                                Ok(n) => format!(
                                    "YouTube account: {added} new channel feed(s), {n} recommendations"
                                ),
                                Err(e) => format!(
                                    "YouTube account: {added} new channel feed(s) (recommendations: {e})"
                                ),
                            })
                        });
                    let _ = tx.send(RefreshMsg::ProviderAction(result));
                });
            }
            let providers = cfg.raw().get("providers").cloned();
            let Some(providers) = providers else {
                frame_sync.set_status_text(&t("No providers configured"), 0);
                return;
            };
            let get = |obj: &serde_json::Value, key: &str| -> String {
                obj.get(key)
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string()
            };
            let mut started = 0;
            for (key, service) in [
                (
                    "theoldreader",
                    blindrss_core::providers::GReaderService::TheOldReader,
                ),
                ("bazqux", blindrss_core::providers::GReaderService::BazQux),
            ] {
                let Some(section) = providers.get(key) else {
                    continue;
                };
                let (email, password) = (get(section, "email"), get(section, "password"));
                if email.is_empty() || password.is_empty() {
                    continue;
                }
                started += 1;
                let tx = tx_sync.clone();
                // Hosted isolation: this account's sync writes
                // only its own cache file, never the active
                // provider's database.
                let path =
                    blindrss_core::provider::db_path_for_provider(&cfg, &base_db_path(), key);
                std::thread::spawn(move || {
                    let result = Db::open(&path).map_err(|e| format!("{e}")).and_then(|db| {
                        blindrss_core::providers::GReaderClient::new(service, &email, &password)
                            .sync(&db, 100)
                    });
                    let _ = tx.send(RefreshMsg::ProviderDone(key.to_string(), result));
                });
            }
            if let Some(_section) = providers.get("inoreader") {
                // The background sync runs the same OAuth
                // refresh lifecycle as the active provider
                // (Audit 8 D07): a stale token is refreshed
                // first and the rotation persisted; a revoked
                // grant is cleared and skipped, a transient
                // failure skips this round with the stored
                // tokens untouched.
                let mut auth = blindrss_core::oauth::InoreaderAuth::from_config(&cfg);
                let mut usable = !auth.access_token.is_empty() || !auth.refresh_token.is_empty();
                if usable && auth.has_app_credentials() {
                    match auth.ensure_fresh_now() {
                        Ok(blindrss_core::oauth::TokenAction::Fresh) => {}
                        Ok(action) => {
                            let mut cfg2 = cfg.clone();
                            auth.apply_to_config(&mut cfg2);
                            let _ = cfg2.save_to_source();
                            if action == blindrss_core::oauth::TokenAction::Revoked {
                                usable = false;
                            }
                        }
                        Err(_) => usable = false,
                    }
                }
                if usable && !auth.access_token.is_empty() {
                    started += 1;
                    let tx = tx_sync.clone();
                    let path = blindrss_core::provider::db_path_for_provider(
                        &cfg,
                        &base_db_path(),
                        "inoreader",
                    );
                    let page_size = blindrss_core::providers::page_size_from_config(&cfg);
                    let (token, app_id, app_key) = (
                        auth.access_token.clone(),
                        auth.app_id.clone(),
                        auth.app_key.clone(),
                    );
                    std::thread::spawn(move || {
                        let result = Db::open(&path).map_err(|e| format!("{e}")).and_then(|db| {
                            blindrss_core::providers::GReaderClient::with_oauth(
                                blindrss_core::providers::GReaderService::Inoreader,
                                &token,
                            )
                            .with_app_credentials(&app_id, &app_key)
                            .with_article_page_size(page_size)
                            .sync(&db, 100)
                        });
                        let _ = tx.send(RefreshMsg::ProviderDone("inoreader".to_string(), result));
                    });
                }
            }
            if let Some(section) = providers.get("miniflux") {
                let (url, api_key) = (get(section, "url"), get(section, "api_key"));
                if !url.is_empty() && !api_key.is_empty() {
                    started += 1;
                    let tx = tx_sync.clone();
                    let path = blindrss_core::provider::db_path_for_provider(
                        &cfg,
                        &base_db_path(),
                        "miniflux",
                    );
                    std::thread::spawn(move || {
                        let result = Db::open(&path).map_err(|e| format!("{e}")).and_then(|db| {
                            blindrss_core::providers::MinifluxClient::new(&url, &api_key)
                                .sync(&db, 100)
                        });
                        let _ = tx.send(RefreshMsg::ProviderDone("miniflux".to_string(), result));
                    });
                }
            }
            if started == 0 {
                frame_sync.set_status_text(&t("No providers configured"), 0);
            } else {
                frame_sync.set_status_text(
                    &t("Syncing {started} provider(s)...")
                        .replace("{started}", &started.to_string()),
                    0,
                );
            }
        });

        // View History: the selected article's recorded versions.
        let state_hist = state.clone();
        let frame_hist = frame;
        let tree_hist = tree;
        let list_hist = list;
        let act_history: Rc<dyn Fn()> = Rc::new(move || {
            {
                let st = state_hist.borrow();
                let Some(article) = st
                    .selected_article
                    .and_then(|i| st.articles.get(i))
                    .cloned()
                else {
                    frame_hist.set_status_text(&t("No article selected"), 0);
                    return;
                };
                let Some(db) = st.db.as_ref() else { return };
                if db.count_article_versions(&article.id).unwrap_or(0) == 0 {
                    frame_hist.set_status_text(&t("No change history for this article"), 0);
                    return;
                }
                dialogs::show_article_history(&frame_hist, db, &article);
            }
            restore_focus(&state_hist.borrow(), &tree_hist, &list_hist);
        });

        // Read Full Text: fetch the selected article's page on a
        // worker thread; extraction runs on the main thread when the
        // HTML lands (feed body is the fallback, per the cascade).
        let state_ft = state.clone();
        let frame_ft = frame;
        let tx_ft = tx.clone();
        let rich_view_ft = rich_view.clone();
        let act_fulltext: Rc<dyn Fn()> = Rc::new(move || {
            let mut st = state_ft.borrow_mut();
            let Some(mut article) = st
                .selected_article
                .and_then(|i| st.articles.get(i))
                .cloned()
            else {
                frame_ft.set_status_text(&t("No article selected"), 0);
                return;
            };
            if article.url.is_empty() {
                frame_ft.set_status_text(&t("Article has no link"), 0);
                return;
            }
            // The stored body is the extraction fallback and
            // feeds the reader cache key: resolve it (list rows
            // are light) before either is computed.
            ensure_content(st.db.as_ref(), &mut article);
            let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
            // Rich HTML has its own cache and request. Defer the hidden plain
            // extraction until the user switches readers, as Python does.
            if cfg.get_bool("full_text_rich_view", false)
                && let Some(view) = rich_view_ft.as_ref()
            {
                request_rich_article(&mut st, &frame_ft, view, &article);
                return;
            }
            let keep_alt = show_image_alt_for(&cfg, st.db.as_ref(), &article.feed_id);
            let cache_key = reader_cache_key(&article, keep_alt, &translation_variant(&cfg));
            if let Some((text, source)) = st
                .reader_cache
                .get(&cache_key, cfg.get_bool("cache_full_text", false))
            {
                st.reader_generation = st.reader_generation.wrapping_add(1);
                st.pending_fulltext = None;
                set_reader_text(
                    &reader,
                    &mut st.reader_place,
                    &fulltext_reader_text(
                        &article.title,
                        article.author.as_deref().unwrap_or(""),
                        &text,
                    ),
                );
                frame_ft.set_status_text(
                    &t("Full text ({source}, cached)").replace("{source}", source),
                    0,
                );
                return;
            }
            if st
                .pending_fulltext
                .as_ref()
                .is_some_and(|(generation, key)| {
                    *generation == st.reader_generation && key == &cache_key
                })
            {
                return;
            }
            st.reader_generation = st.reader_generation.wrapping_add(1);
            st.pending_fulltext = Some((st.reader_generation, cache_key.clone()));
            let request = blindrss_core::reader_cache::ReaderRequest {
                key: cache_key,
                article_id: article.id.clone(),
                url: article.url.clone(),
                generation: st.reader_generation,
            };
            frame_ft.set_status_text(&t("Fetching full text..."), 0);
            let tx = tx_ft.clone();
            let url = article.url.clone();
            let article_feed = article.feed_id.clone();
            let article_content = article.content.clone();
            let article_id = article.id.clone();
            std::thread::spawn(move || {
                // YouTube articles use the dedicated full-text path
                // (description + chapters + transcript), like Python.
                // The gate is the same strict video identity the
                // reader paths use (Audit 8 Task 16), and the path
                // itself is the one shared ytfull pipeline.
                if blindrss_core::ytfull::is_youtube_video_url(&url) {
                    let result = blindrss_core::download::youtube_full_text_in_language(
                        &url,
                        &ui_language(),
                    )
                    .map(auto_translate_text);
                    let _ = tx.send(RefreshMsg::YoutubeText(request, result));
                } else {
                    let jar = blindrss_core::cookies::load_jar_beside(&config_path());
                    let header = blindrss_core::cookies::cookie_header_for(&jar, &url);
                    // Per-feed extraction encoding: Python's
                    // fulltext_encoding wins; the shipped
                    // feed_settings.encoding remains the fallback
                    // (Audit 8 G08).
                    let encoding = Db::open(&db_path())
                        .ok()
                        .and_then(|db| db.feed_settings(&article_feed).ok())
                        .and_then(|s| {
                            let pick = |key: &str| {
                                s.get(key)
                                    .and_then(|v| v.as_str())
                                    .map(|v| v.trim().to_string())
                                    .filter(|v| !v.is_empty())
                            };
                            pick("fulltext_encoding").or_else(|| pick("encoding"))
                        })
                        .unwrap_or_default();
                    let (outcome, first_html) = blindrss_core::extract::fetch_full_text_opts(
                        &url,
                        &header,
                        article_content.as_deref(),
                        &encoding,
                        keep_alt,
                    );
                    // Full-text arbitration (PARITY 7.6): when
                    // the active provider is Miniflux, its
                    // server-side fetch-content competes with
                    // the local cascade; the more complete
                    // result wins.
                    let outcome = arbitrate_full_text(outcome, &article_id, &url);
                    // Automatic translation happens here, on
                    // the worker, before caching — Python's
                    // pipeline translates the rendered text
                    // inside its full-text worker (Audit 8 O07).
                    let outcome = match outcome {
                        blindrss_core::extract::ExtractOutcome::Article {
                            title,
                            text,
                            source,
                        } => blindrss_core::extract::ExtractOutcome::Article {
                            title,
                            text: auto_translate_text(text),
                            source,
                        },
                        other => other,
                    };
                    let _ = tx.send(RefreshMsg::FullText(request, outcome, first_html));
                }
            });
            // Switching back to this reader starts or reuses this plain load;
            // rich mode requests only its own full article above.
        });

        // Translate Article: send the reader's text (or the
        // article body) to the configured LLM provider on a
        // worker; the translation replaces the reader content.
        let state_tl = state.clone();
        let frame_tl = frame;
        let tx_tl = tx.clone();
        let act_translate: Rc<dyn Fn()> = Rc::new(move || {
            let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
            if !cfg.get_bool("translation_enabled", false) {
                frame_tl.set_status_text(&t("Translation is disabled — enable it in Settings"), 0);
                return;
            }
            let (article, text) = {
                let st = state_tl.borrow();
                let Some(article) = st
                    .selected_article
                    .and_then(|i| st.articles.get(i))
                    .cloned()
                else {
                    frame_tl.set_status_text(&t("No article selected"), 0);
                    return;
                };
                let shown = reader.get_value();
                let text = if shown.trim().is_empty() {
                    article
                        .content
                        .clone()
                        .or(article.description.clone())
                        .unwrap_or_default()
                } else {
                    shown
                };
                (article, text)
            };
            if text.trim().is_empty() {
                frame_tl.set_status_text(&t("Nothing to translate"), 0);
                return;
            }
            // Normalize the configured target to a BCP-47 tag
            // (article_lang.normalize_lang); junk falls back to
            // English rather than reaching the provider as-is.
            let target = blindrss_core::article_lang::normalize_lang(Some(
                cfg.get_str("translation_target_language", "en"),
            ))
            .unwrap_or_else(|| "en".to_string());
            // Skip work when the text already reads as the
            // target language (article_lang priority: declared
            // language wins — here the heuristic over the text).
            let detected = blindrss_core::translate::detect_language(&text);
            let target_primary = target.split('-').next().unwrap_or("en");
            if !detected.is_empty() && detected == target_primary {
                frame_tl.set_status_text(&t("Article is already in the target language"), 0);
                return;
            }
            frame_tl.set_status_text(&t("Translating..."), 0);
            // The result is applied only under this exact
            // identity (Audit 8 O08): same article, same
            // reader generation, same provider/language/model
            // variant. Bumping the generation also retires
            // any in-flight full-text application, like
            // Python's mode/token change.
            let request = {
                let mut st = state_tl.borrow_mut();
                st.reader_generation = st.reader_generation.wrapping_add(1);
                st.pending_fulltext = None;
                st.auto_load = None;
                blindrss_core::reader_cache::TranslationRequest {
                    article_id: article.id.clone(),
                    generation: st.reader_generation,
                    variant: translation_variant(&cfg),
                }
            };
            let tx = tx_tl.clone();
            std::thread::spawn(move || {
                let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                let result = blindrss_core::translate::translate_text(&cfg, &text, &target);
                let _ = tx.send(RefreshMsg::Translated(request, result));
            });
        });

        // Toggle Read: flips the selected article locally and
        // propagates to the hosted provider when it came from one.
        let state_tr = state.clone();
        let frame_tr = frame;
        let list_tr = list;
        let act_toggle_read: Rc<dyn Fn()> = Rc::new(move || {
            let mut st = state_tr.borrow_mut();
            if state_guard_deleted_view(&st, &frame_tr) {
                return;
            }
            let indices = selected_article_indices(&list_tr, &st);
            if indices.is_empty() {
                frame_tr.set_status_text(&t("No article selected"), 0);
                return;
            }
            let articles: Vec<Article> = indices.iter().map(|&i| st.articles[i].clone()).collect();
            let new_state = !articles.iter().any(|a| a.is_read);
            for (i, article) in indices.iter().zip(&articles) {
                if let Some(db) = &st.db {
                    mark_article_read(db, article, new_state);
                }
                st.articles[*i].is_read = new_state;
            }
            refill_articles(&mut st, &list_tr);
            frame_tr.set_status_text(
                &t("Marked {count} article(s) {state}")
                    .replace("{count}", &articles.len().to_string())
                    .replace("{state}", &if new_state { t("read") } else { t("unread") }),
                0,
            );
            announce(
                "status_toggle",
                &if new_state { t("Read") } else { t("Unread") },
            );
            drop(st);
            for article in articles {
                propagate_read_state(&article, new_state);
            }
        });

        // Edit Feed: title + URL prompts for the tree-selected feed.
        let state_ef = state.clone();
        let frame_ef = frame;
        let tree_ef = tree;
        let list_ef = list;
        let tx_ef = tx.clone();
        let act_edit_feed: Rc<dyn Fn()> = Rc::new(move || {
            let (feed, db_ok) = {
                let st = state_ef.borrow();
                (
                    st.selected_feed
                        .as_ref()
                        .and_then(|id| st.feeds.iter().find(|f| &f.id == id).cloned()),
                    st.db.is_some(),
                )
            };
            let Some(feed) = feed else {
                tell_no_feed_selected(&frame_ef);
                return;
            };
            if !db_ok {
                return;
            }
            let Some(title) = prompt_focus(
                &frame_ef,
                "Feed title:",
                "Edit Feed",
                &feed.title,
                &state_ef,
                &tree_ef,
                &list_ef,
            ) else {
                return;
            };
            let Some(url) = prompt_focus(
                &frame_ef,
                "Feed URL:",
                "Edit Feed",
                &feed.url,
                &state_ef,
                &tree_ef,
                &list_ef,
            ) else {
                return;
            };
            let mut st = state_ef.borrow_mut();
            if let Some(db) = &st.db {
                let _ = db.update_feed(
                    &feed.id,
                    if title.trim().is_empty() {
                        None
                    } else {
                        Some(title.trim())
                    },
                    if url.trim().is_empty() {
                        None
                    } else {
                        Some(url.trim())
                    },
                );
                st.feeds = db.feeds().unwrap_or_default();
            }
            drop(st);
            // Hosted: the same edit goes to the server through
            // the provider (changed fields only).
            push_feed_update(
                &tx_ef,
                feed.clone(),
                if title.trim().is_empty() || title.trim() == feed.title {
                    None
                } else {
                    Some(title.trim().to_string())
                },
                if url.trim().is_empty() || url.trim() == feed.url {
                    None
                } else {
                    Some(url.trim().to_string())
                },
                None,
            );
            let mut st = state_ef.borrow_mut();
            rebuild_tree(&mut st, &tree_ef);
            refill_articles(&mut st, &list_ef);
            frame_ef.set_status_text(&t("Feed updated"), 0);
        });

        // (Rename Category went away with the button panel,
        // 2026-11-09: it was button-only, and Edit Category
        // below covers the rename.)
        // Edit Category (tree context / feeds.edit_selected):
        // Python's CategoryPropertiesDialog (Batch 41a) — rename
        // the leaf and/or move under another category, applied
        // as Python does: move first (Db::move_category), then
        // rename the leaf (Db::rename_category).
        let state_ec = state.clone();
        let frame_ec = frame;
        let tree_ec = tree;
        let list_ec = list;
        let tx_ec = tx.clone();
        let act_edit_category: Rc<dyn Fn()> = Rc::new(move || {
            let (category, db_ok) = {
                let st = state_ec.borrow();
                (selected_category(&st), st.db.is_some())
            };
            let Some(category) = category else {
                tell_no_category_selected(&frame_ec);
                return;
            };
            if is_protected_uncategorized(Some(&category)) {
                frame_ec.set_status_text(
                    &t("The Uncategorized folder cannot be renamed or moved."),
                    0,
                );
                return;
            }
            if !db_ok {
                return;
            }
            let new_path = {
                let st = state_ec.borrow();
                let Some(db) = st.db.as_ref() else { return };
                dialogs::show_category_properties(&frame_ec, db, &category)
            };
            restore_focus(&state_ec.borrow(), &tree_ec, &list_ec);
            let Some(new_path) = new_path else { return };
            if new_path == category {
                return;
            }
            let (new_leaf, new_parent) = (
                blindrss_core::category_display_leaf(&new_path),
                blindrss_core::category_parent_path(&new_path),
            );
            let old_leaf = blindrss_core::category_display_leaf(&category);
            let old_parent = blindrss_core::category_parent_path(&category);
            let titles: Vec<String> = {
                let st = state_ec.borrow();
                st.db
                    .as_ref()
                    .and_then(|db| db.categories().ok())
                    .map(|cats| cats.into_iter().map(|c| c.title).collect())
                    .unwrap_or_default()
            };
            let mapping = blindrss_core::category_subtree_mapping(&titles, &category, &new_path);
            let mut st = state_ec.borrow_mut();
            if let Some(db) = &st.db {
                if let Some(parent) = &new_parent {
                    let _ = db.ensure_category_path(parent);
                }
                // Move first, then rename (Python's order: the
                // only collision that can block is at the
                // destination).
                let mut current = category.clone();
                if new_parent != old_parent {
                    if matches!(db.move_category(&current, new_parent.as_deref()), Ok(true)) {
                        current =
                            blindrss_core::make_category_path(new_parent.as_deref(), &old_leaf);
                    } else {
                        drop(st);
                        frame_ec.set_status_text(
                            &t("Category could not be moved (name taken at the destination)"),
                            0,
                        );
                        return;
                    }
                }
                if new_leaf != old_leaf {
                    let _ = db.rename_category(&current, &new_leaf);
                }
                st.feeds = db.feeds().unwrap_or_default();
            }
            drop(st);
            remap_global_delete_behavior(&mapping);
            mirror_hosted_category(&tx_ec, Some((category.clone(), new_path.clone())), None);
            let mut st = state_ec.borrow_mut();
            rebuild_tree(&mut st, &tree_ec);
            refill_articles(&mut st, &list_ec);
            frame_ec.set_status_text(&t("Category updated"), 0);
        });

        // Set Feed Category: prompt (blank = uncategorized); a new
        // name creates the category.
        let state_sc = state.clone();
        let frame_sc = frame;
        let tree_sc = tree;
        let list_sc = list;
        let tx_sc = tx.clone();
        let act_set_cat: Rc<dyn Fn()> = Rc::new(move || {
            let (feed, db_ok) = {
                let st = state_sc.borrow();
                (
                    st.selected_feed
                        .as_ref()
                        .and_then(|id| st.feeds.iter().find(|f| &f.id == id).cloned()),
                    st.db.is_some(),
                )
            };
            let Some(feed) = feed else {
                tell_no_feed_selected(&frame_sc);
                return;
            };
            if !db_ok {
                return;
            }
            let Some(name) = prompt_focus(
                &frame_sc,
                "Category (blank for none):",
                "Set Feed Category",
                feed.category.as_deref().unwrap_or(""),
                &state_sc,
                &tree_sc,
                &list_sc,
            ) else {
                return;
            };
            let name = name.trim();
            let mut st = state_sc.borrow_mut();
            if let Some(db) = &st.db {
                if name.is_empty() {
                    let _ = db.set_feed_category(&feed.id, None);
                } else {
                    let _ = db.add_category(name);
                    let _ = db.set_feed_category(&feed.id, Some(name));
                }
                st.feeds = db.feeds().unwrap_or_default();
            }
            drop(st);
            // Hosted: reassignment is a server change too —
            // a label add/remove for the GReader family, a
            // category_id change for Miniflux — through
            // provider.update_feed with the pre-edit feed as
            // the snapshot (its category is the old label).
            // Some("") clears the category.
            if name != feed.category.as_deref().unwrap_or("") {
                push_feed_update(&tx_sc, feed.clone(), None, None, Some(name.to_string()));
            }
            let mut st = state_sc.borrow_mut();
            rebuild_tree(&mut st, &tree_sc);
            refill_articles(&mut st, &list_sc);
            frame_sc.set_status_text(&t("Feed category set"), 0);
        });

        // Resolve media and its request headers on a worker.
        // `play_article` is the parameterized core (Audit 8
        // Task 27, F04): the archive manager's Play routes its
        // own article through the same path via
        // `activate_article` below.
        let state_pm = state.clone();
        let frame_pm = frame;
        let tx_pm = tx.clone();
        let play_article: Rc<dyn Fn(Article)> = Rc::new(move |mut article: Article| {
            {
                let st = state_pm.borrow();
                // Media detection scans the body for embedded
                // media; list rows are light, so resolve it first.
                ensure_content(st.db.as_ref(), &mut article);
            }
            // The player session opens NOW, in its loading
            // state (Audit 8 M11): the resolution below runs on
            // the worker and is delivered under this
            // generation. Activating the media the session
            // already holds only toggles it — nothing resolves.
            let pgen = match player::begin_play(&frame_pm, &article) {
                player::BeginOutcome::Toggled => return,
                player::BeginOutcome::Loading(pgen) => pgen,
            };
            {
                let mut st = state_pm.borrow_mut();
                st.pending_play = Some(article.clone());
                st.pending_play_gen = pgen;
            }
            frame_pm.set_status_text(&t("Finding playable media..."), 0);
            let tx = tx_pm.clone();
            let id = article.id.clone();
            let path = db_path();
            std::thread::spawn(move || {
                let resolved = blindrss_core::media::resolve_article_for_play(
                    &blindrss_core::config::Config::load(&config_path()).unwrap_or_default(),
                    &article,
                );
                let (result, via_ytdlp) = match resolved {
                    Ok(r) => {
                        if r.detected
                            && let Ok(db) = Db::open(&path)
                        {
                            let _ = db.update_article_media(
                                &article.id,
                                &r.url,
                                r.media_type.as_deref(),
                            );
                        }
                        let headers = playback_headers_for(&article, &r.url, &path);
                        let url = maybe_cache_youtube(&article, &r.url, r.via_ytdlp);
                        (Ok((url, headers)), r.via_ytdlp)
                    }
                    Err(e) => (Err(e), false),
                };
                let _ = tx.send(RefreshMsg::MediaReady(pgen, id.clone(), result));
                // The yt-dlp metadata lookup runs only after
                // the stream is on its way: it must never delay
                // the audio (M11). Its chapters apply only
                // while this generation is still current.
                if via_ytdlp {
                    let info = blindrss_core::media::info(&article.url).ok();
                    let _ = tx.send(RefreshMsg::MediaInfoReady(pgen, id, info));
                }
            });
        });
        let act_play: Rc<dyn Fn()> = {
            let state_pl = state.clone();
            let frame_pl = frame;
            let play_article = play_article.clone();
            Rc::new(move || {
                let st = state_pl.borrow();
                let Some(article) = st
                    .selected_article
                    .and_then(|i| st.articles.get(i))
                    .cloned()
                else {
                    frame_pl.set_status_text(&t("No article selected"), 0);
                    return;
                };
                drop(st);
                play_article(article);
            })
        };
        *tray_play_slot.borrow_mut() = Some(act_play.clone());

        // Article activation (Enter or double-click in the
        // article list — Python's on_article_activate): an
        // article with playable media plays in the player;
        // anything else opens in the browser. The article is
        // marked read either way, as Python does.
        // `activate_article` is the parameterized core (Audit
        // 8 Task 27, F04): the podcast archive dialog's Play
        // routes its picked episode through here, exactly
        // like Python's archive `_on_play` calling the main
        // window's `_open_article`.
        let state_act = state.clone();
        let frame_act = frame;
        let play_for_act = play_article.clone();
        let activate_article: Rc<dyn Fn(Article)> = Rc::new(move |mut article: Article| {
            let mut st = state_act.borrow_mut();
            // The activation decision's last step detects media
            // in the body; list rows are light, so resolve it.
            ensure_content(st.db.as_ref(), &mut article);
            // Activation records the article opened (Python's
            // _open_article -> _mark_article_opened; Audit 8
            // G01) — read marking follows below.
            if let Some(db) = &st.db {
                let _ = db.mark_opened(&article.id);
            }
            let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
            let playable = downloaded_path_for(&cfg, &article).is_some()
                || article.media_url.as_deref().is_some_and(|u| {
                    !u.is_empty()
                        && blindrss_core::media::is_playable_media(u, article.media_type.as_deref())
                })
                || blindrss_core::media::is_ytdlp_supported(&article.url)
                || article.content.as_deref().is_some_and(|html| {
                    blindrss_core::media::detect_media_in_page(html, &article.url).is_some()
                });
            let was_unread = !article.is_read;
            if was_unread {
                if let Some(db) = &st.db {
                    mark_article_read(db, &article, true);
                }
                if let Some(row) = st.articles.iter_mut().find(|a| a.id == article.id) {
                    row.is_read = true;
                }
            }
            drop(st);
            if was_unread {
                propagate_read_state(&article, true);
            }
            if playable {
                play_for_act(article);
            } else if !article.url.is_empty() {
                open_article_link(&frame_act, &article.url);
            } else {
                frame_act.set_status_text(&t("Article has no media or link"), 0);
            }
        });
        // Notification activation (Audit 8 B09, Python's
        // `_handle_notification_activation`): a notification
        // click resolves that notification's own payload
        // (#6) — the current list
        // first, then the store, then the payload itself —
        // and opens the article through the same activation
        // core as Enter in the article list; an unresolvable
        // payload falls back to opening its URL.
        {
            let state_na = state.clone();
            let frame_na = frame;
            let activate_na = activate_article.clone();
            notification_center.borrow_mut().activate = Some(Rc::new(
                move |payload: blindrss_core::notify::ActivationPayload| {
                    let article = {
                        let st = state_na.borrow();
                        blindrss_core::notify::resolve_payload_article(
                            &payload,
                            &st.articles,
                            st.db.as_ref(),
                        )
                    };
                    match article {
                        Some(article) => activate_na(article),
                        None => {
                            let url = payload.url.trim();
                            if !url.is_empty() {
                                open_article_link(&frame_na, url);
                            }
                        }
                    }
                },
            ));
        }
        let act_activate: Rc<dyn Fn()> = {
            let state_aa = state.clone();
            let frame_aa = frame;
            let list_aa = list;
            let activate_article = activate_article.clone();
            Rc::new(move || {
                let mut st = state_aa.borrow_mut();
                // The trailing placeholder row of a paged view:
                // Enter loads the next page (Python's "Load more
                // items (Enter)").
                if st.selected_article == Some(st.articles.len())
                    && st.view_total > st.articles.len() as i64
                {
                    load_more_articles(&mut st, &list_aa);
                    return;
                }
                let Some(article) = st
                    .selected_article
                    .and_then(|i| st.articles.get(i))
                    .cloned()
                else {
                    frame_aa.set_status_text(&t("No article selected"), 0);
                    return;
                };
                drop(st);
                activate_article(article);
            })
        };
        {
            let a = act_activate.clone();
            list.on_item_activated(move |_| a());
        }

        // New Smart Folder: the full condition editor dialog
        // (Python's SmartFolderDialog).
        let state_nsf = state.clone();
        let frame_nsf = frame;
        let tree_nsf = tree;
        let list_nsf = list;
        let act_new_sf: Rc<dyn Fn()> = Rc::new(move || {
            let empty = serde_json::json!({"match": "all", "conditions": []});
            let Some((name, rule)) =
                dialogs::edit_smart_folder(&frame_nsf, "New Smart Folder", "", &empty)
            else {
                restore_focus(&state_nsf.borrow(), &tree_nsf, &list_nsf);
                return;
            };
            let mut st = state_nsf.borrow_mut();
            if let Some(db) = &st.db {
                let _ = db.create_smart_folder(&name, &rule.to_string());
            }
            rebuild_tree(&mut st, &tree_nsf);
            refill_articles(&mut st, &list_nsf);
            frame_nsf.set_status_text(&t("Smart folder created"), 0);
            restore_focus(&st, &tree_nsf, &list_nsf);
        });

        // Edit Smart Folder: the same editor over the selected
        // smart folder's stored rule.
        let state_esf = state.clone();
        let frame_esf = frame;
        let tree_esf = tree;
        let list_esf = list;
        let act_edit_sf: Rc<dyn Fn()> = Rc::new(move || {
            let folder = {
                let st = state_esf.borrow();
                let Some(id) = st
                    .selected_feed
                    .as_ref()
                    .and_then(|f| f.strip_prefix("smart:"))
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                else {
                    frame_esf.set_status_text(&t("Select a smart folder in the tree first"), 0);
                    return;
                };
                st.db.as_ref().and_then(|db| {
                    db.smart_folders().ok().and_then(|folders| {
                        folders
                            .into_iter()
                            .find(|(fid, ..)| *fid == id)
                            .map(|(_, name, rule_json, _)| (id, name, rule_json))
                    })
                })
            };
            let Some((id, name0, rule_json)) = folder else {
                return;
            };
            let rule0: serde_json::Value =
                serde_json::from_str(&rule_json).unwrap_or(serde_json::Value::Null);
            let Some((name, rule)) =
                dialogs::edit_smart_folder(&frame_esf, "Edit Smart Folder", &name0, &rule0)
            else {
                restore_focus(&state_esf.borrow(), &tree_esf, &list_esf);
                return;
            };
            let mut st = state_esf.borrow_mut();
            if let Some(db) = &st.db {
                let _ = db.update_smart_folder(&id, &name, &rule.to_string());
            }
            rebuild_tree(&mut st, &tree_esf);
            refill_articles(&mut st, &list_esf);
            frame_esf.set_status_text(&t("Smart folder updated"), 0);
            restore_focus(&st, &tree_esf, &list_esf);
        });

        // Filter Rules manager (Tools): list/editor/reorder/
        // apply-to-existing dialog; it works on its own database
        // connections, modal, then we refill (Apply may have
        // changed article states).
        let state_fr = state.clone();
        let frame_fr = frame;
        let tree_fr = tree;
        let list_fr = list;
        let act_filter_rules: Rc<dyn Fn()> = Rc::new(move || {
            {
                let st = state_fr.borrow();
                let Some(db) = st.db.as_ref() else { return };
                dialogs::show_filter_rules(&frame_fr, db);
            }
            let mut st = state_fr.borrow_mut();
            refill_articles(&mut st, &list_fr);
            restore_focus(&st, &tree_fr, &list_fr);
        });

        // RSS Log (Tools): the persistent import / refresh /
        // full-text record, shown modal over the main window.
        let state_rl = state.clone();
        let frame_rl = frame;
        let tree_rl = tree;
        let list_rl = list;
        let act_rss_log: Rc<dyn Fn()> = Rc::new(move || {
            dialogs::show_rss_log(&frame_rl);
            restore_focus(&state_rl.borrow(), &tree_rl, &list_rl);
        });

        // Feed Properties (Feeds menu / tree context menu).
        let state_fp = state.clone();
        let frame_fp = frame;
        let tree_fp = tree;
        let list_fp = list;
        let tx_fp = tx.clone();
        let act_feed_props: Rc<dyn Fn()> = Rc::new(move || {
            let feed = {
                let st = state_fp.borrow();
                st.selected_feed
                    .as_ref()
                    .and_then(|id| st.feeds.iter().find(|f| &f.id == id).cloned())
            };
            let Some(feed) = feed else {
                tell_no_feed_selected(&frame_fp);
                return;
            };
            // `feed` is the pre-dialog snapshot (title/url/
            // category). The dialog applies its edits to the
            // cache Db directly; for a hosted feed the diff
            // against this snapshot is then pushed through
            // provider.update_feed on a worker (remote edit
            // first, idempotent cache re-apply after success;
            // a remote failure surfaces in the status bar).
            // The encoding override stays local-only — hosted
            // providers have no such server field.
            let changed = {
                let st = state_fp.borrow();
                match st.db.as_ref() {
                    Some(db) => dialogs::show_feed_properties(&frame_fp, db, &feed),
                    None => false,
                }
            };
            if changed {
                let after = {
                    let mut st = state_fp.borrow_mut();
                    st.feeds = st
                        .db
                        .as_ref()
                        .and_then(|db| db.feeds().ok())
                        .unwrap_or_default();
                    rebuild_tree(&mut st, &tree_fp);
                    refill_articles(&mut st, &list_fp);
                    st.feeds.iter().find(|f| f.id == feed.id).cloned()
                };
                if let Some(after) = after {
                    push_feed_update(
                        &tx_fp,
                        feed.clone(),
                        if after.title != feed.title {
                            Some(after.title.clone())
                        } else {
                            None
                        },
                        if after.url != feed.url {
                            Some(after.url.clone())
                        } else {
                            None
                        },
                        if after.category != feed.category {
                            Some(after.category.clone().unwrap_or_default())
                        } else {
                            None
                        },
                    );
                }
            }
            restore_focus(&state_fp.borrow(), &tree_fp, &list_fp);
        });

        // About BlindRSS (Help menu).
        let frame_about = frame;
        let state_about = state.clone();
        let tree_about = tree;
        let list_about = list;
        let act_about: Rc<dyn Fn()> = Rc::new(move || {
            dialogs::show_about(&frame_about);
            restore_focus(&state_about.borrow(), &tree_about, &list_about);
        });

        // Open Article from URL (Tools): dialog, then the
        // article window loads the page itself (Audit 8 G13).
        let frame_oa = frame;
        let act_open_article: Rc<dyn Fn()> = Rc::new(move || {
            // Python on_open_article_url (Audit 8 G13): the
            // dialog is prefilled with the clipboard contents
            // when they are a usable URL, offers the starting
            // reader, and the article window opens immediately
            // — the page loads inside it, asynchronously,
            // instead of this command blocking on a plain-text
            // prefetch before any window appears.
            let clipboard_url = wxdragon::prelude::Clipboard::get()
                .get_text()
                .map(|t| blindrss_core::media_url::normalize_media_url(t.trim()))
                .unwrap_or_default();
            let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
            let Some((typed, rich)) = dialogs::show_open_article_dialog(
                &frame_oa,
                &clipboard_url,
                cfg.get_bool("full_text_rich_view", false),
            ) else {
                return;
            };
            let url = blindrss_core::media_url::normalize_media_url(typed.trim());
            if url.is_empty() {
                let message = if typed.trim().is_empty() {
                    "Paste the address of an article first."
                } else {
                    "That does not look like an article address. Paste the full address, starting with http:// or https://."
                };
                let dialog =
                    wxdragon::prelude::MessageDialog::builder(&frame_oa, message, "Open Article")
                        .with_style(
                            wxdragon::prelude::MessageDialogStyle::OK
                                | wxdragon::prelude::MessageDialogStyle::IconInformation,
                        )
                        .build();
                dialog.show_modal();
                dialog.destroy();
                return;
            }
            article_window::open_url(&url, rich);
        });

        // Open Media URL (Tools): play an arbitrary media URL in
        // the player.
        let frame_om = frame;
        let state_om = state.clone();
        let tree_om = tree;
        let list_om = list;
        let play_om = play_article.clone();
        let act_open_media: Rc<dyn Fn()> = Rc::new(move || {
            let Some(url) = prompt_focus(
                &frame_om,
                "Media URL:",
                "Open Media URL",
                "",
                &state_om,
                &tree_om,
                &list_om,
            ) else {
                return;
            };
            // Clean the paste the Python way (media_url.py):
            // scheme-less and protocol-relative pastes work,
            // search phrases and mailto:/magnet: do not.
            let url = blindrss_core::media_url::normalize_media_url(url.trim());
            if url.is_empty() {
                frame_om.set_status_text(&t("That does not look like a media URL"), 0);
                return;
            }
            let article = blindrss_core::Article {
                id: url.clone(),
                feed_id: String::new(),
                // yt-dlp pages have no file name ("watch"): name
                // them by the link, direct files by their name.
                title: if blindrss_core::media::is_ytdlp_supported(&url) {
                    url.clone()
                } else {
                    blindrss_core::media_url::title_from_url(&url)
                },
                url: url.clone(),
                content: None,
                description: None,
                date: None,
                author: None,
                is_read: true,
                is_favorite: false,
                media_url: Some(url.clone()),
                media_type: None,
            };
            // Same resolve chain as activating an article
            // (Python's stream_media_url -> load_media with
            // use_ytdlp): a YouTube page goes through InnerTube
            // or yt-dlp. Handing the page URL straight to VLC
            // "played" the HTML, ended at once and marked the
            // link completed. play_article opens the session
            // first (M11) and toggles an already-loaded URL.
            play_om(article);
        });

        // Video Search (Tools): cross-site yt-dlp search dialog;
        // Play resolves through the normal playback path,
        // Subscribe acts on the result's retained native/source
        // target through the provider-aware subscribe action.
        let frame_vs = frame;
        let state_vs = state.clone();
        let tx_vs = tx.clone();
        let act_video_search: Rc<dyn Fn()> =
            Rc::new(
                move || match dialogs::show_video_search(&frame_vs, &config_path()) {
                    Some(("play", result)) => {
                        let article = blindrss_core::Article {
                            id: result.url.clone(),
                            feed_id: String::new(),
                            title: result.title.clone(),
                            url: result.url.clone(),
                            content: None,
                            description: None,
                            date: None,
                            author: result.uploader.clone(),
                            is_read: true,
                            is_favorite: false,
                            media_url: Some(result.url.clone()),
                            media_type: None,
                        };
                        // The session opens before the resolve
                        // (M11); re-choosing the loaded result
                        // toggles it instead.
                        let pgen = match player::begin_play(&frame_vs, &article) {
                            player::BeginOutcome::Toggled => return,
                            player::BeginOutcome::Loading(pgen) => pgen,
                        };
                        {
                            let mut st = state_vs.borrow_mut();
                            st.pending_play = Some(article.clone());
                            st.pending_play_gen = pgen;
                        }
                        frame_vs.set_status_text(&t("Loading..."), 0);
                        let tx = tx_vs.clone();
                        let path = db_path();
                        std::thread::spawn(move || {
                            let id = article.id.clone();
                            let resolved = blindrss_core::media::resolve_article_for_play(
                                &blindrss_core::config::Config::load(&config_path())
                                    .unwrap_or_default(),
                                &article,
                            );
                            let (resolved, via_ytdlp) = match resolved {
                                Ok(r) => {
                                    let headers = playback_headers_for(&article, &r.url, &path);
                                    (Ok((r.url, headers)), r.via_ytdlp)
                                }
                                Err(e) => (Err(e), false),
                            };
                            let _ = tx.send(RefreshMsg::MediaReady(pgen, id.clone(), resolved));
                            if via_ytdlp {
                                let info = blindrss_core::media::info(&article.url).ok();
                                let _ = tx.send(RefreshMsg::MediaInfoReady(pgen, id, info));
                            }
                        });
                    }
                    Some((action, result)) => {
                        // Subscribe best / native / source
                        // (Audit 8 F05): act on the result's
                        // retained target — the native feed
                        // when there is one, else the source
                        // channel page — never the bare video
                        // URL, and through the one
                        // provider-aware subscribe action.
                        let target = match action {
                            "subscribe_native" => result.native_feed_url.clone(),
                            "subscribe_source" => result.source_subscribe_url.clone(),
                            _ => result.best_subscribe_url().unwrap_or("").to_string(),
                        };
                        if target.is_empty() {
                            frame_vs
                                .set_status_text(&t("That result has no subscription target"), 0);
                            return;
                        }
                        frame_vs.set_status_text(
                            &t("Adding {target}...").replace("{target}", &target.to_string()),
                            0,
                        );
                        spawn_subscribe(&tx_vs, &target, None);
                    }
                    _ => {}
                },
            );

        // Persistent Search (Tools): manage saved searches and
        // run one into the article list via the existing search.
        let frame_ps = frame;
        let act_search_ps = act_search.clone();
        let act_persistent: Rc<dyn Fn()> = Rc::new(move || {
            if let Some(query) = dialogs::show_persistent_searches(&frame_ps, &config_path()) {
                search_box.set_value(&query);
                act_search_ps();
            }
        });

        // Add Shortcuts (Batch 42): Python's
        // AddShortcutsDialog.
        let frame_as = frame;
        let act_add_shortcuts: Rc<dyn Fn()> = Rc::new(move || {
            dialogs::show_add_shortcuts(&frame_as);
        });

        // Article Window (Article menu): the selected article in
        // its own window. With the rich view on, the window gets
        // the HTML rendering too and offers Python's "Show in HTML
        // view" switch; the render runs on a worker.
        let state_aw = state.clone();
        let frame_aw = frame;
        let act_article_window: Rc<dyn Fn()> = Rc::new(move || {
            let st = state_aw.borrow();
            let Some(article) = st
                .selected_article
                .and_then(|i| st.articles.get(i))
                .cloned()
            else {
                frame_aw.set_status_text(&t("No article selected"), 0);
                return;
            };
            let body = reader.get_value();
            let body = if body.trim().is_empty() {
                article
                    .content
                    .clone()
                    .or(article.description.clone())
                    .unwrap_or_default()
            } else {
                body
            };
            article_window::open_article(
                &article.title,
                &body,
                Some(&article.url),
                article.author.as_deref().unwrap_or(""),
            );
        });

        // Podcast Archive (Tools): pick a podcast feed, rescan
        // it against the Wayback Machine (same worker flow as
        // the tree's Rescan Archive).
        let state_pa = state.clone();
        let frame_pa = frame;
        let tree_pa = tree;
        let list_pa = list;
        let tx_pa = tx.clone();
        let on_archive_play: Rc<dyn Fn(&Article)> = {
            let activate = activate_article.clone();
            Rc::new(move |article: &Article| activate(article.clone()))
        };
        let act_podcast_archive: Rc<dyn Fn()> = Rc::new(move || {
            // The dialog gets its own connection, opened
            // outside any state borrow: its Play callback
            // re-enters the activation path, which borrows
            // state itself (Audit 8 Task 27, F04).
            let feed = {
                let Ok(db) = Db::open(&db_path()) else { return };
                dialogs::show_podcast_archive(&frame_pa, &db, on_archive_play.clone())
            };
            restore_focus(&state_pa.borrow(), &tree_pa, &list_pa);
            let Some(feed) = feed else { return };
            frame_pa.set_status_text(&t("Rescanning archive..."), 0);
            let tx = tx_pa.clone();
            std::thread::spawn(move || {
                let result = Db::open(&db_path())
                    .map_err(|e| format!("{e}"))
                    .and_then(|db| {
                        let global_behavior = blindrss_core::config::Config::load(&config_path())
                            .map(|c| c.get_str("delete_behavior", "deleted").to_string())
                            .unwrap_or_else(|_| "deleted".to_string());
                        blindrss_core::archive::rescan_archive(&db, &feed, &global_behavior)
                    });
                let _ = tx.send(RefreshMsg::ArchiveDone(feed.title.clone(), result));
            });
        });

        // Play queue (config "play_queue", Python's model):
        // start playback at an entry, resolving on a worker
        // exactly like Play; the player advances on finish.
        let state_qp = state.clone();
        let frame_qp = frame;
        let tx_qp = tx.clone();
        let act_play_queue_index: Rc<dyn Fn(usize)> = Rc::new(move |index: usize| {
            let entries = dialogs::load_queue(&config_path());
            let Some(_entry) = entries.get(index) else {
                return;
            };
            let stubs: Vec<Article> = entries.iter().map(queue_entry_article).collect();
            let article = stubs[index].clone();
            // The session opens on the entry immediately, with
            // its queue context (M11); a queue start is always
            // a fresh load, never a toggle.
            let pgen = match player::begin_queue_play(&frame_qp, &article, stubs.clone(), index) {
                player::BeginOutcome::Toggled => return,
                player::BeginOutcome::Loading(pgen) => pgen,
            };
            {
                let mut st = state_qp.borrow_mut();
                st.pending_play = Some(article.clone());
                st.pending_queue = Some((stubs, index));
                st.pending_play_gen = pgen;
            }
            frame_qp.set_status_text(&t("Loading queue entry..."), 0);
            let tx = tx_qp.clone();
            let path = db_path();
            std::thread::spawn(move || {
                let id = article.id.clone();
                let resolved = blindrss_core::media::resolve_article_for_play(
                    &blindrss_core::config::Config::load(&config_path()).unwrap_or_default(),
                    &article,
                );
                let (result, via_ytdlp) = match resolved {
                    Ok(r) => {
                        let headers = playback_headers_for(&article, &r.url, &path);
                        (Ok((r.url, headers)), r.via_ytdlp)
                    }
                    Err(e) => (Err(e), false),
                };
                let _ = tx.send(RefreshMsg::MediaReady(pgen, id.clone(), result));
                if via_ytdlp {
                    let info = blindrss_core::media::info(&article.url).ok();
                    let _ = tx.send(RefreshMsg::MediaInfoReady(pgen, id, info));
                }
            });
        });

        // Toggle Queue: add or remove the selected article.
        let state_tq = state.clone();
        let frame_tq = frame;
        let act_toggle_queue: Rc<dyn Fn()> = Rc::new(move || {
            let article = {
                let st = state_tq.borrow();
                st.selected_article
                    .and_then(|i| st.articles.get(i))
                    .cloned()
            };
            let Some(article) = article else {
                frame_tq.set_status_text(&t("No article selected"), 0);
                return;
            };
            let mut entries = dialogs::load_queue(&config_path());
            if let Some(pos) = entries.iter().position(|e| {
                e.get("article_id").and_then(|v| v.as_str()) == Some(article.id.as_str())
            }) {
                entries.remove(pos);
                dialogs::save_queue(&config_path(), &entries);
                frame_tq.set_status_text(&t("Removed from play queue"), 0);
                return;
            }
            let media_url = article
                .media_url
                .clone()
                .unwrap_or_else(|| article.url.clone());
            let feed_title = {
                let st = state_tq.borrow();
                st.feeds
                    .iter()
                    .find(|f| f.id == article.feed_id)
                    .map(|f| f.title.clone())
                    .unwrap_or_default()
            };
            entries.push(serde_json::json!({
                "article_id": article.id,
                "media_url": media_url,
                "use_ytdlp": article.media_url.is_none(),
                "title": article.title,
                "media_type": article.media_type.clone().unwrap_or_default(),
                "feed_id": article.feed_id,
                "feed_title": feed_title,
            }));
            dialogs::save_queue(&config_path(), &entries);
            frame_tq.set_status_text(&t("Added to play queue"), 0);
        });

        // Play Queue dialog (Article menu / queue.open).
        let frame_qo = frame;
        let state_qo = state.clone();
        let tree_qo = tree;
        let list_qo = list;
        let play_q = act_play_queue_index.clone();
        let act_queue_open: Rc<dyn Fn()> = Rc::new(move || {
            // The queue dialog's rows carry the shared time
            // annotation (Audit 8 G11) from ONE playback-state
            // scan, Python's pattern.
            let states: std::collections::HashMap<String, blindrss_core::PlaybackState> = state_qo
                .borrow()
                .db
                .as_ref()
                .and_then(|db| db.all_playback_states().ok())
                .map(|rows| rows.into_iter().collect())
                .unwrap_or_default();
            let picked = dialogs::show_queue(&frame_qo, &config_path(), &states);
            restore_focus(&state_qo.borrow(), &tree_qo, &list_qo);
            if let Some(index) = picked {
                play_q(index);
            }
        });

        // Queue Next / Previous: start from the mirrored
        // play_queue_index (the player keeps it current).
        let play_q2 = act_play_queue_index.clone();
        let frame_qn = frame;
        let act_queue_next: Rc<dyn Fn()> = Rc::new(move || {
            let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
            let cur = cfg.get_i64("play_queue_index", -1);
            let len = dialogs::load_queue(&config_path()).len() as i64;
            let next = cur + 1;
            if next >= 0 && next < len {
                play_q2(next as usize);
            } else {
                frame_qn.set_status_text(&t("No next queue entry"), 0);
            }
        });
        let play_q3 = act_play_queue_index.clone();
        let frame_qv = frame;
        let act_queue_prev: Rc<dyn Fn()> = Rc::new(move || {
            let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
            let cur = cfg.get_i64("play_queue_index", -1);
            let prev = cur - 1;
            if prev >= 0 {
                play_q3(prev as usize);
            } else {
                frame_qv.set_status_text(&t("No previous queue entry"), 0);
            }
        });

        // Feed Search (Tools): discovery dialog; subscribing
        // runs the same resolve-and-add flow as Add Feed.
        let state_fs = state.clone();
        let frame_fs = frame;
        let tree_fs = tree;
        let list_fs = list;
        let tx_fs = tx.clone();
        let act_feed_search: Rc<dyn Fn()> = Rc::new(move || {
            let Some(url) = dialogs::show_feed_search(&frame_fs) else {
                restore_focus(&state_fs.borrow(), &tree_fs, &list_fs);
                return;
            };
            restore_focus(&state_fs.borrow(), &tree_fs, &list_fs);
            {
                let st = state_fs.borrow();
                if st.feeds.iter().any(|f| f.url == url) {
                    frame_fs.set_status_text(&t("That feed is already subscribed"), 0);
                    return;
                }
            }
            frame_fs.set_status_text(&t("Adding {url}...").replace("{url}", &url.to_string()), 0);
            // The one provider-aware subscribe action
            // (Audit 8 G09): a hosted provider subscribes
            // on the server, not just locally.
            spawn_subscribe(&tx_fs, &url, None);
        });

        // Detect Feeds on Page (Feeds menu, Audit 8 F10):
        // Python's dedicated page detection — its own
        // handler, not the directory search it used to
        // alias. The scan runs on a worker; the drain
        // presents results (none -> message, one -> Add
        // Feed prefilled, many -> picker).
        let state_dp = state.clone();
        let frame_dp = frame;
        let tree_dp = tree;
        let list_dp = list;
        let tx_dp = tx.clone();
        let act_detect_page: Rc<dyn Fn()> = Rc::new(move || {
            let Some(url) = prompt_text(
                &frame_dp,
                "Enter the address of a webpage to scan for feeds:",
                "Detect Feeds on Page",
                "",
            ) else {
                restore_focus(&state_dp.borrow(), &tree_dp, &list_dp);
                return;
            };
            restore_focus(&state_dp.borrow(), &tree_dp, &list_dp);
            let url = url.trim().to_string();
            if url.is_empty() {
                return;
            }
            frame_dp.set_status_text(
                &t("Detecting feeds on {url}...").replace("{url}", &url.to_string()),
                0,
            );
            let tx = tx_dp.clone();
            std::thread::spawn(move || {
                let result = blindrss_core::discovery::detect_page_feeds(&url);
                let _ = tx.send(RefreshMsg::DetectedPageFeeds(result));
            });
        });

        // Import Site Cookies (Tools): Chromium profile cookies
        // merged into the jar beside the config.
        let state_ic = state.clone();
        let frame_ic = frame;
        let tree_ic = tree;
        let list_ic = list;
        let act_import_cookies: Rc<dyn Fn()> = Rc::new(move || {
            dialogs::show_import_cookies(&frame_ic, &config_path());
            restore_focus(&state_ic.borrow(), &tree_ic, &list_ic);
        });

        // Delete Smart Folder: deletes the smart folder selected in
        // the tree.
        let state_dsf = state.clone();
        let frame_dsf = frame;
        let tree_dsf = tree;
        let list_dsf = list;
        let act_del_sf: Rc<dyn Fn()> = Rc::new(move || {
            let mut st = state_dsf.borrow_mut();
            let Some(id) = st
                .selected_feed
                .as_ref()
                .and_then(|f| f.strip_prefix("smart:"))
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
            else {
                frame_dsf.set_status_text(&t("Select a smart folder in the tree first"), 0);
                return;
            };
            if let Some(db) = &st.db {
                let _ = db.delete_smart_folder(&id);
            }
            st.selected_feed = None;
            rebuild_tree(&mut st, &tree_dsf);
            refill_articles(&mut st, &list_dsf);
            frame_dsf.set_status_text(&t("Smart folder deleted"), 0);
        });

        // Download: the selected article's media (direct) or page
        // (yt-dlp) into the configured download directory.
        let download_action = |choose_format: bool| -> Rc<dyn Fn()> {
            let state = state.clone();
            let tx = tx.clone();
            Rc::new(move || {
                let articles: Vec<Article> = {
                    let st = state.borrow();
                    selected_article_indices(&list, &st)
                        .into_iter()
                        .map(|i| {
                            // Download resolution scans bodies
                            // for media; list rows are light.
                            let mut a = st.articles[i].clone();
                            ensure_content(st.db.as_ref(), &mut a);
                            a
                        })
                        .collect()
                };
                if articles.is_empty() {
                    frame.set_status_text(&t("No article selected"), 0);
                    return;
                }
                let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                if !cfg.get_bool("downloads_enabled", false) {
                    frame
                        .set_status_text(&t("Downloads are disabled — enable them in Settings"), 0);
                    return;
                }
                let format = if choose_format {
                    let labels: Vec<&str> = blindrss_core::download::DOWNLOAD_FORMAT_IDS
                        .iter()
                        .map(|id| blindrss_core::download::download_format_label(id))
                        .collect();
                    let dialog = SingleChoiceDialog::builder(
                        &frame,
                        "Download format:",
                        "Download As",
                        &labels,
                    )
                    .build();
                    let result = dialog.show_modal();
                    let selected = dialog.get_selection();
                    dialog.destroy();
                    restore_focus(&state.borrow(), &tree, &list);
                    if result != ID_OK {
                        return;
                    }
                    blindrss_core::download::DOWNLOAD_FORMAT_IDS
                        .get(selected as usize)
                        .copied()
                        .unwrap_or(blindrss_core::download::DOWNLOAD_FORMAT_DEFAULT)
                        .to_string()
                } else {
                    cfg.get_str("download_format", "video_best").to_string()
                };
                // Download layout (Audit 8 Task 22, M19,
                // Python _download_dir_for_article): each
                // article lands in its feed's folder under the
                // download root; pasted-link items (no feed)
                // go to the "Media Links" folder, Python's
                // MEDIA_URL_DOWNLOAD_FOLDER.
                let root = download_root(&cfg);
                let retention_secs = download_retention_seconds(&cfg);
                let feed_titles: std::collections::HashMap<String, String> = {
                    let st = state.borrow();
                    st.feeds
                        .iter()
                        .map(|f| (f.id.clone(), f.title.clone()))
                        .collect()
                };
                frame.set_status_text(&t("Downloading..."), 0);
                let tx = tx.clone();
                std::thread::spawn(move || {
                    for article in articles {
                        let feed_title = feed_titles.get(&article.feed_id).map(|t| t.as_str());
                        let folder_override = if article.feed_id.trim().is_empty() {
                            Some("Media Links")
                        } else {
                            None
                        };
                        let dir = blindrss_core::download::download_dir_for(
                            &root,
                            feed_title,
                            folder_override,
                        );
                        let result = if let Some(media) = article.media_url.as_deref().filter(|u| {
                            !u.is_empty()
                                && blindrss_core::media::is_playable_media(
                                    u,
                                    article.media_type.as_deref(),
                                )
                                && !blindrss_core::media::is_ytdlp_supported(u)
                        }) {
                            blindrss_core::download::download_direct(media, &dir, &article.title)
                        } else if !article.url.is_empty() {
                            // Same resolution as Play: yt-dlp only for
                            // supported sites or as the last resort; other
                            // pages are scanned for media first.
                            match blindrss_core::media::resolve_for_play(
                                article.media_url.as_deref(),
                                article.media_type.as_deref(),
                                &article.url,
                                article.content.as_deref(),
                            ) {
                                Ok(r) if r.via_ytdlp => {
                                    blindrss_core::download::download_with_ytdlp(
                                        &article.url,
                                        &dir,
                                        &format,
                                        &article.title,
                                    )
                                }
                                Ok(r) => blindrss_core::download::download_direct(
                                    &r.url,
                                    &dir,
                                    &article.title,
                                ),
                                Err(e) => Err(e),
                            }
                        } else {
                            Err("Article has nothing to download".to_string())
                        };
                        if result.is_ok() {
                            // Python applies retention to the
                            // folder after each download.
                            blindrss_core::download::apply_download_retention(&dir, retention_secs);
                        }
                        let _ = tx.send(RefreshMsg::DownloadDone(article, result));
                    }
                });
            })
        };
        let act_download = download_action(false);
        let act_download_as = download_action(true);

        // Import YouTube Takeout (Python's `on_import_
        // youtube_takeout` flow, Audit 8 Task 27, F11/F03):
        // pick the ZIP; a worker parses it and reads the
        // active provider's categories; the drain prompts
        // for source groups and a destination category; a
        // second worker imports through the provider. The
        // UI thread never parses or imports.
        let state_to = state.clone();
        let frame_to = frame;
        let tree_to = tree;
        let list_to = list;
        let tx_to = tx.clone();
        let act_takeout: Rc<dyn Fn()> = Rc::new(move || {
            let dlg = FileDialog::builder(&frame_to)
                .with_message("Select YouTube Takeout ZIP")
                .with_wildcard("ZIP files (*.zip)|*.zip")
                .with_style(FileDialogStyle::Open)
                .build();
            let rc = dlg.show_modal();
            restore_focus(&state_to.borrow(), &tree_to, &list_to);
            if rc != 5100 {
                return;
            }
            let Some(path) = dlg.get_path() else { return };
            frame_to.set_status_text(&t("Reading YouTube Takeout..."), 0);
            let tx = tx_to.clone();
            std::thread::spawn(move || {
                let result = (|| {
                    let bytes = std::fs::read(&path)
                        .map_err(|e| format!("Could not read Takeout file: {e}"))?;
                    let import = blindrss_core::takeout::parse_takeout_zip(&bytes)?;
                    let cfg =
                        blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                    let provider = blindrss_core::provider::get_provider(&cfg, db_path());
                    let categories = provider.categories().unwrap_or_default();
                    Ok((import, categories))
                })();
                let _ = tx.send(RefreshMsg::TakeoutParsed(result));
            });
        });

        // Rescan Archive: live document + newest Wayback snapshot
        // for the selected feed, on a worker thread/connection.
        let state_ar = state.clone();
        let frame_ar = frame;
        let tx_ar = tx.clone();
        let act_archive: Rc<dyn Fn()> = Rc::new(move || {
            let feed = {
                let st = state_ar.borrow();
                st.selected_feed
                    .as_ref()
                    .and_then(|id| st.feeds.iter().find(|f| &f.id == id).cloned())
            };
            let Some(feed) = feed else {
                tell_no_feed_selected(&frame_ar);
                return;
            };
            frame_ar.set_status_text(&t("Rescanning archive..."), 0);
            let tx = tx_ar.clone();
            std::thread::spawn(move || {
                let result = Db::open(&db_path())
                    .map_err(|e| format!("{e}"))
                    .and_then(|db| {
                        let global_behavior = blindrss_core::config::Config::load(&config_path())
                            .map(|c| c.get_str("delete_behavior", "deleted").to_string())
                            .unwrap_or_else(|_| "deleted".to_string());
                        blindrss_core::archive::rescan_archive(&db, &feed, &global_behavior)
                    });
                let _ = tx.send(RefreshMsg::ArchiveDone(feed.title.clone(), result));
            });
        });

        // Cast: resolve the article's stream, discover Chromecasts,
        // launch the default receiver and load the media — all on a
        // worker thread (SSDP + TLS would block the UI).
        let state_cast = state.clone();
        let frame_cast = frame;
        let tx_cast = tx.clone();
        let act_cast: Rc<dyn Fn()> = Rc::new(move || {
            let article = {
                let st = state_cast.borrow();
                st.selected_article
                    .and_then(|i| st.articles.get(i))
                    .cloned()
            };
            let Some(article) = article else {
                frame_cast.set_status_text(&t("No article selected"), 0);
                return;
            };
            frame_cast.set_status_text(&t("Looking for cast devices..."), 0);
            let tx = tx_cast.clone();
            let path = path.clone();
            std::thread::spawn(move || {
                let result =
                    (|| -> Result<(Vec<blindrss_core::cast::CastDevice>, String), String> {
                        let resolved = blindrss_core::media::resolve_article_for_play(
                            &blindrss_core::config::Config::load(&config_path())
                                .unwrap_or_default(),
                            &article,
                        )?;
                        let mut devices =
                            blindrss_core::cast::discover_all(std::time::Duration::from_secs(3));
                        // Configured Kodi hosts join discovery
                        // (mDNS does not reach every network).
                        let cfg =
                            blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                        if let Some(hosts) =
                            cfg.raw().get("cast_kodi_hosts").and_then(|v| v.as_array())
                        {
                            for h in hosts.iter().filter_map(|v| v.as_str()) {
                                let (host, port) = match h.rsplit_once(':') {
                                    Some((host, p)) => {
                                        (host.to_string(), p.parse().unwrap_or(8080))
                                    }
                                    None => (h.to_string(), 8080),
                                };
                                if !devices.iter().any(|d| d.host == host) {
                                    devices.push(blindrss_core::cast::CastDevice {
                                        name: format!("Kodi {host}"),
                                        host,
                                        port,
                                        kind: "kodi".to_string(),
                                        model: String::new(),
                                        endpoint: String::new(),
                                        sinks: Vec::new(),
                                    });
                                }
                            }
                        }
                        if devices.is_empty() {
                            return Err("No cast devices found on this network".to_string());
                        }
                        let headers = playback_headers_for(&article, &resolved.url, &path);
                        let url = blindrss_core::http_headers::protected_media_url(
                            &resolved.url,
                            &headers,
                        );
                        Ok((devices, url))
                    })();
                match result {
                    Ok((devices, url)) => {
                        let _ = tx.send(RefreshMsg::CastDevices(devices, article, url));
                    }
                    Err(e) => {
                        let _ = tx.send(RefreshMsg::CastDone(Err(e)));
                    }
                }
            });
        });

        // Stop AirPlay Cast: ends the RAOP stream (the other
        // protocols play autonomously on the device).
        let frame_sac = frame;
        let act_stop_cast: Rc<dyn Fn()> = Rc::new(move || {
            match raop_stop_registry()
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take()
            {
                Some(flag) => {
                    flag.store(true, std::sync::atomic::Ordering::Relaxed);
                    frame_sac.set_status_text(&t("AirPlay cast stopping"), 0);
                }
                None => frame_sac.set_status_text(&t("No AirPlay cast is running"), 0),
            }
        });

        // Backup / Restore / Prune / Updates.
        let frame_bk = frame;
        let state_bk = state.clone();
        let tree_bk = tree;
        let list_bk = list;
        let tx_bk = tx.clone();
        let act_backup: Rc<dyn Fn()> = Rc::new(move || {
            let dlg = FileDialog::builder(&frame_bk)
                .with_message("Save backup")
                .with_wildcard("ZIP files (*.zip)|*.zip")
                .with_style(FileDialogStyle::Save)
                .build();
            let rc = dlg.show_modal();
            restore_focus(&state_bk.borrow(), &tree_bk, &list_bk);
            if rc != 5100 {
                return;
            }
            if let Some(path) = dlg.get_path() {
                // Python runs the backup on a worker (VACUUM + ZIP
                // of a large library must not block the UI) and
                // reports through the drain, where the completion
                // message carries the sensitive-data notice.
                frame_bk.set_status_text(&t("Backing up data..."), 0);
                let tx_bk = tx_bk.clone();
                std::thread::spawn(move || {
                    let dest = PathBuf::from(&path);
                    let result = blindrss_core::maintenance::create_backup(
                        &db_path(),
                        &config_path(),
                        &data_dir(),
                        &dest,
                    )
                    .map(|()| dest);
                    let _ = tx_bk.send(RefreshMsg::BackupDone(result));
                });
            }
        });
        let state_rs = state.clone();
        let frame_rs = frame;
        let tree_rs = tree;
        let list_rs = list;
        let act_restore: Rc<dyn Fn()> = Rc::new(move || {
            let dlg = FileDialog::builder(&frame_rs)
                .with_message("Restore backup")
                .with_wildcard("ZIP files (*.zip)|*.zip")
                .with_style(FileDialogStyle::Open)
                .build();
            let rc = dlg.show_modal();
            restore_focus(&state_rs.borrow(), &tree_rs, &list_rs);
            if rc != 5100 {
                return;
            }
            if let Some(path) = dlg.get_path() {
                // Python stages a restore and applies it at the
                // next start, before the database opens — swapping
                // rss.db live under the open connection is unsafe.
                match blindrss_core::maintenance::stage_restore(&PathBuf::from(&path), &data_dir())
                {
                    Ok(()) => frame_rs
                        .set_status_text(&t("Restore staged — restart BlindRSS to apply it"), 0),
                    Err(e) => frame_rs
                        .set_status_text(&t("Restore: {e}").replace("{e}", &e.to_string()), 0),
                }
            }
        });
        let state_pr = state.clone();
        let frame_pr = frame;
        let list_pr = list;
        let act_prune: Rc<dyn Fn()> = Rc::new(move || {
            let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
            let Some(days) = blindrss_core::retention::retention_days(
                cfg.get_str("article_retention", "unlimited"),
            ) else {
                frame_pr
                    .set_status_text(&t("Article retention is unlimited — nothing to prune"), 0);
                return;
            };
            let mut st = state_pr.borrow_mut();
            match st.db.as_ref().map(|db| db.prune_old_articles(days)) {
                Some(Ok(n)) => {
                    refill_articles(&mut st, &list_pr);
                    frame_pr.set_status_text(
                        &t("Pruned {n} old article(s)").replace("{n}", &n.to_string()),
                        0,
                    );
                }
                Some(Err(e)) => {
                    frame_pr.set_status_text(&t("Prune: {e}").replace("{e}", &e.to_string()), 0)
                }
                None => frame_pr.set_status_text(&t("No database"), 0),
            }
        });
        // Check for Updates (Tools menu + Settings): ship-shape
        // runs the whole flow (check, dialog, verified download,
        // install/restart) on its own worker; Manual also reports
        // up-to-date and errors. ship-shape refuses overlapping
        // checks itself.
        let frame_up = frame;
        let act_update: Rc<dyn Fn()> = Rc::new(move || {
            if store_install() {
                open_in_browser("ms-windows-store://downloadsandupdates");
                return;
            }
            update::check(&frame_up, ship_shape::ui::CheckTrigger::Manual);
        });
        let frame_up_auto = frame;
        let act_update_auto: Rc<dyn Fn()> = Rc::new(move || {
            update::check(&frame_up_auto, ship_shape::ui::CheckTrigger::Automatic);
        });

        // Settings: provider accounts + download folder + Inoreader
        // OAuth connect, in a modal dialog. Maintenance actions live
        // in the dialog now (Brandon, 2026-10-30: the main page was
        // crowded with them); the dialog reports which one was
        // chosen and it runs here, after the dialog closes.
        // Article Columns editor (from Settings): modal layout
        // dialog, then re-apply the layout to the article list.
        let frame_col = frame;
        let state_col = state.clone();
        let tree_col = tree;
        let list_col = list;
        let act_columns: Rc<dyn Fn()> = Rc::new(move || {
            dialogs::show_article_columns(&frame_col, &config_path());
            let mut st = state_col.borrow_mut();
            setup_article_columns_for_view(&st, &list_col);
            refill_articles(&mut st, &list_col);
            restore_focus(&st, &tree_col, &list_col);
        });

        let frame_set = frame;
        let state_set = state.clone();
        let tree_set = tree;
        let list_set = list;
        let frame_eqd = frame;
        let act_equalizer: Rc<dyn Fn()> = Rc::new(move || {
            dialogs::show_equalizer(&frame_eqd, &config_path());
        });
        type Action = Rc<dyn Fn()>;
        let dispatch: Vec<(&'static str, Action)> = vec![
            ("backup", act_backup.clone()),
            ("restore", act_restore.clone()),
            ("takeout", act_takeout.clone()),
            ("archive", act_archive.clone()),
            ("sync", act_sync.clone()),
            ("prune", act_prune.clone()),
            ("update", act_update.clone()),
            ("columns", act_columns.clone()),
            ("equalizer", act_equalizer.clone()),
        ];
        let rich_view_set = rich_view.clone();
        let act_settings: Rc<dyn Fn()> = Rc::new(move || {
            #[cfg(target_os = "windows")]
            let prior_accel = blindrss_core::config::Config::load(&config_path())
                .map(|c| {
                    c.get_str("global_show_hide_hotkey", "Ctrl+Alt+B")
                        .to_string()
                })
                .unwrap_or_else(|_| "Ctrl+Alt+B".to_string());
            let prior_alt = blindrss_core::config::Config::load(&config_path())
                .map(|c| c.get_bool("show_image_alt", false))
                .unwrap_or(false);
            let prior_soundcard = blindrss_core::config::Config::load(&config_path())
                .map(|c| c.get_str("preferred_soundcard", "").to_string())
                .unwrap_or_default();
            let prior_range_debug = blindrss_core::config::Config::load(&config_path())
                .map(|c| c.get_bool("range_cache_debug", false))
                .unwrap_or(false);
            let prior_collapse = blindrss_core::config::Config::load(&config_path())
                .map(|c| c.get_bool("collapse_duplicate_titles", false))
                .unwrap_or(false);
            let intent = settings::show_settings(&frame_set, &config_path());
            apply_http_config();
            // Audit 8 G16: a global image-alt change
            // re-renders the current article immediately,
            // like the per-feed commands do.
            let now_alt = blindrss_core::config::Config::load(&config_path())
                .map(|c| c.get_bool("show_image_alt", false))
                .unwrap_or(false);
            if now_alt != prior_alt {
                rerender_current_article(&state_set, &frame_set, &reader, &rich_view_set);
            }
            // Audit 8 M21: a soundcard change reaches the live
            // player session immediately (Python's mainframe
            // calls apply_preferred_soundcard on the live
            // player window) — the loaded media keeps playing,
            // only its output device moves.
            let now_soundcard = blindrss_core::config::Config::load(&config_path())
                .map(|c| c.get_str("preferred_soundcard", "").to_string())
                .unwrap_or_default();
            if now_soundcard != prior_soundcard {
                crate::player::apply_preferred_soundcard(&now_soundcard);
            }
            // Audit 8 S17: a range_cache_debug change retunes
            // the live range-cache proxy immediately (Python's
            // mainframe does the same when the key changes in
            // settings data). New loads also retune on the
            // gate; this makes the toggle take effect without
            // waiting for one.
            let now_range_debug = blindrss_core::config::Config::load(&config_path())
                .map(|c| c.get_bool("range_cache_debug", false))
                .unwrap_or(false);
            if now_range_debug != prior_range_debug
                && let Ok(cfg_now) = blindrss_core::config::Config::load(&config_path())
            {
                blindrss_core::rangecache::retune_from_config(&cfg_now);
            }
            // A collapse_duplicate_titles change re-renders the
            // article list at once (Python applies it at display
            // time, so no tree rebuild is needed).
            let now_collapse = blindrss_core::config::Config::load(&config_path())
                .map(|c| c.get_bool("collapse_duplicate_titles", false))
                .unwrap_or(false);
            if now_collapse != prior_collapse {
                let mut st = state_set.borrow_mut();
                st.collapse_duplicate_titles = now_collapse;
                refill_articles(&mut st, &list_set);
            }
            let path = db_path();
            if state_set.borrow().store_path != path {
                let mut st = state_set.borrow_mut();
                st.cancel_refresh
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                st.cancel_refresh = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                st.refresh_stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                st.refreshing = false;
                st.last_refresh_end = None;
                st.store_path = path.clone();
                st.db = None;
                st.feeds.clear();
                st.articles.clear();
                st.view_total = -1;
                st.selected_feed = None;
                st.selected_article = None;
                st.pending_play = None;
                st.pending_queue = None;
                // Zero is never a live player generation: an
                // in-flight resolution for the old location can
                // no longer deliver into the new database.
                st.pending_play_gen = 0;
                st.pending_fulltext = None;
                st.auto_load = None;
                st.reader_generation = st.reader_generation.wrapping_add(1);
                st.reader_cache = blindrss_core::reader_cache::ReaderCache::default();
                st.rich_reader.clear();
                st.refresh_new.clear();
                st.refresh_new_total = 0;
                st.refresh_failed = false;
                st.expanded_cats.clear();
                st.collapsed_cats.clear();
                match Db::open_or_create(&path) {
                    Ok(db) => {
                        st.feeds = db.feeds().unwrap_or_default();
                        st.db = Some(db);
                        frame_set
                            .set_status_text(&t("Account changed; refresh to sync its feeds"), 0);
                    }
                    Err(e) => frame_set.set_status_text(
                        &t("Could not open account cache: {e}").replace("{e}", &e.to_string()),
                        0,
                    ),
                }
                reader.clear();
                rebuild_tree(&mut st, &tree_set);
                refill_articles(&mut st, &list_set);
            }
            // Global hotkey change (Windows): register the new
            // combo; a rejected one reverts in config too, or the
            // bad value would be all that is left next launch
            // (Python's from_settings semantics).
            #[cfg(target_os = "windows")]
            {
                let mut cfg =
                    blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                let new_accel = cfg
                    .get_str("global_show_hide_hotkey", "Ctrl+Alt+B")
                    .to_string();
                if new_accel != prior_accel {
                    let hwnd = frame_set.get_handle() as isize;
                    match hotkey::apply(hwnd, &new_accel) {
                        Ok(_) => {}
                        Err(e) => {
                            let prior = prior_accel.clone();
                            cfg.set_path("global_show_hide_hotkey", serde_json::json!(prior));
                            let _ = cfg.save(&config_path());
                            if matches!(e, hotkey::ApplyError::Taken) {
                                let msg = if prior.is_empty() {
                                    format!(
                                        "Another program is already using {new_accel}, so it cannot show or hide BlindRSS. The hotkey stays off."
                                    )
                                } else {
                                    format!(
                                        "Another program is already using {new_accel}, so it cannot show or hide BlindRSS. The hotkey stays {prior}."
                                    )
                                };
                                let md = MessageDialog::builder(&frame_set, &msg, "BlindRSS")
                                    .with_style(
                                        MessageDialogStyle::OK | MessageDialogStyle::IconWarning,
                                    )
                                    .build();
                                md.show_modal();
                            } else {
                                frame_set.set_status_text(
                                    &t("That hotkey combination is not usable; keeping the current one"),
                                    0,
                                );
                            }
                        }
                    }
                }
            }
            restore_focus(&state_set.borrow(), &tree_set, &list_set);
            if let Some(intent) = intent
                && let Some((_, action)) = dispatch.iter().find(|(name, _)| *name == intent)
            {
                action();
            }
        });

        // The live shortcut map for the frame char hook; the
        // shortcuts dialog refreshes it when it closes.
        let keymap: Rc<RefCell<std::collections::HashMap<String, String>>> =
            Rc::new(RefCell::new(build_keymap()));

        // Help viewer + shortcuts registry dialogs.
        let frame_help = frame;
        let state_help = state.clone();
        let tree_help = tree;
        let list_help = list;
        let language_help = language.clone();
        let act_help: Rc<dyn Fn()> = Rc::new(move || {
            help::show_help(&frame_help, &language_help);
            restore_focus(&state_help.borrow(), &tree_help, &list_help);
        });

        // Help > Report an Issue on GitHub.
        let frame_report = frame;
        let state_report = state.clone();
        let tree_report = tree;
        let list_report = list;
        let act_report_issue: Rc<dyn Fn()> = Rc::new(move || {
            help::report_issue(&frame_report);
            restore_focus(&state_report.borrow(), &tree_report, &list_report);
        });

        // Help > View Changelog: the full release history in
        // the changelog viewer (Brandon's request, 2026-11-10).
        let frame_changelog = frame;
        let state_changelog = state.clone();
        let tree_changelog = tree;
        let list_changelog = list;
        let act_changelog: Rc<dyn Fn()> = Rc::new(move || {
            help::show_changelog(&frame_changelog);
            restore_focus(&state_changelog.borrow(), &tree_changelog, &list_changelog);
        });

        let frame_keys = frame;
        let state_keys = state.clone();
        let tree_keys = tree;
        let list_keys = list;
        let keymap_keys = keymap.clone();
        let act_keys: Rc<dyn Fn()> = Rc::new(move || {
            keys::show_shortcuts(&frame_keys, &config_path());
            *keymap_keys.borrow_mut() = build_keymap();
            // Menu labels carry the bindings as text: re-render
            // them against the edited keymap (Python's
            // _refresh_shortcut_menu_labels on the same event).
            refresh_shortcut_menu_labels(&frame_keys, &mut state_keys.borrow_mut());
            restore_focus(&state_keys.borrow(), &tree_keys, &list_keys);
        });

        // Add Feed: prompt for a URL, fetch it on a worker thread to
        // learn its title, then subscribe + store its current articles.
        let state_add = state.clone();
        let frame_add = frame;
        let tree_add = tree;
        let list_add = list;
        let tx_add = tx.clone();
        let act_add: Rc<dyn Fn()> = Rc::new(move || {
            // Python's AddFeedDialog (Audit 8 G18): URL +
            // category in one dialog, with the live
            // compatibility hint. "" is the Uncategorized
            // identity, first in the list.
            let categories: Vec<String> = {
                let st = state_add.borrow();
                let mut v = vec![String::new()];
                if let Some(db) = st.db.as_ref()
                    && let Ok(cats) = db.categories()
                {
                    v.extend(cats.into_iter().map(|c| c.title));
                }
                v
            };
            let Some((url, category)) = dialogs::show_add_feed(&frame_add, &categories, "") else {
                restore_focus(&state_add.borrow(), &tree_add, &list_add);
                return;
            };
            restore_focus(&state_add.borrow(), &tree_add, &list_add);
            let url = url.trim().to_string();
            if url.is_empty() {
                return;
            }
            {
                let st = state_add.borrow();
                if category.trim().is_empty() && st.feeds.iter().any(|f| f.url == url) {
                    frame_add.set_status_text(&t("That feed is already subscribed"), 0);
                    return;
                }
            }
            frame_add.set_status_text(&t("Adding {url}...").replace("{url}", &url.to_string()), 0);
            // The one provider-aware subscribe action
            // (Audit 8 G09).
            spawn_subscribe(&tx_add, &url, Some(category));
        });

        // Remove Feed: removes the feed selected in the tree, after a
        // confirmation (it also deletes that feed's stored articles).
        let state_rm = state.clone();
        let frame_rm = frame;
        let tx_rm = tx.clone();
        let act_remove: Rc<dyn Fn()> = Rc::new(move || {
            let feed = {
                let st = state_rm.borrow();
                st.selected_feed
                    .as_ref()
                    .and_then(|id| st.feeds.iter().find(|f| &f.id == id).cloned())
            };
            // A category, a smart folder or nothing focused: say
            // so instead of doing nothing (the borrow above is
            // released; the message box pumps the drain timer).
            let Some(feed) = feed else {
                tell_no_feed_selected(&frame_rm);
                return;
            };
            let dlg = MessageDialog::builder(
                &frame_rm,
                &format!("Remove {} and its stored articles?", feed.title),
                "Remove Feed",
            )
            .with_style(MessageDialogStyle::YesNo)
            .build();
            let rc = dlg.show_modal();
            restore_focus(&state_rm.borrow(), &tree, &list);
            if rc != ID_YES {
                return;
            }
            {
                let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                if blindrss_core::provider::active_name(&cfg) != "local" {
                    let tx = tx_rm.clone();
                    let feed2 = feed.clone();
                    std::thread::spawn(move || {
                        let cfg =
                            blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                        let provider = blindrss_core::provider::get_provider(&cfg, db_path());
                        let _ = tx.send(RefreshMsg::ProviderAction(
                            provider
                                .remove_feed(&feed2)
                                .map(|_| format!("Removed {}", feed2.title)),
                        ));
                    });
                    return;
                }
            }
            let mut st = state_rm.borrow_mut();
            if let Some(db) = st.db.as_ref() {
                let _ = db.remove_feed(&feed.id);
            }
            st.feeds.retain(|f| f.id != feed.id);
            st.selected_feed = None;
            rebuild_tree(&mut st, &tree);
            refill_articles(&mut st, &list);
            frame_rm.set_status_text(
                &t("Removed {title}").replace("{title}", &feed.title.to_string()),
                0,
            );
        });

        // OPML import/export. Import routes through the
        // ACTIVE provider on a worker (Audit 8 Task 27,
        // F03): under a hosted provider the subscriptions
        // land on the server, not just in the local cache;
        // the result lands as a ProviderAction, whose drain
        // reloads the tree and list.
        let state_imp = state.clone();
        let frame_imp = frame;
        let tx_imp = tx.clone();
        let act_import: Rc<dyn Fn()> = Rc::new(move || {
            let dlg = FileDialog::builder(&frame_imp)
                .with_message("Import OPML")
                .with_wildcard("OPML files (*.opml;*.xml)|*.opml;*.xml")
                .with_style(FileDialogStyle::Open)
                .build();
            let rc = dlg.show_modal();
            restore_focus(&state_imp.borrow(), &tree, &list);
            if rc != ID_OK {
                return;
            }
            let Some(path) = dlg.get_path() else { return };
            frame_imp.set_status_text(&t("Importing OPML..."), 0);
            let tx = tx_imp.clone();
            std::thread::spawn(move || {
                let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                let provider = blindrss_core::provider::get_provider(&cfg, db_path());
                let _ = tx.send(RefreshMsg::ProviderAction(
                    provider.import_opml(std::path::Path::new(&path), None),
                ));
            });
        });

        let state_exp = state.clone();
        let frame_exp = frame;
        let act_export: Rc<dyn Fn()> = Rc::new(move || {
            let dlg = FileDialog::builder(&frame_exp)
                .with_message("Export OPML")
                .with_wildcard("OPML files (*.opml)|*.opml")
                .with_style(FileDialogStyle::Save)
                .build();
            let rc = dlg.show_modal();
            restore_focus(&state_exp.borrow(), &tree, &list);
            if rc != ID_OK {
                return;
            }
            let Some(path) = dlg.get_path() else { return };
            let st = state_exp.borrow();
            let Some(db) = st.db.as_ref() else { return };
            match blindrss_core::opml::export_opml(db) {
                Ok(xml) => match std::fs::write(&path, xml) {
                    Ok(()) => frame_exp.set_status_text(
                        &t("Exported to {path}").replace("{path}", &path.to_string()),
                        0,
                    ),
                    Err(e) => frame_exp.set_status_text(
                        &t("Could not write file: {e}").replace("{e}", &e.to_string()),
                        0,
                    ),
                },
                Err(e) => frame_exp
                    .set_status_text(&t("Export failed: {e}").replace("{e}", &e.to_string()), 0),
            }
        });

        // Menu bar (PARITY Audit 2, 5C/5F.1): every item invokes the
        // same Rc action as its button, so menus and buttons can
        // never drift apart. Mnemonics only for now; accelerators
        // arrive with the live shortcut dispatch.
        let copy_action = |kind: &'static str| -> Rc<dyn Fn()> {
            let state = state.clone();
            Rc::new(move || {
                let st = state.borrow();
                let indices = selected_article_indices(&list, &st);
                let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                let parts: Vec<String> = indices
                    .iter()
                    .filter_map(|&i| {
                        // Copy Text needs bodies; list rows are
                        // light, so resolve this row's body first.
                        let mut owned = st.articles[i].clone();
                        if kind == "text" {
                            ensure_content(st.db.as_ref(), &mut owned);
                        }
                        let article = &owned;
                        let text = match kind {
                            "url" => article_copy_url(article).to_string(),
                            "media" if has_direct_media_link(article) => {
                                article.media_url.clone().unwrap_or_default()
                            }
                            "media" => String::new(),
                            _ if st.selected_article == Some(i)
                                && !reader.get_value().trim().is_empty() =>
                            {
                                reader.get_value()
                            }
                            _ => {
                                let body = article
                                    .content
                                    .as_deref()
                                    .filter(|v| !v.trim().is_empty())
                                    .or(article.description.as_deref())
                                    .unwrap_or("");
                                let body = hosted_body_for_display(
                                    &article.feed_id,
                                    &article.url,
                                    body,
                                    show_image_alt_for(&cfg, st.db.as_ref(), &article.feed_id),
                                );
                                format!(
                                    "{}\nDate: {}\nAuthor: {}\nLink: {}\n\n{}",
                                    article.title,
                                    article.date.as_deref().unwrap_or(""),
                                    article.author.as_deref().unwrap_or(""),
                                    article.url,
                                    body
                                )
                            }
                        };
                        (!text.trim().is_empty()).then_some(text)
                    })
                    .collect();
                let text = parts.join(if kind == "text" { "\n\n---\n\n" } else { "\n" });
                if text.is_empty() {
                    frame.set_status_text(&t("No selected article content to copy"), 0);
                } else {
                    let ok = copy_to_clipboard(&text);
                    frame.set_status_text(&if ok { t("Copied") } else { t("Copy failed") }, 0);
                }
            })
        };
        let act_copy_url = copy_action("url");
        let act_copy_media = copy_action("media");
        let act_copy_text = copy_action("text");
        let act_open_browser: Rc<dyn Fn()> = {
            let state = state.clone();
            Rc::new(move || {
                let st = state.borrow();
                if let Some(article) = st.selected_article.and_then(|i| st.articles.get(i)) {
                    open_article_link(&frame, &article.url);
                }
            })
        };
        let act_edit_selected: Rc<dyn Fn()> = {
            let state = state.clone();
            let feed = act_edit_feed.clone();
            let category = act_edit_category.clone();
            let smart = act_edit_sf.clone();
            Rc::new(move || {
                let selected = state.borrow().selected_feed.clone().unwrap_or_default();
                if selected.starts_with("cat:") {
                    category();
                } else if selected.starts_with("smart:") {
                    smart();
                } else {
                    feed();
                }
            })
        };
        let state_cf = state.clone();
        let frame_cf = frame;
        let act_copy_feed_url: Rc<dyn Fn()> = Rc::new(move || {
            let st = state_cf.borrow();
            let Some(feed) = st
                .selected_feed
                .as_ref()
                .and_then(|id| st.feeds.iter().find(|f| &f.id == id))
            else {
                frame_cf.set_status_text(&t("No feed selected"), 0);
                return;
            };
            let ok = copy_to_clipboard(&feed.url);
            frame_cf.set_status_text(
                &if ok {
                    t("Feed URL copied")
                } else {
                    t("Copy failed")
                },
                0,
            );
        });

        // Stop Refresh: cooperative cancel the worker checks
        // between feeds (Python's cancel_refresh).
        let act_stop_refresh: Rc<dyn Fn()> = {
            let state_sr = state.clone();
            let frame_sr = frame;
            Rc::new(move || {
                let mut st = state_sr.borrow_mut();
                let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                let seconds = cfg
                    .get_i64("refresh_stop_pause_seconds", 300)
                    .clamp(0, 86_400);
                st.refresh_paused_until = Some(
                    std::time::Instant::now() + std::time::Duration::from_secs(seconds as u64),
                );
                if st.refreshing {
                    st.cancel_refresh
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    frame_sr.set_status_text(&t("Stopping refresh..."), 0);
                } else {
                    frame_sr.set_status_text(&t("Automatic refresh paused"), 0);
                }
            })
        };

        // Refresh Category: every feed under the selected
        // category node, through the same worker as Refresh All.
        let act_refresh_category: Rc<dyn Fn()> = {
            let state_rc = state.clone();
            let frame_rc = frame;
            let tx_rc = tx.clone();
            Rc::new(move || {
                let work = {
                    let mut st = state_rc.borrow_mut();
                    if st.refreshing {
                        return;
                    }
                    let Some(path) = selected_category(&st) else {
                        tell_no_category_selected(&frame_rc);
                        return;
                    };
                    let feeds = feeds_in_category(&st.feeds, &path);
                    if feeds.is_empty() {
                        frame_rc.set_status_text(&t("No feeds in that category"), 0);
                        return;
                    }
                    st.refresh_paused_until = None;
                    st.refreshing = true;
                    st.refresh_total = feeds.len();
                    st.refresh_seen.clear();
                    st.cancel_refresh
                        .store(false, std::sync::atomic::Ordering::Relaxed);
                    st.refresh_stopped
                        .store(false, std::sync::atomic::Ordering::Relaxed);
                    (
                        feeds,
                        st.cancel_refresh.clone(),
                        st.refresh_stopped.clone(),
                        path,
                    )
                };
                let (feeds, cancel, stopped, path) = work;
                frame_rc.set_status_text(
                    &t("Refreshing category: {path}...").replace("{path}", &path.to_string()),
                    0,
                );
                announce("start_update", &t("Refresh Feeds"));
                spawn_refresh(feeds, tx_rc.clone(), cancel, stopped, true);
            })
        };

        // New Category / Delete Category (tree hierarchy ops).
        let act_add_category: Rc<dyn Fn()> = {
            let state_ac = state.clone();
            let frame_ac = frame;
            let tx_ac = tx.clone();
            Rc::new(move || {
                // Uncategorized is not a parent: a category created
                // "under" it lands at the root, as in Python.
                let parent = selected_category(&state_ac.borrow())
                    .filter(|p| !is_uncategorized_cat(Some(p)));
                let name = prompt_focus(
                    &frame_ac,
                    "Category name:",
                    "New Category",
                    "",
                    &state_ac,
                    &tree,
                    &list,
                );
                let Some(name) = name.filter(|n| !n.trim().is_empty()) else {
                    return;
                };
                let full = match &parent {
                    Some(p) => blindrss_core::make_category_path(Some(p), name.trim()),
                    None => blindrss_core::sanitize_category_leaf(name.trim()),
                };
                let st = state_ac.borrow();
                match st.db.as_ref().map(|db| db.ensure_category_path(&full)) {
                    Some(Ok(_)) => {
                        drop(st);
                        mirror_hosted_category_create(&tx_ac, full.clone());
                        let mut st = state_ac.borrow_mut();
                        st.selected_feed = Some(format!("cat:{full}"));
                        rebuild_tree(&mut st, &tree);
                        refill_articles(&mut st, &list);
                        frame_ac.set_status_text(
                            &t("Category {full} created").replace("{full}", &full.to_string()),
                            0,
                        );
                    }
                    Some(Err(e)) => frame_ac
                        .set_status_text(&t("New category: {e}").replace("{e}", &e.to_string()), 0),
                    None => frame_ac.set_status_text(&t("No database"), 0),
                }
            })
        };
        let act_delete_category: Rc<dyn Fn()> = {
            let state_dc = state.clone();
            let frame_dc = frame;
            let tx_dc = tx.clone();
            Rc::new(move || {
                let Some(path) = selected_category(&state_dc.borrow()) else {
                    tell_no_category_selected(&frame_dc);
                    return;
                };
                if is_protected_uncategorized(Some(&path)) {
                    tell_user(&frame_dc, &t("The Uncategorized folder cannot be removed."));
                    return;
                }
                let dlg = MessageDialog::builder(
                    &frame_dc,
                    &format!(
                        "Delete category {path}? Its feeds move to Uncategorized and its subcategories move up to the parent category."
                    ),
                    "Delete Category",
                )
                .with_style(MessageDialogStyle::YesNo)
                .build();
                let rc = dlg.show_modal();
                restore_focus(&state_dc.borrow(), &tree, &list);
                if rc != ID_YES {
                    return;
                }
                // Snapshot titles first: the global delete
                // target remap needs the old subtree, and whether
                // each descendant landed on its shortened path or
                // (collision fallback) on Uncategorized.
                let titles_before: Vec<String> = state_dc
                    .borrow()
                    .db
                    .as_ref()
                    .and_then(|db| db.categories().ok())
                    .map(|cats| cats.into_iter().map(|c| c.title).collect())
                    .unwrap_or_default();
                let mut st = state_dc.borrow_mut();
                let deleted = st.db.as_ref().map(|db| db.delete_category_path(&path));
                if matches!(deleted, Some(Ok(true))) {
                    let titles_after: Vec<String> = st
                        .db
                        .as_ref()
                        .and_then(|db| db.categories().ok())
                        .map(|cats| cats.into_iter().map(|c| c.title).collect())
                        .unwrap_or_default();
                    let prefix = format!("{path}{}", blindrss_core::CATEGORY_PATH_SEP);
                    let parent_prefix = blindrss_core::category_parent_path(&path)
                        .map(|p| format!("{p}{}", blindrss_core::CATEGORY_PATH_SEP))
                        .unwrap_or_default();
                    let mut mapping = vec![(path.clone(), "Uncategorized".to_string())];
                    for t in titles_before.iter().filter(|t| t.starts_with(&prefix)) {
                        let shortened = format!("{parent_prefix}{}", &t[prefix.len()..]);
                        mapping.push((
                            t.clone(),
                            if titles_after.contains(&shortened) {
                                shortened
                            } else {
                                "Uncategorized".to_string()
                            },
                        ));
                    }
                    drop(st);
                    remap_global_delete_behavior(&mapping);
                    mirror_hosted_category(&tx_dc, None, Some(path.clone()));
                    st = state_dc.borrow_mut();
                }
                match deleted {
                    Some(Ok(true)) => {
                        st.selected_feed = None;
                        st.feeds = st
                            .db
                            .as_ref()
                            .and_then(|db| db.feeds().ok())
                            .unwrap_or_default();
                        rebuild_tree(&mut st, &tree);
                        refill_articles(&mut st, &list);
                        frame_dc.set_status_text(
                            &t("Category {path} deleted").replace("{path}", &path.to_string()),
                            0,
                        );
                    }
                    Some(Ok(false)) => frame_dc.set_status_text(
                        &t("Category not deleted (missing, or a name collision blocks it)"),
                        0,
                    ),
                    Some(Err(e)) => frame_dc.set_status_text(
                        &t("Delete category: {e}").replace("{e}", &e.to_string()),
                        0,
                    ),
                    None => frame_dc.set_status_text(&t("No database"), 0),
                }
            })
        };

        // Notifications for This Feed: toggle the selected feed
        // in the notification exclusion list (the gate itself is
        // in refresh_side_effects).
        let act_feed_notif: Rc<dyn Fn()> = {
            let state_nt = state.clone();
            let frame_nt = frame;
            Rc::new(move || {
                // Only a real feed: selected_feed also holds
                // `cat:`/`smart:` tree ids.
                let selected = {
                    let st = state_nt.borrow();
                    st.selected_feed
                        .clone()
                        .filter(|id| st.feeds.iter().any(|f| &f.id == id))
                };
                let Some(feed_id) = selected else {
                    tell_no_feed_selected(&frame_nt);
                    return;
                };
                let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                let excluded = notification_excluded_ids(&cfg).contains(&feed_id);
                set_notification_excluded(&feed_id, !excluded);
                frame_nt.set_status_text(
                    &if excluded {
                        t("Notifications on for this feed")
                    } else {
                        t("Notifications off for this feed")
                    },
                    0,
                );
            })
        };

        // Image Alt Text submenu actions: per-feed override
        // (None = use the global setting, Some = always/never).
        let make_imgalt = |mode: Option<bool>| -> Rc<dyn Fn()> {
            let state_ia = state.clone();
            let frame_ia = frame;
            let rich_view_ia = rich_view.clone();
            Rc::new(move || {
                let (feed_id, done) = {
                    let st = state_ia.borrow();
                    let feed_id = st
                        .selected_feed
                        .clone()
                        .filter(|id| st.feeds.iter().any(|f| &f.id == id));
                    let done = match (&feed_id, &st.db) {
                        (Some(id), Some(db)) => db.set_feed_show_images(id, mode).is_ok(),
                        _ => false,
                    };
                    (feed_id, done)
                };
                if feed_id.is_none() {
                    tell_no_feed_selected(&frame_ia);
                } else if done {
                    frame_ia.set_status_text(
                        &match mode {
                            None => t("Image alt text: using the global setting for this feed"),
                            Some(true) => t("Image alt text: always for this feed"),
                            Some(false) => t("Image alt text: never for this feed"),
                        },
                        0,
                    );
                    // Audit 8 G16: the change re-renders the
                    // current article at once (Python
                    // `_update_content_view`) when it belongs
                    // to this feed — no reselection needed.
                    let selected_feed = {
                        let st = state_ia.borrow();
                        st.selected_article
                            .and_then(|i| st.articles.get(i))
                            .map(|a| a.feed_id.clone())
                    };
                    if selected_feed.as_deref() == feed_id.as_deref() {
                        rerender_current_article(&state_ia, &frame_ia, &reader, &rich_view_ia);
                    }
                }
            })
        };
        let act_imgalt_default = make_imgalt(None);
        let act_imgalt_always = make_imgalt(Some(true));
        let act_imgalt_never = make_imgalt(Some(false));

        // Delete Category and Its Feeds (Python
        // on_delete_category_with_feeds): the category, its
        // subcategories, and every feed in them are removed.
        let act_delete_category_feeds: Rc<dyn Fn()> = {
            let state_df = state.clone();
            let frame_df = frame;
            let tx_df = tx.clone();
            Rc::new(move || {
                let Some(path) = selected_category(&state_df.borrow()) else {
                    tell_no_category_selected(&frame_df);
                    return;
                };
                if is_protected_uncategorized(Some(&path)) {
                    tell_user(&frame_df, &t("The Uncategorized folder cannot be removed."));
                    return;
                }
                let (feeds, subcats) = {
                    let st = state_df.borrow();
                    let feeds = st
                        .db
                        .as_ref()
                        .and_then(|db| db.feeds_in_category_tree(&path).ok())
                        .unwrap_or_default();
                    let prefix = format!("{path}{}", blindrss_core::CATEGORY_PATH_SEP);
                    let subcats = st
                        .db
                        .as_ref()
                        .and_then(|db| db.categories().ok())
                        .map(|cats| {
                            cats.iter()
                                .filter(|c| c.title.starts_with(&prefix))
                                .map(|c| c.title.clone())
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    (feeds, subcats)
                };
                let n = feeds.len();
                let sub_note = if subcats.is_empty() {
                    ""
                } else {
                    " (including subcategories)"
                };
                let dlg = MessageDialog::builder(
                    &frame_df,
                    &format!(
                        "Delete category '{path}'{sub_note} and its {n} feed(s)?\n\nThis will remove the feeds and their articles."
                    ),
                    "Delete Category and Its Feeds",
                )
                .with_style(MessageDialogStyle::YesNo)
                .build();
                let rc = dlg.show_modal();
                restore_focus(&state_df.borrow(), &tree, &list);
                if rc != ID_YES {
                    return;
                }
                let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                if blindrss_core::provider::active_name(&cfg) != "local" {
                    // Remote provider: remove the feeds on a
                    // worker (each removal also drops the local
                    // mirror row), then the completion reload
                    // refreshes the tree.
                    let tx2 = tx_df.clone();
                    let feeds2 = feeds.clone();
                    let path2 = path.clone();
                    std::thread::spawn(move || {
                        let cfg =
                            blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                        let provider = blindrss_core::provider::get_provider(&cfg, db_path());
                        let mut failed = 0usize;
                        for f in &feeds2 {
                            if provider.remove_feed(f).is_err() {
                                failed += 1;
                            }
                        }
                        let _ = tx2.send(RefreshMsg::ProviderAction(if failed == 0 {
                            Ok(format!(
                                "Deleted category {path2} and its {} feed(s)",
                                feeds2.len()
                            ))
                        } else {
                            Err(format!("{failed} feed(s) could not be removed"))
                        }));
                    });
                }
                // Local rows: feeds (local provider only — the
                // remote worker handles its own), then the
                // category tree, mirrored to Miniflux deepest
                // first like Python.
                let mut st = state_df.borrow_mut();
                if let Some(db) = st.db.as_ref() {
                    if blindrss_core::provider::active_name(&cfg) == "local" {
                        for f in &feeds {
                            let _ = db.remove_feed(&f.id);
                        }
                    }
                    let mut deepest_first = subcats.clone();
                    deepest_first.sort_by_key(|t| std::cmp::Reverse(t.len()));
                    for sub in &deepest_first {
                        mirror_hosted_category(&tx_df, None, Some(sub.clone()));
                    }
                    let _ = db.delete_category_tree(&path);
                    mirror_hosted_category(&tx_df, None, Some(path.clone()));
                    st.feeds = db.feeds().unwrap_or_default();
                }
                st.selected_feed = None;
                rebuild_tree(&mut st, &tree);
                refill_articles(&mut st, &list);
                frame_df.set_status_text(
                    &t("Category {path} and its {n} feed(s) deleted")
                        .replace("{path}", &path.to_string())
                        .replace("{n}", &n.to_string()),
                    0,
                );
            })
        };

        // Show Search Field (Python _set_search_visible /
        // view.toggle_search): View-menu checkable; persists
        // show_search_field and shows/hides the box live.
        let act_toggle_search: Rc<dyn Fn()> = {
            let frame_ts = frame;
            Rc::new(move || {
                let mut cfg =
                    blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                let show = !cfg.get_bool("show_search_field", true);
                cfg.set_path("show_search_field", serde_json::json!(show));
                let _ = cfg.save(&config_path());
                if !show && (search_box.has_focus() || search_btn.has_focus()) {
                    tree.set_focus();
                }
                search_panel.show(show);
                frame_ts.layout();
                if let Some(bar) = frame_ts.get_menu_bar() {
                    bar.check_item(M_TOGGLE_SEARCH, show);
                }
            })
        };

        let act_rich_view: Rc<dyn Fn()> = {
            let state = state.clone();
            let rich_view = rich_view.clone();
            let fulltext = act_fulltext.clone();
            Rc::new(move || {
                let mut cfg =
                    blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                let show = !cfg.get_bool("full_text_rich_view", false);
                if show && rich_view.is_none() {
                    frame.set_status_text(&t("HTML reader is unavailable on this system"), 0);
                    return;
                }
                cfg.set_path("full_text_rich_view", serde_json::json!(show));
                if let Err(e) = cfg.save(&config_path()) {
                    frame.set_status_text(
                        &t("Could not save reader mode: {e}").replace("{e}", &e.to_string()),
                        0,
                    );
                    return;
                }
                // Focus follows the reading pane across the swap:
                // hiding the focused pane left NVDA on an
                // invisible control (Brandon's report, 2026-11-15).
                let reader_had_focus = reader.has_focus();
                let pane_had_focus =
                    !show && !list.has_focus() && !tree.has_focus() && !search_box.has_focus();
                reader.show(!show);
                if pane_had_focus {
                    reader.set_focus();
                }
                if let Some(view) = rich_view.as_ref() {
                    view.show(show);
                    if show && reader_had_focus {
                        view.set_focus();
                    }
                    let mut st = state.borrow_mut();
                    if show
                        && let Some(mut article) = st
                            .selected_article
                            .and_then(|i| st.articles.get(i).cloned())
                    {
                        ensure_content(st.db.as_ref(), &mut article);
                        let cached = request_rich_article(&mut st, &frame, view, &article);
                        let body = article
                            .content
                            .as_deref()
                            .or(article.description.as_deref())
                            .unwrap_or("");
                        if !cached
                            && let Some(html) = blindrss_core::article_html::rich_article_from_feed(
                                &article.url,
                                body,
                                &article.title,
                                article.author.as_deref().unwrap_or(""),
                                article.date.as_deref().unwrap_or(""),
                                "",
                                "",
                                &ui_language(),
                            )
                        {
                            view.render(&html, &article.url);
                        }
                    } else if !show {
                        st.rich_reader.cancel_selection();
                    }
                }
                right.layout();
                if let Some(bar) = frame.get_menu_bar() {
                    bar.check_item(M_RICH_VIEW, show);
                }
                if !show {
                    fulltext();
                }
            })
        };

        // View Description (Python on_view_feed_description):
        // the selected article's feed-provided description in
        // its own window.
        let act_view_desc: Rc<dyn Fn()> = {
            let state_vd = state.clone();
            let frame_vd = frame;
            Rc::new(move || {
                let st = state_vd.borrow();
                let Some(mut a) = st
                    .selected_article
                    .and_then(|i| st.articles.get(i))
                    .cloned()
                else {
                    frame_vd.set_status_text(&t("No article selected"), 0);
                    return;
                };
                // The description view falls back to the body;
                // list rows are light, so resolve it.
                ensure_content(st.db.as_ref(), &mut a);
                let raw = a
                    .description
                    .clone()
                    .filter(|c| !c.trim().is_empty())
                    .or_else(|| a.content.clone())
                    .unwrap_or_default();
                let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                let keep_alt = show_image_alt_for(&cfg, st.db.as_ref(), &a.feed_id);
                let text = if raw.trim().is_empty() {
                    "No feed description is available for this item.".to_string()
                } else {
                    hosted_body_for_display(&a.feed_id, &a.url, &raw, keep_alt)
                };
                dialogs::show_article_window(
                    "Feed Description",
                    &format!("{}\n\n{}", a.title, text),
                );
            })
        };

        // Import OPML Here / Export Category OPML. "Here"
        // imports through the active provider too, with the
        // selected tree category as the target (Audit 8
        // Task 27, F03).
        let act_import_here: Rc<dyn Fn()> = {
            let state_ih = state.clone();
            let frame_ih = frame;
            let tx_ih = tx.clone();
            Rc::new(move || {
                let Some(path) = selected_category(&state_ih.borrow()) else {
                    tell_no_category_selected(&frame_ih);
                    return;
                };
                let dlg = FileDialog::builder(&frame_ih)
                    .with_message("Import OPML into category")
                    .with_wildcard("OPML files (*.opml;*.xml)|*.opml;*.xml")
                    .with_style(FileDialogStyle::Open)
                    .build();
                let rc = dlg.show_modal();
                restore_focus(&state_ih.borrow(), &tree, &list);
                if rc != ID_OK {
                    return;
                }
                let Some(file) = dlg.get_path() else { return };
                frame_ih.set_status_text(&t("Importing OPML..."), 0);
                let tx = tx_ih.clone();
                std::thread::spawn(move || {
                    let cfg =
                        blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                    let provider = blindrss_core::provider::get_provider(&cfg, db_path());
                    let _ = tx.send(RefreshMsg::ProviderAction(
                        provider.import_opml(std::path::Path::new(&file), Some(&path)),
                    ));
                });
            })
        };
        let act_export_category: Rc<dyn Fn()> = {
            let state_ec = state.clone();
            let frame_ec = frame;
            Rc::new(move || {
                let work = {
                    let st = state_ec.borrow();
                    let Some(path) = selected_category(&st) else {
                        tell_no_category_selected(&frame_ec);
                        return;
                    };
                    (feeds_in_category(&st.feeds, &path), path)
                };
                let (feeds, path) = work;
                if feeds.is_empty() {
                    frame_ec.set_status_text(&t("No feeds in that category"), 0);
                    return;
                }
                let xml = match blindrss_core::opml::export_opml_feeds(&feeds) {
                    Ok(x) => x,
                    Err(e) => {
                        frame_ec.set_status_text(
                            &t("Export failed: {e}").replace("{e}", &e.to_string()),
                            0,
                        );
                        return;
                    }
                };
                let dlg = FileDialog::builder(&frame_ec)
                    .with_message("Export category OPML")
                    .with_wildcard("OPML files (*.opml)|*.opml")
                    .with_style(FileDialogStyle::Save)
                    .build();
                let rc = dlg.show_modal();
                restore_focus(&state_ec.borrow(), &tree, &list);
                if rc != ID_OK {
                    return;
                }
                let Some(file) = dlg.get_path() else { return };
                match std::fs::write(&file, xml) {
                    Ok(()) => frame_ec.set_status_text(
                        &t("Exported {path} to {file}")
                            .replace("{path}", &path.to_string())
                            .replace("{file}", &file.to_string()),
                        0,
                    ),
                    Err(e) => frame_ec.set_status_text(
                        &t("Export failed: {e}").replace("{e}", &e.to_string()),
                        0,
                    ),
                }
            })
        };

        // Feed Errors dialog (Audit 8 G10): the functional
        // dialog lives in dialogs.rs — details, copy, retry
        // wired to a real refresh, properties, removal. It
        // opens on the empty state too, like Python's.
        let act_feed_errors: Rc<dyn Fn()> = {
            let state_fe = state.clone();
            let frame_fe = frame;
            Rc::new(move || {
                if dialogs::show_feed_errors(&frame_fe) {
                    let mut st = state_fe.borrow_mut();
                    st.feeds = st
                        .db
                        .as_ref()
                        .and_then(|db| db.feeds().ok())
                        .unwrap_or_default();
                    rebuild_tree(&mut st, &tree);
                    refill_articles(&mut st, &list);
                }
                restore_focus(&state_fe.borrow(), &tree, &list);
            })
        };

        // View filters (Python's Ctrl+1..6 groups), sort, and
        // find-in-article: one implementation for the View menu
        // and the keyboard dispatch below.
        let filter_action = {
            let state_f = state.clone();
            let frame_f = frame;
            move |group: u8, mode: u8, label: &'static str| -> Rc<dyn Fn()> {
                let state_c = state_f.clone();
                Rc::new(move || {
                    {
                        let mut st = state_c.borrow_mut();
                        if group == 0 {
                            st.read_filter = mode;
                        } else {
                            st.media_filter = mode;
                        }
                        refill_articles(&mut st, &list);
                    }
                    frame_f.set_status_text(label, 0);
                    // Python announces the menu label on filter
                    // changes (issue #67).
                    announce("filter_change", label);
                })
            }
        };
        let act_filter_all = filter_action(0, 0, "All Articles");
        let act_filter_unread = filter_action(0, 1, "Unread Only");
        let act_filter_read = filter_action(0, 2, "Read Only");
        let act_media_all = filter_action(1, 0, "Media and Non-media");
        let act_media_with = filter_action(1, 1, "With Media Only");
        let act_media_without = filter_action(1, 2, "Without Media Only");

        fn persist_sort(st: &State) {
            let path = config_path();
            let mut cfg = blindrss_core::config::Config::load(&path).unwrap_or_default();
            cfg.set_path("article_sort_by", serde_json::json!(st.sort_by));
            cfg.set_path(
                "article_sort_ascending",
                serde_json::json!(st.sort_ascending),
            );
            let _ = cfg.save(&path);
        }
        let sort_action = {
            let state_s = state.clone();
            let frame_s = frame;
            move |key: &'static str, label: &'static str| -> Rc<dyn Fn()> {
                let state_c = state_s.clone();
                Rc::new(move || {
                    {
                        let mut st = state_c.borrow_mut();
                        st.sort_by = key.to_string();
                        persist_sort(&st);
                        refill_articles(&mut st, &list);
                    }
                    frame_s.set_status_text(label, 0);
                })
            }
        };
        let act_sort_date = sort_action("date", "Sort by Date");
        let act_sort_name = sort_action("name", "Sort by Name");
        let act_sort_author = sort_action("author", "Sort by Author");
        let act_sort_desc = sort_action("description", "Sort by Description");
        let act_sort_status = sort_action("status", "Sort by Status");
        let act_sort_feed = sort_action("feed", "Sort by Feed");
        let act_sort_dir: Rc<dyn Fn()> = {
            let state_sd = state.clone();
            let frame_sd = frame;
            Rc::new(move || {
                let ascending = {
                    let mut st = state_sd.borrow_mut();
                    st.sort_ascending = !st.sort_ascending;
                    persist_sort(&st);
                    refill_articles(&mut st, &list);
                    st.sort_ascending
                };
                frame_sd.set_status_text(
                    &if ascending {
                        t("Sort ascending")
                    } else {
                        t("Sort descending")
                    },
                    0,
                );
            })
        };

        // Reader Find (Audit 8 G14; Python mainframe.py's
        // find state machine over core's _find_in_text port):
        // the initial Find starts at the insertion point,
        // forward, WRAPPING; Find Next starts at the END of
        // the current selection, forward, no wrap; Find
        // Previous starts at the START of the selection,
        // backward, no wrap. Terminal misses announce Python's
        // exact sentences (also mirrored to the status bar).
        // Searches, places the match and records it as
        // the reading place; returns true on a land. Focus
        // stays with the CALLER: set_focus fires the merged
        // set-focus binding synchronously, and that binding
        // borrows state — focusing here would nest inside
        // the caller's place borrow and panic. The caller
        // focuses after its borrow ends; the binding then
        // marks read and re-applies the just-recorded match.
        #[allow(clippy::too_many_arguments)]
        fn run_find(
            place: &mut ReaderPlace,
            reader: &TextCtrl,
            frame: &Frame,
            query: &str,
            start: usize,
            forward: bool,
            wrap: bool,
            fail_message: &str,
        ) -> bool {
            let text = reader.get_value();
            match blindrss_core::textfind::find_in_text(&text, query, start, forward, wrap) {
                Some((a, b)) => {
                    let (a, b) = (a as i64, b as i64);
                    reader.set_selection(a, b);
                    reader.set_insertion_point(b);
                    // The landed match IS the reading place
                    // now: the focus restore must re-apply the
                    // match, never a stale caret — and the
                    // bumped sequence drops any restore that
                    // predates the match.
                    let seq = place.seq.wrapping_add(1);
                    *place = ReaderPlace {
                        text,
                        pos: b,
                        from: a,
                        to: b,
                        seq,
                    };
                    let line = reader
                        .position_to_xy(b)
                        .map(|(_, y)| reader.get_line_text(y))
                        .unwrap_or_default();
                    let line = line.trim();
                    frame.set_status_text(&t("Found: {line}").replace("{line}", line), 0);
                    announce("general", &t("Found: {line}").replace("{line}", line));
                    true
                }
                None => {
                    frame.set_status_text(fail_message, 0);
                    announce("general", fail_message);
                    false
                }
            }
        }
        let act_find: Rc<dyn Fn()> = {
            let state_fd = state.clone();
            let frame_fd = frame;
            Rc::new(move || {
                let current = state_fd.borrow().find_query.clone();
                // Capture the reading place BEFORE the prompt
                // opens (Brandon's report, 2026-11-08): the
                // modal steals focus, and prompt_focus returns
                // it to the tree/list by design, which reset
                // the reader's native caret — Enter then
                // searched from position 0 and left him on the
                // first line, needing an extra F3. Search from
                // the captured place, and hand focus back to
                // the reader when a match lands (the caller
                // focuses after run_find returns).
                let start = reader.get_insertion_point().max(0) as usize;
                let query = prompt_focus(
                    &frame_fd,
                    "Find in article:",
                    "Find",
                    &current,
                    &state_fd,
                    &tree,
                    &list,
                );
                let Some(query) = query.filter(|q| !q.trim().is_empty()) else {
                    return;
                };
                state_fd.borrow_mut().find_query = query.clone();
                let landed = run_find(
                    &mut state_fd.borrow_mut().reader_place,
                    &reader,
                    &frame_fd,
                    &query,
                    start,
                    true,
                    true,
                    &format!("\"{query}\" was not found."),
                );
                if landed {
                    reader.set_focus();
                }
            })
        };
        let act_find_next: Rc<dyn Fn()> = {
            let state_fn = state.clone();
            let frame_fn = frame;
            let act_find_again = act_find.clone();
            Rc::new(move || {
                let query = state_fn.borrow().find_query.clone();
                if query.is_empty() {
                    act_find_again();
                    return;
                }
                let (_, end) = reader.get_selection();
                let landed = run_find(
                    &mut state_fn.borrow_mut().reader_place,
                    &reader,
                    &frame_fn,
                    &query,
                    end.max(0) as usize,
                    true,
                    false,
                    &format!("No more occurrences of \"{query}\"."),
                );
                if landed {
                    reader.set_focus();
                }
            })
        };
        let act_find_prev: Rc<dyn Fn()> = {
            let state_fp2 = state.clone();
            let frame_fp2 = frame;
            let act_find_again = act_find.clone();
            Rc::new(move || {
                let query = state_fp2.borrow().find_query.clone();
                if query.is_empty() {
                    act_find_again();
                    return;
                }
                let (start, _) = reader.get_selection();
                let landed = run_find(
                    &mut state_fp2.borrow_mut().reader_place,
                    &reader,
                    &frame_fp2,
                    &query,
                    start.max(0) as usize,
                    false,
                    false,
                    // Python `_content_find_no_more` uses this
                    // exact sentence for the backward direction
                    // too ("No more occurrences"); Brandon's
                    // report (2026-11-08) is that Shift+F3 at
                    // the first match announced nothing.
                    &format!("No more occurrences of \"{query}\"."),
                );
                if landed {
                    reader.set_focus();
                }
            })
        };

        // Batch 41a actions for the Python-shaped menus.
        // Player-menu transport routes through the player
        // window's command dispatch, exactly like the shortcut
        // handler; Play/Pause falls back to playing the selected
        // article when no player is open (the shortcut path's
        // behaviour). The seek/volume command names still need
        // arms in player.rs — dispatch returns false until then
        // and the status line says so.
        let frame_pc = frame;
        let player_cmd = move |cmd: &'static str, label: &'static str| -> Rc<dyn Fn()> {
            Rc::new(move || {
                if !player::dispatch_command(cmd) {
                    frame_pc.set_status_text(
                        &t("{label}: no player is open").replace("{label}", label),
                        0,
                    );
                }
            })
        };
        let act_player_show_hide = player_cmd("player.show_hide", "Show/Hide Player");
        let act_player_stop = player_cmd("player.stop", "Stop");
        let act_player_rewind = player_cmd("player.rewind", "Rewind");
        let act_player_ff = player_cmd("player.forward", "Fast Forward");
        let act_player_seek_start = player_cmd("player.seek_start", "Go to Beginning");
        let act_player_vol_up = player_cmd("player.volume_up", "Volume Up");
        let act_player_vol_down = player_cmd("player.volume_down", "Volume Down");
        let act_speed_up = player_cmd("speed.up", "Increase Speed");
        let act_speed_down = player_cmd("speed.down", "Decrease Speed");
        let act_speed_reset = player_cmd("speed.reset", "Normal Speed (1x)");
        let act_player_chapters = player_cmd("player.chapters", "Chapters");
        let act_player_play_pause: Rc<dyn Fn()> = {
            let play = act_play.clone();
            Rc::new(move || {
                if !player::dispatch_command("player.play_pause") {
                    play();
                }
            })
        };
        let act_announce_version: Rc<dyn Fn()> = Rc::new(move || {
            announce(
                "general",
                &format!("BlindRSS {}", env!("CARGO_PKG_VERSION")),
            );
        });
        let act_announce_unread: Rc<dyn Fn()> = {
            let state_au = state.clone();
            let frame_au = frame;
            Rc::new(move || {
                let (articles, podcasts) = state_au
                    .borrow()
                    .db
                    .as_ref()
                    .and_then(|db| db.unread_split().ok())
                    .unwrap_or((0, 0));
                let text = blindrss_core::notify::unread_announcement(articles, podcasts);
                frame_au.set_status_text(&text, 0);
                announce("general", &text);
            })
        };
        let act_youtube_account: Rc<dyn Fn()> = {
            let state_ya = state.clone();
            let frame_ya = frame;
            let tree_ya = tree;
            let list_ya = list;
            Rc::new(move || {
                dialogs::show_youtube_signin(&frame_ya, &config_path());
                restore_focus(&state_ya.borrow(), &tree_ya, &list_ya);
            })
        };
        // Selection-aware mark read/unread (Python's list
        // context menu): set, not toggle.
        let mark_sel = |read: bool| -> Rc<dyn Fn()> {
            let state_ms = state.clone();
            let frame_ms = frame;
            let list_ms = list;
            Rc::new(move || {
                let mut st = state_ms.borrow_mut();
                if state_guard_deleted_view(&st, &frame_ms) {
                    return;
                }
                let indices = selected_article_indices(&list_ms, &st);
                if indices.is_empty() {
                    frame_ms.set_status_text(&t("No article selected"), 0);
                    return;
                }
                let articles: Vec<Article> =
                    indices.iter().map(|&i| st.articles[i].clone()).collect();
                for (i, article) in indices.iter().zip(&articles) {
                    if let Some(db) = &st.db {
                        mark_article_read(db, article, read);
                    }
                    st.articles[*i].is_read = read;
                }
                refill_articles(&mut st, &list_ms);
                frame_ms.set_status_text(
                    &t("Marked {count} article(s) {state}")
                        .replace("{count}", &articles.len().to_string())
                        .replace("{state}", &if read { t("read") } else { t("unread") }),
                    0,
                );
                drop(st);
                for article in articles {
                    propagate_read_state(&article, read);
                }
            })
        };
        let act_mark_read_sel = mark_sel(true);
        let act_mark_unread_sel = mark_sel(false);
        // Selection-aware play-queue add/remove (Python's list
        // context menu): playable selections only, mirroring
        // act_toggle_queue's entry shape.
        let queue_sel = |add: bool| -> Rc<dyn Fn()> {
            let state_qs = state.clone();
            let frame_qs = frame;
            let list_qs = list;
            Rc::new(move || {
                let st = state_qs.borrow();
                let indices = selected_article_indices(&list_qs, &st);
                let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                let mut entries = dialogs::load_queue(&config_path());
                let mut changed = 0usize;
                for i in indices {
                    let article = &st.articles[i];
                    let playable = downloaded_path_for(&cfg, article).is_some()
                        || article.media_url.as_deref().is_some_and(|u| {
                            !u.is_empty()
                                && blindrss_core::media::is_playable_media(
                                    u,
                                    article.media_type.as_deref(),
                                )
                        })
                        || blindrss_core::media::is_ytdlp_supported(&article.url);
                    if !playable {
                        continue;
                    }
                    let pos = entries.iter().position(|e| {
                        e.get("article_id").and_then(|v| v.as_str()) == Some(article.id.as_str())
                    });
                    if add && pos.is_none() {
                        let feed_title = st
                            .feeds
                            .iter()
                            .find(|f| f.id == article.feed_id)
                            .map(|f| f.title.clone())
                            .unwrap_or_default();
                        entries.push(serde_json::json!({
                            "article_id": article.id,
                            "media_url": article.media_url.clone().unwrap_or_else(|| article.url.clone()),
                            "use_ytdlp": article.media_url.is_none(),
                            "title": article.title,
                            "media_type": article.media_type.clone().unwrap_or_default(),
                            "feed_id": article.feed_id,
                            "feed_title": feed_title,
                        }));
                        changed += 1;
                    } else if !add && let Some(pos) = pos {
                        entries.remove(pos);
                        changed += 1;
                    }
                }
                if changed > 0 {
                    dialogs::save_queue(&config_path(), &entries);
                }
                frame_qs.set_status_text(
                    &if add {
                        t("Added {count} article(s) to the play queue")
                            .replace("{count}", &changed.to_string())
                    } else {
                        t("Removed {count} article(s) from the play queue")
                            .replace("{count}", &changed.to_string())
                    },
                    0,
                );
            })
        };
        let act_queue_add_sel = queue_sel(true);
        let act_queue_remove_sel = queue_sel(false);
        // Detect Audio (Python's on_detect_audio): scan the
        // selected article's page on a worker; the drain
        // persists the hit via RefreshMsg::AudioDetected.
        let act_detect_audio: Rc<dyn Fn()> = {
            let state_da = state.clone();
            let frame_da = frame;
            let tx_da = tx.clone();
            Rc::new(move || {
                let article = {
                    let st = state_da.borrow();
                    st.selected_article
                        .and_then(|i| st.articles.get(i))
                        .cloned()
                };
                let Some(article) = article else {
                    frame_da.set_status_text(&t("No article selected"), 0);
                    return;
                };
                if article.media_url.as_deref().is_some_and(|u| !u.is_empty()) {
                    frame_da.set_status_text(&t("Article already has media"), 0);
                    return;
                }
                if article.url.is_empty() {
                    frame_da.set_status_text(&t("Article has no link to scan"), 0);
                    return;
                }
                frame_da.set_status_text(&t("Scanning for audio..."), 0);
                let tx = tx_da.clone();
                std::thread::spawn(move || {
                    // Python's Detect Audio pipeline
                    // (discovery.detect_media): Sky and NPR
                    // publisher routes first, then yt-dlp. The
                    // previous port scanned only the article
                    // page's markup, which never finds NPR audio
                    // — those feeds ship no enclosure and the
                    // MP3 lives in NPR's embed player.
                    let found = blindrss_core::media::detect_media(
                        &article.url,
                        &article.title,
                        article.content.as_deref(),
                    );
                    let _ = tx.send(RefreshMsg::AudioDetected(article.id.clone(), found));
                });
            })
        };
        // Copy Image Link (Python's on_copy_image_link): the
        // first image URL in the selected article's content.
        let act_copy_image: Rc<dyn Fn()> = {
            let state_ci = state.clone();
            let frame_ci = frame;
            Rc::new(move || {
                let st = state_ci.borrow();
                let Some(article) = st.selected_article.and_then(|i| st.articles.get(i)) else {
                    frame_ci.set_status_text(&t("No article selected"), 0);
                    return;
                };
                match first_image_url(article.content.as_deref()) {
                    Some(url) => {
                        let ok = copy_to_clipboard(&url);
                        frame_ci.set_status_text(
                            &if ok {
                                t("Image link copied")
                            } else {
                                t("Copy failed")
                            },
                            0,
                        );
                    }
                    None => frame_ci.set_status_text(&t("No image in this article"), 0),
                }
            })
        };
        // Reset Title to Feed Default (Python's tree context
        // item): re-fetch the feed document and restore its own
        // title, clearing the custom flag.
        let act_reset_title: Rc<dyn Fn()> = {
            let state_rt = state.clone();
            let frame_rt = frame;
            let tree_rt = tree;
            Rc::new(move || {
                let feed = {
                    let st = state_rt.borrow();
                    st.selected_feed
                        .as_ref()
                        .and_then(|id| st.feeds.iter().find(|f| &f.id == id).cloned())
                };
                let Some(feed) = feed else {
                    tell_no_feed_selected(&frame_rt);
                    return;
                };
                match blindrss_core::feeds::fetch_and_parse(&feed.url) {
                    Ok(parsed) => {
                        let mut st = state_rt.borrow_mut();
                        if let Some(db) = &st.db {
                            let _ = db.reset_feed_title(&feed.id, &parsed.title);
                            st.feeds = db.feeds().unwrap_or_default();
                        }
                        rebuild_tree(&mut st, &tree_rt);
                        frame_rt.set_status_text(&t("Feed title reset"), 0);
                    }
                    Err(e) => frame_rt
                        .set_status_text(&t("Reset title: {e}").replace("{e}", &e.to_string()), 0),
                }
            })
        };
        // Chapter Links submenu targets (Audit 8 G19): the
        // list context menu stores the selected article's
        // chapter links here; the frame menu handler resolves
        // the whole id range against this list dynamically.
        let chapter_link_urls: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));

        // Menu bar rebuilt to Python's exact map (Batch 41a /
        // Audit 6 G1.1; authority gui/mainframe.py init_menus +
        // gui/menu_mnemonics.py labels): File / Feeds / Edit /
        // View / Player / Tools / Help, item for item. Actions
        // Python keeps out of the bar (feed/category editing,
        // article operations) live in the context menus below,
        // as in Python; their handlers are unchanged.
        let file_menu = Menu::builder()
            .append_item(
                M_OPEN_ARTICLE,
                &t("&Open Article..."),
                &t("Fetch and read a web article by URL"),
            )
            .append_item(
                M_OPEN_MEDIA,
                &t("Open Media &URL..."),
                &t("Play a media URL in the player"),
            )
            .append_item(
                M_MARKALL,
                &t("Mark All Items as &Read"),
                &t("Mark every shown article read"),
            )
            .append_separator()
            .append_item(M_ADD_CAT, &t("Add &Category"), &t("Add a new category"))
            .append_item(
                M_DEL_CAT,
                &t("Remove C&ategory"),
                &t("Remove the selected category (feeds move up)"),
            )
            .append_separator()
            .append_item(M_BACKUP, &t("&Back Up Data..."), &t("Save a backup ZIP"))
            .append_item(
                M_RESTORE,
                &t("&Restore Data..."),
                &t("Restore from a backup ZIP"),
            )
            .append_separator()
            .append_item(
                M_PERSISTENT,
                &t("Configure &Persistent Search..."),
                &t("Saved searches across all articles"),
            );
        // Add Shortcuts (Batch 42): Python shows the item on
        // every platform except macOS, in File after Configure
        // Persistent Search.
        #[cfg(not(target_os = "macos"))]
        let file_menu = file_menu.append_item(
            M_ADD_SHORTCUTS,
            &t("Add &Shortcuts..."),
            &t("Add BlindRSS shortcuts to the desktop, Start menu or taskbar"),
        );
        let file_menu = file_menu
            .append_separator()
            .append_item(M_EXIT, &t("E&xit"), &t("Exit application"))
            .build();
        let edit_menu = Menu::builder()
            .append_item(
                5031,
                &format!("{}\tCtrl+X", t("Cu&t")),
                &t("Cut the selection"),
            )
            .append_item(
                5032,
                &format!("{}\tCtrl+C", t("&Copy")),
                &t("Copy the selection"),
            )
            .append_item(
                5033,
                &format!("{}\tCtrl+V", t("&Paste")),
                &t("Paste from the clipboard"),
            )
            .append_item(
                5037,
                &format!("{}\tCtrl+A", t("Select &All")),
                &t("Select all"),
            )
            .build();
        let feeds_menu = Menu::builder()
            .append_item(M_ADD_FEED, &t("&Add Feed"), &t("Add a new RSS feed"))
            .append_item(
                M_DETECT_PAGE,
                &t("Detect Feeds on &Page..."),
                &t("Find feeds on a web page"),
            )
            .append_item(
                M_REMOVE_FEED,
                &t("&Remove Feed"),
                &t("Remove selected feed"),
            )
            .append_item(M_REFRESH, &t("&Refresh Feeds"), &t("Refresh all feeds"))
            .append_item(M_STOP_REFRESH, &t("S&top Refresh"), &t("Stop refreshing"))
            .append_item(
                M_FEED_ERRORS,
                &t("View Feed &Errors..."),
                &t("Feeds whose latest refresh failed"),
            )
            .append_separator()
            .append_item(
                M_IMPORT_OPML,
                &t("&Import OPML..."),
                &t("Import feeds from OPML"),
            )
            .append_item(
                M_TAKEOUT,
                &t("Import &YouTube Takeout..."),
                &t("Import subscriptions from a Takeout ZIP"),
            )
            .append_item(
                M_EXPORT_OPML,
                &t("E&xport OPML..."),
                &t("Export feeds to OPML"),
            )
            .build();
        // View menu (Python): Show Search Field, Rich
        // Full-Text View, Article Filter submenu, the
        // Accessible Browser item (kept verbatim; Batch 40
        // removes it on rebase), Show/Hide Player, Sort By
        // submenu. Submenus are appended after the builder
        // items so the Python order is preserved exactly.
        let view_menu = Menu::builder()
            .append_check_item(
                M_TOGGLE_SEARCH,
                &t("Show &Search Field"),
                &t("Show or hide the search field"),
            )
            .append_check_item(
                M_RICH_VIEW,
                &t("&Rich Full-Text View"),
                &t("Switch the reader between plain full text and the rich HTML view"),
            )
            .build();
        {
            let filter_menu = Menu::builder()
                .append_radio_item(
                    M_FILTER_ALL,
                    &t("&All Articles"),
                    &t("Show read and unread articles in all views"),
                )
                .append_radio_item(
                    M_FILTER_UNREAD,
                    &t("&Unread Only"),
                    &t("Show only unread articles in all views"),
                )
                .append_radio_item(
                    M_FILTER_READ,
                    &t("&Read Only"),
                    &t("Show only read articles in all views"),
                )
                .append_separator()
                .append_radio_item(
                    M_MEDIA_ALL,
                    &t("Media and &Non-media"),
                    &t("Show articles whether or not they have media"),
                )
                .append_radio_item(
                    M_MEDIA_WITH,
                    &t("With &Media Only"),
                    &t("Show only articles that have playable media"),
                )
                .append_radio_item(
                    M_MEDIA_WITHOUT,
                    &t("Wit&hout Media Only"),
                    &t("Show only articles that have no playable media"),
                )
                .build();
            view_menu.append_submenu(
                filter_menu,
                &t("Article &Filter"),
                &t("Filter all views by read status and media"),
            );
        }
        view_menu.append(
            M_PLAYER_SHOW_HIDE,
            &t("Show/Hide &Player"),
            &t("Show or hide the media player window"),
            ItemKind::Normal,
        );
        view_menu.append_separator();
        {
            let sort_menu = Menu::builder()
                .append_radio_item(M_SORT_DATE, &t("&Date"), &t("Sort articles by date"))
                .append_radio_item(M_SORT_NAME, &t("&Name"), &t("Sort articles by name"))
                .append_radio_item(M_SORT_AUTHOR, &t("A&uthor"), &t("Sort articles by author"))
                .append_radio_item(
                    M_SORT_DESC,
                    &t("De&scription"),
                    &t("Sort articles by description"),
                )
                .append_radio_item(M_SORT_FEED, &t("&Feed"), &t("Sort articles by feed"))
                .append_radio_item(M_SORT_STATUS, &t("S&tatus"), &t("Sort articles by status"))
                .append_separator()
                .append_check_item(
                    M_SORT_DIR,
                    &t("&Ascending"),
                    &t("Sort in ascending order (default is descending by date)"),
                )
                .build();
            view_menu.append_submenu(sort_menu, &t("Sort &By"), "");
        }
        // Player menu (Python): transport for the player
        // window, Play Queue, speed submenu, Equalizer,
        // seek/volume with their shortcut text in the label
        // (Python deliberately uses no \t accelerators here),
        // and a Chapters submenu whose only static entry is
        // Show Chapters... — Python fills the rest with the
        // current track's chapters, which live in the player
        // window in Rust and cannot be listed from here.
        let player_menu = Menu::builder()
            .append_item(
                M_PLAYER_SHOW_HIDE,
                &t("Show/Hide Player"),
                &t("Show or hide the media player window"),
            )
            .append_separator()
            .append_item(
                M_PLAYER_PLAY_PAUSE,
                &t("Play/Pause"),
                &t("Toggle play/pause"),
            )
            .append_item(M_PLAYER_STOP, &t("Stop"), &t("Stop playback"))
            .append_separator()
            .append_item(
                M_QUEUE_OPEN,
                &t("Play &Queue..."),
                &t("View and edit the play queue"),
            )
            .append_item(
                M_QUEUE_NEXT,
                &t("Play Next in Queue"),
                &t("Play the next queue entry"),
            )
            .append_item(
                M_QUEUE_PREV,
                &t("Play Previous in Queue"),
                &t("Play the previous queue entry"),
            )
            .append_separator()
            .build();
        {
            let speed_menu = Menu::builder()
                .append_item(M_SPEED_UP, &t("Increase Speed"), &t("Play faster"))
                .append_item(M_SPEED_DOWN, &t("Decrease Speed"), &t("Play slower"))
                .append_item(
                    M_SPEED_RESET,
                    &t("Normal Speed (1x)"),
                    &t("Reset to normal speed"),
                )
                .build();
            player_menu.append_submenu(speed_menu, &t("Playback &Speed"), "");
        }
        player_menu.append(
            M_EQUALIZER,
            &t("&Equalizer..."),
            &t("Adjust the equalizer"),
            ItemKind::Normal,
        );
        player_menu.append_separator();
        player_menu.append(
            M_PLAYER_REWIND,
            &t("Rewind (Ctrl+Left)"),
            &t("Rewind"),
            ItemKind::Normal,
        );
        player_menu.append(
            M_PLAYER_FF,
            &t("Fast Forward (Ctrl+Right)"),
            &t("Fast forward"),
            ItemKind::Normal,
        );
        player_menu.append(
            M_PLAYER_SEEK_START,
            &t("Go to Beginning (Ctrl+Home)"),
            &t("Go back to the beginning of the current file"),
            ItemKind::Normal,
        );
        player_menu.append_separator();
        player_menu.append(
            M_PLAYER_VOL_UP,
            &t("Volume Up (Ctrl+Up)"),
            &t("Increase volume"),
            ItemKind::Normal,
        );
        player_menu.append(
            M_PLAYER_VOL_DOWN,
            &t("Volume Down (Ctrl+Down)"),
            &t("Decrease volume"),
            ItemKind::Normal,
        );
        player_menu.append_separator();
        {
            let chapters_menu = Menu::builder()
                .append_item(
                    M_PLAYER_CHAPTERS,
                    &t("Show Chapters..."),
                    &t("Show chapter list"),
                )
                .build();
            player_menu.append_submenu(chapters_menu, &t("Chapters"), "");
        }
        // (The pre-41a View menu's Find items stay available
        // through the reader's Ctrl+F / F3 handling, as in
        // Python, which has no Find entries in its View menu.)
        let tools_menu = Menu::builder()
            .append_item(
                M_FEED_SEARCH,
                &t("Find a &Podcast or RSS Feed..."),
                &t("Search for a podcast or RSS feed to subscribe to"),
            )
            .append_item(
                M_PODCAST_ARCHIVE,
                &t("Podcast &Archive..."),
                &t("Recover old podcast episodes from the Wayback Machine"),
            )
            .append_item(
                M_VIDEO_SEARCH,
                &t("&Video Search..."),
                &t("Search videos across sites with yt-dlp"),
            )
            .append_separator()
            .append_item(
                M_FILTER_RULES,
                &t("Filter &Rules..."),
                &t("Rules that act on new articles"),
            )
            .append_item(
                M_IMPORT_COOKIES,
                &t("Import Site &Cookies..."),
                &t("Import browser cookies so challenge-protected sites can be read"),
            )
            .append_item(
                M_YOUTUBE_ACCOUNT,
                &t("YouTube &Account..."),
                &t("Sign in to a YouTube account"),
            )
            .append_separator()
            .append_item(
                M_RSS_LOG,
                &t("RSS &Log..."),
                &t("Import results, feed refresh failures and full-text failures"),
            )
            .append_item(
                M_KEYS,
                &t("&Keyboard Shortcuts..."),
                &t("View and edit keyboard shortcuts"),
            )
            .append_item(M_SETTINGS, &t("&Settings..."), &t("Configure application"))
            .build();
        let help_menu = Menu::builder()
            .append_item(
                M_HELP,
                &t("&User Guide"),
                &t("Open the BlindRSS user guide"),
            )
            .append_item(
                M_CHANGELOG,
                &t("View &Changelog"),
                &t("Read the release history for every version"),
            )
            .append_separator()
            .append_item(
                M_UPDATE,
                &t("Check for &Updates..."),
                &t("Check Forgejo for a newer release"),
            )
            .append_item(
                M_ANNOUNCE_VERSION,
                &t("Announce &Version"),
                &t("Announce the version"),
            )
            .append_item(
                M_ANNOUNCE_UNREAD,
                &t("Announce &Unread Count"),
                &t("Announce how many articles and podcasts are unread"),
            )
            .append_item(
                M_REPORT_ISSUE,
                &t("Report an &Issue on GitHub..."),
                &t("Describe a problem or an idea, then send it as a GitHub issue"),
            )
            .append_item(M_ABOUT, &t("&About"), &t("About BlindRSS"))
            .build();
        let menu_bar = MenuBar::builder()
            .append(file_menu, &t("&File"))
            .append(feeds_menu, &t("Fee&ds"))
            .append(edit_menu, &t("&Edit"))
            .append(view_menu, &t("&View"))
            .append(player_menu, &t("&Player"))
            .append(tools_menu, &t("&Tools"))
            .append(help_menu, &t("&Help"))
            .build();
        frame.set_menu_bar(menu_bar);
        // Render the shortcut suffixes into the menu labels
        // (Python builds its items through the label helper).
        refresh_shortcut_menu_labels(&frame, &mut state.borrow_mut());
        {
            let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
            if let Some(bar) = frame.get_menu_bar() {
                bar.check_item(M_TOGGLE_SEARCH, cfg.get_bool("show_search_field", true));
                bar.check_item(M_RICH_VIEW, cfg.get_bool("full_text_rich_view", false));
                // Filter/sort radio + check state (Python checks
                // the current modes when the bar is built; the
                // Rust state starts at the defaults, matching a
                // fresh Python start).
                bar.check_item(M_FILTER_ALL, true);
                bar.check_item(M_MEDIA_ALL, true);
                bar.check_item(
                    M_SORT_DATE,
                    cfg.get_str("article_sort_by", "date") == "date",
                );
                bar.check_item(
                    M_SORT_NAME,
                    cfg.get_str("article_sort_by", "date") == "name",
                );
                bar.check_item(
                    M_SORT_AUTHOR,
                    cfg.get_str("article_sort_by", "date") == "author",
                );
                bar.check_item(
                    M_SORT_DESC,
                    cfg.get_str("article_sort_by", "date") == "description",
                );
                bar.check_item(
                    M_SORT_FEED,
                    cfg.get_str("article_sort_by", "date") == "feed",
                );
                bar.check_item(
                    M_SORT_STATUS,
                    cfg.get_str("article_sort_by", "date") == "status",
                );
                bar.check_item(M_SORT_DIR, cfg.get_bool("article_sort_ascending", false));
            }
        }
        let menu_actions: Vec<(i32, Rc<dyn Fn()>)> = vec![
            (M_ADD_FEED, act_add.clone()),
            (M_IMPORT_OPML, act_import.clone()),
            (M_EXPORT_OPML, act_export.clone()),
            (M_TAKEOUT, act_takeout.clone()),
            (M_BACKUP, act_backup.clone()),
            (M_RESTORE, act_restore.clone()),
            (M_REFRESH, act_refresh.clone()),
            (M_REFRESH_FEED, act_refresh_feed.clone()),
            (M_REFRESH_CAT, act_refresh_category.clone()),
            (M_STOP_REFRESH, act_stop_refresh.clone()),
            (M_ADD_CAT, act_add_category.clone()),
            (M_DEL_CAT, act_delete_category.clone()),
            (M_DEL_CAT_FEEDS, act_delete_category_feeds.clone()),
            (M_FEED_NOTIF, act_feed_notif.clone()),
            (M_IMGALT_DEFAULT, act_imgalt_default.clone()),
            (M_IMGALT_ALWAYS, act_imgalt_always.clone()),
            (M_IMGALT_NEVER, act_imgalt_never.clone()),
            (M_VIEW_DESC, act_view_desc.clone()),
            (M_TOGGLE_SEARCH, act_toggle_search.clone()),
            (M_IMPORT_HERE, act_import_here.clone()),
            (M_EXPORT_CAT, act_export_category.clone()),
            (M_FEED_ERRORS, act_feed_errors.clone()),
            (M_SYNC, act_sync.clone()),
            (M_REMOVE_FEED, act_remove.clone()),
            (M_EDIT_FEED, act_edit_feed.clone()),
            (M_SET_CAT, act_set_cat.clone()),
            (M_NEW_SF, act_new_sf.clone()),
            (M_DEL_SF, act_del_sf.clone()),
            (M_ARCHIVE, act_archive.clone()),
            (M_TOGGLE_READ, act_toggle_read.clone()),
            (M_FULLTEXT, act_fulltext.clone()),
            (M_HISTORY, act_history.clone()),
            (M_FAVORITE, act_fav.clone()),
            (M_MARKALL, act_markall.clone()),
            (M_MARKALL_CTX, act_markall_ctx.clone()),
            (M_DELETE_ARTICLE, act_delete.clone()),
            (M_RESTORE_ARTICLE, act_restore_deleted.clone()),
            (M_DELETED, act_deleted.clone()),
            (M_PLAY, act_play.clone()),
            (M_DOWNLOAD, act_download.clone()),
            (M_DOWNLOAD_AS, act_download_as.clone()),
            (M_CAST, act_cast.clone()),
            (M_STOP_CAST, act_stop_cast.clone()),
            (M_SEARCH, act_search.clone()),
            (M_SETTINGS, act_settings.clone()),
            (M_KEYS, act_keys.clone()),
            (M_PRUNE, act_prune.clone()),
            (M_UPDATE, act_update.clone()),
            (M_HELP, act_help.clone()),
            (M_CHANGELOG, act_changelog.clone()),
            (M_REPORT_ISSUE, act_report_issue.clone()),
            (M_FILTER_ALL, act_filter_all.clone()),
            (M_FILTER_UNREAD, act_filter_unread.clone()),
            (M_FILTER_READ, act_filter_read.clone()),
            (M_MEDIA_ALL, act_media_all.clone()),
            (M_MEDIA_WITH, act_media_with.clone()),
            (M_MEDIA_WITHOUT, act_media_without.clone()),
            (M_SORT_DATE, act_sort_date.clone()),
            (M_SORT_NAME, act_sort_name.clone()),
            (M_SORT_AUTHOR, act_sort_author.clone()),
            (M_SORT_FEED, act_sort_feed.clone()),
            (M_SORT_DIR, act_sort_dir.clone()),
            (M_FIND, act_find.clone()),
            (M_FIND_NEXT, act_find_next.clone()),
            (M_EDIT_SF, act_edit_sf.clone()),
            (M_FILTER_RULES, act_filter_rules.clone()),
            (M_RSS_LOG, act_rss_log.clone()),
            (M_FEED_PROPS, act_feed_props.clone()),
            (M_OPEN_ARTICLE, act_open_article.clone()),
            (M_OPEN_MEDIA, act_open_media.clone()),
            (M_VIDEO_SEARCH, act_video_search.clone()),
            (M_IMPORT_COOKIES, act_import_cookies.clone()),
            (M_PERSISTENT, act_persistent.clone()),
            (M_ADD_SHORTCUTS, act_add_shortcuts.clone()),
            (M_ABOUT, act_about.clone()),
            (M_ARTICLE_WINDOW, act_article_window.clone()),
            (M_PODCAST_ARCHIVE, act_podcast_archive.clone()),
            (M_QUEUE_TOGGLE, act_toggle_queue.clone()),
            (M_QUEUE_OPEN, act_queue_open.clone()),
            (M_QUEUE_NEXT, act_queue_next.clone()),
            (M_QUEUE_PREV, act_queue_prev.clone()),
            (M_FEED_SEARCH, act_feed_search.clone()),
            (M_DETECT_PAGE, act_detect_page.clone()),
            (M_TRANSLATE, act_translate.clone()),
            (M_COPY_TEXT, act_copy_text.clone()),
            (M_OPEN_BROWSER, act_open_browser.clone()),
            (M_EDIT_SELECTED, act_edit_selected.clone()),
            (M_RICH_VIEW, act_rich_view.clone()),
            (M_SORT_DESC, act_sort_desc.clone()),
            (M_SORT_STATUS, act_sort_status.clone()),
            (M_COPY_URL, act_copy_url.clone()),
            (M_COPY_MEDIA, act_copy_media.clone()),
            (M_COPY_FEED_URL, act_copy_feed_url.clone()),
            // Batch 41a additions.
            (M_PLAYER_SHOW_HIDE, act_player_show_hide.clone()),
            (M_PLAYER_PLAY_PAUSE, act_player_play_pause.clone()),
            (M_PLAYER_STOP, act_player_stop.clone()),
            (M_PLAYER_REWIND, act_player_rewind.clone()),
            (M_PLAYER_FF, act_player_ff.clone()),
            (M_PLAYER_VOL_UP, act_player_vol_up.clone()),
            (M_PLAYER_VOL_DOWN, act_player_vol_down.clone()),
            (M_PLAYER_SEEK_START, act_player_seek_start.clone()),
            (M_SPEED_UP, act_speed_up.clone()),
            (M_SPEED_DOWN, act_speed_down.clone()),
            (M_SPEED_RESET, act_speed_reset.clone()),
            (M_PLAYER_CHAPTERS, act_player_chapters.clone()),
            (M_EQUALIZER, act_equalizer.clone()),
            (M_ANNOUNCE_VERSION, act_announce_version.clone()),
            (M_ANNOUNCE_UNREAD, act_announce_unread.clone()),
            (M_YOUTUBE_ACCOUNT, act_youtube_account.clone()),
            (M_MARK_READ_SEL, act_mark_read_sel.clone()),
            (M_MARK_UNREAD_SEL, act_mark_unread_sel.clone()),
            (M_QUEUE_ADD_SEL, act_queue_add_sel.clone()),
            (M_QUEUE_REMOVE_SEL, act_queue_remove_sel.clone()),
            (M_DETECT_AUDIO, act_detect_audio.clone()),
            (M_COPY_IMAGE, act_copy_image.clone()),
            (M_ACTIVATE, act_activate.clone()),
            (M_RESET_TITLE, act_reset_title.clone()),
            (M_EDIT_CAT, act_edit_category.clone()),
        ];
        let frame_menu = frame;
        let quit_menu = quit_flag.clone();
        let chapter_urls_menu = chapter_link_urls.clone();
        frame.on_menu(move |ev| {
            let id = ev.get_id();
            if id == M_EXIT {
                quit_menu.set(true);
                frame_menu.close(true);
                return;
            }
            // Chapter Links (Audit 8 G19): ids in the reserved
            // range index the stored link list dynamically —
            // every chapter link stays reachable, not just the
            // first sixteen.
            if (M_CHAPTER_LINK_BASE..M_CHAPTER_LINK_BASE + M_CHAPTER_LINK_COUNT).contains(&id) {
                if let Some(url) = chapter_urls_menu
                    .borrow()
                    .get((id - M_CHAPTER_LINK_BASE) as usize)
                    .cloned()
                {
                    open_article_link(&frame_menu, &url);
                }
                return;
            }
            if let Some((_, action)) = menu_actions.iter().find(|(mid, _)| *mid == id) {
                action();
            } else {
                ev.skip(true);
            }
        });

        // Context menus (PARITY 5C): right-click / Menu key on the
        // feed tree and the article list. Selections dispatch through
        // the frame's menu handler above (wx command events from a
        // popup propagate to the frame), so the same actions run.
        let state_ctx_tree = state.clone();
        tree.bind_internal(EventType::CONTEXT_MENU, move |ev| {
            ev.skip(false);
            // Tree context menu varies by node kind, matching
            // Python's on_tree_context_menu (Batch 41a / Audit 6
            // G1.2). Rust-only extras Python keeps elsewhere
            // (Feed Properties, Set Feed Category, Rescan
            // Archive, Sync Providers) stay at the end of the
            // relevant variant so no handler loses its surface.
            let selected = state_ctx_tree.borrow().selected_feed.clone();
            let kind = match selected.as_deref() {
                Some(s) if s.starts_with("cat:") => "category",
                // The Deleted built-in view is never a feed:
                // its own kind, checked before the feed arm, so
                // no feed/category action can ever dispatch
                // against `deleted:all` from this menu.
                Some(s) if blindrss_core::db::is_deleted_view_id(s) => "deleted",
                Some("favorites:all") => "all",
                Some("smart:") => "smart_root",
                Some(s) if s.starts_with("smart:") => "smart",
                Some(_) => "feed",
                None => "all",
            };
            // Scoped Mark All (Audit 8 G05): the context item
            // dispatches M_MARKALL_CTX, whose handler consumes
            // the (view, prompt) stashed here for THIS node —
            // the main command's global scope is never reused
            // for a node's menu.
            if matches!(kind, "category" | "feed") {
                let feed_title = {
                    let st = state_ctx_tree.borrow();
                    selected.as_ref().and_then(|sel| {
                        st.feeds
                            .iter()
                            .find(|f| &f.id == sel)
                            .map(|f| f.title.clone())
                    })
                };
                let prompt = mark_all_prompt(selected.as_deref(), feed_title.as_deref());
                state_ctx_tree.borrow_mut().ctx_mark = Some((selected.clone(), prompt));
            }
            let mut builder = Menu::builder();
            match kind {
                "category" => {
                    builder = builder
                        .append_item(M_REFRESH_CAT, &t("Refresh Category"), "")
                        .append_item(M_MARKALL_CTX, &t("Mark All Items as Read"), "")
                        .append_item(M_ADD_CAT, &t("Add Subcategory"), "")
                        .append_item(M_EDIT_CAT, &t("Edit Category"), "")
                        .append_item(M_DEL_CAT, &t("Remove Category"), "")
                        .append_item(M_DEL_CAT_FEEDS, &t("Delete Category and Feeds"), "")
                        .append_item(M_IMPORT_HERE, &t("Import OPML Here..."), "")
                        .append_item(M_EXPORT_CAT, &t("Export Category to OPML..."), "");
                }
                "feed" => {
                    builder = builder
                        .append_item(M_REFRESH_FEED, &t("Refresh Feed"), "")
                        .append_item(M_MARKALL_CTX, &t("Mark All Items as Read"), "")
                        .append_item(M_EDIT_FEED, &t("Edit Feed..."), "")
                        .append_item(M_RESET_TITLE, &t("Reset Title to Feed Default"), "")
                        .append_item(M_COPY_FEED_URL, &t("Copy Feed URL"), "")
                        .append_check_item(M_FEED_NOTIF, &t("Notifications for This Feed"), "")
                        .append_item(M_REMOVE_FEED, &t("Remove Feed"), "")
                        .append_separator()
                        .append_item(M_FEED_PROPS, &t("Feed Properties..."), "")
                        .append_item(M_SET_CAT, &t("Set Feed Category..."), "")
                        .append_item(M_ARCHIVE, &t("Rescan Archive"), "");
                }
                "deleted" => {
                    // Python's tree menu has no items for the
                    // Deleted node (its data type is "all", which
                    // matches no branch): restore/purge live on
                    // the article list, where the rows are.
                }
                "smart_root" => {
                    builder = builder.append_item(M_NEW_SF, &t("New Smart Folder..."), "");
                }
                "smart" => {
                    builder = builder
                        .append_item(M_EDIT_SF, &t("Edit Smart Folder..."), "")
                        .append_item(M_DEL_SF, &t("Delete Smart Folder"), "")
                        .append_item(M_NEW_SF, &t("New Smart Folder..."), "");
                }
                _ => {
                    builder = builder
                        .append_item(M_REFRESH, "Refresh Feeds", "")
                        .append_item(M_STOP_REFRESH, "Stop Refresh", "")
                        .append_item(M_SYNC, &t("Sync Providers"), "")
                        .append_separator()
                        .append_item(M_ADD_CAT, &t("Add Category"), "")
                        .append_item(M_NEW_SF, &t("New Smart Folder..."), "");
                }
            }
            let mut menu = builder.build();
            // Reflect the selection: the Notifications check
            // (checked = notifications ON for the selected feed)
            // and the Image Alt Text radio state.
            let (feed_id, db) = {
                let st = state_ctx_tree.borrow();
                (st.selected_feed.clone(), st.db.is_some())
            };
            if kind == "feed"
                && let Some(fid) = &feed_id
            {
                let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                let excluded = notification_excluded_ids(&cfg).contains(fid);
                menu.check_item(M_FEED_NOTIF, !excluded);
                let mode = if db {
                    state_ctx_tree
                        .borrow()
                        .db
                        .as_ref()
                        .and_then(|d| d.feed_show_images(fid).ok())
                        .flatten()
                } else {
                    None
                };
                let sub = Menu::builder()
                    .append_radio_item(M_IMGALT_DEFAULT, &t("Use &Default Setting"), "")
                    .append_radio_item(M_IMGALT_ALWAYS, &t("&Always Show Image Alt Text"), "")
                    .append_radio_item(M_IMGALT_NEVER, &t("&Never Show Image Alt Text"), "")
                    .build();
                sub.check_item(
                    match mode {
                        None => M_IMGALT_DEFAULT,
                        Some(true) => M_IMGALT_ALWAYS,
                        Some(false) => M_IMGALT_NEVER,
                    },
                    true,
                );
                menu.append_submenu(sub, &t("Image Alt Text"), "");
            }
            tree.popup_menu(&mut menu, None);
        });
        let state_ctx_list = state.clone();
        let chapter_urls_ctx = chapter_link_urls.clone();
        list.bind_internal(EventType::CONTEXT_MENU, move |ev| {
            ev.skip(false);
            // Article list context menu, aligned to Python's
            // on_list_context_menu (Batch 41a / Audit 6 G1.2):
            // selection-aware count labels, conditional media /
            // image / chapter items. Rust-only actions Python
            // keeps in its (removed) Article menu stay after a
            // separator at the end.
            let (count, article, chapter_hrefs, has_history, in_deleted_view) = {
                let st = state_ctx_list.borrow();
                let in_deleted_view = state_is_deleted_view(&st);
                let indices = selected_article_indices(&list, &st);
                let article = st
                    .selected_article
                    .and_then(|i| st.articles.get(i))
                    .cloned();
                let mut hrefs: Vec<(String, String)> = Vec::new();
                let mut has_history = false;
                if let (Some(a), Some(db)) = (&article, &st.db) {
                    has_history = db.count_article_versions(&a.id).unwrap_or(0) > 0;
                    if let Ok(chapters) = db.chapters(&a.id) {
                        // Python's `_article_chapter_links`
                        // (Audit 8 G19): unusable hrefs are
                        // skipped, relative ones resolve
                        // against the article URL, everything
                        // validates as a web URL — and there is
                        // no count cap.
                        for link in
                            blindrss_core::chapters::article_chapter_links(&a.url, &chapters)
                        {
                            hrefs.push((link.label, link.url));
                        }
                    }
                }
                (indices.len(), article, hrefs, has_history, in_deleted_view)
            };
            *chapter_urls_ctx.borrow_mut() = chapter_hrefs.iter().map(|(_, u)| u.clone()).collect();
            let multi = count > 1;
            let has_media = article
                .as_ref()
                .is_some_and(|a| a.media_url.as_deref().is_some_and(|u| !u.is_empty()));
            let direct_media = article.as_ref().is_some_and(has_direct_media_link);
            let has_image = article
                .as_ref()
                .is_some_and(|a| first_image_url(a.content.as_deref()).is_some());
            let in_queue = article.as_ref().is_some_and(|a| {
                dialogs::load_queue(&config_path())
                    .iter()
                    .any(|e| e.get("article_id").and_then(|v| v.as_str()) == Some(a.id.as_str()))
            });
            let mut builder = Menu::builder()
                .append_item(M_ACTIVATE, &t("Open Article"), "")
                .append_item(M_OPEN_BROWSER, &t("Open in Default Browser"), "")
                .append_separator();
            // Deleted view (Forgejo #6): Delete is permanent
            // purge and Restore joins the menu (Python's
            // on_list_context_menu shapes) — same ids, so Del
            // and the menu run the one purge/restore path.
            let delete_label = if in_deleted_view {
                if multi {
                    format!(
                        "{}\tDel",
                        t("Delete {count} Articles Permanently")
                            .replace("{count}", &count.to_string())
                    )
                } else {
                    format!("{}\tDel", t("Delete Article Permanently"))
                }
            } else if multi {
                format!(
                    "{}\tDel",
                    t("Delete {count} Articles").replace("{count}", &count.to_string())
                )
            } else {
                format!("{}\tDel", t("Delete Article"))
            };
            if multi {
                builder = builder
                    .append_item(
                        M_MARK_READ_SEL,
                        &t("Mark {count} as &Read").replace("{count}", &count.to_string()),
                        "",
                    )
                    .append_item(
                        M_MARK_UNREAD_SEL,
                        &t("Mark {count} as &Unread").replace("{count}", &count.to_string()),
                        "",
                    )
                    .append_item(M_DELETE_ARTICLE, &delete_label, "");
            } else {
                builder = builder
                    .append_item(M_MARK_READ_SEL, &t("Mark as &Read"), "")
                    .append_item(M_MARK_UNREAD_SEL, &t("Mark as &Unread"), "")
                    .append_item(M_DELETE_ARTICLE, &delete_label, "");
            }
            if in_deleted_view && article.is_some() {
                let restore_label = if multi {
                    t("Restore {count} Articles").replace("{count}", &count.to_string())
                } else {
                    t("Restore Article")
                };
                builder = builder.append_item(M_RESTORE_ARTICLE, &restore_label, "");
            }
            builder = builder.append_separator().append_item(
                M_COPY_URL,
                &if multi {
                    t("Copy Links")
                } else {
                    t("Copy Link")
                },
                "",
            );
            if article.is_some() {
                builder = builder.append_item(
                    M_COPY_TEXT,
                    &if multi {
                        t("Copy Text ({count} articles)").replace("{count}", &count.to_string())
                    } else {
                        t("Copy Text")
                    },
                    "",
                );
                builder = builder.append_item(M_VIEW_DESC, &t("View Feed Description..."), "");
                if direct_media {
                    builder = builder.append_item(M_COPY_MEDIA, &t("Copy Media Link"), "");
                }
                if has_media {
                    builder = builder
                        .append_item(M_DOWNLOAD, &t("Download"), "")
                        .append_item(M_DOWNLOAD_AS, &t("Download As..."), "");
                } else {
                    builder = builder.append_item(M_DETECT_AUDIO, &t("Detect Audio"), "");
                }
                if has_image {
                    builder = builder.append_item(M_COPY_IMAGE, &t("Copy Image Link"), "");
                }
                builder = builder.append_separator();
                if multi {
                    builder = builder
                        .append_item(
                            M_QUEUE_ADD_SEL,
                            &t("Add {count} to Play Queue").replace("{count}", &count.to_string()),
                            "",
                        )
                        .append_item(
                            M_QUEUE_REMOVE_SEL,
                            &t("Remove {count} from Play Queue")
                                .replace("{count}", &count.to_string()),
                            "",
                        );
                } else if in_queue {
                    builder =
                        builder.append_item(M_QUEUE_REMOVE_SEL, &t("Remove from Play Queue"), "");
                } else {
                    builder = builder.append_item(M_QUEUE_ADD_SEL, &t("Add to Play Queue"), "");
                }
                builder = builder.append_item(M_QUEUE_OPEN, &t("Open Play Queue..."), "");
            }
            let mut menu = builder.build();
            if !chapter_hrefs.is_empty() {
                let mut sub = Menu::builder();
                for (slot, (label, _url)) in chapter_hrefs.iter().enumerate() {
                    sub = sub.append_item(
                        M_CHAPTER_LINK_BASE + slot as i32,
                        &t("Open {label}").replace("{label}", label),
                        "",
                    );
                }
                menu.append_submenu(sub.build(), &t("Chapter Links"), "");
            }
            if article.is_some() {
                // Python names the item by the article's
                // current state (mainframe.py:5792; Audit 11
                // A11-12): "Add to Favorites" / "Remove from
                // Favorites", never "Toggle Favorite".
                let fav_label = if article.as_ref().is_some_and(|a| a.is_favorite) {
                    t("Remove from &Favorites")
                } else {
                    t("Add to &Favorites")
                };
                menu.append(M_FAVORITE, &fav_label, "", ItemKind::Normal);
                if has_history {
                    menu.append(M_HISTORY, &t("View &History..."), "", ItemKind::Normal);
                }
                menu.append_separator();
                menu.append(M_FULLTEXT, &t("Read &Full Text"), "", ItemKind::Normal);
                menu.append(M_PLAY, &t("&Play Media"), "", ItemKind::Normal);
                menu.append(M_CAST, &t("&Cast..."), "", ItemKind::Normal);
                menu.append(M_STOP_CAST, &t("Stop &AirPlay Cast"), "", ItemKind::Normal);
                menu.append(M_TRANSLATE, &t("&Translate Article"), "", ItemKind::Normal);
                menu.append(
                    M_ARTICLE_WINDOW,
                    &t("Open in Article &Window"),
                    "",
                    ItemKind::Normal,
                );
                menu.append(M_DELETED, &t("De&leted Articles..."), "", ItemKind::Normal);
            } else {
                // Python keeps the article actions visible but
                // disabled with no target article. Deleted
                // Articles needs no selection, so it stays
                // available here — after the button panel went
                // away (2026-11-09) this is its surface for an
                // empty list.
                menu.append(M_DELETED, &t("De&leted Articles..."), "", ItemKind::Normal);
                for id in [
                    M_ACTIVATE,
                    M_OPEN_BROWSER,
                    M_MARK_READ_SEL,
                    M_MARK_UNREAD_SEL,
                    M_COPY_URL,
                ] {
                    menu.enable_item(id, false);
                }
            }
            list.popup_menu(&mut menu, None);
        });
        // Reader content context menu (Python's
        // _show_content_context_menu): Copy / Select All only.
        // The stock ids fall through the frame menu handler to
        // wx's default text-control handling, like the Edit
        // menu's items.
        reader.bind_internal(EventType::CONTEXT_MENU, move |ev| {
            ev.skip(false);
            let mut menu = Menu::builder()
                .append_item(5032, &format!("{}\tCtrl+C", t("&Copy")), "")
                .append_separator()
                .append_item(5037, &format!("{}\tCtrl+A", t("Select &All")), "")
                .build();
            reader.popup_menu(&mut menu, None);
        });

        // Reader focus starts the full-text load at once
        // (Audit 8 G02; Python on_content_focus with
        // force=True). The load itself runs through the Read
        // Full Text action via the drain timer, so cache,
        // request guards and translation apply unchanged.
        {
            let state_focus = state.clone();
            reader.bind_internal(EventType::SET_FOCUS, move |ev| {
                ev.skip(true);
                let mut st = state_focus.borrow_mut();
                if st.selected_article.is_some() {
                    schedule_auto_fulltext(&mut st, true, false);
                }
            });
        }

        // Enter (item activation): play when the article has
        // media, otherwise open its link in the browser
        // (Brandon's rule, 2026-10-30).
        let activate_mouse = act_activate.clone();
        list.bind_internal(EventType::LIST_ITEM_ACTIVATED, move |ev| {
            ev.skip(false);
            activate_mouse();
        });

        // Shared registry dispatch (Python's
        // MainFrame.dispatch_shortcut): the frame's char hook
        // calls it with the text guard on; the player window
        // delegates to it with the guard off (Audit 8 M14). The
        // closure reads the live keymap, so edits made in the
        // shortcuts dialog apply as soon as it closes (the
        // dialog-close refresh below rebuilds the same map).
        let dispatch_accel: ShortcutDispatch = {
            let keymap_d = keymap.clone();
            let state_d = state.clone();
            let frame_d = frame;
            let search_d = search_box;
            let toggle_search_d = act_toggle_search.clone();
            let play_d = act_play.clone();
            std::rc::Rc::new(move |accel: &str, apply_text_guard: bool| -> bool {
                let cmd = keymap_d.borrow().get(accel).cloned();
                let Some(command) = cmd.as_deref() else {
                    return false;
                };
                // Text guard (Python _SHORTCUT_TEXT_GUARDED):
                // transport/filter keys defer to an editable
                // text field being edited.
                if apply_text_guard
                    && blindrss_core::shortcuts::text_guarded(command)
                    && state_d.borrow().search_focused
                {
                    return false;
                }
                match command {
                    "view.focus_search" => {
                        if !search_panel.is_shown() {
                            toggle_search_d();
                        }
                        search_d.set_focus();
                        true
                    }
                    // One smart route for feed / category / smart
                    // folder (Audit 8 G15): act_edit_selected
                    // already branches on the selection kind.
                    "feeds.edit_selected" => frame_d.process_menu_command(M_EDIT_SELECTED),
                    "tools.announce_version" => {
                        announce(
                            "general",
                            &format!("BlindRSS {}", env!("CARGO_PKG_VERSION")),
                        );
                        true
                    }
                    c if c.starts_with("player.") || c.starts_with("speed.") => {
                        if player::dispatch_command(c) {
                            true
                        } else if c == "player.play_pause" {
                            play_d();
                            true
                        } else {
                            false
                        }
                    }
                    c => shortcut_menu_id(c).is_some_and(|id| frame_d.process_menu_command(id)),
                }
            })
        };
        player::set_shortcut_delegate({
            let d = dispatch_accel.clone();
            std::rc::Rc::new(move |accel: &str| d(accel, false))
        });

        // Menu-highlight tracking for context-sensitive F1
        // (Python gui/help_context.py). wx delivers menu
        // open/highlight/close on the menu's owner — the frame
        // for the menu bar, the control for a context menu —
        // so all four owners feed one context, cleared when
        // the menu closes. On Windows no key event reaches the
        // app during a native menu at all, and the WM_HELP
        // subclass in hotkey.rs (which also knows WHICH
        // menu-bar menu is open and the shown labels) is the
        // route that fires; this wx tracking covers platforms
        // whose menu loop does deliver the key to the char
        // hook below. Read-only bookkeeping only: mutating a
        // menu inside its open event wedges the session.
        let menu_help: Rc<RefCell<blindrss_core::help_topics::MenuHelpContext>> =
            Rc::new(RefCell::new(Default::default()));
        {
            fn track_menu_help<W: WxEvtHandler>(
                owner: &W,
                context: &Rc<RefCell<blindrss_core::help_topics::MenuHelpContext>>,
                open_topic: &'static str,
            ) {
                let opened = context.clone();
                owner.bind_internal(EventType::MENU_OPEN, move |ev| {
                    ev.skip(true);
                    opened.borrow_mut().menu_opened(Some(open_topic));
                });
                let highlighted = context.clone();
                owner.bind_internal(EventType::MENU_HIGHLIGHT, move |ev| {
                    ev.skip(true);
                    // Fixed command ids are positive; wx auto
                    // ids (submenu titles, separators) are
                    // negative and name no command.
                    let id = ev.get_id();
                    highlighted
                        .borrow_mut()
                        .item_highlighted((id > 0).then_some(id), None);
                });
                let closed = context.clone();
                owner.bind_internal(EventType::MENU_CLOSE, move |ev| {
                    ev.skip(true);
                    closed.borrow_mut().menu_closed();
                });
            }
            track_menu_help(&frame, &menu_help, "main-window");
            track_menu_help(&tree, &menu_help, "context-menus");
            track_menu_help(&list, &menu_help, "context-menus");
            track_menu_help(&reader, &menu_help, "context-menus");
        }

        // Keyboard dispatch (PARITY 7.5): a frame-level char hook
        // resolves keys through the shortcut registry (defaults +
        // user overrides), exactly Python's model. Handled keys are
        // consumed; everything else skips through to the control.
        {
            let state_hook = state.clone();
            let keymap_hook = keymap.clone();
            let dispatch_hook = dispatch_accel.clone();
            let h_toggle_read = act_toggle_read.clone();
            let h_activate = act_activate.clone();
            let h_delete_articles = delete_articles.clone();
            let h_remove_feed = act_remove.clone();
            let h_delete_category = act_delete_category.clone();
            let h_find = act_find.clone();
            let h_find_next = act_find_next.clone();
            let h_find_prev = act_find_prev.clone();
            let f1_frame = frame;
            let f1_menu = menu_help.clone();
            let f1_language = language.clone();
            let f1_tree = tree.get_handle() as usize;
            let f1_list = list.get_handle() as usize;
            let f1_reader = reader.get_handle() as usize;
            let f1_search = search_box.get_handle() as usize;
            let f1_rich = rich_view.as_ref().as_ref().map(|w| w.get_handle() as usize);
            frame.bind_internal(EventType::CHAR_HOOK, move |ev| {
                let code = ev.get_key_code().unwrap_or(0);
                // One shared bridge forms the accelerator
                // (Python gui/shortcut_keys.py): Alt is a real
                // modifier, Cmd/Meta is distinct from Ctrl, and
                // named/navigation keys, numpad digits and
                // F13-F24 all resolve (Audit 8 S04).
                let mods = blindrss_core::shortcuts::KeyModifiers {
                    ctrl: ev.control_down(),
                    alt: ev.alt_down(),
                    shift: ev.shift_down(),
                    cmd: ev.meta_down(),
                };
                // Search is a separate native navigation panel. Bridge its
                // boundary explicitly so Alt+Tab restoration cannot trap focus.
                if search_leaves_panel(code, mods, search_box.has_focus(), search_btn.has_focus()) {
                    tree.set_focus();
                    ev.skip(false);
                    return;
                }
                // Rich view host fallback: when focus sits on the
                // WebView's own wx window rather than inside the
                // page, the in-page key bridge never sees F6 /
                // Escape, so the pane exits are owned here too.
                if f1_rich.is_some_and(|h| {
                    ev.get_event_object()
                        .is_some_and(|w| w.get_handle() as usize == h)
                }) && !(mods.ctrl || mods.alt || mods.cmd)
                {
                    let target = match (code, mods.shift) {
                        (345, true) => Some(false), // Shift+F6: tree
                        (345, false) | (27, false) => Some(true),
                        _ => None,
                    };
                    if let Some(to_list) = target {
                        if to_list {
                            list.set_focus();
                        } else {
                            tree.set_focus();
                        }
                        ev.skip(false);
                        return;
                    }
                }
                let accel = blindrss_core::shortcuts::event_accel(code, mods, true);
                // Context help for the control that has focus
                // (Python's help_topics resolution, main-window
                // subset: the registry's dialog/menu/command maps
                // ride along in core for the dialogs' own F1
                // keys) — but only when the binding-aware rule
                // says this press is a help press (Audit 8 S06):
                // the User Guide binding, or F1 while F1 itself
                // is unbound. A rebound F1 falls through and
                // dispatches its command below.
                if let Some(a) = &accel
                    && blindrss_core::shortcuts::help_key_action(a, &keymap_hook.borrow())
                        == blindrss_core::shortcuts::HelpKeyAction::ContextHelp
                {
                    let focused = ev
                        .get_event_object()
                        .map(|w| w.get_handle() as usize)
                        .unwrap_or(0);
                    // An open menu answers first (Python's
                    // resolution order): the highlighted
                    // command's section, else the menu's own.
                    // The context is cleared on menu close, so
                    // ordinary F1 still resolves the focused
                    // control below. On Windows the menu-mode
                    // flag is double-checked (Python's
                    // open_menu_topic guard): a missed close
                    // must never leave a stale command topic
                    // answering an ordinary F1, so outside
                    // menu mode the tracked context is cleared
                    // instead of consulted. Off Windows there
                    // is no such flag and the wx close events
                    // are the only guard.
                    let menu_topic =
                        if cfg!(target_os = "windows") && !crate::hotkey::in_native_menu_mode() {
                            f1_menu.borrow_mut().menu_closed();
                            None
                        } else {
                            f1_menu.borrow().resolve(None, None, topic_for_menu_id)
                        };
                    let topic = if let Some(topic) = menu_topic {
                        topic
                    } else if focused == f1_tree {
                        "feed-tree"
                    } else if focused == f1_list {
                        "article-list"
                    } else if focused == f1_reader {
                        "reading-pane"
                    } else if focused == f1_search {
                        "search-field"
                    } else {
                        "main-window"
                    };
                    help::show_help_topic(&f1_frame, &f1_language, Some(topic));
                    ev.skip(false);
                    return;
                }
                // Enter in the article list activates the
                // article (play media / open in browser — the
                // on_item_activated binding covers the mouse
                // double-click; this covers the keyboard, and
                // vetoing the key keeps wx from also firing
                // ITEM_ACTIVATED for it).
                if code == 13 && !mods.any() {
                    let cfg =
                        blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                    if reader.has_focus()
                        && cfg.get_bool("article_structure_links", false)
                        && open_reader_link(&reader, &frame)
                    {
                        ev.skip(false);
                        return;
                    }
                    let in_list = {
                        let st = state_hook.borrow();
                        st.focus_list && !st.search_focused
                    };
                    if in_list {
                        h_activate();
                        ev.skip(false);
                    } else {
                        ev.skip(true);
                    }
                    return;
                }
                // Plain Backspace in the article list toggles
                // read state (Python's binding); elsewhere it is
                // ordinary editing/navigation.
                if code == 8 && !mods.any() {
                    let in_list = {
                        let st = state_hook.borrow();
                        st.focus_list && !st.search_focused
                    };
                    if in_list {
                        h_toggle_read();
                        ev.skip(false);
                    } else {
                        ev.skip(true);
                    }
                    return;
                }
                // Delete (Python's _is_delete_key: Delete, keypad
                // Delete, keypad decimal). Article list: delete
                // the selection with the menu's confirmation,
                // Shift+Delete without. Feed tree: remove the
                // selected feed or category, each through its
                // menu action and dialog. Anywhere else (search
                // box, reader) the key is the control's own.
                if matches!(code, 127 | 385 | 391) && !(mods.ctrl || mods.alt || mods.cmd) {
                    let focused = ev
                        .get_event_object()
                        .map(|w| w.get_handle() as usize)
                        .unwrap_or(0);
                    // selected_feed also names categories ("cat:...") and
                    // views ("smart:7", favorites...): only a real feed
                    // row removes a feed.
                    let (in_list, feed_selected, category_selected) = {
                        let st = state_hook.borrow();
                        let category = selected_category(&st).is_some();
                        let feed = !category
                            && st
                                .selected_feed
                                .as_deref()
                                .is_some_and(|id| st.feeds.iter().any(|f| f.id == id));
                        (
                            st.focus_list && !st.search_focused && focused != f1_tree,
                            feed,
                            category,
                        )
                    };
                    if in_list {
                        h_delete_articles(!mods.shift);
                        ev.skip(false);
                        return;
                    }
                    if focused == f1_tree && !mods.shift {
                        if feed_selected {
                            h_remove_feed();
                        } else if category_selected {
                            h_delete_category();
                        }
                        ev.skip(false);
                        return;
                    }
                    ev.skip(true);
                    return;
                }
                // Media arrows (Python's main-frame key
                // handler): Ctrl-only+Arrow drives the player
                // from the main window — Up/Down volume,
                // Left/Right seek — unless a text control or
                // the rich view has focus, where the key
                // belongs to the control (the reader's own
                // Ctrl+Arrow behavior included). These keys
                // are not registry bindings in either app:
                // Python routes them in this handler, and the
                // port's hook never did, so they did nothing.
                // macOS Alt is NOT accepted here (Python's
                // main-frame block requires ControlDown; the
                // Alt variant lives in the player window's
                // own handler).
                if let Some(action) =
                    blindrss_core::shortcuts::media_arrow_action(false, mods, code)
                {
                    let focused = ev
                        .get_event_object()
                        .map(|w| w.get_handle() as usize)
                        .unwrap_or(0);
                    let on_text = focused == f1_reader
                        || focused == f1_search
                        || f1_rich.is_some_and(|h| h == focused);
                    if on_text {
                        ev.skip(true);
                        return;
                    }
                    let command = match action {
                        "seek_back" => "player.rewind",
                        "seek_forward" => "player.forward",
                        "seek_start" => "player.seek_start",
                        "volume_up" => "player.volume_up",
                        _ => "player.volume_down",
                    };
                    // Seek needs media loaded (Python's
                    // has_media_loaded check); volume applies
                    // whenever a player session exists.
                    if matches!(action, "seek_back" | "seek_forward" | "seek_start")
                        && !player::progress_snapshot().has_media
                    {
                        ev.skip(true);
                        return;
                    }
                    if player::dispatch_command(command) {
                        ev.skip(false);
                        return;
                    }
                    // No live player session: fall through to
                    // the registry dispatch, as Python's
                    // handler does when no player window exists.
                }
                // No accelerator (plain typing/navigation, or a
                // key outside the bridge): leave it to the
                // focused control.
                let Some(accel) = accel else {
                    ev.skip(true);
                    return;
                };
                // Find pair: reader-local, not registry commands.
                // Only the article text owns them; elsewhere (tree,
                // list, search box) they fall through untouched.
                let on_reader = ev
                    .get_event_object()
                    .is_some_and(|w| w.get_handle() as usize == f1_reader);
                if !on_reader && matches!(accel.as_str(), "Ctrl+F" | "F3" | "Ctrl+G" | "Shift+F3") {
                    ev.skip(true);
                    return;
                }
                if accel == "Ctrl+F" {
                    h_find();
                    ev.skip(false);
                    return;
                }
                if accel == "F3" || accel == "Ctrl+G" {
                    h_find_next();
                    ev.skip(false);
                    return;
                }
                if accel == "Shift+F3" {
                    h_find_prev();
                    ev.skip(false);
                    return;
                }
                let handled = dispatch_hook(&accel, true);
                ev.skip(!handled);
            });
        }

        // Background watcher (Python's 45-second cookie-import
        // tick): first pass at startup, then every 45 seconds,
        // never overlapping itself.
        let watcher_in_flight = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        {
            let flag = watcher_in_flight.clone();
            let tx0 = tx.clone();
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            std::thread::spawn(move || {
                run_watcher_once(&tx0);
                flag.store(false, std::sync::atomic::Ordering::SeqCst);
            });
        }
        let watch_timer = Box::leak(Box::new(Timer::new(&frame)));
        let tx_watch = tx.clone();
        watch_timer.on_tick(move |_| {
            if watcher_in_flight.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            let flag = watcher_in_flight.clone();
            let tx2 = tx_watch.clone();
            std::thread::spawn(move || {
                run_watcher_once(&tx2);
                flag.store(false, std::sync::atomic::Ordering::SeqCst);
            });
        });
        watch_timer.start(45_000, false);

        let timer = Box::leak(Box::new(Timer::new(&frame)));
        let tray_menu_tick = tray_menu.clone();
        #[cfg(target_os = "linux")]
        let linux_tray_tick = linux_tray.clone();
        #[cfg(target_os = "linux")]
        let tray_refresh_tick = tray_refresh_slot.clone();
        #[cfg(target_os = "linux")]
        let tray_play_tick = tray_play_slot.clone();
        #[cfg(target_os = "linux")]
        let quit_tick = quit_flag.clone();
        let notification_center_tick = notification_center.clone();
        let tray_unread_last = Rc::new(std::cell::Cell::new(tray_unread0));
        let tray_split_last = Rc::new(std::cell::Cell::new(tray_split0));
        let tray_unread_ticks = std::cell::Cell::new(0u32);
        let search_tick = search_box;
        let state_tick = state.clone();
        let frame_tick = frame;
        let rich_view_tick = rich_view.clone();
        let rx_tick = rx.clone();
        let tx_tick = tx.clone();
        let auto_ft_tick = act_fulltext.clone();
        let language_tick = language.clone();
        timer.on_tick(move |_| {
            // Linux tray (StatusNotifierItem): run what the panel asked
            // for, exactly as the wx tray menu handlers do.
            #[cfg(target_os = "linux")]
            if let Some(lt) = &linux_tray_tick {
                while let Ok(command) = lt.commands.try_recv() {
                    match command {
                        linux_tray::TrayCommand::Show => {
                            frame_tick.iconize(false);
                            frame_tick.show(true);
                            frame_tick.raise();
                        }
                        linux_tray::TrayCommand::Refresh => {
                            if let Some(action) = tray_refresh_tick.borrow().as_ref() {
                                action();
                            }
                        }
                        linux_tray::TrayCommand::PlayerToggle => {
                            player::dispatch_command("player.show_hide");
                        }
                        linux_tray::TrayCommand::PlayPause => {
                            if !player::dispatch_command("player.play_pause")
                                && let Some(action) = tray_play_tick.borrow().as_ref()
                            {
                                action();
                            }
                        }
                        linux_tray::TrayCommand::Stop => {
                            player::dispatch_command("player.stop");
                        }
                        linux_tray::TrayCommand::Rewind => {
                            player::dispatch_command("player.rewind");
                        }
                        linux_tray::TrayCommand::Forward => {
                            player::dispatch_command("player.forward");
                        }
                        linux_tray::TrayCommand::VolumeUp => {
                            player::dispatch_command("player.volume_up");
                        }
                        linux_tray::TrayCommand::VolumeDown => {
                            player::dispatch_command("player.volume_down");
                        }
                        linux_tray::TrayCommand::Exit => {
                            quit_tick.set(true);
                            frame_tick.close(true);
                        }
                    }
                }
            }
            // Deferred half of the Alt+Tab focus restore (see
            // hotkey.rs PENDING_FRAME): wx can settle its default
            // tree focus after the subclass's immediate restore,
            // so re-assert the remembered descendant once the
            // activation has settled. A no-op without a pending
            // activation or when the window is not foreground.
            let _ = hotkey::consume_activation_restore();
            if frame_tick.is_shown() && frame_tick.is_iconized() {
                let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                if cfg.get_bool("minimize_to_tray", true) {
                    frame_tick.show(false);
                }
            }
            // Coalesced tree refill (see the tree selection
            // handler): fill once for the landed-on node.
            {
                let mut st = state_tick.borrow_mut();
                if st.refill_pending {
                    st.refill_pending = false;
                    refill_articles(&mut st, &list);
                }
            }
            // Live playback status (Audit 8 M15, Python's
            // `_on_player_progress`): the player publishes a
            // plain-data snapshot on its own tick; this poll
            // mirrors it into status field 2 and into the
            // playing row's annotation. set_status_text only —
            // focus never moves and nothing is forced into
            // speech.
            {
                let snap = player::progress_snapshot();
                let text = blindrss_core::playback::live_status_text(&snap);
                let mut st = state_tick.borrow_mut();
                if st.live_status_shown != text {
                    st.live_status_shown = text.clone();
                    frame_tick.set_status_text(&text, 2);
                }
                if snap.has_media {
                    // Merge the live position into the
                    // annotation cache (Python merges under
                    // the article key and the media URL key;
                    // an existing entry's completed flag
                    // survives, its duration is the fallback
                    // while the snapshot has none).
                    fn merge_live(
                        states: &mut std::collections::HashMap<
                            String,
                            blindrss_core::PlaybackState,
                        >,
                        key: String,
                        snap: &blindrss_core::playback::PlaybackSnapshot,
                    ) {
                        let entry = states.entry(key).or_insert_with(|| {
                            blindrss_core::PlaybackState {
                                position_ms: 0,
                                duration_ms: None,
                                completed: false,
                                seek_supported: None,
                                title: None,
                            }
                        });
                        entry.position_ms = snap.position_ms;
                        if snap.duration_ms > 0 {
                            entry.duration_ms = Some(snap.duration_ms);
                        }
                    }
                    merge_live(
                        &mut st.row_annotations.states,
                        blindrss_core::playback::playback_id(&snap.article_id),
                        &snap,
                    );
                    if !snap.media_url.is_empty() {
                        merge_live(
                            &mut st.row_annotations.states,
                            snap.media_url.clone(),
                            &snap,
                        );
                    }
                    if let Some(idx) =
                        st.articles.iter().position(|a| a.id == snap.article_id)
                    {
                        let (title, media) = {
                            let a = &st.articles[idx];
                            (
                                st.row_annotations.title_for(a),
                                st.row_annotations.media_for(a),
                            )
                        };
                        if list_cell(&st, idx, 0) != title {
                            if title_write_deferred(st.selected_article, idx) {
                                // Python defers rewriting the
                                // selected row's title: NVDA
                                // would re-read the whole row.
                                st.deferred_title_row = Some(idx);
                            } else {
                                list_set_cell(&st, &list, idx, 0, &title);
                                if st.deferred_title_row == Some(idx) {
                                    st.deferred_title_row = None;
                                }
                            }
                        }
                        if let Some(mcol) = st.media_column
                            && list_cell(&st, idx, mcol) != media
                        {
                            list_set_cell(&st, &list, idx, mcol, &media);
                        }
                    }
                }
            }
            // Only the landed-on rich article starts a worker; cache hits need
            // no network and obsolete results cannot replace this selection.
            if let Some(view) = rich_view_tick.as_ref() {
                let mut st = state_tick.borrow_mut();
                let article = st.selected_article.and_then(|i| st.articles.get(i).cloned());
                if !view.is_shown() || article.is_none() {
                    st.rich_reader.cancel_selection();
                } else if let Some(article) = article
                    && let Some(work) = st.rich_reader.take_ready(std::time::Instant::now())
                {
                    let request = match &work {
                        blindrss_core::reader_cache::RichLoad::Cached(request, _)
                        | blindrss_core::reader_cache::RichLoad::Fetch(request) => request,
                    };
                    if request.is_current(st.reader_generation, &article.id, &article.url)
                        && request.key == rich_cache_key(&article)
                    {
                        match work {
                            blindrss_core::reader_cache::RichLoad::Cached(_, html) => {
                                view.render(&html, &article.url);
                                frame_tick.set_status_text(&t("Rich HTML retrieved from cache"), 0);
                            }
                            blindrss_core::reader_cache::RichLoad::Fetch(request) => {
                                spawn_rich_fetch(&tx_tick, request, &article);
                            }
                        }
                    } else {
                        st.rich_reader.finish(request, None);
                        st.rich_reader.cancel_selection();
                    }
                }
            }
            // Automatic full-text load (Audit 8 G02): a
            // schedule set by selection or reader focus fires
            // once when due, through the Read Full Text
            // action so every guard in it applies. A schedule
            // whose generation moved on is cancelled silently.
            {
                let fire = {
                    let mut st = state_tick.borrow_mut();
                    match st.auto_load {
                        Some((generation, due)) if generation == st.reader_generation => {
                            if std::time::Instant::now() >= due {
                                st.auto_load = None;
                                true
                            } else {
                                false
                            }
                        }
                        Some(_) => {
                            st.auto_load = None;
                            false
                        }
                        None => false,
                    }
                };
                if fire {
                    auto_ft_tick();
                }
            }
            // Tray "Unread: {count}" label (Batch 41a): refresh
            // when the total changes. The COUNT(*) costs ~1 ms on
            // a 30k-article database, which every 150 ms tick was
            // most of the idle CPU; ~2 s staleness on a tray label
            // nobody reads mid-tick is free.
            let unread_ticks = tray_unread_ticks.get().wrapping_add(1);
            tray_unread_ticks.set(unread_ticks);
            if unread_ticks % 14 == 1 {
                let total = state_tick
                    .borrow()
                    .db
                    .as_ref()
                    .and_then(|db| db.unread_count(None).ok())
                    .unwrap_or(0);
                if tray_unread_last.get() != total {
                    tray_unread_last.set(total);
                    #[cfg(target_os = "linux")]
                    if let Some(lt) = &linux_tray_tick {
                        lt.set_unread(total as i64);
                    }
                    #[cfg(not(target_os = "linux"))]
                    if let Some(item) = tray_menu_tick.borrow().find_item(TRAY_UNREAD) {
                        item.set_label(&format!("Unread: {total}"));
                    }
                    #[cfg(target_os = "linux")]
                    if linux_tray_tick.is_none()
                        && let Some(item) = tray_menu_tick.borrow().find_item(TRAY_UNREAD)
                    {
                        item.set_label(&format!("Unread: {total}"));
                    }
                }
                // Tray tooltip split (Forgejo #2): same ~2 s
                // cadence; re-set the icon only when the
                // split actually changed.
                let split = state_tick
                    .borrow()
                    .db
                    .as_ref()
                    .and_then(|db| db.unread_split().ok())
                    .unwrap_or((0, 0));
                if tray_split_last.get() != split {
                    tray_split_last.set(split);
                    #[cfg(target_os = "linux")]
                    if let Some(lt) = &linux_tray_tick {
                        lt.set_tooltip(blindrss_core::notify::tray_tooltip(
                            split.0, split.1,
                        ));
                    }
                    #[cfg(not(target_os = "linux"))]
                    if let Some(bmp) = tray_icon_bitmap() {
                        tray.set_icon(
                            &bmp,
                            &blindrss_core::notify::tray_tooltip(split.0, split.1),
                        );
                    }
                    #[cfg(target_os = "linux")]
                    if linux_tray_tick.is_none()
                        && let Some(bmp) = tray_icon_bitmap()
                    {
                        tray.set_icon(
                            &bmp,
                            &blindrss_core::notify::tray_tooltip(split.0, split.1),
                        );
                    }
                }
            }
            let mut finished = false;
            // Feeds that finished this tick: (feed id, rows
            // stored). The live update below refreshes the
            // tree and the article list from them.
            let mut incremental_feeds: Vec<(String, usize)> = Vec::new();
            loop {
                let msg = rx_tick.borrow().try_recv();
                match msg {
                    Ok(RefreshMsg::FeedDone(path, feed, Ok(outcome))) => {
                        let mut st = state_tick.borrow_mut();
                        if path != st.store_path {
                            continue;
                        }
                        // The worker already stored through its
                        // own connection (Audit 8 D22); the count
                        // that reaches the status line and
                        // notifications is Python's new_items:
                        // rule-removed and notification-suppressed
                        // articles do not count (Audit 8 D13).
                        st.refresh_new_total += outcome.notify_count;
                        incremental_feeds.push((feed.id.clone(), outcome.inserted));
                        if outcome.notify_count > 0 {
                            st.refresh_new.push(blindrss_core::notify::FeedBatch {
                                feed_id: feed.id.clone(),
                                feed_title: feed.title.clone(),
                                // Python records at most 500
                                // notification summaries per
                                // feed (`_record_new_article`);
                                // the count above is uncapped,
                                // as Python's new_items is.
                                articles: outcome
                                    .new_articles
                                    .iter()
                                    .take(500)
                                    .map(blindrss_core::notify::NewArticleNote::from)
                                    .collect(),
                                generic_count: 0,
                                resolved: Vec::new(),
                            });
                        }
                        // Python's per-feed progress status
                        // (_set_feed_activity_status, Brandon's
                        // report 2026-11-08): count distinct
                        // feeds as they finish so the status
                        // line says how far the refresh has got
                        // and, without a batch total, which feed
                        // was just checked.
                        st.refresh_seen.insert(feed.id.clone());
                        let done = st.refresh_seen.len();
                        let total = st.refresh_total.max(done);
                        if total > 0 {
                            frame_tick.set_status_text(
                                &t("Checked {done} out of {total}").replace("{done}", &done.to_string()).replace("{total}", &total.to_string()),
                                0,
                            );
                        } else {
                            frame_tick.set_status_text(&t("Checked: {title}").replace("{title}", &feed.title.to_string()), 0);
                        }
                    }
                    Ok(RefreshMsg::FeedDone(path, feed, Err(_e))) => {
                        let mut st = state_tick.borrow_mut();
                        if path != st.store_path {
                            continue;
                        }
                        st.refresh_failed = true;
                        // Python's wording for a failed check
                        // (_set_feed_activity_status); the raw
                        // error still lands in Feed Errors.
                        st.refresh_seen.insert(feed.id.clone());
                        let done = st.refresh_seen.len();
                        let total = st.refresh_total.max(done);
                        if total > 0 {
                            frame_tick.set_status_text(
                                &t("Error checking: {title} ({done} out of {total})").replace("{title}", &feed.title.to_string()).replace("{done}", &done.to_string()).replace("{total}", &total.to_string()),
                                0,
                            );
                        } else {
                            frame_tick.set_status_text(
                                &t("Error checking: {title}").replace("{title}", &feed.title.to_string()),
                                0,
                            );
                        }
                    }
                    Ok(RefreshMsg::Added(_url, Ok(feed), _add_category)) => {
                        let mut st = state_tick.borrow_mut();
                        let title = feed.title.clone();
                        if let Some(current) = st.feeds.iter_mut().find(|f| f.id == feed.id) {
                            *current = feed;
                        } else {
                            st.feeds.push(feed);
                        }
                        rebuild_tree(&mut st, &tree);
                        refill_articles(&mut st, &list);
                        frame_tick.set_status_text(&t("Added {title}").replace("{title}", &title.to_string()), 0);
                    }
                    Ok(RefreshMsg::Added(url, Err(e), _)) => {
                        frame_tick.set_status_text(&t("Could not add {url}: {e}").replace("{url}", &url.to_string()).replace("{e}", &e.to_string()), 0);
                    }
                    Ok(RefreshMsg::ActivateWindow) => {
                        frame_tick.show(true);
                        frame_tick.raise();
                    }
                    Ok(RefreshMsg::StatusNote(note)) => {
                        frame_tick.set_status_text(&note, 0);
                    }
                    Ok(RefreshMsg::ToggleWindow) => {
                        // Global show/hide hotkey (Windows): hide
                        // to the tray when this window is in front,
                        // otherwise bring it forward and take the
                        // foreground the hotkey press grants.
                        #[cfg(target_os = "windows")]
                        {
                            let hwnd = frame_tick.get_handle() as isize;
                            if frame_tick.is_shown()
                                && !frame_tick.is_iconized()
                                && hotkey::foreground_is(hwnd)
                            {
                                frame_tick.show(false);
                            } else {
                                if frame_tick.is_iconized() {
                                    frame_tick.iconize(false);
                                }
                                frame_tick.show(true);
                                frame_tick.raise();
                                hotkey::set_foreground(hwnd);
                            }
                        }
                    }
                    Ok(RefreshMsg::MenuHelp {
                        context,
                        named_id,
                        named_label,
                    }) => {
                        // F1 in a native Windows menu: the
                        // highlighted command's section, else
                        // the open menu's own (Python
                        // help_context.resolve_topic). The menu
                        // was cancelled by the subclass before
                        // this was queued, so the dialog takes
                        // focus normally. A press Windows
                        // delivered as a menu help request
                        // always opens the guide: if tracking
                        // missed the whole session, the generic
                        // guide answers instead of swallowing
                        // the F1 silently.
                        let topic = context
                            .resolve(named_id, named_label.as_deref(), topic_for_menu_id)
                            .unwrap_or(blindrss_core::help_topics::DEFAULT_TOPIC);
                        help::show_help_topic(&frame_tick, &language_tick, Some(topic));
                    }
                    Ok(RefreshMsg::DepsMissing(missing)) => {
                        // Missing tools resolve automatically —
                        // no prompt (Brandon's order): yt-dlp via
                        // the managed download, ffmpeg/ffprobe via
                        // dependency::install_ffmpeg. Progress and
                        // outcomes land in the status bar through
                        // YtdlpUpdated / FfmpegInstalled.
                        frame_tick.set_status_text(
                            &t("Installing missing tools: {tools}...").replace("{tools}", &missing.join(", ").to_string()),
                            0,
                        );
                        if missing.iter().any(|n| n == "yt-dlp") {
                            let tx = tx_tick.clone();
                            std::thread::spawn(move || {
                                let _ = tx.send(RefreshMsg::YtdlpUpdated(
                                    blindrss_core::dependency::update_ytdlp(&data_dir()),
                                ));
                            });
                        }
                        if missing.iter().any(|n| n == "ffmpeg" || n == "ffprobe") {
                            let tx = tx_tick.clone();
                            std::thread::spawn(move || {
                                let _ = tx.send(RefreshMsg::FfmpegInstalled(
                                    blindrss_core::dependency::install_ffmpeg(&data_dir()),
                                ));
                            });
                        }
                    }
                    Ok(RefreshMsg::FfmpegInstalled(result)) => match result {
                        Ok(bin_dir) => {
                            // SAFETY: UI thread, same trade-off
                            // as apply_http_config's env writes.
                            // PATH first so the finders below (and
                            // yt-dlp later) see the managed pair.
                            unsafe {
                                let sep = if cfg!(windows) { ";" } else { ":" };
                                let cur = std::env::var("PATH").unwrap_or_default();
                                let bd = bin_dir.to_string_lossy().to_string();
                                if !cur.split(sep).any(|d| d == bd) {
                                    std::env::set_var("PATH", format!("{bd}{sep}{cur}"));
                                }
                                if let Some(f) = blindrss_core::silence::find_ffmpeg() {
                                    std::env::set_var("BLINDRSS_FFMPEG", &f);
                                }
                                if let Some(p) = blindrss_core::dependency::find_ffprobe() {
                                    std::env::set_var("BLINDRSS_FFPROBE", &p);
                                }
                            }
                            frame_tick.set_status_text(
                                &t("ffmpeg and ffprobe installed: {path}").replace("{path}", &bin_dir.display().to_string()),
                                0,
                            );
                            announce("general", &t("ffmpeg installed"));
                        }
                        Err(e) => frame_tick.set_status_text(&t("ffmpeg install: {e}").replace("{e}", &e.to_string()), 0),
                    },
                    Ok(RefreshMsg::YtdlpUpdated(result)) => match result {
                        Ok(path) => {
                            // SAFETY: UI thread, same trade-off
                            // as apply_http_config's env writes.
                            unsafe {
                                std::env::set_var("BLINDRSS_YTDLP", &path);
                            }
                            frame_tick.set_status_text(
                                &t("yt-dlp installed: {path}").replace("{path}", &path.display().to_string()),
                                0,
                            );
                            announce("general", &t("yt-dlp installed"));
                        }
                        // The core error strings are complete
                        // ("yt-dlp download: ...", "install:
                        // ..."); prefixing here doubled them
                        // on the status line.
                        Err(e) => frame_tick.set_status_text(&e, 0),
                    },
                    Ok(RefreshMsg::Translated(request, result)) => {
                        // Audit 8 O08: a late translation applies
                        // only to the article, generation and
                        // variant it was requested under. A
                        // delayed A result after selecting B —
                        // or after an account, provider,
                        // language or model change — is dropped,
                        // never written over the current article.
                        let cfg =
                            blindrss_core::config::Config::load(&config_path())
                                .unwrap_or_default();
                        let current_variant = translation_variant(&cfg);
                        let (selected, current) = {
                            let st = state_tick.borrow();
                            let selected = st
                                .selected_article
                                .and_then(|i| st.articles.get(i))
                                .cloned();
                            let current = selected.as_ref().is_some_and(|a| {
                                request.is_current(st.reader_generation, &a.id, &current_variant)
                            });
                            (selected, current)
                        };
                        if current && let Some(article) = selected {
                            match result {
                                Ok(text) => {
                                    set_reader_text(
                                        &reader,
                                        &mut state_tick.borrow_mut().reader_place,
                                        &fulltext_reader_text(
                                            &article.title,
                                            article.author.as_deref().unwrap_or(""),
                                            &text,
                                        ),
                                    );
                                    frame_tick.set_status_text(&t("Article translated"), 0);
                                    // The rich document is an
                                    // output too: refresh it so
                                    // toggling modes stays
                                    // truthful.
                                    if cfg.get_bool("full_text_rich_view", false)
                                        && let Some(view) = rich_view_tick.as_ref()
                                    {
                                        request_rich_article(&mut state_tick.borrow_mut(), &frame_tick, view, &article);
                                    }
                                }
                                Err(e) => {
                                    frame_tick.set_status_text(&t("Translate: {e}").replace("{e}", &e.to_string()), 0)
                                }
                            }
                        }
                    }
                    Ok(RefreshMsg::ProviderAction(result)) => {
                        // Hosted sync completion ("163 feeds, 8 new
                        // article(s)"). Same tree gate + focus guard as
                        // the local AllDone path: the unconditional
                        // rebuild here threw a reader-pane user into
                        // the feed tree (NVDA log, 2026-11-10).
                        let focused = focused_surface(&tree, &list, &reader, &search_tick);
                        let mut st = state_tick.borrow_mut();
                        st.refreshing = false;
                        st.last_refresh_end = Some(std::time::Instant::now());
                        st.feeds = st
                            .db
                            .as_ref()
                            .and_then(|db| db.feeds().ok())
                            .unwrap_or_default();
                        refresh_tree_gate(&mut st, &tree);
                        refill_articles(&mut st, &list);
                        drop(st);
                        restore_surface(focused, &tree, &list, &reader, &search_tick);
                        match result {
                            Ok(msg) => {
                                frame_tick.set_status_text(&msg, 0);
                                announce("general", &msg);
                                refresh_side_effects(&tray, &frame_tick, &[], false, &notification_center_tick);
                            }
                            Err(e) => frame_tick.set_status_text(&t("Provider: {e}").replace("{e}", &e.to_string()), 0),
                        }
                    }
                    Ok(RefreshMsg::TakeoutParsed(result)) => {
                        // Python's `_show_youtube_takeout_options`:
                        // source groups, then the destination
                        // category, then the import worker.
                        match result {
                            Err(e) => {
                                let md = MessageDialog::builder(
                                    &frame_tick,
                                    &e,
                                    "Import YouTube Takeout",
                                )
                                .with_style(
                                    MessageDialogStyle::OK | MessageDialogStyle::IconError,
                                )
                                .build();
                                md.show_modal();
                            }
                            Ok((import, categories)) => {
                                if let Some(sources) =
                                    dialogs::select_takeout_sources(&frame_tick, &import)
                                {
                                    if sources.is_empty() {
                                        let md = MessageDialog::builder(
                                            &frame_tick,
                                            "Select at least one item type to import.",
                                            "Import YouTube Takeout",
                                        )
                                        .with_style(
                                            MessageDialogStyle::OK
                                                | MessageDialogStyle::IconInformation,
                                        )
                                        .build();
                                        md.show_modal();
                                    } else {
                                        let source_refs: Vec<&str> =
                                            sources.iter().map(|s| s.as_str()).collect();
                                        let selected = import.selected(&source_refs);
                                        if selected.feeds.is_empty() {
                                            let md = MessageDialog::builder(
                                                &frame_tick,
                                                "No subscribable items were selected.",
                                                "Import YouTube Takeout",
                                            )
                                            .with_style(
                                                MessageDialogStyle::OK
                                                    | MessageDialogStyle::IconInformation,
                                            )
                                            .build();
                                            md.show_modal();
                                        } else if let Some(category) =
                                            dialogs::choose_takeout_category(
                                                &frame_tick,
                                                &categories,
                                            )
                                        {
                                            frame_tick.set_status_text(
                                                &t("Importing YouTube Takeout..."),
                                                0,
                                            );
                                            let tx = tx_tick.clone();
                                            std::thread::spawn(move || {
                                                let result = (|| -> Result<TakeoutReport, String> {
                                                    let cfg = blindrss_core::config::Config::load(
                                                        &config_path(),
                                                    )
                                                    .unwrap_or_default();
                                                    let provider =
                                                        blindrss_core::provider::get_provider(
                                                            &cfg,
                                                            db_path(),
                                                        );
                                                    let before: std::collections::HashSet<
                                                        String,
                                                    > = provider
                                                        .feeds()?
                                                        .iter()
                                                        .map(|f| f.id.clone())
                                                        .collect();
                                                    let temp = std::env::temp_dir().join(format!(
                                                        "blindrss-takeout-{}-{}.opml",
                                                        std::process::id(),
                                                        std::time::SystemTime::now()
                                                            .duration_since(
                                                                std::time::UNIX_EPOCH
                                                            )
                                                            .map(|d| d.as_nanos())
                                                            .unwrap_or(0)
                                                    ));
                                                    std::fs::write(&temp, selected.to_opml())
                                                        .map_err(|e| {
                                                            format!(
                                                                "Could not write temporary OPML: {e}"
                                                            )
                                                        })?;
                                                    let imported = provider
                                                        .import_opml(&temp, Some(&category));
                                                    let _ = std::fs::remove_file(&temp);
                                                    imported?;
                                                    let after = provider.feeds()?;
                                                    let new_feeds = after
                                                        .iter()
                                                        .filter(|f| !before.contains(&f.id))
                                                        .count();
                                                    Ok(TakeoutReport {
                                                        new_feeds,
                                                        subscriptions: selected.subscriptions,
                                                        history: selected.history_channels,
                                                        owned: selected.owner_channels,
                                                        playlists: selected.playlists,
                                                    })
                                                })();
                                                let _ =
                                                    tx.send(RefreshMsg::TakeoutImported(result));
                                            });
                                        }
                                    }
                                }
                                restore_focus(&state_tick.borrow(), &tree, &list);
                            }
                        }
                    }
                    Ok(RefreshMsg::TakeoutImported(result)) => {
                        // Python's `_post_import_youtube_takeout`:
                        // refresh the tree, then the completion
                        // (or error) message.
                        {
                            let mut st = state_tick.borrow_mut();
                            st.feeds = st
                                .db
                                .as_ref()
                                .and_then(|db| db.feeds().ok())
                                .unwrap_or_default();
                            rebuild_tree(&mut st, &tree);
                            refill_articles(&mut st, &list);
                        }
                        match result {
                            Ok(report) => {
                                let text = format!(
                                    "YouTube Takeout import complete.\n\nNew subscriptions: {}\nSubscription channels: {}\nWatch-history channels: {}\nOwned channels: {}\nPlaylists: {}\n\nThe imported feeds will update during normal background refreshes.",
                                    report.new_feeds,
                                    report.subscriptions,
                                    report.history,
                                    report.owned,
                                    report.playlists
                                );
                                frame_tick
                                    .set_status_text(&t("YouTube Takeout import complete."), 0);
                                let md = MessageDialog::builder(
                                    &frame_tick,
                                    &text,
                                    "Import YouTube Takeout",
                                )
                                .with_style(
                                    MessageDialogStyle::OK | MessageDialogStyle::IconInformation,
                                )
                                .build();
                                md.show_modal();
                            }
                            Err(e) => {
                                let md = MessageDialog::builder(
                                    &frame_tick,
                                    &e,
                                    "Import YouTube Takeout",
                                )
                                .with_style(
                                    MessageDialogStyle::OK | MessageDialogStyle::IconError,
                                )
                                .build();
                                md.show_modal();
                            }
                        }
                        restore_focus(&state_tick.borrow(), &tree, &list);
                    }
                    Ok(RefreshMsg::DetectedPageFeeds(result)) => {
                        // Python's `_present_detected_page_feeds`
                        // (Audit 8 F10): none -> message, one ->
                        // Add Feed prefilled with it, many -> a
                        // picker feeding the same Add Feed flow.
                        match result {
                            Ok(feeds) if feeds.is_empty() => {
                                let md = MessageDialog::builder(
                                    &frame_tick,
                                    "No feeds detected on this page.",
                                    "Detect Feeds on Page",
                                )
                                .build();
                                md.show_modal();
                            }
                            Ok(feeds) => {
                                let chosen = if feeds.len() == 1 {
                                    Some(feeds[0].url.clone())
                                } else {
                                    dialogs::show_detected_feed_choice(&frame_tick, &feeds)
                                };
                                if let Some(url) = chosen {
                                    let categories: Vec<String> = {
                                        let st = state_tick.borrow();
                                        let mut v = vec![String::new()];
                                        if let Some(db) = st.db.as_ref()
                                            && let Ok(cats) = db.categories()
                                        {
                                            v.extend(cats.into_iter().map(|c| c.title));
                                        }
                                        v
                                    };
                                    if let Some((url, category)) = dialogs::show_add_feed(
                                        &frame_tick,
                                        &categories,
                                        &url,
                                    ) {
                                        let url = url.trim().to_string();
                                        if !url.is_empty() {
                                            let duplicate = {
                                                let st = state_tick.borrow();
                                                category.trim().is_empty()
                                                    && st.feeds.iter().any(|f| f.url == url)
                                            };
                                            if duplicate {
                                                frame_tick.set_status_text(
                                                    &t("That feed is already subscribed"),
                                                    0,
                                                );
                                            } else {
                                                frame_tick.set_status_text(
                                                    &t("Adding {url}...").replace("{url}", &url.to_string()),
                                                    0,
                                                );
                                                spawn_subscribe(
                                                    &tx_tick,
                                                    &url,
                                                    Some(category),
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                            Err(e) => {
                                // Python's two messages: the
                                // challenge guidance (Import Site
                                // Cookies) or the generic failure.
                                let message = if e.is_challenge {
                                    "BlindRSS could not complete this site's browser verification page automatically.\n\nYou can still open the site in your web browser, export its cookies with a cookies.txt extension, then use Tools > Import Site Cookies."
                                } else {
                                    "Unable to retrieve the page."
                                };
                                let md = MessageDialog::builder(
                                    &frame_tick,
                                    message,
                                    "Detect Feeds on Page",
                                )
                                .build();
                                md.show_modal();
                                frame_tick.set_status_text(
                                    &t("Detect Feeds on Page: {message}").replace("{message}", &e.message.to_string()),
                                    0,
                                );
                            }
                        }
                    }
                    Ok(RefreshMsg::ProviderDone(name, result)) => {
                        let focused = focused_surface(&tree, &list, &reader, &search_tick);
                        let mut st = state_tick.borrow_mut();
                        match result {
                            Ok((feeds, new)) => {
                                st.feeds = st
                                    .db
                                    .as_ref()
                                    .and_then(|db| db.feeds().ok())
                                    .unwrap_or_default();
                                refresh_tree_gate(&mut st, &tree);
                                refill_articles(&mut st, &list);
                                drop(st);
                                restore_surface(focused, &tree, &list, &reader, &search_tick);
                                frame_tick.set_status_text(
                                    &t("{name}: {feeds} feeds, {new} new articles").replace("{name}", &name.to_string()).replace("{feeds}", &feeds.to_string()).replace("{new}", &new.to_string()),
                                    0,
                                );
                            }
                            Err(e) => frame_tick.set_status_text(&t("{name}: {e}").replace("{name}", &name.to_string()).replace("{e}", &e.to_string()), 0),
                        }
                    }
                    Ok(RefreshMsg::FullText(request, outcome, first_html)) => {
                        let mut st = state_tick.borrow_mut();
                        if let blindrss_core::extract::ExtractOutcome::Article {
                            text,
                            source,
                            ..
                        } = &outcome
                        {
                            st.reader_cache.insert(
                                request.key.clone(),
                                text.clone(),
                                source,
                                request.generation,
                            );
                        }
                        if st
                            .pending_fulltext
                            .as_ref()
                            .is_some_and(|(generation, key)| {
                                *generation == request.generation && key == &request.key
                            })
                        {
                            st.pending_fulltext = None;
                        }
                        let article = st
                            .articles
                            .iter()
                            .find(|a| a.id == request.article_id)
                            .cloned();
                        // Metadata enrichment: the fetched page
                        // declares author/tags the feed omitted.
                        if let (Some(article), Some(html)) = (&article, &first_html)
                            && let Some(db) = st.db.as_ref()
                        {
                            let meta =
                                blindrss_core::enrich::extract_metadata(html, &article.url);
                            if !meta.author.is_empty()
                                || !meta.tags.is_empty()
                                || !meta.section.is_empty()
                            {
                                let _ = db.apply_enrichment(&article.id, &meta);
                            }
                        }
                        let current = st.selected_article.and_then(|i| st.articles.get(i));
                        if !current.is_some_and(|a| {
                            request.is_current(st.reader_generation, &a.id, &a.url)
                        }) {
                            continue;
                        }
                        let ft_title = article
                            .as_ref()
                            .map(|a| a.title.clone())
                            .unwrap_or_default();
                        let ft_url = article
                            .as_ref()
                            .map(|a| a.url.clone())
                            .unwrap_or_else(|| request.url.clone());
                        match (article, outcome) {
                            (
                                Some(article),
                                blindrss_core::extract::ExtractOutcome::Article {
                                    text,
                                    source,
                                    ..
                                },
                            ) => {
                                set_reader_text(
                                    &reader,
                                    &mut st.reader_place,
                                    &fulltext_reader_text(
                                        &article.title,
                                        article.author.as_deref().unwrap_or(""),
                                        &text,
                                    ),
                                );
                                frame_tick.set_status_text(&t("Full text ({source})").replace("{source}", source), 0);
                            }
                            (_, blindrss_core::extract::ExtractOutcome::Gate { reason }) => {
                                blindrss_core::rss_log::record(
                                    blindrss_core::rss_log::CATEGORY_FULL_TEXT,
                                    &ft_title,
                                    &ft_url,
                                    &format!("Full text unavailable: {reason}"),
                                );
                                frame_tick.set_status_text(
                                    &t("Full text unavailable: {reason}").replace("{reason}", &reason.to_string()),
                                    0,
                                );
                            }
                            (_, blindrss_core::extract::ExtractOutcome::Empty) => {
                                blindrss_core::rss_log::record(
                                    blindrss_core::rss_log::CATEGORY_FULL_TEXT,
                                    &ft_title,
                                    &ft_url,
                                    "Full text unavailable: nothing extracted",
                                );
                                frame_tick
                                    .set_status_text(&t("Full text unavailable: nothing extracted"), 0);
                            }
                            _ => {}
                        }
                    }
                    Ok(RefreshMsg::RichHtml(request, fragment)) => {
                        let mut st = state_tick.borrow_mut();
                        let failed = fragment.is_none();
                        let html = st.rich_reader.finish(&request, fragment);
                        let current = st.selected_article.and_then(|i| st.articles.get(i)).is_some_and(|a| {
                            request.is_current(st.reader_generation, &a.id, &a.url)
                                && request.key == rich_cache_key(a)
                        });
                        if current && let Some(view) = rich_view_tick.as_ref().clone().filter(|v| v.is_shown()) {
                            if let Some(html) = html {
                                view.render(&html, &request.url);
                                frame_tick.set_status_text(&t("Full text fetched (rich view)"), 0);
                            } else if failed {
                                frame_tick.set_status_text(&t("Rich full text unavailable; showing feed content"), 0);
                            }
                        }
                    }
                    Ok(RefreshMsg::MediaReady(pgen, id, result)) => {
                        // Deliver only the resolution the current
                        // pending load is waiting for: same
                        // article, same player generation. Any
                        // other stamp is stale — a newer
                        // activation, a queue advance or a close
                        // superseded it — and is dropped whole,
                        // so it can never start audio (M11).
                        let mut st = state_tick.borrow_mut();
                        let article = st
                            .pending_play
                            .as_ref()
                            .filter(|a| a.id == id && pgen != 0 && pgen == st.pending_play_gen)
                            .cloned();
                        let Some(article) = article else {
                            continue;
                        };
                        st.pending_play = None;
                        st.pending_play_gen = 0;
                        // The session already holds its own copy
                        // of the queue context (taken at
                        // begin_queue_play); this just clears the
                        // bookkeeping.
                        let _ = st.pending_queue.take();
                        // A completed download on disk wins over
                        // the resolved stream (Audit 8 Task 22,
                        // M19 legacy lookup — Python checks
                        // _downloaded_media_path_for_article
                        // before resolving): a file Python or an
                        // older build left in the article's
                        // download folder plays locally even when
                        // resolution itself failed.
                        let legacy_file = {
                            let cfg = blindrss_core::config::Config::load(&config_path())
                                .unwrap_or_default();
                            downloaded_path_for(&cfg, &article).and_then(|path| {
                                blindrss_core::media::local_media_url(&path).ok()
                            })
                        };
                        let result = match legacy_file {
                            Some(file_url) => Ok((file_url, Vec::new())),
                            None => result,
                        };
                        match result {
                            Ok((stream, headers)) => {
                                let chapters = st
                                    .db
                                    .as_ref()
                                    .and_then(|db| db.chapters(&article.id).ok())
                                    .unwrap_or_default();
                                drop(st);
                                // No stored chapters: fetch
                                // them asynchronously (Audit 8
                                // M12, Python's
                                // _fetch_chapters_for_player) —
                                // provider rows, the Podcasting
                                // 2.0 file, YouTube metadata or
                                // embedded ID3 upgrade the live
                                // player when they land.
                                if chapters.is_empty() {
                                    spawn_chapter_fetch(&tx_tick, pgen, &article);
                                }
                                player::deliver_media(pgen, &article, stream, chapters, headers);
                            }
                            Err(e) => {
                                drop(st);
                                player::fail_load(pgen);
                                frame_tick.set_status_text(&t("Play: {e}").replace("{e}", &e.to_string()), 0);
                            }
                        }
                    }
                    Ok(RefreshMsg::ChaptersReady(pgen, id, stamp, chapters)) => {
                        // A finished chapter fetch (Audit 8
                        // M12): the pipeline already stored the
                        // rows; the annotation cache learns the
                        // chapter count (the title indicator is
                        // rewritten by the live-progress poll or
                        // the next render), and the player gate
                        // decides whether the set still belongs
                        // to the live item — a stale result is
                        // refused there.
                        if !chapters.is_empty() {
                            state_tick
                                .borrow_mut()
                                .row_annotations
                                .chapter_counts
                                .insert(id.clone(), chapters.len() as i64);
                            player::update_chapters_gated(pgen, &id, stamp, chapters);
                        }
                    }
                    Ok(RefreshMsg::MediaInfoReady(pgen, _id, info)) => {
                        // Chapters from the yt-dlp metadata
                        // lookup, fetched after the stream was
                        // delivered (M11): cache them on the
                        // article as before, and hand them to
                        // the player only while this load is
                        // still the session's current one (the
                        // player refuses a stale generation
                        // itself).
                        if let Some(info) = info
                            && !info.chapters.is_empty()
                        {
                            {
                                let mut st = state_tick.borrow_mut();
                                if let Some(db) = &st.db {
                                    let _ = db.replace_chapters(&_id, &info.chapters);
                                }
                                // The row annotation cache
                                // learns the chapter count too
                                // (Audit 8 G11 indicator).
                                st.row_annotations
                                    .chapter_counts
                                    .insert(_id.clone(), info.chapters.len() as i64);
                            }
                            player::update_chapters(pgen, info.chapters);
                        }
                    }
                    Ok(RefreshMsg::BackupDone(result)) => match result {
                        Ok(path) => {
                            // Python's completion message, including
                            // the sensitive-data notice: the backup
                            // holds passwords, API keys and cookies.
                            let md = MessageDialog::builder(
                                &frame_tick,
                                &format!(
                                    "Backup saved to {}\n\nIt contains your passwords, API keys and site cookies, so keep it private.",
                                    path.display()
                                ),
                                "Back Up Data",
                            )
                            .with_style(
                                MessageDialogStyle::OK | MessageDialogStyle::IconInformation,
                            )
                            .build();
                            md.show_modal();
                            md.destroy();
                        }
                        Err(e) => {
                            let md = MessageDialog::builder(
                                &frame_tick,
                                &format!("Backup failed: {e}"),
                                "Error",
                            )
                            .with_style(MessageDialogStyle::OK | MessageDialogStyle::IconError)
                            .build();
                            md.show_modal();
                            md.destroy();
                        }
                    },
                    Ok(RefreshMsg::DownloadDone(article, result)) => match result {
                        Ok(path) => {
                            let indexed = blindrss_core::config::Config::load(&config_path())
                                .map_err(|e| e.to_string())
                                .and_then(|mut cfg| {
                                    blindrss_core::download::record_article_download(
                                        &mut cfg, &article, &path,
                                    )?;
                                    cfg.save(&config_path()).map_err(|e| e.to_string())
                                });
                            match indexed {
                                Ok(()) => frame_tick
                                    .set_status_text(&t("Downloaded {path}").replace("{path}", &path.display().to_string()), 0),
                                Err(e) => frame_tick.set_status_text(
                                    &t("Downloaded {path}; could not remember file: {e}").replace("{path}", &path.display().to_string()).replace("{e}", &e.to_string()),
                                    0,
                                ),
                            }
                        }
                        Err(e) => frame_tick.set_status_text(&t("Download: {e}").replace("{e}", &e.to_string()), 0),
                    },
                    Ok(RefreshMsg::AudioDetected(article_id, found)) => {
                        let mut st = state_tick.borrow_mut();
                        match found {
                            Some((media_url, media_type)) => {
                                if let Some(db) = st.db.as_ref() {
                                    let _ = db.update_article_media(
                                        &article_id,
                                        &media_url,
                                        media_type.as_deref(),
                                    );
                                }
                                if let Some(row) =
                                    st.articles.iter_mut().find(|a| a.id == article_id)
                                {
                                    row.media_url = Some(media_url);
                                    row.media_type = media_type;
                                }
                                // Python refreshes just this row
                                // (_refresh_article_in_list). A full
                                // refill rebuilds every row, drops
                                // the list's selection and focus,
                                // and leaves the user back on the
                                // first article of the folder,
                                // hunting for the article the audio
                                // was just attached to.
                                if let Some(idx) =
                                    st.articles.iter().position(|a| a.id == article_id)
                                    && let Some(mcol) = st.media_column
                                {
                                    let media =
                                        st.row_annotations.media_for(&st.articles[idx]);
                                    list_set_cell(&st, &list, idx, mcol, &media);
                                }
                                frame_tick.set_status_text(&t("Audio detected and added"), 0);
                                announce("general", &t("Audio detected and added"));
                            }
                            None => {
                                frame_tick.set_status_text(&t("Detect Audio: no audio found"), 0);
                                announce("general", &t("No audio found"));
                            }
                        }
                    }
                    Ok(RefreshMsg::YoutubeText(request, result)) => {
                        let mut st = state_tick.borrow_mut();
                        if let Ok(text) = &result {
                            st.reader_cache.insert(
                                request.key.clone(),
                                text.clone(),
                                "youtube",
                                request.generation,
                            );
                        }
                        if st
                            .pending_fulltext
                            .as_ref()
                            .is_some_and(|(generation, key)| {
                                *generation == request.generation && key == &request.key
                            })
                        {
                            st.pending_fulltext = None;
                        }
                        let Some(article) = st.selected_article.and_then(|i| st.articles.get(i))
                        else {
                            continue;
                        };
                        if !request.is_current(st.reader_generation, &article.id, &article.url) {
                            continue;
                        }
                        let title = article.title.clone();
                        let article_url_for_log = article.url.clone();
                        let author = article.author.as_deref().unwrap_or("").to_string();
                        match result {
                            Ok(text) => {
                                set_reader_text(
                                    &reader,
                                    &mut st.reader_place,
                                    &fulltext_reader_text(&title, &author, &text),
                                );
                                frame_tick.set_status_text(&t("Full text (YouTube)"), 0);
                            }
                            Err(e) => {
                                blindrss_core::rss_log::record(
                                    blindrss_core::rss_log::CATEGORY_FULL_TEXT,
                                    &title,
                                    &article_url_for_log,
                                    &format!("Full text failed: {e}"),
                                );
                                frame_tick.set_status_text(&t("Full text: {e}").replace("{e}", &e.to_string()), 0);
                            }
                        }
                    }
                    Ok(RefreshMsg::ArchiveDone(title, result)) => {
                        let mut st = state_tick.borrow_mut();
                        match result {
                            Ok(new) => {
                                st.feeds = st
                                    .db
                                    .as_ref()
                                    .and_then(|db| db.feeds().ok())
                                    .unwrap_or_default();
                                refill_articles(&mut st, &list);
                                frame_tick.set_status_text(
                                    &t("{title}: archive rescan added {new}").replace("{title}", &title.to_string()).replace("{new}", &new.to_string()),
                                    0,
                                );
                            }
                            Err(e) => frame_tick.set_status_text(&t("{title}: {e}").replace("{title}", &title.to_string()).replace("{e}", &e.to_string()), 0),
                        }
                    }
                    Ok(RefreshMsg::CastDevices(devices, article, url)) => {
                        let device = if devices.len() == 1 {
                            devices.into_iter().next()
                        } else {
                            dialogs::show_cast_picker(&frame_tick, &devices)
                        };
                        restore_focus(&state_tick.borrow(), &tree, &list);
                        if let Some(device) = device {
                            // Every device kind goes through the
                            // persistent controls window now: its
                            // session layer dispatches Chromecast,
                            // AirPlay/RAOP and the unified UPnP
                            // protocols, and carries the play
                            // queue (casting-depth integration).
                            let mime = article
                                .media_type
                                .clone()
                                .filter(|t| t.contains('/'))
                                .unwrap_or_else(|| "audio/mpeg".into());
                            let reachable =
                                if url.starts_with("http://") || url.starts_with("https://") {
                                    blindrss_core::proxy::stream_url(&url)
                                } else {
                                    blindrss_core::proxy::file_url(std::path::Path::new(&url))
                                };
                            casting::open(device, article.title, reachable, mime);
                        }
                    }
                    Ok(RefreshMsg::CastDone(result)) => match result {
                        Ok(msg) => frame_tick.set_status_text(&msg, 0),
                        Err(e) => frame_tick.set_status_text(&t("Cast: {e}").replace("{e}", &e.to_string()), 0),
                    },
                    Ok(RefreshMsg::AllDone(path)) => {
                        if path != state_tick.borrow().store_path {
                            continue;
                        }
                        finished = true;
                        break;
                    }
                    Err(_) => break,
                }
            }
            if !finished && incremental_feeds.iter().any(|(_, n)| *n > 0) {
                // Live update (Brandon's report, 2026-11-09):
                // Python shows each feed's articles as it
                // finishes instead of holding everything
                // until the last feed. At most one tree +
                // list pass per tick, through the same gate
                // the completion uses and the same
                // focus-preserving refill — the unread
                // counts move and the new rows appear while
                // the refresh still runs, and the completion
                // below only tops up what landed after the
                // last tick. A tick that also carries
                // AllDone skips this: the completion covers
                // it. Focus guard as in the completion below:
                // the gate can still rebuild.
                let focused = focused_surface(&tree, &list, &reader, &search_tick);
                let mut st = state_tick.borrow_mut();
                if let Some(db) = st.db.as_ref()
                    && let Ok(feeds) = db.feeds()
                {
                    st.feeds = feeds;
                }
                refresh_tree_gate(&mut st, &tree);
                let relevant = {
                    let selected = st.selected_feed.as_deref();
                    incremental_feeds.iter().any(|(id, n)| {
                        if *n == 0 {
                            return false;
                        }
                        match st.feeds.iter().find(|f| &f.id == id) {
                            Some(f) => {
                                feed_affects_view(selected, id, f.category.as_deref())
                            }
                            // A feed that vanished mid-refresh
                            // still changed the All view.
                            None => true,
                        }
                    })
                };
                if relevant {
                    refill_articles(&mut st, &list);
                }
                drop(st);
                restore_surface(focused, &tree, &list, &reader, &search_tick);
            }
            if finished {
                // Focus guard (Brandon's report, 2026-11-09): a
                // refresh completing while he works the article
                // list dropped keyboard focus into the feed
                // tree. The tree gate below removes the rebuild
                // in the common no-change case; the
                // capture/restore covers the rebuilds that
                // still run. Restored after the borrow drops —
                // set_focus fires synchronously.
                let focused = focused_surface(&tree, &list, &reader, &search_tick);
                let mut st = state_tick.borrow_mut();
                st.refreshing = false;
                st.last_refresh_end = Some(std::time::Instant::now());
                let stopped = st
                    .refresh_stopped
                    .load(std::sync::atomic::Ordering::Relaxed);
                st.refresh_stopped
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                st.cancel_refresh
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                // Fresh feed rows (Python reloads the provider
                // feeds before its tree pass): titles and
                // categories the workers updated show up, and
                // the structure signature below compares
                // against current data.
                if let Some(db) = st.db.as_ref()
                    && let Ok(feeds) = db.feeds()
                {
                    st.feeds = feeds;
                }
                // Tree gate (Python's fast paths), shared with
                // the per-feed live update above.
                refresh_tree_gate(&mut st, &tree);
                refill_articles(&mut st, &list);
                let batch_total = std::mem::take(&mut st.refresh_new_total);
                if stopped {
                    frame_tick.set_status_text(&t("Refresh stopped"), 0);
                    announce("stop_update", &t("Refresh stopped"));
                } else {
                    frame_tick.set_status_text(
                        &t("Refresh complete: {batch_total} new articles").replace("{batch_total}", &batch_total.to_string()),
                        0,
                    );
                    announce(
                        "refresh_complete",
                        &format!("Refresh complete: {batch_total} new articles"),
                    );
                }
                let new_batches = std::mem::take(&mut st.refresh_new);
                let failed = std::mem::take(&mut st.refresh_failed);
                let store_path = st.store_path.clone();
                let refreshed_feeds = st.feeds.clone();
                drop(st);
                // Focus guard, restore leg (see the capture
                // above): only a surface that held focus and
                // lost it through the rebuild is restored.
                restore_surface(focused, &tree, &list, &reader, &search_tick);
                refresh_side_effects(&tray, &frame_tick, &new_batches, failed, &notification_center_tick);
                // Podcast archive (gap 6): every refresh has
                // committed, so queue the due feeds' archive
                // scans — Python claims and queues only after
                // the live-feed transaction commits, so a fast
                // archive job can never race a save. The claim
                // inside queue_local_scan enforces the due
                // rules; off the UI thread because claiming is
                // a database write per feed.
                {
                    let cfg =
                        blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                    let settings = blindrss_core::archive_store::ArchiveSettings::from_config(&cfg);
                    if settings.enabled {
                        std::thread::spawn(move || {
                            for feed in &refreshed_feeds {
                                blindrss_core::archive_store::queue_local_scan(
                                    &store_path,
                                    feed,
                                    &settings,
                                    None,
                                );
                            }
                        });
                    }
                }
            }
        });
        timer.start(150, false);

        let sched_timer = Box::leak(Box::new(Timer::new(&frame)));
        let state_sched = state.clone();
        let refresh_sched = act_refresh.clone();
        let subset_sched = act_refresh_subset.clone();
        let force_sched = refresh_force.clone();
        sched_timer.on_tick(move |_| {
            let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
            let interval = cfg.get_i64("refresh_interval", 300);
            // Per-feed refresh-interval overrides (Audit 8
            // G08): when any local feed carries one, due-ness is
            // computed per feed (core feed_settings) and only
            // the due feeds refresh; with no overrides the
            // global behavior below is exactly as before.
            let overrides_local = blindrss_core::provider::active_name(&cfg) == "local";
            let subset_due: Option<Vec<blindrss_core::Feed>> = if overrides_local {
                let mut st = state_sched.borrow_mut();
                if st.refreshing
                    || st
                        .refresh_paused_until
                        .is_some_and(|until| std::time::Instant::now() < until)
                {
                    return;
                }
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(0.0);
                let mut any_override = false;
                let mut due: Vec<blindrss_core::Feed> = Vec::new();
                if let Some(db) = st.db.as_ref() {
                    let feeds = st.feeds.clone();
                    for feed in feeds {
                        let settings = db
                            .feed_settings(&feed.id)
                            .unwrap_or(serde_json::Value::Null);
                        if settings
                            .get("refresh_interval_seconds")
                            .is_some_and(|v| v.is_number())
                        {
                            any_override = true;
                        }
                        let effective = blindrss_core::feed_settings::effective_refresh_interval(
                            interval, &settings,
                        );
                        let last = st.sched_attempts.get(&feed.id).copied();
                        if blindrss_core::feed_settings::scheduled_due(effective, last, now) {
                            due.push(feed);
                        }
                    }
                }
                if !any_override {
                    None
                } else {
                    for feed in &due {
                        st.sched_attempts.insert(feed.id.clone(), now);
                    }
                    Some(due)
                }
            } else {
                None
            };
            if let Some(due) = subset_due {
                if due.is_empty() {
                    return;
                }
                let workload = cfg.get_str(
                    "automatic_feed_refresh_workload",
                    if cfg.get_bool("ignore_feed_cache", false) {
                        "always_full"
                    } else {
                        "startup_full"
                    },
                );
                subset_sched(due, workload == "always_full");
                return;
            }
            if interval <= 0 {
                return;
            }
            let due = {
                let mut st = state_sched.borrow_mut();
                if st.refreshing {
                    return;
                }
                if st
                    .refresh_paused_until
                    .is_some_and(|until| std::time::Instant::now() < until)
                {
                    return;
                }
                match st.last_refresh_end {
                    // First tick sets the baseline; the startup
                    // refresh (below) covers the initial fetch.
                    None => {
                        st.last_refresh_end = Some(std::time::Instant::now());
                        false
                    }
                    Some(t) => t.elapsed().as_secs() >= interval as u64,
                }
            };
            if due {
                let workload = cfg.get_str(
                    "automatic_feed_refresh_workload",
                    if cfg.get_bool("ignore_feed_cache", false) {
                        "always_full"
                    } else {
                        "startup_full"
                    },
                );
                force_sched.set(workload == "always_full");
                refresh_sched();
            }
        });
        // 30 s ticks (was 60) so the shortest per-feed override
        // (30 seconds) is honored; the tick's work is a config
        // load plus early returns.
        sched_timer.start(30_000, false);

        // Python parity: start_maximized opens the window
        // maximized (Python skips this only when starting hidden
        // in the tray; the Rust tray has no restore path yet).
        {
            let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
            if cfg.get_bool("start_maximized", false) {
                frame.maximize(true);
            }
        }
        frame.centre();
        {
            let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
            frame.show(!cfg.get_bool("start_in_system_tray", false));
        }
        // A copy relaunched by a ship-shape update comes to the
        // front (no-op on an ordinary start).
        ship_shape::ui::bring_to_front_after_update(&frame);
        // Python `_focus_default_control`, ported faithfully: Python
        // schedules it with wx.CallAfter from __init__ (the frame is
        // shown later by main.py) and the handler checks IsShown
        // before tree.SetFocus(). A synchronous set_focus during
        // window creation loses to the activation that follows, so
        // defer it past the show/activation. wxdragon::call_after
        // requires Send closures and widget handles are not Send, so
        // a one-shot timer is the deferral mechanism here — it fires
        // on the main thread after activation, like CallAfter.
        let focus_timer = Box::leak(Box::new(Timer::new(&frame)));
        focus_timer.on_tick(move |_| {
            if frame.is_shown() {
                tree.set_focus();
            }
        });
        focus_timer.start(75, true);

        // Startup refresh: Python's refresh_on_startup defaults
        // to on. One-shot, shortly after the window is up.
        {
            let cfg = blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
            if cfg.get_bool("refresh_on_startup", true) {
                let startup_timer = Box::leak(Box::new(Timer::new(&frame)));
                let refresh_start = act_refresh.clone();
                let force_start = refresh_force.clone();
                startup_timer.on_tick(move |_| {
                    let cfg =
                        blindrss_core::config::Config::load(&config_path()).unwrap_or_default();
                    force_start.set(
                        cfg.get_str("automatic_feed_refresh_workload", "startup_full") != "cached",
                    );
                    refresh_start();
                });
                startup_timer.start(1200, true);
            }
            // Startup update check (auto_check_updates, default
            // on): ship-shape with the Automatic trigger — only an
            // available update surfaces, as a dialog the user
            // confirms before anything downloads.
            if cfg.get_bool("auto_check_updates", true) && !store_install() {
                let update_timer = Box::leak(Box::new(Timer::new(&frame)));
                let update_start = act_update_auto.clone();
                update_timer.on_tick(move |_| {
                    update_start();
                });
                update_timer.start(4000, true);
            }
        }
    });
    // Application exit: close the warm browser session,
    // if any (Python browser_feed.shutdown).
    blindrss_core::browser::shutdown();
}

#[cfg(test)]
mod ui_parity_tests {
    use super::*;

    /// Package identity drives the data folder, so an unpackaged build
    /// must never be taken for a Microsoft Store install.
    #[test]
    fn unpackaged_build_is_not_a_store_install() {
        assert!(!store_install());
    }

    fn article(url: &str, media: Option<&str>) -> Article {
        Article {
            id: "episode".into(),
            feed_id: "feed".into(),
            title: "Episode".into(),
            url: url.into(),
            media_url: media.map(str::to_owned),
            media_type: Some("audio/mpeg".into()),
            content: None,
            description: None,
            date: None,
            author: None,
            is_read: false,
            is_favorite: false,
        }
    }

    #[test]
    fn article_list_dates_use_relative_age_and_half_hour_local_time() {
        let mut row = article("https://example.com/post", None);
        let feeds = std::collections::HashMap::new();
        let stamp = "2026-11-09T19:36:26+00:00";
        let instant = 1_794_252_986;
        row.date = Some(stamp.into());
        assert_eq!(
            article_cell(&row, "date", &feeds, (instant + 51 * 60, 12_600)),
            "51 minutes ago"
        );
        assert_eq!(
            article_cell(&row, "date", &feeds, (instant + 90_000, 12_600)),
            "2026-11-09 23:06"
        );
        row.date = Some("2026-11-09T23:06:26+03:30".into());
        assert_eq!(
            article_cell(&row, "date", &feeds, (instant + 51 * 60, 12_600)),
            "51 minutes ago"
        );
        row.date = None;
        assert_eq!(article_cell(&row, "date", &feeds, (instant, 12_600)), "");
    }

    #[test]
    fn auto_fulltext_triggers_match_python_selection_rules() {
        // Audit 8 G02/O07: translation on, macOS, a forum
        // thread or a YouTube video each start the automatic
        // load on selection; a plain article on another
        // platform waits for reader focus.
        assert!(auto_fulltext_on_select(true, false, false, false));
        assert!(auto_fulltext_on_select(false, true, false, false));
        assert!(auto_fulltext_on_select(false, false, true, false));
        assert!(auto_fulltext_on_select(false, false, false, true));
        assert!(!auto_fulltext_on_select(false, false, false, false));
    }

    #[test]
    fn live_title_rewrite_defers_while_row_selected() {
        // The title cell is the row's accessible name: rewriting
        // it while the row is selected makes NVDA re-read the
        // whole row, so the live poll defers it. Once the
        // selection has moved off (Home/End/arrows), the write
        // applies on a later poll — never inside the selection
        // handler — or NVDA re-reads the row being left.
        assert!(title_write_deferred(Some(3), 3));
        assert!(!title_write_deferred(Some(0), 3));
        assert!(!title_write_deferred(Some(7), 3));
        assert!(!title_write_deferred(None, 3));
    }

    #[test]
    fn every_custom_dialog_sets_an_escape_id() {
        // Accessibility (Brandon, 2026-11-06): Escape must
        // close every dialog. A custom Dialog ends its modal
        // loop on Esc only when it has an escape id — the
        // hand-wired OK/Cancel buttons use wx's standard
        // codes (5100/5101) through click handlers, which wx
        // never learns from, so without set_escape_id(5101)
        // Escape was dead in every custom dialog. This scan
        // keeps any future dialog honest: every custom
        // Dialog builder site in the app crate must set the
        // escape id right after building.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut checked = 0;
        for entry in std::fs::read_dir(&src_dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let lines: Vec<&str> = text.lines().collect();
            for (i, line) in lines.iter().enumerate() {
                if line.contains("= Dialog::builder") && !line.contains("line.contains(") {
                    checked += 1;
                    let window: String = lines[i..(i + 6).min(lines.len())].join("\n");
                    // escape_closes, not a bare set_escape_id: the
                    // id alone needs a button with that id, and no
                    // button had one (Brandon, 2026-11-13). Only
                    // the key-capture dialog keeps the bare id; it
                    // handles Escape itself.
                    assert!(
                        window.contains("escape_closes(&")
                            || (window.contains("Press Shortcut")
                                && window.contains("set_escape_id(5101)")),
                        "{}:{}: custom dialog without an escape id: {}",
                        path.display(),
                        i + 1,
                        line.trim()
                    );
                }
            }
        }
        assert!(checked >= 30, "scan found only {checked} dialogs");
    }

    #[test]
    fn close_and_cancel_buttons_carry_the_cancel_id() {
        // Brandon, 2026-11-13: Escape did nothing in Feed
        // Errors, About, Podcast Archive, Video Search and the
        // rest. wx maps Escape to the escape id by clicking a
        // button with that id; the Close/Cancel buttons had
        // auto ids, so Escape clicked nothing. Every button
        // labelled Close or Cancel must be built with
        // ID_CANCEL (or 5101).
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut checked = 0;
        for entry in std::fs::read_dir(&src_dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let lines: Vec<&str> = text.lines().collect();
            for (i, line) in lines.iter().enumerate() {
                let l = line.trim();
                let labelled = ["\"Close\")", "\"Cancel\")"].iter().any(|lab| {
                    [
                        format!("with_label({lab}"),
                        format!("with_label(&t({lab}"),
                        format!("mk({lab}"),
                        format!("mk(&t({lab}"),
                    ]
                    .iter()
                    .any(|pat| l.contains(pat.as_str()))
                });
                if !labelled {
                    continue;
                }
                checked += 1;
                let window: String = lines[i.saturating_sub(3)..=i].join("\n");
                assert!(
                    window.contains("with_id(ID_CANCEL)") || window.contains("with_id(5101)"),
                    "{}:{}: Close/Cancel button without the cancel id: {l}",
                    path.display(),
                    i + 1
                );
            }
        }
        assert!(
            checked >= 18,
            "scan found only {checked} Close/Cancel buttons"
        );
    }

    #[test]
    fn timestamps_format_in_local_time() {
        // Brandon, 2026-11-13: a feed error at 07:30 local
        // (UTC+3:30) read "04:00"; fmt_ts printed UTC.
        let ts = 1_794_628_800.0; // 2026-11-14 04:00 UTC
        assert_eq!(super::fmt_ts_at(Some(ts), 0), "2026-11-14 04:00");
        assert_eq!(super::fmt_ts_at(Some(ts), 12_600), "2026-11-14 07:30");
        assert_eq!(super::fmt_ts_at(Some(ts), -7 * 3600), "2026-11-13 21:00");
        assert_eq!(super::fmt_ts_at(None, 12_600), "never");
    }

    #[test]
    fn tree_commands_without_a_target_say_so() {
        // Brandon, 2026-11-13: Remove Feed / Remove Category
        // with nothing suitable focused did nothing audible.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        let impl_src = main.split("mod ui_parity_tests").next().unwrap();
        assert!(!impl_src.contains("set_status_text(\"Select a feed in the tree first\""));
        assert!(!impl_src.contains("set_status_text(\"Select a category in the tree first\""));
        assert!(impl_src.matches("tell_no_feed_selected(&").count() >= 9);
        assert!(impl_src.matches("tell_no_category_selected(&").count() >= 6);
    }

    #[test]
    fn dialog_owned_timers_stop_before_the_dialog_is_destroyed() {
        // Crash (Brandon, 2026-11-07): open Settings, do
        // nothing, press Escape — the app died. A leaked
        // wxTimer is a plain wxTimer whose owner is only its
        // event sink (wxd_Timer_Create): destroying the
        // dialog does NOT stop it, and the Settings soundcard
        // timer only disarmed itself when the libVLC
        // enumeration landed. A close that beat the
        // enumeration left it firing every 100 ms into
        // destroyed controls. Frame-owned leaked timers stop
        // in their on_close handlers; the modal-dialog
        // equivalent is stop() after show_modal(), before
        // destroy(). This scan holds every dialog-owned
        // leaked timer in settings.rs/dialogs.rs to that
        // rule: the bound variable must be stopped somewhere
        // after its binding.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let stopped = |text: &str, var: &str| {
            let needle = format!("{var}.stop();");
            text.match_indices(&needle).any(|(at, _)| {
                at == 0
                    || !text.as_bytes()[at - 1].is_ascii_alphanumeric()
                        && text.as_bytes()[at - 1] != b'_'
            })
        };
        let mut checked = 0;
        for name in ["settings.rs", "dialogs.rs"] {
            let text = std::fs::read_to_string(src_dir.join(name)).unwrap();
            let lines: Vec<&str> = text.lines().collect();
            for (i, line) in lines.iter().enumerate() {
                if !line.contains("Box::leak(Box::new(") || !line.contains("Timer::new(&dialog") {
                    continue;
                }
                let var = line
                    .split("let ")
                    .nth(1)
                    .and_then(|rest| rest.split('=').next())
                    .map(str::trim)
                    .unwrap_or("");
                assert!(!var.is_empty(), "{name}:{}: unparsed timer binding", i + 1);
                checked += 1;
                let after: String = lines[i..].join("\n");
                assert!(
                    stopped(&after, var),
                    "{name}:{}: dialog-owned timer {var} is never stopped: {}",
                    i + 1,
                    line.trim()
                );
            }
        }
        assert!(checked >= 7, "scan found only {checked} dialog timers");
        // Order matters in show_settings: the stops must sit
        // between the final modal call and the destroy.
        let settings = std::fs::read_to_string(src_dir.join("settings.rs")).unwrap();
        let show = settings.rfind("dialog.show_modal();").unwrap();
        let destroy = settings.rfind("dialog.destroy();").unwrap();
        for stop in ["sc_timer.stop()", "or_timer.stop()"] {
            let at = settings.rfind(stop).unwrap();
            assert!(
                show < at && at < destroy,
                "{stop} must run after show_modal and before destroy in show_settings"
            );
        }
    }

    #[test]
    fn settings_numeric_controls_always_hold_a_value() {
        // Brandon's report, 2026-11-08: Settings mostly do
        // not save — clearing the Refresh Interval's 300 and
        // pressing Save left 300 in place. Reproduced under
        // Xvfb: every numeric setting was a free-text field
        // saved through an if-let-Ok(parse) guard, so empty
        // or invalid text silently skipped the write and the
        // old value survived. Python uses wx.SpinCtrl for
        // numerics and a preset Choice for the interval, so
        // the state cannot occur there. The fix made the
        // interval a preset choice (core
        // GLOBAL_REFRESH_INTERVALS) and every other numeric
        // a spin control, whose value is always valid and is
        // written unconditionally; Save is the default
        // button, so Enter in a field saves, as Python's OK
        // does. Keep the parse-guard pattern out of
        // settings.rs.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let settings = std::fs::read_to_string(src_dir.join("settings.rs")).unwrap();
        assert!(
            settings.contains("global_refresh_interval_seconds"),
            "the interval must save through the core preset table"
        );
        assert!(
            settings.contains("save_btn.set_default();"),
            "Save must be the dialog's default button (Enter saves)"
        );
        for banned in ["parse::<i64>()", "parse::<f64>()", "let num = |"] {
            assert!(
                !settings.contains(banned),
                "settings.rs must not parse-guard numeric saves: found {banned}"
            );
        }
    }

    #[test]
    fn settings_buttons_carry_the_standard_dialog_ids() {
        // Brandon's report, 2026-11-08: closing Settings
        // played an extra chime, as if something had gone
        // wrong, though nothing had. Settings is the dialog
        // whose primary close path is Enter in a field
        // (Save became the default button in v0.1.74), and
        // its Save/Cancel buttons were built with anonymous
        // ids: wx resolves Enter through the dialog's
        // affirmative id and Escape by emulating a click on
        // the button carrying its escape id
        // (wxDialogBase::OnCharHook in wx's dlgcmn.cpp —
        // with no such button the key is skipped and the
        // native dialog handling beeps), and Python's
        // SettingsDialog satisfies both by
        // building its buttons with CreateButtonSizer(wx.OK
        // | wx.CANCEL) — buttons carrying wxID_OK (5100) and
        // wxID_CANCEL (5101). With no button carrying those
        // ids, the key press fell through to the native
        // dialog manager, which answers an unresolved Enter
        // with the Windows default beep. Keep the standard
        // ids on the buttons and the affirmative id on the
        // dialog.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let settings = std::fs::read_to_string(src_dir.join("settings.rs")).unwrap();
        assert!(
            settings.contains("dialog.set_affirmative_id(5100);"),
            "Settings must name its Save button as the affirmative button"
        );
        assert!(
            settings.contains(".with_id(5100)"),
            "the Save button must carry the standard OK id"
        );
        assert!(
            settings.contains(".with_id(5101)"),
            "the Cancel button must carry the standard Cancel id"
        );
    }

    #[test]
    fn close_handlers_only_veto_vetoable_events() {
        // Brandon (2026-11-07): updating popped wx's
        // debugging-check dialog — wx/event.h "assert
        // m_canVeto failed in Veto(): call to Veto() ignored
        // (can't veto this event)". A close that wx marks
        // non-vetoable (a forced close(true), the updater's
        // restart, a Windows session end) must never be
        // vetoed; in builds with wx's checks compiled in the
        // call aborts the handler behind a modal dialog.
        // Every CLOSE_WINDOW handler in the app crate must
        // check can_veto() before it vetoes.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut checked = 0;
        for entry in std::fs::read_dir(&src_dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let lines: Vec<&str> = text.lines().collect();
            for (i, line) in lines.iter().enumerate() {
                if line.contains("EventType::CLOSE_WINDOW") {
                    checked += 1;
                    let window: String = lines[i..(i + 16).min(lines.len())].join("\n");
                    let guard = window.find("can_veto()");
                    let veto = window.find(".veto()");
                    assert!(
                        guard.is_some() && (veto.is_none() || guard < veto),
                        "{}:{}: CLOSE_WINDOW handler vetoes without a can_veto() guard",
                        path.display(),
                        i + 1
                    );
                }
            }
        }
        assert!(checked >= 2, "scan found only {checked} close handlers");
    }

    #[test]
    fn player_tick_speeds_up_while_skip_silence_is_on() {
        // Audit 10 (2026-11-07): Python's player timer runs
        // at 280 ms while Skip Silence is enabled ("so jumps
        // feel snappier"); the Rust player ticked at a fixed
        // 1000 ms, so a skip could land up to a second after
        // the position entered a silent span. The cadence
        // resolves from the skip_silence config at every
        // load, and the tick applies it to the wx timer.
        let player = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/player.rs"),
        )
        .unwrap();
        assert!(
            player.contains("s.tick_fast = cfg.get_bool(\"skip_silence\", true)"),
            "queue_silence_scan must resolve the cadence from the skip_silence config"
        );
        assert!(
            player.contains("timer_cadence.start(if s.tick_fast { 280 } else { 1000 }, false)"),
            "the player tick must apply the 280 ms / 1000 ms cadence"
        );
    }

    #[test]
    fn silence_skips_seek_without_announcing() {
        // Owner report 2026-12-14: with Skip Silence on,
        // every silent span the player jumped over was
        // announced ("Skipped silence", spoken under the
        // sponsor_skip event) — several times per episode,
        // talking over the playback. The detection and the
        // jump stay; the spoken notice is gone for silence,
        // unconditionally. SponsorBlock skips keep their
        // announcement. (Detection itself is covered by the
        // core silence suites; this guards the player's
        // wiring of the two.)
        // CRLF on Windows checkouts would break the multi-line match.
        let player = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/player.rs"),
        )
        .unwrap()
        .replace("\r\n", "\n");
        assert!(
            player.contains("s.silence.evaluate(&ranges, pos, now, &ctx)"),
            "the silence policy must still evaluate ranges in the tick"
        );
        assert!(
            player.contains("label: \"Skipped silence\".to_string(),\n                            announce: false,"),
            "the silence skip must be built as a non-announcing SkipSeek"
        );
        assert!(
            player.contains("if skip.announce {"),
            "the tick must gate the skip announcement on SkipSeek.announce"
        );
        assert!(
            !player.contains("crate::announce(\"sponsor_skip\", &label)"),
            "the old unconditional skip announcement must not return"
        );
        assert!(
            player.contains("announce: true,"),
            "SponsorBlock skips keep their announcement"
        );
    }

    #[test]
    fn modeless_windows_bind_escape_to_close() {
        // The modeless windows (article, player, help, cast)
        // get no Esc from wx either: each binds CHAR_HOOK and
        // closes on key 27, matching Python. Guard the four
        // bindings against silent removal.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for file in ["article_window.rs", "player.rs", "help.rs", "casting.rs"] {
            let text = std::fs::read_to_string(src_dir.join(file)).unwrap();
            assert!(
                text.contains("CHAR_HOOK") && text.contains("27"),
                "{file}: Escape-to-close binding missing"
            );
        }
    }

    #[test]
    fn readers_use_rich2_so_ctrl_arrows_move_by_paragraph() {
        // User reports batch 2026-11-06, issue 1: Ctrl+Up/Down
        // did nothing in the article text. Python builds every
        // reader as TE_RICH2 (mainframe, article window, help
        // viewer); the native RichEdit paragraph movement IS
        // the behavior. The port built plain multiline
        // controls. Guard all three builders.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for file in ["main.rs", "article_window.rs", "help.rs"] {
            let text = std::fs::read_to_string(src_dir.join(file)).unwrap();
            assert!(
                text.contains("TextCtrlStyle::Rich2"),
                "{file}: reader lost its Rich2 style"
            );
        }
    }

    #[test]
    fn sound_playback_never_spawns_a_console_process() {
        // Issue 6: the refresh-error sound spawned powershell
        // without CREATE_NO_WINDOW; the console window flashed
        // and landed in NVDA's speech history. Playback is
        // in-process now (Python's wx.adv.Sound parity), and
        // the remaining Windows spawns carry the flag.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        assert!(
            !main.contains("Command::new(\"powershell\")"),
            "main.rs spawns powershell again"
        );
        let settings = std::fs::read_to_string(src_dir.join("settings.rs")).unwrap();
        assert!(settings.contains("creation_flags(0x0800_0000)"));
        let core_dir = src_dir.join("../../crates/core/src");
        for file in ["windows_shortcuts.rs", "dependency.rs"] {
            let text = std::fs::read_to_string(core_dir.join(file)).unwrap();
            assert!(
                text.contains("creation_flags(0x0800_0000)"),
                "{file}: Windows spawn lost CREATE_NO_WINDOW"
            );
        }
    }

    #[test]
    fn patois_embeds_all_fifteen_catalogs() {
        // Brandon's order, 2026-11-07: translations run on
        // patois — compiled from app/po at build time and
        // embedded in the binary. This fails if the gettext
        // tools were missing at build time (patois-build then
        // warns and embeds nothing), which is exactly the
        // silent failure this guard exists to catch.
        let mut codes: Vec<String> = patois::available_locales("blindrss")
            .into_iter()
            .map(|c| c.to_lowercase())
            .collect();
        codes.sort();
        assert_eq!(
            codes,
            vec![
                "de", "es", "fr", "hi", "it", "ja", "nl", "nl_be", "pl", "pt_br", "pt_pt", "ru",
                "sv", "zh_cn", "zh_tw"
            ]
        );
    }

    #[test]
    fn patois_lookup_translates_and_falls_back() {
        patois::set_default_domain("blindrss");
        patois::set_locale("de");
        assert_eq!(patois::t("Settings"), "Einstellungen");
        // The Audit 8 S10 coverage, moved from the deleted
        // core catalog test: the shipped German catalog covers
        // the column and settings display labels.
        for msgid in [
            "Title",
            "Author",
            "Date",
            "Description",
            "Media",
            "Enable Sound Notifications",
            "Automatic (system language)",
        ] {
            assert_ne!(patois::t(msgid), msgid, "de catalog lacks {msgid}");
        }
        // A string with no catalog entry stays English.
        assert_eq!(
            patois::t("Refresh All Feeds"),
            "Refresh All Feeds",
            "untranslated strings must fall back to the msgid"
        );
        // Issue #8: the main-menu and common status strings route
        // through t() and have catalog entries. The Spanish checks
        // live in this one locale-switching test so no second test
        // races the global patois locale.
        patois::set_locale("de");
        assert_eq!(patois::t("Fee&ds"), "&Feeds");
        assert_eq!(patois::t("&User Guide"), "&Benutzerhandbuch");
        assert_eq!(patois::t("Feed updated"), "Feed aktualisiert");
        patois::set_locale("es");
        assert_eq!(patois::t("Fee&ds"), "F&uentes");
        assert_eq!(patois::t("&Open Article..."), "A&brir artículo...");
        assert_eq!(patois::t("&Back Up Data..."), "&Guardar copia de datos...");
        assert_eq!(
            patois::t("No article selected"),
            "No hay ningún artículo seleccionado"
        );
        assert_eq!(patois::t("Feed updated"), "Fuente actualizada");
        // Formatted status: the placeholder is substituted after
        // translation, so word order follows the target language.
        assert_eq!(
            patois::t("Marked {count} articles read").replace("{count}", &3.to_string()),
            "Marcados 3 artículos como leídos"
        );
        assert_eq!(
            patois::t("{n} matches").replace("{n}", &0.to_string()),
            "0 coincidencias"
        );
        // The wx accelerator is code-supplied (the Python Edit-menu
        // pattern), so it survives translation verbatim.
        assert_eq!(format!("{}\tCtrl+X", patois::t("Cu&t")), "Cor&tar\tCtrl+X");
        // A rebound shortcut suffix attaches to the translated
        // base label captured at menu construction.
        let rebound = blindrss_core::shortcuts::menu_item_label(
            &patois::t("&Open Article..."),
            Some("Ctrl+O"),
        );
        assert_eq!(rebound, "A&brir artículo... (Ctrl+O)");
        // Deleted view (Forgejo #6 strings routed through t() at
        // integration): tree label, permanent-delete context
        // item with its code-supplied Del accelerator, and the
        // restore-first status all resolve in Spanish.
        assert_eq!(patois::t("Deleted Articles"), "Artículos eliminados");
        assert_eq!(
            format!("{}\tDel", patois::t("Delete Article Permanently")),
            "Eliminar artículo permanentemente\tDel"
        );
        assert_eq!(
            patois::t("This is a deleted article. Restore it first."),
            "Este es un artículo eliminado. Restaúrelo primero."
        );
        patois::set_locale("en");
        assert_eq!(patois::t("Settings"), "Settings");
    }

    #[test]
    fn patois_catalogs_pass_the_damage_lint() {
        // patois-build's checks: no translation may lose or
        // gain a placeholder, a menu accelerator, or a
        // keyboard shortcut against its source string.
        let po_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("po");
        if let Err(report) = patois_build::lint::check_catalogs(&po_dir) {
            panic!("catalog lint failed:\n{report}");
        }
    }

    #[test]
    fn patois_sources_have_no_split_literals() {
        // A translation call that joins two literals with +
        // would extract only the first one; the string could
        // never be translated whole.
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        if let Err(report) = patois_build::lint::check_sources(&[&src]) {
            panic!("source lint failed:\n{report}");
        }
    }

    // --- Issue #8 helpers: minimal single-purpose .po readers for
    // the catalog tests below (the patois-build lint above remains
    // the authoritative damage check over every entry).
    fn po_quoted(line: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut cur: Option<String> = None;
        let mut esc = false;
        for c in line.chars() {
            if esc {
                if let Some(s) = cur.as_mut() {
                    match c {
                        'n' => s.push('\n'),
                        't' => s.push('\t'),
                        'r' => s.push('\r'),
                        other => s.push(other),
                    }
                }
                esc = false;
                continue;
            }
            match c {
                '\\' if cur.is_some() => esc = true,
                '"' => {
                    if let Some(s) = cur.take() {
                        out.push(s);
                    } else {
                        cur = Some(String::new());
                    }
                }
                _ => {
                    if let Some(s) = cur.as_mut() {
                        s.push(c);
                    }
                }
            }
        }
        out
    }

    fn po_msgstr(text: &str, msgid: &str) -> Option<String> {
        let needle = format!(
            "msgid \"{}\"",
            msgid.replace('\\', "\\\\").replace('"', "\\\"")
        );
        let mut lines = text.lines();
        while let Some(line) = lines.next() {
            if line.trim() == needle {
                let mut acc = String::new();
                let mut started = false;
                for l in lines.by_ref() {
                    let t = l.trim();
                    if t.starts_with("msgstr") {
                        started = true;
                        acc.extend(po_quoted(l));
                        continue;
                    }
                    if started && t.starts_with('"') {
                        acc.extend(po_quoted(l));
                        continue;
                    }
                    break;
                }
                return started.then_some(acc);
            }
        }
        None
    }

    fn po_placeholders(s: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut cur: Option<String> = None;
        for c in s.chars() {
            match c {
                '{' => cur = Some(String::new()),
                '}' => {
                    if let Some(mut v) = cur.take() {
                        v.push('}');
                        out.push(v);
                    }
                }
                _ => {
                    if let Some(v) = cur.as_mut() {
                        v.push(c);
                    }
                }
            }
        }
        out.sort();
        out.dedup();
        out
    }

    fn po_mnemonic(s: &str) -> Option<char> {
        let visible = s.split('\t').next().unwrap_or(s);
        let mut chars = visible.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '&' {
                if chars.peek() == Some(&'&') {
                    chars.next();
                    continue;
                }
                return chars.next().map(|n| n.to_lowercase().next().unwrap_or(n));
            }
        }
        None
    }

    #[test]
    fn menus_route_labels_through_t_with_split_accelerators() {
        // Issue #8: main/context/tray/article-window menu labels,
        // built-in tree labels, and the Search button label all go
        // through t(). wx accelerators stay code-supplied on the
        // translated base (Python's Edit-menu pattern), never part
        // of the msgid, so a translation cannot lose or rename them.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        let impl_src = main.split("#[cfg(test)]").next().unwrap_or(&main);
        for needle in [
            "&t(\"Fee&ds\")",
            "&t(\"&Open Article...\")",
            "&t(\"&Back Up Data...\")",
            "&t(\"Refresh &Feeds\")",
            "&t(\"Favorites\")",
            "&t(\"All Articles\")",
            "with_label(&t(\"Search\"))",
            "t(\"Delete {count} Articles\")",
            "&t(\"Deleted Articles\")",
            "t(\"Delete Article Permanently\")",
            "t(\"Delete {count} Articles Permanently\")",
            "t(\"Restore Article\")",
            "t(\"This is a deleted article. Restore it first.\")",
            "t(\"Cu&t\")",
            "t(\"No article selected\")",
            "t(\"Marked {count} articles read\")",
        ] {
            assert!(impl_src.contains(needle), "main.rs lost {needle}");
        }
        assert!(
            impl_src.contains(r#""{}\tCtrl+X""#),
            "Edit Cut accelerator is no longer code-supplied"
        );
        assert!(
            !impl_src.contains(r#""Cu&t\tCtrl+X""#),
            "Edit Cut went back to one translatable accelerator literal"
        );
        let aw = std::fs::read_to_string(src_dir.join("article_window.rs")).unwrap();
        for needle in [
            "&t(\"Open in &Browser\")",
            "t(\"Close &Window\")",
            "&t(\"Show in &HTML view\")",
        ] {
            assert!(aw.contains(needle), "article_window.rs lost {needle}");
        }
        assert!(aw.contains(r#""{}\tCtrl+W""#));
    }

    #[test]
    fn new_menu_and_status_msgids_complete_in_every_catalog() {
        // Issue #8: every shipped catalog carries the new menu and
        // status strings with placeholders, parenthetical shortcuts,
        // and menu mnemonics intact. (The two pure "{name}: {e}" /
        // "{title}: {e}" prefixes are intentionally identical in
        // every locale and are not in this list.)
        let msgids = [
            "Fee&ds",
            "&Open Article...",
            "&Back Up Data...",
            "&Restore Data...",
            "&User Guide",
            "View &Changelog",
            "Announce &Unread Count",
            "Podcast &Archive...",
            "YouTube &Account...",
            "&Always Show Image Alt Text",
            "&Never Show Image Alt Text",
            "Use &Default Setting",
            "Refresh &Feeds",
            "De&leted Articles...",
            "Read &Full Text",
            "&Play Media",
            "&Cast...",
            "Stop &AirPlay Cast",
            "&Translate Article",
            "Open in Article &Window",
            "Close &Window",
            "Re&load",
            "&Copy Text",
            "&HTML View",
            "Show in &HTML view",
            "No article selected",
            "Select an article first",
            "Feed updated",
            "Marked {count} articles read",
            "{n} matches",
            "Uncategorized ({count})",
            "Go to Beginning (Ctrl+Home)",
            "Rewind (Ctrl+Left)",
            "Delete {count} Articles",
            "Open {label}",
            // Deleted view (Forgejo #6 routed through t() at
            // integration): tree/context labels, confirm and
            // status/announcement strings.
            "Deleted Articles",
            "Delete Article Permanently",
            "Delete {count} Articles Permanently",
            "Permanently delete {n} articles? They cannot be restored.",
            "This is a deleted article. Restore it first.",
            "Permanently deleted {done} article(s)",
            "Restored {done} article(s)",
            "Could not load deleted articles: {e}",
        ];
        let po_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("po");
        for locale in [
            "de", "es", "fr", "hi", "it", "ja", "nl", "nl_BE", "pl", "pt_BR", "pt_PT", "ru", "sv",
            "zh_CN", "zh_TW",
        ] {
            let text = std::fs::read_to_string(po_dir.join(format!("{locale}.po"))).unwrap();
            for msgid in msgids {
                let ms = po_msgstr(&text, msgid)
                    .unwrap_or_else(|| panic!("{locale}.po lacks {msgid:?}"));
                assert!(!ms.trim().is_empty(), "{locale}.po {msgid:?} is empty");
                assert_eq!(
                    po_placeholders(&ms),
                    po_placeholders(msgid),
                    "{locale}.po {msgid:?} placeholder mismatch: {ms:?}"
                );
                if msgid.contains("(Ctrl+") {
                    // Key names localize too (de "Strg+Links"), so
                    // require the parenthetical shortcut shape,
                    // not the English key names.
                    assert!(
                        ms.contains('(') && ms.contains('+') && ms.contains(')'),
                        "{locale}.po {msgid:?} lost its shortcut text: {ms:?}"
                    );
                }
                if po_mnemonic(msgid).is_some() {
                    assert!(
                        ms.contains('&'),
                        "{locale}.po {msgid:?} lost its mnemonic: {ms:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn new_menu_mnemonics_do_not_collide_in_any_locale() {
        // Issue #8: a newly translated label's access key must not
        // collide with any other item in the same menu, in any
        // shipped locale. (Collisions between two pre-existing
        // translations predate this change and are not asserted.)
        let menus: &[(&str, &[&str])] = &[
            (
                "File",
                &[
                    "&Open Article...",
                    "Open Media &URL...",
                    "Mark All Items as &Read",
                    "Add &Category",
                    "Remove C&ategory",
                    "&Back Up Data...",
                    "&Restore Data...",
                    "Configure &Persistent Search...",
                    "Add &Shortcuts...",
                    "E&xit",
                ],
            ),
            (
                "Menubar",
                &[
                    "&File", "Fee&ds", "&Edit", "&View", "&Player", "&Tools", "&Help",
                ],
            ),
            (
                "Tools",
                &[
                    "Find a &Podcast or RSS Feed...",
                    "Podcast &Archive...",
                    "&Video Search...",
                    "Filter &Rules...",
                    "Import Site &Cookies...",
                    "YouTube &Account...",
                    "&Keyboard Shortcuts...",
                    "&Settings...",
                ],
            ),
            (
                "Help",
                &[
                    "&User Guide",
                    "View &Changelog",
                    "Check for &Updates...",
                    "Announce &Version",
                    "Announce &Unread Count",
                    "Report an &Issue on GitHub...",
                    "&About",
                ],
            ),
            (
                "ListTail",
                &[
                    "Read &Full Text",
                    "&Play Media",
                    "&Cast...",
                    "Stop &AirPlay Cast",
                    "&Translate Article",
                    "Open in Article &Window",
                    "De&leted Articles...",
                ],
            ),
            (
                "ImgAlt",
                &[
                    "Use &Default Setting",
                    "&Always Show Image Alt Text",
                    "&Never Show Image Alt Text",
                ],
            ),
            (
                "ArticleFile",
                &["Open in &Browser", "Re&load", "Close &Window"],
            ),
        ];
        let new_msgids = [
            "&Open Article...",
            "&Back Up Data...",
            "&Restore Data...",
            "Fee&ds",
            "Podcast &Archive...",
            "YouTube &Account...",
            "&Always Show Image Alt Text",
            "&Never Show Image Alt Text",
            "Use &Default Setting",
            "De&leted Articles...",
            "Read &Full Text",
            "&Play Media",
            "&Cast...",
            "Stop &AirPlay Cast",
            "&Translate Article",
            "Open in Article &Window",
            "&User Guide",
            "View &Changelog",
            "Announce &Unread Count",
            "Close &Window",
            "Re&load",
        ];
        let po_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("po");
        for locale in [
            "de", "es", "fr", "hi", "it", "ja", "nl", "nl_BE", "pl", "pt_BR", "pt_PT", "ru", "sv",
            "zh_CN", "zh_TW",
        ] {
            let text = std::fs::read_to_string(po_dir.join(format!("{locale}.po"))).unwrap();
            for (menu_name, items) in menus {
                let mut by_mnemonic: Vec<(char, &str, String)> = Vec::new();
                for msgid in *items {
                    if let Some(ms) = po_msgstr(&text, msgid)
                        && let Some(mn) = po_mnemonic(&ms)
                    {
                        by_mnemonic.push((mn, msgid, ms));
                    }
                }
                for (mn, msgid, ms) in &by_mnemonic {
                    if !new_msgids.contains(msgid) {
                        continue;
                    }
                    for (other_mn, other_id, other_ms) in &by_mnemonic {
                        if other_id != msgid && other_mn == mn {
                            panic!(
                                "{locale} {menu_name}: mnemonic {mn:?} of new {msgid:?} ({ms:?}) \
                                 collides with {other_id:?} ({other_ms:?})"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn settings_enumerates_soundcards_off_the_ui_thread() {
        // Brandon, 2026-11-07: Settings took seconds to open
        // and the app destabilized around saves. The build
        // created a full libVLC player instance synchronously
        // just to list soundcards; Python enumerates on a
        // background thread through a minimal instance and
        // populates the choice when it lands.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let settings = std::fs::read_to_string(src_dir.join("settings.rs")).unwrap();
        assert!(
            !settings.contains("media_backend::soundcards("),
            "settings build enumerates soundcards synchronously again"
        );
        assert!(settings.contains("media_backend::enumerate_soundcards()"));
        let backend = std::fs::read_to_string(src_dir.join("media_backend.rs")).unwrap();
        assert!(backend.contains("vlc::enumerate_soundcards()"));
        let vlc = std::fs::read_to_string(src_dir.join("media_backend/vlc.rs")).unwrap();
        let start = vlc.find("pub fn enumerate_soundcards()").unwrap();
        let body = &vlc[start..(start + 1800).min(vlc.len())];
        assert!(
            body.contains("--no-video"),
            "enumeration instance lost --no-video"
        );
        assert!(
            !body.contains("media_player_new"),
            "enumeration creates a media player again"
        );
    }

    #[test]
    fn tree_appends_uncategorized_after_smart_folders() {
        // Issue 7: Uncategorized sat directly under Favorites;
        // the owner wants it at the bottom of the tree.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        let smart = main
            .find("&t(\"Smart Folders\")")
            .expect("Smart Folders root append missing");
        let uncat = main
            .find("append_item_with_data(&root, label, \"cat:Uncategorized\"")
            .expect("Uncategorized append missing");
        assert!(smart < uncat, "Uncategorized no longer at the bottom");
    }

    #[test]
    fn refill_focuses_the_first_row() {
        // Issue 8: after a refill the list had no focused
        // item, so tabbing in made NVDA say only "Articles
        // list". The port of Python's
        // _focus_first_row_if_unvisited must stay wired into
        // the refill path.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        assert!(main.contains("fn focus_first_row_if_unvisited"));
        let start = main.find("fn render_refill_rows").unwrap();
        let window = &main[start..(start + 6000).min(main.len())];
        assert!(
            window.contains("focus_first_row_if_unvisited(list)"),
            "render_refill_rows no longer focuses the first row"
        );
    }

    #[test]
    fn tree_is_flat_with_a_top_level_all_articles_node() {
        // Brandon's report (2026-11-08): the tree opened on a
        // visible "Feeds" parent that itself meant "all
        // articles", so Favorites and the categories nested
        // under a folder whose name promised feeds. Python
        // hides the wx root and puts "All Articles",
        // "Favorites" and the categories side by side at the
        // top level. The port must keep that shape: HideRoot
        // on the tree, no visible "Feeds" root, and a real
        // top-level "All Articles" node carrying the
        // all-articles filter.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        assert!(
            main.contains("TreeCtrlStyle::HideRoot"),
            "tree root is visible again"
        );
        assert!(
            !main.contains("add_root(\"Feeds\""),
            "the Feeds parent is back"
        );
        let start = main.find("fn rebuild_tree").unwrap();
        let window = &main[start..(start + 4000).min(main.len())];
        assert!(
            window.contains("append_item_with_data(&root, &t(\"All Articles\"), String::new()"),
            "no top-level All Articles node"
        );
        // Forgejo #6 + #8 integrated shape: the Deleted
        // Articles node rides in the same flat top level,
        // translated like Favorites, right after Favorites
        // and before Smart Folders, with Uncategorized last.
        let start = main.find("fn rebuild_tree").unwrap();
        let window = &main[start..(start + 9000).min(main.len())];
        let favorites = window
            .find("&t(\"Favorites\")")
            .expect("translated Favorites node missing");
        let deleted = window
            .find("&t(\"Deleted Articles\")")
            .expect("translated Deleted Articles node missing");
        let smart = window
            .find("&t(\"Smart Folders\")")
            .expect("translated Smart Folders node missing");
        let uncat = window
            .find("append_item_with_data(&root, label, \"cat:Uncategorized\"")
            .expect("Uncategorized append missing");
        assert!(
            favorites < deleted && deleted < smart && smart < uncat,
            "tree order changed: Favorites, Deleted Articles, Smart Folders, Uncategorized last"
        );
        assert!(
            window.contains("blindrss_core::db::DELETED_VIEW_ID.to_string()"),
            "no Deleted Articles tree node"
        );
    }

    #[test]
    fn find_searches_from_the_pre_prompt_place_and_announces_both_ends() {
        // Brandon's reports (2026-11-08): (1) Ctrl+F + Enter
        // left the cursor on the first line — the prompt
        // round-trip reset the reader's caret, and the start
        // position was read AFTER the modal closed. The start
        // must be captured before prompt_focus runs.
        // (2) Shift+F3 at the first match announced nothing;
        // both directions must announce Python's "No more
        // occurrences" sentence on a terminal miss.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        let find_start = main.find("let act_find: Rc<dyn Fn()>").unwrap();
        let find_window = &main[find_start..(find_start + 2200).min(main.len())];
        let capture = find_window
            .find("let start = reader.get_insertion_point()")
            .expect("act_find no longer captures the start");
        let prompt = find_window
            .find("prompt_focus(")
            .expect("act_find no longer prompts");
        assert!(
            capture < prompt,
            "find start is read after the prompt closes"
        );
        // The banned wording is assembled at runtime so this
        // test's own source does not trip the scan.
        let banned = format!("No previous {}", "occurrences");
        assert!(
            !main.contains(&banned),
            "Shift+F3 terminal miss must say \"No more occurrences\""
        );
        // The count is taken over the implementation region
        // only (before the test module): this test's own
        // assertions contain the phrase too. Exactly two
        // call sites may use it — act_find_next and
        // act_find_prev.
        let impl_src = main.split("mod ui_parity_tests").next().unwrap_or(&main);
        assert_eq!(
            impl_src.matches("No more occurrences of").count(),
            2,
            "F3 and Shift+F3 must both announce the terminal miss"
        );
    }

    #[test]
    fn refresh_status_counts_feeds_as_they_finish() {
        // Brandon's report (2026-11-08): the Python app's
        // status bar says which feed is being refreshed —
        // "Checked 12 out of 55" as feeds finish — while
        // the Rust app only announced the batch size at the
        // start ("Refreshing 55 feeds...") and then said
        // nothing per feed. The drain now counts distinct
        // finished feeds against the batch total with
        // Python's wording, and the start lines use
        // Python's single-feed / category forms.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        let impl_src = main.split("mod ui_parity_tests").next().unwrap();
        for needle in [
            "Checked {done} out of {total}",
            "Error checking: {title} ({done} out of {total})",
            "Checked: {title}",
            "Error checking: {title}",
            "Refreshing feed: {title}...",
            "Refreshing category: {path}...",
            "refresh_seen",
        ] {
            assert!(
                impl_src.contains(needle),
                "missing refresh progress piece: {needle}"
            );
        }
        let stale = format!("Refreshing {{}} {}...", "feeds");
        assert!(
            !impl_src.contains(&stale),
            "the batch-size-only start line came back"
        );
    }

    #[test]
    fn article_text_keeps_its_place_across_focus_changes() {
        // Brandon's reports (2026-11-08/09): Tabbing away
        // from the article text and back put him at the very
        // top of the article. The main reader tracks its
        // place in State (caret + selection + text +
        // placement sequence): key-up/left-up follow every
        // caret move, focus-out re-records the text, ONE
        // set-focus binding marks read AND restores (sync
        // plus a generation-guarded deferred one-shot), and
        // every programmatic write goes through the
        // identical-text-skipping set_reader_text. Dialogs
        // keep the small keep_text_place helper.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        let impl_src = main.split("mod ui_parity_tests").next().unwrap();
        // Exactly one main-reader set-focus binding, doing
        // both halves (the v0.1.77 reverse-order comment was
        // wrong: wxDragon dispatches in connection order —
        // but the split still hid the unrestored caret).
        assert_eq!(
            impl_src.matches("reader.on_set_focus").count(),
            1,
            "main reader must have one merged set-focus binding"
        );
        let focus = impl_src.find("reader.on_set_focus").unwrap();
        let focus_window = &impl_src[focus..(focus + 1500).min(impl_src.len())];
        assert!(
            focus_window.contains("mark_selected_read_opened"),
            "merged focus binding lost mark-read"
        );
        assert!(
            focus_window.contains("apply_reader_place") && focus_window.contains("pending_restore"),
            "merged focus binding lost the caret restore"
        );
        assert!(
            focus_window.contains("place_timer.start(10, true)"),
            "merged focus binding lost the deferred restore"
        );
        for needle in [
            "reader.on_kill_focus",
            "reader.on_key_up",
            "reader.on_mouse_left_up",
            "spurious_zero",
            "fn set_reader_text",
            "fn apply_reader_place",
        ] {
            assert!(
                impl_src.contains(needle),
                "main reader lost its place tracking: {needle}"
            );
        }
        // Every main-reader write funnels through the memo:
        // the only direct set_value left is inside
        // set_reader_text itself.
        assert_eq!(
            impl_src.matches("reader.set_value").count(),
            1,
            "a reader write bypasses set_reader_text"
        );
        // Find placements join the tracker so focus cannot
        // restore a stale caret over a landed match.
        let run_find = impl_src.find("fn run_find(").unwrap();
        let find_window = &impl_src[run_find..(run_find + 1500).min(impl_src.len())];
        assert!(
            find_window.contains("ReaderPlace"),
            "run_find no longer records the match"
        );
        let dialogs = std::fs::read_to_string(src_dir.join("dialogs.rs")).unwrap();
        assert!(dialogs.contains("pub(crate) fn keep_text_place"));
        assert!(dialogs.contains("on_kill_focus"));
        assert!(dialogs.contains("on_set_focus"));
        let article_window = std::fs::read_to_string(src_dir.join("article_window.rs")).unwrap();
        assert!(article_window.contains("keep_text_place(&reader)"));
    }

    #[test]
    fn dialogs_opened_from_the_reader_return_to_the_reader() {
        // Focus audit (2026-11-10): restore_focus only knew the
        // tree and list, so closing any dialog opened while
        // reading dropped focus into the article list. Python
        // gets wx's native restore back to the reader.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        let impl_src = main.split("mod ui_parity_tests").next().unwrap();
        let restore = impl_src.find("fn restore_focus(").unwrap();
        let body = &impl_src[restore..restore + 400];
        assert!(body.contains("state.focus_reader") && body.contains("MAIN_READER"));
        assert!(impl_src.contains("MAIN_READER.with(|r| r.set(Some(reader)))"));
        let reader_focus = impl_src.find("reader.on_set_focus").unwrap();
        assert!(impl_src[reader_focus..reader_focus + 300].contains("st.focus_reader = true"));
        for clear in [
            "tree.on_set_focus",
            "list.on_key_down",
            "list.on_item_focused",
            "search_box.on_set_focus",
        ] {
            let at = impl_src
                .find(clear)
                .unwrap_or_else(|| panic!("{clear} missing"));
            assert!(
                impl_src[at..at + 300].contains("focus_reader = false"),
                "{clear} no longer clears the reader restore target"
            );
        }
    }

    #[test]
    fn refresh_completion_keeps_focus_and_skips_unchanged_tree() {
        // Brandon's report (2026-11-09): a refresh completing
        // while he worked the article list moved keyboard
        // focus into the feed tree. Python rebuilds the tree
        // only when its content signature changed (a full
        // rebuild disturbs screen-reader focus), patches
        // labels in place on a counts-only change, and
        // ignores the synchronous selection events a rebuild
        // fires (_updating_tree/_updating_list — the port
        // skips them via try_borrow_mut). The completion
        // block must gate the rebuild, and capture/restore
        // the focused surface around the rebuilds that run.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        let impl_src = main.split("mod ui_parity_tests").next().unwrap();
        for needle in [
            "fn tree_signatures",
            "fn patch_tree_labels",
            "fn refresh_tree_gate",
            "tree_struct_sig",
            "refresh_tree_gate(&mut st, &tree)",
        ] {
            assert!(
                impl_src.contains(needle),
                "refresh lost its tree gate: {needle}"
            );
        }
        // Every drain arm that rebuilds the tree/list in the
        // background keeps the focus guard and the tree gate
        // (hosted sync dropped a reader-pane user into the tree,
        // NVDA log 2026-11-10).
        for arm in [
            "Ok(RefreshMsg::AllDone(path))",
            "Ok(RefreshMsg::ProviderAction(result))",
            "Ok(RefreshMsg::ProviderDone(name, result))",
        ] {
            let start = impl_src.find(arm).expect("drain arm missing");
            let window = &impl_src[start..(start + 6000).min(impl_src.len())];
            // Arm body: up to the next drain arm (AllDone is last,
            // its completion block follows the match).
            let body = &window[..window[arm.len()..]
                .find("Ok(RefreshMsg::")
                .map_or(window.len(), |i| i + arm.len())];
            for needle in [
                "focused_surface(&tree, &list, &reader, &search_tick)",
                "restore_surface(focused, &tree, &list, &reader, &search_tick)",
                "refresh_tree_gate(&mut st, &tree)",
            ] {
                assert!(body.contains(needle), "{arm} lost {needle}");
            }
            assert!(
                !body.contains("rebuild_tree(&mut st, &tree)"),
                "{arm} rebuilds the tree unconditionally"
            );
        }
        let live = impl_src
            .find("if !finished && incremental_feeds")
            .expect("live update missing");
        assert!(
            impl_src[live..(live + 3000).min(impl_src.len())]
                .contains("restore_surface(focused, &tree, &list, &reader, &search_tick)"),
            "live update lost its focus guard"
        );
        // The four selection/expansion handlers skip nested
        // programmatic events instead of panicking on the
        // already-borrowed State (every rebuild in the log
        // used to panic here).
        assert!(
            impl_src.matches("try_borrow_mut()").count() >= 4,
            "selection handlers lost their nested-event guard"
        );
    }

    #[test]
    fn rich_view_alt_and_f10_open_no_menu() {
        // Brandon's report (2026-11-13): pressing Alt while the
        // rich (WebView) view has focus opens the native menu loop,
        // but NVDA stays silent in it until the menu is closed, so
        // the user can never reach the menus that way. The key
        // bridge must swallow bare Alt / F10 in the view without
        // posting anything, and no menu-open message may survive.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        let impl_src = main.split("mod ui_parity_tests").next().unwrap();
        for forbidden in ["__menu", "SC_KEYMENU", "open_menu_bar_from_rich_view"] {
            assert!(
                !impl_src.contains(forbidden),
                "rich view must not open a menu: found {forbidden}"
            );
        }
        // The other escape keys still work: they stay posted.
        for needed in ["__focus_list", "__focus_tree", "__toggle_rich"] {
            assert!(
                impl_src.contains(needed),
                "rich view lost its escape key: {needed}"
            );
        }
    }

    #[test]
    fn miniflux_server_text_runs_the_site_postprocess() {
        // Brandon's report (2026-11-09): MacRumors footer and
        // rail junk survived in the reader. Miniflux server
        // content (live fetch-content arbitration plus stored
        // scraped bodies) bypassed the extraction
        // postprocess, so the site strips never saw it. The
        // arbitration must strip the server text before
        // comparing, and stored Miniflux bodies must strip
        // at display time.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        let impl_src = main.split("mod ui_parity_tests").next().unwrap();
        let arb = impl_src
            .find("fn arbitrate_full_text(")
            .expect("arbitration missing");
        let arb_window = &impl_src[arb..(arb + 2500).min(impl_src.len())];
        assert!(
            arb_window.contains("postprocess_extracted_text"),
            "arbitration no longer strips server text"
        );
        assert!(
            impl_src.contains("fn hosted_body_for_display("),
            "stored-body display strip missing"
        );
        assert!(
            impl_src.contains("strip_macrumors_boilerplate"),
            "MacRumors display strip missing"
        );
        // Selection, re-render, copy-text and the feed
        // description window all display stored bodies.
        assert!(
            impl_src.matches("hosted_body_for_display(").count() >= 5,
            "a stored-body surface bypasses the display strip"
        );
        let dialogs = std::fs::read_to_string(src_dir.join("dialogs.rs")).unwrap();
        assert!(
            dialogs.contains("hosted_body_for_display("),
            "article history bypasses the display strip"
        );
    }

    #[test]
    fn macrumors_local_feed_body_trailer_is_stripped_for_display() {
        // Owner's report (2026-12-14): MacRumors' own RSS bodies end
        // with linkback lines and a "first appeared on" trailer, so
        // the display strip runs for local feeds, not only Miniflux.
        let body = "Apple didn't say any were exploited.\nRelated Roundups: iOS 27, iPadOS 27\nRelated Forum: iOS 27\n\nThis article, \"iOS 27.3 Features\" first appeared on MacRumors.com\n\nDiscuss this article in our forums";
        let url = "https://www.macrumors.com/guide/ios-27-3-features/";
        for feed in ["42", "miniflux:7"] {
            assert_eq!(
                crate::hosted_body_for_display(feed, url, body, false),
                "Apple didn't say any were exploited."
            );
        }
    }

    #[test]
    fn refill_restores_the_reading_place() {
        // Brandon's report (2026-11-07): a refresh finishing
        // while he read through the list rebuilt the rows and
        // jumped him to the first article. Python captures the
        // focused/selected article ids before every rebuild
        // and restores them after (_capture_list_view_state /
        // _restore_list_view); the refill funnel must keep the
        // capture/restore bracket around the rebuild.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        assert!(main.contains("fn capture_list_place"));
        assert!(main.contains("fn restore_list_place"));
        let start = main.find("fn refill_articles").unwrap();
        let window = &main[start..(start + 2500).min(main.len())];
        let capture = window
            .find("capture_list_place(state, list)")
            .expect("refill does not capture the place");
        let inner = window
            .find("refill_inner(state, list)")
            .expect("refill_inner call missing");
        let restore = window
            .find("restore_list_place(state, list, &place)")
            .expect("refill does not restore the place");
        assert!(
            capture < inner && inner < restore,
            "capture/restore no longer bracket the refill"
        );
    }

    #[test]
    fn detect_audio_updates_the_row_in_place() {
        // Brandon's report (2026-11-07): when Detect Audio
        // attached audio, the completion handler refilled the
        // whole list, which dropped the selection and focus
        // back to the first article of the folder. Python
        // refreshes only the article's own row
        // (_refresh_article_in_list) — the port must update
        // the row's Media cell in place and never refill here.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        let start = main
            .find("Ok(RefreshMsg::AudioDetected(article_id, found))")
            .expect("AudioDetected handler missing");
        let window = &main[start..(start + 3000).min(main.len())];
        assert!(
            !window.contains("refill_articles"),
            "AudioDetected handler refills the list again"
        );
        assert!(
            window.contains("list_set_cell"),
            "AudioDetected handler no longer updates the row in place"
        );
    }

    #[test]
    fn menu_shortcut_labels_are_rendered_and_refreshed() {
        // Issue 5: menu items never carried their binding, so
        // NVDA announced no shortcut. The render pass must
        // exist and run both after the menu bar is built and
        // after the shortcuts dialog rebuilds the keymap.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        assert!(main.contains("fn refresh_shortcut_menu_labels"));
        let calls = main.matches("refresh_shortcut_menu_labels(").count();
        assert!(
            calls >= 3,
            "expected definition + 2 call sites, got {calls}"
        );
    }

    #[test]
    fn main_window_keeps_only_the_search_row() {
        // Brandon's report, 2026-11-09: the old
        // twenty-button panel trapped keyboard focus
        // after Alt+Tab — once focus landed on a button
        // there was no Tab path back to the feed tree or
        // article list, and only a restart recovered it.
        // The buttons are gone (every action lives in the
        // menus, the tree/article context menus or the
        // shortcut registry); only the in-view search
        // field and its Search button remain.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        let impl_src = main.split("mod ui_parity_tests").next().unwrap();
        assert!(impl_src.contains("let search_panel = Panel::builder(&frame)"));
        let on_panel = impl_src.matches("Button::builder(&search_panel)").count();
        assert_eq!(on_panel, 1, "{on_panel} buttons on the search panel");
        assert!(impl_src.contains("TextCtrl::builder(&search_panel)"));
        assert!(
            !impl_src.contains("btn_panel"),
            "the button panel must stay gone"
        );
    }

    #[test]
    fn search_row_has_keyboard_exit_and_hides_as_a_unit() {
        let main = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/main.rs"),
        )
        .unwrap();
        let src = main.split("mod ui_parity_tests").next().unwrap();
        assert!(src.contains("search_panel.show(false)"));
        assert!(src.contains("search_panel.show(show)"));
        assert!(!src.contains("search_box.show(show)"));
        assert!(src.contains("search_box.has_focus() || search_btn.has_focus()"));
        assert!(src.contains("code == 27"));
        assert!(src.contains("code == 9"));
        assert!(src.contains("if search_leaves_panel("));
    }

    #[test]
    fn search_keyboard_boundary_preserves_internal_traversal_and_modified_keys() {
        use blindrss_core::shortcuts::KeyModifiers;
        let plain = KeyModifiers::default();
        let shift = KeyModifiers {
            shift: true,
            ..plain
        };
        assert!(!search_leaves_panel(9, plain, true, false));
        assert!(search_leaves_panel(9, plain, false, true));
        assert!(search_leaves_panel(9, shift, true, false));
        assert!(!search_leaves_panel(9, shift, false, true));
        for (edit, button) in [(true, false), (false, true)] {
            assert!(search_leaves_panel(27, plain, edit, button));
            assert!(!search_leaves_panel(13, plain, edit, button));
            for mods in [
                KeyModifiers {
                    ctrl: true,
                    ..plain
                },
                KeyModifiers { alt: true, ..plain },
                KeyModifiers { cmd: true, ..plain },
            ] {
                assert!(!search_leaves_panel(9, mods, edit, button));
                assert!(!search_leaves_panel(27, mods, edit, button));
            }
        }
        assert!(!search_leaves_panel(27, plain, false, false));
        assert!(!search_leaves_panel(9, shift, false, false));
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "opens native windows; run explicitly with --test-threads=1"]
    fn native_activation_preserves_focused_descendant() {
        unsafe extern "system" {
            fn SendMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
        }
        let failures = Rc::new(RefCell::new(Vec::new()));
        let result = failures.clone();
        wxdragon::main(move |_| {
            let frame = Frame::builder()
                .with_title("BlindRSS focus regression")
                .build();
            let panel = Panel::builder(&frame).build();
            let tree = TreeCtrl::builder(&panel).build();
            let root = tree.add_root("All Articles", None, None).unwrap();
            tree.select_item(&root);
            let list = ListCtrl::builder(&panel)
                .with_style(ListCtrlStyle::Report)
                .build();
            list.insert_column(0, "Article", ListColumnFormat::Left, 200);
            list.insert_item(0, "Test article", None);
            let reader = TextCtrl::builder(&panel)
                .with_style(TextCtrlStyle::MultiLine | TextCtrlStyle::ReadOnly)
                .build();
            reader.set_value("First paragraph. Second paragraph.");
            let sizer = BoxSizer::builder(Orientation::Vertical).build();
            sizer.add(&tree, 1, SizerFlag::Expand, 0);
            sizer.add(&list, 1, SizerFlag::Expand, 0);
            sizer.add(&reader, 1, SizerFlag::Expand, 0);
            panel.set_sizer(sizer, true);
            frame.set_size(Size::new(600, 400));
            let other = Frame::builder().with_title("Focus regression peer").build();
            let other_text = TextCtrl::builder(&other).build();
            let (tx, _rx) = channel();
            hotkey::install(frame.get_handle() as isize, tx);
            // Inject the reported activation fallback, after wx has received
            // activation but before the native subclass returns to Windows.
            frame.on_activate(move |event| {
                if let wxdragon::event::WindowEventData::Activate(activation) = &event
                    && activation.is_active()
                {
                    tree.set_focus();
                }
                event.skip(true);
            });
            let timer: &'static Timer<Frame> = Box::leak(Box::new(Timer::new(&frame)));
            let phase = std::cell::Cell::new(0);
            timer.on_tick(move |_| {
                let step = phase.get();
                phase.set(step + 1);
                match step {
                    0 => {
                        frame.show(true);
                        hotkey::set_foreground(frame.get_handle() as isize);
                        list.set_focus();
                    }
                    1 | 4 => {
                        if !hotkey::foreground_is(frame.get_handle() as isize) {
                            failures.borrow_mut().push("main was not foreground");
                        }
                        other.show(true);
                        hotkey::set_foreground(other.get_handle() as isize);
                        other_text.set_focus();
                    }
                    2 | 5 => {
                        if !hotkey::foreground_is(other.get_handle() as isize) {
                            failures.borrow_mut().push("peer was not foreground");
                        }
                        hotkey::set_foreground(frame.get_handle() as isize);
                    }
                    3 => {
                        if !list.has_focus() {
                            failures.borrow_mut().push("list fell back to All Articles");
                        }
                        // A late wx default-focus clobber is repaired
                        // by the deferred half of the restore.
                        tree.set_focus();
                        if !hotkey::consume_activation_restore() {
                            failures
                                .borrow_mut()
                                .push("deferred restore had nothing pending");
                        }
                        if !list.has_focus() {
                            failures
                                .borrow_mut()
                                .push("deferred restore missed the list");
                        }
                        reader.set_focus();
                        reader.set_selection(6, 15);
                    }
                    6 => {
                        if !reader.has_focus() {
                            failures
                                .borrow_mut()
                                .push("reader fell back to All Articles");
                        }
                        if reader.get_selection() != (6, 15) {
                            failures.borrow_mut().push("reader selection moved");
                        }
                        list.set_focus();
                    }
                    7 => {
                        hotkey::set_foreground(other.get_handle() as isize);
                        other_text.set_focus();
                    }
                    8 => hotkey::set_foreground(frame.get_handle() as isize),
                    9 => {
                        reader.set_focus();
                        reader.set_selection(6, 15);
                        // User minimize arrives before focus is cleared;
                        // its later WM_ACTIVATE may no longer have a child.
                        unsafe {
                            SendMessageW(frame.get_handle() as isize, 0x0112, 0xf020, 0);
                        }
                    }
                    10 => unsafe {
                        SendMessageW(frame.get_handle() as isize, 0x0112, 0xf120, 0);
                        SendMessageW(frame.get_handle() as isize, 0x0006, 1, 0);
                    },
                    11 => {
                        if !reader.has_focus() || reader.get_selection() != (6, 15) {
                            failures.borrow_mut().push("minimize lost the reader place");
                        }
                        unsafe {
                            SendMessageW(frame.get_handle() as isize, 0x0006, 2, 0);
                        }
                        if !tree.has_focus() {
                            failures
                                .borrow_mut()
                                .push("mouse activation target overridden");
                        }
                        reader.show(false);
                        unsafe {
                            SendMessageW(frame.get_handle() as isize, 0x0006, 1, 0);
                        }
                        if !tree.has_focus() {
                            failures.borrow_mut().push("hidden reader stole focus");
                        }
                        reader.destroy();
                        unsafe {
                            SendMessageW(frame.get_handle() as isize, 0x0006, 1, 0);
                        }
                        if !tree.has_focus() {
                            failures.borrow_mut().push("destroyed reader stole focus");
                        }
                        timer.stop();
                        other.destroy();
                        frame.destroy();
                    }
                    _ => unreachable!(),
                }
            });
            timer.start(150, false);
        })
        .unwrap();
        assert!(result.borrow().is_empty(), "{:?}", result.borrow());
    }

    #[test]
    fn main_frame_routes_ctrl_arrows_to_the_player() {
        // Issue 9: during playback, Ctrl+Left/Right (seek)
        // and Ctrl+Up/Down (volume) did nothing from the main
        // window — Python routes them in its main-frame key
        // handler; the port's hook never had the block.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        assert!(main.contains("media_arrow_action(false, mods, code)"));
        assert!(main.contains("\"player.rewind\""));
        assert!(main.contains("\"player.volume_up\""));
    }

    #[test]
    fn auto_fulltext_delay_matches_python_v259_youtube_rule() {
        // Python v2.5.9 #151 (`_fulltext_debounce_ms_for`):
        // forced loads are immediate; a Windows YouTube
        // selection settles 3000 ms (the packaged yt-dlp
        // one-file unpack cost); everything else — including
        // macOS YouTube, where selection is the only trigger —
        // keeps the generic 350 ms.
        assert_eq!(auto_fulltext_delay_ms(true, true, true), 0);
        assert_eq!(auto_fulltext_delay_ms(true, false, false), 0);
        assert_eq!(auto_fulltext_delay_ms(false, true, true), 3000);
        assert_eq!(auto_fulltext_delay_ms(false, true, false), 350);
        assert_eq!(auto_fulltext_delay_ms(false, false, true), 350);
        assert_eq!(auto_fulltext_delay_ms(false, false, false), 350);
    }

    #[test]
    fn reader_cache_keys_separate_variants_and_carry_the_article_prefix() {
        // Audit 8 O07/G16: the translation variant is part of
        // the key (translated and original renderings never
        // collide), and every key for one article shares its
        // `id:` prefix so an image-alt change can invalidate
        // exactly that article's entries.
        let a = article("https://example.com/post", None);
        let plain = reader_cache_key(&a, false, "");
        let translated = reader_cache_key(&a, false, "::tr[grok:en]");
        let alt = reader_cache_key(&a, true, "");
        assert_ne!(plain, translated);
        assert_ne!(plain, alt);
        for key in [&plain, &translated, &alt] {
            assert!(
                key.starts_with("episode:"),
                "key {key} lacks the article prefix"
            );
        }
        let other = {
            let mut b = article("https://example.com/post", None);
            b.id = "other".into();
            reader_cache_key(&b, false, "")
        };
        assert!(!other.starts_with("episode:"));
    }

    #[test]
    fn rich_cache_keys_include_body_url_and_rendered_header() {
        let original = article("https://example.com/post", None);
        let key = rich_cache_key(&original);
        assert!(key.starts_with("episode:"));
        assert_ne!(key, reader_cache_key(&original, false, ""));
        let mut changed = original.clone();
        changed.content = Some("<p>Updated body</p>".into());
        assert_ne!(key, rich_cache_key(&changed));
        changed = original.clone();
        changed.url = "https://example.com/other".into();
        assert_ne!(key, rich_cache_key(&changed));
        changed = original.clone();
        changed.title.push_str(" updated");
        assert_ne!(key, rich_cache_key(&changed));
        changed = original.clone();
        changed.author = Some("Updated author".into());
        assert_ne!(key, rich_cache_key(&changed));
        changed = original;
        changed.date = Some("2026-11-15T12:00:00Z".into());
        assert_ne!(key, rich_cache_key(&changed));
    }

    #[test]
    fn copy_episode_link_prefers_playable_enclosure_over_homepage() {
        let a = article(
            "https://example.com/?source=podcast",
            Some("https://cdn.example/episode.mp3"),
        );
        assert_eq!(article_copy_url(&a), "https://cdn.example/episode.mp3");
        let a = article(
            "https://example.com/episode",
            Some("https://cdn.example/episode.mp3"),
        );
        assert_eq!(article_copy_url(&a), "https://example.com/episode");
    }

    #[test]
    fn youtube_watch_page_is_not_a_direct_copyable_media_link() {
        let a = article(
            "https://youtube.com/watch?v=abc",
            Some("https://youtube.com/watch?v=abc"),
        );
        assert!(!has_direct_media_link(&a));
        assert_eq!(article_copy_url(&a), a.url);
    }

    #[test]
    fn python_remembered_views_restore_through_app_routing() {
        // Audit 8 G20: Python-written category + filter prefix.
        let (selected, filter) = restored_view_state("unread:category:News / Tech");
        assert_eq!(selected.as_deref(), Some("cat:News / Tech"));
        assert_eq!(filter, 1);
        let (selected, filter) = restored_view_state("read:feed-42");
        assert_eq!(selected.as_deref(), Some("feed-42"));
        assert_eq!(filter, 2);
        // Deleted has a real tree node (Forgejo #6): a stored
        // `deleted:all` — including a Python-migrated one —
        // restores onto it instead of collapsing to All.
        let (selected, filter) = restored_view_state("deleted:all");
        assert_eq!(selected.as_deref(), Some("deleted:all"));
        assert_eq!(filter, 0);
        assert_eq!(remembered_view_value(Some("deleted:all"), 0), "deleted:all");
        let (selected, _) = restored_view_state("favorites:all");
        assert_eq!(selected.as_deref(), Some("favorites:all"));
        // Saving a Rust selection writes the Python format.
        assert_eq!(
            remembered_view_value(Some("cat:News / Tech"), 1),
            "unread:category:News / Tech"
        );
        assert_eq!(remembered_view_value(None, 0), "all");
        assert_eq!(remembered_view_value(Some("smart:7"), 1), "smart:7");
    }

    #[test]
    fn youtube_recommendation_view_scopes() {
        // Audit 8 Task 10 (D19/D20): which views include the
        // account's recommendations, and which Mark All Read
        // scopes persist to their table.
        let mut cfg = blindrss_core::config::Config::default();
        cfg.set_path(
            "youtube_account_refresh_token",
            serde_json::json!("refresh-token-task10"),
        );
        cfg.set_path(
            "youtube_account_category",
            serde_json::json!("Media / YouTube"),
        );
        // The account category and its ancestors include them;
        // siblings and unrelated categories do not.
        assert!(category_includes_recommendations(&cfg, "Media / YouTube"));
        assert!(category_includes_recommendations(&cfg, "Media"));
        assert!(!category_includes_recommendations(&cfg, "Media / You"));
        assert!(!category_includes_recommendations(&cfg, "News"));
        // Mark scopes: All and the dedicated feed take the
        // current snapshot, Favorites takes favorites, a plain
        // feed takes none.
        let (account, fav) = recommendations_mark_scope(&cfg, None).unwrap();
        assert!(!account.is_empty() && !fav);
        let (_, fav) = recommendations_mark_scope(&cfg, Some("favorites:all")).unwrap();
        assert!(fav);
        let (_, fav) = recommendations_mark_scope(
            &cfg,
            Some(blindrss_core::youtube_account::RECOMMENDATIONS_FEED_ID),
        )
        .unwrap();
        assert!(!fav);
        let (_, fav) = recommendations_mark_scope(&cfg, Some("cat:Media")).unwrap();
        assert!(!fav);
        assert!(recommendations_mark_scope(&cfg, Some("cat:News")).is_none());
        assert!(recommendations_mark_scope(&cfg, Some("some-feed-id")).is_none());
        assert!(recommendations_mark_scope(&cfg, Some("smart:3")).is_none());
        // Signed out: no scope anywhere.
        let cfg = blindrss_core::config::Config::default();
        assert!(recommendations_mark_scope(&cfg, None).is_none());
    }

    #[test]
    fn mark_all_prompts_distinguish_global_and_node_scopes() {
        // Audit 8 G05: Python's main command asks globally,
        // tree context commands name their node (feed title
        // when known, category path, "this feed" fallback).
        assert_eq!(
            mark_all_prompt(None, None),
            "Mark all items in all feeds as read?"
        );
        assert_eq!(
            mark_all_prompt(Some("cat:News / Tech"), None),
            "Mark all items in category \"News / Tech\" as read?"
        );
        assert_eq!(
            mark_all_prompt(Some("feed-42"), Some("Daily Show")),
            "Mark all items in \"Daily Show\" as read?"
        );
        assert_eq!(
            mark_all_prompt(Some("feed-42"), None),
            "Mark all items in this feed as read?"
        );
        assert_eq!(
            mark_all_prompt(Some("feed-42"), Some("  ")),
            "Mark all items in this feed as read?"
        );
    }

    #[test]
    fn each_view_keeps_its_own_list_place() {
        // Reported 2026-11-09: visiting a folder and returning moved All
        // Articles to the article that folder was on.
        let at = |id: &str| ListPlace {
            selected_id: Some(id.to_string()),
            focused_id: Some(id.to_string()),
            on_placeholder: false,
            follow_top: false,
        };
        let mut shown = None;
        let mut places = std::collections::HashMap::new();
        let all: Option<String> = None;
        let folder = Some("cat:Tech".to_string());
        // First fill of All Articles: unvisited top.
        let (p, switched) = switch_view_place(&mut shown, &mut places, all.clone(), at("x"));
        assert!(switched && p.follow_top && p.focused_id.is_none());
        // Refill of the same view keeps what was captured.
        let (p, switched) = switch_view_place(&mut shown, &mut places, all.clone(), at("a7"));
        assert!(!switched && p.focused_id.as_deref() == Some("a7"));
        // To a folder: All Articles' place is kept, the folder starts fresh.
        let (p, _) = switch_view_place(&mut shown, &mut places, folder.clone(), at("a7"));
        assert!(p.follow_top && p.selected_id.is_none());
        // Land on b3 in the folder, go back: All Articles is on a7, not b3.
        let (p, switched) = switch_view_place(&mut shown, &mut places, all.clone(), at("b3"));
        assert!(switched);
        assert_eq!(p.focused_id.as_deref(), Some("a7"));
        assert_eq!(p.selected_id.as_deref(), Some("a7"));
        // And the folder remembers b3.
        let (p, _) = switch_view_place(&mut shown, &mut places, folder, at("a7"));
        assert_eq!(p.focused_id.as_deref(), Some("b3"));
    }

    #[test]
    fn view_query_maps_tree_values_to_scopes() {
        // Audit 8 G03/G04: the tree's data values become core
        // scopes, and the filter/sort/search state rides along.
        fn base_state() -> State {
            State {
                db: None,
                store_path: PathBuf::new(),
                feeds: Vec::new(),
                articles: Vec::new(),
                selected_feed: None,
                selected_article: None,
                refreshing: false,
                focus_list: false,
                focus_reader: false,
                remember_last_feed: false,
                cancel_refresh: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                refresh_stopped: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                last_refresh_end: None,
                sched_attempts: std::collections::HashMap::new(),
                refresh_paused_until: None,
                read_filter: 1,
                media_filter: 2,
                sort_by: "name".to_string(),
                sort_ascending: true,
                collapse_duplicate_titles: false,
                view_total: -1,
                search_terms: vec!["rust".to_string()],
                search_title_only: true,
                ctx_mark: None,
                find_query: String::new(),
                search_focused: false,
                expanded_cats: std::collections::HashSet::new(),
                collapsed_cats: std::collections::HashSet::new(),
                cols_sig: String::new(),
                refill_pending: false,
                list_rows: ListRows::default(),
                shown_view: None,
                view_places: std::collections::HashMap::new(),
                menu_label_bases: std::collections::HashMap::new(),
                refresh_new: Vec::new(),
                refresh_new_total: 0,
                refresh_failed: false,
                refresh_total: 0,
                refresh_seen: std::collections::HashSet::new(),
                pending_play: None,
                pending_queue: None,
                pending_play_gen: 0,
                reader_cache: blindrss_core::reader_cache::ReaderCache::default(),
                rich_reader: blindrss_core::reader_cache::RichReaderCache::default(),
                reader_generation: 0,
                auto_load: None,
                pending_fulltext: None,
                row_annotations: RowAnnotations::default(),
                deferred_title_row: None,
                live_status_shown: String::new(),
                media_column: None,
                reader_place: ReaderPlace::default(),
                pending_restore: None,
                tree_struct_sig: String::new(),
                tree_counts_sig: String::new(),
            }
        }
        use blindrss_core::db::ViewScope;
        let mut st = base_state();
        let q = view_query(&st);
        assert_eq!(q.scope, ViewScope::All);
        assert_eq!(q.read_filter, 1);
        assert_eq!(q.media_filter, 2);
        assert_eq!(q.sort_by, "name");
        assert!(q.ascending);
        assert_eq!(q.search_terms, ["rust"]);
        assert!(q.search_title_only);

        st.selected_feed = Some("cat:News / Tech".to_string());
        assert_eq!(
            view_query(&st).scope,
            ViewScope::Category("News / Tech".to_string())
        );
        st.selected_feed = Some("smart:7".to_string());
        assert_eq!(view_query(&st).scope, ViewScope::Smart("7".to_string()));
        st.selected_feed = Some("favorites:all".to_string());
        assert_eq!(view_query(&st).scope, ViewScope::Favorites);
        // Forgejo #6: the Deleted tree node maps to the real
        // Deleted scope — never to a feed literally named
        // "deleted:all".
        st.selected_feed = Some("deleted:all".to_string());
        assert_eq!(view_query(&st).scope, ViewScope::Deleted);
        assert_eq!(single_feed_view_id(&st), None);
        st.selected_feed = Some("feed-42".to_string());
        assert_eq!(
            view_query(&st).scope,
            ViewScope::Feed("feed-42".to_string())
        );
    }

    #[test]
    fn deleted_view_never_takes_feed_scoped_effects() {
        // Forgejo #6 guards (pure halves): a refresh landing in
        // another feed never refills the Deleted view, the
        // deleted id is recognised as the built-in view, and
        // Mark All Read scopes never classify it as a feed.
        assert!(blindrss_core::db::is_deleted_view_id("deleted:all"));
        assert!(blindrss_core::db::is_deleted_view_id("deleted:feed-1"));
        assert!(!blindrss_core::db::is_deleted_view_id("feed-1"));
        assert!(!blindrss_core::db::is_deleted_view_id(""));
        assert!(!feed_affects_view(
            Some("deleted:all"),
            "feed-1",
            Some("News")
        ));
        assert!(feed_affects_view(None, "feed-1", Some("News")));
    }

    #[test]
    fn youtube_recommendations_merge_in_date_order() {
        // Audit 8 D19: merged views interleave recommendations
        // with RSS articles by stored date, newest first.
        let mk = |id: &str, date: &str| Article {
            id: id.into(),
            feed_id: "f".into(),
            title: id.into(),
            url: String::new(),
            content: None,
            description: None,
            date: Some(date.into()),
            author: None,
            is_read: false,
            is_favorite: false,
            media_url: None,
            media_type: None,
        };
        let base = vec![
            mk("new", "2026-11-03T10:00:00+00:00"),
            mk("old", "2026-11-01T10:00:00+00:00"),
        ];
        let extra = vec![mk("mid", "2026-11-02T10:00:00+00:00")];
        let merged = merge_recommendations(base, extra);
        let ids: Vec<&str> = merged.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["new", "mid", "old"]);
    }

    #[test]
    fn deleted_rows_leave_only_on_success() {
        // Audit 8 G07: a failed restore/purge keeps its row in
        // the Deleted Articles list; only succeeded rows leave,
        // order otherwise preserved. Identity is (feed, article).
        let mk = |feed: &str, id: &str| Article {
            id: id.into(),
            feed_id: feed.into(),
            title: format!("T{id}"),
            url: String::new(),
            content: None,
            description: None,
            date: None,
            author: None,
            is_read: false,
            is_favorite: false,
            media_url: None,
            media_type: None,
        };
        let rows = vec![mk("f1", "a"), mk("f2", "a"), mk("f1", "b")];
        let kept = retain_failed_deleted_rows(rows, &[("f2".to_string(), "a".to_string())]);
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].feed_id, "f1");
        assert_eq!(kept[0].id, "a");
        assert_eq!(kept[1].id, "b");
        // Display title falls back title -> url -> placeholder.
        let mut bare = mk("f1", "x");
        bare.title = String::new();
        assert_eq!(deleted_display_title(&bare), "(deleted article)");
        bare.url = "https://example.com/x".into();
        assert_eq!(deleted_display_title(&bare), "https://example.com/x");
    }

    #[test]
    fn finished_feed_refills_only_views_it_can_appear_in() {
        // Live refresh (Brandon's report, 2026-11-09):
        // each finished feed refills the article list at
        // once when its rows can appear in the current
        // view — never only at AllDone.
        assert!(feed_affects_view(None, "f1", Some("News")));
        assert!(feed_affects_view(Some("f1"), "f1", Some("News")));
        assert!(!feed_affects_view(Some("f2"), "f1", Some("News")));
        assert!(feed_affects_view(Some("cat:News"), "f1", Some("News")));
        assert!(feed_affects_view(
            Some("cat:News"),
            "f1",
            Some("News / Tech")
        ));
        assert!(!feed_affects_view(Some("cat:News"), "f1", Some("Sports")));
        assert!(!feed_affects_view(
            Some("cat:News / Tech"),
            "f1",
            Some("News")
        ));
        assert!(!feed_affects_view(Some("cat:News"), "f1", Some("Newsroom")));
        assert!(feed_affects_view(Some("cat:Uncategorized"), "f1", None));
        assert!(feed_affects_view(Some("cat:Uncategorized"), "f1", Some("")));
        assert!(!feed_affects_view(
            Some("cat:Uncategorized"),
            "f1",
            Some("News")
        ));
        assert!(!feed_affects_view(
            Some("favorites:all"),
            "f1",
            Some("News")
        ));
        assert!(!feed_affects_view(
            Some(blindrss_core::youtube_account::RECOMMENDATIONS_FEED_ID),
            "f1",
            Some("News")
        ));
        assert!(feed_affects_view(Some("smart:3"), "f1", Some("News")));
    }

    #[test]
    fn refresh_drain_updates_views_per_feed() {
        // The drain must keep its per-feed live update:
        // finished feeds collect for the tick, the tree
        // gate runs before AllDone, and the refill is
        // scoped to views the feed can appear in.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        assert!(main.contains("fn feed_affects_view"));
        assert!(main.contains("fn refresh_tree_gate"));
        assert!(main.contains("incremental_feeds"));
    }

    #[test]
    fn refresh_completion_counts_every_tick() {
        // The completion figure used to be a per-tick local:
        // only feeds finishing on the AllDone tick counted,
        // so "Refresh complete: N new articles" undercounted
        // whenever a refresh spanned ticks (always, with 54
        // feeds). The count accumulates in state across the
        // whole batch and the completion takes it from there.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        let impl_src = main.split("mod ui_parity_tests").next().unwrap();
        assert!(impl_src.contains("refresh_new_total"));
        assert!(impl_src.contains("std::mem::take(&mut st.refresh_new_total)"));
        assert!(
            !impl_src.contains("Refresh complete: {new_total}"),
            "completion still reads the per-tick local"
        );
    }

    #[test]
    fn registry_existing_actions_have_menu_routes() {
        for id in [
            "article.copy_text",
            "article.download_as",
            "article.toggle_read",
            "view.rich_view",
            "sort.description",
            "sort.status",
            "feeds.edit_selected",
            "tools.settings",
            "help.user_guide",
            "help.view_changelog",
        ] {
            assert!(shortcut_menu_id(id).is_some(), "missing route: {id}");
        }
        assert_eq!(shortcut_menu_id("not.a.command"), None);
    }

    #[test]
    fn every_fixed_menu_id_answers_f1_with_a_real_section() {
        // Context-sensitive F1 in menus (Python
        // gui/help_context.py): the shared table inverts
        // exactly, and every fixed id the menu bar, context
        // menus and tray build resolves to a guide section
        // that exists — a new menu item without a topic fails
        // here instead of answering F1 with the generic guide.
        for (command, id) in SHORTCUT_MENU_IDS {
            assert_eq!(shortcut_menu_id(command), Some(*id));
            assert_eq!(command_for_menu_id(*id), Some(*command), "{command}");
        }
        let src = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/main.rs"),
        )
        .unwrap();
        let mut checked = 0;
        for line in src.lines() {
            let Some(rest) = line.strip_prefix("const M_") else {
                continue;
            };
            let Some((_, value)) = rest.split_once("= ") else {
                continue;
            };
            let Ok(id) = value.trim_end_matches(';').trim().parse::<i32>() else {
                continue;
            };
            if id == M_CHAPTER_LINK_COUNT {
                continue; // a range length, not an item
            }
            let topic =
                topic_for_menu_id(id).unwrap_or_else(|| panic!("menu id {id} has no help topic"));
            assert!(
                blindrss_core::help_topics::is_known_topic(topic),
                "menu id {id} -> unknown topic {topic}"
            );
            checked += 1;
        }
        assert!(checked > 100, "only {checked} menu ids scanned");
        // Spot checks across the surfaces, including the
        // generated Chapter Links range and the wx stock and
        // tray ids, and an id that is none of ours.
        assert_eq!(topic_for_menu_id(M_IMPORT_OPML), Some("import-opml"));
        assert_eq!(
            topic_for_menu_id(M_DELETE_ARTICLE),
            Some("deleted-articles")
        );
        // Deleted-view Restore (Forgejo #6, not registry-backed):
        // resolves by id even though its label carries a live
        // count, and the English label template resolves too.
        assert_eq!(
            topic_for_menu_id(M_RESTORE_ARTICLE),
            Some("deleted-articles")
        );
        assert_eq!(
            blindrss_core::help_topics::topic_for_menu_label("Restore 4 Articles"),
            Some("deleted-articles")
        );
        assert_eq!(
            blindrss_core::help_topics::topic_for_menu_label("Delete 3 Articles Permanently\tDel"),
            Some("deleted-articles")
        );
        // The label fallback is English-only by design (core
        // `topic_for_menu_label`): a translated shown label
        // answers nothing there, which is exactly why the
        // id-first resolution above carries menus in every
        // locale and the label path only ever sees id-less
        // submenu titles.
        assert_eq!(
            blindrss_core::help_topics::topic_for_menu_label("Restaurar 4 artículos"),
            None
        );
        assert_eq!(topic_for_menu_id(M_SPEED_UP), Some("playback-speed"));
        assert_eq!(
            topic_for_menu_id(M_CHAPTER_LINK_BASE + 37),
            Some("chapters")
        );
        assert_eq!(topic_for_menu_id(5032), Some("clipboard"));
        assert_eq!(topic_for_menu_id(2302), Some("refreshing"));
        // Player window menus (player.rs PCM_*): Chapters
        // menu-bar items, the popup items and jump items.
        assert_eq!(topic_for_menu_id(2961), Some("chapters"));
        assert_eq!(topic_for_menu_id(2964), Some("chapters"));
        assert_eq!(topic_for_menu_id(3000), Some("chapters"));
        assert_eq!(topic_for_menu_id(3999), Some("chapters"));
        assert_eq!(topic_for_menu_id(9999), None);
        assert_eq!(topic_for_menu_id(-1), None);
    }

    #[test]
    fn help_menu_offers_the_full_changelog() {
        // Brandon's request, 2026-11-10: Help > View
        // Changelog covers EVERY version — and his call on
        // 2026-11-13: show it the BlindRadio way, as one
        // HTML page in the default browser, not in an
        // in-app two-pane viewer. app/build.rs converts the
        // repo's own CHANGELOG.md (never a per-app copy)
        // into a deflated page embedded in the binary;
        // help::show_changelog writes it to the temp folder
        // and launches the default application on it.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        let help = std::fs::read_to_string(src_dir.join("help.rs")).unwrap();
        let build = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("build.rs"),
        )
        .unwrap();
        assert!(
            main.contains("\"View &Changelog\""),
            "the Help menu lost View Changelog"
        );
        assert!(
            main.contains("help::show_changelog(&frame_changelog)"),
            "View Changelog is not dispatched"
        );
        assert!(
            build.contains("convert_deflated") && build.contains("\"../CHANGELOG.md\""),
            "build.rs does not convert the repo CHANGELOG.md"
        );
        assert!(
            help.contains("OUT_DIR") && help.contains("changelog.html"),
            "help.rs does not embed the converted page"
        );
        assert!(
            help.contains("launch_default_application"),
            "the changelog page is not opened in the default browser"
        );
        assert!(
            !help.contains("render_changelog_text"),
            "the in-app changelog viewer is back"
        );
    }

    #[test]
    fn clipboard_copies_flush_so_they_survive_exit() {
        // Brandon's report, 2026-11-15: copy a feed URL,
        // close BlindRSS, and the clipboard is empty — the
        // copy was owned by the process and died with it.
        // Every programmatic copy goes through
        // copy_to_clipboard, which flushes (the BlindRadio
        // pattern); no bare set_text may remain.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for name in ["main.rs", "dialogs.rs", "article_window.rs", "player.rs"] {
            let src = std::fs::read_to_string(src_dir.join(name)).unwrap();
            let impl_src = src.split("#[cfg(test)]").next().unwrap();
            assert!(
                !impl_src.contains("Clipboard::get().set_text"),
                "{name} writes the clipboard without flushing"
            );
        }
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        let start = main.find("pub(crate) fn copy_to_clipboard").unwrap();
        let helper = &main[start..start + 700];
        assert!(
            helper.contains("clipboard.flush()"),
            "the copy helper does not flush"
        );
        assert!(
            helper.contains("clipboard.open()"),
            "the copy helper does not open"
        );
    }

    #[test]
    fn article_window_loads_always_resolve() {
        // Brandon's report, 2026-11-15: ticking HTML view
        // left the article window on "Loading article..."
        // forever. The worker now answers even on a panic
        // (catch_unwind), and the window's timer enforces a
        // deadline that resolves the window with the
        // failure presentation.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let win = std::fs::read_to_string(src_dir.join("article_window.rs")).unwrap();
        assert!(
            win.contains("catch_unwind"),
            "the load worker can still die silently"
        );
        assert!(win.contains("LOAD_DEADLINE"), "no load deadline");
        assert!(
            win.contains("Loading this article took too long"),
            "no timeout outcome"
        );
    }

    #[test]
    fn find_keys_belong_to_the_article_text_only() {
        // Brandon's report, 2026-11-15: Ctrl+F / F3 / Shift+F3 ran
        // from the feed tree and article list (and found nothing
        // there). The CHAR_HOOK must hand them back to the focused
        // control unless the article text has focus.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        let code = main.split("#[cfg(test)]").next().unwrap();
        let guard = code
            .find("w.get_handle() as usize == f1_reader")
            .expect("Find pair is gated on the reader");
        let gate = &code[guard..];
        assert!(gate.contains("\"Ctrl+F\" | \"F3\" | \"Ctrl+G\" | \"Shift+F3\""));
        assert!(gate.find("ev.skip(true)").unwrap() < gate.find("h_find();").unwrap());
    }

    #[test]
    fn rich_view_focus_can_always_leave_the_page() {
        // Brandon's report, 2026-11-15: in the rich view
        // Shift+Tab and F6 could not reach the list or tree,
        // and the rich article window sat on "Loading
        // article...". The bridge owns both tab-stop edges, the
        // frame owns F6 / Escape on the WebView host, the
        // article window carries the bridge, and focus follows
        // the visible reader instead of a hidden one.
        let js = RICH_VIEW_KEYS_JS;
        assert!(
            js.contains("a===s[0]"),
            "Shift+Tab off the first link escapes the page"
        );
        assert!(
            js.contains("post('__tab_out')"),
            "Tab off the last link escapes the page"
        );
        assert!(js.contains("post('__escape')"), "Escape is not bridged");
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        let impl_src = main.split("#[cfg(test)]").next().unwrap();
        assert!(impl_src.contains("\"__focus_tree\" | \"__tab_out\""));
        assert!(impl_src.contains("Rich view host fallback"));
        assert!(impl_src.contains("if show && reader_had_focus"));
        let win = std::fs::read_to_string(src_dir.join("article_window.rs")).unwrap();
        assert!(!win.contains("add_script_message_handler("));
        assert!(win.contains("crate::RICH_VIEW_KEYS_JS"));
        assert!(win.contains("Some(\"__escape\")"));
        assert!(
            win.matches(".set_focus()").count() >= 3,
            "a shown rich reader must take focus from the hidden plain one"
        );
    }

    #[test]
    fn unread_split_reaches_tray_and_shortcut() {
        // Forgejo #2: the tray text shows the unread split
        // next to the name, and the remappable Announce
        // Unread command reports it.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        let impl_src = main.split("#[cfg(test)]").next().unwrap();
        assert!(impl_src.contains("tray_tooltip"), "tray text never updated");
        assert_eq!(
            shortcut_menu_id("tools.announce_unread"),
            Some(M_ANNOUNCE_UNREAD),
            "the Announce Unread command is not routed"
        );
        assert!(
            impl_src.contains("unread_announcement"),
            "the Announce Unread action never speaks"
        );
        let data = blindrss_core::shortcuts::commands();
        assert!(
            data.iter().any(|c| c.id == "tools.announce_unread"),
            "the Announce Unread command is missing from the registry"
        );
    }

    #[test]
    fn menu_command_ids_are_unique() {
        // Brandon's report, 2026-11-13: Feeds > Detect Feeds
        // on Page did nothing at all. M_DETECT_PAGE and
        // M_STOP_CAST were both 2207, and the frame's menu
        // handler dispatches by first match, so the item ran
        // Stop AirPlay Cast — a silent no-op with no cast
        // running. Every M_* command id must be unique, or
        // one menu item silently becomes another.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        let impl_src = main.split("mod ui_parity_tests").next().unwrap();
        let mut seen: std::collections::HashMap<i64, String> = std::collections::HashMap::new();
        for line in impl_src.lines() {
            let line = line.trim();
            let Some(rest) = line.strip_prefix("const M_") else {
                continue;
            };
            let Some((name, value)) = rest.split_once(": i32 = ") else {
                continue;
            };
            let Ok(id) = value.trim_end_matches(';').trim().parse::<i64>() else {
                continue;
            };
            if let Some(other) = seen.insert(id, name.to_string()) {
                panic!("menu id {id} is used by both M_{other} and M_{name}");
            }
        }
        assert!(seen.len() > 50, "the scan found too few menu ids");
    }

    #[test]
    fn add_feed_dialog_wires_escape_explicitly() {
        // Brandon's report, 2026-11-13: Escape did not close
        // the Add Feed dialog; cancelling took a trip to the
        // Cancel button. The dialog now binds CHAR_HOOK and
        // ends the modal with the cancel code on Escape,
        // like the modeless windows do.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let dialogs = std::fs::read_to_string(src_dir.join("dialogs.rs")).unwrap();
        let start = dialogs.find("pub fn show_add_feed").unwrap();
        let end = dialogs[start..]
            .find("pub fn show_detected_feed_choice")
            .map(|i| start + i)
            .unwrap();
        let body = &dialogs[start..end];
        assert!(
            body.contains("EventType::CHAR_HOOK"),
            "show_add_feed has no CHAR_HOOK binding"
        );
        assert!(
            body.contains("get_key_code().unwrap_or(0) == 27"),
            "show_add_feed does not check for Escape"
        );
        assert!(
            body.contains("d.end_modal(5101)"),
            "show_add_feed's Escape path does not end the modal as cancel"
        );
    }

    #[test]
    fn audit11_youtube_account_dialog_is_the_full_dialog() {
        // A11-01: Python's YouTubeAccountDialog — status,
        // Sign In / Open Sign-in Page / Copy Code / Sign Out,
        // the auto-update check box saved on toggle, the
        // category with Change Category..., Update Account
        // Now, Close. Guards against shrinking back to the
        // sign-in-only dialog.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let dialogs = std::fs::read_to_string(src_dir.join("dialogs.rs")).unwrap();
        for needle in [
            "\"YouTube Account\"",
            "YouTube account status",
            "Sign In...",
            "Open Sign-in Page",
            "Copy Code",
            "Sign Out",
            "Update subscriptions and recommendations automatically (every 15 minutes)",
            "youtube_account_auto_add",
            "YouTube account category:",
            "Change Category...",
            "Update Account Now",
            "Signed out. Feeds already added stay in BlindRSS.",
            "fn youtube_account_sync",
            "fn pick_youtube_category",
        ] {
            assert!(dialogs.contains(needle), "dialogs.rs missing {needle}");
        }
    }

    #[test]
    fn audit11_settings_browse_buttons_detected_labels_and_cookies_import() {
        // A11-02/03/04: Browse buttons with accessible names
        // on the settings path fields, the "Detected ..."
        // readouts filled off the UI thread, and the YouTube
        // page's guided cookies import.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let settings = std::fs::read_to_string(src_dir.join("settings.rs")).unwrap();
        for needle in [
            "fn add_field_browse",
            "Browse for download folder",
            "Browse for playback cache folder",
            "Browse for cookies file",
            "Browse for automatic backup folder",
            "&tools_group, \"FFmpeg\"",
            "&tools_group, \"FFprobe\"",
            "&tools_group, \"yt-dlp\"",
            "fn add_detected_label",
            "Import from browser...",
            "fn show_import_cookies_from_browser",
            "Get cookies.txt LOCALLY",
            "Find my export",
        ] {
            assert!(settings.contains(needle), "settings.rs missing {needle}");
        }
    }

    #[test]
    fn audit11_search_filter_about_exclude_and_seek_limit_wiring() {
        // A11-05/06/08/09 in dialogs.rs, A11-07 in player.rs,
        // A11-12 in main.rs.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let dialogs = std::fs::read_to_string(src_dir.join("dialogs.rs")).unwrap();
        for needle in [
            "Filter Results:",
            "Filter results by site",
            "resolve_quick_url_title_cached",
            "supports_quick_url_title",
            "Follow me on GitHub (@serrebidev)",
            "Visit Repository",
            "View Changelog",
            "Feeds are checked by default.",
            "Check All",
            "Uncheck All",
            "No feeds available.",
        ] {
            assert!(dialogs.contains(needle), "dialogs.rs missing {needle}");
        }
        let player = std::fs::read_to_string(src_dir.join("player.rs")).unwrap();
        assert!(
            player.contains("fn announce_seek_limit"),
            "player.rs missing the seek-limit announcer"
        );
        assert!(
            player.matches("announce_seek_limit(&m,").count() >= 4,
            "seek-limit announcement is not wired at the seek sites"
        );
        let main = std::fs::read_to_string(src_dir.join("main.rs")).unwrap();
        let impl_src = main.split("mod ui_parity_tests").next().unwrap();
        assert!(impl_src.contains("Add to &Favorites"), "Add label missing");
        assert!(
            impl_src.contains("Remove from &Favorites"),
            "Remove label missing"
        );
        assert!(
            !impl_src.contains("Toggle &Favorite"),
            "the state-blind Toggle label is back"
        );
    }
}
