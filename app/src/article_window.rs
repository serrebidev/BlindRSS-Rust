//! Standalone reader with cached plain/rich modes and window-local commands.

use patois::t;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use wxdragon::event::webview_events::WebViewEvents;
use wxdragon::event::window_events::WindowEvents;
use wxdragon::prelude::*;
use wxdragon::widgets::webview::{WebView, WebViewBackend};

use crate::rich_view::RichView;

pub fn open(title: &str, body: &str, url: Option<&str>) {
    open_impl(title, body, url, None, false, false, "");
}

/// Open for a stored article whose author is known (the main
/// window's Open Article / deleted-article paths): the author
/// feeds the full-text render header, as Python's
/// `render_full_article(fallback_author=...)` does.
pub fn open_article(title: &str, body: &str, url: Option<&str>, author: &str) {
    open_impl(title, body, url, None, false, false, author);
}

/// Open Article from URL (Python `gui/article_window.py`,
/// Audit 8 G13): the window opens immediately in the chosen
/// starting mode and the page loads asynchronously under the
/// window's generation guard; plain results pass through
/// automatic translation, and a failed load shows Python's
/// readable failure text in the reader instead of leaving it
/// on "Loading article...".
pub fn open_url(url: &str, rich: bool) {
    open_impl(
        url,
        &t("Loading article..."),
        Some(url),
        Some(rich),
        true,
        true,
        "",
    );
}

/// How long the article window waits for a load before it
/// resolves with the failure presentation instead of
/// sitting on "Loading article..." forever (Brandon's
/// report, 2026-11-15; enforced in open_impl's timer).
const LOAD_DEADLINE: std::time::Duration = std::time::Duration::from_secs(120);

/// A finished load: (page title, reader text or rich HTML)
/// on success, a readable reason on failure.
type LoadResult = Result<(String, String), String>;

/// The in-flight load: (token, rich?, start time).
type PendingLoad = RefCell<Option<(u64, bool, std::time::Instant)>>;

/// Clear the pending load once its answer arrives. The shared
/// borrow must end before the mutable one: holding it across
/// an `if let` body panicked "RefCell already borrowed" on
/// every answer, so the window never left "Loading article..."
/// (v0.1.110 - v0.1.112).
fn settle_pending(pending: &PendingLoad, token: u64) {
    let answered = matches!(*pending.borrow(), Some((t, _, _)) if t == token);
    if answered {
        *pending.borrow_mut() = None;
    }
}

/// Python `core/open_article.py` `_reason_from`: one
/// readable line out of a failure, whitespace-collapsed and
/// capped.
fn failure_reason(reason: &str) -> String {
    let collapsed = reason.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > 400 {
        format!(
            "{}...",
            collapsed.chars().take(397).collect::<String>().trim_end()
        )
    } else {
        collapsed
    }
}

/// Python `failure_text`: the plain stand-in shown when the
/// page could not be read.
fn failure_text(url: &str, reason: &str) -> String {
    let reason = failure_reason(reason);
    let mut parts = vec!["This page could not be read.".to_string()];
    if !reason.is_empty() {
        parts.push(reason);
    }
    if !url.is_empty() {
        parts.push(format!("Address: {url}"));
    }
    parts.push(
        "Try opening it in your browser, or import that site's cookies from Tools > Import Site Cookies if it is behind a check."
            .to_string(),
    );
    format!("{}\n", parts.join("\n\n"))
}

fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Python `failure_html`: the same explanation as a fragment
/// for the rich reader, a real `<article>` with an `<h1>` so
/// heading navigation still lands somewhere.
fn failure_html(url: &str, reason: &str) -> String {
    let reason = failure_reason(reason);
    let mut body = "<h1>This page could not be read.</h1>".to_string();
    if !reason.is_empty() {
        body.push_str(&format!("<p>{}</p>", html_escape(&reason)));
    }
    if !url.is_empty() {
        body.push_str(&format!(
            "<p><a href=\"{}\">{}</a></p>",
            html_escape(url),
            html_escape(url)
        ));
    }
    body.push_str(
        "<p>Try opening it in your browser, or import that site's cookies from Tools &gt; Import Site Cookies if it is behind a check.</p>",
    );
    format!("<article>{body}</article>")
}

