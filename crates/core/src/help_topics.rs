//! F1 help-topic registry, ported from Python core/help_topics.py.
//! Maps commands, dialogs, notebook pages, menus and context-menu
//! labels to user-guide section ids. Generated from the Python
//! module so the tables cannot drift apart silently.

pub const DEFAULT_TOPIC: &str = "user-guide";

/// (id, English title) of every guide section, in document order.
pub const TOPICS: &[(&str, &str)] = &[
    ("user-guide", "BlindRSS User Guide"),
    ("getting-started", "Getting Started"),
    ("main-window", "The Main Window"),
    ("feed-tree", "Feeds and Folders List"),
    ("article-list", "Article List"),
    ("reading-pane", "Reading Pane"),
    ("article-window", "Article Window"),
    ("search-field", "Search Field"),
    ("status-bar", "Status Bar"),
    ("context-menus", "Context Menus"),
    ("adding-feeds", "Adding a Feed"),
    ("detect-feeds", "Detecting Feeds on a Page"),
    ("find-podcast", "Finding Podcasts and RSS Feeds"),
    ("podcast-directories", "Podcast and Feed Directories"),
    ("subscribing", "Subscribing to a Search Result"),
    ("podcast-archive", "Podcast Archive"),
    ("video-search", "Video Search"),
    ("open-article-url", "Opening an Article by URL"),
    ("open-media-url", "Opening a Media URL"),
    ("removing-feeds", "Removing a Feed"),
    ("feed-properties", "Feed Properties"),
    ("categories", "Categories and Subcategories"),
    ("category-properties", "Category Properties"),
    ("refreshing", "Refreshing Feeds"),
    ("feed-errors", "Feeds with Errors"),
    ("rss-log", "RSS Log"),
    ("import-opml", "Importing OPML"),
    ("export-opml", "Exporting OPML"),
    (
        "import-youtube-takeout",
        "Importing a YouTube Takeout Archive",
    ),
    ("persistent-search", "Persistent Searches"),
    ("smart-folders", "Smart Folders"),
    ("filter-rules", "Filter Rules"),
    ("article-filter", "Article Filter"),
    ("sorting", "Sorting Articles"),
    ("list-headers", "Article List Columns"),
    ("opening-articles", "Opening Articles"),
    ("read-status", "Read and Unread Articles"),
    ("favorites", "Favorites"),
    ("deleted-articles", "Deleted Articles"),
    ("full-text", "Full-Text Article Recovery"),
    ("rich-view", "Rich Full-Text View"),
    ("youtube", "YouTube Videos"),
    ("forums", "Forum and Discussion Threads"),
    ("clipboard", "Cut, Copy, and Paste"),
    ("player", "The Built-in Player"),
    ("player-controls", "Player Controls"),
    ("player-shortcuts", "Player Keyboard Shortcuts"),
    ("playback-speed", "Playback Speed"),
    ("equalizer", "Equalizer"),
    ("chapters", "Chapters"),
    ("play-queue", "Play Queue"),
    ("casting", "Casting to Other Devices"),
    ("silence-skipping", "Skip Silence"),
    ("downloads", "Downloading Media"),
    ("settings", "Settings"),
    ("settings-general", "Settings: General"),
    ("settings-feeds", "Settings: Feeds and Articles"),
    ("settings-youtube", "Settings: YouTube"),
    ("settings-media-player", "Settings: Media Player"),
    ("settings-provider", "Settings: Provider"),
    ("settings-notifications", "Settings: Notifications"),
    ("settings-translate", "Settings: Translate"),
    ("settings-list-headers", "Settings: List Headers"),
    ("settings-advanced", "Settings: Advanced"),
    ("settings-captcha", "Settings: CAPTCHA Solving"),
    ("providers", "Online Accounts and Providers"),
    ("notifications", "Notifications"),
    ("translation", "Article Translation"),
    ("site-cookies", "Importing Site Cookies"),
    ("keyboard-shortcuts", "Keyboard Shortcuts"),
    ("shortcuts-reference", "Default Keyboard Shortcuts"),
    ("language", "Interface Language"),
    ("tray", "Tray Icon and Media Keys"),
    ("desktop-shortcuts", "Adding Desktop Shortcuts"),
    ("updates", "Checking for Updates"),
    ("version", "Announcing the Version"),
    ("about", "About BlindRSS"),
    ("help-window", "Using This Help Window"),
    ("troubleshooting", "Troubleshooting"),
    ("support", "Support and Community"),
];

