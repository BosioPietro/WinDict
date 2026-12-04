//! Safe wrappers for the Win32 calls several parts of the app make, so
//! they're written, and their errors handled, in one place.

use std::path::PathBuf;

use windows::core::{w, Result, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject, ScreenToClient, SetWindowRgn};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{RegGetValueW, HKEY, RRF_RT_REG_DWORD, RRF_RT_REG_SZ};
use windows::Win32::System::SystemInformation::{GetSystemWindowsDirectoryW, GetTickCount64};
use windows::Win32::UI::Accessibility::{
    SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK, WINEVENTPROC,
};
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, ICC_WIN95_CLASSES, INITCOMMONCONTROLSEX, TOOLTIPS_CLASSW, TTF_SUBCLASS,
    TTM_ADDTOOLW, TTM_NEWTOOLRECTW, TTM_POP, TTM_UPDATETIPTEXTW, TTS_ALWAYSTIP, TTS_NOPREFIX,
    TTTOOLINFOW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, TrackMouseEvent, UnregisterHotKey, HOT_KEY_MODIFIERS, TME_LEAVE,
    TRACKMOUSEEVENT,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetClassNameW, GetCursorPos, GetWindowLongPtrW, KillTimer,
    SendMessageW, SetTimer, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, SetWindowsHookExW,
    ShowWindow, UnhookWindowsHookEx, CW_USEDEFAULT, GWL_EXSTYLE, GWL_STYLE, HHOOK, HOOKPROC,
    HTCAPTION, HTCLIENT, HWND_MESSAGE, HWND_TOPMOST, SPI_SETHIGHCONTRAST, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNORMAL,
    WINDOWS_HOOK_ID, WINDOW_EX_STYLE, WINDOW_STYLE, WINEVENT_OUTOFCONTEXT,
    WM_DWMCOLORIZATIONCOLORCHANGED, WM_SETTINGCHANGE, WM_SYSCOLORCHANGE, WS_EX_APPWINDOW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_SYSMENU,
};

/// A window of ours, destroyed when dropped.
pub struct Window(HWND);

impl Window {
    /// Creates a hidden window of `class`, which this module registered.
    pub fn create(
        class: PCWSTR,
        title: PCWSTR,
        ex_style: WINDOW_EX_STYLE,
        style: WINDOW_STYLE,
    ) -> Result<Window> {
        Self::create_in(None, class, title, ex_style, style)
    }

    /// Creates a window of `class` that only gets messages: it's never
    /// shown, nor listed among the others.
    pub fn message_only(class: PCWSTR, title: PCWSTR) -> Result<Window> {
        Self::create_in(
            Some(HWND_MESSAGE),
            class,
            title,
            WINDOW_EX_STYLE::default(),
            WINDOW_STYLE::default(),
        )
    }

    fn create_in(
        parent: Option<HWND>,
        class: PCWSTR,
        title: PCWSTR,
        ex_style: WINDOW_EX_STYLE,
        style: WINDOW_STYLE,
    ) -> Result<Window> {
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                class,
                title,
                style,
                0,
                0,
                0,
                0,
                parent,
                None,
                Some(instance()),
                None,
            )
        }?;
        Ok(Window(hwnd))
    }

    pub fn hwnd(&self) -> HWND {
        self.0
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

/// A hook procedure of ours, unhooked when dropped.
pub struct Hook(HHOOK);

impl Hook {
    /// Hooks `proc` in as a low-level hook of `kind` (WH_MOUSE_LL or
    /// WH_KEYBOARD_LL), called on this thread for input anywhere.
    pub fn low_level(kind: WINDOWS_HOOK_ID, proc: HOOKPROC) -> Option<Hook> {
        unsafe { SetWindowsHookExW(kind, proc, None, 0) }
            .ok()
            .map(Hook)
    }
}

impl Drop for Hook {
    fn drop(&mut self) {
        unsafe {
            let _ = UnhookWindowsHookEx(self.0);
        }
    }
}

/// A WinEvent hook of ours, unhooked when dropped.
pub struct EventHook(HWINEVENTHOOK);

impl EventHook {
    /// Has `proc` called on this thread whenever `event` happens anywhere.
    pub fn new(event: u32, proc: WINEVENTPROC) -> Option<EventHook> {
        let hook =
            unsafe { SetWinEventHook(event, event, None, proc, 0, 0, WINEVENT_OUTOFCONTEXT) };
        (!hook.is_invalid()).then_some(EventHook(hook))
    }
}

impl Drop for EventHook {
    fn drop(&mut self) {
        unsafe {
            let _ = UnhookWinEvent(self.0);
        }
    }
}

/// Has `hwnd` sent WM_HOTKEY with `id` whenever `vk` is pressed with
/// `modifiers`, whichever app has the keyboard. Fails if another app, or
/// Windows, has that combination already.
pub fn register_hotkey(hwnd: HWND, id: i32, modifiers: HOT_KEY_MODIFIERS, vk: u32) -> Result<()> {
    unsafe { RegisterHotKey(Some(hwnd), id, modifiers, vk) }
}

/// Gives the combination registered as `id` back to the app with the keyboard.
pub fn unregister_hotkey(hwnd: HWND, id: i32) {
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), id);
    }
}

