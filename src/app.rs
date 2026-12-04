//! Ties everything together on the UI thread: hotkey → selection → lookup → card.
//!
//! This file holds the state, the hotkey, the timers and the dismissal of the
//! card; the rest of `impl App` is split by flow into the submodules:
//! `search`, `scanning`, `lookup`, `glossing`, `translating`, `links`, `pinning`,
//! `zooming`,
//! `tray_menu`, `prefs`, `updating` and `onboarding`.
//! `procs` has the window procedures, `edit` and `picking` the pure text and
//! list logic.

pub(crate) mod edit;
mod glossing;
mod links;
mod lookup;
mod onboarding;
pub(crate) mod picking;
mod pinning;
mod prefs;
mod procs;
mod recent;
mod scanning;
mod search;
mod state;
mod translating;
mod tray_menu;
mod updating;
mod zooming;

use std::cell::{Cell, RefCell};
use std::os::windows::io::AsRawHandle;
use std::rc::Rc;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread::JoinHandle;

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThreadId, SetProcessWorkingSetSize, WaitForSingleObject,
};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Composition::Compositor;

use crate::autostart;
use crate::config::{self, Config, SelectionMode, Shortcut, SHORTCUTS};
use crate::dictionary::{self, Definition, Detail, Lookup, NormalizeError};
use crate::dicts;
use crate::hotkey;
use crate::i18n::{self, fill, tr};
use crate::installed;
use crate::jumplist;
use crate::lang::LangCode;
use crate::menu::{Command, Menu};
use crate::offline;
use crate::online;
use crate::popup::{self, CardButton, Popup, Transition};
use crate::render::{
    self, ArticleCard, Body, Picture, Renderer, Side, Target, TranslationCard, PICKER_ROWS,
};
use crate::searchbox::MAX_SUGGESTIONS;
use crate::selection::{self, Capturer};
use crate::settings::{Change, Settings, Values};
use crate::speech::{Speaker, Voices};
use crate::theme::Theme;
use crate::translate::{self, Translation};
use crate::tray::{self, Tray};
use crate::ui;
use crate::update::{self, Release, Replacing};
use crate::wikipedia::{self, Article};
use crate::win::{self, Window};
use edit::{Input, LineEdit, Motion};
use picking::Picking;
use procs::{
    focus_hook, intro_proc, main_proc, menu_proc, mouse_hook, popup_proc, settings_proc,
    KeyboardHook,
};
use recent::Recent;
use state::{
    Captured, Card, CardEvent, Corrected, Event, Events, Found, Glossed, Held, Installing,
    LanguagePair, Languages, Looked, Passage, Place, Query, Reading, Search, Selected, Titles,
    Translatable, Translated, Translating, TranslationKey, VoicesListing, Wiki,
};

/// The main window's class, which the update finds WinDict by.
pub(crate) const MAIN_CLASS: PCWSTR = w!("WinDict.Main");
const POPUP_CLASS: PCWSTR = w!("WinDict.Popup");
const MENU_CLASS: PCWSTR = w!("WinDict.Menu");
const SETTINGS_CLASS: PCWSTR = w!("WinDict.Settings");
const INTRO_CLASS: PCWSTR = w!("WinDict.Intro");
/// The card and the menu: drawn by the compositor, above everything, and
/// never activated by a click.
const FLYOUT_EX_STYLE: WINDOW_EX_STYLE = WINDOW_EX_STYLE(
    WS_EX_NOREDIRECTIONBITMAP.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0 | WS_EX_NOACTIVATE.0,
);

const WM_APP_TRAY: u32 = WM_APP + 1;
/// Something arrived in the app's [`Events`] channel.
const WM_APP_EVENT: u32 = WM_APP + 2;
const WM_APP_DISMISS: u32 = WM_APP + 4;
const WM_APP_WHEEL: u32 = WM_APP + 5;
/// Read the selection: the request in `wparam`, and how in `lparam`, as
/// `CAPTURE_*` flags.
const WM_APP_CAPTURE: u32 = WM_APP + 6;
const CAPTURE_UI_AUTOMATION: isize = 1;
const CAPTURE_SKIP_CLIPBOARD: isize = 2;
const WM_APP_CLICK: u32 = WM_APP + 7;
const WM_APP_BACK: u32 = WM_APP + 8;
const WM_APP_CLOSE_SETTINGS: u32 = WM_APP + 9;
/// A key the keyboard hook caught while a shortcut is recorded: the key in
/// `wparam`, the modifiers held after it in the low word of `lparam`, and
/// whether it went down in the next bit.
const WM_APP_RECORD_KEY: u32 = WM_APP + 10;
/// A card's window was asked to close: the window in `wparam`.
const WM_APP_CLOSE_CARD: u32 = WM_APP + 11;
/// Enter on a card's pin button: the window in `wparam`.
const WM_APP_PIN: u32 = WM_APP + 12;
/// Ctrl and the mouse wheel on a card: the wheel's delta in `wparam`, the
/// window in `lparam`.
const WM_APP_ZOOM: u32 = WM_APP + 13;
/// The introduction was asked to close.
const WM_APP_CLOSE_INTRO: u32 = WM_APP + 14;
/// A task in the Jump List: the shortcut whose box to open in `wparam`, as
/// [`task_param`] makes it. Posted by the WinDict started for it.
const WM_APP_TASK: u32 = WM_APP + 15;
/// From the window an area of the screen is picked in, to read text from.
const WM_APP_SNIPPED: u32 = WM_APP + 16;
/// Paste what [`CaptureThread::paste`] sent: posted to the capture thread,
/// only to wake it, as the text goes through a channel.
const WM_APP_PASTE: u32 = WM_APP + 17;
/// Quit, as the menu's Quit does: posted by the main window when another
/// process, such as the update, asks it to close.
const WM_APP_QUIT: u32 = WM_APP + 18;
/// How long quitting waits for the capture thread to put the clipboard back.
const CAPTURE_STOP_MS: u32 = 3000;

const HOTKEY_LOOKUP: i32 = 1;
const HOTKEY_ESCAPE: i32 = 2;
const HOTKEY_BACK: i32 = 3;
const HOTKEY_BACK_ALT: i32 = 4;
const HOTKEY_NEXT_LINK: i32 = 5;
const HOTKEY_PREV_LINK: i32 = 6;
const HOTKEY_OPEN_LINK: i32 = 7;
const HOTKEY_TRANSLATE: i32 = 8;
const HOTKEY_SCROLL_UP: i32 = 9;
const HOTKEY_SCROLL_DOWN: i32 = 10;
const HOTKEY_COPY: i32 = 11;
const HOTKEY_ZOOM_IN: i32 = 12;
const HOTKEY_ZOOM_IN_PAD: i32 = 13;
const HOTKEY_ZOOM_OUT: i32 = 14;
const HOTKEY_ZOOM_OUT_PAD: i32 = 15;
const HOTKEY_ZOOM_RESET: i32 = 16;
const HOTKEY_ZOOM_RESET_PAD: i32 = 17;
const HOTKEY_TRANSLATE_SELECTION: i32 = 18;
const HOTKEY_MENU_UP: i32 = 19;
const HOTKEY_MENU_DOWN: i32 = 20;
const HOTKEY_MENU_HOME: i32 = 21;
const HOTKEY_MENU_END: i32 = 22;
const HOTKEY_MENU_ENTER: i32 = 23;
const HOTKEY_MENU_SPACE: i32 = 24;
const HOTKEY_REPLACE: i32 = 25;
const HOTKEY_SCROLL_PAGE_UP: i32 = 26;
const HOTKEY_SCROLL_PAGE_DOWN: i32 = 27;
const HOTKEY_SCROLL_HOME: i32 = 28;
const HOTKEY_SCROLL_END: i32 = 29;