pub const COMMAND_TOPIC_PAIRS: &[(&str, &str)] = &[
    ("article.copy_link", "clipboard"),
    ("article.copy_media_link", "clipboard"),
    ("article.copy_text", "clipboard"),
    ("article.delete", "deleted-articles"),
    ("article.download", "downloads"),
    ("article.download_as", "downloads"),
    ("article.open_browser", "opening-articles"),
    ("article.open_url", "open-article-url"),
    ("article.toggle_favorite", "favorites"),
    ("article.toggle_queue", "play-queue"),
    ("article.toggle_read", "read-status"),
    ("article.view_description", "feed-properties"),
    ("feeds.add", "adding-feeds"),
    ("feeds.add_category", "categories"),
    ("feeds.copy_url", "clipboard"),
    ("feeds.detect_page", "detect-feeds"),
    ("feeds.edit_selected", "feed-properties"),
    ("feeds.export_opml", "export-opml"),
    ("feeds.find_podcast", "find-podcast"),
    ("feeds.import_opml", "import-opml"),
    ("feeds.import_youtube_takeout", "import-youtube-takeout"),
    ("feeds.mark_all_read", "read-status"),
    ("feeds.podcast_archive", "podcast-archive"),
    ("feeds.refresh_all", "refreshing"),
    ("feeds.refresh_selected", "refreshing"),
    ("feeds.remove", "removing-feeds"),
    ("feeds.remove_category", "categories"),
    ("feeds.stop_refresh", "refreshing"),
    ("feeds.video_search", "video-search"),
    ("feeds.view_errors", "feed-errors"),
    ("filter.media_all", "article-filter"),
    ("filter.media_with", "article-filter"),
    ("filter.media_without", "article-filter"),
    ("filter.read_all", "article-filter"),
    ("filter.read_read", "article-filter"),
    ("filter.read_unread", "article-filter"),
    ("help.user_guide", "user-guide"),
    ("help.view_changelog", "user-guide"),
    ("media.open_url", "open-media-url"),
    ("player.chapters", "chapters"),
    ("player.equalizer", "equalizer"),
    ("player.play_pause", "player-controls"),
    ("player.show_hide", "player"),
    ("player.stop", "player-controls"),
    ("queue.next", "play-queue"),
    ("queue.open", "play-queue"),
    ("queue.prev", "play-queue"),
    ("sort.ascending", "sorting"),
    ("sort.author", "sorting"),
    ("sort.date", "sorting"),
    ("sort.description", "sorting"),
    ("sort.feed", "sorting"),
    ("sort.name", "sorting"),
    ("sort.status", "sorting"),
    ("speed.down", "playback-speed"),
    ("speed.reset", "playback-speed"),
    ("speed.up", "playback-speed"),
    ("tools.announce_unread", "tray"),
    ("tools.announce_version", "version"),
    ("tools.backup_data", "export-opml"),
    ("tools.check_updates", "updates"),
    ("tools.filter_rules", "filter-rules"),
    ("tools.import_site_cookies", "site-cookies"),
    ("tools.keyboard_shortcuts", "keyboard-shortcuts"),
    ("tools.persistent_search", "persistent-search"),
    ("tools.restore_data", "export-opml"),
    ("tools.settings", "settings"),
    ("tools.youtube_account", "import-youtube-takeout"),
    ("view.focus_search", "search-field"),
    ("view.rich_view", "rich-view"),
    ("view.toggle_search", "search-field"),
];

