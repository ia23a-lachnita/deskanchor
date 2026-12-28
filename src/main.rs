use std::env;
use std::mem::zeroed;
use std::os::windows::process::CommandExt;
use std::process::{Command, ExitCode};
use std::ptr::{null, null_mut};
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, DrawTextW, EndPaint, COLOR_WINDOW, DT_CENTER, DT_VCENTER, HBRUSH, PAINTSTRUCT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    KEY_SET_VALUE, REG_SZ,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect, GetMessageW, PostQuitMessage,
    RegisterClassW, ShowWindow, TranslateMessage, CW_USEDEFAULT, MSG, SW_SHOW, WM_DESTROY,
    WM_PAINT, WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

use deskanchor::daemon::{
    find_daemon_window, run_daemon, send_command, to_wide, WM_CMD_DISABLE, WM_CMD_ENABLE,
    WM_CMD_GET_PID, WM_CMD_STATUS, WM_CMD_STOP, WM_CMD_TOGGLE,
};
use deskanchor::process::get_working_set_bytes;
use deskanchor::vdesktop::{format_guid, guid_eq, ComGuard, VDesktopApi};

fn print_help() {
    println!(
        "DeskAnchor v0.1.0 - Keep newly launched apps on the Virtual Desktop where you opened them\n\
         \n\
         USAGE:\n\
         \tdeskanchor on              Start daemon (if needed) and enable anchoring\n\
         \tdeskanchor off             Pause anchoring (keeps daemon ready at ~0% CPU)\n\
         \tdeskanchor toggle          Toggle anchoring on/off\n\
         \tdeskanchor status          Show daemon state, RAM usage, desktop info, and stats\n\
         \tdeskanchor start           Start background daemon\n\
         \tdeskanchor stop            Stop background daemon completely\n\
         \tdeskanchor test [secs]     Spawn a delayed test window (default 4s) to verify behavior\n\
         \tdeskanchor startup on|off  Enable or disable launching at Windows startup\n\
         \tdeskanchor debug           Run live verbose log in this terminal (Ctrl+C to exit)\n\
         \tdeskanchor help            Show this help message"
    );
}

fn find_daemon_exe() -> Result<(std::path::PathBuf, bool), String> {
    let exe = env::current_exe().map_err(|e| format!("Failed to locate exe: {}", e))?;
    if let Some(dir) = exe.parent() {
        let gui_exe = dir.join("deskanchorw.exe");
        if gui_exe.exists() {
            return Ok((gui_exe, true));
        }
    }
    Ok((exe, false))
}

fn spawn_daemon_background() -> Result<(), String> {
    if !find_daemon_window().is_null() {
        return Ok(());
    }
    let (exe, is_gui) = find_daemon_exe()?;
    let mut cmd = Command::new(exe);
    if !is_gui {
        cmd.arg("daemon");
    }
    cmd.creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("Failed to start daemon: {}", e))?;

    for _ in 0..30 {
        if !find_daemon_window().is_null() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
    Err("Daemon did not respond within 1.5s (try `deskanchor debug` to see errors)".into())
}

fn cmd_status() -> ExitCode {
    let running = !find_daemon_window().is_null();
    if running {
        let packed = send_command(WM_CMD_STATUS).unwrap_or(0);
        let enabled = (packed & 1) != 0;
        let anchored = (packed >> 1) as u32;
        let pid = send_command(WM_CMD_GET_PID).unwrap_or(0) as u32;
        let ram_str = get_working_set_bytes(pid)
            .map(|b| format!("{:.2} MB", b as f64 / (1024.0 * 1024.0)))
            .unwrap_or_else(|| "unknown".into());

        println!("Daemon:   RUNNING (PID {})", pid);
        println!("State:    {}", if enabled { "ON (anchoring enabled)" } else { "OFF (paused)" });
        println!("Anchored: {} window(s) moved back to launch desktop", anchored);
        println!("Memory:   {}", ram_str);
    } else {
        println!("Daemon:   STOPPED");
        println!("State:    OFF");
    }

    if let Ok(_com) = ComGuard::init_sta() {
        if let Ok(api) = VDesktopApi::connect() {
            let count = api.desktop_count().unwrap_or(0);
            if let Ok(cur) = api.current_desktop_id() {
                let idx = api
                    .list_desktop_ids()
                    .ok()
                    .and_then(|list| list.iter().position(|g| guid_eq(g, &cur)))
                    .map(|i| i + 1);
                match idx {
                    Some(i) => println!(
                        "Desktop:  {} of {} ({})",
                        i,
                        count,
                        format_guid(&cur)
                    ),
                    None => println!("Desktop:  {} total ({})", count, format_guid(&cur)),
                }
            }
        }
    }
    ExitCode::SUCCESS
}

fn cmd_startup(enable: bool) -> ExitCode {
    let subkey = to_wide("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let value_name = to_wide("DeskAnchor");
    unsafe {
        let mut hkey: HKEY = null_mut();
        let status = RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_SET_VALUE, &mut hkey);
        if status != 0 {
            eprintln!("Failed to open HKCU Run registry key (code {})", status);
            return ExitCode::FAILURE;
        }
        let res = if enable {
            let (exe, is_gui) = match find_daemon_exe() {
                Ok(pair) => pair,
                Err(e) => {
                    RegCloseKey(hkey);
                    eprintln!("{}", e);
                    return ExitCode::FAILURE;
                }
            };
            let cmd = if is_gui {
                format!("\"{}\"", exe.display())
            } else {
                format!("\"{}\" daemon", exe.display())
            };
            let wide = to_wide(&cmd);
            RegSetValueExW(
                hkey,
                value_name.as_ptr(),
                0,
                REG_SZ,
                wide.as_ptr() as *const u8,
                (wide.len() * 2) as u32,
            )
        } else {
            RegDeleteValueW(hkey, value_name.as_ptr())
        };
        RegCloseKey(hkey);
        if res == 0 {
            println!(
                "Startup: {}",
                if enable {
                    "ENABLED (will start automatically with Windows)"
                } else {
                    "DISABLED"
                }
            );
            ExitCode::SUCCESS
        } else if !enable && res == 2 {
            println!("Startup: already disabled");
            ExitCode::SUCCESS
        } else {
            eprintln!("Registry update failed (code {})", res);
            ExitCode::FAILURE
        }
    }
}