/// Sends `hwnd` WM_TIMER with `id` in `ms`, and every `ms` after until
/// it's killed. Setting it again starts it over.
pub fn set_timer(hwnd: HWND, id: usize, ms: u32) {
    unsafe {
        SetTimer(Some(hwnd), id, ms, None);
    }
}

/// This executable, which its icon, its window classes and its other
/// resources are looked up in.
pub fn instance() -> HINSTANCE {
    let module = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
    HINSTANCE(module.0)
}

/// The number `name` holds under `key` in `hive`, if it's there and is one.
pub fn reg_dword(hive: HKEY, key: PCWSTR, name: PCWSTR) -> Option<u32> {
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    unsafe {
        RegGetValueW(
            hive,
            key,
            name,
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
        .ok()
        .ok()?;
    }
    Some(value)
}

/// The string `name` holds under `key` in `hive`, if it's there and is one.
pub fn reg_string(hive: HKEY, key: PCWSTR, name: PCWSTR) -> Option<String> {
    unsafe {
        let mut size = 0u32;
        RegGetValueW(hive, key, name, RRF_RT_REG_SZ, None, None, Some(&mut size))
            .ok()
            .ok()?;
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        RegGetValueW(
            hive,
            key,
            name,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
        .ok()
        .ok()?;
        buf.truncate(size as usize / 2);
        while buf.last() == Some(&0) {
            buf.pop();
        }
        Some(String::from_utf16_lossy(&buf))
    }
}

/// The middle of `r`.
pub fn centre(r: RECT) -> POINT {
    POINT {
        x: (r.left + r.right) / 2,
        y: (r.top + r.bottom) / 2,
    }
}

/// The screen point (`x`, `y`) in `hwnd`'s client coordinates.
pub fn client_point(hwnd: HWND, x: i32, y: i32) -> (i32, i32) {
    let mut pt = POINT { x, y };
    unsafe {
        let _ = ScreenToClient(hwnd, &mut pt);
    }
    (pt.x, pt.y)
}

/// Stops `hwnd`'s timer `id`, if it's running.
pub fn kill_timer(hwnd: HWND, id: usize) {
    unsafe {
        let _ = KillTimer(Some(hwnd), id);
    }
}

/// Limits where `hwnd` can be clicked, and drawn, to `rect`, in window
/// pixels; `redraw` repaints it straight away.
pub fn set_region(hwnd: HWND, rect: RECT, redraw: bool) {
    unsafe {
        let region = CreateRectRgn(rect.left, rect.top, rect.right, rect.bottom);
        // No region would make the whole window clickable instead.
        if region.is_invalid() {
            return;
        }
        // The window owns the region once it's set; until then, we do.
        if SetWindowRgn(hwnd, Some(region), redraw) == 0 {
            let _ = DeleteObject(region.into());
        }
    }
}

/// A system tooltip showing `text` over an area of `owner`, initially empty.
/// `tool` tells it apart from the owner's other tooltips. The owner destroys
/// it along with itself.
pub fn create_tooltip(owner: HWND, text: &str, tool: usize) -> Option<HWND> {
    unsafe {
        let controls = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_WIN95_CLASSES,
        };
        let _ = InitCommonControlsEx(&controls);
        // Always: the card never becomes the active window.
        let tooltip = CreateWindowExW(
            WS_EX_TOPMOST,
            TOOLTIPS_CLASSW,
            None,
            WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX),
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            Some(owner),
            None,
            None,
            None,
        )
        .ok()?;
        // The tooltip keeps its own copy.
        let mut wide = wide(text);
        let info = TTTOOLINFOW {
            // Watches the owner's mouse messages itself.
            uFlags: TTF_SUBCLASS,
            lpszText: PWSTR(wide.as_mut_ptr()),
            ..tool_info(owner, tool)
        };
        SendMessageW(
            tooltip,
            TTM_ADDTOOLW,
            None,
            Some(LPARAM(&info as *const _ as isize)),
        );
        Some(tooltip)
    }
}

