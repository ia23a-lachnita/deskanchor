use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::mem::zeroed;
use std::ptr::{null, null_mut};

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM,
};
use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet;
use windows_sys::Win32::System::Threading::{CreateMutexW, GetCurrentProcess};
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW, GetAncestor,
    GetClassNameW, GetMessageW, GetWindow, GetWindowLongPtrW, GetWindowThreadProcessId, IsWindow,
    IsWindowVisible, KillTimer, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
    SendMessageW, SetTimer, TranslateMessage, EVENT_OBJECT_SHOW, EVENT_SYSTEM_FOREGROUND, GA_ROOT,
    GWL_EXSTYLE, GW_OWNER, HWND_MESSAGE, MSG, OBJID_WINDOW, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS, WM_APP, WM_TIMER, WNDCLASSW, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};

use crate::process::{
    is_non_inheriting_parent, is_system_shell_ui, now_filetime, query_process_info,
    snapshot_recent_processes, FILETIME_TICKS_PER_SEC,
};
use crate::vdesktop::{format_guid, guid_eq, pop_desktop_switches, ComGuard, VDesktopApi};

pub const CONTROL_WINDOW_CLASS: &str = "DeskAnchorControlWindow_v1";
const SINGLETON_MUTEX: &str = "Local\\DeskAnchorDaemonSingleton_v1";

pub const WM_DESKTOP_CHANGED: u32 = WM_APP + 1;
pub const WM_CMD_ENABLE: u32 = WM_APP + 10;
pub const WM_CMD_DISABLE: u32 = WM_APP + 11;
pub const WM_CMD_TOGGLE: u32 = WM_APP + 12;
pub const WM_CMD_STATUS: u32 = WM_APP + 13;
pub const WM_CMD_STOP: u32 = WM_APP + 14;
pub const WM_CMD_GET_PID: u32 = WM_APP + 15;

const TIMER_RETRY_ID: usize = 1;
const TIMER_RETRY_MS: u32 = 50;
const MAX_MOVE_RETRIES: u8 = 20; // up to ~1s for Explorer to register IApplicationView

/// How long after launching an app (or switching desktops) we anchor newly shown windows.
const LAUNCH_WINDOW_SECS: u64 = 60;
const LAUNCH_WINDOW_TICKS: u64 = LAUNCH_WINDOW_SECS * FILETIME_TICKS_PER_SEC;

#[derive(Clone, Copy)]
struct DesktopSwitch {
    time: u64,
    from: GUID,
}

struct TrackedPid {
    desktop: GUID,
    recorded_at: u64,
}

struct PendingMove {
    hwnd: HWND,
    pid: u32,
    target_desktop: GUID,
    retries_left: u8,
}

struct DaemonState {
    api: VDesktopApi,
    enabled: bool,
    verbose: bool,
    current_desktop: GUID,
    last_switch_time: u64,
    switch_history: VecDeque<DesktopSwitch>,
    pid_desktops: HashMap<u32, TrackedPid>,
    seen_hwnds: HashSet<isize>,
    pending_moves: Vec<PendingMove>,
    retry_timer_active: bool,
    anchored_count: u32,
    taskbar_created_msg: u32,
    hwnd: HWND,
}

thread_local! {
    static STATE: RefCell<Option<DaemonState>> = const { RefCell::new(None) };
}

pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn find_daemon_window() -> HWND {
    let cls = to_wide(CONTROL_WINDOW_CLASS);
    unsafe { FindWindowW(cls.as_ptr(), null()) }
}

pub fn send_command(msg: u32) -> Option<isize> {
    let hwnd = find_daemon_window();
    if hwnd.is_null() {
        return None;
    }
    Some(unsafe { SendMessageW(hwnd, msg, 0, 0) })
}

