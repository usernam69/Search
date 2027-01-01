//! Extensions from the Chrome Web Store, in Search's own words.
//!
//! The store's "Add to …" button is caught on the page (see `STORE_SCRIPT`),
//! so WebView2's own Edge prompt never shows. Search asks instead, fetches the
//! extension's package from Google's update server, unpacks it into
//! `%LOCALAPPDATA%\Search\Extensions\<id>`, and hands the folder to WebView2.

use std::cell::RefCell;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, WM_APP};

use crate::store;

/// Posted to a window: wParam `ASK` (a page asked to add one), `FETCHED` (a
/// download finished) or `NOTICE` (something to tell the person).
pub const MESSAGE: u32 = WM_APP + 4;
pub const ASK: usize = 0;
pub const FETCHED: usize = 1;
pub const NOTICE: usize = 2;

/// Runs on every page; does something only on the Chrome Web Store. The
/// button says "Add to Search", and pressing it asks Search, not the engine.
pub const STORE_SCRIPT: &str = r#"(function () {
  if (location.hostname !== "chromewebstore.google.com") return;
  var label = /^\s*(Add to (Chrome|Microsoft Edge)|Get)\s*$/;
  function relabel(root) {
    (root.querySelectorAll ? root.querySelectorAll("button span, button") : []).forEach(function (el) {
      if (el.childElementCount === 0 && label.test(el.textContent)) el.textContent = "Add to Search";
    });
  }
  new MutationObserver(function () { relabel(document); }).observe(document, { childList: true, subtree: true });
  document.addEventListener("click", function (e) {
    var button = e.target.closest && e.target.closest("button");
    if (!button || !/Add to (Search|Chrome|Microsoft Edge)/.test(button.textContent)) return;
    var m = location.pathname.match(/\/detail\/(?:[^/]+\/)?([a-p]{32})/);
    if (!m) return;
    e.preventDefault();
    e.stopImmediatePropagation();
    var h1 = document.querySelector("h1");
    window.chrome.webview.postMessage("add-extension:" + m[1] + ":" + (h1 ? h1.textContent.trim() : ""));
  }, true);
})();"#;

/// An extension id: 32 letters from a to p.
pub fn is_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| (b'a'..=b'p').contains(&b))
}

pub fn folder(id: &str) -> PathBuf {
    store::file("Extensions").join(id)
}

thread_local! {
    static ASKED: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
    static NOTICES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}
static FETCHED_LIST: Mutex<Vec<(String, Result<PathBuf, String>)>> = Mutex::new(Vec::new());
/// The ids being fetched now.
static BUSY: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Marks `id` as being fetched; false if it already is.
fn start(id: &str) -> bool {
    let mut busy = BUSY.lock().unwrap();
    if busy.iter().any(|b| b == id) {
        return false;
    }
    busy.push(id.to_string());
    true
}

/// A page asked to add `id`; the window asks the person once this event is over.
pub fn ask(hwnd: HWND, id: String, name: String) {
    ASKED.with(|a| *a.borrow_mut() = Some((id, name)));
    unsafe { PostMessageW(hwnd, MESSAGE, ASK, 0) };
}

pub fn take_asked() -> Option<(String, String)> {
    ASKED.with(|a| a.borrow_mut().take())
}

pub fn notice(hwnd: HWND, text: String) {
    NOTICES.with(|n| n.borrow_mut().push(text));
    unsafe { PostMessageW(hwnd, MESSAGE, NOTICE, 0) };
}

pub fn take_notices() -> Vec<String> {
    NOTICES.with(|n| std::mem::take(&mut *n.borrow_mut()))
}

/// Fetches and unpacks `id` off the UI thread, then tells `hwnd`.
pub fn fetch(hwnd: HWND, id: String, name: String) {
    // Two fetches of one id would write the same files at once.
    if !start(&id) {
        return;
    }
    let hwnd = hwnd as isize;
    std::thread::spawn(move || {
        let result = download(&id);
        BUSY.lock().unwrap().retain(|b| *b != id);
        FETCHED_LIST.lock().unwrap().push((name, result));
        // The window that asked may have closed meanwhile: then any other.
        unsafe {
            if PostMessageW(hwnd as HWND, MESSAGE, FETCHED, 0) == 0 {
                let class = crate::wide::wide(crate::window::CLASS);
                let other = FindWindowW(class.as_ptr(), std::ptr::null());
                if !other.is_null() {
                    PostMessageW(other, MESSAGE, FETCHED, 0);
                }
            }
        }
    });
}