/// What names `owner`'s `tool` to its tooltip, for the rest to be filled in.
fn tool_info(owner: HWND, tool: usize) -> TTTOOLINFOW {
    TTTOOLINFOW {
        cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32,
        hwnd: owner,
        uId: tool,
        ..Default::default()
    }
}

/// `text` as Windows takes it: UTF-16, ending in a NUL.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// Moves the area of `owner` that `tooltip`'s `tool` shows over to `rect`,
/// in client pixels. An empty one hides it.
pub fn set_tooltip_rect(tooltip: HWND, owner: HWND, tool: usize, rect: RECT) {
    let info = TTTOOLINFOW {
        rect,
        ..tool_info(owner, tool)
    };
    unsafe {
        SendMessageW(
            tooltip,
            TTM_NEWTOOLRECTW,
            None,
            Some(LPARAM(&info as *const _ as isize)),
        );
        if rect.right <= rect.left {
            SendMessageW(tooltip, TTM_POP, None, None);
        }
    }
}

/// Changes what `tooltip` says over `owner`'s `tool`.
pub fn set_tooltip_text(tooltip: HWND, owner: HWND, tool: usize, text: &str) {
    // The tooltip keeps its own copy.
    let mut wide = wide(text);
    let info = TTTOOLINFOW {
        lpszText: PWSTR(wide.as_mut_ptr()),
        ..tool_info(owner, tool)
    };
    unsafe {
        SendMessageW(
            tooltip,
            TTM_UPDATETIPTEXTW,
            None,
            Some(LPARAM(&info as *const _ as isize)),
        );
    }
}

/// Turns a flyout, which is never activated and has no taskbar button,
/// into a window of its own that has both, still above everything, or
/// back. It's hidden and shown again meanwhile, as that's when the taskbar
/// looks at it.
pub fn set_standalone(hwnd: HWND, standalone: bool) {
    let flyout = (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) as isize;
    let own = WS_EX_APPWINDOW.0 as isize;
    // A system menu, for Close on the taskbar and Alt+Space.
    let menu = WS_SYSMENU.0 as isize;
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let (ex, style) = if standalone {
            (ex & !flyout | own, style | menu)
        } else {
            (ex & !own | flyout, style & !menu)
        };
        let _ = ShowWindow(hwnd, SW_HIDE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex);
        SetWindowLongPtrW(hwnd, GWL_STYLE, style);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_SHOWWINDOW,
        );
    }
}

/// Whether `hwnd` is activated when clicked, as a flyout isn't.
pub fn activates(hwnd: HWND) -> bool {
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    ex & WS_EX_NOACTIVATE.0 as isize == 0
}

/// Sets the title the taskbar shows for `hwnd`.
pub fn set_title(hwnd: HWND, title: &str) {
    unsafe {
        let _ = SetWindowTextW(hwnd, &HSTRING::from(title));
    }
}

/// Milliseconds since Windows started.
pub fn now_ms() -> u64 {
    unsafe { GetTickCount64() }
}

/// Windows' own folder, from Windows itself: %SystemRoot% is the user's to
/// change, and so no ground for what runs elevated.
pub fn windows_dir() -> PathBuf {
    let mut buffer = [0u16; 260];
    let len = unsafe { GetSystemWindowsDirectoryW(Some(&mut buffer)) } as usize;
    if len == 0 || len > buffer.len() {
        return PathBuf::from("C:\\Windows");
    }
    PathBuf::from(String::from_utf16_lossy(&buffer[..len]))
}

