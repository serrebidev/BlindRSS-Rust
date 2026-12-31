# Changelog

Readable release history for BlindRSS, newest first. When adjacent releases
were part of the same fix stream, they are combined with a version range such
as `0.1.2-0.1.3`. Each release's section below is its Forgejo release note,
taken from this file by the release workflow. The in-app updater shows the
same text.

## 0.1.159

- BlindRSS can now be packaged for Nix and Sona Linux (package.nix in the repo).
- Dependency updates: base64 0.23.1, tokio 1.55.0, and zip 9.10.1. The zip update changed how archive member names are read; the Takeout import and the backup restore now treat a member name that cannot be decoded as an archive error instead of reading it.

## 0.1.158

- Forum threads no longer end silently when part of the thread could not be loaded. If a Lemmy, Discourse or Reddit thread stops early because a later page failed or a size limit was reached, the thread now ends with a plain line saying it was truncated and how many comments or posts are shown, matching the Android edition.

## 0.1.157

- Fix the Linux tray icon so it can be opened from the keyboard (Enter and the context menu now work, as with Telegram and Discord).

## 0.1.156

- This American Life episodes no longer open with the "Become a This American Life Partner" subscription pitch or end with the transcripts, privacy policy and sponsor message lines. Both blocks ride along in the podcast feed's episode descriptions; the episode text itself is unchanged. The cleanup applies to the plain reader, Rich View and already-stored episodes.

## 0.1.155

- BlindRSS installed from the Microsoft Store now keeps its feeds and settings. A Store install cannot write to its own program folder, so on a PC that had never run BlindRSS nothing was saved. The data now goes in your user profile.
- In the Store version, updates come from the Microsoft Store. BlindRSS no longer offers to replace itself at startup, and Check for Updates opens the Store's updates page. The "Check for updates on startup" and "Start BlindRSS when Windows starts" settings are unavailable there. The download from the releases page works as before.

## 0.1.154

- Short Wave and The Indicator articles no longer break for their podcast pitches. Short Wave skips its question invite, NPR+ line, and Spotify and Apple Podcasts line in the middle of the article. The Indicator skips its Connect block (newsletter, social accounts, Planet Money book and game merch) and its NPR+ subscription line. Hidden Brain articles no longer open with "Skip to content" and "Skip to footer". Reporting and production credits around those blocks stay.

## 0.1.153

- NPR articles read without interruptions from the reported podcast promos. 1A skips repeated photo credits, caption controls, and its subscription pitch. Here & Now skips the AdsWizz notice and accompanying privacy link. Planet Money skips its newsletter, social, merch, and NPR+ blocks while keeping the book link and production credits. The cleanup applies to saved feed entries and fetched articles in both the plain reader and Rich View.

## 0.1.152

- MacRumors articles no longer end with "Google favorites / See more MacRumors in Search / Weekly newsletter / Top stories in your inbox". MacRumors changed the wording of the promo block it puts after each article, and the new wording was trailing the article text in the plain reader. It is now cut in all its forms, glued into one run or split across lines, and already-stored articles are cleaned when displayed.
- Embedded posts from X inside an article are now clearly labelled as quotes in the plain reader. The post itself is kept, since it is usually the rumour the article is reporting, but it now opens with a line such as "Quoted post on X by Vadim Yuryev (@VadimYuryev):" instead of reading as the article's own prose. This applies to the feed text and to extracted full text on any site that embeds posts this way; Rich View still shows the real embedded post.

## 0.1.151

- New setting, off by default: "Notify about an article title only once, even when several feeds carry the same story or a feed reports it as new again" (Settings, Notifications). When it is on, a new-article notification is shown only the first time its title is seen: the same story carried by several subscriptions, or reported as new again by one feed, notifies once instead of once per copy. Titles are compared ignoring case and extra whitespace, untitled articles are remembered by their id, and the remembered titles are kept in your settings (the most recent 2000), shared with the Python edition. With the setting off, notifications behave exactly as before. This is the Rust edition of the Python edition's notify_new_articles_once setting (Python PR #160).

## 0.1.150

- New setting, off by default: "Show repeated article titles only once, keeping the newest copy" (Settings, General). When it is on, the article list collapses rows that share a title — republished stories, the same story carried by two subscriptions, one entry returned under several ids — down to a single row, the newest copy. Titles are compared ignoring case and extra whitespace, articles with no title are never collapsed, and nothing is deleted: the hidden copies are still in the database and come back when the setting is turned off. This is the Rust edition of the Python edition's collapse_duplicate_titles setting (Python PR #159).

## 0.1.149

- The plain reader and Rich View now skip Android Authority’s repeated APK teardown notice, including the hidden “More Authority Insights” text. The article’s own discussion of APK teardowns stays intact.

## 0.1.148

- MacRumors articles no longer end with "Related Roundups:", "Related Forum:" and "Tag:" lines, the "This article, … first appeared on MacRumors.com" line, or "Discuss this article in our forums". MacRumors adds these to every article in its RSS feed, and they showed whenever the reader displayed the feed's text, for example on long guides like "iOS 27.3 Features: Everything New in iOS 27.3". They are now removed for every account type, including local feeds, in both the plain reader and the Rich View. Articles already stored are cleaned when displayed, and the article text itself is untouched.
- The RSS Log file is now replaced in one step when a new entry is added, so opening Tools, RSS Log while feeds are refreshing can no longer catch it half-written and show it empty.

## 0.1.147

- Skip Silence no longer announces itself. The player still detects silent spans and jumps over them exactly as before, and the status bar still shows the skip, but it no longer speaks "Skipped silence" every time it jumps — several times in a single episode, it talked over the audio it was cleaning up. SponsorBlock skips keep their spoken announcement, and there is no setting to change: silence skips are simply never spoken.

## 0.1.146