/// The id `shortcut` is registered with.
fn hotkey_id(shortcut: Shortcut) -> i32 {
    match shortcut {
        Shortcut::Lookup => HOTKEY_LOOKUP,
        Shortcut::Translate => HOTKEY_TRANSLATE_SELECTION,
    }
}

/// Hotkeys registered only while the card has a use for them, as (id,
/// modifiers, key).
type Keys = &'static [(i32, HOT_KEY_MODIFIERS, VIRTUAL_KEY)];

/// One of those sets of [`Keys`], and whether it's registered.
struct KeySet {
    keys: Keys,
    on: bool,
}

impl KeySet {
    fn new(keys: Keys) -> KeySet {
        KeySet { keys, on: false }
    }

    /// Registers the keys on `hwnd`, or unregisters them, as `wanted`.
    fn set(&mut self, hwnd: HWND, wanted: bool) {
        if self.on == wanted {
            return;
        }
        self.on = wanted;
        for &(id, modifiers, vk) in self.keys {
            if wanted {
                let _ = win::register_hotkey(hwnd, id, modifiers, vk.0 as u32);
            } else {
                win::unregister_hotkey(hwnd, id);
            }
        }
    }
}

/// The card's [`KeySet`]s, each registered only while it has a use for
/// it, and otherwise left to the app underneath.
struct CardKeys {
    /// Backspace and Alt+Left.
    back: KeySet,
    /// Tab and Shift+Tab.
    link: KeySet,
    /// Enter.
    open: KeySet,
    /// Up, Down, Page Up, Page Down, Home and End.
    scroll: KeySet,
    /// Ctrl+T.
    translate: KeySet,
    /// Ctrl+C.
    copy: KeySet,
    /// Ctrl+Enter.
    replace: KeySet,
    /// Ctrl+plus, Ctrl+minus and Ctrl+0.
    zoom: KeySet,
}

impl CardKeys {
    fn new() -> CardKeys {
        CardKeys {
            back: KeySet::new(BACK_KEYS),
            link: KeySet::new(LINK_KEYS),
            open: KeySet::new(OPEN_KEY),
            scroll: KeySet::new(SCROLL_KEYS),
            translate: KeySet::new(TRANSLATE_KEY),
            copy: KeySet::new(COPY_KEY),
            replace: KeySet::new(REPLACE_KEY),
            zoom: KeySet::new(ZOOM_KEYS),
        }
    }

    /// Unregisters them all: the card is gone, or pinned, and reads its
    /// own keys.
    fn release(&mut self, hwnd: HWND) {
        for set in [
            &mut self.back,
            &mut self.link,
            &mut self.open,
            &mut self.scroll,
            &mut self.translate,
            &mut self.copy,
            &mut self.replace,
            &mut self.zoom,
        ] {
            set.set(hwnd, false);
        }
    }
}
const BACK_KEYS: Keys = &[
    (HOTKEY_BACK, MOD_NOREPEAT, VK_BACK),
    (
        HOTKEY_BACK_ALT,
        HOT_KEY_MODIFIERS(MOD_ALT.0 | MOD_NOREPEAT.0),
        VK_LEFT,
    ),
];
/// Held down, Tab keeps moving, as it does everywhere else.
const LINK_KEYS: Keys = &[
    (HOTKEY_NEXT_LINK, HOT_KEY_MODIFIERS(0), VK_TAB),
    (HOTKEY_PREV_LINK, MOD_SHIFT, VK_TAB),
];
/// Held down, Up, Down, Page Up and Page Down keep scrolling; Home and End
/// go all the way.
const SCROLL_KEYS: Keys = &[
    (HOTKEY_SCROLL_UP, HOT_KEY_MODIFIERS(0), VK_UP),
    (HOTKEY_SCROLL_DOWN, HOT_KEY_MODIFIERS(0), VK_DOWN),
    (HOTKEY_SCROLL_PAGE_UP, HOT_KEY_MODIFIERS(0), VK_PRIOR),
    (HOTKEY_SCROLL_PAGE_DOWN, HOT_KEY_MODIFIERS(0), VK_NEXT),
    (HOTKEY_SCROLL_HOME, MOD_NOREPEAT, VK_HOME),
    (HOTKEY_SCROLL_END, MOD_NOREPEAT, VK_END),
];

/// The key a hotkey of [`SCROLL_KEYS`] is for.
fn scroll_key_of(id: i32) -> Option<VIRTUAL_KEY> {
    SCROLL_KEYS.iter().find(|k| k.0 == id).map(|k| k.2)
}
/// The tray menu's, which never takes the keyboard: held down, Up and
/// Down keep moving.
const MENU_KEYS: Keys = &[
    (HOTKEY_MENU_UP, HOT_KEY_MODIFIERS(0), VK_UP),
    (HOTKEY_MENU_DOWN, HOT_KEY_MODIFIERS(0), VK_DOWN),
    (HOTKEY_MENU_HOME, MOD_NOREPEAT, VK_HOME),
    (HOTKEY_MENU_END, MOD_NOREPEAT, VK_END),
    (HOTKEY_MENU_ENTER, MOD_NOREPEAT, VK_RETURN),
    (HOTKEY_MENU_SPACE, MOD_NOREPEAT, VK_SPACE),
];

/// The key a hotkey of [`MENU_KEYS`] is for.
fn menu_key_of(id: i32) -> Option<VIRTUAL_KEY> {
    MENU_KEYS.iter().find(|k| k.0 == id).map(|k| k.2)
}
const OPEN_KEY: Keys = &[(HOTKEY_OPEN_LINK, MOD_NOREPEAT, VK_RETURN)];
const TRANSLATE_KEY: Keys = &[(
    HOTKEY_TRANSLATE,
    HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_NOREPEAT.0),
    VIRTUAL_KEY(b'T' as u16),
)];
const COPY_KEY: Keys = &[(
    HOTKEY_COPY,
    HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_NOREPEAT.0),
    VIRTUAL_KEY(b'C' as u16),
)];
const REPLACE_KEY: Keys = &[(
    HOTKEY_REPLACE,
    HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_NOREPEAT.0),
    VK_RETURN,
)];
/// Held down, Ctrl+plus and Ctrl+minus keep zooming.
const ZOOM_KEYS: Keys = &[
    (HOTKEY_ZOOM_IN, MOD_CONTROL, VK_OEM_PLUS),
    (HOTKEY_ZOOM_IN_PAD, MOD_CONTROL, VK_ADD),
    (HOTKEY_ZOOM_OUT, MOD_CONTROL, VK_OEM_MINUS),
    (HOTKEY_ZOOM_OUT_PAD, MOD_CONTROL, VK_SUBTRACT),
    (
        HOTKEY_ZOOM_RESET,
        HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_NOREPEAT.0),
        VIRTUAL_KEY(b'0' as u16),
    ),
    (
        HOTKEY_ZOOM_RESET_PAD,
        HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_NOREPEAT.0),
        VK_NUMPAD0,
    ),
];

