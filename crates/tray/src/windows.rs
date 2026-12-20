//! Win32 notification-area watcher built strictly on `windows-sys`.
//!
//! - Single-instance guard via the `Local\LoupeTray` named mutex.
//! - Hidden top-level message window receiving Explorer's `TaskbarCreated` broadcast.
//! - State icons matching the Omarchy bar widget (dim idle, lit running with count,
//!   alert crimson needs-you with count, full-strength warning triangle when T3 is
//!   unreachable), loaded from shipped `.ico` files with compiled-in fallback (never
//!   Windows' generic `IDI_APPLICATION`).
//! - Left-click opens the card (needs-you first, then running, `"Open the dashboard"`,
//!   and `"Quit Loupe tray"`). Right-click opens the dashboard straight away. Hover
//!   shows the one-line summary.
//! - Fires `"Needs you"` notifications only when a thread *starts* needing you,
//!   suppressing startup backlog, respecting Focus Assist (`NIIF_RESPECT_QUIET_TIME`),
//!   and honoring `--calm` as the off switch.
use crate::{
    CardModel, CardState, OPEN_DASHBOARD_LABEL, QUIT_TRAY_LABEL, TrayConfig, TrayStatus,
    escape_menu_text,
    icons::{self, TrayVisual},
};
use loupe_core::{
    clock, integration, live,
    notify::{NOTIFICATION_TITLE, NeedsYouTracker, Notice},
    terminal,
};
use std::{
    cell::RefCell,
    collections::VecDeque,
    ffi::OsString,
    io,
    os::windows::{ffi::OsStrExt, process::CommandExt},
    path::{Path, PathBuf},
    ptr,
    sync::OnceLock,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, ERROR_CLASS_ALREADY_EXISTS, GetLastError, HANDLE, HWND,
        LPARAM, LRESULT, POINT, WPARAM,
    },
    System::{LibraryLoader::GetModuleHandleW, Threading::CreateMutexW},
    UI::{
        Shell::{
            NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_REALTIME, NIF_SHOWTIP, NIF_TIP, NIIF_INFO,
            NIIF_RESPECT_QUIET_TIME, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION,
            NIN_BALLOONHIDE, NIN_BALLOONTIMEOUT, NIN_BALLOONUSERCLICK, NIN_SELECT,
            NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
        },
        WindowsAndMessaging::{
            AppendMenuW, CreateIconFromResourceEx, CreatePopupMenu, CreateWindowExW,
            DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW,
            GetCursorPos, GetMessageW, GetSystemMetrics, HICON, HMENU, IMAGE_ICON, LR_DEFAULTCOLOR,
            LR_LOADFROMFILE, LoadImageW, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG, PostMessageW,
            RegisterClassW, RegisterWindowMessageW, SM_CXSMICON, SetForegroundWindow,
            TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
            TrackPopupMenu, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WNDCLASSW,
        },
    },
};

const WM_TRAY: u32 = WM_APP + 1;
const WM_UPDATES: u32 = WM_APP + 2;
const WM_SHELL_WAKE: u32 = WM_APP + 3;
/// `NIN_KEYSELECT` from `shellapi.h` (`WM_USER + 1 = 0x0401`), omitted from `windows-sys` 0.61.
const NIN_KEYSELECT: u32 = NIN_SELECT + 1;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const ICON_RESOURCE_VERSION: u32 = 0x0003_0000;
const NOTIFICATION_TIMEOUT: Duration = Duration::from_secs(45);

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn write_wide<T: AsRef<[u16]>>(dest: &mut [u16], text: T) {
    dest.fill(0);
    let text = text.as_ref();
    let mut len = text.len().min(dest.len() - 1);
    if len > 0 && (0xd800..=0xdbff).contains(&text[len - 1]) {
        len -= 1;
    }
    dest[..len].copy_from_slice(&text[..len]);
}

#[derive(Debug, PartialEq, Eq)]
enum ShellEvent {
    Close,
    OpenCard,
    OpenDashboard,
    NoticeHidden,
    NoticeClicked,
    TaskbarCreated,
}