fn cmd_test(delay_secs: u64) -> ExitCode {
    let exe = match env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("Failed to locate exe: {}", e);
            return ExitCode::FAILURE;
        }
    };

    // Spawn the test app NOW (so its process CreationTime is on THIS desktop),
    // and let it sleep `delay_secs` before creating its window.
    if let Err(e) = Command::new(exe)
        .args(["__test-window", &delay_secs.to_string()])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    {
        eprintln!("Failed to spawn test window: {}", e);
        return ExitCode::FAILURE;
    }

    println!(
        "Test app launched on THIS desktop! Switch to another Virtual Desktop NOW (Ctrl+Win+Right)."
    );
    for remaining in (1..=delay_secs).rev() {
        println!("  Window will open in {}s...", remaining);
        thread::sleep(Duration::from_secs(1));
    }
    println!("Window opened! If DeskAnchor is ON, it stayed on the desktop where you ran this command.");
    ExitCode::SUCCESS
}

unsafe extern "system" fn test_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rect = zeroed();
            GetClientRect(hwnd, &mut rect);
            let text = to_wide("DeskAnchor Test Window\n\nThis window was anchored to its launch desktop!\nClose this window when done.");
            DrawTextW(
                hdc,
                text.as_ptr(),
                -1,
                &mut rect,
                DT_CENTER | DT_VCENTER,
            );
            EndPaint(hwnd, &ps);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn run_test_window(delay_secs: u64) -> ExitCode {
    thread::sleep(Duration::from_secs(delay_secs));
    unsafe {
        let hinstance = GetModuleHandleW(null());
        let cls = to_wide("DeskAnchorTestWindowClass");
        let title = to_wide("DeskAnchor Test Window");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(test_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: (COLOR_WINDOW + 1) as HBRUSH,
            lpszMenuName: null(),
            lpszClassName: cls.as_ptr(),
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            0,
            cls.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            460,
            220,
            null_mut(),
            null_mut(),
            hinstance,
            null(),
        );
        if hwnd.is_null() {
            return ExitCode::FAILURE;
        }
        ShowWindow(hwnd, SW_SHOW);

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        print_help();
        return ExitCode::SUCCESS;
    }

    match args[0].as_str() {
        "start" => match spawn_daemon_background() {
            Ok(()) => {
                println!("DeskAnchor daemon started (ON).");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{}", e);
                ExitCode::FAILURE
            }
        },
        "on" => {
            if let Err(e) = spawn_daemon_background() {
                eprintln!("{}", e);
                return ExitCode::FAILURE;
            }
            send_command(WM_CMD_ENABLE);
            println!("DeskAnchor: ON");
            ExitCode::SUCCESS
        }
        "off" => {
            if send_command(WM_CMD_DISABLE).is_some() {
                println!("DeskAnchor: OFF (paused)");
            } else {
                println!("DeskAnchor: OFF (daemon not running)");
            }
            ExitCode::SUCCESS
        }
        "toggle" => {
            if find_daemon_window().is_null() {
                if let Err(e) = spawn_daemon_background() {
                    eprintln!("{}", e);
                    return ExitCode::FAILURE;
                }
                println!("DeskAnchor: ON");
                return ExitCode::SUCCESS;
            }
            let state = send_command(WM_CMD_TOGGLE).unwrap_or(0);
            println!("DeskAnchor: {}", if state != 0 { "ON" } else { "OFF" });
            ExitCode::SUCCESS
        }
        "stop" => {
            if send_command(WM_CMD_STOP).is_some() {
                println!("DeskAnchor daemon stopped.");
            } else {
                println!("DeskAnchor daemon is not running.");
            }
            ExitCode::SUCCESS
        }
        "status" => cmd_status(),
        "test" => {
            let secs = args
                .get(1)
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(4);
            cmd_test(secs)
        }
        "__test-window" => {
            let secs = args
                .get(1)
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(4);
            run_test_window(secs)
        }
        "startup" => match args.get(1).map(|s| s.as_str()) {
            Some("on") => cmd_startup(true),
            Some("off") => cmd_startup(false),
            _ => {
                eprintln!("Usage: deskanchor startup on|off");
                ExitCode::FAILURE
            }
        },
        "debug" => {
            if send_command(WM_CMD_STOP).is_some() {
                thread::sleep(Duration::from_millis(150));
            }
            println!("Running DeskAnchor in verbose debug mode (press Ctrl+C to stop)...");
            match run_daemon(true) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("Error: {}", e);
                    ExitCode::FAILURE
                }
            }
        }
        "daemon" => {
            let verbose = args.iter().any(|a| a == "-v" || a == "--verbose");
            match run_daemon(verbose) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("Error: {}", e);
                    ExitCode::FAILURE
                }
            }
        }
        "-h" | "--help" | "help" => {
            print_help();
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("Unknown command: {}", other);
            print_help();
            ExitCode::FAILURE
        }
    }
}