pub const DIALOG_TOPIC_PAIRS: &[(&str, &str)] = &[
    ("AboutDialog", "about"),
    ("AddFeedDialog", "adding-feeds"),
    ("AddShortcutsDialog", "desktop-shortcuts"),
    ("ArticleWindow", "article-window"),
    ("CastDialog", "casting"),
    ("CategoryPropertiesDialog", "category-properties"),
    ("ColumnLayoutPanel", "list-headers"),
    ("EqualizerDialog", "equalizer"),
    ("ExcludeNotificationFeedsDialog", "notifications"),
    ("FeedErrorsDialog", "feed-errors"),
    ("FeedPropertiesDialog", "feed-properties"),
    ("FeedSearchDialog", "find-podcast"),
    ("FilterRuleEditorDialog", "filter-rules"),
    ("FilterRulesDialog", "filter-rules"),
    ("HelpWindow", "help-window"),
    ("ImportSiteCookiesDialog", "site-cookies"),
    ("KeyboardShortcutsDialog", "keyboard-shortcuts"),
    ("MainFrame", "main-window"),
    ("OpenArticleDialog", "open-article-url"),
    ("OpenMediaUrlDialog", "open-media-url"),
    ("PersistentSearchDialog", "persistent-search"),
    ("PlayerFrame", "player"),
    ("PodcastArchiveDialog", "podcast-archive"),
    ("QueueDialog", "play-queue"),
    ("RssLogDialog", "rss-log"),
    ("SettingsDialog", "settings"),
    ("ShortcutCaptureDialog", "keyboard-shortcuts"),
    ("SmartFolderDialog", "smart-folders"),
    ("TakeoutImportSelectionDialog", "import-youtube-takeout"),
    ("YouTubeAccountDialog", "import-youtube-takeout"),
    ("YtdlpGlobalSearchDialog", "video-search"),
];

/// (dialog class, English tab title, topic id).
pub const NOTEBOOK_PAGE_TOPICS: &[(&str, &str, &str)] = &[
    ("FeedPropertiesDialog", "General", "feed-properties"),
    ("FeedPropertiesDialog", "List Headers", "list-headers"),
    ("SettingsDialog", "Advanced", "settings-advanced"),
    ("SettingsDialog", "CAPTCHA Solving", "settings-captcha"),
    ("SettingsDialog", "Feeds && Articles", "settings-feeds"),
    ("SettingsDialog", "General", "settings-general"),
    ("SettingsDialog", "List Headers", "settings-list-headers"),
    ("SettingsDialog", "Media Player", "settings-media-player"),
    ("SettingsDialog", "Notifications", "settings-notifications"),
    ("SettingsDialog", "Provider", "settings-provider"),
    ("SettingsDialog", "Translate", "settings-translate"),
    ("SettingsDialog", "YouTube", "settings-youtube"),
];

pub const MENU_TITLE_TOPIC_PAIRS: &[(&str, &str)] = &[
    ("&Edit", "clipboard"),
    ("&File", "feed-tree"),
    ("&Help", "help-window"),
    ("&Player", "player"),
    ("&Tools", "settings"),
    ("&View", "main-window"),
];