pub fn take_fetched() -> Vec<(String, Result<PathBuf, String>)> {
    std::mem::take(&mut *FETCHED_LIST.lock().unwrap())
}

/// The zip inside a CRX package (version 2 or 3), after its signed header.
pub fn crx_zip(b: &[u8]) -> Option<&[u8]> {
    let u32_at = |i: usize| b.get(i..i + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize);
    if b.get(0..4)? != b"Cr24" {
        return None;
    }
    let start = match u32_at(4)? {
        3 => 12 + u32_at(8)?,
        2 => 16 + u32_at(8)? + u32_at(12)?,
        _ => return None,
    };
    b.get(start..).filter(|z| z.starts_with(b"PK"))
}

fn run(program: &str, args: &[&std::ffi::OsStr]) -> Result<(), String> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // By its full path: by name, a copy beside Search would be run instead.
    let system = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from("C:\\Windows"), PathBuf::from).join("System32");
    let status = Command::new(system.join(program)).args(args).creation_flags(CREATE_NO_WINDOW).status().map_err(|e| format!("{program}: {e}"))?;
    if status.success() { Ok(()) } else { Err(format!("{program} failed ({status})")) }
}

/// Fetches and unpacks `id`; whatever it leaves behind goes when it fails.
fn download(id: &str) -> Result<PathBuf, String> {
    let dir = folder(id);
    // An extension already there runs from this folder: unpacking over it would break it.
    if dir.join("manifest.json").exists() {
        return Err("It is already in Search.".into());
    }
    let result = unpack(id, &dir);
    let _ = std::fs::remove_file(dir.with_extension("crx"));
    let _ = std::fs::remove_file(dir.with_extension("zip"));
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    result
}

fn unpack(id: &str, dir: &Path) -> Result<PathBuf, String> {
    let dir = dir.to_path_buf();
    let crx = dir.with_extension("crx");
    let zip = dir.with_extension("zip");
    std::fs::create_dir_all(dir.parent().unwrap_or(Path::new("."))).map_err(|e| e.to_string())?;
    let url = format!(
        "https://clients2.google.com/service/update2/crx?response=redirect&prodversion=140.0&acceptformat=crx2,crx3&x=id%3D{id}%26uc"
    );
    // curl.exe and tar.exe ship with Windows 10 and later.
    run("curl.exe", &["-fsSL".as_ref(), "-o".as_ref(), crx.as_os_str(), url.as_ref()])?;
    let bytes = std::fs::read(&crx).map_err(|e| e.to_string())?;
    let body = crx_zip(&bytes).ok_or("The store sent something that is not an extension.")?;
    std::fs::write(&zip, body).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    run("tar.exe", &["-xf".as_ref(), zip.as_os_str(), "-C".as_ref(), dir.as_os_str()])?;
    // The store's signatures; an unpacked extension may not carry them.
    let _ = std::fs::remove_dir_all(dir.join("_metadata"));
    if !dir.join("manifest.json").exists() {
        return Err("The package has no manifest.".into());
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        assert!(is_id("abcdefghijklmnopabcdefghijklmnop"));
        assert!(!is_id("abcdefghijklmnopabcdefghijklmnoq"));
        assert!(!is_id("../../windows"));
    }

    #[test]
    fn one_fetch_per_id() {
        assert!(start("test-id"));
        assert!(!start("test-id"));
        BUSY.lock().unwrap().retain(|b| b != "test-id");
        assert!(start("test-id"));
    }

    #[test]
    fn crx3_and_crx2() {
        let mut v3 = b"Cr24".to_vec();
        v3.extend(3u32.to_le_bytes());
        v3.extend(2u32.to_le_bytes());
        v3.extend(b"hhPKzip");
        assert_eq!(crx_zip(&v3), Some(&b"PKzip"[..]));
        let mut v2 = b"Cr24".to_vec();
        v2.extend(2u32.to_le_bytes());
        v2.extend(1u32.to_le_bytes());
        v2.extend(1u32.to_le_bytes());
        v2.extend(b"kSPKzip");
        assert_eq!(crx_zip(&v2), Some(&b"PKzip"[..]));
        assert_eq!(crx_zip(b"PKnot a crx"), None);
    }
}

