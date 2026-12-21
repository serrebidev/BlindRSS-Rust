//! The Linux tray icon as a StatusNotifierItem.
//!
//! wx's TaskBarIcon on Linux is a GtkStatusIcon: an XEmbed plug in the
//! notification area. Panels expose that plug to assistive technology
//! as a nameless icon with no action, so a screen-reader user can focus
//! it but cannot press Enter on it or open its context menu from the
//! keyboard; apps that work there (Telegram, Discord) register a
//! StatusNotifierItem, which the panel shows as a named button whose
//! click action sends Activate. This module registers the same
//! protocol through ksni and reports every request over a channel; the
//! UI timer drains it and does the window work on the UI thread. When
//! no StatusNotifier host is running, `spawn` returns None and the wx
//! icon stays the tray.

use std::sync::mpsc::{Receiver, Sender};

/// What the tray asked for, drained by the UI timer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCommand {
    Show,
    Refresh,
    PlayerToggle,
    PlayPause,
    Stop,
    Rewind,
    Forward,
    VolumeUp,
    VolumeDown,
    Exit,
}

/// Menu words, translated by the caller at startup.
pub struct Labels {
    pub unread_template: String,
    pub restore: String,
    pub player_toggle: String,
    pub refresh: String,
    pub play_pause: String,
    pub stop: String,
    pub rewind: String,
    pub forward: String,
    pub volume_up: String,
    pub volume_down: String,
    pub exit: String,
}

struct Inner {
    labels: Labels,
    unread: i64,
    tooltip: String,
    commands: Sender<TrayCommand>,
}

fn pixmap() -> Vec<ksni::Icon> {
    // The same plain orange square the wx tray draws, as ARGB.
    let mut data = Vec::with_capacity(32 * 32 * 4);
    for _ in 0..32 * 32 {
        data.extend_from_slice(&[255, 240, 130, 20]);
    }
    vec![ksni::Icon {
        width: 32,
        height: 32,
        data,
    }]
}

impl ksni::Tray for Inner {
    fn id(&self) -> String {
        "blindrss".into()
    }

    fn title(&self) -> String {
        "BlindRSS".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        pixmap()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            icon_name: String::new(),
            icon_pixmap: pixmap(),
            title: "BlindRSS".into(),
            description: self.tooltip.clone(),
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.commands.send(TrayCommand::Show);
    }

    fn secondary_activate(&mut self, _x: i32, _y: i32) {
        let _ = self.commands.send(TrayCommand::Show);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::StandardItem;
        fn item(
            label: String,
            command: TrayCommand,
        ) -> ksni::MenuItem<Inner> {
            StandardItem {
                // ksni labels are plain text; the & in the wx strings is a mnemonic marker.
                label: label.replace('&', ""),
                activate: Box::new(move |tray: &mut Inner| {
                    let _ = tray.commands.send(command);
                }),
                ..Default::default()
            }
            .into()
        }
        fn disabled(label: String) -> ksni::MenuItem<Inner> {
            StandardItem {
                label,
                enabled: false,
                ..Default::default()
            }
            .into()
        }
        vec![
            disabled(
                self.labels
                    .unread_template
                    .replace("{count}", &self.unread.to_string()),
            ),
            item(self.labels.restore.clone(), TrayCommand::Show),
            item(
                self.labels.player_toggle.clone(),
                TrayCommand::PlayerToggle,
            ),
            ksni::MenuItem::Separator,
            item(self.labels.refresh.clone(), TrayCommand::Refresh),
            ksni::MenuItem::Separator,
            item(self.labels.play_pause.clone(), TrayCommand::PlayPause),
            item(self.labels.stop.clone(), TrayCommand::Stop),
            item(self.labels.rewind.clone(), TrayCommand::Rewind),
            item(self.labels.forward.clone(), TrayCommand::Forward),
            item(self.labels.volume_up.clone(), TrayCommand::VolumeUp),
            item(self.labels.volume_down.clone(), TrayCommand::VolumeDown),
            ksni::MenuItem::Separator,
            item(self.labels.exit.clone(), TrayCommand::Exit),
        ]
    }
}

/// The live tray: dropping the handle alone does not remove the icon,
/// so `shutdown` is called on exit.
pub struct LinuxTray {
    handle: ksni::blocking::Handle<Inner>,
    pub commands: Receiver<TrayCommand>,
}

impl LinuxTray {
    #[allow(dead_code)]
    pub fn shutdown(&self) {
        let _ = self.handle.shutdown();
    }

    pub fn set_unread(&self, unread: i64) {
        self.handle.update(|tray| tray.unread = unread);
    }

    pub fn set_tooltip(&self, tooltip: String) {
        self.handle.update(|tray| tray.tooltip = tooltip);
    }
}

/// Registers the StatusNotifierItem; None when the desktop has no SNI
/// host, leaving the wx tray icon as the fallback.
pub fn spawn(labels: Labels, unread: i64, tooltip: String) -> Option<LinuxTray> {
    use ksni::blocking::TrayMethods as _;
    let (sender, receiver) = std::sync::mpsc::channel();
    let tray = Inner {
        labels,
        unread,
        tooltip,
        commands: sender,
    };
    let handle = tray.spawn().ok()?;
    Some(LinuxTray {
        handle,
        commands: receiver,
    })
}