static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();
thread_local! {
    static SHELL_EVENTS: RefCell<VecDeque<ShellEvent>> = const { RefCell::new(VecDeque::new()) };
}

fn push_shell_event(hwnd: HWND, event: ShellEvent) {
    SHELL_EVENTS.with(|events| events.borrow_mut().push_back(event));
    if !hwnd.is_null() {
        unsafe {
            PostMessageW(hwnd, WM_SHELL_WAKE, 0, 0);
        }
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_CLOSE {
        push_shell_event(hwnd, ShellEvent::Close);
        return 0;
    }
    if TASKBAR_CREATED.get().is_some_and(|&id| id != 0 && message == id) {
        push_shell_event(hwnd, ShellEvent::TaskbarCreated);
        return 0;
    }
    if message == WM_TRAY {
        // Under NOTIFYICON_VERSION_4, the low word of lParam carries the notification event.
        match (lparam as usize & 0xffff) as u32 {
            NIN_SELECT | NIN_KEYSELECT => push_shell_event(hwnd, ShellEvent::OpenCard),
            WM_CONTEXTMENU => push_shell_event(hwnd, ShellEvent::OpenDashboard),
            NIN_BALLOONHIDE | NIN_BALLOONTIMEOUT => push_shell_event(hwnd, ShellEvent::NoticeHidden),
            NIN_BALLOONUSERCLICK => push_shell_event(hwnd, ShellEvent::NoticeClicked),
            _ => {}
        }
        return 0;
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

/// Process-wide single-instance guard (`Local\LoupeTray`).
struct InstanceGuard(HANDLE);

impl InstanceGuard {
    fn acquire() -> io::Result<Option<Self>> {
        let name = wide(r"Local\LoupeTray");
        let handle = unsafe { CreateMutexW(ptr::null(), 0, name.as_ptr()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe {
                CloseHandle(handle);
            }
            return Ok(None);
        }
        Ok(Some(Self(handle)))
    }
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

/// Hidden top-level window owning the tray icon and receiving Explorer broadcasts.
struct Window(HWND);

impl Window {
    fn new() -> io::Result<Self> {
        let taskbar_msg = wide("TaskbarCreated");
        let _ = TASKBAR_CREATED.set(unsafe { RegisterWindowMessageW(taskbar_msg.as_ptr()) });

        let instance = unsafe { GetModuleHandleW(ptr::null()) };
        let class_name = wide("LoupeTrayWindow");
        let class = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(window_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: ptr::null_mut(),
            hCursor: ptr::null_mut(),
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: class_name.as_ptr(),
        };
        if unsafe { RegisterClassW(&class) } == 0 {
            let err = unsafe { GetLastError() };
            if err != ERROR_CLASS_ALREADY_EXISTS {
                return Err(io::Error::from_raw_os_error(err as i32));
            }
        }
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                class_name.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                instance,
                ptr::null(),
            )
        };
        if hwnd.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(hwnd))
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0);
        }
    }
}

fn taskbar_icon_px() -> u32 {
    let raw = unsafe { GetSystemMetrics(SM_CXSMICON) };
    if raw > 0 { (raw as u32).clamp(16, 64) } else { 16 }
}

fn load_ico_from_disk(path: &Path, size: u32) -> HICON {
    let wide_path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        LoadImageW(
            ptr::null_mut(),
            wide_path.as_ptr(),
            IMAGE_ICON,
            size as i32,
            size as i32,
            LR_LOADFROMFILE,
        ) as HICON
    }
}

fn create_icon_from_resource(entry: &[u8], size: u32) -> HICON {
    unsafe {
        CreateIconFromResourceEx(
            entry.as_ptr(),
            entry.len() as u32,
            1,
            ICON_RESOURCE_VERSION,
            size as i32,
            size as i32,
            LR_DEFAULTCOLOR,
        )
    }
}

