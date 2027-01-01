//! What every window shares on disk: the folder, its files, and the settings.
//! The data is small JSON files in `%LOCALAPPDATA%\Search`, plain to read and
//! to move; settings live under `HKCU\Software\Search`.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::*;

use crate::wide::{from_wide, wide};

static FOLDER: OnceLock<PathBuf> = OnceLock::new();

/// `%LOCALAPPDATA%\Search`, made on first use.
pub fn folder() -> PathBuf {
    FOLDER
        .get_or_init(|| {
            let base = std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("C:\\"));
            let folder = base.join("Search");
            let _ = fs::create_dir_all(&folder);
            folder
        })
        .clone()
}

pub fn file(name: &str) -> PathBuf {
    folder().join(name)
}

/// A line in run.log beside the app's files: what started, what failed.
pub fn log(text: &str) {
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(file("run.log")) {
        let _ = write!(f, "{text}\r\n");
    }
}

/// A file's text, with a UTF-8 byte-order mark taken off; empty when missing.
pub fn read_text(name: &str) -> String {
    match fs::read(file(name)) {
        Ok(bytes) => {
            let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
            String::from_utf8_lossy(bytes).into_owned()
        }
        Err(_) => String::new(),
    }
}

/// Written beside the file and swapped in, so a crash mid-write leaves the
/// old one whole rather than half of the new one. A failure is logged.
pub fn write_text(name: &str, text: &str) {
    let path = file(name);
    let temp = path.with_extension("tmp");
    let result = fs::write(&temp, text.as_bytes()).and_then(|_| fs::rename(&temp, &path));
    if let Err(error) = result {
        let _ = fs::remove_file(&temp);
        log(&format!("could not write {name}: {error}"));
    }
}

// ---- settings ----

const KEY: &str = "Software\\Search";

fn open_key() -> Option<HKEY> {
    let mut key: HKEY = std::ptr::null_mut();
    let path = wide(KEY);
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            path.as_ptr(),
            0,
            std::ptr::null(),
            0,
            KEY_READ | KEY_WRITE,
            std::ptr::null(),
            &mut key,
            std::ptr::null_mut(),
        )
    };
    (status == ERROR_SUCCESS).then_some(key)
}

pub fn setting(name: &str) -> Option<String> {
    let key = open_key()?;
    let name_w = wide(name);
    let mut buf = vec![0u16; 4096];
    let mut size = (buf.len() * 2) as u32;
    let mut kind = 0u32;
    let status = unsafe {
        RegQueryValueExW(key, name_w.as_ptr(), std::ptr::null(), &mut kind, buf.as_mut_ptr().cast(), &mut size)
    };
    unsafe { RegCloseKey(key) };
    if status != ERROR_SUCCESS {
        return None;
    }
    if kind == REG_DWORD {
        return Some((buf[0] as u32 | ((buf[1] as u32) << 16)).to_string());
    }
    let len = (size as usize / 2).min(buf.len());
    Some(from_wide(&buf[..len]))
}

pub fn set_setting(name: &str, value: &str) {
    let Some(key) = open_key() else { return };
    let name_w = wide(name);
    let value_w = wide(value);
    unsafe {
        RegSetValueExW(key, name_w.as_ptr(), 0, REG_SZ, value_w.as_ptr().cast(), (value_w.len() * 2) as u32);
        RegCloseKey(key);
    }
}

pub fn set_bool(name: &str, value: bool) {
    set_setting(name, if value { "1" } else { "0" });
}

pub fn setting_bool(name: &str, fallback: bool) -> bool {
    match setting(name) {
        Some(v) => v == "1" || v == "true" || v == "YES",
        None => fallback,
    }
}

pub fn setting_int(name: &str, fallback: i32) -> i32 {
    setting(name).and_then(|v| v.trim().parse().ok()).unwrap_or(fallback)
}

// ---- the default browser ----

/// Puts Search on Windows' list of browsers, for this person only. Picking it
/// there is theirs to do: Windows lets no app take the place itself.
pub fn register_browser() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let exe = exe.display().to_string();
    let (open, icon) = (format!("\"{exe}\" \"%1\""), format!("{exe},0"));
    let client = "Software\\Clients\\StartMenuInternet\\Search";
    let can = format!("{client}\\Capabilities");
    let class = "Software\\Classes\\SearchHTML";
    let mut values = vec![
        (class.to_string(), "", "Search HTML Document"),
        (format!("{class}\\DefaultIcon"), "", icon.as_str()),
        (format!("{class}\\shell\\open\\command"), "", open.as_str()),
        (client.to_string(), "", "Search"),
        (format!("{client}\\DefaultIcon"), "", icon.as_str()),
        (format!("{client}\\shell\\open\\command"), "", open.as_str()),
        (can.clone(), "ApplicationName", "Search"),
        (can.clone(), "ApplicationDescription", "A browser with nothing in the way."),
        (can.clone(), "ApplicationIcon", icon.as_str()),
    ];
    for name in ["http", "https"] {
        values.push((format!("{can}\\URLAssociations"), name, "SearchHTML"));
    }
    for name in [".htm", ".html"] {
        values.push((format!("{can}\\FileAssociations"), name, "SearchHTML"));
    }
    // Last: the list points at Search only once all of the above is there.
    values.push(("Software\\RegisteredApplications".into(), "Search", can.as_str()));
    values.iter().all(|(key, name, value)| {
        let (key, name, value) = (wide(key), wide(name), wide(value));
        let status = unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, value.as_ptr().cast(), (value.len() * 2) as u32)
        };
        status == ERROR_SUCCESS
    })
}

/// Whether links open in Search.
pub fn is_default_browser() -> bool {
    let key = wide("Software\\Microsoft\\Windows\\Shell\\Associations\\UrlAssociations\\https\\UserChoice");
    let name = wide("ProgId");
    let mut buf = [0u16; 128];
    let mut size = (buf.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut size)
    };
    status == ERROR_SUCCESS && from_wide(&buf) == "SearchHTML"
}