/// Makes a new folder, named `prefix` and a number no one can guess, in
/// Windows' own temporary folder, that only administrators and the system
/// can open: what runs elevated from it can't be swapped first. The user's
/// %TEMP% won't do, as any app of theirs can write there.
pub fn admin_temp_dir(prefix: &str) -> std::io::Result<PathBuf> {
    let temp = windows_dir().join("Temp");
    let mut error = None;
    for _ in 0..8 {
        let folder = temp.join(format!("{prefix}-{:016x}", random()));
        match private_dir(&folder) {
            Ok(()) => return Ok(folder),
            // Taken, maybe on purpose: a folder made by someone else could
            // let them in, so it's never used.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => error = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(error.unwrap_or_else(|| std::io::ErrorKind::AlreadyExists.into()))
}

/// Creates the folder `path`, which mustn't exist, that only administrators
/// and the system can open, whatever the folder it's in allows.
fn private_dir(path: &std::path::Path) -> std::io::Result<()> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::Win32::Storage::FileSystem::CreateDirectoryW;
    unsafe {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // Protected (nothing inherited): full control for the system and
        // administrators, and no one else.
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let created = CreateDirectoryW(&HSTRING::from(path.as_os_str()), Some(&attributes));
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        created.map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF))
    }
}

/// A number no one can guess ahead of time, for a folder's name.
fn random() -> u64 {
    use std::hash::{BuildHasher, RandomState};
    RandomState::new().hash_one(std::process::id())
}

/// The pointer's position, in screen pixels.
pub fn cursor_pos() -> POINT {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    pt
}

/// The point a mouse message carries in its `lparam`.
pub fn lparam_point(lparam: LPARAM) -> (i32, i32) {
    (lparam.0 as i16 as i32, (lparam.0 >> 16) as i16 as i32)
}

/// Answers WM_NCHITTEST on `hwnd`: `hit`, what Windows found, unless it's
/// the client area and `caption_at` says the point, in client pixels,
/// drags the window.
pub fn caption_hit(
    hwnd: HWND,
    lparam: LPARAM,
    hit: LRESULT,
    caption_at: impl FnOnce(i32, i32) -> bool,
) -> LRESULT {
    let (x, y) = lparam_point(lparam);
    let mut pt = POINT { x, y };
    let caption = hit.0 == HTCLIENT as isize
        && unsafe { ScreenToClient(hwnd, &mut pt).as_bool() }
        && caption_at(pt.x, pt.y);
    if caption {
        LRESULT(HTCAPTION as isize)
    } else {
        hit
    }
}

/// Whether a message to a top-level window says the colors changed: light
/// or dark mode, the accent color, or a contrast theme.
pub fn colors_changed(msg: u32, wparam: WPARAM, lparam: LPARAM) -> bool {
    match msg {
        WM_DWMCOLORIZATIONCOLORCHANGED | WM_SYSCOLORCHANGE => true,
        WM_SETTINGCHANGE => {
            wparam.0 == SPI_SETHIGHCONTRAST.0 as usize
                || (lparam.0 != 0
                    && unsafe { PCWSTR(lparam.0 as *const u16).to_string() }
                        .is_ok_and(|area| area == "ImmersiveColorSet"))
        }
        _ => false,
    }
}

/// Asks for WM_MOUSELEAVE once the pointer leaves `hwnd`.
pub fn track_mouse_leave(hwnd: HWND) {
    let mut track = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    unsafe {
        let _ = TrackMouseEvent(&mut track);
    }
}

/// The name of `hwnd`'s window class.
pub fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..len])
}

/// Opens `target` (a URL or a file) as the shell would, or runs `program`
/// with `parameters`. Returns whether it started.
fn shell_execute(program: &HSTRING, parameters: Option<&HSTRING>) -> bool {
    let parameters = parameters.map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr()));
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            program,
            parameters,
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // Anything above 32 is success.
    result.0 as isize > 32
}

/// Opens `target`, a URL or a file, in the app the user has for it.
pub fn shell_open(target: &HSTRING) -> bool {
    shell_execute(target, None)
}

/// Runs `program` on `argument`.
pub fn shell_run(program: &HSTRING, argument: &HSTRING) -> bool {
    shell_execute(program, Some(argument))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_signed_points() {
        let pack = |x: i16, y: i16| LPARAM(((y as u16 as isize) << 16) | x as u16 as isize);
        assert_eq!(lparam_point(pack(10, 20)), (10, 20));
        // On a monitor left of or above the main one.
        assert_eq!(lparam_point(pack(-5, -300)), (-5, -300));
    }
}
