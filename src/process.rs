use std::ffi::c_void;
use std::mem::{size_of, zeroed};

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
};
use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};

#[repr(C)]
struct ProcessBasicInformation {
    exit_status: i32,
    peb_base_address: *mut c_void,
    affinity_mask: usize,
    base_priority: i32,
    unique_process_id: usize,
    inherited_from_unique_process_id: usize,
}

#[link(name = "ntdll")]
extern "system" {
    fn NtQueryInformationProcess(
        process_handle: HANDLE,
        process_information_class: u32,
        process_information: *mut c_void,
        process_information_length: u32,
        return_length: *mut u32,
    ) -> i32;
}

/// 100-nanosecond ticks per second (Windows FILETIME unit).
pub const FILETIME_TICKS_PER_SEC: u64 = 10_000_000;

pub fn now_filetime() -> u64 {
    let mut ft = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    unsafe { GetSystemTimeAsFileTime(&mut ft) };
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

/// Returns `(creation_time_filetime, parent_pid, lowercase_exe_name)` in O(1) syscalls.
pub fn query_process_info(pid: u32) -> Option<(u64, u32, String)> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }

        let mut creation: FILETIME = zeroed();
        let mut exit: FILETIME = zeroed();
        let mut kernel: FILETIME = zeroed();
        let mut user: FILETIME = zeroed();
        let ok_times = GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user);

        let mut pbi: ProcessBasicInformation = zeroed();
        let mut ret_len: u32 = 0;
        let nt_status = NtQueryInformationProcess(
            handle,
            0, // ProcessBasicInformation
            &mut pbi as *mut _ as *mut c_void,
            size_of::<ProcessBasicInformation>() as u32,
            &mut ret_len,
        );

        let mut buf = [0u16; 260];
        let mut size = buf.len() as u32;
        let ok_name = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size);

        CloseHandle(handle);

        if ok_times == 0 {
            return None;
        }

        let ppid = if nt_status == 0 {
            pbi.inherited_from_unique_process_id as u32
        } else {
            0
        };

        let exe_name = if ok_name != 0 && size > 0 {
            let full = String::from_utf16_lossy(&buf[..size as usize]);
            full.rsplit('\\').next().unwrap_or("").to_ascii_lowercase()
        } else {
            String::new()
        };

        Some((filetime_to_u64(creation), ppid, exe_name))
    }
}

/// One-shot snapshot called ONLY when the user switches Virtual Desktops.
/// Returns `(pid, parent_pid, creation_time)` for processes created after `cutoff_filetime`.
pub fn snapshot_recent_processes(cutoff_filetime: u64) -> Vec<(u32, u32, u64)> {
    let mut result = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return result;
        }

        let mut entry: PROCESSENTRY32W = zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;

        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let pid = entry.th32ProcessID;
                let ppid = entry.th32ParentProcessID;
                if pid > 4 {
                    let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                    if !handle.is_null() {
                        let mut creation: FILETIME = zeroed();
                        let mut exit: FILETIME = zeroed();
                        let mut kernel: FILETIME = zeroed();
                        let mut user: FILETIME = zeroed();
                        if GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user)
                            != 0
                        {
                            let ct = filetime_to_u64(creation);
                            if ct >= cutoff_filetime {
                                result.push((pid, ppid, ct));
                            }
                        }
                        CloseHandle(handle);
                    }
                }
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }

        CloseHandle(snap);
    }
    result
}

/// Shell / terminal processes whose desktop should NOT be inherited by spawned children.
pub fn is_non_inheriting_parent(exe_lower: &str) -> bool {
    matches!(
        exe_lower,
        "explorer.exe"
            | "startmenuexperiencehost.exe"
            | "searchhost.exe"
            | "shellexperiencehost.exe"
            | "applicationframehost.exe"
            | "runtimebroker.exe"
            | "svchost.exe"
            | "services.exe"
            | "cmd.exe"
            | "powershell.exe"
            | "pwsh.exe"
            | "windowsterminal.exe"
            | "conhost.exe"
            | "openconsole.exe"
            | "taskmgr.exe"
            | "deskanchor.exe"
    )
}

/// System shell UI processes whose own windows should never be moved across desktops.
pub fn is_system_shell_ui(exe_lower: &str) -> bool {
    matches!(
        exe_lower,
        "startmenuexperiencehost.exe"
            | "searchhost.exe"
            | "shellexperiencehost.exe"
            | "textinputhost.exe"
            | "lockapp.exe"
            | "runtimebroker.exe"
            | "svchost.exe"
    )
}

/// Returns working set memory in bytes for a PID (for `deskanchor status`).
pub fn get_working_set_bytes(pid: u32) -> Option<usize> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut pmc: PROCESS_MEMORY_COUNTERS = zeroed();
        pmc.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let ok = K32GetProcessMemoryInfo(handle, &mut pmc, pmc.cb);
        CloseHandle(handle);
        if ok != 0 {
            Some(pmc.WorkingSetSize)
        } else {
            None
        }
    }
}