// ---- the prompt ----
//
// Search's own "Add … ?" box, drawn like the engine's: a dark panel at the top
// of the page with "Add extension" and a blue "Cancel". It is a window of the
// app's, so the page under it cannot press its buttons.

use windows_sys::Win32::Foundation::{LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::{ClientToScreen, InvalidateRect};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::theme::{self, Align, Colour, Rect};
use crate::wide::wide;

struct Prompt {
    hwnd: HWND,
    owner: HWND,
    id: String,
    name: String,
    scale: f64,
    /// 0 "Add extension", 1 "Cancel", under the pointer.
    hot: Option<usize>,
    /// The one the keys are on.
    focus: usize,
}

thread_local! {
    static PROMPT: RefCell<Option<Prompt>> = const { RefCell::new(None) };
}

const WIDTH: f64 = 448.0;
const HEIGHT: f64 = 150.0;

fn question(name: &str) -> String {
    if name.is_empty() { "Add this extension to Search?".into() } else { format!("Add \u{201c}{name}\u{201d} to Search?") }
}

/// The two buttons, in the prompt's own pixels: "Add extension", "Cancel".
fn buttons(scale: f64) -> [Rect; 2] {
    let s = |v: f64| v * scale;
    let (h, y) = (s(32.0), s(HEIGHT - 20.0 - 32.0));
    let cancel = Rect::new(s(WIDTH - 20.0 - 72.0), y, s(72.0), h);
    let add = Rect::new(cancel.x - s(8.0) - s(112.0), y, s(112.0), h);
    [add, cancel]
}

/// Shows the prompt at the top of `page` (client pixels of `owner`).
pub fn prompt(owner: HWND, page: RECT, id: String, name: String) {
    close(false);
    let class = wide("SearchPrompt");
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let wc = WNDCLASSW {
            lpfnWndProc: Some(prompt_proc),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);
        let scale = GetDpiForWindow(owner) as f64 / 96.0;
        let (w, h) = ((WIDTH * scale) as i32, (HEIGHT * scale) as i32);
        let mut at = POINT { x: (page.left + page.right - w) / 2, y: page.top + (8.0 * scale) as i32 };
        ClientToScreen(owner, &mut at);
        let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, class.as_ptr(), wide("Search").as_ptr(), WS_POPUP, at.x, at.y, w, h, owner, std::ptr::null_mut(), instance, std::ptr::null());
        if hwnd.is_null() {
            return;
        }
        let round: i32 = 2; // DWMWCP_ROUND
        DwmSetWindowAttribute(hwnd, 33, (&round as *const i32).cast(), 4);
        PROMPT.with(|p| *p.borrow_mut() = Some(Prompt { hwnd, owner, id, name, scale, hot: None, focus: 1 }));
        ShowWindow(hwnd, SW_SHOW);
        SetFocus(hwnd);
    }
}

/// Puts the prompt away; `add` goes on to fetch the extension.
fn close(add: bool) {
    let Some(p) = PROMPT.with(|p| p.borrow_mut().take()) else { return };
    unsafe { DestroyWindow(p.hwnd) };
    if add {
        fetch(p.owner, p.id, p.name);
    }
}

