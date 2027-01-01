//! A window: a column of tabs down the left, the page as a card beside it, and
//! one field. Typing an address gets you a page; there is nothing else to
//! learn and nothing else to press.
//!
//! Windows' own caption is not drawn. The column's band takes the title bar's
//! place, with close, minimise and zoom as three lights at its left, and back,
//! forward and reload at its right.
//!
//! The page is WebView2's child window, which Windows composites above everything
//! the window paints. So while the field is up its shape is cut out of the
//! page, and the window's own painting shows there.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::{DwmExtendFrameIntoClientArea, DwmSetWindowAttribute};
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::data::{bookmarks, downloads, history, session, Bookmark, ClosedTab, Session, SessionTab};
use crate::theme::{metrics, Align, Colour, Gfx, Glyph, Rect};
use crate::wide::{from_wide, wide};
use crate::{address, app, engine, extensions, import, internal, shield, store, theme};

pub type TabId = u64;

pub const CLASS: &str = "SearchBrowserWindow";
const SESSION_TIMER: usize = 1;
const CARET_TIMER: usize = 2;
/// Takes the word at the foot of the column away again.
const NOTE_TIMER: usize = 3;
/// Turns the ring on the tabs that are loading.
const SPIN_TIMER: usize = 4;
const MAX_SUGGESTIONS: usize = 7;
/// The workspaces: each window shows one's tabs at a time.
const SPACES: [&str; 3] = ["Home", "School", "Work"];

// ---- a tab ----

/// One page, and what the row says about it. A tab restored from last session
/// costs nothing until it is picked: it is a row and an address, and the page
/// is made when it is first shown.
#[derive(Clone, Debug, Default)]
pub struct Tab {
    pub id: TabId,
    /// The page on screen, empty until it has one.
    pub url: String,
    /// The page's own title.
    pub title: String,
    /// The name you gave the tab, when you gave it one.
    pub name: String,
    /// The letter a pinned tab shows; empty if not pinned.
    pub pin: String,
    /// A pin's own page, the one it was pinned at.
    pub home: String,
    /// "settings", "history"… for one of the app's pages.
    pub internal: String,
    pub loading: bool,
    pub can_back: bool,
    pub can_forward: bool,
    pub muted: bool,
    /// Its workspace, a place in `SPACES`.
    pub space: u8,
    /// Restored, not yet woken: no browser yet.
    pub asleep: bool,
    pub crashed: bool,
    /// The site's icon, once the page has said what it is.
    pub icon: Option<std::rc::Rc<theme::Icon>>,
    /// The tab a link opened this one from: closing this goes back to it.
    pub opener: TabId,
}

impl Tab {
    pub fn shown_title(&self) -> String {
        if !self.name.is_empty() {
            self.name.clone()
        } else if !self.title.is_empty() {
            self.title.clone()
        } else if self.is_internal() {
            internal::title(&self.internal).into()
        } else if !self.url.is_empty() {
            address::pretty(&self.url)
        } else {
            "New Tab".into()
        }
    }
    pub fn shown_url(&self) -> String {
        if self.is_internal() {
            internal::url(&self.internal)
        } else {
            self.url.clone()
        }
    }
    pub fn is_pinned(&self) -> bool {
        !self.pin.is_empty()
    }
    pub fn is_internal(&self) -> bool {
        !self.internal.is_empty()
    }
}

thread_local! {
    static NEXT_TAB: Cell<TabId> = const { Cell::new(1) };
    static WINDOWS: RefCell<Vec<*mut BrowserWindow>> = const { RefCell::new(Vec::new()) };
    /// Windows that have been destroyed, freed when the message loop comes
    /// back round with none of their methods on the stack.
    static GRAVE: RefCell<Vec<Box<BrowserWindow>>> = const { RefCell::new(Vec::new()) };
    static QUITTING: Cell<bool> = const { Cell::new(false) };
}

fn next_tab_id() -> TabId {
    NEXT_TAB.with(|n| {
        let id = n.get();
        n.set(id + 1);
        id
    })
}

// ---- the windows that exist ----

fn live() -> Vec<*mut BrowserWindow> {
    WINDOWS.with(|w| w.borrow().clone())
}

fn is_live(window: *mut BrowserWindow) -> bool {
    WINDOWS.with(|w| w.borrow().contains(&window))
}

/// Something done to every window, as a setting changes.
pub fn each(f: impl Fn(&mut BrowserWindow)) {
    for w in live() {
        if is_live(w) {
            f(unsafe { &mut *w });
        }
    }
}

fn window_of_tab(tab: TabId) -> Option<*mut BrowserWindow> {
    live().into_iter().find(|&w| unsafe { (*w).tabs.iter().any(|t| t.id == tab) })
}

/// What a page says, given to the window its tab is in, if both still exist.
pub fn with_tab<R>(tab: TabId, f: impl FnOnce(&mut BrowserWindow) -> R) -> Option<R> {
    window_of_tab(tab).map(|w| f(unsafe { &mut *w }))
}

pub fn hwnd_for_tab(tab: TabId) -> Option<HWND> {
    window_of_tab(tab).map(|w| unsafe { (*w).hwnd })
}

/// The window the user is in, or the newest one.
pub fn front() -> Option<*mut BrowserWindow> {
    let fg = unsafe { GetForegroundWindow() };
    let list = live();
    list.iter().copied().find(|&w| unsafe { (*w).hwnd } == fg).or_else(|| list.last().copied())
}

/// Frees windows destroyed since the last time round the loop.
pub fn reap() {
    let dead = GRAVE.with(|g| std::mem::take(&mut *g.borrow_mut()));
    drop(dead);
}

/// A window of its own, with last session's tabs when `restore`.
pub fn open(restore: bool) -> Option<*mut BrowserWindow> {
    open_as(restore, false)
}

fn open_as(restore: bool, private: bool) -> Option<*mut BrowserWindow> {
    let window = Box::into_raw(Box::new(BrowserWindow { private, ..Default::default() }));
    if unsafe { (*window).create(restore) } {
        unsafe { (*window).show_and_focus() };
        Some(window)
    } else {
        store::log(&format!("window could not be made: {}", unsafe { GetLastError() }));
        WINDOWS.with(|w| w.borrow_mut().retain(|&x| x != window));
        drop(unsafe { Box::from_raw(window) });
        None
    }
}

/// Quit: every window's session is written, then the app closes.
pub fn quit(ask_first: bool) {
    if ask_first && app::confirm_quit() {
        let owner = front().map(|w| unsafe { (*w).hwnd }).unwrap_or(null_mut());
        let text = wide("Close Search and its tabs?");
        let caption = wide("Search");
        let answer = unsafe { MessageBoxW(owner, text.as_ptr(), caption.as_ptr(), MB_OKCANCEL | MB_ICONQUESTION | MB_DEFBUTTON2) };
        if answer != IDOK {
            return;
        }
    }
    QUITTING.with(|q| q.set(true));
    write_session();
    for w in live() {
        if is_live(w) {
            unsafe { (*w).close_now() };
        }
    }
    engine::shutdown();
}

/// The session is every window's tabs, so a second window's tabs come back
/// too rather than overwriting the first's.
fn write_session() {
    let mut shape = Session::default();
    let front = front();
    // With only private windows left, the last session stands.
    if live().iter().all(|&w| unsafe { (*w).private }) {
        return;
    }
    for w in live() {
        let w = unsafe { &*w };
        if w.private {
            continue;
        }
        for (i, tab) in w.tabs.iter().enumerate() {
            if tab.is_internal() || tab.url.is_empty() {
                continue;
            }
            if Some(w as *const _ as *mut BrowserWindow) == front && Some(i) == w.active {
                shape.active = shape.tabs.len() as i64;
            }
            shape.tabs.push(SessionTab {
                url: tab.url.clone(),
                title: tab.shown_title(),
                pin: tab.pin.clone(),
                name: tab.name.clone(),
                home: tab.home.clone(),
                muted: tab.muted,
                space: tab.space,
            });
        }
    }
    // Written even when there is nothing to restore: a session left over from
    // last time would otherwise bring back tabs that were closed.
    session::write(&shape);
}

// ---- the window ----

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Hot {
    #[default]
    None,
    Row,
    Pin,
    Plus,
    Back,
    Forward,
    Reload,
    Field,
    Minimise,
    Maximise,
    Close,
    Home,
    Marks,
    Menu,
    /// The column's right edge, which widens it.
    Edge,
}

/// The places at the foot of the column, in order.
const FOOT: [Hot; 3] = [Hot::Home, Hot::Marks, Hot::Menu];

/// What the held button is moving.
#[derive(Clone, Copy, Default, PartialEq)]
enum Drag {
    #[default]
    None,
    Field,
    Edge,
    Tab(TabId),
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Place,
    Search,
    History,
    Bookmark,
    Open,
}

#[derive(Clone)]
struct Suggestion {
    title: String,
    detail: String,
    url: String,
    kind: Kind,
}

#[derive(Default)]
struct Layout {
    column: Rect,
    page: Rect,
    field: Rect,
    /// The page's address in the column, when it is always shown.
    address: Rect,
    new_tab: Rect,
    pins: Vec<Rect>,
    rows: Vec<Rect>,
    /// Where the rows show; those scrolled past it do not.
    list: Rect,
    /// How far the rows can scroll.
    most: f64,
    /// Back, forward, reload.
    doors: Vec<Rect>,
    /// Minimise, maximise, close.
    caption: Vec<Rect>,
    /// Home, bookmarks and the menu, at the foot of the column.
    foot: Vec<Rect>,
}

#[derive(Default)]
pub struct BrowserWindow {
    pub hwnd: HWND,
    width: i32,
    height: i32,
    scale: f64,
    dark: bool,

    tabs: Vec<Tab>,
    active: Option<usize>,
    /// The workspace on screen, and the tab each was last left on.
    space: u8,
    left_on: [TabId; 3],
    /// Two tabs that show side by side, left then right, while either is picked.
    split: Option<(TabId, TabId)>,
    column_width: i32,
    lay: Layout,
    /// How far the rows are scrolled.
    scroll: f64,
    /// The next layout brings the tab on screen into view.
    reveal: bool,
    /// The page on screen is bookmarked.
    kept_page: bool,
    /// A word at the foot of the column on what a key just did.
    note: String,
    spin: u32,
    /// Windows' own tooltip, and the text it was last given.
    tip: HWND,
    tip_text: Vec<u16>,
    drag: Drag,

    field_shown: bool,
    /// The field is looking through the open tabs, not for an address.
    tab_search: bool,
    field_focused: bool,
    field_text: Vec<char>,
    caret: usize,
    /// The other end of what is selected; the caret itself when nothing is.
    anchor: usize,
    /// The first half of a character that WM_CHAR sends in two.
    half: u16,
    caret_on: bool,
    field_scroll: f64,
    suggestions: Vec<Suggestion>,
    /// Read from disk when the field comes up, not on every keystroke.
    kept: Vec<Bookmark>,
    picked: Option<usize>,

    /// A private window: no history, no session, no closed tabs.
    pub private: bool,
    hot: Hot,
    hot_index: Option<usize>,
    /// The pointer is over the hot row's close button.
    hot_close: bool,
    tracking: bool,
    closing: bool,
}

fn lo(l: isize) -> i32 {
    (l & 0xFFFF) as u16 as i16 as i32
}
fn hi(l: isize) -> i32 {
    ((l >> 16) & 0xFFFF) as u16 as i16 as i32
}

unsafe extern "system" fn wndproc(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        let cs = l as *const CREATESTRUCTW;
        let window = (*cs).lpCreateParams as *mut BrowserWindow;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, window as isize);
        // The handle is only known to the message until CreateWindowExW
        // returns, so the window takes it here.
        (*window).hwnd = hwnd;
        WINDOWS.with(|list| list.borrow_mut().push(window));
    }
    let window = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut BrowserWindow;
    if window.is_null() {
        return DefWindowProcW(hwnd, message, w, l);
    }
    if message == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        WINDOWS.with(|list| list.borrow_mut().retain(|&x| x != window));
        GRAVE.with(|g| g.borrow_mut().push(Box::from_raw(window)));
        return DefWindowProcW(hwnd, message, w, l);
    }
    (*window).handle(message, w, l)
}

fn register_class() {
    thread_local!(static DONE: Cell<bool> = const { Cell::new(false) });
    if DONE.with(|d| d.replace(true)) {
        return;
    }
    let class = wide(CLASS);
    let icon = wide("IDI_APP");
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hIcon: LoadImageW(instance, icon.as_ptr(), IMAGE_ICON, 0, 0, LR_DEFAULTSIZE) as HICON,
            hIconSm: LoadImageW(instance, icon.as_ptr(), IMAGE_ICON, 16, 16, 0) as HICON,
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassExW(&wc);
    }
}

/// Where a maximised window goes on `monitor`: its work area, less two
/// pixels on any edge with a taskbar that hides itself, or that taskbar could
/// never come back out over the window.
fn maximised_rect(monitor: HMONITOR) -> Option<RECT> {
    use windows_sys::Win32::UI::Shell::{SHAppBarMessage, ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETAUTOHIDEBAREX, APPBARDATA};
    unsafe {
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(monitor, &mut mi) == 0 {
            return None;
        }
        let mut r = mi.rcWork;
        let m = mi.rcMonitor;
        if (r.left, r.top, r.right, r.bottom) == (m.left, m.top, m.right, m.bottom) {
            for edge in [ABE_LEFT, ABE_TOP, ABE_RIGHT, ABE_BOTTOM] {
                let mut bar: APPBARDATA = std::mem::zeroed();
                bar.cbSize = std::mem::size_of::<APPBARDATA>() as u32;
                bar.uEdge = edge;
                bar.rc = m;
                if SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut bar) != 0 {
                    match edge {
                        ABE_LEFT => r.left += 2,
                        ABE_TOP => r.top += 2,
                        ABE_RIGHT => r.right -= 2,
                        _ => r.bottom -= 2,
                    }
                }
            }
        }
        Some(r)
    }
}