impl DaemonState {
    fn on_desktop_switched(&mut self, old_id: GUID, new_id: GUID) {
        if guid_eq(&old_id, &new_id) || guid_eq(&new_id, &self.current_desktop) {
            return;
        }
        let now = now_filetime();
        self.current_desktop = new_id;
        self.last_switch_time = now;

        self.switch_history.push_back(DesktopSwitch {
            time: now,
            from: old_id,
        });
        while self.switch_history.len() > 32 {
            self.switch_history.pop_front();
        }

        // Snapshot recently started processes once on switch so we tag any app
        // launched on `old_id` right before the user switched away.
        let cutoff = now.saturating_sub(LAUNCH_WINDOW_TICKS);
        for (pid, _ppid, _ct) in snapshot_recent_processes(cutoff) {
            self.pid_desktops.entry(pid).or_insert(TrackedPid {
                desktop: old_id,
                recorded_at: now,
            });
        }

        // Prune expired entries to keep RAM flat forever.
        self.pid_desktops
            .retain(|_, v| now.saturating_sub(v.recorded_at) <= LAUNCH_WINDOW_TICKS * 2);
        if self.seen_hwnds.len() > 512 {
            self.seen_hwnds.clear();
        }

        if self.verbose {
            eprintln!(
                "[deskanchor] desktop switch: {} -> {} (tracked pids: {})",
                format_guid(&old_id),
                format_guid(&new_id),
                self.pid_desktops.len()
            );
        }
    }

    /// Fallback check in case a COM switch notification was missed.
    fn sync_current_desktop(&mut self) {
        if let Ok(actual) = self.api.current_desktop_id() {
            if !guid_eq(&actual, &self.current_desktop) {
                let old = self.current_desktop;
                self.on_desktop_switched(old, actual);
            }
        }
    }

    /// Determine which desktop was active at `timestamp` using the switch timeline.
    fn desktop_at_time(&self, timestamp: u64) -> GUID {
        for sw in self.switch_history.iter() {
            if timestamp < sw.time {
                return sw.from;
            }
        }
        self.current_desktop
    }

    fn resolve_launch_desktop(&mut self, pid: u32, now: u64) -> Option<GUID> {
        // 1. Direct hit from snapshot taken on desktop switch.
        if let Some(entry) = self.pid_desktops.get(&pid) {
            if now.saturating_sub(entry.recorded_at) <= LAUNCH_WINDOW_TICKS {
                return Some(entry.desktop);
            }
        }

        // 2. Query process creation time & parent PID in O(1) syscalls.
        let (creation_time, mut ppid, exe_name) = query_process_info(pid)?;
        if is_system_shell_ui(&exe_name) {
            return None;
        }

        // Only anchor processes created recently (within LAUNCH_WINDOW_SECS).
        if now.saturating_sub(creation_time) > LAUNCH_WINDOW_TICKS {
            return None;
        }

        // 3. Walk up non-shell parent chain (handles launchers/Electron/updaters).
        let mut depth = 0;
        while ppid > 4 && depth < 4 {
            if let Some(parent_entry) = self.pid_desktops.get(&ppid) {
                if now.saturating_sub(parent_entry.recorded_at) <= LAUNCH_WINDOW_TICKS {
                    let target = parent_entry.desktop;
                    self.pid_desktops.insert(
                        pid,
                        TrackedPid {
                            desktop: target,
                            recorded_at: now,
                        },
                    );
                    return Some(target);
                }
            }
            match query_process_info(ppid) {
                Some((p_ct, next_ppid, p_exe)) => {
                    if is_non_inheriting_parent(&p_exe)
                        || now.saturating_sub(p_ct) > LAUNCH_WINDOW_TICKS
                    {
                        break;
                    }
                    let parent_desk = self.desktop_at_time(p_ct);
                    if !guid_eq(&parent_desk, &self.current_desktop) {
                        self.pid_desktops.insert(
                            pid,
                            TrackedPid {
                                desktop: parent_desk,
                                recorded_at: now,
                            },
                        );
                        return Some(parent_desk);
                    }
                    ppid = next_ppid;
                }
                None => break,
            }
            depth += 1;
        }

        // 4. Fallback: use the desktop that was active when this process was created.
        let desk = self.desktop_at_time(creation_time);
        self.pid_desktops.insert(
            pid,
            TrackedPid {
                desktop: desk,
                recorded_at: now,
            },
        );
        Some(desk)
    }