- The player no longer talks over your audio. Seeking with Control+Left and Control+Right no longer speaks "Elapsed, Remaining, Total" on every press, Control+Up and Control+Down no longer speak the volume each time, and Control+P no longer speaks Playing or Paused — the position and volume are still shown in the status bar and the player's time readout whenever you want them. These three announcements are now off unless you turn them on, like the refresh alerts: Settings, Notifications, Announcements has Playback status, Position after seeking and Volume change rows, each settable to None, Only speech, Only Braille or Speech and Braille. If you saved settings since these rows appeared, your saved Speech and Braille choice for them is treated as the old default it was and switched off; setting any of them again in Settings turns it back on for good.

## 0.1.145

- MacRumors articles no longer end with a "See more MacRumors in Google Search:" line (or its weekly newsletter variant). The site now puts that prompt in a block right after the article, before its Popular Stories rail, and it was trailing the article text in the plain reader and in server-scraped Miniflux bodies. It is cut wherever it appears, glued to the last paragraph or split across lines; already-stored articles are cleaned when displayed.

## 0.1.144

- The automatic ffmpeg download that runs when ffmpeg is missing is now pinned and verified. On Windows, if the winget install is unavailable, BlindRSS downloads one exact ffmpeg build (the same pinned build the release packages carry) and checks its SHA-256 fingerprint before installing anything; on Linux it downloads the matching build for your processor (x86-64 or ARM64) the same way, and a processor with no matching build now gets a clear message instead of the wrong binary. A download that fails the fingerprint check is refused and any ffmpeg you already have is left completely untouched, and the new copy is only swapped in once it is complete, with its licence file kept beside the programs. Nothing changes when ffmpeg is already installed, and yt-dlp still updates to its newest nightly build as before.

## 0.1.143

- New Tools menu item, RSS Log: a persistent record you can open any time showing what happened to your feeds — every OPML import result per feed (imported, skipped as a duplicate, or failed, with the reason), feed refresh failures, and full-text failures, newest first. Entry times are shown in your local time. Filter by category, copy an entry or everything shown, export it to a text file, or clear it with confirmation. The OPML import completion message now reports honest counts ("Imported X new feed(s), Y skipped or failed") and points here whenever anything was skipped. The log keeps the newest 500 entries from the last 30 days, lives in its own file beside your data (the database and settings are untouched), and feed addresses are stored with passwords, tokens and signed parameters stripped, so it is safe to copy into a bug report. A real screen-reader pass on the new dialog is still wanted — please report anything NVDA, JAWS, VoiceOver or Orca reads wrongly.

## 0.1.142

- The local media proxy that feeds the player and cast devices is now private to this app. It listens on your network so televisions and speakers can reach it, so it now expects a fresh secret made when the app starts on every address it serves: the player, Chromecast, UPnP, Roku and AirPlay loads and every HLS segment carry it, and anything else on the network gets a plain refusal. Before this, any device on the same network that found the proxy's port could have read local files through it or started transcoding work. The secret is made new on every start, is never saved, and needs no action from you. Real cast devices following the new addresses still want an owner check — please report a speaker or TV that stops playing.
- Live and on-demand HLS through the proxy now start from the first ready segment instead of encoding a whole incompatible file before anything can play, and a stalled source can no longer hold the stream forever: the wait is bounded and the encoder is stopped when it expires.
- 10-bit H.264 (High 10, yuv420p10le and similar) is now recognised as something cast receivers reject and is transcoded to ordinary 8-bit H.264 like HEVC and AV1, instead of being stream-copied and refused by the device. Real-device playback of 10-bit sources still wants an owner check.

## 0.1.141

- Chromecast casting now transcodes unsupported video or audio (HEVC, AV1, Opus and similar) to H.264/AAC on the HLS relay instead of failing to play, while compatible media still stream-copies with no quality loss. A receiver that rejects a copied relay is retried once with the transcoded rendition. Automated tests cover codec selection, the retry bound, rendition separation and credential-safe diagnostics on all three platforms; playback on a real Chromecast still wants an owner check, so please report a channel that still will not start.
- Pressing F1 while a menu command is highlighted now opens that command's help topic — main, context and player menus, including Restore and permanent Delete in the Deleted view — falling back to the menu's own section when nothing is highlighted. Focused-control help and a rebound F1 keep working. The live NVDA menu pass is still owed; please report a command whose F1 opens the wrong section.
- Deleted Articles is now a view in the feed tree: browse, search, restore and permanently delete tombstoned articles with the ordinary article list, reader and keyboard commands, and a Deleted selection saved by the Python app now lands on the Deleted view instead of All Articles. Restore is one transaction, purged articles stay suppressed on refresh, and the old Deleted dialog remains.
- Translations: the main menu, context, tray and article-window menus, built-in tree views including Deleted Articles, the Search button and common status messages — including the Deleted view's confirmations and restore/delete reports — now follow the selected interface language in all 15 shipped locales, with mnemonics, accelerators and rebound shortcut suffixes preserved. New strings are translator-review drafts; corrections from native speakers are very welcome, and a non-English screen-reader pass is still owed.

## 0.1.140

- Full-text recovery no longer shares more than it must. When a page is gated or unreachable, the backup services (Jina reader, Smry, the Wayback Machine) now only ever see the plain public article address — never a password embedded in a link, a signed or session parameter, tracking codes, your cookies for the site, or an address on your own network. Articles whose address carries a private or signed query simply keep the feed text instead. A new check box on the Feeds page of Settings turns these third-party recovery services off entirely if you would rather they were never asked.
- A whole full-text load is now time-bounded: the direct fetch, extra pages and every backup share one budget, so a chain of slow or hanging sources can no longer stretch one article without limit, and pages already read are kept.
- Human-check pages are recognized at any size. A challenge page padded with scripts used to be able to pass as an article, and both AWS check forms are now known — while a real story that merely carries the site's security script still reads normally. Short complete stories published only in a page's structured data are accepted too.

## 0.1.139