const TIMER_HIDE: usize = 1;
const TIMER_SETTLE: usize = 2;
const TIMER_AUTOHIDE: usize = 3;
const TIMER_TEARDOWN: usize = 4;
const TIMER_COVERED: usize = 5;
const TIMER_MENU_HIDE: usize = 6;
const TIMER_MENU_TEARDOWN: usize = 7;
const TIMER_SETTINGS_HIDE: usize = 8;
const TIMER_TRANSLATING: usize = 9;
const TIMER_UPDATE_CHECK: usize = 10;
const TIMER_CLOSED: usize = 11;
const TIMER_INTRO_HIDE: usize = 12;
const TIMER_SNIP: usize = 13;
const TIMER_SPOKEN: usize = 14;

/// Free the GPU resources after this long without a lookup.
const IDLE_TEARDOWN_MS: u32 = 3 * 60 * 1000;
/// Messages ("That’s a lot of text") close on their own after this long.
const AUTOHIDE_MS: u32 = 3500;
/// How soon after showing to check whether Start/Search covers the card.
const COVERED_CHECK_MS: u32 = 150;
/// Foreground changes this soon after the card appears are from closing
/// Start/Search for it, not the user switching apps.
const FOREGROUND_GRACE_MS: u64 = 500;
/// A click that lands this soon after the tray menu closed was the one that closed it.
const MENU_REOPEN_GUARD_MS: u64 = 300;
/// Hide the window once the fade-out has played, with a little slack.
const HIDE_DONE_MS: u32 = ui::HIDE_MS as u32 + 30;
/// Shrink the hit-test region once a resize animation has played.
const SETTLE_MS: u32 = ui::RESIZE_MS as u32 + 60;
/// How long the card waits for a translation before showing it on its way.
const TRANSLATING_WAIT_MS: u32 = 400;
/// Tell screen readers what a card just shown says once UI Automation has
/// taken its window in: told at once, they don't hear it.
const SPOKEN_MS: u32 = 350;
const CACHE_SIZE: usize = 64;
const TRANSLATION_CACHE_SIZE: usize = 32;
const ARTICLE_CACHE_SIZE: usize = 64;
const PICTURE_CACHE_SIZE: usize = 16;
/// How many words "back" remembers.
const HISTORY_SIZE: usize = 50;
/// Suggestions start with this many letters typed: fewer match too much.
const SUGGEST_AFTER: usize = 2;

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    // Read by the low-level mouse hook, which must not touch APP.
    static CARD_RECT: Cell<RECT> = const { Cell::new(RECT { left: 0, top: 0, right: 0, bottom: 0 }) };
    static MSG_HWND: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    // The message Explorer broadcasts when it restarts, outside APP so it's
    // known even while APP is in use.
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
    // Messages to the main window that came while APP was in use, posted
    // again once it's free.
    static MISSED: RefCell<Vec<(u32, WPARAM, LPARAM)>> = const { RefCell::new(Vec::new()) };
    // When the card last appeared (win::now_ms), read by the focus hook.
    static SHOWN_AT: Cell<u64> = const { Cell::new(0) };
    // The card the pointer last moved over, and where, on screen
    // (GetMessagePos): each card leaving forgets only its own.
    static POINTER_AT: Cell<Option<(HWND, u32)>> = const { Cell::new(None) };
    // The card the left button went down in, off the scrollbar: only there
    // does it coming up click.
    static PRESSED_IN: Cell<Option<HWND>> = const { Cell::new(None) };
    // The settings window while it records a shortcut, read by the keyboard hook.
    static RECORDING_IN: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    // The keys the keyboard hook kept from Windows that are still down, by
    // virtual key, so that their repeats and releases are kept too.
    static SWALLOWED: Cell<[u64; 4]> = const { Cell::new([0; 4]) };
}

pub struct App {
    config: Config,
    hwnd: HWND,
    compositor: Compositor,
    /// What every window draws with, made when the first one's drawn.
    renderer: Option<Rc<Renderer>>,
    /// The card that opens for a lookup and closes on a click away, and
    /// while a pinned card's window is being handled, that one.
    card: Card,
    /// The cards pinned open, each in its own window.
    pinned: Vec<Card>,
    /// Cards unpinned or closed, fading out before their windows go.
    closing: Vec<Popup>,
    /// The search box put aside while an area of the screen is picked to
    /// read text from.
    scanning: Option<scanning::Scanning>,
    menu: Option<Menu>,
    /// The settings window, while it's open.
    settings: Option<Settings>,
    /// The introduction, while it's open.
    intro: Option<crate::intro::Intro>,
    /// When the tray menu last started closing (win::now_ms).
    menu_closed_at: u64,
    /// The press on the tray icon that closed the menu; its release mustn't reopen it.
    swallow_tray_release: bool,
    tray: Tray,
    capture: CaptureThread,
    /// What the capture and lookup threads sent, and how they send it.
    inbox: Receiver<Event>,
    events: Events,
    /// The last request's id: each lookup, capture and translation has its own.
    requests: u64,
    /// Online answers: definitions, and definite "not found"s.
    cache: Recent<Query, Lookup>,
    translations: Recent<TranslationKey, Translation>,
    /// What Wikipedia had for titles, nothing included.
    articles: Recent<Titles, Option<Rc<Article>>>,
    /// Articles' pictures, by their address.
    pictures: Recent<String, Rc<[u8]>>,
    /// The voices installed, once a card has needed them, until it's gone.
    voices: Option<Voices>,
    voices_listing: VoicesListing,
    speaker: Speaker,
    card_keys: CardKeys,
    /// The tray menu's arrows, Home, End, Enter and Space.
    menu_keys: KeySet,
    /// How far the wheel has turned with Ctrl held, towards the next step
    /// of zoom.
    zoom_wheel: i32,
    /// The dictionaries being downloaded, one at most for each language.
    installing: Vec<Installing>,
    /// A newer version, once one has been found.
    update: Option<Release>,
    /// Whether it's being installed.
    updating: bool,
    hotkey_ok: bool,
    mouse_hook: Option<win::Hook>,
    focus_hook: Option<win::EventHook>,
    /// Catches keys before Windows does, while a shortcut is recorded.
    keyboard_hook: Option<KeyboardHook>,
}