pub fn system_dark() -> bool {
    let key = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let name = wide("AppsUseLightTheme");
    let mut value: u32 = 1;
    let mut size = 4u32;
    let ok = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD, null_mut(), (&mut value as *mut u32).cast(), &mut size)
    };
    ok == 0 && value == 0
}

/// Menus follow Search's light or dark, not only Windows'. The two calls have
/// no names, only numbers, and every Windows since 1903 has them.
fn dark_menus(dark: bool) {
    unsafe {
        let library = LoadLibraryW(wide("uxtheme.dll").as_ptr());
        if library.is_null() {
            return;
        }
        let (mode, flush) = (GetProcAddress(library, 135 as *const u8), GetProcAddress(library, 136 as *const u8));
        if let (Some(mode), Some(flush)) = (mode, flush) {
            let mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(mode);
            let flush: unsafe extern "system" fn() = std::mem::transmute(flush);
            mode(if dark { 2 } else { 3 }); // ForceDark, ForceLight
            flush();
        }
    }
}

/// Whether Windows is set to show movement.
fn animations() -> bool {
    let mut on: i32 = 1;
    unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&mut on as *mut i32).cast(), 0) };
    on != 0
}

/// The start of the word before `at`, or the end of the one after it. The
/// marks between the parts of an address end a word too.
fn word_edge(text: &[char], mut at: usize, back: bool) -> usize {
    let from = at;
    let next = |at: usize| if back { at.checked_sub(1).map(|i| text[i]) } else { text.get(at).copied() };
    let step = |at: usize| if back { at - 1 } else { at + 1 };
    while next(at).is_some_and(char::is_whitespace) {
        at = step(at);
    }
    while next(at).is_some_and(|c| !c.is_whitespace() && !"/.?&=#".contains(c)) {
        at = step(at);
    }
    if at == from && next(at).is_some() {
        at = step(at);
    }
    at
}

impl BrowserWindow {
    fn px(&self, points: f64) -> f64 {
        (points * self.scale + 0.5).floor()
    }