fn build_hicon(exe_dir: Option<&Path>, visual: TrayVisual, size: u32) -> io::Result<HICON> {
    // Active states (Running / NeedsYou) render the live count directly at the taskbar's icon size.
    if let Some(dib) = icons::render_count_dib(visual, size) {
        let icon = create_icon_from_resource(&dib, size);
        if !icon.is_null() {
            return Ok(icon);
        }
    }
    // Load the installed `.ico` beside `loupe-tray.exe` when present.
    if let Some(path) = icons::find_icon_file(exe_dir, visual.file_name()) {
        let icon = load_ico_from_disk(&path, size);
        if !icon.is_null() {
            return Ok(icon);
        }
    }
    // Fall back to the compiled-in `.ico` bytes (never Windows' generic IDI_APPLICATION).
    if let Some(entry) = icons::extract_ico_entry(visual.embedded_ico(), size) {
        let icon = create_icon_from_resource(entry, size);
        if !icon.is_null() {
            return Ok(icon);
        }
    }
    Err(io::Error::other(format!(
        "Windows could not create the Loupe tray icon for {visual:?}"
    )))
}

struct TrayIcon {
    data: NOTIFYICONDATAW,
    exe_dir: Option<PathBuf>,
    visual: TrayVisual,
    icon_px: u32,
}

impl TrayIcon {
    fn new(window: &Window, exe_dir: Option<PathBuf>) -> io::Result<Self> {
        let icon_px = taskbar_icon_px();
        let visual = TrayVisual::Idle;
        let hicon = build_hicon(exe_dir.as_deref(), visual, icon_px)?;

        let mut data: NOTIFYICONDATAW = Default::default();
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = window.0;
        data.uID = 1;
        data.uCallbackMessage = WM_TRAY;
        data.hIcon = hicon;
        write_wide(&mut data.szTip, wide("Loupe · starting"));

        let mut tray = Self {
            data,
            exe_dir,
            visual,
            icon_px,
        };
        if let Err(err) = tray.add() {
            unsafe {
                DestroyIcon(tray.data.hIcon);
            }
            tray.data.hIcon = ptr::null_mut();
            return Err(err);
        }
        Ok(tray)
    }

    fn add(&mut self) -> io::Result<()> {
        self.data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
        if unsafe { Shell_NotifyIconW(NIM_ADD, &self.data) } == 0 {
            return Err(io::Error::other(
                "Windows could not add the Loupe tray icon",
            ));
        }
        self.data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        if unsafe { Shell_NotifyIconW(NIM_SETVERSION, &self.data) } == 0 {
            return Err(io::Error::other(
                "Windows could not configure the Loupe tray icon",
            ));
        }
        Ok(())
    }

    fn set_visual(&mut self, visual: TrayVisual) {
        let icon_px = taskbar_icon_px();
        if visual == self.visual && icon_px == self.icon_px {
            return;
        }
        if let Ok(next_icon) = build_hicon(self.exe_dir.as_deref(), visual, icon_px) {
            let old = self.data.hIcon;
            self.data.hIcon = next_icon;
            self.data.uFlags = NIF_ICON;
            unsafe {
                Shell_NotifyIconW(NIM_MODIFY, &self.data);
                if !old.is_null() {
                    DestroyIcon(old);
                }
            }
            self.visual = visual;
            self.icon_px = icon_px;
        }
    }

    fn set_tooltip(&mut self, text: &str) {
        let old = self.data.szTip;
        write_wide(&mut self.data.szTip, wide(text));
        if old != self.data.szTip {
            self.data.uFlags = NIF_TIP | NIF_SHOWTIP;
            unsafe {
                Shell_NotifyIconW(NIM_MODIFY, &self.data);
            }
        }
    }