unsafe extern "system" fn prompt_proc(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let (x, y) = ((l & 0xFFFF) as i16 as f64, ((l >> 16) & 0xFFFF) as i16 as f64);
    match message {
        WM_PAINT => {
            let Some((name, scale, hot, focus)) = PROMPT.with(|p| p.borrow().as_ref().map(|p| (p.name.clone(), p.scale, p.hot, p.focus))) else {
                return DefWindowProcW(hwnd, message, w, l);
            };
            theme::paint_window(hwnd, (WIDTH * scale) as i32, (HEIGHT * scale) as i32, |g| paint(g, &name, scale, hot, focus));
            0
        }
        WM_MOUSEMOVE => {
            let changed = PROMPT.with(|p| {
                let mut p = p.borrow_mut();
                let p = p.as_mut()?;
                let hot = buttons(p.scale).iter().position(|r| r.contains(x, y));
                (hot != p.hot).then(|| p.hot = hot)
            });
            if changed.is_some() {
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
            0
        }
        WM_LBUTTONUP => {
            let hit = PROMPT.with(|p| p.borrow().as_ref().and_then(|p| buttons(p.scale).iter().position(|r| r.contains(x, y))));
            match hit {
                Some(0) => close(true),
                Some(_) => close(false),
                None => {}
            }
            0
        }
        // The keys start on the blue button, as the engine's do: Cancel.
        WM_KEYDOWN => {
            match w as u16 {
                VK_ESCAPE => close(false),
                VK_RETURN | VK_SPACE => {
                    let focus = PROMPT.with(|p| p.borrow().as_ref().map(|p| p.focus));
                    close(focus == Some(0));
                }
                VK_TAB | VK_LEFT | VK_RIGHT => {
                    PROMPT.with(|p| {
                        if let Some(p) = p.borrow_mut().as_mut() {
                            p.focus = 1 - p.focus;
                        }
                    });
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
                _ => {}
            }
            0
        }
        // Clicking anywhere else puts it away, like the engine's bubble.
        WM_ACTIVATE if (w & 0xFFFF) as u32 == WA_INACTIVE => {
            if PROMPT.with(|p| p.borrow().as_ref().is_some_and(|p| p.hwnd == hwnd)) {
                close(false);
            }
            0
        }
        _ => DefWindowProcW(hwnd, message, w, l),
    }
}

fn paint(g: &theme::Gfx, name: &str, scale: f64, hot: Option<usize>, focus: usize) {
    let t = theme::get();
    let s = |v: f64| v * scale;
    let dark = t.dark;
    let (back, ink, edge) = if dark {
        (Colour::grey(0.13), Colour::grey(1.0), Colour::grey(0.42))
    } else {
        (Colour::grey(1.0), Colour::grey(0.1), Colour::grey(0.55))
    };
    let blue = Colour::rgb(0.157, 0.384, 0.851);
    let (w, h) = (s(WIDTH), s(HEIGHT));
    g.fill(Rect::new(0.0, 0.0, w, h), back);

    // The extension's mark, then the question beside it.
    let icon = Rect::new(s(20.0), s(20.0), s(32.0), s(32.0));
    g.round_rect(icon, s(6.0), if dark { Colour::grey(0.22) } else { Colour::grey(0.93) });
    g.text("\u{EA86}", t.symbol, ink, icon, Align::Centre, false);
    g.paragraph(&question(name), t.heading, ink, Rect::new(s(66.0), s(18.0), w - s(86.0), s(52.0)));

    let [add, cancel] = buttons(scale);
    let add_fill = match (hot == Some(0), dark) {
        (true, true) => Colour::grey(0.2),
        (true, false) => Colour::grey(0.95),
        _ => back,
    };
    g.round_rect(add, s(4.0), add_fill);
    g.round_rect_stroke(add, s(4.0), edge, 1.0);
    g.text("Add extension", t.title, ink, add, Align::Centre, false);
    let cancel_fill = if hot == Some(1) { Colour::rgb(0.13, 0.33, 0.75) } else { blue };
    g.round_rect(cancel, s(4.0), cancel_fill);
    g.text("Cancel", t.title, Colour::grey(1.0), cancel, Align::Centre, false);
    let on = [add, cancel][focus];
    let ring = Rect::new(on.x - s(3.0), on.y - s(3.0), on.w + s(6.0), on.h + s(6.0));
    g.round_rect_stroke(ring, s(6.0), ink, s(1.5));
}