    fn create(&mut self, restore: bool) -> bool {
        register_class();
        self.scale = 1.0;
        self.column_width = store::setting_int("sidebar.width", metrics::SIDE).clamp(metrics::SIDE_MIN, metrics::SIDE_MAX);

        let mut frame = RECT { left: 0, top: 0, right: 1180, bottom: 780 };
        if let Some(saved) = store::setting("window.frame") {
            let n: Vec<i32> = saved.split(',').filter_map(|p| p.trim().parse().ok()).collect();
            if n.len() == 4 && n[2] - n[0] > 400 && n[3] - n[1] > 300 {
                frame = RECT { left: n[0], top: n[1], right: n[2], bottom: n[3] };
            }
        }
        // The window opens inside the monitor's work area: a taskbar along the
        // top or the left would otherwise sit over the band.
        unsafe {
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(MonitorFromRect(&frame, MONITOR_DEFAULTTONEAREST), &mut info) != 0 {
                let work = info.rcWork;
                let w = (frame.right - frame.left).min(work.right - work.left);
                let h = (frame.bottom - frame.top).min(work.bottom - work.top);
                if frame.left < work.left || frame.top < work.top || frame.left + w > work.right || frame.top + h > work.bottom {
                    frame.left = work.left + (work.right - work.left - w).max(0) / 2;
                    frame.top = work.top + (work.bottom - work.top - h).max(0) / 2;
                }
                frame.right = frame.left + w;
                frame.bottom = frame.top + h;
            }
        }

        let class = wide(CLASS);
        let title = wide("Search");
        // No caption: the app draws the band where the title bar would be.
        // The frame stays, so resizing, snapping, Alt+Space and the shadow all
        // still work.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_APPWINDOW,
                class.as_ptr(),
                title.as_ptr(),
                WS_POPUP | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_SYSMENU | WS_CLIPCHILDREN,
                frame.left,
                frame.top,
                frame.right - frame.left,
                frame.bottom - frame.top,
                null_mut(),
                null_mut(),
                GetModuleHandleW(std::ptr::null()),
                self as *mut _ as *const _,
            )
        };
        if hwnd.is_null() {
            return false;
        }
        self.scale = unsafe { GetDpiForWindow(hwnd) } as f64 / 96.0;
        if self.scale <= 0.0 {
            self.scale = 1.0;
        }
        unsafe {
            let corner: i32 = 2; // DWMWCP_ROUND
            DwmSetWindowAttribute(hwnd, 33, (&corner as *const i32).cast(), 4);
            // One tool, moved to whatever the pointer is on.
            let class = wide("tooltips_class32");
            self.tip = CreateWindowExW(WS_EX_TOPMOST, class.as_ptr(), std::ptr::null(), WS_POPUP | TTS_ALWAYSTIP | TTS_NOPREFIX, 0, 0, 0, 0, hwnd, null_mut(), GetModuleHandleW(std::ptr::null()), std::ptr::null());
            SendMessageW(self.tip, TTM_ADDTOOLW, 0, &self.tool(Rect::default()) as *const _ as LPARAM);
            SendMessageW(self.tip, TTM_SETMAXTIPWIDTH, 0, self.px(420.0) as LPARAM);
        }
        self.apply_theme();

        if restore {
            let shape = session::read();
            for entry in &shape.tabs {
                let id = next_tab_id();
                self.tabs.push(Tab {
                    id,
                    url: entry.url.clone(),
                    title: entry.title.clone(),
                    name: entry.name.clone(),
                    pin: entry.pin.clone(),
                    home: entry.home.clone(),
                    muted: entry.muted,
                    space: entry.space.min(2),
                    // Costs nothing until it is picked: no browser, no process.
                    asleep: true,
                    ..Default::default()
                });
            }
            if !self.tabs.is_empty() {
                self.select_tab((shape.active.max(0) as usize).min(self.tabs.len() - 1));
            }
        }
        if self.tabs.is_empty() {
            // The very first window of a new copy says hello, once.
            let first = !store::setting_bool("welcome.shown", false);
            store::set_bool("welcome.shown", true);
            self.add_internal_page(if first { "setup" } else { "newtab" }, false);
        }
        let mut client = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        unsafe { GetClientRect(hwnd, &mut client) };
        self.width = client.right;
        self.height = client.bottom;
        self.relayout();
        unsafe { SetTimer(hwnd, SESSION_TIMER, 1200, None) };
        true
    }

    fn show_and_focus(&mut self) {
        unsafe {
            ShowWindow(self.hwnd, SW_SHOW);
            SetForegroundWindow(self.hwnd);
        }
        if let Some(tab) = self.active_tab() {
            if engine::has(tab.id) {
                engine::focus(tab.id);
            }
        }
    }

    /// The session is written and the window closes, its pages with it.
    pub fn close(&mut self) {
        write_session();
        self.close_now();
    }

    fn close_now(&mut self) {
        if self.closing {
            return;
        }
        self.closing = true;
        self.save_frame();
        let ids: Vec<TabId> = self.tabs.iter().map(|t| t.id).collect();
        for id in ids {
            engine::destroy(id);
        }
        unsafe { DestroyWindow(self.hwnd) };
    }

    fn save_frame(&self) {
        let mut frame = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        unsafe {
            // A maximised or minimised window keeps the frame it will come
            // back to, not the screen it fills.
            let mut place: WINDOWPLACEMENT = std::mem::zeroed();
            place.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
            if GetWindowPlacement(self.hwnd, &mut place) != 0 {
                frame = place.rcNormalPosition;
            } else if GetWindowRect(self.hwnd, &mut frame) == 0 {
                return;
            }
        }
        store::set_setting("window.frame", &format!("{},{},{},{}", frame.left, frame.top, frame.right, frame.bottom));
    }

    pub fn relayout(&mut self) {
        self.layout();
        self.update_page_bounds();
        self.redraw();
    }

    pub fn apply_theme_now(&mut self) {
        self.apply_theme();
        for tab in self.tabs.iter().filter(|t| t.is_internal() && engine::has(t.id)) {
            engine::load_internal(tab.id, &tab.internal);
        }
        self.relayout();
    }

    pub fn reload_shield(&mut self) {
        for tab in &self.tabs {
            if engine::has(tab.id) && !tab.is_internal() {
                engine::reload(tab.id);
            }
        }
    }

    fn apply_theme(&mut self) {
        let dark = match app::appearance().as_str() {
            "light" => false,
            "dark" => true,
            _ => system_dark(),
        };
        self.dark = dark;
        theme::build(self.scale, dark);
        dark_menus(dark);
        let look = wide(if dark { "DarkMode_Explorer" } else { "Explorer" });
        unsafe { SetWindowTheme(self.tip, look.as_ptr(), std::ptr::null()) };
        let t = theme::get();
        unsafe {
            let use_dark: i32 = dark as i32;
            DwmSetWindowAttribute(self.hwnd, 20, (&use_dark as *const i32).cast(), 4);
            // The window's own border, the same tone as the frame beside it.
            let border = t.palette.frame.colorref();
            DwmSetWindowAttribute(self.hwnd, 34, (&border as *const u32).cast(), 4);
            // Glass: Windows' acrylic behind the whole window, showing where
            // the column and the frame are painted see-through.
            let glass = app::glass();
            let backdrop: i32 = if glass { 3 } else { 1 }; // DWMSBT_TRANSIENTWINDOW, DWMSBT_NONE
            DwmSetWindowAttribute(self.hwnd, 38, (&backdrop as *const i32).cast(), 4);
            let m = if glass { -1 } else { 0 };
            let margins = MARGINS { cxLeftWidth: m, cxRightWidth: m, cyTopHeight: m, cyBottomHeight: m };
            DwmExtendFrameIntoClientArea(self.hwnd, &margins);
        }
        self.redraw();
    }

    /// The theme is shared; a window on another monitor or in another look
    /// makes it its own before it paints.
    fn own_theme(&self) {
        let t = theme::get();
        if (t.scale - self.scale).abs() > f64::EPSILON || t.dark != self.dark {
            theme::build(self.scale, self.dark);
        }
    }

    fn redraw(&self) {
        if !self.hwnd.is_null() {
            unsafe { InvalidateRect(self.hwnd, std::ptr::null(), 0) };
        }
    }

    fn update_title(&self) {
        let title = self.active_tab().map(|t| t.shown_title()).unwrap_or_else(|| "Search".into());
        let private = if self.private { " (Private)" } else { "" };
        let text = wide(&format!("{title} — Search{private}"));
        unsafe { SetWindowTextW(self.hwnd, text.as_ptr()) };
    }

    // ---- tabs ----

    fn active_tab(&self) -> Option<&Tab> {
        self.active.and_then(|i| self.tabs.get(i))
    }

    fn index_of(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    fn tab_mut(&mut self, id: TabId) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    pub fn tab_title(&self, id: TabId) -> Option<String> {
        self.tabs.iter().find(|t| t.id == id).map(|t| t.shown_title())
    }

    fn add_tab(&mut self, url: &str, background: bool) -> TabId {
        let id = next_tab_id();
        self.tabs.push(Tab { id, url: url.to_string(), space: self.space, ..Default::default() });
        if background {
            // Asleep until picked, like a restored tab.
            self.tabs.last_mut().unwrap().asleep = true;
            self.relayout();
        } else {
            self.select_tab(self.tabs.len() - 1);
        }
        id
    }

    fn add_internal_page(&mut self, page: &str, background: bool) -> TabId {
        let id = next_tab_id();
        let page = internal::path(page);
        self.tabs.push(Tab { id, title: internal::title(&page).into(), internal: page, space: self.space, ..Default::default() });
        if background {
            self.relayout();
        } else {
            self.select_tab(self.tabs.len() - 1);
        }
        id
    }

    /// One tab of each of the app's pages per window: asking again goes to the
    /// one already open.
    fn open_internal_page(&mut self, page: &str) {
        let page = internal::path(page);
        if let Some(i) = self.tabs.iter().position(|t| t.internal == page && t.space == self.space) {
            self.select_tab(i);
        } else {
            self.add_internal_page(&page, false);
        }
    }

    fn close_tab(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        let tab = self.tabs[index].clone();
        // A closed tab can come back with Ctrl+Shift+T.
        if !self.private && !tab.is_internal() && !tab.url.is_empty() {
            let mut closed = session::read_closed();
            closed.push(ClosedTab { url: tab.url.clone(), title: tab.shown_title(), index });
            if closed.len() > 25 {
                closed.remove(0);
            }
            session::write_closed(&closed);
        }
        engine::destroy(tab.id);
        let was_active = self.active == Some(index);
        self.tabs.remove(index);
        if let Some((a, b)) = self.split.filter(|&(a, b)| a == tab.id || b == tab.id) {
            // The other half leaves the screen too; picking it brings it back.
            let other = if a == tab.id { b } else { a };
            if was_active && engine::has(other) {
                engine::set_visible(other, false);
            }
            self.split = None;
        }
        // Back to the page whose link this was, else the neighbour, and never
        // out of the workspace.
        let same = |i: &usize| self.tabs[*i].space == tab.space;
        let next = self.index_of(tab.opener).filter(same).or_else(|| (index..self.tabs.len()).find(same)).or_else(|| (0..index.min(self.tabs.len())).rev().find(same));

        if self.tabs.is_empty() || (was_active && next.is_none()) {
            self.active = None;
            self.add_internal_page("newtab", false);
            return;
        }
        if was_active {
            self.active = None;
            self.select_tab(next.unwrap_or(0));
        } else {
            if let Some(a) = self.active {
                if index < a {
                    self.active = Some(a - 1);
                }
            }
            self.relayout();
        }
        self.update_title();
    }

    fn select_tab(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        let id = self.tabs[index].id;
        if self.active == Some(index) && engine::has(id) {
            self.attach(id);
            return;
        }
        let before = self.panes();
        self.active = Some(index);
        self.space = self.tabs[index].space;
        self.left_on[self.space as usize] = id;
        self.reveal = true;
        self.check_kept();
        for (old, _) in before {
            if engine::has(old) && !self.panes().iter().any(|p| p.0 == old) {
                engine::set_visible(old, false);
            }
        }
        self.show_panes();
        let open = self.in_order();
        if let Some(at) = open.iter().position(|&i| i == index) {
            let title = self.tabs[index].shown_title();
            self.announce(&format!("{title}, tab {} of {}, {}", at + 1, open.len(), SPACES[self.space as usize]));
        }
        if self.field_shown {
            self.show_field(false);
        }
        self.update_title();
        self.relayout();
        if !self.field_focused && engine::has(id) {
            engine::focus(id);
        }
    }

    /// The pages on screen and where: one, or a split pair.
    fn panes(&self) -> Vec<(TabId, Rect)> {
        let Some(on) = self.active_tab().map(|t| t.id) else { return Vec::new() };
        let page = self.lay.page;
        match self.split {
            Some((a, b)) if on == a || on == b => {
                let gap = self.px(metrics::CARD_GAP);
                let half = ((page.w - gap) / 2.0).floor();
                vec![(a, Rect::new(page.x, page.y, half, page.h)), (b, Rect::new(page.x + half + gap, page.y, page.w - half - gap, page.h))]
            }
            _ => vec![(on, page)],
        }
    }

    /// Wakes whatever should be on screen and puts it there.
    fn show_panes(&mut self) {
        for (id, _) in self.panes() {
            if let Some(t) = self.tab_mut(id) {
                // A tab restored from last session wakes here.
                t.asleep = false;
            }
            if engine::has(id) {
                self.attach(id);
            } else {
                self.make_page(id);
            }
        }
    }

    fn switch_space(&mut self, space: u8) {
        if space == self.space {
            return;
        }
        let left = self.index_of(self.left_on[space as usize]).filter(|&i| self.tabs[i].space == space);
        let there = left.or_else(|| self.tabs.iter().position(|t| t.space == space));
        self.scroll = 0.0;
        match there {
            Some(i) => self.select_tab(i),
            None => {
                self.space = space;
                self.new_tab();
            }
        }
        self.say(SPACES[space as usize]);
    }

    fn reopen_closed_tab(&mut self) {
        let mut closed = session::read_closed();
        let Some(last) = closed.pop() else { return };
        session::write_closed(&closed);
        let id = next_tab_id();
        let at = last.index.min(self.tabs.len());
        self.tabs.insert(at, Tab { id, url: last.url, title: last.title, space: self.space, ..Default::default() });
        // The tab that was on screen moved along by one.
        if let Some(a) = self.active {
            if a >= at {
                self.active = Some(a + 1);
            }
        }
        self.select_tab(at);
    }

    fn make_page(&mut self, id: TabId) {
        let Some(tab) = self.tabs.iter().find(|t| t.id == id).cloned() else { return };
        let url = if tab.is_internal() { internal::url(&tab.internal) } else { tab.url.clone() };
        let host = address::host(&tab.url);
        if engine::create(id, self.hwnd, &url, &host, tab.muted, self.private) {
            self.attach(id);
        } else if engine::ready() {
            store::log(&format!("WebView2 could not make a page for {url}"));
            if let Some(t) = self.tab_mut(id) {
                t.crashed = true;
            }
            self.redraw();
        }
    }

    /// A tab's page shown, if it is the tab on screen, at the card's place.
    pub fn attach(&mut self, id: TabId) {
        if !engine::has(id) {
            return;
        }
        // A crashed page steps aside for the window's word on it.
        if !self.panes().iter().any(|p| p.0 == id) || self.tabs.iter().any(|t| t.id == id && t.crashed) {
            engine::set_visible(id, false);
            return;
        }
        engine::set_visible(id, true);
        self.update_page_bounds();
    }

    fn update_page_bounds(&self) {
        let r = |x: &Rect| RECT { left: x.x as i32, top: x.y as i32, right: x.right() as i32, bottom: x.bottom() as i32 };
        let mut holes = Vec::new();
        if self.field_shown {
            // The border is painted on the edge, half of it outside.
            let hole = |x: Rect, radius: f64| (r(&Rect::new(x.x - 1.0, x.y - 1.0, x.w + 2.0, x.h + 2.0)), self.px(radius) as i32);
            holes.push(hole(self.lay.field, metrics::FIELD_RADIUS));
            if !self.suggestions.is_empty() {
                holes.push(hole(self.suggestion_box(), metrics::CARD_RADIUS));
            }
        }
        for (id, pane) in self.panes() {
            if engine::has(id) {
                engine::set_bounds(id, r(&pane), holes.clone(), self.px(metrics::CARD_RADIUS) as i32);
            }
        }
    }

    // ---- what a page says ----

    pub fn page_title_changed(&mut self, id: TabId, title: &str) {
        let Some(tab) = self.tab_mut(id) else { return };
        if tab.is_internal() {
            return;
        }
        tab.title = title.to_string();
        if self.active_tab().map(|t| t.id) == Some(id) {
            self.update_title();
        }
        self.redraw();
    }

    pub fn page_icon_changed(&mut self, id: TabId, icon: Option<theme::Icon>) {
        let Some(tab) = self.tab_mut(id) else { return };
        tab.icon = icon.map(std::rc::Rc::new);
        self.redraw();
    }

    pub fn page_url_changed(&mut self, id: TabId, url: &str) {
        let editing = self.field_shown && self.field_focused;
        let is_active = self.active_tab().map(|t| t.id) == Some(id);
        let Some(tab) = self.tab_mut(id) else { return };
        // Back and Forward cross between the app's own pages and the web's.
        if internal::is_internal(url) {
            tab.internal = internal::path(url);
            tab.title = internal::title(&tab.internal).into();
            tab.url.clear();
            tab.icon = None;
        } else {
            if tab.is_internal() {
                tab.internal.clear();
                tab.title.clear();
            }
            tab.url = url.to_string();
        }
        if is_active {
            if !editing && self.field_shown {
                self.set_field(&address::editable(url), false);
            }
            self.update_title();
            self.check_kept();
        }
        self.redraw();
    }

    pub fn page_state(&mut self, id: TabId, loading: bool, can_back: bool, can_forward: bool) {
        let Some(tab) = self.tab_mut(id) else { return };
        tab.loading = loading;
        tab.can_back = can_back;
        tab.can_forward = can_forward;
        if loading && std::mem::take(&mut tab.crashed) {
            self.attach(id);
        }
        // The ring turns only while there is one, and only if things may move.
        unsafe {
            if self.tabs.iter().any(|t| t.loading) && animations() {
                SetTimer(self.hwnd, SPIN_TIMER, 80, None);
            } else {
                KillTimer(self.hwnd, SPIN_TIMER);
            }
        }
        self.redraw();
    }

    pub fn page_crashed(&mut self, id: TabId) {
        if let Some(tab) = self.tab_mut(id) {
            tab.crashed = true;
            tab.loading = false;
        }
        self.attach(id);
        self.redraw();
    }

    // ---- navigation ----

    fn navigate(&mut self, url: &str) {
        let Some(index) = self.active else { return };
        self.show_field(false);
        let id = self.tabs[index].id;
        if internal::is_internal(url) {
            let page = internal::path(url);
            let tab = &mut self.tabs[index];
            tab.internal = page.clone();
            tab.url.clear();
            tab.title = internal::title(&page).into();
            if engine::has(id) {
                engine::load_internal(id, &page);
            } else {
                self.make_page(id);
            }
        } else {
            let tab = &mut self.tabs[index];
            tab.internal.clear();
            tab.url = url.to_string();
            tab.title.clear();
            if engine::has(id) {
                engine::navigate(id, url);
            } else {
                self.make_page(id);
            }
        }
        self.update_title();
        self.relayout();
        if engine::has(id) {
            engine::focus(id);
        }
    }

    fn go_back(&self) {
        if let Some(t) = self.active_tab() {
            engine::go_back(t.id);
        }
    }

    fn go_forward(&self) {
        if let Some(t) = self.active_tab() {
            engine::go_forward(t.id);
        }
    }

    fn reload(&mut self) {
        let Some(tab) = self.active_tab().cloned() else { return };
        if !engine::has(tab.id) {
            self.make_page(tab.id);
            return;
        }
        if tab.is_internal() {
            engine::load_internal(tab.id, &tab.internal);
        } else {
            engine::reload(tab.id);
        }
    }

    // ---- the field ----

    /// Called when the "always show the address" setting changes.
    pub fn sync_url_bar(&mut self) {
        self.relayout();
        self.redraw();
    }

    fn show_field(&mut self, shown: bool) {
        if self.field_shown == shown {
            if shown {
                self.relayout();
            }
            return;
        }
        self.field_shown = shown;
        if shown {
            let text = match self.active_tab() {
                Some(t) if !t.is_internal() => address::editable(&t.shown_url()),
                _ => String::new(),
            };
            self.set_field(&text, true);
            self.kept = bookmarks::read();
            self.field_focused = true;
            self.caret_on = true;
            // The keys go to the window while the field is up.
            engine::unfocus();
            unsafe {
                SetFocus(self.hwnd);
                SetTimer(self.hwnd, CARET_TIMER, 530, None);
            }
            self.update_suggestions();
        } else {
            self.field_focused = false;
            self.tab_search = false;
            self.suggestions.clear();
            self.picked = None;
            unsafe { KillTimer(self.hwnd, CARET_TIMER) };
        }
        self.relayout();
        if !shown {
            if let Some(t) = self.active_tab() {
                if engine::has(t.id) {
                    engine::focus(t.id);
                }
            }
        }
    }

    fn focus_field(&mut self) {
        self.show_field(true);
        (self.anchor, self.caret) = (0, self.field_text.len());
        self.redraw();
    }

    fn set_field(&mut self, text: &str, select_all: bool) {
        self.field_text = text.chars().collect();
        self.caret = self.field_text.len();
        self.anchor = if select_all { 0 } else { self.caret };
        self.field_scroll = 0.0;
    }

    /// What is selected, from and to; None when nothing is.
    fn selection(&self) -> Option<(usize, usize)> {
        (self.anchor != self.caret).then(|| (self.anchor.min(self.caret), self.anchor.max(self.caret)))
    }

    /// The caret moves, and the selection with it or not at all.
    fn move_caret(&mut self, to: usize, select: bool) {
        self.caret = to;
        if !select {
            self.anchor = to;
        }
        self.caret_on = true;
        self.redraw();
    }

    fn caret_near(&self, x: f64) -> usize {
        self.own_theme();
        theme::caret_at(&self.field_text, theme::get().field, x - self.field_text_box().x + self.field_scroll)
    }

    fn field_string(&self) -> String {
        self.field_text.iter().collect()
    }

    /// The typed text changed: what is selected goes, the caret shows, and
    /// the suggestions follow.
    fn edited(&mut self) {
        self.caret_on = true;
        self.update_suggestions();
        self.redraw();
    }

    /// Takes away what is selected.
    fn replace_selection(&mut self) {
        if let Some((from, to)) = self.selection() {
            self.field_text.drain(from..to);
            (self.caret, self.anchor) = (from, from);
        }
    }

    fn insert(&mut self, text: &str) {
        self.replace_selection();
        for c in text.chars().filter(|c| *c != '\r' && *c != '\n') {
            self.field_text.insert(self.caret, c);
            self.caret += 1;
        }
        self.anchor = self.caret;
        self.edited();
    }

    fn update_suggestions(&mut self) {
        self.suggestions.clear();
        self.picked = None;
        let text = self.field_string().trim().to_string();
        if self.tab_search {
            self.suggestions = self.tabs_matching(&text);
        } else if !text.is_empty() {
            self.suggestions = self.suggestions_for(&text);
        }
        // The hole in the page changes with the list.
        if self.field_shown {
            self.relayout();
        }
    }

    /// What you could type to get here: the pages open right now, the ones
    /// you have been to, and the ones you kept. Nothing is sent anywhere.
    fn suggestions_for(&self, text: &str) -> Vec<Suggestion> {
        let low = text.to_lowercase();
        let mut seen = HashSet::new();
        let mut out = Vec::new();

        // What Return would do, first: an address, or words for the engine.
        let own = app::resolve_page(&low);
        if let Some(page) = own {
            out.push(Suggestion { title: internal::title(page).into(), detail: internal::url(page), url: internal::url(page), kind: Kind::Place });
        } else if let Some(place) = address::url(text).map(|u| address::reachable(&u).unwrap_or(u)) {
            out.push(Suggestion { title: address::without_www(&address::pretty(&place)), detail: place.clone(), url: place.clone(), kind: Kind::Place });
            seen.insert(place.to_lowercase());
        } else {
            out.push(Suggestion {
                title: format!("Search for “{text}”"),
                detail: app::current_engine().title.into(),
                url: app::search_url(text),
                kind: Kind::Search,
            });
        }
        seen.insert(low.clone());
        let matches = |s: &str| s.to_lowercase().contains(&low);

        for tab in &self.tabs {
            if out.len() >= MAX_SUGGESTIONS {
                return out;
            }
            if tab.is_internal() || tab.url.is_empty() {
                continue;
            }
            if (matches(&tab.url) || matches(&tab.shown_title())) && seen.insert(tab.url.to_lowercase()) {
                out.push(Suggestion { title: tab.shown_title(), detail: "Open tab".into(), url: tab.url.clone(), kind: Kind::Open });
            }
        }
        history::each(|visits| {
            for visit in visits {
                if out.len() >= MAX_SUGGESTIONS {
                    break;
                }
                if (matches(&visit.url) || matches(&visit.title)) && seen.insert(visit.url.to_lowercase()) {
                    let title = if visit.title.is_empty() { address::pretty(&visit.url) } else { visit.title.clone() };
                    out.push(Suggestion { title, detail: address::pretty(&visit.url), url: visit.url.clone(), kind: Kind::History });
                }
            }
        });
        if out.len() >= MAX_SUGGESTIONS {
            return out;
        }
        fn walk(list: &[Bookmark], out: &mut Vec<Suggestion>, seen: &mut HashSet<String>, low: &str) {
            for b in list {
                if out.len() >= MAX_SUGGESTIONS {
                    return;
                }
                if b.is_folder() {
                    walk(&b.children, out, seen, low);
                    continue;
                }
                let hit = b.url.to_lowercase().contains(low) || b.title.to_lowercase().contains(low);
                if hit && seen.insert(b.url.to_lowercase()) {
                    let title = if b.title.is_empty() { address::pretty(&b.url) } else { b.title.clone() };
                    out.push(Suggestion { title, detail: address::pretty(&b.url), url: b.url.clone(), kind: Kind::Bookmark });
                }
            }
        }
        walk(&self.kept, &mut out, &mut seen, &low);
        out
    }

    /// Open tabs whose title or address has the words; all of them for none.
    fn tabs_matching(&self, text: &str) -> Vec<Suggestion> {
        let low = text.to_lowercase();
        self.tabs
            .iter()
            .filter(|t| t.shown_title().to_lowercase().contains(&low) || t.shown_url().to_lowercase().contains(&low))
            .take(10)
            .map(|t| Suggestion { title: t.shown_title(), detail: address::pretty(&t.shown_url()), url: format!("tab:{}", t.id), kind: Kind::Open })
            .collect()
    }

    fn search_tabs(&mut self) {
        self.show_field(true);
        self.tab_search = true;
        self.focus_field();
        self.set_field("", false);
        self.update_suggestions();
        self.redraw();
    }

    fn take_suggestion(&mut self, index: usize) {
        let Some(s) = self.suggestions.get(index).cloned() else { return };
        if let Some(id) = s.url.strip_prefix("tab:").and_then(|id| id.parse().ok()) {
            self.show_field(false);
            if let Some(i) = self.index_of(id) {
                self.select_tab(i);
            }
            return;
        }
        // An open tab is gone to, not opened twice.
        if s.kind == Kind::Open {
            if let Some(i) = self.tabs.iter().position(|t| t.url == s.url) {
                self.show_field(false);
                self.select_tab(i);
                return;
            }
        }
        self.navigate(&s.url);
    }

    fn submit_field(&mut self) {
        if let Some(i) = self.picked {
            self.take_suggestion(i);
            return;
        }
        if self.tab_search {
            // Return takes the first; with none, the words stay to be mended.
            self.take_suggestion(0);
            return;
        }
        let url = app::resolve(&self.field_string());
        if url.is_empty() {
            self.show_field(false);
        } else {
            self.navigate(&url);
        }
    }

    // ---- a tab's own commands ----

    fn toggle_pin(&mut self, index: usize) {
        let Some(tab) = self.tabs.get_mut(index) else { return };
        if tab.is_internal() {
            return;
        }
        if tab.is_pinned() {
            tab.pin.clear();
        } else {
            let title = tab.shown_title();
            tab.pin = title.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_else(|| "•".into());
            tab.home = tab.url.clone();
        }
        self.relayout();
    }

    fn duplicate(&mut self, index: usize) {
        let Some(tab) = self.tabs.get(index).cloned() else { return };
        if tab.is_internal() {
            self.add_internal_page(&tab.internal, false);
        } else {
            let id = self.add_tab(&tab.url, false);
            if let Some(copy) = self.tab_mut(id) {
                copy.title = tab.title;
            }
        }
    }

    fn toggle_mute(&mut self, index: usize) {
        let Some(tab) = self.tabs.get_mut(index) else { return };
        tab.muted = !tab.muted;
        let (id, muted) = (tab.id, tab.muted);
        engine::set_muted(id, muted);
        self.redraw();
    }

    fn bookmark_active(&mut self) {
        let Some(tab) = self.active_tab().cloned() else { return };
        if tab.is_internal() || tab.url.is_empty() {
            return;
        }
        let mut list = bookmarks::read();
        if bookmarks::contains(&list, &tab.url) {
            bookmarks::remove_url(&tab.url);
            self.say("Bookmark removed");
        } else {
            list.push(Bookmark { title: tab.shown_title(), url: tab.url, ..Default::default() });
            bookmarks::write(&list);
            self.say("Bookmarked");
        }
        each(|w| w.bookmarks_changed());
    }

    /// Whether the page on screen is bookmarked, for the mark at the foot.
    fn check_kept(&mut self) {
        self.kept_page = self.active_tab().is_some_and(|t| !t.url.is_empty() && bookmarks::contains(&bookmarks::read(), &t.url));
    }

    fn bookmarks_changed(&mut self) {
        self.check_kept();
        self.reload_page("bookmarks");
        self.redraw();
    }

    /// A word at the foot of the column, for a moment.
    fn say(&mut self, text: &str) {
        self.note = text.into();
        self.announce(text);
        unsafe { SetTimer(self.hwnd, NOTE_TIMER, 2500, None) };
        self.redraw();
    }

    /// The tab at `from` takes the place of the one at `to`.
    fn move_tab(&mut self, from: usize, to: usize) {
        let on = self.active_tab().map(|t| t.id);
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active = on.and_then(|id| self.index_of(id));
        self.relayout();
    }

    /// The tabs `index` is among: the pins, or the rows.
    fn siblings(&self, index: usize) -> Vec<usize> {
        if self.tabs[index].is_pinned() { self.pin_tabs() } else { self.row_tabs() }
    }

    /// Makes each open tab of one of the app's pages again, to show what changed.
    pub fn reload_page(&mut self, page: &str) {
        for t in self.tabs.iter().filter(|t| t.internal == page && engine::has(t.id)) {
            engine::load_internal(t.id, page);
        }
    }

    /// A box of the app's own, over this window.
    fn tell(&self, text: &str, flags: u32) -> i32 {
        let (text, title) = (wide(text), wide("Search"));
        unsafe { MessageBoxW(self.hwnd, text.as_ptr(), title.as_ptr(), flags) }
    }

    /// A message from one of the app's own pages, sent through the bridge.
    pub fn run_internal_action(&mut self, from: TabId, action: &str) {
        let low = action.to_lowercase();
        if low == "shield" {
            app::set_shield_on(!app::shield_on());
        } else if low == "darken" {
            app::set_darken_pages(!app::darken_pages());
        } else if low == "glass" {
            app::set_glass(!app::glass());
        } else if low == "roomy" {
            app::set_roomy_tabs(!app::roomy_tabs());
        } else if low == "confirm" {
            app::set_confirm_quit(!app::confirm_quit());
        } else if low == "passwords" {
            app::set_save_passwords(!app::save_passwords());
        } else if low == "forget-passwords" {
            let ask = "Forget every saved password?\n\nThis cannot be undone.";
            if self.tell(ask, MB_OKCANCEL | MB_ICONWARNING | MB_DEFBUTTON2) == IDOK && !engine::forget_passwords(from) {
                self.tell("The saved passwords could not be removed.", MB_OK | MB_ICONWARNING);
            }
            return;
        } else if low == "showurl" {
            app::set_show_url(!app::show_url());
            if let Some(tab) = self.tabs.iter().find(|t| t.id == from) {
                if tab.is_internal() {
                    engine::load_internal(from, &tab.internal.clone());
                }
            }
            return;
        } else if let Some(id) = low.strip_prefix("engine:") {
            app::set_engine_id(id);
        } else if low.starts_with("custom:") {
            app::set_custom_engine_template(&app::percent_decode(&action[7..]));
        } else if let Some(look) = low.strip_prefix("look:") {
            // Every window redraws itself, and its own pages, in the new look.
            app::set_appearance(look);
            return;
        } else if let Some(name) = low.strip_prefix("tint:") {
            app::set_tint(name);
            return;
        } else if let Some(host) = low.strip_prefix("unpause:") {
            shield::pause(host, false);
        } else if let Some(id) = low.strip_prefix("ext-remove:") {
            if extensions::is_id(id) {
                engine::remove_extension(id.to_string());
            }
            return;
        } else if let Some(id) = low.strip_prefix("ext-add:") {
            // Only the ones setup offers; Search still asks before adding.
            if let Some((name, id, _)) = internal::PASSWORD_MANAGERS.iter().find(|m| m.1 == id) {
                extensions::ask(self.hwnd, id.to_string(), name.to_string());
            }
            return;
        } else if low == "default-browser" {
            if store::register_browser() {
                let (verb, page) = (wide("open"), wide("ms-settings:defaultapps?registeredAppUser=Search"));
                unsafe { ShellExecuteW(self.hwnd, verb.as_ptr(), page.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) };
            } else {
                self.tell("Windows would not take the registration.", MB_OK | MB_ICONWARNING);
            }
            return;
        } else if low == "ext-store" {
            self.add_tab("https://chromewebstore.google.com/", false);
            return;
        } else if low == "clear-history" {
            let mut count = 0;
            history::each(|v| count = v.len());
            let pages = if count == 1 { "the 1 page".into() } else { format!("all {count} pages") };
            let ask = format!("Clear {pages} from your history?\n\nThis cannot be undone. Bookmarks and open tabs stay.");
            if count == 0 || self.tell(&ask, MB_OKCANCEL | MB_ICONWARNING | MB_DEFBUTTON2) != IDOK {
                return;
            }
            history::clear();
            each(|w| w.reload_page("history"));
        } else if low.starts_with("forget:") {
            // The page has taken the row out itself.
            history::forget(&app::percent_decode(&action[7..]));
            return;
        } else if let Some(place) = low.strip_prefix("unmark:") {
            bookmarks::remove(place);
            each(|w| w.bookmarks_changed());
            return;
        } else if low.starts_with("rename:") {
            if let Some((place, title)) = action[7..].split_once(':') {
                bookmarks::rename(place, &app::percent_decode(title));
                each(|w| w.bookmarks_changed());
            }
            return;
        } else if low == "undo-bookmark" {
            bookmarks::undo();
            each(|w| w.bookmarks_changed());
            return;
        } else if let Some((vk, shift)) = low.strip_prefix("key:").and_then(|k| k.split_once(':')) {
            // As if pressed with Ctrl, once this page's event is over.
            if let (Ok(vk), Ok(shift)) = (vk.parse::<usize>(), shift.parse::<isize>()) {
                unsafe { PostMessageW(self.hwnd, engine::SHORTCUT_MESSAGE, vk, 4 | (shift & 1)) };
            }
            return;
        } else if let Some(at) = low.strip_prefix("import:") {
            if let Some(source) = at.parse().ok().and_then(|i: usize| import::sources().into_iter().nth(i)) {
                let said = import::run(&source);
                each(|w| {
                    w.bookmarks_changed();
                    w.reload_page("history");
                });
                self.tell(&said, MB_OK | MB_ICONINFORMATION);
            }
            return;
        } else if low == "clear-downloads" {
            downloads::clear();
        } else if let Some((what, id)) = low.split_once(':').filter(|(what, _)| what.starts_with("file-")) {
            // The page names a download by its number, never by a path.
            if let Some(d) = downloads::read().into_iter().find(|d| d.id.to_string() == id) {
                if what == "file-again" {
                    if d.url.starts_with("http") {
                        engine::navigate(from, &d.url);
                    }
                    return;
                }
                let (file, with) = match what {
                    "file-open" => (d.path, String::new()),
                    _ => {
                        let windows = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
                        (format!("{windows}\\explorer.exe"), format!("/select,\"{}\"", d.path))
                    }
                };
                let (file, with) = (wide(&file), wide(&with));
                unsafe { ShellExecuteW(self.hwnd, null_mut(), file.as_ptr(), with.as_ptr(), std::ptr::null(), SW_SHOWNORMAL) };
            }
            return;
        } else if low == "welcome-done" {
            if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == from) {
                tab.internal = "newtab".into();
                tab.title = internal::title("newtab").into();
            }
            engine::load_internal(from, "newtab");
            self.relayout();
            return;
        } else {
            return;
        }
        // The page is made again so the switch it just flipped shows its new
        // state.
        if let Some(tab) = self.tabs.iter().find(|t| t.id == from) {
            if tab.is_internal() {
                engine::load_internal(from, &tab.internal.clone());
            }
        }
        self.relayout();
    }

    // ---- messages ----

    fn handle(&mut self, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        let hwnd = self.hwnd;
        match message {
            WM_PAINT => {
                self.paint_now();
                0
            }
            WM_ERASEBKGND => 1,
            WM_MOVE => {
                if let Some(t) = self.active_tab() {
                    engine::parent_moved(t.id);
                }
                0
            }
            WM_SIZE => {
                if w as u32 != SIZE_MINIMIZED {
                    self.width = lo(l);
                    self.height = hi(l);
                    self.reveal = true;
                    self.relayout();
                }
                0
            }
            WM_DPICHANGED => {
                self.scale = (w >> 16 & 0xFFFF) as f64 / 96.0;
                theme::build(self.scale, self.dark);
                let r = unsafe { &*(l as *const RECT) };
                unsafe { SetWindowPos(hwnd, null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE) };
                self.relayout();
                0
            }
            WM_GETMINMAXINFO => {
                let info = unsafe { &mut *(l as *mut MINMAXINFO) };
                info.ptMinTrackSize.x = self.px(640.0) as i32;
                info.ptMinTrackSize.y = self.px(420.0) as i32;
                0
            }
            // Maximised, the window is the work area and no more: a window over
            // the whole screen reads as full screen to Windows, which then hides
            // the taskbar. Set here, not in WM_GETMINMAXINFO, whose maximised
            // size Windows rescales again on a monitor bigger than the main one.
            WM_WINDOWPOSCHANGING if unsafe { IsZoomed(hwnd) } != 0 => {
                let pos = unsafe { &mut *(l as *mut WINDOWPOS) };
                if pos.flags & SWP_NOSIZE == 0 {
                    let at = RECT { left: pos.x, top: pos.y, right: pos.x + pos.cx, bottom: pos.y + pos.cy };
                    if let Some(r) = maximised_rect(unsafe { MonitorFromRect(&at, MONITOR_DEFAULTTONEAREST) }) {
                        (pos.x, pos.y, pos.cx, pos.cy) = (r.left, r.top, r.right - r.left, r.bottom - r.top);
                        pos.flags &= !SWP_NOMOVE;
                    }
                }
                0
            }
            // The whole window is client area, maximised too.
            WM_NCCALCSIZE if w != 0 => 0,
            WM_NCHITTEST => self.hit_test(lo(l), hi(l)),
            WM_SETTINGCHANGE | WM_THEMECHANGED => {
                // Windows sends this for much else too: the pages are only
                // made again when light and dark changed over.
                let was = self.dark;
                self.apply_theme();
                if self.dark != was {
                    self.apply_theme_now();
                }
                0
            }
            WM_ACTIVATE => {
                self.redraw();
                0
            }
            WM_MOUSEMOVE => {
                if !self.tracking {
                    let mut track = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    unsafe { TrackMouseEvent(&mut track) };
                    self.tracking = true;
                }
                self.mouse_move(lo(l) as f64, hi(l) as f64);
                0
            }
            WM_MOUSELEAVE | WM_NCMOUSELEAVE => {
                self.tracking = false;
                if self.hot != Hot::None || self.hot_index.is_some() {
                    self.hot = Hot::None;
                    self.hot_index = None;
                    self.move_tip();
                    self.redraw();
                }
                0
            }
            // The band and the green light are Windows' to it: a caption, and
            // a maximise button it can show its snap layouts from.
            WM_NCMOUSEMOVE => {
                let mut track = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE | TME_NONCLIENT, hwndTrack: hwnd, dwHoverTime: 0 };
                unsafe { TrackMouseEvent(&mut track) };
                let mut p = POINT { x: lo(l), y: hi(l) };
                unsafe { ScreenToClient(hwnd, &mut p) };
                self.mouse_move(p.x as f64, p.y as f64);
                unsafe { DefWindowProcW(hwnd, message, w, l) }
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if w == HTMAXBUTTON as usize => 0,
            WM_NCLBUTTONUP if w == HTMAXBUTTON as usize => {
                unsafe { ShowWindow(hwnd, if IsZoomed(hwnd) != 0 { SW_RESTORE } else { SW_MAXIMIZE }) };
                0
            }
            WM_SETCURSOR if l & 0xFFFF == HTCLIENT as isize && matches!(self.hot, Hot::Edge | Hot::Field) => {
                let shape = if self.hot == Hot::Edge { IDC_SIZEWE } else { IDC_IBEAM };
                unsafe { SetCursor(LoadCursorW(null_mut(), shape)) };
                1
            }
            WM_NOTIFY => {
                let head = unsafe { &*(l as *const NMHDR) };
                if head.hwndFrom == self.tip && head.code == TTN_GETDISPINFOW {
                    self.tip_text = wide(&self.hot_text());
                    unsafe { (*(l as *mut NMTTDISPINFOW)).lpszText = self.tip_text.as_mut_ptr() };
                }
                0
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let (x, y) = (lo(l) as f64, hi(l) as f64);
                self.mouse_down(x, y, 0);
                // Twice in the field takes the word there.
                if message == WM_LBUTTONDBLCLK && self.drag == Drag::Field {
                    let at = self.caret;
                    self.anchor = word_edge(&self.field_text, at, true);
                    self.move_caret(word_edge(&self.field_text, at, false), true);
                    unsafe { ReleaseCapture() };
                }
                0
            }
            WM_LBUTTONUP => {
                unsafe { ReleaseCapture() };
                0
            }
            WM_CAPTURECHANGED => {
                if self.drag == Drag::Edge {
                    store::set_setting("sidebar.width", &self.column_width.to_string());
                }
                self.drag = Drag::None;
                0
            }
            WM_MBUTTONDOWN => {
                self.mouse_down(lo(l) as f64, hi(l) as f64, 1);
                0
            }
            WM_RBUTTONDOWN => {
                self.mouse_down(lo(l) as f64, hi(l) as f64, 2);
                0
            }
            WM_MOUSEWHEEL => {
                let mut p = POINT { x: lo(l), y: hi(l) };
                unsafe { ScreenToClient(hwnd, &mut p) };
                self.wheel(p.x as f64, p.y as f64, hi(w as isize));
                0
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let down = |vk: u16| unsafe { GetKeyState(vk as i32) } < 0;
                if self.key(w as u32, down(VK_CONTROL), down(VK_SHIFT), down(VK_MENU)) {
                    0
                } else {
                    unsafe { DefWindowProcW(hwnd, message, w, l) }
                }
            }
            WM_CHAR => {
                if self.field_focused {
                    // An emoji comes as two halves, one message each.
                    let unit = w as u16;
                    let half = std::mem::take(&mut self.half);
                    if (0xD800..0xDC00).contains(&unit) {
                        self.half = unit;
                    } else if let Some(Ok(c)) = char::decode_utf16([half, unit].into_iter().skip((half == 0) as usize)).next() {
                        if !c.is_control() {
                            self.insert(&c.to_string());
                        }
                    }
                }
                0
            }
            WM_TIMER => {
                if w == SESSION_TIMER {
                    // So a window that is never closed cleanly still comes
                    // back where it was.
                    write_session();
                    engine::sleep_idle();
                    // A middle click that opened nothing is not kept for the next link.
                    engine::middle_clicked();
                } else if w == NOTE_TIMER {
                    unsafe { KillTimer(hwnd, NOTE_TIMER) };
                    self.note.clear();
                    self.redraw();
                } else if w == SPIN_TIMER {
                    self.spin = self.spin.wrapping_add(1);
                    let r = self.lay.list;
                    let r = RECT { left: r.x as i32, top: r.y as i32, right: r.right() as i32, bottom: r.bottom() as i32 };
                    unsafe { InvalidateRect(hwnd, &r, 0) };
                } else if w == CARET_TIMER {
                    self.caret_on = !self.caret_on;
                    if self.field_focused {
                        self.redraw();
                    }
                }
                0
            }
            // A click into the page, which Windows tells the parent of, puts
            // the field away, as Escape does.
            WM_PARENTNOTIFY => {
                if matches!(w as u32 & 0xFFFF, WM_LBUTTONDOWN | WM_MBUTTONDOWN | WM_RBUTTONDOWN) {
                    self.show_field(false);
                    let (x, y) = (lo(l) as f64, hi(l) as f64);
                    if let Some(i) = self.panes().iter().find(|p| p.1.contains(x, y)).and_then(|p| self.index_of(p.0)) {
                        if self.active != Some(i) {
                            self.select_tab(i);
                        }
                    }
                }
                0
            }
            engine::SHORTCUT_MESSAGE => {
                // A shortcut the page had, sent on from its own callback.
                let (shift, alt, control) = (l & 1 != 0, l & 2 != 0, l & 4 != 0);
                self.key(w as u32, control, shift, alt);
                0
            }
            extensions::MESSAGE => {
                match w {
                    extensions::ASK => {
                        if let Some((id, name)) = extensions::take_asked() {
                            // Fetching it again would unpack over the folder the engine runs it from.
                            let whose = |have: &str| store::setting(&format!("extension.{have}"));
                            if engine::extensions().iter().any(|(have, _, _)| whose(have).as_deref() == Some(id.as_str())) {
                                self.tell(&format!("\u{201c}{name}\u{201d} is already in Search."), MB_OK | MB_ICONINFORMATION);
                                return 0;
                            }
                            let p = self.lay.page;
                            let page = RECT { left: p.x as i32, top: p.y as i32, right: p.right() as i32, bottom: p.bottom() as i32 };
                            extensions::prompt(hwnd, page, id, name);
                        }
                    }
                    extensions::FETCHED => {
                        // Every one handed on first: a box waits, and the window may close meanwhile.
                        let mut failed = Vec::new();
                        for (name, result) in extensions::take_fetched() {
                            match result {
                                Ok(folder) => engine::add_extension(&folder, name, hwnd),
                                Err(e) => failed.push(format!("\u{201c}{name}\u{201d} could not be added: {e}")),
                            }
                        }
                        if !failed.is_empty() {
                            self.tell(&failed.join("\n"), MB_OK | MB_ICONWARNING);
                        }
                    }
                    _ => {
                        for text in extensions::take_notices() {
                            self.tell(&text, MB_OK | MB_ICONINFORMATION);
                        }
                    }
                }
                0
            }
            engine::POPUP_MESSAGE => {
                if l == 1 {
                    if let Some(i) = self.index_of(w as TabId) {
                        self.close_tab(i);
                    }
                } else if let Some((from, url, popup)) = engine::take_popup(w as u64) {
                    let id = self.add_tab(&url, popup.is_none());
                    if let Some(tab) = self.tab_mut(id) {
                        tab.opener = from;
                    }
                    if let Some(popup) = popup {
                        engine::adopt(id, popup);
                    }
                }
                0
            }
            WM_COPYDATA => {
                // A link handed over by a second launch of the app.
                let data = unsafe { &*(l as *const COPYDATASTRUCT) };
                if data.dwData == 0x5345 && !data.lpData.is_null() {
                    let units = unsafe { std::slice::from_raw_parts(data.lpData as *const u16, data.cbData as usize / 2) };
                    let url = from_wide(units);
                    if !url.is_empty() {
                        self.add_tab(&url, false);
                    }
                }
                1
            }
            WM_SETFOCUS => {
                if !self.field_focused {
                    if let Some(t) = self.active_tab() {
                        if engine::has(t.id) {
                            engine::focus(t.id);
                        }
                    }
                }
                0
            }
            WM_CLOSE => {
                self.close();
                0
            }
            WM_DESTROY => {
                unsafe {
                    KillTimer(hwnd, SESSION_TIMER);
                    KillTimer(hwnd, CARET_TIMER);
                }
                // The last window gone: the pages close, then the app.
                let others = live().into_iter().filter(|&x| unsafe { (*x).hwnd } != hwnd).count();
                if others == 0 && !QUITTING.with(|q| q.get()) {
                    engine::shutdown();
                }
                0
            }
            _ => unsafe { DefWindowProcW(hwnd, message, w, l) },
        }
    }

    fn hit_test(&self, sx: i32, sy: i32) -> LRESULT {
        let mut p = POINT { x: sx, y: sy };
        unsafe { ScreenToClient(self.hwnd, &mut p) };
        let (x, y) = (p.x, p.y);
        let border = self.px(6.0) as i32;
        if unsafe { IsZoomed(self.hwnd) } == 0 {
            let (left, right, top, bottom) = (x < border, x >= self.width - border, y < border, y >= self.height - border);
            match (top, bottom, left, right) {
                (true, _, true, _) => return HTTOPLEFT as isize,
                (true, _, _, true) => return HTTOPRIGHT as isize,
                (_, true, true, _) => return HTBOTTOMLEFT as isize,
                (_, true, _, true) => return HTBOTTOMRIGHT as isize,
                (true, ..) => return HTTOP as isize,
                (_, true, ..) => return HTBOTTOM as isize,
                (_, _, true, _) => return HTLEFT as isize,
                (_, _, _, true) => return HTRIGHT as isize,
                _ => {}
            }
        }
        let (fx, fy) = (x as f64, y as f64);
        // The band at the top, where there is nothing to press, drags the
        // window, as a title bar does; so does the column's own top.
        let strip = self.px(metrics::STRIP);
        if fy < strip {
            if self.lay.caption.get(1).is_some_and(|r| r.contains(fx, fy)) {
                return HTMAXBUTTON as isize;
            }
            if self.lay.caption.iter().chain(&self.lay.doors).any(|r| r.contains(fx, fy)) {
                return HTCLIENT as isize;
            }
            if self.field_shown && self.lay.field.contains(fx, fy) {
                return HTCLIENT as isize;
            }
            return HTCAPTION as isize;
        }
        HTCLIENT as isize
    }

    // ---- geometry ----

    fn pin_tabs(&self) -> Vec<usize> {
        (0..self.tabs.len()).filter(|&i| self.tabs[i].is_pinned() && self.tabs[i].space == self.space).collect()
    }

    /// This workspace's tabs as the column shows them: pins, then rows.
    fn in_order(&self) -> Vec<usize> {
        let mut all = self.pin_tabs();
        all.extend(self.row_tabs());
        all
    }

    /// Said aloud by a screen reader: the column and the field are drawn by
    /// hand, so it cannot read them for itself.
    fn announce(&self, text: &str) {
        use windows::core::BSTR;
        use windows::Win32::UI::Accessibility::*;
        unsafe {
            if let Ok(provider) = UiaHostProviderFromHwnd(windows::Win32::Foundation::HWND(self.hwnd)) {
                let _ = UiaRaiseNotificationEvent(&provider, NotificationKind_ActionCompleted, NotificationProcessing_ImportantMostRecent, &BSTR::from(text), &BSTR::from("Search"));
            }
        }
    }

    fn announce_picked(&self) {
        if let Some(s) = self.picked.and_then(|i| self.suggestions.get(i)) {
            self.announce(&format!("{}, {}", s.title, s.detail));
        }
    }

    fn row_tabs(&self) -> Vec<usize> {
        (0..self.tabs.len()).filter(|&i| !self.tabs[i].is_pinned() && self.tabs[i].space == self.space).collect()
    }

    fn layout(&mut self) {
        let mut lay = Layout::default();
        if self.width <= 0 || self.height <= 0 {
            self.lay = lay;
            return;
        }
        let (width, height) = (self.width as f64, self.height as f64);
        let strip = self.px(metrics::STRIP);
        // Whatever width was asked for, the page keeps room to be read in.
        let column = self.px(self.column_width as f64).min(width - self.px(360.0)).max(self.px(metrics::SIDE_MIN as f64));
        lay.column = Rect::new(0.0, 0.0, column, height);

        // The page is a card, this far from the window's edges and the column.
        let gap = self.px(metrics::CARD_GAP);
        lay.page = Rect::new(column + gap, gap, width - column - gap * 2.0, height - gap * 2.0);

        // The three doors at the top of the column.
        let door = self.px(metrics::HELM);
        let inset = self.px(metrics::SIDE_INSET);
        let door_y = (strip - door) / 2.0;
        let doors_x = column - inset - door * 3.0;
        lay.doors = (0..3).map(|i| Rect::new(doors_x + door * i as f64, door_y, door, door)).collect();
        let foot_y = height - inset - door;
        lay.foot = [inset, inset + door, column - inset - door].map(|x| Rect::new(x, foot_y, door, door)).into();

        // Close, minimise and zoom: three lights at the top left of the column.
        // Each rectangle is the light and a little room around it to hit.
        let light = self.px(20.0);
        let light_x = inset + self.px(2.0);
        let order = [1.0, 2.0, 0.0]; // stored as minimise, maximise, close; shown close, minimise, zoom
        lay.caption = order.iter().map(|&k| Rect::new(light_x + k * light, (strip - light) / 2.0, light, light)).collect();

        // The pins: squares in a row under the band.
        let pin = self.px(metrics::PIN);
        let pin_gap = self.px(metrics::PIN_GAP);
        // With the address always shown, it sits under the band, above the pins.
        if app::show_url() {
            lay.address = Rect::new(inset, strip, column - inset * 2.0, self.px(30.0));
        }
        let pin_y = if app::show_url() { lay.address.bottom() + self.px(10.0) } else { strip + self.px(6.0) };
        let across = ((column - inset * 2.0 + pin_gap) / (pin + pin_gap)).floor().max(1.0) as usize;
        for i in 0..self.pin_tabs().len() {
            let at = |n: usize| n as f64 * (pin + pin_gap);
            lay.pins.push(Rect::new(inset + at(i % across), pin_y + at(i / across), pin, pin));
        }

        // The rows, under the pins.
        let row_h = self.px(if app::roomy_tabs() { metrics::SIDE_ROW_ROOMY } else { metrics::SIDE_ROW });
        let row_gap = self.px(metrics::ROW_GAP);
        let top = lay.pins.last().map_or(pin_y, |r| r.bottom() + self.px(10.0));
        let step = row_h + row_gap;
        let rows = self.row_tabs();
        // More rows than there is room for scroll, between the pins and the
        // row that opens a new page, which always has its place.
        let all = step * rows.len() as f64;
        let room = (foot_y - self.px(8.0) - row_h - top).max(row_h);
        lay.list = Rect::new(inset, top, column - inset * 2.0, all.min(room));
        lay.most = (all - room).max(0.0);
        if std::mem::take(&mut self.reveal) {
            if let Some(i) = rows.iter().position(|&i| Some(i) == self.active) {
                let y = step * i as f64;
                self.scroll = self.scroll.min(y).max(y + step - room);
            }
        }
        self.scroll = self.scroll.clamp(0.0, lay.most).round();
        lay.rows = (0..rows.len()).map(|i| Rect::new(inset, top + step * i as f64 - self.scroll, column - inset * 2.0, row_h)).collect();
        lay.new_tab = Rect::new(inset, lay.list.bottom(), column - inset * 2.0, row_h);

        // The field sits in the top band while it is open (Ctrl+L).
        let field_w = self.px(metrics::FIELD_WIDTH).min(width - column - self.px(80.0)).max(self.px(240.0));
        let field_h = self.px(34.0);
        lay.field = Rect::new(column + (width - column - field_w) / 2.0, (strip - field_h) / 2.0, field_w, field_h);

        self.lay = lay;
    }

    /// The row at a point, of those that show.
    fn row_at(&self, x: f64, y: f64) -> Option<usize> {
        self.lay.list.contains(x, y).then(|| self.lay.rows.iter().position(|r| r.contains(x, y))).flatten()
    }

    fn at_edge(&self, x: f64, y: f64) -> bool {
        (x - self.lay.column.right()).abs() <= self.px(3.0) && y > self.px(metrics::STRIP)
    }

    fn suggestion_box(&self) -> Rect {
        let row = self.px(metrics::SUGGESTION_ROW);
        let f = self.lay.field;
        Rect::new(f.x, f.bottom() + self.px(6.0), f.w, row * self.suggestions.len() as f64 + self.px(12.0))
    }

    // ---- painting ----

    fn paint_now(&mut self) {
        self.own_theme();
        let hwnd = self.hwnd;
        theme::paint_window(hwnd, self.width, self.height, |g| self.paint(g));
    }

    fn paint(&mut self, g: &Gfx) {
        let t = theme::get();
        let p = t.palette;
        // With glass the frame and the column are see-through, tinted.
        let glass = app::glass();
        let tint = |c: Colour, a: u8| if glass { Colour { a, ..c } } else { c };
        g.fill(Rect::new(0.0, 0.0, self.width as f64, self.height as f64), tint(p.frame, 110));
        if !glass {
            g.fill(Rect::new(0.0, 0.0, self.lay.column.w, self.height as f64), p.ground);
        }
        self.paint_column(g);
        self.paint_page(g);
        if self.field_shown {
            self.paint_field(g);
            if !self.suggestions.is_empty() {
                self.paint_suggestions(g);
            }
        }
        self.paint_band(g);
    }

    fn paint_page(&self, g: &Gfx) {
        let t = theme::get();
        let p = t.palette;
        let radius = self.px(metrics::CARD_RADIUS);
        let frame = if app::glass() { Colour { a: 110, ..p.frame } } else { p.frame };
        for (_, pane) in self.panes() {
            g.round_rect(pane, radius, p.card);
            g.round_corners(pane, radius, frame);
        }

        // A page that hasn't woken yet, or one that crashed, says so.
        let Some(tab) = self.active_tab() else { return };
        let say = if tab.crashed {
            Some("This page stopped working. Press Ctrl+R to try again.")
        } else if !engine::has(tab.id) {
            Some(if tab.asleep { "Waiting to be picked" } else { "Opening…" })
        } else {
            None
        };
        if let Some(say) = say {
            g.text(say, t.field, p.muted, self.lay.page, Align::Centre, false);
        }
    }

    fn paint_column(&self, g: &Gfx) {
        let t = theme::get();
        let p = t.palette;
        let active = self.active;

        if app::show_url() {
            let a = self.lay.address;
            g.round_rect(a, self.px(8.0), if self.hot == Hot::Field && !self.field_shown { p.field } else { p.hover });
            let text = match self.active_tab() {
                Some(tab) if !tab.is_internal() => tab.shown_url(),
                Some(tab) if tab.internal == "newtab" => "Search or enter address".into(),
                Some(tab) => tab.shown_title(),
                None => String::new(),
            };
            let tb = Rect::new(a.x + self.px(10.0), a.y, a.w - self.px(20.0), a.h);
            g.text(&text, t.title, p.muted, tb, Align::Left, true);
        }

        let pins = self.pin_tabs();
        for (i, r) in self.lay.pins.iter().enumerate() {
            let Some(&index) = pins.get(i) else { break };
            let tab = &self.tabs[index];
            let live = active == Some(index);
            let over = self.hot == Hot::Pin && self.hot_index == Some(i);
            let fill = if live { p.pin_live } else if over { p.side_hover } else { p.side_tile };
            g.round_rect(*r, self.px(7.0), fill);
            let letter: String = tab.pin.chars().next().map(String::from).unwrap_or_else(|| "•".into());
            g.text(&letter, t.pin, if live { p.ink } else { p.muted }, *r, Align::Centre, false);
        }

        let rows = self.row_tabs();
        let list = self.lay.list;
        g.clip(list);
        for (i, r) in self.lay.rows.iter().enumerate() {
            let Some(&index) = rows.get(i) else { break };
            if r.bottom() < list.y || r.y > list.bottom() {
                continue;
            }
            let over = self.hot == Hot::Row && self.hot_index == Some(i);
            self.paint_row(g, &self.tabs[index], *r, active == Some(index), over, over && self.hot_close);
        }
        g.unclip();
        // How much more there is, and where in it this is.
        if self.lay.most > 0.0 {
            let part = list.h / (list.h + self.lay.most);
            let y = list.y + self.scroll * part;
            g.round_rect(Rect::new(list.right() + self.px(3.0), y, self.px(3.0), list.h * part), self.px(1.5), p.faint);
        }

        for (i, r) in self.lay.foot.iter().enumerate() {
            if self.hot == FOOT[i] {
                g.round_rect(*r, self.px(6.0), p.hover);
            }
            let kept = if self.kept_page { Glyph::BookmarkFull } else { Glyph::Bookmark };
            g.glyph([Glyph::Home, kept, Glyph::Menu][i], *r, p.muted, self.px(1.2));
        }
        let place = if self.private { "Private" } else { SPACES[self.space as usize] };
        let note = if self.note.is_empty() { place } else { &self.note };
        if let ([_, marks, menu], false) = (&self.lay.foot[..], note.is_empty()) {
            let r = Rect::new(marks.right() + self.px(4.0), marks.y, menu.x - marks.right() - self.px(8.0), marks.h);
            g.text(note, t.small, p.ink, r, Align::Left, true);
        }

        let n = self.lay.new_tab;
        if self.hot == Hot::Plus {
            g.round_rect(n, self.px(7.0), p.hover);
        }
        g.glyph(Glyph::Plus, Rect::new(n.x + self.px(4.0), n.y, self.px(16.0), n.h), p.muted, self.px(1.2));
        let font = if app::roomy_tabs() { t.title_roomy } else { t.title };
        g.text("New tab", font, p.muted, Rect::new(n.x + self.px(26.0), n.y, n.w - self.px(30.0), n.h), Align::Left, true);
    }

    /// The × at the right of a tab's row.
    fn row_close(&self, row: Rect) -> Rect {
        let s = (row.h - self.px(8.0)).min(self.px(22.0));
        Rect::new(row.right() - s - self.px(4.0), row.y + (row.h - s) / 2.0, s, s)
    }

    fn paint_row(&self, g: &Gfx, tab: &Tab, row: Rect, live: bool, over: bool, over_close: bool) {
        let t = theme::get();
        let p = t.palette;
        if live {
            g.round_rect(row, self.px(7.0), p.wash);
            if p.contrast {
                g.round_rect_stroke(Rect::new(row.x + 1.0, row.y + 1.0, row.w - 2.0, row.h - 2.0), self.px(7.0), p.ink, 1.0);
            }
        } else if over {
            g.round_rect(row, self.px(7.0), p.hover);
        }
        let inset = self.px(9.0);
        let close = self.row_close(row);
        let close_room = row.right() - close.x + self.px(4.0);
        let speaker_room = close_room + if tab.muted { self.px(20.0) } else { 0.0 };
        let mut text_box = Rect::new(row.x + inset, row.y, row.w - inset - speaker_room, row.h);
        let ink = if live { p.ink } else { p.muted };
        let font = if app::roomy_tabs() { t.title_roomy } else { t.title };
        // The site's icon before the title; until there is one, its letter;
        // and while the page is on its way, a ring that turns.
        let size = self.px(16.0);
        let spot = Rect::new(text_box.x, row.y + (row.h - size) / 2.0, size, size);
        if tab.loading {
            let ring = Rect::new(spot.x + 2.0, spot.y + 2.0, size - 4.0, size - 4.0);
            g.arc(ring, 0.0, 360.0, p.faint, self.px(1.6));
            g.arc(ring, (self.spin * 30 % 360) as f64 - 90.0, 100.0, p.ink, self.px(1.6));
        } else if let Some(icon) = &tab.icon {
            g.image(icon, spot);
        } else {
            // Only an outline while the tab sleeps: there is no page in it yet.
            if tab.asleep {
                g.round_rect_stroke(Rect::new(spot.x + 0.5, spot.y + 0.5, size - 1.0, size - 1.0), self.px(4.0), p.faint, 1.0);
            } else {
                g.round_rect(spot, self.px(4.0), p.hairline);
            }
            let letter: String = tab.shown_title().chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect()).unwrap_or_default();
            g.text(&letter, t.pin, p.muted, spot, Align::Centre, false);
        }
        text_box.x += size + self.px(8.0);
        text_box.w -= size + self.px(8.0);
        g.text(&tab.shown_title(), font, ink, text_box, Align::Left, true);
        if tab.muted {
            let speaker = Rect::new(close.x - self.px(20.0), row.y, self.px(18.0), row.h);
            g.glyph(Glyph::SpeakerMute, speaker, if live { p.ink } else { p.muted }, self.px(1.1));
        }
        if over_close {
            g.round_rect(close, self.px(5.0), p.field_stroke);
        }
        let (cx, cy, k) = (close.x + close.w / 2.0, close.y + close.h / 2.0, self.px(4.0));
        // On every row, but quieter than the title until the pointer is there.
        let ink = if live || over_close { p.ink } else if over || p.contrast { p.muted } else { Colour { a: 150, ..p.muted } };
        g.line(cx - k, cy - k, cx + k, cy + k, ink, self.px(1.2));
        g.line(cx + k, cy - k, cx - k, cy + k, ink, self.px(1.2));
    }

    fn paint_band(&self, g: &Gfx) {
        let t = theme::get();
        let p = t.palette;
        let tab = self.active_tab();
        for (i, r) in self.lay.doors.iter().enumerate() {
            let kind = [Hot::Back, Hot::Forward, Hot::Reload][i];
            if self.hot == kind {
                g.round_rect(*r, self.px(6.0), p.hover);
            }
            let enabled = match i {
                0 => tab.is_some_and(|t| t.can_back),
                1 => tab.is_some_and(|t| t.can_forward),
                _ => tab.is_some(),
            };
            let glyph = match i {
                0 => Glyph::Back,
                1 => Glyph::Forward,
                _ if tab.is_some_and(|t| t.loading) => Glyph::Stop,
                _ => Glyph::Reload,
            };
            g.glyph(glyph, *r, if enabled { p.ink } else { p.faint }, self.px(1.3));
        }

        // The lights: grey while the window is in the background, and their
        // signs show while the pointer is on any of them.
        let front = unsafe { GetForegroundWindow() } == self.hwnd;
        let over_any = matches!(self.hot, Hot::Minimise | Hot::Maximise | Hot::Close);
        let colours = [Colour::rgb(1.0, 0.737, 0.18), Colour::rgb(0.157, 0.784, 0.251), Colour::rgb(1.0, 0.373, 0.341)];
        for (i, r) in self.lay.caption.iter().enumerate() {
            let d = self.px(12.0);
            let dot = Rect::new(r.x + (r.w - d) / 2.0, r.y + (r.h - d) / 2.0, d, d);
            g.round_rect(dot, d / 2.0, if front || over_any { colours[i] } else { p.field_stroke });
            if over_any {
                let ink = Colour::grey_a(0.0, 140);
                let (cx, cy, k) = (dot.x + d / 2.0, dot.y + d / 2.0, self.px(3.0));
                match i {
                    0 => g.line(cx - k, cy, cx + k, cy, ink, self.px(1.2)),
                    1 => {
                        g.line(cx - k, cy, cx + k, cy, ink, self.px(1.2));
                        g.line(cx, cy - k, cx, cy + k, ink, self.px(1.2));
                    }
                    _ => {
                        g.line(cx - k, cy - k, cx + k, cy + k, ink, self.px(1.2));
                        g.line(cx + k, cy - k, cx - k, cy + k, ink, self.px(1.2));
                    }
                }
            }
        }
    }

    fn field_text_box(&self) -> Rect {
        let f = self.lay.field;
        Rect::new(f.x + self.px(36.0), f.y, f.w - self.px(48.0), f.h)
    }

    fn paint_field(&mut self, g: &Gfx) {
        let t = theme::get();
        let p = t.palette;
        let f = self.lay.field;
        g.round_rect(f, self.px(metrics::FIELD_RADIUS), p.popup);
        let stroke = if self.field_focused { p.muted } else { p.field_stroke };
        g.round_rect_stroke(f, self.px(metrics::FIELD_RADIUS), stroke, 1.0);

        // A lock for https, a globe for another address, a magnifier for
        // words: the field says what Return will do before you press it.
        let text = self.field_string();
        let glyph = match address::url(&text) {
            Some(url) if url.to_lowercase().starts_with("https://") => Glyph::Lock,
            Some(_) => Glyph::Globe,
            None => Glyph::Search,
        };
        let size = self.px(18.0);
        g.glyph(glyph, Rect::new(f.x + self.px(11.0), f.y + (f.h - size) / 2.0, size, size), p.muted, self.px(1.2));

        let tb = self.field_text_box();
        if text.is_empty() {
            g.text("Search or enter address", t.field, p.muted, tb, Align::Left, false);
        }
        // The text scrolls so the caret is always in the box.
        let before: String = self.field_text[..self.caret.min(self.field_text.len())].iter().collect();
        let (caret_x, line_h) = g.measure(&before, t.field);
        let (full_w, _) = g.measure(&text, t.field);
        let selected = self.selection();
        if selected == Some((0, self.field_text.len())) {
            self.field_scroll = 0.0;
        } else if caret_x - self.field_scroll > tb.w - 2.0 {
            self.field_scroll = caret_x - tb.w + 2.0;
        } else if caret_x < self.field_scroll {
            self.field_scroll = caret_x;
        }
        self.field_scroll = self.field_scroll.max(0.0).min((full_w - tb.w + 2.0).max(0.0));

        g.clip(tb);
        let y = tb.y + (tb.h - line_h) / 2.0;
        if let Some((from, to)) = selected {
            let edge = |n: usize| g.measure(&self.field_text[..n].iter().collect::<String>(), t.field).0 - self.field_scroll;
            let (from, to) = (edge(from), edge(to));
            g.round_rect(Rect::new(tb.x + from, y, to - from, line_h), self.px(3.0), if p.contrast { p.wash } else { p.field_stroke });
        }
        g.text_at(&text, t.field, p.ink, tb.x - self.field_scroll, y);
        if self.field_focused && self.caret_on && selected.is_none() {
            let x = (tb.x + caret_x - self.field_scroll).floor() + 0.5;
            g.line(x, f.y + self.px(9.0), x, f.bottom() - self.px(9.0), p.ink, 1.0);
        }
        g.unclip();
    }

    fn paint_suggestions(&self, g: &Gfx) {
        let t = theme::get();
        let p = t.palette;
        let row_h = self.px(metrics::SUGGESTION_ROW);
        let b = self.suggestion_box();
        g.round_rect(b, self.px(metrics::CARD_RADIUS), p.popup);
        g.round_rect_stroke(b, self.px(metrics::CARD_RADIUS), p.muted, 1.0);

        for (i, s) in self.suggestions.iter().enumerate() {
            let row = Rect::new(b.x + self.px(6.0), b.y + self.px(6.0) + row_h * i as f64, b.w - self.px(12.0), row_h);
            if self.picked == Some(i) {
                g.round_rect(row, self.px(7.0), p.wash);
                if p.contrast {
                    g.round_rect_stroke(row, self.px(7.0), p.ink, 1.0);
                }
            }
            let size = self.px(18.0);
            let icon = Rect::new(row.x + self.px(8.0), row.y + (row.h - size) / 2.0, size, size);
            let glyph = match s.kind {
                Kind::Search => Glyph::Search,
                Kind::Bookmark => Glyph::Star,
                Kind::Open => Glyph::Forward,
                Kind::Place => Glyph::Globe,
                Kind::History => Glyph::Clock,
            };
            g.glyph(glyph, icon, p.muted, self.px(1.1));
            let line = Rect::new(row.x + self.px(34.0), row.y + self.px(5.0), row.w - self.px(44.0), row.h / 2.0 - self.px(4.0));
            g.text(&s.title, t.suggestion, p.ink, line, Align::Left, true);
            let detail = Rect::new(row.x + self.px(34.0), row.y + row.h / 2.0 - self.px(3.0), row.w - self.px(44.0), row.h / 2.0 - self.px(2.0));
            g.text(&s.detail, t.small, p.muted, detail, Align::Left, true);
        }
    }

    // ---- the pointer ----

    fn suggestion_at(&self, x: f64, y: f64) -> Option<Option<usize>> {
        if !self.field_shown || self.suggestions.is_empty() {
            return None;
        }
        let b = self.suggestion_box();
        if !b.contains(x, y) {
            return None;
        }
        let i = ((y - b.y - self.px(6.0)) / self.px(metrics::SUGGESTION_ROW)).floor();
        Some((i >= 0.0 && (i as usize) < self.suggestions.len()).then_some(i as usize))
    }

    /// The held button's work, wherever the pointer has gone.
    fn dragging(&mut self, x: f64, y: f64) {
        match self.drag {
            Drag::Field => self.move_caret(self.caret_near(x), true),
            Drag::Edge => {
                self.column_width = ((x / self.scale) as i32).clamp(metrics::SIDE_MIN, metrics::SIDE_MAX);
                self.relayout();
            }
            Drag::Tab(id) => {
                let Some(from) = self.index_of(id) else { return };
                let over = if self.tabs[from].is_pinned() { self.lay.pins.iter().position(|r| r.contains(x, y)) } else { self.row_at(x, y) };
                if let Some(to) = over.and_then(|i| self.siblings(from).get(i).copied()).filter(|&to| to != from) {
                    self.move_tab(from, to);
                }
            }
            Drag::None => {}
        }
    }

    fn tool(&self, r: Rect) -> TTTOOLINFOW {
        TTTOOLINFOW {
            cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32,
            uFlags: TTF_SUBCLASS,
            hwnd: self.hwnd,
            uId: 1,
            rect: RECT { left: r.x as i32, top: r.y as i32, right: r.right() as i32, bottom: r.bottom() as i32 },
            lpszText: usize::MAX as *mut u16, // LPSTR_TEXTCALLBACKW: asked for when it is about to show
            ..unsafe { std::mem::zeroed() }
        }
    }

    /// The tooltip goes to what the pointer is on now.
    fn move_tip(&self) {
        let at = |list: &[Rect], i: usize| list.get(i).copied().unwrap_or_default();
        let r = match self.hot {
            Hot::Back => at(&self.lay.doors, 0),
            Hot::Forward => at(&self.lay.doors, 1),
            Hot::Reload => at(&self.lay.doors, 2),
            Hot::Minimise => at(&self.lay.caption, 0),
            Hot::Close => at(&self.lay.caption, 2),
            Hot::Plus => self.lay.new_tab,
            Hot::Field if !self.field_shown => self.lay.address,
            Hot::Pin => at(&self.lay.pins, self.hot_index.unwrap_or(0)),
            Hot::Row => {
                let row = at(&self.lay.rows, self.hot_index.unwrap_or(0));
                if self.hot_close { self.row_close(row) } else { row }
            }
            _ => FOOT.iter().position(|h| *h == self.hot).map(|i| at(&self.lay.foot, i)).unwrap_or_default(),
        };
        unsafe {
            SendMessageW(self.tip, TTM_POP, 0, 0);
            SendMessageW(self.tip, TTM_NEWTOOLRECTW, 0, &self.tool(r) as *const _ as LPARAM);
        }
    }

    /// What the tooltip says about what the pointer is on.
    fn hot_text(&self) -> String {
        let about = |list: Vec<usize>| match list.get(self.hot_index.unwrap_or(0)).and_then(|&i| self.tabs.get(i)) {
            Some(t) if t.is_internal() => t.shown_title(),
            Some(t) => format!("{}\r\n{}", t.shown_title(), t.url),
            None => String::new(),
        };
        match self.hot {
            Hot::Back => "Back (Alt+Left)".into(),
            Hot::Forward => "Forward (Alt+Right)".into(),
            Hot::Reload if self.active_tab().is_some_and(|t| t.loading) => "Stop loading".into(),
            Hot::Reload => "Reload (Ctrl+R)".into(),
            Hot::Minimise => "Minimise".into(),
            Hot::Close => "Close the window (Ctrl+Shift+W)".into(),
            Hot::Plus => "New tab (Ctrl+T)".into(),
            Hot::Home => "New Tab page".into(),
            Hot::Marks if self.kept_page => "Bookmarks (Ctrl+Shift+B). This page is one".into(),
            Hot::Marks => "Bookmarks (Ctrl+Shift+B)".into(),
            Hot::Menu => "History, downloads, settings and more".into(),
            Hot::Row if self.hot_close => "Close the tab".into(),
            Hot::Row => about(self.row_tabs()),
            Hot::Pin => about(self.pin_tabs()),
            Hot::Field => self.active_tab().map(|t| t.shown_url()).unwrap_or_default(),
            _ => String::new(),
        }
    }

    fn mouse_move(&mut self, x: f64, y: f64) {
        if self.drag != Drag::None {
            self.dragging(x, y);
            return;
        }
        let was = (self.hot, self.hot_index, self.hot_close);
        self.hot = Hot::None;
        self.hot_index = None;
        self.hot_close = false;
        if let Some(picked) = self.suggestion_at(x, y) {
            if picked.is_some() && picked != self.picked {
                self.picked = picked;
                self.redraw();
            }
        } else if (self.field_shown && self.lay.field.contains(x, y)) || (app::show_url() && self.lay.address.contains(x, y)) {
            self.hot = Hot::Field;
        } else if let Some(i) = self.lay.caption.iter().position(|r| r.contains(x, y)) {
            self.hot = [Hot::Minimise, Hot::Maximise, Hot::Close][i];
        } else if let Some(i) = self.lay.doors.iter().position(|r| r.contains(x, y)) {
            self.hot = [Hot::Back, Hot::Forward, Hot::Reload][i];
        } else if let Some(i) = self.lay.foot.iter().position(|r| r.contains(x, y)) {
            self.hot = FOOT[i];
        } else if self.at_edge(x, y) {
            self.hot = Hot::Edge;
        } else if let Some(i) = self.lay.pins.iter().position(|r| r.contains(x, y)) {
            self.hot = Hot::Pin;
            self.hot_index = Some(i);
        } else if let Some(i) = self.row_at(x, y) {
            self.hot = Hot::Row;
            self.hot_index = Some(i);
            self.hot_close = self.row_close(self.lay.rows[i]).contains(x, y);
        } else if self.lay.new_tab.contains(x, y) {
            self.hot = Hot::Plus;
        }
        if (self.hot, self.hot_index, self.hot_close) != was {
            self.move_tip();
            self.redraw();
        }
    }

    fn mouse_down(&mut self, x: f64, y: f64, button: u8) {
        if let Some(picked) = self.suggestion_at(x, y) {
            if let (Some(i), 0) = (picked, button) {
                self.take_suggestion(i);
            }
            return;
        }
        // The address in the column opens the field to type in.
        if button == 0 && app::show_url() && self.lay.address.contains(x, y) {
            self.show_field(true);
            return;
        }
        if self.field_shown && self.lay.field.contains(x, y) {
            self.field_focused = true;
            engine::unfocus();
            unsafe { SetFocus(self.hwnd); SetTimer(self.hwnd, CARET_TIMER, 530, None) };
            if button == 0 {
                let shift = unsafe { GetKeyState(VK_SHIFT as i32) } < 0;
                self.move_caret(self.caret_near(x), shift);
                self.hold(Drag::Field);
            }
            return;
        }
        if button == 0 && self.at_edge(x, y) {
            self.hold(Drag::Edge);
            return;
        }
        if button == 0 {
            if let Some(i) = self.lay.caption.iter().position(|r| r.contains(x, y)) {
                unsafe {
                    match i {
                        0 => {
                            ShowWindow(self.hwnd, SW_MINIMIZE);
                        }
                        1 => {
                            ShowWindow(self.hwnd, if IsZoomed(self.hwnd) != 0 { SW_RESTORE } else { SW_MAXIMIZE });
                        }
                        _ => {
                            PostMessageW(self.hwnd, WM_CLOSE, 0, 0);
                        }
                    }
                }
                return;
            }
            if let Some(i) = self.lay.doors.iter().position(|r| r.contains(x, y)) {
                match i {
                    0 => self.go_back(),
                    1 => self.go_forward(),
                    _ => {
                        if let Some(t) = self.active_tab().filter(|t| t.loading) {
                            engine::stop(t.id);
                        } else {
                            self.reload();
                        }
                    }
                }
                return;
            }
        }
        if let Some(i) = self.lay.pins.iter().position(|r| r.contains(x, y)) {
            if let Some(&index) = self.pin_tabs().get(i) {
                match button {
                    2 => self.tab_menu(index, x, y),
                    _ => self.pick_up(index),
                }
            }
            return;
        }
        if let Some(i) = self.row_at(x, y) {
            if let Some(&index) = self.row_tabs().get(i) {
                let on_close = self.row_close(self.lay.rows[i]).contains(x, y);
                match button {
                    0 if on_close => self.close_tab(index),
                    1 => self.close_tab(index),
                    2 => self.tab_menu(index, x, y),
                    _ => self.pick_up(index),
                }
            }
            return;
        }
        if button == 0 && self.lay.new_tab.contains(x, y) {
            self.new_tab();
            return;
        }
        if let (Some(i), 0) = (self.lay.foot.iter().position(|r| r.contains(x, y)), button) {
            match FOOT[i] {
                Hot::Home => self.open_internal_page("newtab"),
                Hot::Marks => self.open_internal_page("bookmarks"),
                _ => self.main_menu(),
            }
            return;
        }
        // Anywhere else puts the field away, as Escape does.
        if self.field_shown {
            self.show_field(false);
        }
    }

    /// The button is held: what it moves follows the pointer until it is let go.
    fn hold(&mut self, drag: Drag) {
        unsafe { SetCapture(self.hwnd) };
        self.drag = drag;
    }

    /// A tab pressed is shown, and can be dragged to another place.
    fn pick_up(&mut self, index: usize) {
        let id = self.tabs[index].id;
        self.select_tab(index);
        self.hold(Drag::Tab(id));
    }

    fn wheel(&mut self, x: f64, y: f64, delta: i32) {
        // Over the column, the wheel scrolls the tabs; over the page, the page
        // has it.
        if self.lay.column.contains(x, y) && self.lay.most > 0.0 {
            self.scroll -= delta as f64 / WHEEL_DELTA as f64 * self.px(90.0);
            self.relayout();
            self.mouse_move(x, y);
        }
    }

    fn new_tab(&mut self) {
        self.add_internal_page("newtab", false);
        self.focus_field();
    }

    /// Windows' menu at a point, and the number of what was picked; 0 for
    /// nothing. An item numbered 0 is a line between two groups.
    fn menu(&self, items: &[(usize, &str)], x: f64, y: f64, place: TRACK_POPUP_MENU_FLAGS) -> i32 {
        unsafe {
            let menu = CreatePopupMenu();
            for (id, text) in items {
                let text = wide(text);
                AppendMenuW(menu, if *id == 0 { MF_SEPARATOR } else { MF_STRING }, *id, text.as_ptr());
            }
            let mut at = POINT { x: x as i32, y: y as i32 };
            ClientToScreen(self.hwnd, &mut at);
            let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | place, at.x, at.y, 0, self.hwnd, std::ptr::null());
            DestroyMenu(menu);
            picked
        }
    }

    /// Everything a page can be asked for that has no button of its own. Each
    /// is its key, pressed: 0x100 for Shift.
    fn main_menu(&mut self) {
        let can_mark = self.active_tab().is_some_and(|t| !t.is_internal() && !t.url.is_empty());
        let mut items = vec![(0x4E, "New Window\tCtrl+N"), (0x14E, "New Private Window\tCtrl+Shift+N"), (0x154, "Reopen Closed Tab\tCtrl+Shift+T"), (0x131, "Home Workspace\tCtrl+Shift+1"), (0x132, "School Workspace\tCtrl+Shift+2"), (0x133, "Work Workspace\tCtrl+Shift+3"), (0x14B, "Search Tabs\tCtrl+Shift+K"), (VK_F9 as usize, "Reader View\tF9"), (0, "")];
        if can_mark {
            items.push((0x44, if self.kept_page { "Remove Bookmark\tCtrl+D" } else { "Bookmark This Page\tCtrl+D" }));
        }
        items.extend([
            (0x142, "Bookmarks\tCtrl+Shift+B"),
            (0x48, "History\tCtrl+H"),
            (0x4A, "Downloads\tCtrl+J"),
            (0, ""),
            (VK_OEM_COMMA as usize, "Settings\tCtrl+,"),
            (0x51, "Quit\tCtrl+Q"),
        ]);
        let Some(r) = self.lay.foot.last().copied() else { return };
        let picked = self.menu(&items, r.x, r.y - self.px(4.0), TPM_BOTTOMALIGN) as u32;
        if picked != 0 {
            self.key(picked & 0xFF, true, picked & 0x100 != 0, false);
        }
    }

    fn tab_menu(&mut self, index: usize, x: f64, y: f64) {
        let Some(tab) = self.tabs.get(index).cloned() else { return };
        let host = address::host(&tab.url);
        let mut items = vec![(100, "Close Tab"), (101, "Duplicate")];
        if !tab.is_internal() {
            items.push((102, if tab.is_pinned() { "Unpin Tab" } else { "Pin Tab" }));
        }
        items.extend([(104, if tab.muted { "Unmute Tab" } else { "Mute Tab" }), (0, ""), (103, "Copy Address")]);
        if !tab.is_internal() && !host.is_empty() && shield::enabled() {
            items.push((105, if shield::paused_on(&host) { "Block Ads Here Again" } else { "Stop Blocking Ads on This Site" }));
        }
        if self.split.is_some_and(|(a, b)| a == tab.id || b == tab.id) {
            items.push((107, "End Split View"));
        } else if self.active != Some(index) {
            items.push((106, "Show Beside This Tab"));
        }
        let picked = self.menu(&items, x, y, 0);
        // The menu ran its own loop; the tab may have moved or gone meanwhile.
        let Some(index) = self.index_of(tab.id) else { return };
        match picked {
            100 => self.close_tab(index),
            101 => self.duplicate(index),
            106 => {
                if let Some(on) = self.active_tab().map(|t| t.id) {
                    self.split = Some((on, tab.id));
                    self.relayout();
                    self.show_panes();
                    self.relayout();
                }
            }
            107 => {
                for (id, _) in self.panes() {
                    if engine::has(id) && self.active_tab().is_some_and(|t| t.id != id) {
                        engine::set_visible(id, false);
                    }
                }
                self.split = None;
                self.show_panes();
                self.relayout();
            }
            102 => self.toggle_pin(index),
            103 => copy_text(self.hwnd, &tab.shown_url()),
            104 => self.toggle_mute(index),
            105 => {
                shield::pause(&host, !shield::paused_on(&host));
                if engine::has(tab.id) {
                    engine::reload(tab.id);
                }
            }
            _ => {}
        }
    }

    // ---- the keys ----

    fn key(&mut self, vk: u32, control: bool, shift: bool, alt: bool) -> bool {
        if self.field_focused && !alt && self.field_key(vk, control, shift) {
            return true;
        }
        let vk16 = vk as u16;
        if control && !alt {
            let shown = self.in_order();
            let count = shown.len();
            let a = self.active.unwrap_or(0);
            match vk16 {
                0x54 /* T */ => {
                    if shift {
                        self.reopen_closed_tab();
                    } else {
                        self.new_tab();
                    }
                    return true;
                }
                0x4B /* K */ if shift => {
                    self.search_tabs();
                    return true;
                }
                0x57 /* W */ => {
                    if shift {
                        unsafe { PostMessageW(self.hwnd, WM_CLOSE, 0, 0) };
                    } else if let Some(a) = self.active {
                        self.close_tab(a);
                    }
                    return true;
                }
                0x4C /* L */ | 0x45 /* E */ => {
                    self.focus_field();
                    return true;
                }
                0x52 /* R */ => {
                    self.reload();
                    return true;
                }
                0x44 /* D */ => {
                    self.bookmark_active();
                    return true;
                }
                0x48 /* H */ => {
                    self.open_internal_page("history");
                    return true;
                }
                0x4A /* J */ => {
                    self.open_internal_page("downloads");
                    return true;
                }
                0x42 /* B */ if shift => {
                    self.open_internal_page("bookmarks");
                    return true;
                }
                VK_OEM_COMMA => {
                    self.open_internal_page("settings");
                    return true;
                }
                // With Shift, the tab moves instead.
                VK_PRIOR | VK_NEXT if shift => {
                    if self.active.is_some() {
                        let near = self.siblings(a);
                        let at = near.iter().position(|&i| i == a).unwrap_or(0);
                        let to = if vk16 == VK_PRIOR { at.checked_sub(1) } else { Some(at + 1) };
                        if let Some(&to) = to.and_then(|i| near.get(i)) {
                            self.reveal = true;
                            self.move_tab(a, to);
                        }
                    }
                    return true;
                }
                VK_TAB | VK_PRIOR | VK_NEXT if count > 0 => {
                    let back = vk16 == VK_PRIOR || (vk16 == VK_TAB && shift);
                    let at = shown.iter().position(|&i| i == a).unwrap_or(0);
                    self.select_tab(shown[if back { (at + count - 1) % count } else { (at + 1) % count }]);
                    return true;
                }
                0x4E /* N */ if shift => {
                    open_as(false, true);
                    return true;
                }
                0x4E /* N */ => {
                    // A window of its own, with nothing in it yet.
                    open(false);
                    return true;
                }
                0x51 /* Q */ => {
                    quit(true);
                    return true;
                }
                0x31..=0x33 if shift => {
                    self.switch_space((vk16 - 0x31) as u8);
                    return true;
                }
                0x31..=0x39 => {
                    // Ctrl+9 is always the last tab, as in other browsers.
                    let index = if vk16 == 0x39 { count.saturating_sub(1) } else { (vk16 - 0x31) as usize };
                    if index < count {
                        self.select_tab(shown[index]);
                    }
                    return true;
                }
                _ => {}
            }
        }
        if alt && !control && vk16 == VK_LEFT {
            self.go_back();
            return true;
        }
        if alt && !control && vk16 == VK_RIGHT {
            self.go_forward();
            return true;
        }
        if vk16 == VK_F9 {
            if let Some(t) = self.active_tab().filter(|t| !t.is_internal()) {
                engine::reader(t.id);
            }
            return true;
        }
        if vk16 == VK_F5 {
            self.reload();
            return true;
        }
        if vk16 == VK_F6 {
            self.focus_field();
            return true;
        }
        if vk16 == VK_ESCAPE && self.field_shown {
            self.show_field(false);
            return true;
        }
        false
    }

    /// The keys a field takes, while it is up.
    fn field_key(&mut self, vk: u32, control: bool, shift: bool) -> bool {
        let len = self.field_text.len();
        match vk as u16 {
            VK_ESCAPE => {
                if !self.suggestions.is_empty() {
                    self.suggestions.clear();
                    self.picked = None;
                    self.relayout();
                } else {
                    self.show_field(false);
                }
            }
            VK_RETURN => self.submit_field(),
            // With Ctrl, a word at a time; with Shift, the arrows select.
            VK_BACK | VK_DELETE => {
                if self.selection().is_none() {
                    self.anchor = self.beside(vk as u16 == VK_BACK, control);
                }
                self.replace_selection();
                self.edited();
            }
            VK_LEFT | VK_RIGHT => {
                let back = vk as u16 == VK_LEFT;
                let to = match self.selection() {
                    Some((from, to)) if !shift && !control => if back { from } else { to },
                    _ => self.beside(back, control),
                };
                self.move_caret(to, shift);
            }
            VK_HOME => self.move_caret(0, shift),
            VK_END => self.move_caret(len, shift),
            VK_DOWN => {
                if !self.suggestions.is_empty() {
                    self.picked = Some(self.picked.map_or(0, |p| (p + 1).min(self.suggestions.len() - 1)));
                    self.announce_picked();
                    self.redraw();
                }
            }
            VK_UP => {
                if let Some(p) = self.picked {
                    self.picked = p.checked_sub(1);
                    self.announce_picked();
                    self.redraw();
                }
            }
            0x41 /* A */ if control => {
                (self.anchor, self.caret) = (0, len);
                self.redraw();
            }
            0x43 /* C */ | 0x58 /* X */ if control => {
                if let Some((from, to)) = self.selection() {
                    copy_text(self.hwnd, &self.field_text[from..to].iter().collect::<String>());
                    if vk == 0x58 {
                        self.replace_selection();
                        self.edited();
                    }
                }
            }
            0x56 /* V */ if control => {
                if let Some(pasted) = paste_text(self.hwnd) {
                    self.insert(&pasted);
                }
            }
            _ => return false,
        }
        true
    }

    /// The place one letter from the caret, or one word.
    fn beside(&self, back: bool, word: bool) -> usize {
        if word {
            word_edge(&self.field_text, self.caret, back)
        } else if back {
            self.caret.saturating_sub(1)
        } else {
            (self.caret + 1).min(self.field_text.len())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_in_an_address() {
        let text: Vec<char> = "a.com/one two".chars().collect();
        assert_eq!(word_edge(&text, 13, true), 10);
        assert_eq!(word_edge(&text, 10, true), 6);
        assert_eq!(word_edge(&text, 6, true), 5);
        assert_eq!(word_edge(&text, 6, false), 9);
        assert_eq!(word_edge(&text, 9, false), 13);
        assert_eq!((word_edge(&text, 0, true), word_edge(&text, 13, false)), (0, 13));
    }
}

fn copy_text(hwnd: HWND, text: &str) {
    let units: Vec<u16> = wide(text);
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return;
        }
        EmptyClipboard();
        let bytes = units.len() * 2;
        let mem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if !mem.is_null() {
            let dest = GlobalLock(mem) as *mut u16;
            if !dest.is_null() {
                std::ptr::copy_nonoverlapping(units.as_ptr(), dest, units.len());
                GlobalUnlock(mem);
                if SetClipboardData(CF_UNICODETEXT as u32, mem as HANDLE).is_null() {
                    GlobalFree(mem);
                }
            } else {
                GlobalFree(mem);
            }
        }
        CloseClipboard();
    }
}

fn paste_text(hwnd: HWND) -> Option<String> {
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return None;
        }
        let mut out = None;
        let data = GetClipboardData(CF_UNICODETEXT as u32);
        if !data.is_null() {
            let p = GlobalLock(data as HGLOBAL) as *const u16;
            if !p.is_null() {
                let size = GlobalSize(data as HGLOBAL) / 2;
                let units = std::slice::from_raw_parts(p, size);
                out = Some(from_wide(units));
                GlobalUnlock(data as HGLOBAL);
            }
        }
        CloseClipboard();
        out
    }
}
