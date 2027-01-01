//! Search: a quiet browser for Windows. One field, tabs down the left, and the
//! page.
//!
//! A windowed app, never a console one: no terminal opens with it.
#![windows_subsystem = "windows"]

mod address;
mod app;
mod data;
mod engine;
mod extensions;
mod import;
mod internal;
mod shield;
mod store;
mod theme;
mod wide;
mod window;

use std::ptr::null_mut;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::System::DataExchange::COPYDATASTRUCT;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use wide::wide;

/// A link given on the command line, as when Search is the default browser.
fn link_from_args() -> Option<String> {
    std::env::args().skip(1).filter(|a| !a.starts_with("--")).find_map(|a| {
        let low = a.to_lowercase();
        if low.starts_with("http://") || low.starts_with("https://") || low.starts_with("file:") {
            Some(a)
        } else {
            address::file_from(&a).map(|path| address::file_url(&path))
        }
    })
}

fn main() {
    let link = link_from_args();

    // One app: a second launch hands its link to the first and brings it up.
    let name = wide("Search.Browser.Single");
    let mutex = unsafe { CreateMutexW(std::ptr::null(), 1, name.as_ptr()) };
    if !mutex.is_null() && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        let class = wide(window::CLASS);
        let other = unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) };
        if !other.is_null() {
            unsafe {
                if IsIconic(other) != 0 {
                    ShowWindow(other, SW_RESTORE);
                }
                SetForegroundWindow(other);
                if let Some(url) = &link {
                    let units = wide(url);
                    let data = COPYDATASTRUCT { dwData: 0x5345, cbData: (units.len() * 2) as u32, lpData: units.as_ptr() as *mut _ };
                    SendMessageW(other, WM_COPYDATA, 0, &data as *const _ as LPARAM);
                }
            }
            return;
        }
    }

    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
    }

    if !engine::initialize() {
        // Windows 11 has WebView2; an old Windows 10 may not yet.
        let text = wide(
            "Search needs the Microsoft Edge WebView2 Runtime, which this PC does not have.\n\n\
             Open the download page now?",
        );
        let caption = wide("Search");
        let answer = unsafe { MessageBoxW(null_mut(), text.as_ptr(), caption.as_ptr(), MB_YESNO | MB_ICONERROR) };
        if answer == IDYES {
            let verb = wide("open");
            let page = wide("https://developer.microsoft.com/microsoft-edge/webview2/");
            unsafe {
                windows_sys::Win32::UI::Shell::ShellExecuteW(null_mut(), verb.as_ptr(), page.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL);
            }
        }
        std::process::exit(1);
    }
    theme::startup();

    let Some(first) = window::open(true) else {
        engine::shutdown();
        std::process::exit(1);
    };
    if let Some(url) = link {
        let units = wide(&url);
        let data = COPYDATASTRUCT { dwData: 0x5345, cbData: (units.len() * 2) as u32, lpData: units.as_ptr() as *mut _ };
        unsafe { SendMessageW((*first).hwnd, WM_COPYDATA, 0, &data as *const _ as LPARAM) };
    }

    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
            window::reap();
        }
    }
    if !mutex.is_null() {
        unsafe { CloseHandle(mutex) };
    }
    std::process::exit(0);
}
