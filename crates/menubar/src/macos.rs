//! macOS AppKit / UserNotifications runtime for `loupe-menubar` (`Loupe.app`).
//!
//! - Per-user single-instance guard via `flock(LOCK_EX | LOCK_NB)` on a mode `0600` lock
//!   file opened with `O_CLOEXEC | O_NOFOLLOW`.
//! - Live read-only watcher via `loupe_core::live::spawn_status`, waking the main thread
//!   via `dispatch_async(dispatch_get_main_queue(), ...)`.
//! - `UNUserNotificationCenter` notifications for newly-waiting threads only (Focus / Do Not
//!   Disturb respected, `--calm` / menu toggle off switch).
use crate::{
    MenubarConfig, MenubarController, MenuState, NOTIFICATIONS_LABEL, OPEN_DASHBOARD_LABEL,
    QUIT_LABEL, dashboard_command_script, find_dashboard_binary,
    icons::{self, MenubarVisual, POINT_SIZE},
};
use loupe_core::{clock, integration, live, notify::NOTIFICATION_TITLE, terminal};
use std::{
    cell::RefCell,
    ffi::{CStr, CString, c_char, c_void},
    fs,
    io,
    os::unix::{
        ffi::OsStrExt,
        fs::PermissionsExt,
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};

const ACTION_OPEN_DASHBOARD: i32 = 1;
const ACTION_TOGGLE_NOTIFICATIONS: i32 = 2;
const ACTION_QUIT: i32 = 3;

unsafe extern "C" {
    fn loupe_macos_run(initial_notifications_enabled: bool);
    fn loupe_macos_wake();
    fn loupe_macos_request_notification_auth();
    fn loupe_macos_set_status_item(
        rgba: *const u8,
        width: i32,
        height: i32,
        point_size: f64,
        is_template: bool,
        title_utf8: *const c_char,
        alert_color: bool,
        tooltip_utf8: *const c_char,
    );
    fn loupe_macos_menu_add_separator(menu_handle: *mut c_void);
    fn loupe_macos_menu_add_disabled(menu_handle: *mut c_void, text_utf8: *const c_char);
    fn loupe_macos_menu_add_header(
        menu_handle: *mut c_void,
        text_utf8: *const c_char,
        is_alert: bool,
    );
    fn loupe_macos_menu_add_agent(
        menu_handle: *mut c_void,
        title_utf8: *const c_char,
        meta_utf8: *const c_char,
        is_waiting: bool,
        link_utf8: *const c_char,
    );
    fn loupe_macos_menu_add_action(
        menu_handle: *mut c_void,
        title_utf8: *const c_char,
        tag: i32,
        checked_state: i32,
    );
    fn loupe_macos_notify(
        id_utf8: *const c_char,
        title_utf8: *const c_char,
        body_utf8: *const c_char,
        link_utf8: *const c_char,
    );
}

/// Process-wide single-instance guard backed by an advisory exclusive `flock`.
/// Released automatically by the kernel on clean exit or crash.
pub struct InstanceLock {
    fd: libc::c_int,
}

impl InstanceLock {
    /// Acquire the per-user menu bar lock in the user's temporary directory.
    /// Returns `Ok(None)` if another `loupe-menubar` instance already holds it.
    pub fn acquire_default() -> io::Result<Option<Self>> {
        // SAFETY: getuid() takes no arguments and cannot fail.
        let uid = unsafe { libc::getuid() };
        let path = std::env::temp_dir().join(format!("loupe-menubar-{uid}.lock"));
        Self::try_acquire(&path)
    }

    /// Acquire an exclusive non-blocking `flock` at `path`.
    pub fn try_acquire(path: &Path) -> io::Result<Option<Self>> {
        let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "lock path contains NUL byte")
        })?;
        // SAFETY: c_path is NUL-terminated; O_NOFOLLOW refuses symlinks and O_CLOEXEC
        // prevents launched child processes from holding the lock open.
        let fd = unsafe {
            libc::open(
                c_path.as_ptr(),
                libc::O_CREAT | libc::O_RDWR | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                0o600 as libc::c_uint,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fd is a valid open file descriptor.
        if unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let err = io::Error::last_os_error();
            unsafe {
                libc::close(fd);
            }
            if err.raw_os_error() == Some(libc::EWOULDBLOCK)
                || err.raw_os_error() == Some(libc::EAGAIN)
            {
                return Ok(None);
            }
            return Err(err);
        }
        Ok(Some(Self { fd }))
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        // SAFETY: self.fd was opened by try_acquire and is closed once here.
        unsafe {
            libc::close(self.fd);
        }
    }
}

struct Runtime {
    config: MenubarConfig,
    controller: MenubarController,
    watcher: Option<live::Handle>,
    last_visual: Option<MenubarVisual>,
    last_tooltip: String,
    notice_seq: u64,
    _lock: InstanceLock,
}

thread_local! {
    static RUNTIME: RefCell<Option<Runtime>> = const { RefCell::new(None) };
}

fn cstring_lossy(text: &str) -> CString {
    CString::new(text.replace('\0', "")).expect("NUL bytes stripped")
}