- A self-hosted Miniflux server whose private certificate authority is installed in your operating system trust store now works. BlindRSS was checking Miniflux certificates against its own built-in roots only, so a locally trusted private CA was rejected. Certificate and hostname checking stay fully on, and a failed connection now says what actually failed — certificate, hostname, API key, or the network — and what to check, without ever showing your API key. This is tested against a real private CA on Windows, macOS and Linux: a trusted CA connects, an untrusted CA and a certificate issued for a different name are both refused.
- On Windows, each new-article notification now opens its own article. Notifications used to share one tray balloon, so only the most recent one could be clicked, and the "notifications were suppressed" summary cleared even that. Every notification is now a real Windows notification carrying its own article, in any order, and the summary clears nothing. Automated tests prove the identity, reverse-order and summary behaviour and all three platforms build and test green; the one thing no automated test can do is press Enter on a real Action Center entry with a screen reader, so that click still wants a real Windows check — please report it if a notification opens the wrong article or nothing at all.
- macOS notifications no longer break on feed titles or previews containing quotes or backslashes. The text is passed to the system as plain text, never as part of a script.

## 0.1.138

- Android Authority articles no longer interrupt the story with the in-article prompt to set the site as a preferred source in Google Search. The plain reader and Rich View both keep the surrounding article text.

## 0.1.137

- Add Feed moves an existing local or Miniflux subscription into the selected category. Adding Good Vibes again under Podcasts keeps its existing episode history.

## 0.1.136