pub const CONTEXT_MENU_TOPIC_PAIRS: &[(&str, &str)] = &[
    ("Add Subcategory", "categories"),
    ("Add to Favorites", "favorites"),
    ("Add to Play Queue", "play-queue"),
    ("Add {count} to Play Queue", "play-queue"),
    ("Always show image alt text", "reading-pane"),
    ("Chapter Links", "chapters"),
    ("Copy Feed URL", "clipboard"),
    ("Copy Image Link", "clipboard"),
    ("Copy Link", "clipboard"),
    ("Copy Links", "clipboard"),
    ("Copy Media Link", "clipboard"),
    ("Copy Text", "clipboard"),
    ("Copy Text ({count} articles)", "clipboard"),
    ("Delete Article", "deleted-articles"),
    ("Delete Article Permanently", "deleted-articles"),
    ("Delete Category and Feeds", "categories"),
    ("Delete Smart Folder", "smart-folders"),
    ("Delete {count} Articles", "deleted-articles"),
    ("Delete {count} Articles Permanently", "deleted-articles"),
    ("Detect Audio", "player"),
    ("Download", "downloads"),
    ("Download As...", "downloads"),
    ("Edit Category", "category-properties"),
    ("Edit Feed...", "feed-properties"),
    ("Edit Smart Folder...", "smart-folders"),
    ("Export Category to OPML...", "export-opml"),
    ("Image Alt Text", "reading-pane"),
    ("Import OPML Here...", "import-opml"),
    ("Mark All Items as Read", "read-status"),
    ("Mark as &Read", "read-status"),
    ("Mark as &Unread", "read-status"),
    ("Mark {count} as &Read", "read-status"),
    ("Mark {count} as &Unread", "read-status"),
    ("Never show image alt text", "reading-pane"),
    ("New Smart Folder...", "smart-folders"),
    ("Notifications for This Feed", "notifications"),
    ("Open Article", "opening-articles"),
    ("Open Play Queue...", "play-queue"),
    ("Open in Default Browser", "opening-articles"),
    ("Refresh Category", "refreshing"),
    ("Refresh Feed", "refreshing"),
    ("Remove Category", "categories"),
    ("Remove Feed", "removing-feeds"),
    ("Remove from Favorites", "favorites"),
    ("Remove from Play Queue", "play-queue"),
    ("Remove {count} from Play Queue", "play-queue"),
    ("Reset Title to Feed Default", "feed-properties"),
    ("Restore Article", "deleted-articles"),
    ("Restore {count} Articles", "deleted-articles"),
    ("Use default setting", "reading-pane"),
    ("View Feed Description...", "feed-properties"),
    ("View History...", "podcast-archive"),
];

fn lookup(pairs: &'static [(&'static str, &'static str)], key: &str) -> Option<&'static str> {
    pairs.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

/// True when `topic_id` names a real guide section.
pub fn is_known_topic(topic_id: &str) -> bool {
    TOPICS.iter().any(|(id, _)| *id == topic_id)
}

/// The section id if known, else DEFAULT_TOPIC.
pub fn normalize(topic_id: &str) -> &'static str {
    TOPICS
        .iter()
        .find(|(id, _)| *id == topic_id)
        .map(|(id, _)| *id)
        .unwrap_or(DEFAULT_TOPIC)
}

/// English title of a section ("" when unknown).
pub fn topic_title(topic_id: &str) -> &'static str {
    TOPICS
        .iter()
        .find(|(id, _)| *id == topic_id)
        .map(|(_, t)| *t)
        .unwrap_or("")
}

/// Topic documenting a shortcut command id.
pub fn topic_for_command(command_id: &str) -> &'static str {
    lookup(COMMAND_TOPIC_PAIRS, command_id).unwrap_or(DEFAULT_TOPIC)
}

/// Topic documenting a dialog/window kind, if mapped.
pub fn topic_for_dialog(kind: &str) -> Option<&'static str> {
    lookup(DIALOG_TOPIC_PAIRS, kind)
}

/// Topic documenting a notebook page of a dialog, if mapped.
pub fn topic_for_notebook_page(dialog: &str, page_title: &str) -> Option<&'static str> {
    NOTEBOOK_PAGE_TOPICS
        .iter()
        .find(|(d, p, _)| *d == dialog && *p == page_title)
        .map(|(_, _, t)| *t)
}

/// Topic documenting a menu-bar title, if mapped.
pub fn topic_for_menu_title(title: &str) -> Option<&'static str> {
    lookup(MENU_TITLE_TOPIC_PAIRS, title)
}