/// Python `title_from_rendered_html`: the `<h1>` the rich
/// renderer wrote, for the window's caption.
fn title_from_rich_html(fragment: &str) -> String {
    let lower = fragment.to_lowercase();
    let Some(start) = lower.find("<h1") else {
        return String::new();
    };
    let Some(open_end) = lower[start..].find('>') else {
        return String::new();
    };
    let inner_start = start + open_end + 1;
    let Some(close) = lower[inner_start..].find("</h1>") else {
        return String::new();
    };
    let inner = &fragment[inner_start..inner_start + close];
    // Strip any nested tags, then collapse whitespace.
    let mut text = String::new();
    let mut in_tag = false;
    for ch in inner.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => text.push(ch),
            _ => {}
        }
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Python `utils.collapse_blank_lines`: drop empty lines,
/// one paragraph per line.
fn collapse_blank_lines(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    normalized
        .lines()
        .map(|l| l.trim_end())
        .filter(|l| !l.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

fn open_impl(
    title: &str,
    body: &str,
    url: Option<&str>,
    start_rich: Option<bool>,
    start_load: bool,
    translate_plain: bool,
    author: &str,
) {
    let frame = Frame::builder()
        .with_title(&format!("BlindRSS - {title}"))
        .with_size(Size::new(760, 560))
        .build();
    let layout = BoxSizer::builder(Orientation::Vertical).build();
    let rich = CheckBox::builder(&frame)
        .with_label(&t("Show in &HTML view"))
        .build();
    layout.add(&rich, 0, SizerFlag::All, 4);
    let reader = TextCtrl::builder(&frame)
        .with_style(TextCtrlStyle::MultiLine | TextCtrlStyle::ReadOnly | TextCtrlStyle::Rich2)
        .build();
    crate::dialogs::keep_text_place(&reader);
    crate::msaa_names::set_name(&reader, &t("Article text"));
    reader.set_value(body);
    layout.add(&reader, 1, SizerFlag::Expand | SizerFlag::All, 4);
    let web = WebView::is_backend_available(WebViewBackend::Default)
        .then(|| RichView::new(WebView::builder(&frame).build()));
    let rich_status = Rc::new(RefCell::new(String::new()));
    let focus_after_render = Rc::new(Cell::new(false));
    if let Some(view) = web.as_ref() {
        layout.add(&view.view(), 1, SizerFlag::Expand | SizerFlag::All, 4);
        view.show(false);
        // The main window's key bridge (Brandon's report,
        // 2026-11-15): WebView2 swallows Escape / F6 / Shift+Tab,
        // so without it a rich article window could not be
        // closed or left from the keyboard at all. Leaving the
        // page lands on the HTML view switch, Escape closes.
        view.add_user_script(
            crate::RICH_VIEW_KEYS_JS,
            wxdragon::widgets::webview::WebViewUserScriptInjectionTime::AtDocumentStart,
        );
        view.on_script_message_received(move |data| {
            data.event.skip(true);
            match data.get_string().as_deref() {
                Some("__escape") => {
                    frame.close(false);
                }
                Some("__toggle_rich") => {
                    frame.process_menu_command(4005);
                }
                Some("__focus_list" | "__focus_tree" | "__tab_out") => {
                    rich.set_focus();
                }
                _ => {}
            }
        });
        let shown = view.view();
        let status = rich_status.clone();
        let focus = focus_after_render.clone();
        view.on_rendered(move || {
            if !rich.is_checked() {
                focus.set(false);
                return;
            }
            frame.set_status_text(&status.borrow(), 0);
            if focus.replace(false)
                && !rich.has_focus()
                && (reader.has_focus() || shown.has_focus())
            {
                shown.set_focus();
            }
        });
        let navigation = view.clone();
        view.on_navigating(move |event| {
            if navigation.is_loading() || !event.get_target().unwrap_or_default().is_empty() {
                return;
            }
            if let Some(url) = event.get_url()
                && !crate::rich_embed_url(&url)
                && let Some(url) = crate::rich_external_url(&url)
            {
                event.event.event.veto();
                crate::open_article_link(&frame, &url);
            }
        });
        view.on_new_window(move |event| {
            if let Some(url) = event.get_url().and_then(|u| crate::rich_external_url(&u)) {
                crate::open_article_link(&frame, &url);
            }
        });
    }
    frame.set_sizer(layout, true);
    frame.create_status_bar(1, 0, -1, &t("Article status"));
    let url = url.unwrap_or("").to_string();
    rich.enable(web.is_some() && !url.is_empty());
    // Menus match Python's article_window.py (Batch 41a /
    // Audit 6 G1.5): File / Edit / View, same items, labels
    // and order. Ids keep the existing handler mapping below.
    let file_menu = Menu::builder()
        .append_item(
            4002,
            &t("Open in &Browser"),
            &t("Open this address in your web browser"),
        )
        .append_item(4001, &t("Re&load"), &t("Fetch this page again"))
        .append_separator()
        .append_item(
            4006,
            &format!("{}\tCtrl+W", t("Close &Window")),
            &t("Close this article window"),
        )
        .build();
    let edit_menu = Menu::builder()
        .append_item(
            4004,
            &t("&Copy Text"),
            &t("Copy the whole article to the clipboard"),
        )
        .append_item(
            4003,
            &t("Copy &Link"),
            &t("Copy this article's address to the clipboard"),
        )
        .build();
    let view_menu = Menu::builder()
        .append_check_item(
            4005,
            &format!("{}\tCtrl+Shift+H", t("&HTML View")),
            &t("Show the page as formatted HTML instead of plain text"),
        )
        .build();
    frame.set_menu_bar(
        MenuBar::builder()
            .append(file_menu, &t("&File"))
            .append(edit_menu, &t("&Edit"))
            .append(view_menu, &t("&View"))
            .build(),
    );
    let cached = Rc::new(RefCell::new(None::<String>));
    // The whole current plain-mode result (Audit 8 G12):
    // Copy Text copies this, not whatever the plain control
    // happens to hold while richer content is on screen.
    let current_text = Rc::new(RefCell::new(body.to_string()));
    let generation = Rc::new(Cell::new(0_u64));
    // The in-flight load (token, rich?, start time); the
    // timer enforces LOAD_DEADLINE against it.
    let pending: Rc<PendingLoad> = Rc::new(RefCell::new(None));
    let (tx, rx) = std::sync::mpsc::channel::<(u64, bool, Result<(String, String), String>)>();
    let load: Rc<dyn Fn(bool)> = {
        let url = url.clone();
        // URL windows have no feed title or body: their caption
        // and "Loading article..." placeholder are not article
        // data (Python `load_article` renders the URL alone), so
        // the page's own title heads the rich view, not the URL.
        let (title, fallback) = if start_load {
            (String::new(), String::new())
        } else {
            (title.to_string(), body.to_string())
        };
        let cached = cached.clone();
        let generation = generation.clone();
        let web = web.clone();
        let rich_status = rich_status.clone();
        let focus_after_render = focus_after_render.clone();
        let pending = pending.clone();
        Rc::new(move |reload| {
            let want_rich = rich.is_checked() && web.is_some();
            if let Some(bar) = frame.get_menu_bar() {
                bar.check_item(4005, want_rich);
            }
            if !want_rich {
                focus_after_render.set(false);
                reader.show(true);
                if let Some(view) = web.as_ref() {
                    view.show(false);
                }
                frame.layout();
                if !rich.has_focus() {
                    reader.set_focus();
                }
            }
            if !reload {
                if !want_rich {
                    return;
                }
                if let Some(html) = cached.borrow().as_ref() {
                    if let Some(view) = web.as_ref() {
                        *rich_status.borrow_mut() = t("HTML article loaded");
                        focus_after_render.set(reader.has_focus() || view.has_focus());
                        reader.show(false);
                        view.show(true);
                        frame.layout();
                        view.render(html, &url);
                    }
                    return;
                }
            } else {
                *cached.borrow_mut() = None;
            }
            if url.is_empty() {
                return;
            }
            generation.set(generation.get() + 1);
            let token = generation.get();
            *pending.borrow_mut() = Some((token, want_rich, std::time::Instant::now()));
            frame.set_status_text(&t("Loading article..."), 0);
            let tx = tx.clone();
            let url = url.clone();
            let title = title.clone();
            let fallback = fallback.clone();
            std::thread::spawn(move || {
                // catch_unwind: a panic anywhere in the
                // fetch/render cascade must still answer the
                // window — an unanswered load used to leave
                // it on "Loading article..." forever.
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let jar = blindrss_core::cookies::load_jar_beside(&crate::config_path());
                    let header = blindrss_core::cookies::cookie_header_for(&jar, &url);
                    if want_rich {
                        blindrss_core::article_html::render_rich_article(
                            &url,
                            &fallback,
                            &title,
                            "",
                            "",
                            &header,
                            "",
                            "",
                            &crate::ui_language(),
                        )
                        .map(|html| (String::new(), html))
                        .ok_or_else(|| "Could not load HTML; switch to the text reader.".into())
                    } else {
                        match blindrss_core::extract::fetch_full_text(
                            &url,
                            &header,
                            Some(&fallback),
                            "",
                        )
                        .0
                        {
                            // The extracted title rides along so
                            // the caption follows the page, and
                            // URL windows translate the plain
                            // result (Python's ArticleWindow
                            // translate callback, Audit 8 G13).
                            blindrss_core::ExtractOutcome::Article {
                                title: page_title,
                                text,
                                ..
                            } => {
                                let text = if translate_plain {
                                    crate::auto_translate_text(text)
                                } else {
                                    text
                                };
                                Ok((page_title, text))
                            }
                            blindrss_core::ExtractOutcome::Gate { reason } => Err(reason),
                            blindrss_core::ExtractOutcome::Empty => {
                                Err("No article text found".into())
                            }
                        }
                    }
                }))
                .unwrap_or_else(|_| Err("The article loader stopped unexpectedly.".to_string()));
                let _ = tx.send((token, want_rich, result));
            });
        })
    };
    let action = load.clone();
    rich.on_toggled(move |_| action(false));
    let action = load.clone();
    let source = url.clone();
    let cached_menu = cached.clone();
    let current_text_menu = current_text.clone();
    let web_menu = web.clone();
    frame.on_menu(move |event| match event.get_id() {
        4001 => action(true),
        4002 => {
            if !source.is_empty() {
                crate::open_article_link(&frame, &source);
            }
        }
        4003 => {
            crate::copy_to_clipboard(&source);
        }
        4004 => {
            // Copy Text copies the WHOLE current result in
            // the active mode (Python `on_copy_text`, Audit 8
            // G12): in HTML view that is the text of the
            // loaded document — never the hidden plain
            // control's stale contents. Ctrl+C in the reader
            // keeps its selection semantics untouched.
            let text = if rich.is_checked() && web_menu.is_some() {
                match cached_menu.borrow().as_ref() {
                    Some(html) => collapse_blank_lines(&blindrss_core::extract::html_to_text(html)),
                    None => current_text_menu.borrow().clone(),
                }
            } else {
                current_text_menu.borrow().clone()
            };
            if !text.trim().is_empty() {
                crate::copy_to_clipboard(&text);
            }
        }
        4005 => {
            rich.set_value(!rich.is_checked() && web_menu.is_some() && !source.is_empty());
            action(false);
        }
        4006 => {
            frame.close(false);
        }
        _ => event.skip(true),
    });
    // One result handler for worker answers AND the load
    // deadline below: both end in the same success/failure
    // presentation, so the window always resolves.
    let handle: Rc<dyn Fn(bool, LoadResult)> = {
        let cached_h = cached.clone();
        let current_text_h = current_text.clone();
        let title_h = title.to_string();
        let author_h = author.to_string();
        let source_h = url.clone();
        let web = web.clone();
        let rich_status = rich_status.clone();
        let focus_after_render = focus_after_render.clone();
        Rc::new(move |html, result| {
            match result {
                Ok((_title, text)) if html => {
                    *cached_h.borrow_mut() = Some(text.clone());
                    let page_title = title_from_rich_html(&text);
                    if !page_title.is_empty() {
                        frame.set_title(&format!("BlindRSS - {page_title}"));
                    }
                    if let Some(view) = web.as_ref() {
                        *rich_status.borrow_mut() = t("HTML article loaded");
                        focus_after_render.set(reader.has_focus() || view.has_focus());
                        reader.show(false);
                        view.show(true);
                        frame.layout();
                        view.render(&text, &source_h);
                    }
                }
                Ok((page_title, text)) => {
                    *current_text_h.borrow_mut() = text.clone();
                    // The plain result is a full-text render:
                    // it carries Python's Title:/Author: header
                    // (render_full_article), not the bare body.
                    let display_title = if page_title.is_empty() {
                        title_h.as_str()
                    } else {
                        page_title.as_str()
                    };
                    reader.set_value(&crate::fulltext_reader_text(
                        display_title,
                        &author_h,
                        &text,
                    ));
                    if !page_title.is_empty() {
                        frame.set_title(&format!("BlindRSS - {page_title}"));
                    }
                    frame.set_status_text(&t("Article loaded"), 0);
                }
                Err(error) => {
                    // URL windows show Python's readable
                    // failure content in the reader itself
                    // (Audit 8 G13); article windows keep the
                    // status-only behaviour.
                    if start_load && html {
                        if let Some(view) = web.as_ref() {
                            *rich_status.borrow_mut() = t("This page could not be read.");
                            focus_after_render.set(reader.has_focus() || view.has_focus());
                            reader.show(false);
                            view.show(true);
                            frame.layout();
                            view.render(&failure_html(&source_h, &error), &source_h);
                        }
                    } else if start_load {
                        let text = failure_text(&source_h, &error);
                        *current_text_h.borrow_mut() = text.clone();
                        reader.set_value(&text);
                        frame.set_status_text(&t("This page could not be read."), 0);
                    } else {
                        frame.set_status_text(&error, 0);
                    }
                }
            }
        })
    };
    let timer = Box::leak(Box::new(Timer::new(&frame)));
    let pending_tick = pending.clone();
    timer.on_tick(move |_| {
        while let Ok((token, html, result)) = rx.try_recv() {
            settle_pending(&pending_tick, token);
            if token != generation.get() || html != rich.is_checked() {
                continue;
            }
            handle(html, result);
        }
        // The load deadline (Brandon's report, 2026-11-15):
        // the pipeline's own worst case is far longer than
        // anyone will wait — a yt-dlp comment run alone may
        // take 900 s — and a stuck or slow worker used to
        // leave this window on "Loading article..." for
        // good. Past the deadline the window resolves with
        // the failure presentation; the late answer is
        // generation-stale by then and drops.
        let overdue = match &*pending_tick.borrow() {
            Some((token, html, since)) => {
                *token == generation.get()
                    && *html == rich.is_checked()
                    && since.elapsed() >= LOAD_DEADLINE
            }
            None => false,
        };
        if overdue {
            let (_, html, _) = pending_tick.borrow_mut().take().unwrap();
            generation.set(generation.get() + 1);
            handle(
                html,
                Err("Loading this article took too long, so it was stopped.".to_string()),
            );
        }
    });
    timer.start(150, false);
    frame.on_close(move |event| {
        timer.stop();
        event.skip(true);
    });
    frame.bind_internal(EventType::CHAR_HOOK, move |event| {
        let key = event.get_key_code().unwrap_or(0);
        if key == 27 {
            frame.close(false);
            event.skip(false);
        } else if key == 13
            && reader.has_focus()
            && !event.control_down()
            && !event.alt_down()
            && blindrss_core::config::Config::load(&crate::config_path())
                .unwrap_or_default()
                .get_bool("article_structure_links", false)
            && crate::open_reader_link(&reader, &frame)
        {
            event.skip(false);
        } else {
            event.skip(true);
        }
    });
    frame.show(true);
    reader.set_focus();
    if start_load {
        // URL window (Audit 8 G13): start in the mode the
        // Open Article dialog chose and fetch at once.
        rich.set_value(start_rich.unwrap_or(false) && web.is_some());
        load(true);
    } else {
        let cfg = blindrss_core::config::Config::load(&crate::config_path()).unwrap_or_default();
        if cfg.get_bool("full_text_rich_view", false) && web.is_some() {
            rich.set_value(true);
            load(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answered_load_settles_without_a_borrow_panic() {
        // Open Article stuck on "Loading article..." (v0.1.112
        // report): the tick panicked here on every answer.
        let pending: PendingLoad = RefCell::new(Some((3, false, std::time::Instant::now())));
        settle_pending(&pending, 2);
        assert!(pending.borrow().is_some(), "a stale answer keeps the load");
        settle_pending(&pending, 3);
        assert!(pending.borrow().is_none(), "its own answer clears it");
    }

    #[test]
    fn copy_text_source_is_the_whole_current_result() {
        // Audit 8 G12: Copy Text in rich mode copies the
        // loaded document's text with blank lines collapsed
        // (Python `collapse_blank_lines(html_to_text(...))`),
        // so what is copied matches what is on screen.
        let html = "<h1>Head</h1><p>One</p>\n\n<p>Two</p>";
        let text = collapse_blank_lines(&blindrss_core::extract::html_to_text(html));
        assert!(text.contains("One"));
        assert!(text.contains("Two"));
        assert!(!text.contains("\n\n"));
        assert_eq!(collapse_blank_lines("a\r\n\r\n  \nb  \n"), "a\nb");
    }

    #[test]
    fn failure_content_matches_python_open_article() {
        // Audit 8 G13: the plain failure stand-in carries the
        // headline, the collapsed reason, the address and the
        // recovery advice, newline-terminated; the HTML one
        // is a real article with an h1 and an escaped link.
        let text = failure_text("https://example.com/x", "HTTP  404\n gone");
        assert!(text.starts_with("This page could not be read.\n\nHTTP 404 gone\n\n"));
        assert!(text.contains("Address: https://example.com/x"));
        assert!(text.ends_with("behind a check.\n"));
        let html = failure_html("https://example.com/?a=1&b=2", "no <tags>");
        assert!(html.starts_with("<article><h1>This page could not be read.</h1>"));
        assert!(html.contains("no &lt;tags&gt;"));
        assert!(html.contains("href=\"https://example.com/?a=1&amp;b=2\""));
    }

    #[test]
    fn rich_title_comes_from_the_h1() {
        assert_eq!(
            title_from_rich_html(
                "<article><h1 class=\"x\">Hello <b>World</b></h1><p>x</p></article>"
            ),
            "Hello World"
        );
        assert_eq!(title_from_rich_html("<p>none</p>"), "");
    }
}