- Subscribing to a feed your Miniflux account already has no longer fails. Miniflux answers a second subscribe with an "already exists" error, and BlindRSS treated that as a failed subscription, so a feed whose first subscribe reached the server (for example https://anchor.fm/s/11ae68f00/podcast/rss) could never be added from the app afterwards. It now counts as subscribed, with the existing feed. A category chosen in Add Feed is also filed on the server now, instead of only locally.

## 0.1.135

- Ars Technica articles load again when the site puts up its human check. Ars now answers some readers with an AWS check page (a silent browser check, or a "Let's confirm you are human" puzzle) instead of the article, and BlindRSS did not recognize that page: it could be shown as the article, and the backup ways of fetching the story were never tried. BlindRSS now recognizes the check, tries the story through its other fetch paths and its built-in browser, and keeps the check's pass cookie so later articles from the site load directly.

## 0.1.134

- New Linux profiles save settings and feed data in the user configuration directory. This lets Miniflux and other settings save when the installation folder is read-only. If a settings save fails, BlindRSS reports the failure and keeps Settings open.

## 0.1.133

- Linux screen readers can read the feed tree. On Linux the tree was drawn by wxWidgets itself, so Orca and other screen readers saw an empty panel and said nothing as you arrowed through your feeds. It is now GTK's own tree view: each feed and category is read with its position, and categories say whether they are expanded or collapsed. Right and Left open and close a category and move between a category and its feeds, and typing a letter jumps to the next item starting with it, as on Windows. Windows and macOS are unchanged.

## 0.1.132

- The Linux package now runs on Debian 13, Fedora 45 and newer distributions. It is built on Debian 13 and needs glibc 2.41 or newer; the previous package needed glibc 2.43 and did not start on Debian 13. It no longer links Ubuntu's JPEG, TIFF and GStreamer player libraries, which other distributions name differently or do not install. The bundled player engine and the bundled ffmpeg and ffprobe now carry the codec libraries they need, in a `lib` folder beside them, so playback and downloads no longer depend on which ffmpeg version the system has.

## 0.1.131

- Arrowing through the feeds tree no longer freezes the screen reader every couple of seconds on large libraries. Every two seconds the app counted unread articles and podcasts for the tray tooltip, and that count read through every unread article, which took about half a second with tens of thousands of them; any key pressed then waited. The count now comes straight from a new database index in a few thousandths of a second. The first start after updating builds the index once, which takes under a second on a large library.

## 0.1.130

- Moving through the feeds tree is now immediate on large libraries. After 0.1.129 sped up loading, filling the article list itself still took up to half a second per category, because every cell of every row was added one at a time and the screen reader had to follow each one. The article list now supplies its rows only when they are shown, so switching categories fills the list in a few hundredths of a second and the screen reader no longer stalls.

## 0.1.129

- Arrowing through the feeds tree, moving through the article list, and switching back to BlindRSS with Alt+Tab no longer lag or freeze the screen reader on large libraries. Every category, the All Articles view and Favorites loaded by sorting the whole article store on each move, which took up to several seconds with tens of thousands of articles; they now load straight from a new database index in a few hundredths of a second. The app also no longer stops responding for a few seconds right after it starts, so the window is announced as soon as it opens. The first start after updating builds the index once, which takes about a second on a large library.

## 0.1.128

- Articles with an embedded video or audio clip no longer read the clip's web address in the middle of the text. WordPress sites such as Windows Latest put a bare link to the .mp4 file inside the video player as a fallback for old browsers, and it was read out as a line of its own in both the feed text and full text. It is now skipped on every site.

## 0.1.127

- Sky News articles in full-text mode no longer carry a "More from Sky News" related-stories line in the middle of the story. Sky embeds that widget between paragraphs, and it flattened into the text with its headlines run together; it is now removed, and the story reads straight through.

## 0.1.126

- Open Media URL plays YouTube links again. A pasted video page went straight to the player, which ended at once and marked the link as finished. It now finds the audio the same way as a YouTube article does.
- Volume Up and Volume Down step from the volume you set. Pressing them while a stream was loading or paused could drop the volume to 5 percent, and a volume set before the audio started could be lost. The player now keeps your volume and applies it as soon as audio plays.
- Fixed error log spam while the Open Media URL, Edit Feed, Set Feed Category, New Category and Find prompts were open.

## 0.1.125

- YouTube videos start playing much faster. BlindRSS now asks YouTube's own app interface for the audio stream directly, the method used by the foo_ytpyp foobar2000 component, instead of running yt-dlp first. yt-dlp is still used for other sites, for video downloads, and as a backup when this fails.

## 0.1.124

- Help, Report an Issue on GitHub asks for a title and a description in accessible dialogs, then opens GitHub's new issue page with both filled in and your BlindRSS version and system added. Sign in on GitHub and press Create.

## 0.1.123

- Updated the libraries used by BlindRSS, including wxDragon 0.9.25 and the bundled VLC 3.0.24 playback engine on Windows and macOS.
- Linux release builds install the VLC playback libraries and plugins directly. Release logs now show timing for each asset upload.
- Fixed the release build failure caused by a packaging library update.

## 0.1.122

- Updated the libraries used by BlindRSS, including wxDragon 0.9.25 and the bundled VLC 3.0.24 playback engine on Windows and macOS.
- Linux release builds install the VLC playback libraries and plugins directly. Release logs now show timing for each asset upload.

## 0.1.121

- Skip Silence no longer replays part of a podcast. On m4a episodes a skip could jump back as much as a minute, because the player landed on the start of a large block of audio instead of the exact spot. Every seek, including your own, now lands where it is aimed.
- Skip Silence now skips far more on streamed podcasts. Streamed episodes used stricter built-in settings instead of yours, and waited 5 seconds between skips. On one 87 minute episode that meant 52 silences found instead of 302. Streamed episodes now use your Skip Silence settings and the normal 2.5 second wait.
- Skip Silence no longer stops working partway through long streamed episodes. The silence scan reads the episode slowly, and some podcast servers drop slow connections after about 6 minutes, which ended the scan early. It now reconnects and carries on. The same fix covers playback through the built-in conversion route and AirPlay casting, which could stop early the same way.

## 0.1.120

- This release carries the changes from 0.1.118 and 0.1.119, whose builds never published: Help > About names the author and has a button for each link — the Forgejo and GitHub repositories, the projects site, the Telegram channel and the full credits — and Tab reaches each one, with Enter opening it.
- The README follows the shared layout and credits the libraries, vendored code and upstream projects BlindRSS uses.

## 0.1.119

- Help > About names the author and has a button for each link: the Forgejo and GitHub repositories, the projects site, the Telegram channel and the full credits. Tab reaches each one and Enter opens it.
- The README follows the shared layout and credits the libraries, vendored code and upstream projects BlindRSS uses.

## 0.1.118

- Help > About now lists the author, the GitHub and Forgejo pages, the projects site and the Telegram channel, and points to CREDITS.md for full credits.
- The README follows the shared layout and credits the libraries, vendored code and upstream projects BlindRSS uses.

## 0.1.117

- During audio playback, pressing Home or End no longer makes NVDA read the playing article again first. The row being left kept its playback-time title rewrite for the moment selection moved, which NVDA read as the row it still had focus on. The title now updates on the next poll, after focus has settled on the new row, so Home and End land directly on the new article.

## 0.1.115

- The HTML view no longer traps the keyboard. Since 0.1.114, after Control+Shift+H, F6, Shift+F6, Escape, Tab and Shift+Tab did nothing, and only a restart got the feed tree and article list back. The keys work again, in the main window and in the article window.
- Control+F, F3 and Shift+F3 now act only in the article text. In the feed tree, the article list and the search box they no longer open Find or search the article.

## 0.1.114

- Rich View reuses its HTML document instead of reloading the browser for every article. Updates run after the UI event handler returns, preserving the keyboard bridge and keeping the interface responsive while HTML is replaced.
- Returning to an article in the main reader reuses its cached rich HTML. Fast selection changes fetch only the article you settle on, duplicate requests share one fetch, and late answers cannot replace a newer selection.
- Rich View no longer downloads and extracts a second, hidden plain-text copy of the same article. Switching to the text reader loads that version when needed.
- The article window reports HTML completion after the browser has applied the article, and keeps keyboard focus on the visible reader.

## 0.1.113

- Open Article works again. Since 0.1.110 the article window stayed on "Loading article..." forever, in both the text and HTML views, even though the page had already loaded: the window's timer crashed every time an answer came back. Pages now appear as soon as they load.
- GSMArena's battery test page reads as a real table again: "Table with 370 rows", then one "Row N: Phone: ...; Active use score: ..." line per phone, instead of one enormous "Table data:" line. Very long tables are normally treated as page layout, but this one is known data, as in the Python app.
- Android Authority full text no longer opens with photo credits such as "Kaitlyn Cimino / Android Authority" or the "Add Android Authority on Google:" promo. Credits under later photos, including brand-only ones like "Amazfit", are gone too.
- Footnotes no longer end with a stray "↩" (the jump-back link), and an article no longer ends on a bare heading like "Links:" when the list under it was not part of the article.

## 0.1.112

- HTML view no longer traps the keyboard. In the main window, Shift+Tab from the first link on the page now goes back to the article list, and Tab from the last link moves on to the feed tree, instead of dropping focus somewhere silent where even F6 stopped working. F6, Shift+F6 and Escape also work if focus ever lands on the HTML view's frame.
- The article window's HTML view now takes keyboard focus when the page appears. Before, focus stayed on the hidden text box, so NVDA kept reading "Loading article..." even though the page had loaded. In that window, Escape closes it, Ctrl+Shift+H switches views, and Shift+Tab, F6 or Tab past the last link return to the "Show in HTML view" switch.
- Switching between the text and HTML views (Ctrl+Shift+H) moves focus with the reading pane instead of leaving it on the hidden one.

## 0.1.111

- The system tray icon's text now shows how many unread articles and unread podcasts you have, right next to the BlindRSS name — and goes back to the plain name when there are none. There is also a new "Announce Unread Articles and Podcasts" command (default Ctrl+Shift+B, changeable in Tools > Keyboard Shortcuts, and in the Help menu) that speaks the counts whenever you want them.

## 0.1.110

- YouTube account sign-in works again. It failed with "Sign-in failed: request failed: http status: 403" before showing a code, because sign-in asked Google for a scope the YouTube TV client is not allowed to use. It now requests the same scopes as the Python app, and account sync reads your subscriptions from the TV client's channel page instead of the public YouTube Data API, which the TV client cannot use either.
- Copied text now stays on the clipboard after BlindRSS closes. Before, copying a feed URL (or anything else) and then closing the app emptied the clipboard, so there was nothing left to paste.
- The article window no longer sits on "Loading article..." forever. If a page takes too long to load, the window now says so and stops, with the usual advice on what to try, instead of waiting indefinitely.

## 0.1.109

- Open Article: pressing Enter now opens the article, from the address field or after ticking "Open in HTML view". Before, Enter did nothing and the dialog stayed open. Enter also presses OK in Feed Properties, Article Columns, the Equalizer, Configure Persistent Search and the other OK/Cancel dialogs.
- Articles whose web page wraps its paragraphs over several source lines (such as the netmeister.org blog) now show each paragraph on one line in the text view, so Ctrl+Up and Ctrl+Down move a whole paragraph at a time. Pages laid out inside a table no longer repeat the whole article at the end as "Table data".
- Open Article in HTML view now heads the page with the article's own title instead of its web address.

## 0.1.108

- Player announcements can now be turned off, like in BlindRadio. Settings, Notifications, Announcements has three new rows: Playback status (Playing, Paused, Loading media), Position after seeking (elapsed, remaining and total time, beginning or end of track) and Volume change. Each can be None, Only speech, Only Braille or Speech and Braille; all start on, as before. Load failures still speak under Other notifications.
- Go to the beginning of the current file or podcast with Ctrl+Home (Option+Home on macOS), from the main window or the player, or with Home alone in the player window. Also in the Player menu as Go to Beginning.

## 0.1.107

- Player seek options: fixed Back 60 seconds / Forward 60 seconds buttons plus a Jump to Time dialog (hours:minutes:seconds, minutes:seconds or seconds), alongside the user-configurable seek step in Settings.

## 0.1.106

- Windows Latest: image galleries no longer leave their title and slide counter ("Windows 11 running on iPhone Duo", "1 of 3") in the middle of articles, in the text view or the Rich View. Section headings stay.
- The Rich View no longer stops on empty image links, and Windows Latest articles no longer end with the "The post ... appeared first on Windows Latest" line in either view.

## 0.1.105

- Escape now closes every dialog: Feeds with Errors, About, Find a Podcast or RSS Feed, Podcast Archive, Video Search, Filter Rules, Import Site Cookies, YouTube Account, Keyboard Shortcuts, Add BlindRSS Shortcuts, Configure Persistent Search, Open Article and the rest. Escape does what the dialog's Close or Cancel button does.
- Times in Feeds with Errors (and Article History and Import Site Cookies) now show your computer's local time instead of GMT.
- Feed commands such as Remove Feed, Edit Feed, Refresh Feed and Feed Properties now tell you when no feed is selected, and category commands such as Remove Category tell you when no category is selected, instead of doing nothing.
- The Atlantic: recommended-article cards such as "[Ian Bogost: Airport chaos began long before the ground stop]" no longer appear in the middle of articles, in the text view or the Rich View.

## 0.1.104

- View Changelog now opens the whole release history as one page in your default web browser, the way BlindRadio does it — faster and more comfortable than the in-app viewer it replaces, which is gone.

## 0.1.103

- Detect Feeds on Page (Feeds menu) works again. It silently did nothing because its menu command shared an ID with Stop AirPlay Cast, so choosing it ran that instead — and with no cast running, nothing happened at all.
- Escape now closes the Add Feed dialog, like it does elsewhere. Before, cancelling out of Add Feed meant pressing the Cancel button.

## 0.1.102

- In the Rich Full-Text View, pressing Alt (or F10) no longer opens the menu silently. It does nothing there now, so NVDA keeps speaking. Escape or F6 returns to the article list, where Alt works as usual.

## 0.1.101

- The YouTube Account dialog (Tools menu) is now the full account manager: sign out, copy or open the sign-in code while one is waiting, choose the category your subscriptions go into, toggle automatic updates, and update the account right away — not just sign in.
- Settings path fields (download folder, playback cache, cookies file, backup folder, and the FFmpeg, FFprobe and yt-dlp paths) now have Browse buttons, and the media tools page shows the detected path for each tool.
- The YouTube settings page can import cookies from your browser with a guided flow: install the export extension, export your cookies, and BlindRSS finds the export in your Downloads.
- Video Search has a Filter Results choice that narrows the results to one site without searching again, and results that only had a web address for a title now pick up their real title in the background.
- Rokfin links that yt-dlp cannot play now try Rokfin's public stream directly, and tell you when a post needs a Rokfin login.
- The player now says "Beginning of track" or "End of track" when a seek cannot move any further.
- The notifications feed picker now works the way it reads: checked feeds send notifications, with Check All and Uncheck All buttons.
- The About dialog has buttons for the author's GitHub, the repository, and the changelog.
- The article right-click menu now says Add to Favorites or Remove from Favorites, matching what will actually happen.
- Playback now honours the playback_resolve_timeout_s setting for redirect lookups and yt-dlp timeouts.

## 0.1.100

- The Rich Full-Text View no longer shows video cards with "Watch on YouTube" links, "Related Roundup" footer lines, "[Read: ...]" and "[Watch: ...]" recommendation cards, newsletter promos, or Axios photo captions mid-article. Videos now show as a single playable embed.
- The Rich Full-Text View no longer traps keyboard focus: Shift+Tab at the top returns to the article list, Shift+F6 to the feed tree, F6 or Escape to the article list, and Ctrl+Shift+H switches back to plain text.

## 0.1.99

- TechCrunch articles no longer end with the affiliate disclosure ("When you purchase through links ...") and the trailing author bio with its "View Bio" line in full text.

## 0.1.98

- Atlantic articles no longer show the in-article recommendation cards such as "[Read: Is Marco Rubio the happiest Cabinet member?]" in full text.
- Sky News articles no longer show only "Powered and protected by Akamai". The Akamai bot wall is now recognised as a block page, so the normal fallback chain fetches the story text instead of displaying the block notice.

## 0.1.97

- Alt+Tab now keeps your place again. The last fix only restored focus at the moment Windows switched windows back, and wx could reset it to the All Articles tree right after. Focus is now also restored again a moment later, once the switch has settled.

## 0.1.96

- Skip Silence no longer clips the first words after a pause. Skips now land exactly where the silence ends instead of several hundred milliseconds into the next word.

## 0.1.95

- Switching back to BlindRSS with Alt+Tab now restores the control you were using when Windows activation falls back to the feed tree. Article-list focus, article-text selection, and other native controls are preserved. Clicking a different control still follows the mouse.

## 0.1.93

- Wired articles no longer end with the "Power up with unlimited access to WIRED ... Subscribe Today" sales pitch in full text.
- Fixed missing spaces between words in full text where a page puts a link or bold text inside italics, for example "Will Knight’sAI Lab" on Wired. These now read "Will Knight’s AI Lab".

## 0.1.92

- NPR stories without transcripts now show their short article text cleanly, without player controls, embed code or NPR's anti-fraud notice. Full transcripts and fuller feed text remain preserved.

## 0.1.91

- BlindRSS uses much less CPU while it sits idle. The tray's Unread count was recounted against the whole database about seven times a second; it now updates every two seconds, which removes most of the background load on large libraries.
- Chapters embedded in local MP4, M4A and M4B files now load. Earlier versions looked for them in the wrong place and found none, so audiobooks and podcasts with real chapters showed no chapter list.

## 0.1.90

- Fixed keyboard focus getting trapped between the Search field and Search button after switching back with Alt+Tab. Tab from the Search button, Shift+Tab from the field, and Escape from either control now return to the feed/category tree.
- Turning off Search in the View menu now hides both the field and button, including at startup. The search shortcut shows the row before focusing it.

## 0.1.89

- New: Help > View Changelog. The whole release history is built into the app and reads offline: pick a version from the list to jump straight to it, or just read through, and Find works the same as in the user guide. Handy when an update skips versions — upgrading from 0.1.85 to 0.1.88, for instance, you can now read what 0.1.86 and 0.1.87 changed.
- Fixed a gap in the release history itself: 0.1.87 never got its own release page. Its change (dialogs opened from the reader return to the reader) shipped inside 0.1.88 and is in the changelog there.

## 0.1.88

- Closing a dialog you opened while reading an article now puts you back in the article text, where you were, instead of in the article list.
- On a busy Mac, BlindRSS no longer mistakes the bundled yt-dlp for a broken copy and tries to replace it. yt-dlp can take a few seconds to start there, so a slow first start now gets one more try.

## 0.1.86

- A Miniflux (or other hosted account) sync finishing in the background no longer moves keyboard focus. Reading an article, browsing the list or typing in search, focus stays where it was instead of jumping to the feed tree. The tree is also left alone when the sync changed nothing in it, which removes the short freeze and the double "All Articles" announcement.
- The same focus protection now covers the live updates shown while a local refresh is still running.

## 0.1.85

- Miniflux refresh is much faster. After the first sync, BlindRSS asks the server only for articles added or changed since the last complete sync (new posts, read and starred changes) instead of downloading every feed's whole history each time, fetches feeds in parallel, and saves everything in one database write. The first refresh after updating still downloads everything once.
- A Miniflux refresh that fails part-way no longer leaves a half-updated article list.
- The Delete key works again. In the article list it deletes the selected articles, with the same confirmation as the context menu; Shift+Delete deletes without asking. In the feed tree it removes the selected feed or category, with its confirmation.
- Each folder keeps its own place in the article list. Visiting another folder and coming back to All Articles no longer moves you to the article you were on in that other folder.
- Until you pick an article, focus stays on the newest one: as a refresh brings in new articles, focus moves to them, like the Python app.
- While reading an article, the status bar shows your position as "Line 3 of 64", updated as you move, like the Python app.
- BBC articles show their publish date ("Published 9 November 2026") instead of a bare "Published".
- MacRumors articles keep the date and author line separate from the first paragraph.

## 0.1.84

- Article-list dates now match the Python app: recent articles say "51 minutes ago" or "2 hours ago"; articles older than 24 hours show local date and time without seconds or a timezone suffix. Half-hour timezones, including GMT+3:30, are supported.
- Bluesky and other feeds with missing article titles now use a short preview of the post text, like the Python app. Already-cached "No Title" articles also show their available description text without losing read or favorite status.

- Fixed a possible article-text crash when embedded scripts contain non-ASCII characters.

## 0.1.82

- YouTube playback and downloads survive more of YouTube's blocking. When every normal route fails, the app now makes one last attempt with a fresh anonymous browser session (the Python version's final retry), then gives up quietly when no browser session is available.
- Announcement speech no longer needs a screen reader running. On Windows it falls back to the built-in Windows voice when neither NVDA nor JAWS is speaking; on Linux it uses Speech Dispatcher.
- Miniflux users: feed fetches that the server blocks now recover through the browser fallback instead of failing outright.
- Stopping a frozen (single-file) yt-dlp no longer leaves orphaned worker processes and temp folders behind.

