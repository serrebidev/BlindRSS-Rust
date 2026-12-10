//! Windows global show/hide hotkey: raw Win32 RegisterHotKey on
//! the main frame (Python's approach — wx re-maps key codes and
//! drops MOD_NOREPEAT), received through a wndproc subclass that
//! forwards WM_HOTKEY to the app's message drain as
//! RefreshMsg::ToggleWindow. The same subclass owns
//! context-sensitive F1 inside native menus (Python
//! gui/help_context.py): a menu runs Windows' own modal loop,
//! no key event reaches wx at all, and wxDragon exposes no
//! wxEVT_HELP, so WM_INITMENUPOPUP / WM_MENUSELECT track the
//! session and WM_HELP queues RefreshMsg::MenuHelp for the
//! drain. No-op off Windows.

#[cfg(target_os = "windows")]
mod imp {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex, OnceLock};

    pub const HOTKEY_ID: i32 = 0xB001;
    const WM_ACTIVATE: u32 = 0x0006;
    const WM_SYSCOMMAND: u32 = 0x0112;
    const SC_MINIMIZE: usize = 0xf020;
    const WM_HOTKEY: u32 = 0x0312;
    const WM_CANCELMODE: u32 = 0x001f;
    const WM_HELP: u32 = 0x0053;
    const WM_INITMENUPOPUP: u32 = 0x0117;
    const WM_MENUSELECT: u32 = 0x011f;
    const WM_EXITMENULOOP: u32 = 0x0212;
    const MF_BYCOMMAND: u32 = 0x0000;
    const MF_BYPOSITION: u32 = 0x0400;
    const MF_POPUP: usize = 0x0010;
    const MF_SEPARATOR: usize = 0x0800;
    const MF_SYSMENU: usize = 0x2000;
    const HELPINFO_MENUITEM: i32 = 0x0002;
    const GWLP_WNDPROC: i32 = -4;
    const MOD_NOREPEAT: u32 = 0x4000;

    unsafe extern "system" {
        fn LoadLibraryW(name: *const u16) -> usize;
        fn GetProcAddress(module: usize, name: *const u8) -> usize;
    }

    type RegisterHotKeyFn = unsafe extern "system" fn(isize, i32, u32, u32) -> i32;
    type UnregisterHotKeyFn = unsafe extern "system" fn(isize, i32) -> i32;
    type SetWindowLongPtrWFn = unsafe extern "system" fn(isize, i32, isize) -> isize;
    type CallWindowProcWFn = unsafe extern "system" fn(isize, isize, u32, usize, isize) -> isize;
    type DefWindowProcWFn = unsafe extern "system" fn(isize, u32, usize, isize) -> isize;
    type GetForegroundWindowFn = unsafe extern "system" fn() -> isize;
    type SetForegroundWindowFn = unsafe extern "system" fn(isize) -> i32;
    type GetFocusFn = unsafe extern "system" fn() -> isize;
    type SetFocusFn = unsafe extern "system" fn(isize) -> isize;
    type IsChildFn = unsafe extern "system" fn(isize, isize) -> i32;
    type WindowBoolFn = unsafe extern "system" fn(isize) -> i32;
    type PostMessageWFn = unsafe extern "system" fn(isize, u32, usize, isize) -> i32;
    type GetMenuFn = unsafe extern "system" fn(isize) -> isize;
    type GetSubMenuFn = unsafe extern "system" fn(isize, i32) -> isize;
    type GetMenuStringWFn = unsafe extern "system" fn(isize, u32, *mut u16, i32, u32) -> i32;
    type GetWindowLongPtrWFn = unsafe extern "system" fn(isize, i32) -> isize;
    type GetGuiThreadInfoFn = unsafe extern "system" fn(u32, *mut GuiThreadInfo) -> i32;

    /// GUI_INMENUMODE in `GuiThreadInfo.flags`: the thread is
    /// running a menu's own modal loop (Python
    /// `help_context._in_native_menu_mode`).
    const GUI_INMENUMODE: u32 = 0x0004;

    /// Win32 GUI_THREADINFO. Handles are HWNDs; the caret rect
    /// is a RECT of four LONGs.
    #[repr(C)]
    #[allow(dead_code)] // only flags is read; the rest is layout
    struct GuiThreadInfo {
        cb_size: u32,
        flags: u32,
        hwnd_active: isize,
        hwnd_focus: isize,
        hwnd_capture: isize,
        hwnd_menu_owner: isize,
        hwnd_move_size: isize,
        hwnd_caret: isize,
        rect_caret: [i32; 4],
    }

    fn gui_flags_in_menu_mode(flags: u32) -> bool {
        flags & GUI_INMENUMODE != 0
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn user32<T>(name: &str) -> Option<T> {
        static USER32: OnceLock<usize> = OnceLock::new();
        let module = *USER32.get_or_init(|| unsafe { LoadLibraryW(wide("user32.dll").as_ptr()) });
        if module == 0 {
            return None;
        }
        let mut buf = name.as_bytes().to_vec();
        buf.push(0);
        let addr = unsafe { GetProcAddress(module, buf.as_ptr()) };
        if addr == 0 {
            None
        } else {
            unsafe { Some(std::mem::transmute_copy(&addr)) }
        }
    }

    // One subclass per window: the frame (menu bar, hotkey,
    // activation) plus each context-menu owner, because
    // Windows sends the menu messages to the menu's owner.
    static OLD_PROCS: Mutex<Vec<(isize, usize)>> = Mutex::new(Vec::new());
    static FRAME: AtomicUsize = AtomicUsize::new(0);
    static MENU: Mutex<blindrss_core::help_topics::MenuHelpContext> =
        Mutex::new(blindrss_core::help_topics::MenuHelpContext::new());
    static LAST_FOCUS: AtomicUsize = AtomicUsize::new(0);
    // Frame hwnd awaiting the deferred re-assertion of LAST_FOCUS.
    // wx can settle its default activation focus after this
    // subclass returns (async activation queues), clobbering the
    // immediate restore; the app drain re-asserts once, after
    // activation has settled.
    static PENDING_FRAME: AtomicUsize = AtomicUsize::new(0);
    static SENDER: OnceLock<Mutex<Option<std::sync::mpsc::Sender<crate::RefreshMsg>>>> =
        OnceLock::new();
    static APPLIED: Mutex<Option<(u32, u32)>> = Mutex::new(None);

    // WA_ACTIVE (low word 1) is "activated by anything other than a
    // mouse click" -- keyboard (Alt+Tab), programmatic raise. The
    // high word carries minimized state, not input source, so it
    // must not gate this: a window restored from minimized arrives
    // with the high word set and still needs its focus back. The
    // restore guard checks IsIconic itself.
    fn active_not_mouse(wparam: usize) -> bool {
        wparam & 0xffff == 1
    }

    fn remember_focus(hwnd: isize) {
        if let (Some(get), Some(child)) = (
            user32::<GetFocusFn>("GetFocus"),
            user32::<IsChildFn>("IsChild"),
        ) {
            let focused = unsafe { get() };
            if focused != 0 && unsafe { child(hwnd, focused) } != 0 {
                LAST_FOCUS.store(focused as usize, Ordering::SeqCst);
            }
        }
    }

    fn restore_activation_focus(hwnd: isize, focused: isize) {
        if focused == 0 || !foreground_is(hwnd) {
            return;
        }
        if let (Some(get), Some(set), Some(child), Some(visible), Some(enabled), Some(iconic)) = (
            user32::<GetFocusFn>("GetFocus"),
            user32::<SetFocusFn>("SetFocus"),
            user32::<IsChildFn>("IsChild"),
            user32::<WindowBoolFn>("IsWindowVisible"),
            user32::<WindowBoolFn>("IsWindowEnabled"),
            user32::<WindowBoolFn>("IsIconic"),
        ) {
            // Validate again after wx activation: a modal, layout change or
            // destroyed/hidden reader must not receive stale keyboard focus.
            unsafe {
                if enabled(hwnd) != 0
                    && iconic(hwnd) == 0
                    && child(hwnd, focused) != 0
                    && visible(focused) != 0
                    && enabled(focused) != 0
                    && get() != focused
                {
                    set(focused);
                }
            }
        }
    }

    /// HELPINFO as WM_HELP carries it. For a menu item,
    /// `item_handle` is the HMENU and `ctrl_id` the item id
    /// (0 or -1 for a submenu title, which has no command).
    #[repr(C)]
    #[allow(dead_code)] // context id / mouse pos are layout, not read
    struct HelpInfo {
        cb_size: u32,
        context_type: i32,
        ctrl_id: i32,
        item_handle: isize,
        context_id: usize,
        mouse_x: i32,
        mouse_y: i32,
    }

    fn menu_string(menu: isize, item: u32, flags: u32) -> Option<String> {
        if menu == 0 {
            return None;
        }
        let get = user32::<GetMenuStringWFn>("GetMenuStringW")?;
        let mut buf = [0u16; 512];
        let len = unsafe { get(menu, item, buf.as_mut_ptr(), buf.len() as i32, flags) };
        (len > 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }

    fn frame_menu_bar() -> isize {
        let frame = FRAME.load(Ordering::SeqCst) as isize;
        if frame == 0 {
            return 0;
        }
        user32::<GetMenuFn>("GetMenu")
            .map(|get| unsafe { get(frame) })
            .unwrap_or(0)
    }

    /// The guide section of a menu-bar menu, by comparing its
    /// HMENU against the bar's submenus in order — the titles
    /// themselves are translated, the order is not.
    fn menu_bar_topic(menu: isize) -> Option<&'static str> {
        let bar = frame_menu_bar();
        if bar == 0 || menu == 0 {
            return None;
        }
        let sub = user32::<GetSubMenuFn>("GetSubMenu")?;
        crate::MENU_BAR_TOPICS
            .iter()
            .enumerate()
            .find(|(i, _)| unsafe { sub(bar, *i as i32) } == menu)
            .map(|(_, topic)| *topic)
    }

    fn send_to_drain(msg: crate::RefreshMsg) {
        if let Some(sender) = SENDER.get()
            && let Ok(guard) = sender.lock()
            && let Some(tx) = &*guard
        {
            let _ = tx.send(msg);
        }
    }

    /// Track one menu message. Returns true when the message
    /// was fully handled here (WM_HELP for a menu item) and
    /// must not reach wx, whose default help handling knows
    /// nothing about the guide.
    fn menu_message(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> bool {
        let Ok(mut context) = MENU.lock() else {
            return false;
        };
        match msg {
            WM_INITMENUPOPUP => {
                // High word of lparam: the window (system) menu,
                // which is Windows' own and documents nothing.
                if lparam as usize >> 16 != 0 {
                    return false;
                }
                let menu = wparam as isize;
                // A menu-bar menu names itself; the first
                // unidentified popup of a session is a context
                // menu; a nested submenu keeps its parent's
                // fallback. Read-only: mutating a menu inside
                // WM_INITMENUPOPUP wedges the session.
                let topic = menu_bar_topic(menu)
                    .or_else(|| (!context.is_open()).then_some("context-menus"));
                context.menu_opened(topic);
                false
            }
            WM_MENUSELECT => {
                let flags = wparam >> 16;
                let item = (wparam & 0xffff) as u32;
                if flags == 0xffff && lparam == 0 {
                    context.menu_closed(); // the menu closed
                    return false;
                }
                if flags & MF_SYSMENU != 0 {
                    return false;
                }
                if lparam != 0 && lparam == frame_menu_bar() {
                    // Alt, then arrowing along the bar itself:
                    // the highlighted "item" is a whole menu.
                    if let Some(topic) = crate::MENU_BAR_TOPICS.get(item as usize) {
                        context.menu_opened(Some(topic));
                        context.item_highlighted(None, None);
                    }
                    return false;
                }
                // Highlight is the first sign of a menu whose
                // WM_INITMENUPOPUP was not delivered (popup
                // menus reached through other paths): seed the
                // context-menu fallback so an F1 with nothing
                // resolvable still answers for the menu.
                if !context.is_open() {
                    context.menu_opened(Some("context-menus"));
                }
                if flags & MF_SEPARATOR != 0 {
                    context.item_highlighted(None, None);
                } else if flags & MF_POPUP != 0 {
                    // A submenu title: the low word is its
                    // POSITION, not a command id, so only the
                    // shown label can name it.
                    context.item_highlighted(None, menu_string(lparam, item, MF_BYPOSITION));
                } else {
                    context.item_highlighted(
                        (item > 0).then_some(item as i32),
                        menu_string(lparam, item, MF_BYCOMMAND),
                    );
                }
                false
            }
            WM_EXITMENULOOP => {
                context.menu_closed();
                false
            }
            WM_HELP => {
                if lparam == 0 {
                    return false;
                }
                // SAFETY: WM_HELP's lparam points at a HELPINFO
                // Windows owns for the duration of the message.
                let info = unsafe { &*(lparam as *const HelpInfo) };
                if info.cb_size < std::mem::size_of::<HelpInfo>() as u32
                    || info.context_type != HELPINFO_MENUITEM
                {
                    // Window/control help: the char hook already
                    // owns F1 there, so leave it to wx.
                    return false;
                }
                let named_id = (info.ctrl_id > 0).then_some(info.ctrl_id);
                let named_label =
                    named_id.and_then(|id| menu_string(info.item_handle, id as u32, MF_BYCOMMAND));
                let snapshot = context.clone();
                drop(context);
                // Close the native menu first (Python's
                // WM_CANCELMODE): it owns the input queue until
                // it goes, and the help dialog would open
                // behind it, announced and unfocusable. The
                // dialog itself is created by the drain, never
                // inside the menu's modal loop.
                if let Some(post) = user32::<PostMessageWFn>("PostMessageW") {
                    unsafe {
                        post(hwnd, WM_CANCELMODE, 0, 0);
                    }
                }
                send_to_drain(crate::RefreshMsg::MenuHelp {
                    context: snapshot,
                    named_id,
                    named_label,
                });
                true
            }
            _ => false,
        }
    }

    unsafe extern "system" fn subclass_proc(
        hwnd: isize,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        // Save the exact native descendant before wx deactivation can lose it.
        // Restore only non-mouse activation; mouse clicks choose their own target.
        if (msg == WM_ACTIVATE && wparam & 0xffff == 0)
            || (msg == WM_SYSCOMMAND && wparam & 0xfff0 == SC_MINIMIZE)
        {
            remember_focus(hwnd);
        }
        let restore_to = if msg == WM_ACTIVATE && active_not_mouse(wparam) {
            PENDING_FRAME.store(hwnd as usize, Ordering::SeqCst);
            LAST_FOCUS.load(Ordering::SeqCst) as isize
        } else {
            0
        };
        if msg == WM_HOTKEY && wparam as i32 == HOTKEY_ID {
            send_to_drain(crate::RefreshMsg::ToggleWindow);
        }
        if matches!(
            msg,
            WM_INITMENUPOPUP | WM_MENUSELECT | WM_EXITMENULOOP | WM_HELP
        ) && menu_message(hwnd, msg, wparam, lparam)
        {
            return 1; // WM_HELP handled
        }
        // Copied out before the call: the original procedure
        // re-enters this subclass for nested messages, and
        // holding the lock across it would deadlock.
        let old = OLD_PROCS
            .lock()
            .ok()
            .and_then(|procs| procs.iter().find(|(h, _)| *h == hwnd).map(|(_, p)| *p))
            .unwrap_or(0);
        if old != 0
            && let Some(call) = user32::<CallWindowProcWFn>("CallWindowProcW")
        {
            let result = unsafe { call(old as isize, hwnd, msg, wparam, lparam) };
            if restore_to != 0 {
                restore_activation_focus(hwnd, restore_to);
            }
            return result;
        }
        // The original procedure was never captured (SetWindowLongPtrW
        // reported failure after installing us, or the export is
        // missing). Returning 0 here dropped every window message —
        // painting, sizing, keyboard, timers — leaving the main window
        // dead. Fall through to the default procedure instead.
        match user32::<DefWindowProcWFn>("DefWindowProcW") {
            Some(def) => unsafe { def(hwnd, msg, wparam, lparam) },
            None => 0,
        }
    }

    /// True when this window's current procedure is still our
    /// subclass. A recreated window can reuse a destroyed
    /// window's handle; trusting the stale registry entry then
    /// would leave the new window unsubclassed forever. When
    /// the export is unavailable, keep the registry answer.
    fn current_proc_is_subclass(hwnd: isize) -> bool {
        match user32::<GetWindowLongPtrWFn>("GetWindowLongPtrW") {
            Some(get_long) => {
                let current = unsafe { get_long(hwnd, GWLP_WNDPROC) };
                current == subclass_proc as *const () as isize
            }
            None => true,
        }
    }

    fn subclass(hwnd: isize) {
        if hwnd == 0 {
            return;
        }
        let listed = OLD_PROCS
            .lock()
            .is_ok_and(|procs| procs.iter().any(|(h, _)| *h == hwnd));
        if listed && current_proc_is_subclass(hwnd) {
            return;
        }
        if listed && let Ok(mut procs) = OLD_PROCS.lock() {
            procs.retain(|(h, _)| *h != hwnd);
        }
        if let Some(set_long) = user32::<SetWindowLongPtrWFn>("SetWindowLongPtrW") {
            let old = unsafe { set_long(hwnd, GWLP_WNDPROC, subclass_proc as *const () as isize) };
            if old != 0
                && let Ok(mut procs) = OLD_PROCS.lock()
            {
                procs.retain(|(h, _)| *h != hwnd);
                procs.push((hwnd, old as usize));
            }
        }
    }

    /// Install the wndproc subclass on the frame once; later
    /// calls just retarget the sender.
    pub fn install(hwnd: isize, tx: std::sync::mpsc::Sender<crate::RefreshMsg>) {
        let slot = SENDER.get_or_init(|| Mutex::new(None));
        if let Ok(mut guard) = slot.lock() {
            *guard = Some(tx);
        }
        FRAME.store(hwnd as usize, Ordering::SeqCst);
        subclass(hwnd);
    }

    /// Subclass a context-menu owner (feed tree, article list,
    /// reader) so its menu messages reach the same tracking.
    pub fn install_menu_owner(hwnd: isize) {
        subclass(hwnd);
    }

    pub enum ApplyError {
        /// The combination is not usable as a global hotkey.
        Invalid,
        /// Another program owns the combination.
        Taken,
    }

    /// (Re)register from an accelerator string. Empty string turns
    /// the hotkey off. On error the previously registered hotkey
    /// (if any) stays registered.
    pub fn apply(hwnd: isize, accel: &str) -> Result<Option<(u32, u32)>, ApplyError> {
        let Some(register) = user32::<RegisterHotKeyFn>("RegisterHotKey") else {
            return Err(ApplyError::Invalid);
        };
        let Some(unregister) = user32::<UnregisterHotKeyFn>("UnregisterHotKey") else {
            return Err(ApplyError::Invalid);
        };
        let trimmed = accel.trim();
        if trimmed.is_empty() {
            unsafe {
                unregister(hwnd, HOTKEY_ID);
            }
            if let Ok(mut guard) = APPLIED.lock() {
                *guard = None;
            }
            return Ok(None);
        }
        let Some(spec) = blindrss_core::shortcuts::global_hotkey_spec(trimmed) else {
            return Err(ApplyError::Invalid);
        };
        // Register the new one first; only drop the old on success
        // is impossible (same id), so unregister then register and
        // roll back on failure.
        let previous = APPLIED.lock().ok().and_then(|g| *g);
        unsafe {
            unregister(hwnd, HOTKEY_ID);
        }
        if unsafe { register(hwnd, HOTKEY_ID, spec.0 | MOD_NOREPEAT, spec.1) } != 0 {
            if let Ok(mut guard) = APPLIED.lock() {
                *guard = Some(spec);
            }
            return Ok(Some(spec));
        }
        if let Some(prev) = previous {
            unsafe {
                register(hwnd, HOTKEY_ID, prev.0 | MOD_NOREPEAT, prev.1);
            }
        }
        Err(ApplyError::Taken)
    }

    /// Deferred half of the activation restore (see PENDING_FRAME):
    /// the app drain calls this within one tick of a keyboard-
    /// activation. Returns true when a frame was awaiting the
    /// re-assertion. The restore's own guards (foreground,
    /// visible, enabled, not minimized) keep this from stealing
    /// focus after a fast Alt+Tab away or a mouse click.
    pub fn consume_activation_restore() -> bool {
        let frame = PENDING_FRAME.swap(0, Ordering::SeqCst) as isize;
        if frame == 0 {
            return false;
        }
        restore_activation_focus(frame, LAST_FOCUS.load(Ordering::SeqCst) as isize);
        true
    }

    /// True while Windows runs its own modal menu loop on
    /// this thread (Python `help_context._in_native_menu_mode`,
    /// GUI_INMENUMODE via GetGUIThreadInfo). The wx menu
    /// tracking in the char hook consults this so a missed
    /// menu-close event can never let a stale menu topic
    /// hijack the next ordinary F1: outside menu mode the
    /// tracked context is cleared instead of consulted.
    pub fn in_native_menu_mode() -> bool {
        let Some(get) = user32::<GetGuiThreadInfoFn>("GetGUIThreadInfo") else {
            return false;
        };
        let mut info = GuiThreadInfo {
            cb_size: std::mem::size_of::<GuiThreadInfo>() as u32,
            flags: 0,
            hwnd_active: 0,
            hwnd_focus: 0,
            hwnd_capture: 0,
            hwnd_menu_owner: 0,
            hwnd_move_size: 0,
            hwnd_caret: 0,
            rect_caret: [0; 4],
        };
        unsafe { get(0, &mut info) != 0 && gui_flags_in_menu_mode(info.flags) }
    }

    pub fn foreground_is(hwnd: isize) -> bool {
        user32::<GetForegroundWindowFn>("GetForegroundWindow")
            .map(|f| unsafe { f() } == hwnd)
            .unwrap_or(false)
    }

    pub fn set_foreground(hwnd: isize) {
        if let Some(f) = user32::<SetForegroundWindowFn>("SetForegroundWindow") {
            unsafe {
                f(hwnd);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{
            GUI_INMENUMODE, GuiThreadInfo, HelpInfo, active_not_mouse, gui_flags_in_menu_mode,
        };

        #[test]
        fn helpinfo_matches_the_win32_layout() {
            // cbSize, iContextType, iCtrlId, then the handle
            // pointer-aligned: a wrong offset reads the mouse
            // position as the menu handle.
            assert_eq!(std::mem::offset_of!(HelpInfo, ctrl_id), 8);
            let word = std::mem::size_of::<isize>();
            assert_eq!(
                std::mem::offset_of!(HelpInfo, item_handle),
                12.max(word * 2)
            );
            assert_eq!(
                std::mem::size_of::<HelpInfo>(),
                12.max(word * 2) + word * 2 + 8
            );
        }

        #[test]
        fn activation_preserves_mouse_targets_and_skips_minimized_windows() {
            // WA_ACTIVE (1) regardless of the minimized-state high
            // word restores; WA_CLICKACTIVE (2) and WA_INACTIVE (0)
            // never poke focus.
            assert!(active_not_mouse(1));
            assert!(active_not_mouse(1 | (1 << 16)));
            for message in [0, 2, 2 | (1 << 16), 0xffff & !(1 | (1 << 16))] {
                assert!(!active_not_mouse(message));
            }
        }

        #[test]
        fn gui_thread_info_layout_and_menu_mode_flag() {
            // GUI_THREADINFO: cbSize + flags, six HWNDs, RECT.
            // A wrong cbSize makes GetGUIThreadInfo fail and
            // the menu-mode check would silently read "closed".
            let word = std::mem::size_of::<isize>();
            assert_eq!(std::mem::offset_of!(GuiThreadInfo, flags), 4);
            assert_eq!(
                std::mem::offset_of!(GuiThreadInfo, hwnd_active),
                8.max(word)
            );
            assert_eq!(
                std::mem::size_of::<GuiThreadInfo>(),
                8.max(word) + word * 6 + 16
            );
            assert_eq!(GUI_INMENUMODE, 0x0004);
            assert!(gui_flags_in_menu_mode(GUI_INMENUMODE));
            assert!(gui_flags_in_menu_mode(GUI_INMENUMODE | 0xffff_0000));
            assert!(!gui_flags_in_menu_mode(0));
            assert!(!gui_flags_in_menu_mode(0x0001 | 0x0002 | 0x0008));
        }
    }
}

#[cfg(target_os = "windows")]
pub use imp::{
    ApplyError, apply, consume_activation_restore, foreground_is, in_native_menu_mode, install,
    install_menu_owner, set_foreground,
};

#[cfg(not(target_os = "windows"))]
#[allow(dead_code)]
pub enum ApplyError {
    Invalid,
    Taken,
}

#[cfg(not(target_os = "windows"))]
#[allow(dead_code)]
pub fn install(_hwnd: isize, _tx: std::sync::mpsc::Sender<crate::RefreshMsg>) {}

#[cfg(not(target_os = "windows"))]
#[allow(dead_code)]
pub fn install_menu_owner(_hwnd: isize) {}

#[cfg(not(target_os = "windows"))]
#[allow(dead_code)]
pub fn apply(_hwnd: isize, _accel: &str) -> Result<Option<(u32, u32)>, ApplyError> {
    Ok(None)
}

#[cfg(not(target_os = "windows"))]
#[allow(dead_code)]
pub fn consume_activation_restore() -> bool {
    false
}

#[cfg(not(target_os = "windows"))]
#[allow(dead_code)]
pub fn foreground_is(_hwnd: isize) -> bool {
    false
}

#[cfg(not(target_os = "windows"))]
#[allow(dead_code)]
pub fn set_foreground(_hwnd: isize) {}

#[cfg(not(target_os = "windows"))]
#[allow(dead_code)]
pub fn in_native_menu_mode() -> bool {
    false
}