    fn notify(&mut self, notice: &Notice) -> bool {
        write_wide(&mut self.data.szInfoTitle, wide(NOTIFICATION_TITLE));
        write_wide(&mut self.data.szInfo, wide(&notice.thread_title));
        self.data.uFlags = NIF_INFO | NIF_REALTIME;
        self.data.dwInfoFlags = NIIF_INFO | NIIF_RESPECT_QUIET_TIME;
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &self.data) != 0 }
    }

    fn dismiss(&mut self) {
        self.data.szInfo.fill(0);
        self.data.uFlags = NIF_INFO;
        unsafe {
            Shell_NotifyIconW(NIM_MODIFY, &self.data);
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        unsafe {
            Shell_NotifyIconW(NIM_DELETE, &self.data);
            if !self.data.hIcon.is_null() {
                DestroyIcon(self.data.hIcon);
            }
        }
    }
}

/// Launch the interactive Loupe dashboard window.
///
/// Prefers the sibling `loupe-launch.ps1` written by `install.ps1` (passing arguments via
/// `LOUPE_ARG_COUNT` and `LOUPE_ARG_0..N`, the contract `loupe-launch.ps1` expects), and
/// falls back to Windows Terminal or the sibling `loupe-term.exe` when running uninstalled.
fn open_dashboard(exe_dir: Option<&Path>, explicit_db: Option<&Path>) {
    let mut args: Vec<OsString> = Vec::new();
    if let Some(db) = explicit_db {
        args.push(OsString::from("--db"));
        args.push(db.as_os_str().to_owned());
    }

    if let Some(dir) = exe_dir {
        let launcher = dir.join("loupe-launch.ps1");
        if launcher.is_file() {
            let mut cmd = std::process::Command::new("powershell.exe");
            cmd.creation_flags(CREATE_NO_WINDOW)
                .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(&launcher);
            // `loupe-launch.ps1` reconstructs arguments from LOUPE_ARG_COUNT / LOUPE_ARG_i,
            // each prefixed with `x` so leading dashes or empty values survive cmd.exe.
            let mut forwarded = Vec::with_capacity(args.len() + 1);
            forwarded.push(OsString::from("--window"));
            forwarded.extend(args.iter().cloned());
            cmd.env("LOUPE_ARG_COUNT", forwarded.len().to_string());
            for (idx, val) in forwarded.iter().enumerate() {
                let mut encoded = OsString::from("x");
                encoded.push(val);
                cmd.env(format!("LOUPE_ARG_{idx}"), encoded);
            }
            if cmd.spawn().is_ok() {
                return;
            }
        }

        let term = dir.join("loupe-term.exe");
        if term.is_file() {
            let mut wt = std::process::Command::new("wt.exe");
            wt.args(["-w", "loupe", "new-tab", "--title", "Loupe"])
                .arg(&term)
                .args(&args);
            if wt.spawn().is_ok() {
                return;
            }
            let _ = std::process::Command::new(&term).args(&args).spawn();
            return;
        }
    }

    let mut wt = std::process::Command::new("wt.exe");
    wt.args(["-w", "loupe", "new-tab", "--title", "Loupe", "loupe"])
        .args(&args);
    let _ = wt.spawn();
}

enum CardAction {
    OpenDashboard,
    OpenLink(String),
    Quit,
}

fn append_menu_item(menu: HMENU, id: usize, flags: u32, label: &str) {
    let text = wide(label);
    let ptr = if flags & MF_SEPARATOR != 0 {
        ptr::null()
    } else {
        text.as_ptr()
    };
    unsafe {
        AppendMenuW(menu, flags, id, ptr);
    }
}