## 0.1.81

- Fixed the "Refresh complete" count missing most new articles. Only feeds that finished on the very last tick were counted, so a 54-feed refresh could report a handful of new articles while the list showed many more. The count now covers the whole refresh.

## 0.1.80

- New articles now appear while a refresh is still running. Before, the article list and unread counts only updated when the last feed finished; now each feed's articles show up as that feed completes, the way the Python version behaves. Your place in the list and your keyboard focus stay put while the rows arrive.
- Removed the main window's two rows of toolbar buttons. They trapped keyboard focus after Alt+Tab — once focus landed on a button there was no way back to the feed tree or the article list except restarting. Every action they offered is still available in the menus, the feed-tree and article-list context menus, or keyboard shortcuts; only the search field and its Search button remain. Deleted Articles is now also listed in the article list's context menu when the list is empty.

## 0.1.79

- Fixed the article text jumping back to the first line when you Tab away and back. The earlier attempt at this fix never ran in the main window: its focus handler was bound before another one that took the event first. There is now a single focus handler that restores your reading place, with a deferred restore for the way screen readers move focus, and your position is also tracked as you arrow through the text. A new article still starts at the top.
- Fixed a finished refresh yanking focus out of the article list into the Feeds tree. The tree now only rebuilds when its shape actually changed; when only unread counts changed it patches the labels in place, and when nothing changed it does nothing at all — and your focus stays where it was.
- Fixed GitHub feeds (commit and release feeds) failing with an error. GitHub intermittently answers feed requests that carry stale session cookies with a "try again" page instead of the feed. Such failures are now retried without the site cookies, and the retry is only taken when it actually returns a feed — otherwise you still see the original error.
- Fixed MacRumors articles still ending with the site's footer (push notifications pitch, Videos and Guides lists, Other Stories) when the extra text comes from the feed server itself rather than the article page. The footer is now cut from server-provided text too; what is stored stays untouched.

