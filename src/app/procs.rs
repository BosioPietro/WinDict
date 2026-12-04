//! The window and hook procedures: they turn Windows messages into calls
//! on the app state, and keep to what can't wait for it.

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Registry::HKEY_CURRENT_USER;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Accessibility::HWINEVENTHOOK;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{NINF_KEY, NIN_SELECT};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::*;
use crate::{screenreader, win};

thread_local! {
    /// The card being dragged, if one is: it's drawn at its monitor's
    /// scale once it's let go.
    static DRAGGED: Cell<Option<HWND>> = const { Cell::new(None) };
}

/// Posts `msg` to the main window, for the app state to handle once the
/// procedure that saw it has returned.
fn post(msg: u32, wparam: WPARAM, lparam: LPARAM) {
    unsafe {
        let _ = PostMessageW(Some(MSG_HWND.get()), msg, wparam, lparam);
    }
}

/// Answers WM_SETCURSOR over `hwnd` with the cursor `shape_at` picks for
/// where the pointer is, in client pixels. Returns whether it picked one;
/// if not, the window's own cursor is for Windows to show.
fn set_cursor(hwnd: HWND, shape_at: impl FnOnce(&App, POINT) -> Option<PCWSTR>) -> bool {
    let mut pt = POINT::default();
    let located =
        unsafe { GetCursorPos(&mut pt).is_ok() && ScreenToClient(hwnd, &mut pt).as_bool() };
    let shape = located
        .then(|| with_app(|app| shape_at(app, pt)).flatten())
        .flatten();
    let Some(shape) = shape else {
        return false;
    };
    unsafe {
        if let Ok(cursor) = LoadCursorW(None, shape) {
            SetCursor(Some(cursor));
        }
    }
    true
}

/// Opens Snipping Tool for Print Screen released in one of our windows, as
/// Windows would have, if it's set to. Windows watches for the key from a
/// process without UI access, which doesn't hear keys meant for windows of
/// one with it (the signed install). Returns whether it did.
fn snip(wparam: WPARAM) -> bool {
    let snips = VIRTUAL_KEY(wparam.0 as u16) == VK_SNAPSHOT
        && selection::has_ui_access()
        && print_screen_snips();
    snips && win::shell_open(&HSTRING::from("ms-screenclip:"))
}

/// Whether Print Screen opens Snipping Tool, as it does unless turned off.
fn print_screen_snips() -> bool {
    let key = w!("Control Panel\\Keyboard");
    let name = w!("PrintScreenKeyForSnippingEnabled");
    win::reg_dword(HKEY_CURRENT_USER, key, name).unwrap_or(1) != 0
}

/// Where `vk` is kept in a set of keys like [`SWALLOWED`]: which word, and
/// the bit in it.
/// What's kept of a card's pointer state when the pointer leaves the card
/// `hwnd`: only another card's.
fn left<T>(state: Option<(HWND, T)>, hwnd: HWND) -> Option<(HWND, T)> {
    state.filter(|(card, _)| *card != hwnd)
}

fn key_bit(vk: u16) -> (usize, u64) {
    ((vk as usize / 64) % 4, 1u64 << (vk % 64))
}

/// Whether `vk` is in `keys`.
fn is_kept(keys: &[u64; 4], vk: u16) -> bool {
    let (slot, bit) = key_bit(vk);
    keys[slot] & bit != 0
}

/// Puts `vk` in `keys` as it goes `down`, and takes it out as it comes up.
fn keep(keys: &mut [u64; 4], vk: u16, down: bool) {
    let (slot, bit) = key_bit(vk);
    if down {
        keys[slot] |= bit;
    } else {
        keys[slot] &= !bit;
    }
}

/// The keyboard hook, in while a shortcut is recorded and until the keys it
/// kept from Windows are up. Which those are is known only while it's in: a
/// key let go of while it's out (the settings window gone with a key held,
/// or the secure desktop taking the release) would stay down for good,
/// keeping the hook in and its modifier held in every shortcut recorded
/// after. So the set starts empty with it, and is emptied as it goes.
pub(super) struct KeyboardHook<H = win::Hook> {
    _hook: H,
}

impl KeyboardHook {
    pub(super) fn install() -> Option<Self> {
        win::Hook::low_level(WH_KEYBOARD_LL, Some(keyboard_hook)).map(KeyboardHook::new)
    }
}

