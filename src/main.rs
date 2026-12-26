//! Lock.IT: lock selected Windows app windows with a PIN, unless a trusted
//! Bluetooth device is nearby.
#![windows_subsystem = "windows"]

mod bluetooth;
mod config;
mod engine;
mod notify;
mod policy;
mod prompt;
mod ui;
mod win;

use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, LPARAM, WPARAM};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

fn main() {
    let at_startup = std::env::args().any(|a| a == "--startup");
    let after_crash = std::env::args().any(|a| a == AFTER_CRASH);
    restart_after_crash(after_crash);
    let _single = unsafe {
        let name = config::instance_name("Local\\LockIT2");
        let mut mutex = CreateMutexW(None, false, &name);
        let mut taken = GetLastError() == ERROR_ALREADY_EXISTS;
        // The crashed copy may need a moment to disappear.
        for _ in 0..50 {
            if !(taken && after_crash) {
                break;
            }
            if let Ok(m) = &mutex {
                let _ = CloseHandle(*m);
            }
            std::thread::sleep(Duration::from_millis(100));
            mutex = CreateMutexW(None, false, &name);
            taken = GetLastError() == ERROR_ALREADY_EXISTS;
        }
        if taken {
            // Started twice at sign-in: the first copy is enough.
            if at_startup {
                return;
            }
            if let Ok(h) = FindWindowW(&config::instance_name(engine::CLASS), PCWSTR::null()) {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = PostMessageW(Some(h), engine::WM_SHOW_MAIN, WPARAM(0), LPARAM(0));
            }
            return;
        }
        let _ = SetCurrentProcessExplicitAppUserModelID(w!("LockIT.Desktop.2"));
        mutex
    };

    if original_running() {
        let text = w!(
            "Window Guard, the earlier version of Lock.IT, is still running. Only one of them can protect your apps at a time.\n\nRight-click its tray icon, choose Exit, then start Lock.IT again."
        );
        unsafe { MessageBoxW(None, text, w!("Lock.IT"), MB_ICONWARNING | MB_SETFOREGROUND) };
        return;
    }

    // Window Guard 1.0 closes at once if it finds this name taken.
    let _old = unsafe { CreateMutexW(None, false, w!("Local\\WindowGuardRust")) };
    config::import_window_guard();
    let shared = Arc::new(engine::Shared::default());
    engine::start(shared.clone());
    if !(at_startup && shared.snapshot().settings.start_hidden_at_startup) {
        shared.request_main();
    }
    shared.wait_for_show();
    if let Err(e) = ui::run(shared.clone()) {
        let text = windows::core::HSTRING::from(format!(
            "The Lock.IT window could not open, but protection is still running in the tray.\n\n{e}"
        ));
        unsafe { MessageBoxW(None, &text, w!("Lock.IT"), MB_ICONERROR) };
        loop {
            std::thread::park();
        }
    }
    // The window only ends when the program does; restore everything hidden.
    let _ = shared.send(engine::Command::Exit).recv();
}

const AFTER_CRASH: &str = "--after-crash";

/// An unexpected error must not leave apps unprotected, or their windows hidden
/// with nothing to bring them back. Notes the error and starts a fresh copy,
/// which finds the hidden windows again.
fn restart_after_crash(again: bool) {
    let started = Instant::now();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("unnamed");
        let file = config::dir().join("crash.log");
        if std::fs::metadata(&file).is_ok_and(|m| m.len() > 100_000) {
            let _ = std::fs::remove_file(&file);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)
        {
            let _ = writeln!(
                f,
                "Lock.IT {} thread {name}: {info}\n",
                env!("CARGO_PKG_VERSION")
            );
        }
        if name == engine::ASK_THREAD {
            return;
        }
        // Failing twice in a row would only repeat for ever.
        if !(again && started.elapsed() < Duration::from_secs(60)) {
            let _ = std::process::Command::new(win::own_exe())
                .args(["--startup", AFTER_CRASH])
                .spawn();
        }
        std::process::exit(1);
    }));
}

/// Any WindowGuard.exe is version 1.0 or the original Python version.
fn original_running() -> bool {
    let own = std::process::id();
    std::env::var_os("LOCKIT_CONFIG_DIR").is_none()
        && win::processes()
            .iter()
            .any(|(&pid, p)| pid != own && p.name.eq_ignore_ascii_case("WindowGuard.exe"))
}