## 0.1.78

- The in-app updater now checks this repository's Forgejo releases instead of GitHub Releases. There is no GitHub fallback: Check for Updates looks only at the Forgejo host, and downloads still verify against the release signing key before anything installs.
- Release signing moved to the per-product key (key ID FC1444911E7601CC). The old shared key no longer verifies anything.

## 0.1.77

- Fixed MacRumors image credits still appearing in articles. The credit is not part of a figure caption — MacRumors prints it as a short line of its own after the photo ("Image credit: MacRumors forum member ..."), and it was gluing itself onto the next paragraph. Standalone image credit lines are now removed before the article is read, in the plain text view and the HTML view alike.
- Fixed the MacRumors footer still appearing at the end of articles when it arrives glued onto the article text with no paragraph break (push notifications pitch, subscribe links, Videos and Guides lists, Other Stories). The footer is now cut at its own wording wherever it starts, not only when it begins a paragraph.
- Fixed the article text still losing your place when you Tab away and back in the main window. The first fix for this was in place but never ran: another focus handler, bound after it, was taking the event first (wxWidgets runs focus handlers in reverse binding order). The reading-place restore is now bound last, so it actually runs. Your place is kept, and a new article still starts at the top.
- The status bar now reports refresh progress the way the Python version does. A full refresh counts "Checked 12 out of 55" as feeds finish, a failed feed names itself ("Error checking: Site Name (12 out of 55)"), refreshing one feed says "Refreshing feed: Site Name...", and a category refresh says "Refreshing category: Name...". Before, a refresh only announced the total number of feeds at the start and then went quiet.