/// Topic documenting a context-menu label, if mapped.
pub fn topic_for_context_label(label: &str) -> Option<&'static str> {
    lookup(CONTEXT_MENU_TOPIC_PAIRS, label)
}

/// Strip mnemonics, a tab accelerator, a rendered shortcut
/// suffix and trailing ellipses from a shown menu label, then
/// case-fold it for comparison (Python
/// `gui/help_context.py::_normalize_menu_label`). A trailing
/// "(Ctrl+D)" is the rendered shortcut and goes; a trailing
/// "(3 articles)" contains a space and is part of the label.
pub fn normalize_menu_label(label: &str) -> String {
    let mut text = label.split('\t').next().unwrap_or("").to_string();
    text = text
        .replace("&&", "\u{0}")
        .replace('&', "")
        .replace('\u{0}', "&");
    let mut text = text.trim().to_string();
    if text.ends_with(')')
        && let Some(open) = text.rfind('(')
        && !text[open + 1..text.len() - 1].contains(char::is_whitespace)
        && !text[open + 1..text.len() - 1].contains(['(', ')'])
    {
        text.truncate(open);
        text = text.trim_end().to_string();
    }
    for ellipsis in ["...", "…"] {
        if let Some(stripped) = text.strip_suffix(ellipsis) {
            text = stripped.trim_end().to_string();
        }
    }
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Topic for a menu label AS SHOWN: mnemonics, accelerators,
/// shortcut suffixes and ellipses are normalized away, and a
/// registry template such as `Delete {count} Articles` matches
/// the real count the menu was built with. The count must be
/// digits, so ordinary prose sharing the fixed halves cannot
/// claim the topic. English source labels only — callers
/// resolve by stable item id first, which is what makes the
/// menu path locale-independent; this is the fallback for
/// items with no stable id (submenu titles, generated rows).
pub fn topic_for_menu_label(label: &str) -> Option<&'static str> {
    let shown = normalize_menu_label(label);
    if shown.is_empty() {
        return None;
    }
    for (english, topic) in CONTEXT_MENU_TOPIC_PAIRS {
        if !english.contains('{') && normalize_menu_label(english) == shown {
            return Some(topic);
        }
    }
    for (english, topic) in CONTEXT_MENU_TOPIC_PAIRS {
        let Some((head, rest)) = english.split_once('{') else {
            continue;
        };
        let Some((_name, tail)) = rest.split_once('}') else {
            continue;
        };
        let prefix = normalize_menu_label(head);
        let suffix = normalize_menu_label(tail);
        let Some(middle) = shown
            .strip_prefix(&prefix)
            .and_then(|s| s.strip_suffix(&suffix))
        else {
            continue;
        };
        // The fixed halves must end at a word (or bracket)
        // boundary, and what they leave must be the count.
        let count = middle.trim();
        if !count.is_empty()
            && count.bytes().all(|b| b.is_ascii_digit())
            && (prefix.is_empty()
                || prefix.ends_with('(')
                || middle.starts_with(char::is_whitespace))
            && (suffix.is_empty()
                || suffix.starts_with(')')
                || middle.ends_with(char::is_whitespace))
        {
            return Some(topic);
        }
    }
    None
}

/// What F1 needs to know about the menu that is open right
/// now: the open menu's own topic (the fallback when nothing
/// is highlighted) and the highlighted item, by stable id
/// when it has one and by shown label when it does not
/// (submenu titles carry no command id). One value is kept
/// per input route (the Windows WM_MENUSELECT subclass, the
/// wx menu events elsewhere); closing the menu clears it
/// wholesale so a later ordinary F1 can never reopen a stale
/// command topic.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MenuHelpContext {
    open_topic: Option<&'static str>,
    highlighted_id: Option<i32>,
    highlighted_label: Option<String>,
}

impl MenuHelpContext {
    pub const fn new() -> Self {
        Self {
            open_topic: None,
            highlighted_id: None,
            highlighted_label: None,
        }
    }

