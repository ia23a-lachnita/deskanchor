# DeskAnchor

Ultra-lightweight Windows 11 utility that keeps newly launched applications on the **Virtual Desktop where you opened them**, even if you switch to another desktop while the app is still loading.

## Why?

By default, Windows places a new window on whichever Virtual Desktop is active **at the moment the window finishes opening** — not the desktop where you double-clicked to launch it. If you launch a slow-starting app (Steam, VS Code, Discord, a game, an IDE) on Desktop 1 and immediately switch to Desktop 2, the app pops up on Desktop 2 and interrupts you.

DeskAnchor fixes that automatically.

## Designed for Minimal Resource Usage

- **Native Rust binary** (~250 KB, zero runtime/GC overhead, raw Win32 + COM FFI via `windows-sys`).
- **0.00% idle CPU** — zero polling loops. The daemon sleeps inside a standard Win32 `GetMessageW` loop and wakes up only on two OS push events:
  1. `IVirtualDesktopNotification::CurrentVirtualDesktopChanged` (when you switch desktops).
  2. `SetWinEventHook(EVENT_OBJECT_SHOW)` (when a top-level window becomes visible — exits in <1 µs if you haven't switched desktops in the last 60 seconds).
- **Minimal RAM** — trims startup working set pages and prunes expired process entries automatically.
- **No Administrator privileges required**.
- **Explorer-restart resilient** — automatically reconnects if `explorer.exe` restarts.

## Usage

```powershell
# Start the background daemon and enable anchoring
deskanchor on

# Pause anchoring (keeps daemon ready at 0% CPU)
deskanchor off

# Quickly toggle ON / OFF
deskanchor toggle

# Check daemon state, RAM usage, anchored count, and current desktop
deskanchor status

# Stop the background daemon completely
deskanchor stop

# Run automatically when Windows starts
deskanchor startup on
deskanchor startup off
```

## Quick Test

DeskAnchor includes a built-in test command that simulates a slow-opening app:

```powershell
# 1. Turn DeskAnchor ON
deskanchor on

# 2. Run the test (spawns a test app on your current desktop with a 4s delay)
deskanchor test

# 3. Immediately switch to another Virtual Desktop (Ctrl + Win + Right)
#    When the countdown finishes, the test window stays on the desktop where you launched it!

# 4. Try again with `deskanchor off` to see Windows' default behavior
deskanchor off
deskanchor test
```

## Build from Source

Requires Rust (`cargo`) on Windows 11 (24H2 / 25H2 / 26H2, Build 26100+):

```powershell
cargo build --release
```

The single self-contained executable is output at `target\release\deskanchor.exe`.