## 0.1.76

- Fixed an extra chime or ding when the Settings dialog closes. The Save and Cancel buttons now carry the standard dialog button ids, the way the Python version's OK and Cancel buttons do, so pressing Enter in a field to save and close no longer falls through to the Windows default beep.

## 0.1.75

- Fixed figure captions and photo credits leaking into article text. Ars Technica, Windows Latest, and other sites print a caption and a "Credit:" line under each photo; both now stay out of the article, in the plain text view and the HTML view alike. Ars Technica also hid a second copy of each caption in its photo lightbox data; that copy is gone too.
- Fixed MacRumors articles carrying the site's Popular Stories rail in the middle of the article and its footer (push notifications pitch, Videos and Guides lists, Other Stories) at the end. Both are cut; the article body is untouched.
- Fixed Windows Latest articles ending with the "The post ... appeared first on Windows Latest" line. It is removed.
- Fixed the article text losing your place when you Tab away and back. Your reading position in the article is now kept — in the main window, in the separate article window, and in the article history and feed error details — and a new article still starts at the top.
- Fixed Find in the article text (Ctrl+F). Pressing Enter after typing your search now moves to the first match from where you were reading, instead of leaving the cursor on the first line. Shift+F3 at the first match now announces "No more occurrences", like F3 does at the last match.
- Fixed the feed tree's shape. It no longer opens on a "Feeds" parent that contains everything: like the Python version, the top level is now All Articles, Favorites, and your categories side by side, with Uncategorized at the bottom. All Articles is a plain entry in the list, not a folder.


## 0.1.74

- Fixed Settings changes silently not saving. Numeric
  settings were plain text boxes whose contents were only
  written when they parsed as a number, so clearing a
  field — for example clearing the Refresh Interval's
  300 to turn scheduled refresh off — quietly kept the
  old value. The Refresh Interval is now a list of
  presets from Never to 4 hours, like the Python
  version, and every other numeric setting is now a
  spin control that always holds a valid value, so what
  you see in Settings is always what gets saved.
- Pressing Enter in a Settings field now saves and
  closes the dialog, matching the Python version's OK
  button.

## 0.1.73

- Opening Settings and closing it again — with Escape, Cancel, or OK — could crash the app if the soundcard list had not finished loading yet: the background timer that fills the list in kept running after the window was gone and wrote into its controls. Fixed: the window's background timers now stop before the window closes. The same latent fault was fixed in the Video Search, Feed Errors, YouTube sign-in, and Import Cookies windows, which shared the pattern.

## 0.1.72

- Interface translations now run on patois (the gettext system by Quin that Paperback uses): the 15 language catalogs are compiled into the app itself instead of shipping as a folder of files, and wxWidgets' own stock strings — standard dialog buttons and the like — follow the same interface language for the first time. One visible removal: the Translation Updates settings are gone, because translations now arrive with app releases rather than downloading separately between them. Regional catalogs that existed but could never be selected before, such as Flemish (nl_BE), now work.

## 0.1.71