    fn queue_retry_move(&mut self, hwnd: HWND, pid: u32, target_desktop: GUID) {
        if self.pending_moves.iter().any(|p| p.hwnd == hwnd) {
            return;
        }
        self.pending_moves.push(PendingMove {
            hwnd,
            pid,
            target_desktop,
            retries_left: MAX_MOVE_RETRIES,
        });
        if !self.retry_timer_active {
            unsafe {
                SetTimer(self.hwnd, TIMER_RETRY_ID, TIMER_RETRY_MS, None);
            }
            self.retry_timer_active = true;
        }
    }

    fn process_pending_moves(&mut self) {
        let mut remaining = Vec::new();
        let pending = std::mem::take(&mut self.pending_moves);

        for mut item in pending {
            if self.seen_hwnds.contains(&(item.hwnd as isize)) || unsafe { IsWindow(item.hwnd) } == 0
            {
                continue;
            }
            match self.api.move_hwnd_to_desktop(item.hwnd, &item.target_desktop) {
                Ok(()) => {
                    self.seen_hwnds.insert(item.hwnd as isize);
                    self.anchored_count = self.anchored_count.saturating_add(1);
                    if self.verbose {
                        eprintln!(
                            "[deskanchor] anchored (retry) pid={} hwnd={:?} -> {}",
                            item.pid,
                            item.hwnd,
                            format_guid(&item.target_desktop)
                        );
                    }
                }
                Err(hr) => {
                    item.retries_left = item.retries_left.saturating_sub(1);
                    if item.retries_left > 0 {
                        remaining.push(item);
                    } else if self.verbose {
                        eprintln!(
                            "[deskanchor] gave up moving pid={} hwnd={:?} hr=0x{:08X}",
                            item.pid, item.hwnd, hr as u32
                        );
                    }
                }
            }
        }

        self.pending_moves = remaining;
        if self.pending_moves.is_empty() && self.retry_timer_active {
            unsafe {
                KillTimer(self.hwnd, TIMER_RETRY_ID);
            }
            self.retry_timer_active = false;
        }
    }