fn show_card(window: &Window, card: &CardModel) -> Option<CardAction> {
    let menu = unsafe { CreatePopupMenu() };
    if menu.is_null() {
        return None;
    }

    let mut actions: Vec<CardAction> = Vec::new();
    let mut add_action = |action: CardAction, label: &str| {
        actions.push(action);
        append_menu_item(menu, actions.len(), MF_STRING, label);
    };

    add_action(CardAction::OpenDashboard, OPEN_DASHBOARD_LABEL);
    append_menu_item(menu, 0, MF_SEPARATOR, "");

    match &card.state {
        CardState::Starting => {
            append_menu_item(
                menu,
                0,
                MF_GRAYED,
                "Waiting for the first report from T3...",
            );
        }
        CardState::Idle => {
            append_menu_item(menu, 0, MF_GRAYED, "No agents running");
        }
        CardState::Broken(reason) => {
            let summary = escape_menu_text(&terminal::fit(&terminal::clean(reason), 72));
            append_menu_item(menu, 0, MF_GRAYED, "Can't read T3");
            append_menu_item(menu, 0, MF_GRAYED, &summary);
            append_menu_item(menu, 0, MF_GRAYED, "Keeps trying on its own.");
        }
        CardState::Active => {
            if !card.needs_you.is_empty() {
                append_menu_item(
                    menu,
                    0,
                    MF_GRAYED,
                    &format!("NEEDS YOU  {}", card.total_waiting),
                );
                for row in &card.needs_you {
                    if let Some(link) = &row.link {
                        add_action(CardAction::OpenLink(link.clone()), &row.label);
                    } else {
                        append_menu_item(menu, 0, MF_GRAYED, &row.label);
                    }
                }
            }
            if !card.running.is_empty() {
                if !card.needs_you.is_empty() {
                    append_menu_item(menu, 0, MF_SEPARATOR, "");
                }
                append_menu_item(
                    menu,
                    0,
                    MF_GRAYED,
                    &format!("RUNNING  {}", card.total_running),
                );
                for row in &card.running {
                    if let Some(link) = &row.link {
                        add_action(CardAction::OpenLink(link.clone()), &row.label);
                    } else {
                        append_menu_item(menu, 0, MF_GRAYED, &row.label);
                    }
                }
            }
            if let Some(footer) = card.footer() {
                append_menu_item(menu, 0, MF_SEPARATOR, "");
                append_menu_item(menu, 0, MF_GRAYED, &escape_menu_text(&footer));
            }
        }
    }

    append_menu_item(menu, 0, MF_SEPARATOR, "");
    add_action(CardAction::Quit, QUIT_TRAY_LABEL);

    let mut point = POINT { x: 0, y: 0 };
    unsafe {
        GetCursorPos(&mut point);
        SetForegroundWindow(window.0);
    }
    let picked = unsafe {
        TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_BOTTOMALIGN,
            point.x,
            point.y,
            0,
            window.0,
            ptr::null(),
        )
    };
    unsafe {
        // Microsoft recommends posting a benign message after TrackPopupMenu on a tray icon
        // so subsequent menu activations dismiss cleanly.
        PostMessageW(window.0, 0, 0, 0);
        DestroyMenu(menu);
    }
    if picked <= 0 {
        return None;
    }
    actions.into_iter().nth((picked as usize) - 1)
}