    /// A menu opened. `topic` is the menu's own section when
    /// the caller could identify it; `None` (a nested submenu)
    /// keeps the parent menu's fallback rather than erasing
    /// it. A freshly identified menu always starts with
    /// nothing highlighted: opening is what precedes the first
    /// highlight, so a highlight still present here belongs to
    /// an earlier session whose close was missed and must not
    /// answer F1 in this menu (the same-topic case included).
    pub fn menu_opened(&mut self, topic: Option<&'static str>) {
        if let Some(topic) = topic {
            self.highlighted_id = None;
            self.highlighted_label = None;
            self.open_topic = Some(normalize(topic));
        }
    }

    /// The highlight moved. Both halves are replaced together,
    /// so an id-less submenu title can never inherit the id of
    /// the command highlighted before it.
    pub fn item_highlighted(&mut self, id: Option<i32>, label: Option<String>) {
        self.highlighted_id = id;
        self.highlighted_label = label.filter(|l| !l.trim().is_empty());
    }

    /// The menu session ended: forget everything.
    pub fn menu_closed(&mut self) {
        *self = Self::default();
    }

    /// True while a menu session is being tracked.
    pub fn is_open(&self) -> bool {
        self.open_topic.is_some()
            || self.highlighted_id.is_some()
            || self.highlighted_label.is_some()
    }

    /// Best topic for an F1 press in this menu, most specific
    /// first: the item the platform named in the help request
    /// itself (Windows WM_HELP carries it), then the tracked
    /// highlight, each by stable id before shown label, then
    /// the open menu's own section. `None` when no menu is
    /// open, so the caller falls back to focused-control help.
    pub fn resolve(
        &self,
        named_id: Option<i32>,
        named_label: Option<&str>,
        topic_for_id: impl Fn(i32) -> Option<&'static str>,
    ) -> Option<&'static str> {
        named_id
            .and_then(&topic_for_id)
            .or_else(|| named_label.and_then(topic_for_menu_label))
            .or_else(|| self.highlighted_id.and_then(&topic_for_id))
            .or_else(|| {
                self.highlighted_label
                    .as_deref()
                    .and_then(topic_for_menu_label)
            })
            .or(self.open_topic)
    }
}

#[cfg(test)]
mod menu_help_tests {
    use super::*;

    #[test]
    fn shown_labels_normalize_like_python() {
        assert_eq!(normalize_menu_label("Mark as &Read"), "mark as read");
        assert_eq!(
            normalize_menu_label("Delete Article\tDel"),
            "delete article"
        );
        assert_eq!(
            normalize_menu_label("Download &As... (Ctrl+D)"),
            "download as"
        );
        assert_eq!(
            normalize_menu_label("Copy Text (3 articles)"),
            "copy text (3 articles)"
        );
        assert_eq!(normalize_menu_label("Feeds && Folders…"), "feeds & folders");
        assert_eq!(normalize_menu_label("  "), "");
    }

    #[test]
    fn dynamic_counts_and_suffixes_resolve() {
        // The labels the Rust context menus actually build.
        assert_eq!(
            topic_for_menu_label("Delete 12 Articles\tDel"),
            Some("deleted-articles")
        );
        assert_eq!(topic_for_menu_label("Mark 3 as &Read"), Some("read-status"));
        assert_eq!(
            topic_for_menu_label("Mark 3 as &Unread"),
            Some("read-status")
        );
        assert_eq!(
            topic_for_menu_label("Copy Text (3 articles)"),
            Some("clipboard")
        );
        assert_eq!(
            topic_for_menu_label("Add 2 to Play Queue"),
            Some("play-queue")
        );
        assert_eq!(
            topic_for_menu_label("Remove 2 from Play Queue"),
            Some("play-queue")
        );
        assert_eq!(
            topic_for_menu_label("Restore 4 Articles"),
            Some("deleted-articles")
        );
        assert_eq!(topic_for_menu_label("Chapter Links"), Some("chapters"));
        assert_eq!(topic_for_menu_label("Image Alt Text"), Some("reading-pane"));
        // No count, no claim: prose sharing the fixed halves,
        // a word merely starting with one, and unknown labels.
        assert_eq!(topic_for_menu_label("Delete some Articles"), None);
        assert_eq!(topic_for_menu_label("Markdown 3 as Read"), None);
        assert_eq!(topic_for_menu_label("Sync Providers"), None);
        assert_eq!(topic_for_menu_label(""), None);
    }