/// Hands `task`, from the Jump List, to the WinDict running already.
pub fn forward(task: Shortcut) {
    unsafe {
        // The running copy may be starting still, its window not made yet.
        let mut tries = 0;
        let hwnd = loop {
            match FindWindowW(MAIN_CLASS, None) {
                Ok(hwnd) => break hwnd,
                Err(_) if tries < 20 => tries += 1,
                Err(_) => return,
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        // Started from Start, this process may bring a window to the front:
        // the box it opens is the running one's.
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let _ = AllowSetForegroundWindow(pid);
        let _ = PostMessageW(Some(hwnd), WM_APP_TASK, task_param(task), LPARAM(0));
    }
}

fn task_param(task: Shortcut) -> WPARAM {
    WPARAM(match task {
        Shortcut::Lookup => 0,
        Shortcut::Translate => 1,
    })
}

/// `task` is what the Jump List started this process for, if it did.
pub fn run(
    compositor: Compositor,
    replacing: Option<Replacing>,
    task: Option<Shortcut>,
) -> windows::core::Result<()> {
    // A first run is told by `onboarded` instead.
    let (config, config_error) = match config::load() {
        Ok((config, _first_run)) => (config, None),
        Err(e) => (Config::default(), Some(e)),
    };
    i18n::set(config.ui_language);
    ui::set_motion(config.animated());
    autostart::sync();
    let hwnd = unsafe { create_main_window()? };
    let tray = Tray::new(hwnd, WM_APP_TRAY);
    unsafe { accept_messages(hwnd) };
    let _ = jumplist::set();

    let mut app = App::new(config, hwnd, compositor, tray);
    app.start(replacing, config_error);
    APP.with(|a| *a.borrow_mut() = Some(app));
    unsafe {
        if let Some(task) = task {
            let _ = PostMessageW(Some(hwnd), WM_APP_TASK, task_param(task), LPARAM(0));
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    APP.with(|a| {
        if let Some(mut app) = a.borrow_mut().take() {
            app.tray.remove();
            app.capture.stop();
        }
    });
    Ok(())
}

/// Registers the window classes and creates the main window: a hidden
/// top-level one (not message-only: it must receive the TaskbarCreated
/// broadcast).
unsafe fn create_main_window() -> windows::core::Result<HWND> {
    let instance = win::instance();
    register_classes(instance)?;
    let hwnd = CreateWindowExW(
        WINDOW_EX_STYLE::default(),
        MAIN_CLASS,
        w!("WinDict"),
        WS_POPUP,
        0,
        0,
        0,
        0,
        None,
        None,
        Some(instance),
        None,
    )?;
    MSG_HWND.set(hwnd);
    Ok(hwnd)
}

/// Lets the main window `hwnd` receive what's posted to it from processes
/// with fewer rights: Explorer's TaskbarCreated, and the Jump List's tasks.
unsafe fn accept_messages(hwnd: HWND) {
    let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
    TASKBAR_CREATED.set(taskbar_created);
    // Explorer runs without administrator rights: were WinDict running
    // with them, Windows would keep the broadcast from it.
    if taskbar_created != 0 {
        let _ = ChangeWindowMessageFilterEx(hwnd, taskbar_created, MSGFLT_ALLOW, None);
    }
    // Nor the Jump List's tasks from a WinDict without UI access.
    let _ = ChangeWindowMessageFilterEx(hwnd, WM_APP_TASK, MSGFLT_ALLOW, None);
}

/// Registers the window classes of the main, card, menu, settings and
/// introduction windows.
unsafe fn register_classes(instance: HINSTANCE) -> windows::core::Result<()> {
    let arrow = LoadCursorW(None, IDC_ARROW)?;
    let icon = tray::window_icon(instance);
    let classes: [(PCWSTR, WNDPROC, HCURSOR, HICON); 5] = [
        (
            MAIN_CLASS,
            Some(main_proc),
            HCURSOR::default(),
            HICON::default(),
        ),
        // Pinned, the card has a taskbar button, which shows the icon.
        (POPUP_CLASS, Some(popup_proc), arrow, icon),
        (MENU_CLASS, Some(menu_proc), arrow, HICON::default()),
        (SETTINGS_CLASS, Some(settings_proc), arrow, icon),
        (INTRO_CLASS, Some(intro_proc), arrow, icon),
    ];
    for (name, proc, cursor, icon) in classes {
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: proc,
            hInstance: instance,
            hCursor: cursor,
            hIcon: icon,
            lpszClassName: name,
            ..Default::default()
        });
    }
    Ok(())
}

/// The thread that captures selections and pastes over them.
///
/// Selection capture runs on its own thread: it sleeps while waiting
/// for keys to be released and for the clipboard to change. That
/// thread also owns the clipboard after a restore, so it must pump
/// messages (other apps send WM_DESTROYCLIPBOARD to the owner). Pasting
/// runs there too: what's waited for to put the clipboard back after a
/// copy or a paste is kept on that thread, and settled only there.
struct CaptureThread {
    id: u32,
    pastes: Sender<String>,
    handle: Option<JoinHandle<()>>,
}

impl CaptureThread {
    /// Types `text` over the selection of the window in front, by pasting it.
    fn paste(&self, text: String) {
        if self.pastes.send(text).is_ok() {
            unsafe {
                let _ = PostThreadMessageW(self.id, WM_APP_PASTE, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Ends the thread, once it's put the clipboard back from whatever it
    /// was still waiting on. A while is waited for it to, and no longer:
    /// a hung app mustn't keep WinDict from quitting.
    fn stop(&mut self) {
        let Some(handle) = self.handle.take() else {
            return;
        };
        unsafe {
            if PostThreadMessageW(self.id, WM_QUIT, WPARAM(0), LPARAM(0)).is_ok() {
                let _ = WaitForSingleObject(HANDLE(handle.as_raw_handle()), CAPTURE_STOP_MS);
            }
        }
    }
}

/// Starts the thread that captures selections.
fn spawn_capture_thread(events: Events) -> CaptureThread {
    let (ready, thread_id) = channel::<u32>();
    let (pastes, to_paste) = channel::<String>();
    let handle = std::thread::spawn(move || unsafe {
        let capturer = Capturer::new();
        let mut msg = MSG::default();
        // Create the message queue before announcing ourselves.
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        let _ = ready.send(GetCurrentThreadId());
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if msg.hwnd.is_invalid() && msg.message == WM_APP_CAPTURE {
                let id = msg.wParam.0 as u64;
                let use_ui_automation = msg.lParam.0 & CAPTURE_UI_AUTOMATION != 0;
                let use_clipboard = msg.lParam.0 & CAPTURE_SKIP_CLIPBOARD == 0;
                let selection = capturer.capture(use_ui_automation, use_clipboard, || {
                    events.send(Event::Copying(id))
                });
                events.send(Event::Captured(Captured { id, selection }));
            } else if msg.hwnd.is_invalid() && msg.message == WM_APP_PASTE {
                for text in to_paste.try_iter() {
                    capturer.paste(&text);
                }
            } else {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        // Quitting: nothing's left to put the clipboard back later.
        capturer.settle();
    });
    CaptureThread {
        id: thread_id.recv().unwrap_or(0),
        pastes,
        handle: Some(handle),
    }
}

/// Runs `f` on the app state. Returns `None`, dropping the event, if the state
/// is already borrowed: that only happens when a handler pumps messages (a
/// modal loop, some COM calls, a message sent to one of WinDict's windows).
/// What the main window missed meanwhile is posted again once it's free.
fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    let r = APP.with(|a| {
        let mut a = a.try_borrow_mut().ok()?;
        let app = a.as_mut()?;
        let r = f(app);
        if render::take_device_lost() {
            app.recover_device();
        }
        Some(r)
    });
    if r.is_some() {
        for (msg, wparam, lparam) in MISSED.with(|m| m.take()) {
            unsafe {
                let _ = PostMessageW(Some(MSG_HWND.get()), msg, wparam, lparam);
            }
        }
    }
    r
}

/// Whether the app state is in use, by a handler further up the stack.
fn app_busy() -> bool {
    APP.with(|a| a.try_borrow_mut().is_err())
}

impl App {
    /// The app for the main window `hwnd`, with nothing open yet, and the
    /// thread that captures selections started.
    fn new(config: Config, hwnd: HWND, compositor: Compositor, tray: Tray) -> App {
        let (tx, inbox) = channel();
        let events = Events {
            tx,
            hwnd: hwnd.0 as isize,
        };
        let capture = spawn_capture_thread(events.clone());
        App {
            config,
            hwnd,
            compositor,
            renderer: None,
            card: Card::default(),
            pinned: Vec::new(),
            closing: Vec::new(),
            scanning: None,
            menu: None,
            settings: None,
            intro: None,
            menu_closed_at: 0,
            swallow_tray_release: false,
            tray,
            capture,
            inbox,
            events,
            requests: 0,
            cache: Recent::new(CACHE_SIZE),
            translations: Recent::new(TRANSLATION_CACHE_SIZE),
            articles: Recent::new(ARTICLE_CACHE_SIZE),
            pictures: Recent::new(PICTURE_CACHE_SIZE),
            voices: None,
            voices_listing: VoicesListing::default(),
            speaker: Speaker::default(),
            card_keys: CardKeys::new(),
            menu_keys: KeySet::new(MENU_KEYS),
            zoom_wheel: 0,
            installing: Vec::new(),
            update: None,
            updating: false,
            hotkey_ok: false,
            mouse_hook: None,
            focus_hook: None,
            keyboard_hook: None,
        }
    }

    /// Takes the shortcuts, loads the dictionaries and tells the user what
    /// they need to know as WinDict starts: that the settings, given as
    /// `config_error`, or the dictionaries couldn't be read, how turning UI
    /// access on went, that it was updated, or else the introduction, the
    /// first time. Removes the version this one is `replacing`, if any.
    fn start(&mut self, replacing: Option<Replacing>, config_error: Option<String>) {
        self.register_hotkeys();
        let dictionary_error = self.load_dictionaries();
        self.schedule_update_check(updating::FIRST_CHECK_MS);
        // However the new version came: from the menu, the setup or WinGet.
        let version = env!("CARGO_PKG_VERSION");
        let updated = replacing.is_some() || self.config.version != version;
        if self.config.version != version && config_error.is_none() {
            self.save_setting(|config| config.version = version.into());
        }
        if let Some(replacing) = replacing {
            std::thread::spawn(move || replacing.remove_old());
        }
        if let Some(e) = config_error {
            self.tray.notify(tr().settings_not_loaded, &e);
        } else if let Some(e) = dictionary_error {
            self.tray.notify(tr().dictionary_not_loaded, &e);
        } else if let Some(on) = self.config.ui_access_asked {
            self.after_ui_access(on);
        } else if updated {
            let detail = fill(tr().updated_detail, &[("version", &version)]);
            self.tray.notify(tr().updated, &detail);
        } else if !self.config.onboarded {
            self.start_onboarding();
        }
    }

    /// The card, while it's showing.
    fn visible_popup(&self) -> Option<&Popup> {
        self.card.popup.as_ref().filter(|p| p.visible)
    }

    fn visible_popup_mut(&mut self) -> Option<&mut Popup> {
        self.card.popup.as_mut().filter(|p| p.visible)
    }

    /// The settings window, while it's showing.
    fn visible_settings_mut(&mut self) -> Option<&mut Settings> {
        self.settings.as_mut().filter(|s| s.visible)
    }

    /// The introduction, while it's showing.
    fn visible_intro_mut(&mut self) -> Option<&mut crate::intro::Intro> {
        self.intro.as_mut().filter(|i| i.visible)
    }

    /// The tray menu, while it's showing.
    fn visible_menu_mut(&mut self) -> Option<&mut Menu> {
        self.menu.as_mut().filter(|m| m.visible)
    }

    /// Registers the shortcuts, saying in a notification if one can't be.
    /// Returns whether every one was.
    fn register_hotkeys(&mut self) -> bool {
        let mut all = true;
        for shortcut in SHORTCUTS {
            all &= self.register_hotkey(shortcut);
        }
        all
    }

    /// Takes back the shortcuts recording had put aside. Each was bound, or
    /// said not to be, as it was set: saying so again for one nobody has
    /// changed would only be noise.
    fn restore_hotkeys(&mut self) {
        for shortcut in SHORTCUTS {
            let _ = self.bind_hotkey(shortcut);
        }
    }

    /// Registers `shortcut`, saying in a notification if it can't be.
    /// Returns whether it was.
    fn register_hotkey(&mut self, shortcut: Shortcut) -> bool {
        let bound = self.bind_hotkey(shortcut);
        match &bound {
            Ok(()) => {}
            Err(Unbound::Taken | Unbound::Clash) => self.tray.notify(
                tr().shortcut_unavailable,
                &fill(
                    tr().shortcut_unavailable_detail,
                    &[("hotkey", &self.config.hotkey(shortcut))],
                ),
            ),
            Err(Unbound::Invalid(e)) => self.tray.notify(tr().shortcut_invalid, e),
        }
        bound.is_ok()
    }

    fn bind_hotkey(&mut self, shortcut: Shortcut) -> Result<(), Unbound> {
        let id = hotkey_id(shortcut);
        win::unregister_hotkey(self.hwnd, id);
        if shortcut == Shortcut::Lookup {
            self.hotkey_ok = false;
        }
        let hk = hotkey::parse(self.config.hotkey(shortcut)).map_err(Unbound::Invalid)?;
        let modifiers = hk.modifiers | MOD_NOREPEAT;
        win::register_hotkey(self.hwnd, id, modifiers, hk.vk).map_err(|_| Unbound::Taken)?;
        if shortcut == Shortcut::Lookup {
            self.hotkey_ok = true;
            self.sync_tip();
        }
        Ok(())
    }

    /// Lets go of every shortcut, as one is recorded, so that none fires
    /// as it's pressed.
    fn unregister_hotkeys(&self) {
        for shortcut in SHORTCUTS {
            win::unregister_hotkey(self.hwnd, hotkey_id(shortcut));
        }
    }

    fn theme(&self) -> Theme {
        Theme::current(self.config.theme)
    }

    /// What every window draws with, made the first time it's asked for.
    fn renderer(&mut self) -> windows::core::Result<Rc<Renderer>> {
        if let Some(renderer) = &self.renderer {
            return Ok(renderer.clone());
        }
        let renderer = Rc::new(Renderer::new(&self.compositor)?);
        self.renderer = Some(renderer.clone());
        Ok(renderer)
    }

    fn ensure_popup(&mut self) -> Option<&mut Popup> {
        if self.card.popup.is_none() {
            let window =
                Window::create(POPUP_CLASS, w!("WinDict"), FLYOUT_EX_STYLE, WS_POPUP).ok()?;
            let zoom = self.config.zoom_factor();
            let popup = self.renderer().and_then(|renderer| {
                Popup::new(
                    window,
                    self.compositor.clone(),
                    renderer,
                    self.theme(),
                    zoom,
                )
            });
            match popup {
                Ok(p) => self.card.popup = Some(p),
                Err(e) => {
                    self.tray.notify(tr().draw_window_failed, &e.message());
                    return None;
                }
            }
        }
        self.card.popup.as_mut()
    }

    fn ensure_menu(&mut self) -> Option<&mut Menu> {
        if self.menu.is_none() {
            // Never takes the focus: the taskbar's overflow flyout closes
            // as soon as something else is activated.
            let window =
                Window::create(MENU_CLASS, w!("WinDict"), FLYOUT_EX_STYLE, WS_POPUP).ok()?;
            let menu = self.renderer().and_then(|renderer| {
                Menu::new(window, self.compositor.clone(), renderer, self.theme())
            });
            match menu {
                Ok(m) => self.menu = Some(m),
                Err(e) => {
                    self.tray.notify(tr().draw_menu_failed, &e.message());
                    return None;
                }
            }
        }
        self.menu.as_mut()
    }

    fn ensure_settings(&mut self, theme: Theme, values: Values) -> Option<&mut Settings> {
        if self.settings.is_none() {
            let title = HSTRING::from(tr().settings_window_title);
            let window = Window::create(
                SETTINGS_CLASS,
                PCWSTR(title.as_ptr()),
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_APPWINDOW,
                WS_POPUP | WS_SYSMENU | WS_MINIMIZEBOX,
            )
            .ok()?;
            let settings = self.renderer().and_then(|renderer| {
                Settings::new(window, self.compositor.clone(), renderer, theme, values)
            });
            match settings {
                Ok(s) => self.settings = Some(s),
                Err(e) => {
                    self.tray.notify(tr().draw_settings_failed, &e.message());
                    return None;
                }
            }
        }
        self.settings.as_mut()
    }

    // -----------------------------------------------------------------------
    // Flow

    /// A shortcut was pressed: the selection is read, to look it up or,
    /// with the translation shortcut, to translate it.
    fn on_hotkey(&mut self, shortcut: Shortcut) {
        self.cancel_scan();
        self.new_request();
        // The card has the keyboard (a search): there's no selection to
        // read, so open a fresh search box, or close the one that's open
        // for the same shortcut.
        let foreground = unsafe { GetForegroundWindow() };
        let focused = self.visible_popup().is_some_and(|p| p.hwnd == foreground);
        if focused {
            let purpose = self.card.search.as_ref().map(|s| s.purpose);
            return if purpose == Some(shortcut) {
                self.dismiss()
            } else {
                self.open_search(shortcut, None)
            };
        }
        // Nor is there in a pinned card.
        if self.is_pinned(foreground) {
            return self.open_search(shortcut, None);
        }
        self.card.to_translate = shortcut == Shortcut::Translate;
        self.card.selected = None;
        // The capture may press Ctrl+C itself, which is the app's to read.
        self.card_keys.copy.set(self.hwnd, false);
        self.card.capturing = true;
        // Listed while the selection is read, to be there for its card.
        self.list_voices();
        unsafe {
            let _ = PostThreadMessageW(
                self.capture.id,
                WM_APP_CAPTURE,
                WPARAM(self.card.request as usize),
                // Sent with every request so "Reload settings" applies them.
                LPARAM(capture_flags(&self.config)),
            );
        }
    }

    /// Handles what the capture and lookup threads sent.
    fn on_events(&mut self) {
        while let Ok(event) = self.inbox.try_recv() {
            match event {
                Event::Copying(id) => self.on_copying(id),
                Event::Captured(captured) => self.on_selection(captured),
                // The card waiting on it may be pinned.
                Event::Card(id, event) => self.with_request(id, |app| app.on_card_event(id, event)),
                Event::Words(id, words) => self.on_words(id, words),
                Event::Scanned(id, result) => self.on_scanned(id, result),
                Event::Installing(language, percent) => self.on_installing(language, percent),
                Event::Installed(language, result) => self.on_installed(language, result),
                Event::UpdateChecked(result) => self.on_update_checked(result),
                Event::Updated(result) => self.on_updated(result),
                Event::UiAccess(error) => self.on_ui_access_failed(error),
                Event::Voices(wanted, voices) => self.on_voices(wanted, voices),
            }
        }
    }

    /// Hands what came for request `id` to the card, already swapped in as
    /// the app's card if it's pinned.
    fn on_card_event(&mut self, id: u64, event: CardEvent) {
        match event {
            CardEvent::Looked(looked) => self.on_result(id, looked),
            CardEvent::Corrected(c) => self.on_corrected(id, c),
            CardEvent::Found(found) => self.on_found(id, found),
            CardEvent::Picture(url, bytes) => self.on_picture(id, url, bytes),
            CardEvent::Glossed(glossed) => self.on_glossed(id, glossed),
            CardEvent::Translated(translated) => self.on_translated(id, translated),
        }
    }

    /// The selection is being copied, which can take up to a few hundred ms
    /// (or never come, when nothing is selected): open the card on its way,
    /// at the pointer, where a copied word would open it too.
    fn on_copying(&mut self, id: u64) {
        if id != self.card.request {
            return;
        }
        self.card.start_over();
        self.sync_back_keys();
        let status = match self.card.to_translate {
            true => tr().translating,
            false => tr().looking_up,
        };
        self.show_body(
            anchor_or_cursor(None),
            status,
            None,
            Body::Loading { status: true },
            false,
        );
        self.card.copying = self.visible_popup().is_some();
    }

    fn on_selection(&mut self, captured: Captured) {
        if captured.id != self.card.request {
            return;
        }
        self.card.capturing = false;
        // The card opened on its way turns into the answer in place, unless
        // it was closed meanwhile.
        let in_place = std::mem::take(&mut self.card.copying);
        let to_translate = std::mem::take(&mut self.card.to_translate);
        let visible = self.visible_popup().is_some();
        if in_place && !visible {
            return;
        }
        // Nothing of the last card is this one's: not its word, its way
        // back, nor the article it was closed on, which Back would take
        // Backspace from the app underneath for.
        self.card.start_over();
        self.sync_back_keys();
        let (text, anchor) = match captured.selection {
            Some(s) => (s.text, s.anchor),
            None => (String::new(), None),
        };
        if to_translate {
            return self.translate_selection(&text, anchor, in_place);
        }
        let word = match dictionary::normalize(&text) {
            Ok(word) => word,
            Err(NormalizeError::TooLong) => {
                return self.gloss_selection(&text, anchor, in_place, None)
            }
            Err(NormalizeError::Empty) => return self.open_search(Shortcut::Lookup, anchor),
        };
        self.card.gloss_missing = word.contains(' ').then(|| word.clone());
        self.card.written = dictionary::as_written(&text).ok();
        let query = Query {
            word,
            language: None,
        };
        let place = if in_place {
            Place::Same(Transition::Replace)
        } else {
            Place::New(anchor_or_cursor(anchor))
        };
        self.lookup(query, place);
    }

    /// The pointer over the card: over the list of languages, it moves the
    /// highlight along.
    fn hover_card(&mut self, point: Option<(i32, i32)>) {
        // Selecting in the search box's field, dragged over it.
        if let Some((x, _)) = point {
            self.drag_search(x);
        }
        let Some(popup) = self.card.popup.as_mut() else {
            return;
        };
        let _ = popup.hover(point);
        let Some(row) = point.and_then(|(x, y)| popup.list_row_at(x, y)) else {
            return;
        };
        let Some((picking, _)) = self.picking() else {
            return;
        };
        let code = picking.matches.get(row).copied();
        if code.is_some_and(|code| picking.highlight(code)) {
            let highlight = picking.highlight;
            if let Some(popup) = self.card.popup.as_mut() {
                let _ = popup.highlight_list(highlight);
            }
        }
    }

    /// The left button down on the card: on the scrollbar, it grabs the
    /// thumb or pages; on the text, it starts selecting it. Returns whether
    /// it was on either, for the card to follow the pointer off it.
    fn press_card(&mut self, x: i32, y: i32) -> bool {
        // On the search box's field, it places the caret there.
        if self.press_search(x, y) {
            return true;
        }
        let pressed = (self.card.popup.as_mut()).is_some_and(|p| p.press(x, y).unwrap_or(false));
        // What was selected may be gone.
        self.sync_link_keys();
        pressed
    }

    /// The left button up on the card. Returns whether it had gone down on
    /// the scrollbar or the text, and if so whether it's a click all the
    /// same.
    fn release_card(&mut self) -> Option<bool> {
        // Placing the caret, or selecting, in the search box's field isn't
        // a click on the card.
        if self.release_search() {
            return Some(false);
        }
        let released = self.card.popup.as_mut()?.release().unwrap_or(None);
        // Ctrl+C copies what was selected.
        self.sync_link_keys();
        released
    }

    /// The mouse wheel: scrolls the list of languages, when it's over it,
    /// or else the card.
    fn on_wheel(&mut self, delta: i32) {
        let Some(popup) = self.card.popup.as_mut() else {
            return;
        };
        if !popup.scroll_list(delta).unwrap_or(false) {
            let _ = popup.scroll_by(delta);
            return;
        }
        // The highlight moves to the row the pointer's on now.
        let pointer = popup.pointer();
        self.hover_card(pointer);
    }

    /// Up or Down: scrolls the card.
    fn scroll_key(&mut self, key: VIRTUAL_KEY) {
        let Some(key) = ui::ScrollKey::of(key) else {
            return;
        };
        if let Some(popup) = self.visible_popup_mut() {
            let _ = popup.scroll_key(key);
        }
    }

    /// Esc: closes the list of languages, if it's open, or else the card,
    /// unless it's pinned.
    fn escape(&mut self) {
        if self.shut_picker().is_none() {
            self.dismiss();
        }
    }

    /// Gives the card the keyboard, to type into, until it closes and hands
    /// it back.
    fn take_keyboard(&mut self) {
        let Some(hwnd) = self.visible_popup().map(|p| p.hwnd) else {
            return;
        };
        let previous = unsafe { GetForegroundWindow() };
        if previous != hwnd && selection::take_foreground(hwnd) && self.card.return_focus.is_none()
        {
            self.card.return_focus = Some(previous);
        }
    }

    /// Hands the keyboard the list of languages took back to the app it
    /// took it from, now it's shut, on a card that closes on its own: one
    /// pinned, or a search box, keeps it until it closes.
    fn give_back_keyboard(&mut self) {
        if !std::mem::take(&mut self.card.picker_took_focus)
            || self.card.pinned
            || self.card.search.is_some()
        {
            return;
        }
        self.return_focus();
    }

    /// Hands the keyboard back to the app the card took it from, unless
    /// the user has moved on to another one already.
    fn return_focus(&mut self) {
        self.card.picker_took_focus = false;
        if let Some(previous) = self.card.return_focus.take() {
            let focused = self.card.hwnd() == Some(unsafe { GetForegroundWindow() });
            if focused {
                unsafe {
                    let _ = SetForegroundWindow(previous);
                }
            }
        }
    }

    fn dismiss(&mut self) {
        // A pinned card closes only when told to.
        if self.card.pinned {
            return;
        }
        self.card.history.clear();
        self.card.searched = None;
        self.card.translating = None;
        // What the card was saying goes with it.
        self.speaker.stop();
        // Back included: a word looked up from a passage, or an article
        // opened from a definition, still has somewhere to go back to, but
        // the keys belong to the app underneath once the card is gone.
        self.card_keys.release(self.hwnd);
        self.card.selected = None;
        self.remove_dismiss_hooks();
        self.dismiss_menu();
        self.card.search = None;
        // Hand the keyboard back to the app the search box took it from.
        self.return_focus();
        let Some(popup) = self.card.popup.as_mut() else {
            return;
        };
        if !popup.visible {
            return;
        }
        let _ = popup.begin_hide();
        win::kill_timer(self.hwnd, TIMER_AUTOHIDE);
        win::set_timer(self.hwnd, TIMER_HIDE, HIDE_DONE_MS);
    }

    fn on_timer(&mut self, id: usize) {
        win::kill_timer(self.hwnd, id);
        match id {
            TIMER_AUTOHIDE => self.dismiss(),
            TIMER_SNIP => self.start_snip(),
            TIMER_COVERED => self.uncover(),
            TIMER_UPDATE_CHECK => self.check_for_update(),
            TIMER_CLOSED => {
                self.closing.clear();
                trim_working_set();
            }
            TIMER_MENU_HIDE => {
                if let Some(m) = self.menu.as_mut() {
                    m.finish_hide();
                }
                trim_working_set();
                win::set_timer(self.hwnd, TIMER_MENU_TEARDOWN, IDLE_TEARDOWN_MS);
            }
            TIMER_MENU_TEARDOWN if self.menu.as_ref().is_some_and(|m| !m.visible) => {
                self.menu = None;
                trim_working_set();
            }
            TIMER_HIDE => {
                if let Some(p) = self.card.popup.as_mut() {
                    p.finish_hide();
                }
                trim_working_set();
                win::set_timer(self.hwnd, TIMER_TEARDOWN, IDLE_TEARDOWN_MS);
            }
            // Settings are rarely open: the window goes as soon as it's hidden.
            TIMER_SETTINGS_HIDE if self.settings.as_ref().is_some_and(|s| !s.visible) => {
                if let Some(mut s) = self.settings.take() {
                    s.finish_hide();
                }
                // Whatever keys it still kept are forgotten with it.
                self.keyboard_hook = None;
                trim_working_set();
            }
            // Shown once: it goes as soon as it's hidden.
            TIMER_INTRO_HIDE if self.intro.as_ref().is_some_and(|i| !i.visible) => {
                if let Some(mut intro) = self.intro.take() {
                    intro.finish_hide();
                }
                trim_working_set();
            }
            TIMER_TEARDOWN if self.card.popup.as_ref().is_some_and(|p| !p.visible) => {
                self.card.popup = None;
                // Read afresh next time, so that voices installed meanwhile are found.
                self.forget_voices();
                trim_working_set();
            }
            _ => {}
        }
    }

    // -----------------------------------------------------------------------
    // Light dismiss: Esc, a click outside the card, or switching apps.

    fn install_dismiss_hooks(&mut self) {
        let _ = win::register_hotkey(self.hwnd, HOTKEY_ESCAPE, MOD_NOREPEAT, VK_ESCAPE.0 as u32);
        if self.mouse_hook.is_none() {
            self.mouse_hook = win::Hook::low_level(WH_MOUSE_LL, Some(mouse_hook));
        }
        if self.focus_hook.is_none() {
            self.focus_hook = win::EventHook::new(EVENT_SYSTEM_FOREGROUND, Some(focus_hook));
        }
    }

    fn remove_dismiss_hooks(&mut self) {
        win::unregister_hotkey(self.hwnd, HOTKEY_ESCAPE);
        (self.mouse_hook, self.focus_hook) = (None, None);
    }

    /// Whether a card that closes on its own, and so needs the dismiss
    /// hooks, is showing: the app's own, wherever a pinned card swapped in
    /// for it has put it.
    fn unpinned_card_visible(&self) -> bool {
        std::iter::once(&self.card)
            .chain(&self.pinned)
            .any(|c| !c.pinned && c.popup.as_ref().is_some_and(|p| p.visible))
    }

    /// A click on the card in `hwnd`.
    fn on_click(&mut self, hwnd: HWND, x: i32, y: i32) {
        let button = self.popup_of(hwnd).and_then(|p| p.button_at(x, y));
        if button == Some(CardButton::Pin) {
            return self.toggle_pin(hwnd);
        }
        self.with_card(hwnd, |app| app.click(x, y, button));
    }

    /// A click at (`x`, `y`) on the card, on `button` if it's on one.
    fn click(&mut self, x: i32, y: i32, button: Option<CardButton>) {
        let suggestion = self.card.popup.as_ref().and_then(|p| p.suggestion_at(x, y));
        if self.card.search.is_some() && suggestion.is_some() {
            return self.submit_search(suggestion);
        }
        match button {
            Some(CardButton::Back) => return self.back(),
            Some(CardButton::Translate) => return self.translate(),
            Some(CardButton::Wikipedia) => return self.open_link(Target::Wikipedia),
            Some(CardButton::Speak) => return self.speak(),
            Some(CardButton::Scan) => return self.scan(),
            Some(CardButton::Pin) | None => {}
        }
        if let Some(target) = self
            .card
            .popup
            .as_ref()
            .and_then(|p| p.link_at(x, y))
            .cloned()
        {
            self.open_link(target);
        } else if self.picking().is_some() {
            // A click away from the list shuts it.
            self.shut_picker();
        }
    }

    fn on_command(&mut self, command: Command) {
        match command {
            Command::Update => self.start_update(),
            Command::Autostart => {
                autostart::set(!autostart::is_enabled());
                self.refresh_settings();
                self.refresh_intro();
            }
            Command::Settings => self.open_settings(),
            Command::Reload => {
                match config::load() {
                    Ok((config, _)) => self.config = config,
                    Err(e) => return self.tray.notify(tr().settings_not_reloaded, &e),
                }
                self.cache.clear();
                self.articles.clear();
                self.apply_zoom();
                i18n::set(self.config.ui_language);
                let _ = jumplist::set();
                ui::set_motion(self.config.animated());
                // Each shortcut that can't be had says so, and that's not
                // to be covered over by saying all went well.
                let hotkeys_ok = self.register_hotkeys();
                self.schedule_update_check(updating::FIRST_CHECK_MS);
                self.refresh_settings();
                self.refresh_intro();
                // The theme may have changed, and the language the cards'
                // tooltips and the tray's are in.
                self.on_colors_changed();
                self.relanguage_cards();
                self.sync_tip();
                if let Some(e) = self.load_dictionaries() {
                    self.tray.notify(tr().dictionary_not_loaded, &e);
                } else if hotkeys_ok {
                    self.tray.notify(
                        tr().settings_reloaded,
                        &fill(
                            tr().settings_reloaded_detail,
                            &[("hotkey", &self.config.hotkey(Shortcut::Lookup))],
                        ),
                    );
                }
            }
            Command::Quit => unsafe {
                self.remove_dismiss_hooks();
                PostQuitMessage(0);
            },
        }
    }
}

/// Why the shortcut couldn't be registered.
enum Unbound {
    Invalid(String),
    /// Another app has it.
    Taken,
    /// The other shortcut is the same keys.
    Clash,
}

/// Whether two shortcuts, as written, are the same keys.
fn same_keys(a: &str, b: &str) -> bool {
    matches!((hotkey::parse(a), hotkey::parse(b)), (Ok(a), Ok(b)) if a == b)
}

/// `anchor`, if a card can open next to it: some width, about a line tall,
/// on a screen.
fn usable_anchor(anchor: Option<RECT>) -> Option<RECT> {
    anchor.filter(|r| r.right > r.left && selection::is_line_sized(r))
}

/// How the settings say to read the selection, as `CAPTURE_*` flags.
fn capture_flags(config: &Config) -> isize {
    match config.selection {
        SelectionMode::Automatic => CAPTURE_UI_AUTOMATION,
        SelectionMode::Direct => CAPTURE_UI_AUTOMATION | CAPTURE_SKIP_CLIPBOARD,
        SelectionMode::Clipboard => 0,
    }
}

fn anchor_or_cursor(anchor: Option<RECT>) -> RECT {
    usable_anchor(anchor).unwrap_or_else(|| {
        let pt = win::cursor_pos();
        // Leave room for the pointer itself.
        RECT {
            left: pt.x,
            top: pt.y - 4,
            right: pt.x + 1,
            bottom: pt.y + 18,
        }
    })
}

/// `anchor`, or else the middle of the screen `window` is on, for a card
/// zoomed to `zoom`.
fn anchor_or_centre(anchor: Option<RECT>, window: HWND, zoom: f32) -> RECT {
    usable_anchor(anchor).unwrap_or_else(|| {
        let mut r = RECT::default();
        let near = if unsafe { GetWindowRect(window, &mut r) }.is_ok() {
            win::centre(r)
        } else {
            win::cursor_pos()
        };
        popup::centred_anchor(near, zoom)
    })
}

fn open_config_file() {
    let path = HSTRING::from(config::path().as_os_str());
    // No app is set for .json files: Notepad always is.
    if !win::shell_open(&path) {
        win::shell_run(&HSTRING::from("notepad.exe"), &path);
    }
}

fn trim_working_set() {
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn same_keys_reads_shortcuts_as_keys() {
        assert!(same_keys("Ctrl+Alt+D", "Ctrl+Alt+D"));
        assert!(same_keys("ctrl+alt+d", "Alt + Ctrl + D"));
        assert!(!same_keys("Ctrl+Alt+D", "Ctrl+Alt+E"));
        assert!(!same_keys("Ctrl+Alt+D", "Ctrl+Shift+D"));
        // Nonsense is no shortcut, so it clashes with nothing, itself included.
        assert!(!same_keys("Ctrl+Foo", "Ctrl+Foo"));
        assert!(!same_keys("", ""));
        assert!(!same_keys("Ctrl+Alt+D", "Ctrl+Alt+Foo"));
    }

    #[test]
    fn usable_anchor_wants_a_line_on_a_screen() {
        assert_eq!(usable_anchor(None), None);
        // No width, or less.
        assert_eq!(usable_anchor(Some(rect(10, 10, 10, 30))), None);
        assert_eq!(usable_anchor(Some(rect(20, 10, 10, 30))), None);
        // No height, or far too much.
        assert_eq!(usable_anchor(Some(rect(10, 10, 50, 10))), None);
        assert_eq!(usable_anchor(Some(rect(10, 0, 50, 100_000))), None);
        // Line sized, but nowhere near a screen.
        let far = rect(i32::MIN, i32::MIN, i32::MIN + 40, i32::MIN + 20);
        assert_eq!(usable_anchor(Some(far)), None);
    }

    #[test]
    fn usable_anchor_keeps_a_line_on_the_primary_screen() {
        // The primary monitor's top left corner is always (0, 0).
        let line = rect(0, 0, 40, 18);
        let on_screen = unsafe { GetSystemMetrics(SM_CMONITORS) } > 0;
        if on_screen {
            assert_eq!(usable_anchor(Some(line)), Some(line));
        }
    }

    #[test]
    fn capture_flags_follow_the_selection_setting() {
        let mut config = Config::default();
        config.selection = SelectionMode::Automatic;
        assert_eq!(capture_flags(&config), CAPTURE_UI_AUTOMATION);
        config.selection = SelectionMode::Direct;
        assert_eq!(
            capture_flags(&config),
            CAPTURE_UI_AUTOMATION | CAPTURE_SKIP_CLIPBOARD
        );
        config.selection = SelectionMode::Clipboard;
        assert_eq!(capture_flags(&config), 0);
    }
}
