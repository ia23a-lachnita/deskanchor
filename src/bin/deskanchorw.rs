#![windows_subsystem = "windows"]

fn main() {
    let _ = deskanchor::daemon::run_daemon(false);
}