    #[test]
    fn context_prefers_the_item_then_the_menu_then_nothing() {
        let by_id = |id: i32| (id == 2102).then_some("import-opml");
        let mut ctx = MenuHelpContext::default();
        assert_eq!(ctx.resolve(None, None, by_id), None);
        // Open with nothing highlighted: the menu's own section.
        ctx.menu_opened(Some("feed-tree"));
        assert_eq!(ctx.resolve(None, None, by_id), Some("feed-tree"));
        // A highlighted command wins over the menu, by id.
        ctx.item_highlighted(Some(2102), Some("&Import OPML...".into()));
        assert_eq!(ctx.resolve(None, None, by_id), Some("import-opml"));
        // The platform naming the item in the help request
        // itself wins over the tracked highlight.
        assert_eq!(
            ctx.resolve(Some(9999), Some("Delete 5 Articles"), by_id),
            Some("deleted-articles")
        );
        // An id-less submenu title replaces BOTH halves, so the
        // previous command's id cannot answer for it; a nested
        // submenu opening keeps the parent fallback.
        ctx.item_highlighted(None, Some("Chapter Links".into()));
        ctx.menu_opened(None);
        assert_eq!(ctx.resolve(None, None, by_id), Some("chapters"));
        // Closing forgets everything: the next ordinary F1 is
        // focused-control help again, never a stale command.
        ctx.menu_closed();
        assert!(!ctx.is_open());
        assert_eq!(ctx.resolve(None, None, by_id), None);
        // A different menu starts unhighlighted.
        ctx.menu_opened(Some("player"));
        ctx.item_highlighted(Some(2102), None);
        ctx.menu_opened(Some("settings"));
        assert_eq!(ctx.resolve(None, None, by_id), Some("settings"));
    }

    #[test]
    fn reopening_the_same_menu_clears_a_stale_highlight() {
        // Audit fix: a missed close (menu cancelled by the app,
        // Alt+Tab during menu mode) leaves the old highlight in
        // place. Reopening the SAME menu must still clear it —
        // opening precedes any highlight in the new session, so
        // the stale command must never answer F1 there, and the
        // menu's own section is the fallback until the user
        // highlights something in this session.
        let by_id = |id: i32| (id == 2102).then_some("import-opml");
        let mut ctx = MenuHelpContext::default();
        ctx.menu_opened(Some("feed-tree"));
        ctx.item_highlighted(Some(2102), Some("Import OPML".into()));
        assert_eq!(ctx.resolve(None, None, by_id), Some("import-opml"));
        ctx.menu_opened(Some("feed-tree"));
        assert_eq!(ctx.resolve(None, None, by_id), Some("feed-tree"));
        // Both halves are replaced together in both directions:
        // an id-only highlight drops the old label, and a
        // label-only highlight drops the old id.
        ctx.item_highlighted(Some(2102), Some("Chapter Links".into()));
        ctx.item_highlighted(Some(2102), None);
        assert_eq!(ctx.resolve(None, None, by_id), Some("import-opml"));
        assert_eq!(
            ctx.resolve(None, None, |_| -> Option<&'static str> { None }),
            Some("feed-tree")
        );
        assert_eq!(
            ctx.resolve(None, Some("Chapter Links"), |_| -> Option<&'static str> {
                None
            }),
            Some("chapters")
        );
        ctx.item_highlighted(None, Some("Chapter Links".into()));
        assert_eq!(ctx.resolve(None, None, by_id), Some("chapters"));
    }
}