- Feeds failing with "feed cache: database is locked" during a refresh, and the app stalling so it was hard to move around while feeds refreshed: the database now uses the same connection setup as Python (WAL journal mode, 60-second busy timeout), so refresh workers writing no longer block reading and navigation.
- NPR program feeds refresh with no audio: fixed. NPR audio is now discovered per session, the way Python does it — every refresh re-resolves each story's audio from NPR's embed player, so stories whose audio posts after the story itself gain it on the next refresh, and NPR feeds are always fetched in full instead of being shortcut as unchanged.
- The Settings window took seconds to open and the app could destabilize after saving: opening Settings no longer builds a throwaway media player just to list soundcards. The list is filled in the background through a minimal audio-only instance, like Python, and the window opens immediately.

## 0.1.70

- The General tab's "Check for updates:" frequency (translation updates) gains a Never option: automatic update checking can now be fully disabled from that control. The manual Check for Updates button still works with Never selected.

## 0.1.69

- A refresh finishing while you read no longer throws you back to the top of the article list. The article you have selected and focused is kept by identity and restored at its new position after the rebuild, so new articles arriving above yours do not move you.
- Refreshes are silent by default now: the spoken "Refresh Feeds", "Refresh stopped" and "Refresh complete: N new articles" alerts are off unless you turn them on. Each has its own setting in Settings → Announcements — Start update, Stop update, and the new Refresh results row at the end of the list. The status bar still shows the result, and the completion sound is unchanged.

## 0.1.68

- Release notes are now written for people, in this file, and both the GitHub release and the updater show them — no more bare "Full Changelog" compare link.
- Detect Audio no longer throws you back to the first article in the folder when it finds audio. The article's row is updated where it sits, and your place in the list is kept.
- Closing the app in a way that cannot be interrupted — for example while an update restarts it, or at Windows shutdown — can no longer trip an internal consistency check in the close handling. Both close handlers (the main window and the Podcast Archive dialog) now check whether a close may be vetoed before vetoing it.
- Skip Silence now reacts as quickly as the Python app: while it is on, the player checks the position every 280 ms instead of once a second, so skips land when the silence starts instead of up to a second late.

## 0.1.67

- The tools the app relies on — yt-dlp, Deno, ffmpeg and ffprobe — now ship inside the package in a `bin` folder, so playback and extraction helpers are present from the first run instead of being fetched afterwards.
- The macOS download is a real BlindRSS.app inside the dmg.
- Closing the window to the tray is now the default for new installs, matching the Python app. Your existing setting is unchanged.

## 0.1.66

- Cookie import now works with current Chrome, Edge and Brave profiles, whose cookies use the newer app-bound (v20) encryption: one Windows approval prompt the first time, then it runs silently. A browser database that is locked because the browser is open is read safely from a shadow copy instead of failing.

## 0.1.65

- Sites that block plain feed readers with browser fingerprint checks can now be fetched: a browser-impersonation stage serves both full-text extraction and feed refresh, with a per-feed setting of Auto, Always or Never.
- The yt-dlp download at startup could never finish — the download was cut off at 10 MB and every copy of yt-dlp is bigger than that. Downloads now stream to disk, and the error message is no longer doubled.
- YouTube channel feeds add and refresh again: when the channel feed itself refuses the request, the channel's uploads are listed through yt-dlp instead, the same recovery the Python app uses.

## 0.1.64

- Ctrl+Up and Ctrl+Down move by paragraph in the article reader again.
- Articles show their date, author and link header again, and full text shows title and author — and the blank lines between paragraphs that made the screen reader stop on empty lines are gone.
- The focus trap that could strand you on the Add Feed button after Alt+Tab is fixed structurally: the toolbar buttons and search box live on their own panel now.
- Menu items announce their shortcuts (for example "New Feed (Ctrl+N)"), and the labels update when you rebind a shortcut.
- A failed refresh no longer flashes a PowerShell window into the speech history; sounds play inside the app.
- Uncategorized sits at the bottom of the folder tree, below Smart Folders.
- Tabbing into the article list focuses and reads the first article.
- Detect Audio finds NPR audio: it runs the full detection pipeline (publisher routes, then yt-dlp) instead of only scanning the article page.
- While media plays, Ctrl+arrows drive the player from the main window: Left/Right seek, Up/Down volume.

## 0.1.63

- Chapters embedded in local MP4, M4A and M4B files are listed, and YouTube chapters arrive fast and stay consistent within a session.
- Cast discovery merges a TV that answers on two protocols into one entry with its video-capable path, and the repeated discovery searches find more devices.

## 0.1.62

- Escape closes every dialog in the app, and the cast queue window too.

## 0.1.61

- No more "debugging check" dialogs: the interface library is built the way release builds are meant to be, with its developer consistency checks compiled out.
- No console window opens when the app starts on Windows.

## 0.1.60

- A reconciliation sweep over the whole feature audit: stored browser cookies are pruned the way the Python app prunes them, the automatic full-text delay matches, and the remaining small divergences found by the audit are closed or recorded.

## 0.1.59

- Browser recovery for blocked pages, feed discovery and search, OPML and Google Takeout import, the archive manager, casting from the Caster engine, and the settings and help surfaces complete the feature audit's fourth wave.

## 0.1.57

- One player session everywhere, Podcasting 2.0 and YouTube chapters, the keyboard shortcut editor over one flat shortcut map, and Skip Silence rewritten on a real voice-activity detector.

## 0.1.56

- Refresh runs on workers so the window stays responsive, hosted providers (Inoreader, Miniflux and friends) sync completely, YouTube views merge like the Python app's, and translation requests follow the article you are reading.

## 0.1.55

- Data safety first: configuration saves are atomic, category changes are transactional, the Deleted Articles dialog is rebuilt, and updates move to the signed updater used by the other apps — every download is signature-checked before it is offered.

## 0.1.0-0.1.54

- The Rust build-out: the Python BlindRSS feature set transferred piece by piece — feeds and categories, the reader, the media player with resume and chapters, hosted providers, YouTube, casting, archives, and the signed self-updater — while the Python app remained the shipping product.