    fn on_window_event(&mut self, hwnd: HWND, is_foreground: bool) {
        if !self.enabled || hwnd.is_null() {
            return;
        }

        // On foreground activation, do a cheap desktop sync in case a notification was missed.
        if is_foreground {
            self.sync_current_desktop();
        }

        let now = now_filetime();
        // Ultra-fast path: if user hasn't switched desktops in the last 60s, do nothing!
        if self.last_switch_time == 0
            || now.saturating_sub(self.last_switch_time) > LAUNCH_WINDOW_TICKS
        {
            return;
        }

        let hwnd_key = hwnd as isize;
        if self.seen_hwnds.contains(&hwnd_key) {
            return;
        }

        unsafe {
            if IsWindowVisible(hwnd) == 0 {
                return;
            }
            let root = GetAncestor(hwnd, GA_ROOT);
            if root != hwnd {
                return;
            }

            let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            if (ex_style & WS_EX_TOOLWINDOW) != 0 {
                return;
            }

            // Never touch Windows desktop/taskbar shell windows.
            let mut cls_buf = [0u16; 64];
            let cls_len = GetClassNameW(hwnd, cls_buf.as_mut_ptr(), cls_buf.len() as i32);
            if cls_len > 0 {
                let cls = String::from_utf16_lossy(&cls_buf[..cls_len as usize]);
                if matches!(
                    cls.as_str(),
                    "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
                ) {
                    return;
                }
            }

            // Allow unowned windows, WS_EX_APPWINDOW, or windows whose owner is hidden
            // (common in wxWidgets/Qt/Delphi apps like Bambu Studio).
            let owner = GetWindow(hwnd, GW_OWNER);
            if !owner.is_null()
                && (ex_style & WS_EX_APPWINDOW) == 0
                && IsWindowVisible(owner) != 0
            {
                return;
            }

            // Skip windows already cloaked (e.g. UWP suspended or already on another desktop).
            let mut cloaked: u32 = 0;
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED as u32,
                &mut cloaked as *mut u32 as *mut _,
                std::mem::size_of::<u32>() as u32,
            ) == 0
                && cloaked != 0
            {
                return;
            }

            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == 0 {
                return;
            }

            if let Some(launch_desktop) = self.resolve_launch_desktop(pid, now) {
                if !guid_eq(&launch_desktop, &self.current_desktop) {
                    match self.api.move_hwnd_to_desktop(hwnd, &launch_desktop) {
                        Ok(()) => {
                            self.seen_hwnds.insert(hwnd_key);
                            self.anchored_count = self.anchored_count.saturating_add(1);
                            if self.verbose {
                                eprintln!(
                                    "[deskanchor] anchored pid={} hwnd={:?} -> {}",
                                    pid,
                                    hwnd,
                                    format_guid(&launch_desktop)
                                );
                            }
                        }
                        Err(hr) => {
                            if self.verbose {
                                eprintln!(
                                    "[deskanchor] move deferred pid={} hwnd={:?} hr=0x{:08X} (retrying)",
                                    pid, hwnd, hr as u32
                                );
                            }
                            self.queue_retry_move(hwnd, pid, launch_desktop);
                        }
                    }
                } else {
                    self.seen_hwnds.insert(hwnd_key);
                }
            }
        }
    }

    fn reconnect_explorer(&mut self) {
        if let Ok(mut new_api) = VDesktopApi::connect() {
            let _ = new_api.register_notifications(self.hwnd, WM_DESKTOP_CHANGED);
            if let Ok(cur) = new_api.current_desktop_id() {
                self.current_desktop = cur;
            }
            self.api = new_api;
            if self.verbose {
                eprintln!("[deskanchor] reconnected to Explorer virtual desktop service");
            }
        }
    }
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    if id_object != OBJID_WINDOW || id_child != 0 || hwnd.is_null() {
        return;
    }
    let is_fg = event == EVENT_SYSTEM_FOREGROUND;
    STATE.with(|cell| {
        if let Ok(mut borrow) = cell.try_borrow_mut() {
            if let Some(state) = borrow.as_mut() {
                state.on_window_event(hwnd, is_fg);
            }
        }
    });
}

unsafe extern "system" fn control_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_DESKTOP_CHANGED => {
            let switches = pop_desktop_switches();
            STATE.with(|cell| {
                if let Ok(mut borrow) = cell.try_borrow_mut() {
                    if let Some(state) = borrow.as_mut() {
                        for (old_id, new_id) in switches {
                            state.on_desktop_switched(old_id, new_id);
                        }
                    }
                }
            });
            0
        }
        WM_TIMER => {
            if wparam == TIMER_RETRY_ID {
                STATE.with(|cell| {
                    if let Ok(mut borrow) = cell.try_borrow_mut() {
                        if let Some(state) = borrow.as_mut() {
                            state.process_pending_moves();
                        }
                    }
                });
            }
            0
        }
        WM_CMD_ENABLE => {
            STATE.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    state.enabled = true;
                }
            });
            1
        }
        WM_CMD_DISABLE => {
            STATE.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    state.enabled = false;
                }
            });
            0
        }
        WM_CMD_TOGGLE => STATE.with(|cell| {
            if let Some(state) = cell.borrow_mut().as_mut() {
                state.enabled = !state.enabled;
                if state.enabled {
                    1
                } else {
                    0
                }
            } else {
                0
            }
        }),
        WM_CMD_STATUS => STATE.with(|cell| {
            if let Some(state) = cell.borrow().as_ref() {
                let enabled_bit: isize = if state.enabled { 1 } else { 0 };
                ((state.anchored_count as isize) << 1) | enabled_bit
            } else {
                0
            }
        }),
        WM_CMD_GET_PID => std::process::id() as isize,
        WM_CMD_STOP => {
            PostQuitMessage(0);
            1
        }
        _ => {
            let is_taskbar_created = STATE.with(|cell| {
                cell.borrow()
                    .as_ref()
                    .map(|s| s.taskbar_created_msg != 0 && msg == s.taskbar_created_msg)
                    .unwrap_or(false)
            });
            if is_taskbar_created {
                STATE.with(|cell| {
                    if let Some(state) = cell.borrow_mut().as_mut() {
                        state.reconnect_explorer();
                    }
                });
                return 0;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }
}