impl<H> KeyboardHook<H> {
    fn new(hook: H) -> Self {
        SWALLOWED.set([0; 4]);
        KeyboardHook { _hook: hook }
    }
}

impl<H> Drop for KeyboardHook<H> {
    fn drop(&mut self) {
        SWALLOWED.set([0; 4]);
    }
}

/// Ctrl held, in a mouse message's wparam.
const MK_CONTROL: u32 = 0x0008;

/// Enter or Space on the tray icon.
const NIN_KEYSELECT: u32 = NIN_SELECT | NINF_KEY;

pub(super) unsafe extern "system" fn main_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // What's posted here is for the app state: if a handler is using it,
    // it's handled once that one's done, rather than lost. Timers come again
    // by themselves.
    let posted = msg == WM_HOTKEY || (WM_APP..0xC000).contains(&msg);
    let taskbar = TASKBAR_CREATED.get();
    if (posted || (msg == taskbar && taskbar != 0)) && app_busy() {
        MISSED.with(|m| m.borrow_mut().push((msg, wparam, lparam)));
        return LRESULT(0);
    }
    match msg {
        WM_HOTKEY => {
            match wparam.0 as i32 {
                HOTKEY_LOOKUP => with_app(|app| app.on_hotkey(Shortcut::Lookup)),
                HOTKEY_TRANSLATE_SELECTION => with_app(|app| app.on_hotkey(Shortcut::Translate)),
                HOTKEY_ESCAPE => with_app(|app| app.escape()),
                HOTKEY_BACK | HOTKEY_BACK_ALT => with_app(|app| app.back()),
                HOTKEY_NEXT_LINK => with_app(|app| app.step_link(true)),
                HOTKEY_PREV_LINK => with_app(|app| app.step_link(false)),
                HOTKEY_OPEN_LINK => with_app(|app| app.open_focused_link()),
                HOTKEY_TRANSLATE => with_app(|app| app.toggle_translation()),
                HOTKEY_COPY => with_app(|app| app.copy()),
                HOTKEY_REPLACE => with_app(|app| app.replace_selection()),
                HOTKEY_ZOOM_IN | HOTKEY_ZOOM_IN_PAD => with_app(|app| app.zoom(Some(1))),
                HOTKEY_ZOOM_OUT | HOTKEY_ZOOM_OUT_PAD => with_app(|app| app.zoom(Some(-1))),
                HOTKEY_ZOOM_RESET | HOTKEY_ZOOM_RESET_PAD => with_app(|app| app.zoom(None)),
                id => match scroll_key_of(id) {
                    Some(key) => with_app(|app| app.scroll_key(key)),
                    None => menu_key_of(id).and_then(|key| with_app(|app| app.menu_key(key))),
                },
            };
            LRESULT(0)
        }
        WM_APP_EVENT => {
            with_app(|app| app.on_events());
            LRESULT(0)
        }
        WM_APP_DISMISS => {
            with_app(|app| app.dismiss());
            LRESULT(0)
        }
        // From a card's window: the window in `lparam`.
        WM_APP_WHEEL => {
            let card = HWND(lparam.0 as _);
            with_app(|app| app.with_card(card, |app| app.on_wheel(wparam.0 as i16 as i32)));
            LRESULT(0)
        }
        // Likewise, with Ctrl held.
        WM_APP_ZOOM => {
            let card = HWND(lparam.0 as _);
            with_app(|app| app.with_card(card, |app| app.zoom_by_wheel(wparam.0 as i16 as i32)));
            LRESULT(0)
        }
        // From a card's window: the window in `wparam`, the point in `lparam`.
        WM_APP_CLICK => {
            let (x, y) = win::lparam_point(lparam);
            with_app(|app| app.on_click(HWND(wparam.0 as _), x, y));
            LRESULT(0)
        }
        WM_APP_BACK => {
            let card = HWND(wparam.0 as _);
            with_app(|app| app.with_card(card, |app| app.back()));
            LRESULT(0)
        }
        WM_APP_PIN => {
            with_app(|app| app.pin_by_key(HWND(wparam.0 as _)));
            LRESULT(0)
        }
        WM_APP_CLOSE_CARD => {
            with_app(|app| app.close_card(HWND(wparam.0 as _)));
            LRESULT(0)
        }
        WM_APP_CLOSE_SETTINGS => {
            with_app(|app| app.close_settings());
            LRESULT(0)
        }
        // The area of the screen to read is picked (1), or given up on (0).
        WM_APP_SNIPPED => {
            with_app(|app| app.end_snip(wparam.0 == 1));
            LRESULT(0)
        }
        WM_APP_TASK => {
            let task = if wparam.0 == 1 {
                Shortcut::Translate
            } else {
                Shortcut::Lookup
            };
            with_app(|app| app.open_task(task));
            LRESULT(0)
        }
        WM_APP_CLOSE_INTRO => {
            with_app(|app| app.finish_onboarding());
            LRESULT(0)
        }
        // Another process asking WinDict to quit, as the update does before
        // the setup replaces it: handled as Quit in the menu, once the app
        // state is free.
        WM_CLOSE => {
            post(WM_APP_QUIT, WPARAM(0), LPARAM(0));
            LRESULT(0)
        }
        WM_APP_QUIT => {
            with_app(|app| app.on_command(Command::Quit));
            LRESULT(0)
        }
        WM_APP_RECORD_KEY => {
            let key = VIRTUAL_KEY(wparam.0 as u16);
            let modifiers = HOT_KEY_MODIFIERS((lparam.0 & 0xFFFF) as u32);
            let down = lparam.0 >> 16 & 1 == 1;
            with_app(|app| app.in_settings(|s| s.record_key(key, modifiers, down)));
            LRESULT(0)
        }
        WM_TIMER => {
            with_app(|app| app.on_timer(wparam.0));
            LRESULT(0)
        }
        // A display was added, removed or changed, which can take the GPU
        // drawn with along.
        WM_DISPLAYCHANGE => {
            with_app(|app| app.recover_device());
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        // Light or dark mode, the accent color, a contrast theme or the
        // animations changed. The main window hears it for every window, as
        // it's always there.
        WM_SETTINGCHANGE | WM_DWMCOLORIZATIONCOLORCHANGED | WM_SYSCOLORCHANGE => {
            if win::colors_changed(msg, wparam, lparam) {
                with_app(|app| app.on_colors_changed());
            }
            if msg == WM_SETTINGCHANGE && wparam.0 == SPI_SETCLIENTAREAANIMATION.0 as usize {
                with_app(|app| app.on_motion_changed());
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_APP_TRAY => {
            let event = (lparam.0 & 0xFFFF) as u32;
            // Where: the pointer, or the icon when it's the keyboard.
            let (x, y) = win::lparam_point(LPARAM(wparam.0 as isize));
            let at = POINT { x, y };
            match event {
                WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
                    with_app(|app| app.on_tray_press());
                }
                // Either button opens the menu, as do Enter, Space and the
                // menu key on the icon.
                NIN_SELECT | NIN_KEYSELECT | WM_CONTEXTMENU => {
                    with_app(|app| app.on_tray_release(at));
                }
                _ => {}
            }
            LRESULT(0)
        }
        _ => {
            if msg == taskbar && taskbar != 0 {
                with_app(|app| app.tray.add());
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

pub(super) unsafe extern "system" fn popup_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Runs `f` on the card shown in this window.
    let card = |f: &mut dyn FnMut(&mut App)| with_app(|app| app.with_card(hwnd, |app| f(app)));
    let default = || unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    match msg {
        // A screen reader asking what the card is; see `screenreader`.
        WM_GETOBJECT => screenreader::get_object(hwnd, wparam, lparam).unwrap_or_else(default),
        // Never steal focus from the app the user is reading in, unless the
        // card's pinned, which takes the keyboard like any window.
        WM_MOUSEACTIVATE if win::activates(hwnd) => LRESULT(MA_ACTIVATE as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        // A card is dragged by its heading.
        WM_NCHITTEST => win::caption_hit(hwnd, lparam, default(), |x, y| {
            with_app(|app| app.popup_of(hwnd).is_some_and(|p| p.caption_at(x, y))).unwrap_or(false)
        }),
        WM_ENTERSIZEMOVE => {
            DRAGGED.set(Some(hwnd));
            LRESULT(0)
        }
        WM_EXITSIZEMOVE => {
            DRAGGED.set(None);
            with_app(|app| app.card_moved(hwnd));
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            // Ask for WM_MOUSELEAVE, to drop the hover when the pointer goes.
            win::track_mouse_leave(hwnd);
            // Windows also sends one when the card changes under a pointer
            // that stays put: that mustn't pick the suggestion it lands on.
            let at = unsafe { GetMessagePos() };
            if POINTER_AT.replace(Some((hwnd, at))) == Some((hwnd, at)) {
                return LRESULT(0);
            }
            let (x, y) = win::lparam_point(lparam);
            card(&mut |app| app.hover_card(Some((x, y))));
            LRESULT(0)
        }
        // Another card's state stays: the pointer may have left this one
        // after going down in the next.
        WM_MOUSELEAVE => {
            POINTER_AT.set(left(POINTER_AT.get(), hwnd));
            PRESSED_IN.set(PRESSED_IN.get().filter(|&card| card != hwnd));
            card(&mut |app| app.hover_card(None));
            LRESULT(0)
        }
        // With Ctrl held, it zooms the card instead.
        WM_MOUSEWHEEL => {
            let delta = (wparam.0 >> 16) & 0xFFFF;
            let ctrl = wparam.0 as u32 & MK_CONTROL != 0;
            let msg = if ctrl { WM_APP_ZOOM } else { WM_APP_WHEEL };
            post(msg, WPARAM(delta), LPARAM(hwnd.0 as isize));
            LRESULT(0)
        }
        // The scrollbar: its thumb follows the pointer, even off the card,
        // until the button comes up; as does a selection of the text.
        WM_LBUTTONDOWN => {
            let (x, y) = win::lparam_point(lparam);
            let mut pressed = false;
            card(&mut |app| pressed = app.press_card(x, y));
            if pressed {
                unsafe { SetCapture(hwnd) };
            } else {
                PRESSED_IN.set(Some(hwnd));
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let mut released = None;
            card(&mut |app| released = app.release_card());
            if released.is_some() {
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            let pressed_here = PRESSED_IN.take() == Some(hwnd);
            if released.unwrap_or(pressed_here) {
                post(WM_APP_CLICK, WPARAM(hwnd.0 as usize), lparam);
            }
            LRESULT(0)
        }
        // Another window took the mouse: the thumb lets go.
        WM_CAPTURECHANGED => {
            card(&mut |app| {
                app.release_card();
            });
            LRESULT(0)
        }
        // The mouse's back button.
        WM_XBUTTONUP => {
            if (wparam.0 >> 16) as u16 == XBUTTON1 {
                post(WM_APP_BACK, WPARAM(hwnd.0 as usize), LPARAM(0));
            }
            LRESULT(1)
        }
        // A hand over the links, a text cursor over the search field and the
        // text.
        WM_SETCURSOR if (lparam.0 & 0xFFFF) as u32 == HTCLIENT => {
            let shown = set_cursor(hwnd, |app, pt| {
                let popup = app.popup_of(hwnd)?;
                if popup.link_at(pt.x, pt.y).is_some() {
                    Some(IDC_HAND)
                } else if popup.search_at(pt.x, pt.y) || popup.text_at(pt.x, pt.y) {
                    Some(IDC_IBEAM)
                } else {
                    None
                }
            });
            if shown {
                LRESULT(1)
            } else {
                default()
            }
        }
        WM_KEYUP if snip(wparam) => LRESULT(0),
        // Picking a suggestion, or moving the caret, in the search box; or
        // any of a pinned card's keys.
        WM_KEYDOWN => {
            card(&mut |app| app.on_key(VIRTUAL_KEY(wparam.0 as u16)));
            LRESULT(0)
        }
        // Alt+Left goes back in a pinned card; Alt+F4 and Alt+Space work as
        // they do everywhere.
        WM_SYSKEYDOWN if VIRTUAL_KEY(wparam.0 as u16) == VK_LEFT => {
            card(&mut |app| {
                if app.card.pinned {
                    app.back();
                }
            });
            LRESULT(0)
        }
        // Alt on its own: there's no menu bar to go to. Nor does a pinned
        // card grow to fill the screen when its heading is double-clicked,
        // or go down to the taskbar when its button is clicked.
        WM_SYSCOMMAND
            if matches!((wparam.0 & 0xFFF0) as u32, SC_MAXIMIZE | SC_MINIMIZE)
                || ((wparam.0 & 0xFFF0) as u32 == SC_KEYMENU && lparam.0 == 0) =>
        {
            LRESULT(0)
        }
        // Typing in the search box.
        WM_CHAR => {
            card(&mut |app| app.on_char(wparam.0 as u16));
            LRESULT(0)
        }
        // Esc, Alt+F4, Ctrl+W, or Close on the taskbar: a pinned card goes; any
        // other closes, but its window is kept for next time.
        WM_CLOSE => {
            post(WM_APP_CLOSE_CARD, WPARAM(hwnd.0 as usize), LPARAM(0));
            LRESULT(0)
        }
        // The card's own: other timers on the window, its tooltips', aren't.
        WM_TIMER
            if matches!(
                wparam.0,
                TIMER_SETTLE | TIMER_TRANSLATING | TIMER_SPOKEN | popup::TIMER_DRAG_SCROLL
            ) =>
        {
            with_app(|app| app.on_card_timer(hwnd, wparam.0));
            LRESULT(0)
        }
        // We size ourselves for the target monitor's DPI already: dragged,
        // once it's let go; otherwise, its monitor's scale changed, now.
        WM_DPICHANGED => {
            if DRAGGED.get() != Some(hwnd) {
                with_app(|app| app.card_moved(hwnd));
            }
            LRESULT(0)
        }
        _ => default(),
    }
}

pub(super) unsafe extern "system" fn menu_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Mouse messages carry client coordinates.
    let (x, y) = win::lparam_point(lparam);
    match msg {
        // A screen reader asking what the menu is; see `screenreader`.
        WM_GETOBJECT => screenreader::get_object(hwnd, wparam, lparam)
            .unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }),
        WM_MOUSEMOVE => {
            // Ask for WM_MOUSELEAVE, to drop the highlight when the pointer goes.
            win::track_mouse_leave(hwnd);
            with_app(|app| app.menu_hover(Some((x, y))));
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with_app(|app| app.menu_hover(None));
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_RBUTTONUP => {
            with_app(|app| app.menu_click(x, y));
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        // We size ourselves for the target monitor's DPI already.
        WM_DPICHANGED => LRESULT(0),
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

pub(super) unsafe extern "system" fn settings_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Mouse messages carry client coordinates (screen ones for WM_NCHITTEST).
    let (x, y) = win::lparam_point(lparam);
    let recording =
        || with_app(|app| app.settings.as_ref().is_some_and(|s| s.recording())).unwrap_or(false);
    let default = || unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    match msg {
        // A screen reader asking what the window is; see `screenreader`.
        WM_GETOBJECT => screenreader::get_object(hwnd, wparam, lparam).unwrap_or_else(default),
        // The header drags the window.
        WM_NCHITTEST => win::caption_hit(hwnd, lparam, default(), |x, y| {
            with_app(|app| app.settings.as_ref().is_some_and(|s| s.caption_at(x, y)))
                .unwrap_or(false)
        }),
        WM_MOUSEMOVE => {
            // Ask for WM_MOUSELEAVE, to put out the hover when the pointer goes.
            win::track_mouse_leave(hwnd);
            with_app(|app| app.in_settings(|s| s.hover(Some((x, y))).map(|_| None)));
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with_app(|app| app.in_settings(|s| s.hover(None).map(|_| None)));
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            unsafe { SetCapture(hwnd) };
            with_app(|app| app.in_settings(|s| s.press(x, y)));
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            // Before the capture goes, which would let go of the thumb.
            with_app(|app| app.in_settings(|s| s.release(x, y)));
            unsafe {
                let _ = ReleaseCapture();
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            with_app(|app| app.in_settings(|s| s.lose_capture().map(|_| None)));
            LRESULT(0)
        }
        // With Ctrl held, it zooms the window instead.
        WM_MOUSEWHEEL => {
            let delta = (wparam.0 >> 16) as u16 as i16 as i32;
            if wparam.0 as u32 & MK_CONTROL != 0 {
                with_app(|app| app.zoom_settings_by_wheel(delta));
            } else {
                // The pointer's in screen coordinates here.
                let at = win::client_point(hwnd, x, y);
                with_app(|app| app.in_settings(|s| s.wheel(delta, at).map(|_| None)));
            }
            LRESULT(0)
        }
        // The dots after "Waiting for Windows" take a step.
        WM_TIMER if wparam.0 == crate::settings::TIMER_DOTS => {
            with_app(|app| app.in_settings(|s| s.step_dots().map(|_| None)));
            LRESULT(0)
        }
        // The old view has faded away, even if the window was hidden since.
        WM_TIMER if wparam.0 == crate::settings::TIMER_GONE => {
            with_app(|app| {
                if let Some(s) = app.settings.as_mut() {
                    let _ = s.drop_fading();
                }
            });
            LRESULT(0)
        }
        // The card has shrunk: the window follows.
        WM_TIMER if wparam.0 == crate::settings::TIMER_SETTLE => {
            with_app(|app| app.in_settings(|s| s.settle().map(|_| None)));
            LRESULT(0)
        }
        // A hand over the link, and an I-beam over the text field.
        WM_SETCURSOR if (lparam.0 & 0xFFFF) as u32 == HTCLIENT => {
            let shown = set_cursor(hwnd, |app, pt| {
                let s = app.settings.as_ref()?;
                if s.link_at(pt.x, pt.y) {
                    Some(IDC_HAND)
                } else if s.field_at(pt.x, pt.y) {
                    Some(IDC_IBEAM)
                } else {
                    None
                }
            });
            if shown {
                LRESULT(1)
            } else {
                default()
            }
        }
        // While a shortcut is recorded every key is for it, Alt ones too;
        // otherwise Alt+F4 and Alt+Space work as they do everywhere.
        WM_KEYDOWN | WM_SYSKEYDOWN if msg == WM_KEYDOWN || recording() => {
            let key = VIRTUAL_KEY(wparam.0 as u16);
            with_app(|app| app.in_settings(|s| s.key(key)));
            LRESULT(0)
        }
        WM_KEYUP if !recording() && snip(wparam) => LRESULT(0),
        WM_KEYUP | WM_SYSKEYUP if recording() => {
            let key = VIRTUAL_KEY(wparam.0 as u16);
            with_app(|app| app.in_settings(|s| s.key_up(key).map(|_| None)));
            LRESULT(0)
        }
        WM_CHAR => {
            let unit = wparam.0 as u16;
            with_app(|app| app.in_settings(|s| s.char(unit)));
            LRESULT(0)
        }
        WM_SYSCHAR if recording() => LRESULT(0),
        // Alt on its own: there's no menu bar to go to.
        WM_SYSCOMMAND if (wparam.0 & 0xFFF0) as u32 == SC_KEYMENU && lparam.0 == 0 => LRESULT(0),
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                with_app(|app| app.in_settings(|s| s.deactivate()));
                // Like the other windows, it goes once something else is clicked.
                with_app(|app| app.settings_left());
            } else {
                with_app(|app| app.in_settings(|s| s.activated().map(|_| None)));
            }
            default()
        }
        // Alt+F4, or Close on the taskbar: the window fades out, and only
        // then goes.
        WM_CLOSE => {
            post(WM_APP_CLOSE_SETTINGS, WPARAM(0), LPARAM(0));
            LRESULT(0)
        }
        // Dragged to a monitor with another scale: redrawn for it.
        WM_DPICHANGED => {
            let suggested = unsafe { *(lparam.0 as *const RECT) };
            let dpi = (wparam.0 & 0xFFFF) as u32;
            with_app(|app| app.in_settings(|s| s.rescale(dpi, suggested).map(|_| None)));
            LRESULT(0)
        }
        _ => default(),
    }
}

pub(super) unsafe extern "system" fn intro_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Mouse messages carry client coordinates (screen ones for WM_NCHITTEST).
    let (x, y) = win::lparam_point(lparam);
    let default = || unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    match msg {
        // A screen reader asking what the window is; see `screenreader`.
        WM_GETOBJECT => screenreader::get_object(hwnd, wparam, lparam).unwrap_or_else(default),
        // The header drags the window.
        WM_NCHITTEST => win::caption_hit(hwnd, lparam, default(), |x, y| {
            with_app(|app| app.intro.as_ref().is_some_and(|i| i.caption_at(x, y))).unwrap_or(false)
        }),
        WM_MOUSEMOVE => {
            // Ask for WM_MOUSELEAVE, to put out the hover when the pointer goes.
            win::track_mouse_leave(hwnd);
            with_app(|app| app.in_intro(|i| i.hover(Some((x, y))).map(|_| None)));
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with_app(|app| app.in_intro(|i| i.hover(None).map(|_| None)));
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            unsafe { SetCapture(hwnd) };
            with_app(|app| app.in_intro(|i| i.press(x, y).map(|_| None)));
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            unsafe {
                let _ = ReleaseCapture();
            }
            with_app(|app| app.in_intro(|i| i.release(x, y)));
            LRESULT(0)
        }
        // A list of languages, or of dictionaries, scrolls.
        WM_MOUSEWHEEL => {
            let delta = (wparam.0 >> 16) as u16 as i16 as i32;
            // The pointer's in screen coordinates here.
            let at = win::client_point(hwnd, x, y);
            with_app(|app| app.in_intro(|i| i.wheel(delta, at).map(|_| None)));
            LRESULT(0)
        }
        // What slid or faded away is gone, or the dots take a step.
        WM_TIMER => {
            let id = wparam.0;
            with_app(|app| app.in_intro(|i| i.on_timer(id).map(|_| None)));
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let key = VIRTUAL_KEY(wparam.0 as u16);
            with_app(|app| app.in_intro(|i| i.key(key)));
            LRESULT(0)
        }
        WM_KEYUP if snip(wparam) => LRESULT(0),
        // Alt on its own: there's no menu bar to go to.
        WM_SYSCOMMAND if (wparam.0 & 0xFFF0) as u32 == SC_KEYMENU && lparam.0 == 0 => LRESULT(0),
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                with_app(|app| app.in_intro(|i| i.deactivate().map(|_| None)));
            }
            default()
        }
        // Alt+F4, or Close on the taskbar: the window fades out, and only
        // then goes.
        WM_CLOSE => {
            post(WM_APP_CLOSE_INTRO, WPARAM(0), LPARAM(0));
            LRESULT(0)
        }
        // Dragged to a monitor with another scale: redrawn for it.
        WM_DPICHANGED => {
            let suggested = unsafe { *(lparam.0 as *const RECT) };
            let dpi = (wparam.0 & 0xFFFF) as u32;
            with_app(|app| app.in_intro(|i| i.rescale(dpi, suggested).map(|_| None)));
            LRESULT(0)
        }
        _ => default(),
    }
}

pub(super) unsafe extern "system" fn mouse_hook(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 {
        let button_down = matches!(
            wparam.0 as u32,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
        );
        if button_down {
            let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
            let r = CARD_RECT.get();
            let inside = info.pt.x >= r.left
                && info.pt.x < r.right
                && info.pt.y >= r.top
                && info.pt.y < r.bottom;
            if !inside {
                post(WM_APP_DISMISS, WPARAM(0), LPARAM(0));
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// While a shortcut is recorded, every key goes to it before Windows can act
/// on it: Win+Alt+D would open the calendar, and Win alone Start, so the
/// settings window would never see them. Like the mouse hook, it doesn't
/// touch APP, and posts what it caught instead.
pub(super) unsafe extern "system" fn keyboard_hook(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let next = || unsafe { CallNextHookEx(None, code, wparam, lparam) };
    if code < 0 {
        return next();
    }
    let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
    let vk = info.vkCode as u16;
    let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
    let target = RECORDING_IN.get();
    let recording = !target.is_invalid() && unsafe { GetForegroundWindow() } == target;
    let mut swallowed = SWALLOWED.get();
    let kept = is_kept(&swallowed, vk);
    if !recording && !kept {
        return next();
    }
    keep(&mut swallowed, vk, down);
    SWALLOWED.set(swallowed);
    if recording {
        let modifiers = held_after(&swallowed, vk, down);
        let state = modifiers.0 as isize | (down as isize) << 16;
        post(WM_APP_RECORD_KEY, WPARAM(vk as usize), LPARAM(state));
    } else if swallowed == [0; 4] {
        // The last key kept is up, and recording is over: the hook can go.
        post(WM_APP_RECORD_KEY, WPARAM(vk as usize), LPARAM(0));
    }
    // A key that went down before recording started goes back up as usual.
    if down || kept {
        LRESULT(1)
    } else {
        next()
    }
}

/// The modifiers held once `vk` has gone `down` or up: those the hook kept
/// from Windows, and those it didn't, as Windows has them.
fn held_after(swallowed: &[u64; 4], vk: u16, down: bool) -> HOT_KEY_MODIFIERS {
    let held = |key: VIRTUAL_KEY| {
        if key.0 == vk {
            return down;
        }
        is_kept(swallowed, key.0) || unsafe { GetAsyncKeyState(key.0 as i32) } < 0
    };
    let mut modifiers = HOT_KEY_MODIFIERS(0);
    for (keys, modifier) in [
        ([VK_LCONTROL, VK_RCONTROL], MOD_CONTROL),
        ([VK_LMENU, VK_RMENU], MOD_ALT),
        ([VK_LSHIFT, VK_RSHIFT], MOD_SHIFT),
        ([VK_LWIN, VK_RWIN], MOD_WIN),
    ] {
        if keys.into_iter().any(held) {
            modifiers |= modifier;
        }
    }
    modifiers
}

pub(super) unsafe extern "system" fn focus_hook(
    _: HWINEVENTHOOK,
    _: u32,
    hwnd: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    // Ignore the foreground change from closing Start/Search just before showing.
    if win::now_ms().saturating_sub(SHOWN_AT.get()) < FOREGROUND_GRACE_MS {
        return;
    }
    // Nor the card itself taking the keyboard for the search box; but a
    // pinned card is another window, as another app's would be.
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    let pinned = win::activates(hwnd) && win::class_name(hwnd) == "WinDict.Popup";
    if pid == unsafe { GetCurrentProcessId() } && !pinned {
        return;
    }
    post(WM_APP_DISMISS, WPARAM(0), LPARAM(0));
}

#[cfg(test)]
mod tests {
    #[test]
    fn leaving_a_card_forgets_only_its_own_pointer() {
        let (a, b) = (HWND(1 as _), HWND(2 as _));
        assert_eq!(super::left(Some((a, 7u32)), a), None);
        // Card A's leave, after the pointer went down in card B, keeps B's.
        assert_eq!(super::left(Some((b, 7u32)), a), Some((b, 7)));
        assert_eq!(super::left(None::<(HWND, u32)>, a), None);
    }

    use super::*;

    #[test]
    fn key_bit_spreads_keys_over_the_words() {
        assert_eq!(key_bit(0), (0, 1));
        assert_eq!(key_bit(63), (0, 1 << 63));
        assert_eq!(key_bit(64), (1, 1));
        assert_eq!(key_bit(VK_LCONTROL.0), (2, 1 << (0xA2 - 128)));
        assert_eq!(key_bit(255), (3, 1 << 63));
        // Past 255, which no virtual key is, it wraps rather than panics.
        assert_eq!(key_bit(256), (0, 1));
    }

    #[test]
    fn keys_are_kept_while_down() {
        let mut keys = [0; 4];
        keep(&mut keys, VK_LWIN.0, true);
        keep(&mut keys, u16::from(b'D'), true);
        assert!(is_kept(&keys, VK_LWIN.0));
        assert!(is_kept(&keys, u16::from(b'D')));
        assert!(!is_kept(&keys, VK_RWIN.0));
        // A repeat changes nothing.
        keep(&mut keys, VK_LWIN.0, true);
        keep(&mut keys, u16::from(b'D'), false);
        assert!(is_kept(&keys, VK_LWIN.0));
        assert!(!is_kept(&keys, u16::from(b'D')));
        keep(&mut keys, VK_LWIN.0, false);
        assert_eq!(keys, [0; 4]);
        // A key that comes up without having been kept stays out.
        keep(&mut keys, VK_LSHIFT.0, false);
        assert_eq!(keys, [0; 4]);
    }

    #[test]
    fn held_after_counts_a_kept_modifier() {
        let mut keys = [0; 4];
        keep(&mut keys, VK_RCONTROL.0, true);
        // Kept from Windows, so it can only be known from the set.
        assert_ne!(
            held_after(&keys, u16::from(b'K'), true).0 & MOD_CONTROL.0,
            0
        );
    }

    #[test]
    fn the_hook_forgets_the_keys_it_kept() {
        // One left down by a hook that has since gone.
        let mut stale = [0; 4];
        keep(&mut stale, VK_LMENU.0, true);
        SWALLOWED.set(stale);
        let hook = KeyboardHook::new(());
        assert_eq!(SWALLOWED.get(), [0; 4]);
        // Released while it's out, the key's never seen coming up.
        SWALLOWED.set(stale);
        drop(hook);
        assert_eq!(SWALLOWED.get(), [0; 4]);
    }
}