impl Runtime {
    fn new(config: MenubarConfig, lock: InstanceLock) -> Self {
        let calm = config.calm;
        Self {
            config,
            controller: MenubarController::new(calm),
            watcher: None,
            last_visual: None,
            last_tooltip: String::new(),
            notice_seq: 0,
            _lock: lock,
        }
    }

    fn start(&mut self) {
        self.refresh_status_item();
        let handle = live::spawn_status(&self.config.db_path, self.config.interval, || unsafe {
            loupe_macos_wake();
        });
        self.watcher = Some(handle);
    }

    fn refresh_status_item(&mut self) {
        let visual = self.controller.status.visual();
        let tooltip = self.controller.status.tooltip();
        if self.last_visual == Some(visual) && self.last_tooltip == tooltip {
            return;
        }
        let icon = icons::render_icon(visual);
        let title = cstring_lossy(&visual.title());
        let tip = cstring_lossy(&tooltip);
        unsafe {
            loupe_macos_set_status_item(
                icon.rgba.as_ptr(),
                icon.width as i32,
                icon.height as i32,
                f64::from(POINT_SIZE),
                icon.is_template,
                title.as_ptr(),
                visual.uses_alert_color(),
                tip.as_ptr(),
            );
        }
        self.last_visual = Some(visual);
        self.last_tooltip = tooltip;
    }

    fn poll_updates(&mut self) {
        let Some(poll_result) = self.watcher.as_ref().and_then(live::Handle::take) else {
            return;
        };
        let notices = self.controller.apply_poll(poll_result.map(|u| u.snapshot));
        self.refresh_status_item();

        if notices.is_empty() {
            return;
        }
        let local_env = if self.config.allow_open {
            integration::environment_id(&self.config.db_path)
        } else {
            None
        };
        let title = cstring_lossy(NOTIFICATION_TITLE);
        for notice in notices {
            self.notice_seq = self.notice_seq.wrapping_add(1);
            let id = cstring_lossy(&format!("loupe-needs-you-{}", self.notice_seq));
            let body = cstring_lossy(&notice.thread_title);
            let link = if self.config.allow_open {
                notice.link(local_env.as_deref()).map(|l| cstring_lossy(&l))
            } else {
                None
            };
            unsafe {
                loupe_macos_notify(
                    id.as_ptr(),
                    title.as_ptr(),
                    body.as_ptr(),
                    link.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
                );
            }
        }
    }

    fn populate_menu(&self, menu_handle: *mut c_void) {
        let local_env = if self.config.allow_open {
            integration::environment_id(&self.config.db_path)
        } else {
            None
        };
        let model = self.controller.status.menu(
            clock::wall_now(),
            self.config.allow_open,
            local_env.as_deref(),
        );

        let add_disabled = |text: &str| {
            let s = cstring_lossy(text);
            unsafe { loupe_macos_menu_add_disabled(menu_handle, s.as_ptr()) };
        };
        let add_header = |text: &str, alert: bool| {
            let s = cstring_lossy(text);
            unsafe { loupe_macos_menu_add_header(menu_handle, s.as_ptr(), alert) };
        };
        let add_sep = || unsafe { loupe_macos_menu_add_separator(menu_handle) };
        let add_action = |text: &str, tag: i32, checked: i32| {
            let s = cstring_lossy(text);
            unsafe { loupe_macos_menu_add_action(menu_handle, s.as_ptr(), tag, checked) };
        };

        match &model.state {
            MenuState::Starting => {
                add_disabled("Waiting for the first report from T3…");
            }
            MenuState::Idle => {
                add_disabled("No agents running");
            }
            MenuState::Broken(reason) => {
                add_header("CAN'T READ T3", true);
                let summary = terminal::fit(&terminal::clean(reason), 72);
                add_disabled(&summary);
                add_disabled("Keeps trying on its own.");
            }
            MenuState::Active => {
                if !model.needs_you.is_empty() {
                    add_header(&format!("NEEDS YOU  {}", model.total_waiting), true);
                    for row in &model.needs_you {
                        let title = cstring_lossy(&row.title);
                        let meta = cstring_lossy(&row.meta);
                        let link = row.link.as_deref().map(cstring_lossy);
                        unsafe {
                            loupe_macos_menu_add_agent(
                                menu_handle,
                                title.as_ptr(),
                                meta.as_ptr(),
                                true,
                                link.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
                            );
                        }
                    }
                }
                if !model.running.is_empty() {
                    if !model.needs_you.is_empty() {
                        add_sep();
                    }
                    add_header(&format!("RUNNING  {}", model.total_running), false);
                    for row in &model.running {
                        let title = cstring_lossy(&row.title);
                        let meta = cstring_lossy(&row.meta);
                        let link = row.link.as_deref().map(cstring_lossy);
                        unsafe {
                            loupe_macos_menu_add_agent(
                                menu_handle,
                                title.as_ptr(),
                                meta.as_ptr(),
                                false,
                                link.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
                            );
                        }
                    }
                }
                if let Some(footer) = model.footer() {
                    add_sep();
                    add_disabled(&footer);
                }
            }
        }

        add_sep();
        add_action(OPEN_DASHBOARD_LABEL, ACTION_OPEN_DASHBOARD, -1);
        add_action(
            NOTIFICATIONS_LABEL,
            ACTION_TOGGLE_NOTIFICATIONS,
            i32::from(self.controller.notifications_enabled()),
        );
        add_sep();
        add_action(QUIT_LABEL, ACTION_QUIT, -1);
    }