/// Run the Windows notification-area watcher until the user quits or the session ends.
pub fn run(config: TrayConfig) -> io::Result<()> {
    let Some(_guard) = InstanceGuard::acquire()? else {
        // Another tray instance is already running for this session.
        return Ok(());
    };

    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));

    let window = Window::new()?;
    let mut icon = TrayIcon::new(&window, exe_dir.clone())?;

    let hwnd_raw = window.0 as isize;
    let watcher = live::spawn_status(&config.db_path, config.interval, move || unsafe {
        PostMessageW(hwnd_raw as HWND, WM_UPDATES, 0, 0);
    });

    let mut status = TrayStatus::Starting;
    let mut tracker = NeedsYouTracker::new();
    let mut queue: VecDeque<Notice> = VecDeque::new();
    let mut active_notice: Option<(Notice, Instant)> = None;

    let mut msg: MSG = unsafe { std::mem::zeroed() };
    'messages: while unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) } > 0 {
        unsafe {
            DispatchMessageW(&msg);
        }

        if let Some(poll_result) = watcher.take() {
            match poll_result {
                Ok(update) => {
                    let newly_waiting = tracker.update(&update.snapshot);
                    if !config.calm {
                        queue.extend(newly_waiting);
                    }
                    status = TrayStatus::Ready(update.snapshot);
                }
                Err(err) => {
                    // Keep tracker's known waiting set intact so transient read errors
                    // never re-notify threads that were already waiting.
                    status = TrayStatus::broken_from(&err);
                }
            }
            icon.set_visual(status.visual());
            icon.set_tooltip(&status.tooltip());
        }

        while let Some(event) = SHELL_EVENTS.with(|events| events.borrow_mut().pop_front()) {
            match event {
                ShellEvent::Close => break 'messages,
                ShellEvent::TaskbarCreated => {
                    icon.add()?;
                    active_notice = None;
                }
                ShellEvent::OpenDashboard => {
                    open_dashboard(exe_dir.as_deref(), config.explicit_db.as_deref());
                }
                ShellEvent::OpenCard => {
                    let local_env = if config.allow_open {
                        integration::environment_id(&config.db_path)
                    } else {
                        None
                    };
                    let card = status.card(clock::wall_now(), config.allow_open, local_env.as_deref());
                    match show_card(&window, &card) {
                        Some(CardAction::OpenDashboard) => {
                            open_dashboard(exe_dir.as_deref(), config.explicit_db.as_deref());
                        }
                        Some(CardAction::OpenLink(link)) => {
                            let _ = integration::open_link(&link);
                        }
                        Some(CardAction::Quit) => break 'messages,
                        None => {}
                    }
                }
                ShellEvent::NoticeHidden => active_notice = None,
                ShellEvent::NoticeClicked => {
                    if let Some((notice, _)) = active_notice.take()
                        && config.allow_open
                    {
                        let local_env = integration::environment_id(&config.db_path);
                        if let Some(link) = notice.link(local_env.as_deref()) {
                            let _ = integration::open_link(&link);
                        }
                    }
                }
            }
        }

        if active_notice
            .as_ref()
            .is_some_and(|(_, sent)| sent.elapsed() > NOTIFICATION_TIMEOUT)
        {
            icon.dismiss();
            active_notice = None;
        }
        if active_notice.is_none()
            && let Some(notice) = queue.pop_front()
            && icon.notify(&notice)
        {
            active_notice = Some((notice, Instant::now()));
        }
    }

    drop(watcher);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_callbacks_map_left_click_to_card_and_right_click_to_dashboard() {
        let callback = |event: u32| ((1usize << 16) | (event as usize)) as LPARAM;
        unsafe {
            window_proc(ptr::null_mut(), WM_TRAY, 0, callback(NIN_SELECT));
            window_proc(ptr::null_mut(), WM_TRAY, 0, callback(WM_CONTEXTMENU));
            window_proc(ptr::null_mut(), WM_TRAY, 0, callback(NIN_BALLOONUSERCLICK));
            window_proc(ptr::null_mut(), WM_TRAY, 0, callback(NIN_BALLOONTIMEOUT));
        }
        let events: Vec<ShellEvent> = SHELL_EVENTS.take().into_iter().collect();
        assert_eq!(
            events,
            vec![
                ShellEvent::OpenCard,
                ShellEvent::OpenDashboard,
                ShellEvent::NoticeClicked,
                ShellEvent::NoticeHidden,
            ]
        );
    }

    #[test]
    fn write_wide_never_splits_a_utf16_surrogate_pair() {
        let mut buf = [0u16; 4];
        let src: Vec<u16> = "ab🍞z".encode_utf16().collect();
        write_wide(&mut buf, &src);
        assert_eq!(buf, [b'a' as u16, b'b' as u16, 0, 0]);
    }

    #[test]
    fn builds_real_hicons_for_every_tray_state_without_generic_fallback() {
        for visual in [
            TrayVisual::Idle,
            TrayVisual::Running(1),
            TrayVisual::Running(14),
            TrayVisual::NeedsYou(2),
            TrayVisual::Broken,
        ] {
            let hicon = build_hicon(None, visual, 16)
                .unwrap_or_else(|e| panic!("failed to build icon for {visual:?}: {e}"));
            assert!(!hicon.is_null(), "icon handle must not be null for {visual:?}");
            unsafe {
                DestroyIcon(hicon);
            }
        }
    }
}