pub fn run_daemon(verbose: bool) -> Result<(), String> {
    unsafe {
        // Ensure single instance
        let mutex_name = to_wide(SINGLETON_MUTEX);
        let mutex = CreateMutexW(null(), 1, mutex_name.as_ptr());
        if mutex.is_null() {
            return Err("Failed to create singleton mutex".into());
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            CloseHandle(mutex);
            return Err("DeskAnchor daemon is already running".into());
        }

        let _com = ComGuard::init_sta().map_err(|hr| format!("COM init failed: 0x{:08X}", hr))?;
        let mut api = VDesktopApi::connect()
            .map_err(|hr| format!("Virtual Desktop COM connect failed: 0x{:08X}", hr))?;
        let current_desktop = api
            .current_desktop_id()
            .map_err(|hr| format!("GetCurrentDesktop failed: 0x{:08X}", hr))?;

        let hinstance = GetModuleHandleW(null());
        let class_name = to_wide(CONTROL_WINDOW_CLASS);
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(control_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class_name.as_ptr(),
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            hinstance,
            null(),
        );
        if hwnd.is_null() {
            CloseHandle(mutex);
            return Err("Failed to create control window".into());
        }

        api.register_notifications(hwnd, WM_DESKTOP_CHANGED)
            .map_err(|hr| format!("Register virtual desktop notifications failed: 0x{:08X}", hr))?;

        let taskbar_msg_name = to_wide("TaskbarCreated");
        let taskbar_created_msg = RegisterWindowMessageW(taskbar_msg_name.as_ptr());

        STATE.with(|cell| {
            *cell.borrow_mut() = Some(DaemonState {
                api,
                enabled: true,
                verbose,
                current_desktop,
                last_switch_time: 0,
                switch_history: VecDeque::with_capacity(32),
                pid_desktops: HashMap::new(),
                seen_hwnds: HashSet::new(),
                pending_moves: Vec::new(),
                retry_timer_active: false,
                anchored_count: 0,
                taskbar_created_msg,
                hwnd,
            });
        });

        let hook_show = SetWinEventHook(
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_SHOW,
            null_mut(),
            Some(win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        let hook_fg = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            null_mut(),
            Some(win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        if hook_show.is_null() || hook_fg.is_null() {
            if !hook_show.is_null() {
                UnhookWinEvent(hook_show);
            }
            if !hook_fg.is_null() {
                UnhookWinEvent(hook_fg);
            }
            DestroyWindow(hwnd);
            CloseHandle(mutex);
            return Err("Failed to install WinEventHook".into());
        }

        if verbose {
            eprintln!(
                "[deskanchor] daemon started (pid={}, current_desktop={})",
                std::process::id(),
                format_guid(&current_desktop)
            );
        }

        // Trim unused startup pages so resident RAM stays minimal.
        K32EmptyWorkingSet(GetCurrentProcess());

        // Pure event-driven Win32 message loop: 0.00% CPU while idle.
        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        UnhookWinEvent(hook_show);
        UnhookWinEvent(hook_fg);
        STATE.with(|cell| {
            *cell.borrow_mut() = None;
        });
        DestroyWindow(hwnd);
        CloseHandle(mutex);
        Ok(())
    }
}