    fn handle_action(&mut self, tag: i32) {
        match tag {
            ACTION_OPEN_DASHBOARD => open_dashboard(self.config.explicit_db.as_deref()),
            ACTION_TOGGLE_NOTIFICATIONS => {
                let enabled = self.controller.toggle_notifications();
                if enabled {
                    unsafe {
                        loupe_macos_request_notification_auth();
                    }
                }
            }
            _ => {}
        }
    }
}

/// Launch the interactive Loupe dashboard in macOS Terminal.app without requiring
/// AppleScript Automation permissions.
fn open_dashboard(explicit_db: Option<&Path>) {
    let exe = std::env::current_exe().ok();
    let home = loupe_core::platform::home_dir().map(PathBuf::from);
    let path_env = std::env::var_os("PATH");
    let Some(bin) = find_dashboard_binary(exe.as_deref(), home.as_deref(), path_env.as_deref())
    else {
        return;
    };

    let target: PathBuf = if explicit_db.is_some() {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let script_path = std::env::temp_dir().join(format!(
            "loupe-dashboard-{}-{n}.command",
            std::process::id()
        ));
        let body = dashboard_command_script(&bin, explicit_db);
        if fs::write(&script_path, body).is_err() {
            return;
        }
        let _ = fs::set_permissions(&script_path, fs::Permissions::from_mode(0o700));
        script_path
    } else {
        bin
    };

    let mut cmd = Command::new("/usr/bin/open");
    cmd.args(["-a", "Terminal"])
        .arg(&target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    if let Ok(mut child) = cmd.spawn() {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

#[unsafe(no_mangle)]
extern "C" fn loupe_rust_on_ready() {
    RUNTIME.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(rt) = guard.as_mut()
        {
            rt.start();
        }
    });
}

#[unsafe(no_mangle)]
extern "C" fn loupe_rust_on_wake() {
    RUNTIME.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(rt) = guard.as_mut()
        {
            rt.poll_updates();
        }
    });
}

#[unsafe(no_mangle)]
extern "C" fn loupe_rust_on_menu_open(menu_handle: *mut c_void) {
    RUNTIME.with(|cell| {
        if let Ok(guard) = cell.try_borrow()
            && let Some(rt) = guard.as_ref()
        {
            rt.populate_menu(menu_handle);
        }
    });
}

#[unsafe(no_mangle)]
extern "C" fn loupe_rust_on_action(tag: i32) {
    RUNTIME.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(rt) = guard.as_mut()
        {
            rt.handle_action(tag);
        }
    });
}

#[unsafe(no_mangle)]
extern "C" fn loupe_rust_on_open_link(link_utf8: *const c_char) {
    if link_utf8.is_null() {
        return;
    }
    // SAFETY: Objective-C passes a valid NUL-terminated UTF-8 string.
    if let Ok(link) = unsafe { CStr::from_ptr(link_utf8) }.to_str() {
        let _ = integration::open_link(link);
    }
}

#[unsafe(no_mangle)]
extern "C" fn loupe_rust_on_terminate() {
    RUNTIME.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            guard.take();
        }
    });
}

/// Run the macOS menu bar watcher until the user quits or the session ends.
pub fn run(config: MenubarConfig) -> io::Result<()> {
    let Some(lock) = InstanceLock::acquire_default()? else {
        // Another menu bar instance is already running for this user.
        return Ok(());
    };
    let initial_notifications = !config.calm;
    RUNTIME.with(|cell| {
        *cell.borrow_mut() = Some(Runtime::new(config, lock));
    });
    // SAFETY: runs the AppKit event loop on the main thread; callbacks only access `RUNTIME`.
    unsafe {
        loupe_macos_run(initial_notifications);
    }
    // Ensure cleanup even if AppKit exited without invoking applicationWillTerminate.
    RUNTIME.with(|cell| {
        cell.borrow_mut().take();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_lock_prevents_concurrent_second_instance_and_releases_on_drop() {
        let dir = std::env::temp_dir().join(format!("loupe-menubar-lock-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let lock_path = dir.join("single.lock");

        let first = InstanceLock::try_acquire(&lock_path)
            .expect("first lock call succeeds")
            .expect("first lock is acquired");
        assert!(
            InstanceLock::try_acquire(&lock_path)
                .expect("second lock call succeeds")
                .is_none(),
            "second concurrent acquire must report already running"
        );
        drop(first);

        let reacquired = InstanceLock::try_acquire(&lock_path)
            .expect("reacquire succeeds")
            .expect("lock released after drop");
        drop(reacquired);
        let _ = fs::remove_dir_all(&dir);
    }
}
