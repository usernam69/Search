//! A window: a column of tabs down the left, the page as a card beside it, and
//! one field. Typing an address gets you a page; there is nothing else to
//! learn and nothing else to press.
//!
//! Windows' own caption is not drawn. The column's band takes the title bar's
//! place, with back, forward and reload at the top of the column, and the
//! system's minimise, maximise and close are drawn at the top right where
//! Windows puts them, faint until the pointer comes near.
//!
//! The page is WebView2's child window, which Windows composites above everything
//! the window paints. So while the field is up the page steps down below it,
//! and comes back up when the field goes.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::{DwmExtendFrameIntoClientArea, DwmSetWindowAttribute};
use windows_sys::Win32::UI::Controls::MARGINS;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::data::{bookmarks, history, session, Bookmark, ClosedTab, Session, SessionTab};
use crate::theme::{metrics, Align, Colour, Gfx, Glyph, Rect};
use crate::wide::{from_wide, wide};
use crate::{address, app, engine, internal, shield, store, theme};

pub type TabId = u64;

pub const CLASS: &str = "SearchBrowserWindow";
const SESSION_TIMER: usize = 1;
const CARET_TIMER: usize = 2;
const MAX_SUGGESTIONS: usize = 7;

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
    /// Restored, not yet woken: no browser yet.
    pub asleep: bool,
    pub crashed: bool,
    /// The site's icon, once the page has said what it is.
    pub icon: Option<std::rc::Rc<theme::Icon>>,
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
    let window = Box::into_raw(Box::new(BrowserWindow::default()));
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
    for w in live() {
        let w = unsafe { &*w };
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
    /// Back, forward, reload.
    doors: Vec<Rect>,
    /// Minimise, maximise, close.
    caption: Vec<Rect>,
    /// Home and bookmarks, at the foot of the column.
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
    column_width: i32,
    lay: Layout,

    field_shown: bool,
    field_focused: bool,
    field_select_all: bool,
    field_text: Vec<char>,
    caret: usize,
    caret_on: bool,
    field_scroll: f64,
    suggestions: Vec<Suggestion>,
    /// Read from disk when the field comes up, not on every keystroke.
    kept: Vec<Bookmark>,
    picked: Option<usize>,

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

fn system_dark() -> bool {
    let key = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let name = wide("AppsUseLightTheme");
    let mut value: u32 = 1;
    let mut size = 4u32;
    let ok = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD, null_mut(), (&mut value as *mut u32).cast(), &mut size)
    };
    ok == 0 && value == 0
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
            self.add_internal_page(if first { "welcome" } else { "newtab" }, false);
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
        if let Some(tab) = self.active_tab().cloned() {
            if tab.is_internal() && engine::has(tab.id) {
                engine::load_internal(tab.id, &tab.internal);
            }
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
        let text = wide(&format!("{title} — Search"));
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
        self.tabs.push(Tab { id, url: url.to_string(), ..Default::default() });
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
        self.tabs.push(Tab { id, title: internal::title(&page).into(), internal: page, ..Default::default() });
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
        if let Some(i) = self.tabs.iter().position(|t| t.internal == page) {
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
        if !tab.is_internal() && !tab.url.is_empty() {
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

        if self.tabs.is_empty() {
            self.active = None;
            self.add_internal_page("newtab", false);
            return;
        }
        if was_active {
            self.active = None;
            self.select_tab(index.min(self.tabs.len() - 1));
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
        if let Some(prev) = self.active_tab().map(|t| t.id) {
            if prev != id && engine::has(prev) {
                engine::set_visible(prev, false);
            }
        }
        self.active = Some(index);
        // A tab restored from last session wakes here, with the page it was
        // left on.
        self.tabs[index].asleep = false;
        if engine::has(id) {
            self.attach(id);
        } else {
            self.make_page(id);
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

    fn reopen_closed_tab(&mut self) {
        let mut closed = session::read_closed();
        let Some(last) = closed.pop() else { return };
        session::write_closed(&closed);
        let id = next_tab_id();
        let at = last.index.min(self.tabs.len());
        self.tabs.insert(at, Tab { id, url: last.url, title: last.title, ..Default::default() });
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
        if engine::create(id, self.hwnd, &url, &host, tab.muted) {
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
        if self.active_tab().map(|t| t.id) != Some(id) {
            engine::set_visible(id, false);
            return;
        }
        engine::set_visible(id, true);
        self.update_page_bounds();
    }

    fn update_page_bounds(&self) {
        let Some(tab) = self.active_tab() else { return };
        if !engine::has(tab.id) {
            return;
        }
        let r = |x: &Rect| RECT { left: x.x as i32, top: x.y as i32, right: x.right() as i32, bottom: x.bottom() as i32 };
        let page = r(&self.lay.page);
        engine::set_bounds(tab.id, page, Vec::new(), self.px(metrics::CARD_RADIUS) as i32);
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
        tab.url = url.to_string();
        // A page the tab went to from one of the app's own pages is a page now.
        tab.internal.clear();
        tab.crashed = false;
        if is_active && !editing && self.field_shown {
            self.set_field(&address::editable(url), false);
        }
        self.redraw();
    }

    pub fn page_state(&mut self, id: TabId, loading: bool, can_back: bool, can_forward: bool) {
        let Some(tab) = self.tab_mut(id) else { return };
        tab.loading = loading;
        tab.can_back = can_back;
        tab.can_forward = can_forward;
        if loading {
            tab.crashed = false;
        }
        self.redraw();
    }

    pub fn page_crashed(&mut self, id: TabId) {
        if let Some(tab) = self.tab_mut(id) {
            tab.crashed = true;
        }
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
            tab.crashed = false;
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
            if let Some(t) = self.tab_mut(tab.id) {
                t.crashed = false;
            }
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
            unsafe {
                SetFocus(self.hwnd);
                SetTimer(self.hwnd, CARET_TIMER, 530, None);
            }
            self.update_suggestions();
        } else {
            self.field_focused = false;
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
        self.field_select_all = !self.field_text.is_empty();
        self.redraw();
    }

    fn set_field(&mut self, text: &str, select_all: bool) {
        self.field_text = text.chars().collect();
        self.caret = self.field_text.len();
        self.field_select_all = select_all && !self.field_text.is_empty();
        self.field_scroll = 0.0;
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

    /// Takes away what is selected, if all of it is.
    fn replace_selection(&mut self) {
        if self.field_select_all {
            self.field_text.clear();
            self.caret = 0;
            self.field_select_all = false;
            self.field_scroll = 0.0;
        }
    }

    fn insert(&mut self, text: &str) {
        self.replace_selection();
        for c in text.chars().filter(|c| *c != '\r' && *c != '\n') {
            self.field_text.insert(self.caret, c);
            self.caret += 1;
        }
        self.edited();
    }

    fn update_suggestions(&mut self) {
        self.suggestions.clear();
        self.picked = None;
        let text = self.field_string().trim().to_string();
        if !text.is_empty() {
            self.suggestions = self.suggestions_for(&text);
        }
        // The room the page leaves changes with the list.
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
        if let Some(place) = address::url(text) {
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

    fn take_suggestion(&mut self, index: usize) {
        let Some(s) = self.suggestions.get(index).cloned() else { return };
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
            return;
        }
        list.push(Bookmark { title: tab.shown_title(), url: tab.url, ..Default::default() });
        bookmarks::write(&list);
    }

    /// A message from one of the app's own pages, sent through the bridge.
    pub fn run_internal_action(&mut self, from: TabId, action: &str) {
        let low = action.to_lowercase();
        if low == "shield" {
            app::set_shield_on(!app::shield_on());
        } else if low == "glass" {
            app::set_glass(!app::glass());
        } else if low == "roomy" {
            app::set_roomy_tabs(!app::roomy_tabs());
        } else if low == "confirm" {
            app::set_confirm_quit(!app::confirm_quit());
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
        } else if let Some(host) = low.strip_prefix("unpause:") {
            shield::pause(host, false);
        } else if low == "clear-history" {
            history::clear();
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
            WM_NCCALCSIZE if w != 0 => {
                // The whole window is client area. A maximised window has its
                // frame taken off by Windows, so the work area is given back
                // here or the window hangs off the screen.
                if unsafe { IsZoomed(hwnd) } != 0 {
                    unsafe {
                        let params = &mut *(l as *mut NCCALCSIZE_PARAMS);
                        let mut mi: MONITORINFO = std::mem::zeroed();
                        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
                        GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi);
                        params.rgrc[0] = mi.rcWork;
                    }
                }
                0
            }
            WM_NCHITTEST => self.hit_test(lo(l), hi(l)),
            WM_SETTINGCHANGE | WM_THEMECHANGED => {
                self.apply_theme();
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
            WM_MOUSELEAVE => {
                self.tracking = false;
                if self.hot != Hot::None || self.hot_index.is_some() {
                    self.hot = Hot::None;
                    self.hot_index = None;
                    self.redraw();
                }
                0
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                self.mouse_down(lo(l) as f64, hi(l) as f64, 0);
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
                    if let Some(c) = char::from_u32(w as u32) {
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
                } else if w == CARET_TIMER {
                    self.caret_on = !self.caret_on;
                    if self.field_focused {
                        self.redraw();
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
            engine::POPUP_MESSAGE => {
                if let Some((_, url)) = engine::take_popup(w as u64) {
                    self.add_tab(&url, true);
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
        // The column's right edge resizes the column.
        let edge = self.lay.column.right();
        if (fx - edge).abs() <= self.px(3.0) && fy > self.px(metrics::STRIP) {
            return HTCLIENT as isize;
        }
        // The band at the top, where there is nothing to press, drags the
        // window, as a title bar does; so does the column's own top.
        let strip = self.px(metrics::STRIP);
        if fy < strip {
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
        (0..self.tabs.len()).filter(|&i| self.tabs[i].is_pinned()).collect()
    }

    fn row_tabs(&self) -> Vec<usize> {
        (0..self.tabs.len()).filter(|&i| !self.tabs[i].is_pinned()).collect()
    }

    fn layout(&mut self) {
        let mut lay = Layout::default();
        if self.width <= 0 || self.height <= 0 {
            self.lay = lay;
            return;
        }
        let (width, height) = (self.width as f64, self.height as f64);
        let strip = self.px(metrics::STRIP);
        let column = self.px(self.column_width as f64);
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
        lay.foot = (0..2).map(|i| Rect::new(inset + door * i as f64, height - inset - door, door, door)).collect();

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
        for i in 0..self.pin_tabs().len() {
            let x = inset + i as f64 * (pin + pin_gap);
            if x + pin > column - inset {
                break;
            }
            lay.pins.push(Rect::new(x, pin_y, pin, pin));
        }

        // The rows, under the pins.
        let row_h = self.px(if app::roomy_tabs() { metrics::SIDE_ROW_ROOMY } else { metrics::SIDE_ROW });
        let row_gap = self.px(metrics::ROW_GAP);
        let mut y = pin_y + if lay.pins.is_empty() { 0.0 } else { pin + self.px(10.0) };
        for _ in self.row_tabs() {
            lay.rows.push(Rect::new(inset, y, column - inset * 2.0, row_h));
            y += row_h + row_gap;
        }
        // The row that opens a new page, after the last one.
        lay.new_tab = Rect::new(inset, y, column - inset * 2.0, row_h);

        // The field sits in the top band while it is open (Ctrl+L).
        let field_w = self.px(metrics::FIELD_WIDTH).min(width - column - self.px(80.0)).max(self.px(240.0));
        let field_h = self.px(34.0);
        lay.field = Rect::new(column + (width - column - field_w) / 2.0, (strip - field_h) / 2.0, field_w, field_h);

        self.lay = lay;
        // While the field is open the page moves down under it and its
        // suggestions, rather than being covered by them.
        if self.field_shown {
            self.lay.page.y = self.lay.page.y.max(self.field_area().bottom() + gap);
        }
    }

    fn suggestion_box(&self) -> Rect {
        let row = self.px(metrics::SUGGESTION_ROW);
        let f = self.lay.field;
        Rect::new(f.x, f.bottom() + self.px(6.0), f.w, row * self.suggestions.len() as f64 + self.px(12.0))
    }

    /// The field, and the suggestions hanging under it, as one rectangle.
    fn field_area(&self) -> Rect {
        if self.suggestions.is_empty() {
            self.lay.field
        } else {
            self.lay.field.union(&self.suggestion_box())
        }
    }

    // ---- painting ----

    fn paint_now(&mut self) {
        self.own_theme();
        unsafe {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(self.hwnd, &mut ps);
            // Drawn into a picture and handed over in one go, so nothing
            // flickers as the column is repainted.
            let (w, h) = (self.width.max(1), self.height.max(1));
            // A 32-bit picture with alpha, so the glass can show through it.
            let memory = CreateCompatibleDC(dc);
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = w;
            info.bmiHeader.biHeight = -h;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(memory, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            let old = SelectObject(memory, bitmap);
            if let Some((g, _pixels)) = Gfx::over_pixels(bits.cast(), w, h) {
                self.paint(&g);
            }
            BitBlt(dc, 0, 0, w, h, memory, 0, 0, SRCCOPY);
            SelectObject(memory, old);
            DeleteObject(bitmap);
            DeleteDC(memory);
            EndPaint(self.hwnd, &ps);
        }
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
        g.round_rect(self.lay.page, radius, p.card);
        let frame = if app::glass() { Colour { a: 110, ..p.frame } } else { p.frame };
        g.round_corners(self.lay.page, radius, frame);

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
        for (i, r) in self.lay.rows.iter().enumerate() {
            let Some(&index) = rows.get(i) else { break };
            let over = self.hot == Hot::Row && self.hot_index == Some(i);
            self.paint_row(g, &self.tabs[index], *r, active == Some(index), over, over && self.hot_close);
        }

        for (i, r) in self.lay.foot.iter().enumerate() {
            let kind = [Hot::Home, Hot::Marks][i];
            if self.hot == kind {
                g.round_rect(*r, self.px(6.0), p.hover);
            }
            g.glyph([Glyph::Home, Glyph::Bookmark][i], *r, p.muted, self.px(1.2));
        }

        let n = self.lay.new_tab;
        if self.hot == Hot::Plus {
            g.round_rect(n, self.px(7.0), p.hover);
        }
        g.glyph(Glyph::Plus, Rect::new(n.x + self.px(4.0), n.y, self.px(16.0), n.h), p.faint, self.px(1.2));
        let font = if app::roomy_tabs() { t.title_roomy } else { t.title };
        g.text("New tab", font, p.faint, Rect::new(n.x + self.px(26.0), n.y, n.w - self.px(30.0), n.h), Align::Left, true);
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
        } else if over {
            g.round_rect(row, self.px(7.0), p.hover);
        }
        let inset = self.px(9.0);
        let close = self.row_close(row);
        let close_room = row.right() - close.x + self.px(4.0);
        let speaker_room = close_room + if tab.muted { self.px(20.0) } else { 0.0 };
        let mut text_box = Rect::new(row.x + inset, row.y, row.w - inset - speaker_room, row.h);
        // A page on its way has a dot before its title.
        if tab.loading {
            let d = self.px(5.0);
            g.round_rect(Rect::new(text_box.x, row.y + (row.h - d) / 2.0, d, d), d / 2.0, p.muted);
            text_box.x += d + self.px(6.0);
            text_box.w -= d + self.px(6.0);
        }
        let ink = if live { p.ink } else if tab.asleep { p.faint } else { p.muted };
        let font = if app::roomy_tabs() { t.title_roomy } else { t.title };
        // The site's icon before the title; until there is one, its letter.
        let size = self.px(16.0);
        let spot = Rect::new(text_box.x, row.y + (row.h - size) / 2.0, size, size);
        if let Some(icon) = &tab.icon {
            g.image(icon, spot);
        } else {
            g.round_rect(spot, self.px(4.0), p.hairline);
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
        let ink = if live || over_close { p.ink } else { p.muted };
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
        // A soft shadow, then the field itself.
        for i in (1..=5).rev() {
            let i = i as f64;
            g.round_rect(Rect::new(f.x - i, f.y - i + self.px(2.0), f.w + i * 2.0, f.h + i * 2.0), self.px(8.0) + i, Colour::grey_a(0.0, 7));
        }
        g.round_rect(f, self.px(8.0), p.popup);
        let stroke = if self.field_focused { p.muted } else { p.field_stroke };
        g.round_rect_stroke(f, self.px(8.0), stroke, 1.0);

        // A lock for https, a magnifier for words: the field says what Return
        // will do before you press it.
        let text = self.field_string();
        let secure = text.to_lowercase().starts_with("https://");
        let icon = Rect::new(f.x + self.px(11.0), f.y, self.px(18.0), f.h);
        g.glyph(if secure { Glyph::Lock } else { Glyph::Search }, icon, p.muted, self.px(1.2));

        let tb = self.field_text_box();
        if text.is_empty() {
            g.text("Search or enter address", t.field, p.faint, tb, Align::Left, false);
        }
        // The text scrolls so the caret is always in the box.
        let before: String = self.field_text[..self.caret.min(self.field_text.len())].iter().collect();
        let (caret_x, line_h) = g.measure(&before, t.field);
        let (full_w, _) = g.measure(&text, t.field);
        if self.field_select_all {
            self.field_scroll = 0.0;
        } else if caret_x - self.field_scroll > tb.w - 2.0 {
            self.field_scroll = caret_x - tb.w + 2.0;
        } else if caret_x < self.field_scroll {
            self.field_scroll = caret_x;
        }
        self.field_scroll = self.field_scroll.max(0.0).min((full_w - tb.w + 2.0).max(0.0));

        g.clip(tb);
        let y = tb.y + (tb.h - line_h) / 2.0;
        if self.field_select_all && !text.is_empty() {
            g.round_rect(Rect::new(tb.x - 2.0, y, full_w.min(tb.w) + 4.0, line_h), self.px(3.0), p.wash);
        }
        g.text_at(&text, t.field, p.ink, tb.x - self.field_scroll, y);
        if self.field_focused && self.caret_on && !self.field_select_all {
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
        for i in (1..=7).rev() {
            let i = i as f64;
            g.round_rect(Rect::new(b.x - i, b.y - i + self.px(3.0), b.w + i * 2.0, b.h + i * 2.0), self.px(metrics::CARD_RADIUS) + i, Colour::grey_a(0.0, 5));
        }
        g.round_rect(b, self.px(metrics::CARD_RADIUS), p.popup);
        g.round_rect_stroke(b, self.px(metrics::CARD_RADIUS), p.hairline, 1.0);

        for (i, s) in self.suggestions.iter().enumerate() {
            let row = Rect::new(b.x + self.px(6.0), b.y + self.px(6.0) + row_h * i as f64, b.w - self.px(12.0), row_h);
            if self.picked == Some(i) {
                g.round_rect(row, self.px(7.0), p.wash);
            }
            let icon = Rect::new(row.x + self.px(8.0), row.y, self.px(18.0), row.h);
            let glyph = match s.kind {
                Kind::Search => Glyph::Search,
                Kind::Bookmark => Glyph::Star,
                Kind::Open => Glyph::Forward,
                Kind::Place | Kind::History => Glyph::Reload,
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

    fn mouse_move(&mut self, x: f64, y: f64) {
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
            self.hot = [Hot::Home, Hot::Marks][i];
        } else if let Some(i) = self.lay.pins.iter().position(|r| r.contains(x, y)) {
            self.hot = Hot::Pin;
            self.hot_index = Some(i);
        } else if let Some(i) = self.lay.rows.iter().position(|r| r.contains(x, y)) {
            self.hot = Hot::Row;
            self.hot_index = Some(i);
            self.hot_close = self.row_close(self.lay.rows[i]).contains(x, y);
        } else if self.lay.new_tab.contains(x, y) {
            self.hot = Hot::Plus;
        }
        if (self.hot, self.hot_index, self.hot_close) != was {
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
            self.field_select_all = false;
            self.caret = self.field_text.len();
            self.caret_on = true;
            unsafe { SetFocus(self.hwnd); SetTimer(self.hwnd, CARET_TIMER, 530, None) };
            self.redraw();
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
                    _ => self.select_tab(index),
                }
            }
            return;
        }
        if let Some(i) = self.lay.rows.iter().position(|r| r.contains(x, y)) {
            if let Some(&index) = self.row_tabs().get(i) {
                let on_close = self.row_close(self.lay.rows[i]).contains(x, y);
                match button {
                    0 if on_close => self.close_tab(index),
                    1 => self.close_tab(index),
                    2 => self.tab_menu(index, x, y),
                    _ => self.select_tab(index),
                }
            }
            return;
        }
        if button == 0 && self.lay.new_tab.contains(x, y) {
            self.new_tab();
            return;
        }
        if let (Some(i), 0) = (self.lay.foot.iter().position(|r| r.contains(x, y)), button) {
            self.open_internal_page(["newtab", "bookmarks"][i]);
            return;
        }
        // Anywhere else puts the field away, as Escape does.
        if self.field_shown {
            self.show_field(false);
        }
    }

    fn wheel(&mut self, x: f64, y: f64, delta: i32) {
        // Over the column, the wheel walks the tabs; over the page, the page
        // has it.
        if !self.lay.column.contains(x, y) || self.tabs.is_empty() {
            return;
        }
        let a = self.active.unwrap_or(0);
        if delta > 0 && a > 0 {
            self.select_tab(a - 1);
        } else if delta < 0 && a + 1 < self.tabs.len() {
            self.select_tab(a + 1);
        }
    }

    fn new_tab(&mut self) {
        self.add_internal_page("newtab", false);
        self.focus_field();
    }

    fn tab_menu(&mut self, index: usize, x: f64, y: f64) {
        let Some(tab) = self.tabs.get(index).cloned() else { return };
        let host = address::host(&tab.url);
        let item = |menu: HMENU, id: usize, text: &str| {
            let t = wide(text);
            unsafe { AppendMenuW(menu, MF_STRING, id, t.as_ptr()) };
        };
        let picked = unsafe {
            let menu = CreatePopupMenu();
            item(menu, 100, "Close Tab");
            item(menu, 101, "Duplicate");
            if !tab.is_internal() {
                item(menu, 102, if tab.is_pinned() { "Unpin Tab" } else { "Pin Tab" });
            }
            item(menu, 104, if tab.muted { "Unmute Tab" } else { "Mute Tab" });
            AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
            item(menu, 103, "Copy Address");
            if !tab.is_internal() && !host.is_empty() && shield::enabled() {
                let paused = shield::paused_on(&host);
                item(menu, 105, if paused { "Turn Shield Back On Here" } else { "Turn Shield Off for This Site" });
            }
            let mut at = POINT { x: x as i32, y: y as i32 };
            ClientToScreen(self.hwnd, &mut at);
            let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, at.x, at.y, 0, self.hwnd, std::ptr::null());
            DestroyMenu(menu);
            picked
        };
        // The menu ran its own loop; the tab may have moved or gone meanwhile.
        let Some(index) = self.index_of(tab.id) else { return };
        match picked {
            100 => self.close_tab(index),
            101 => self.duplicate(index),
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
        if self.field_focused && self.field_key(vk, control) {
            return true;
        }
        let vk16 = vk as u16;
        if control && !alt {
            let count = self.tabs.len();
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
                VK_TAB | VK_PRIOR | VK_NEXT if count > 0 => {
                    let back = vk16 == VK_PRIOR || (vk16 == VK_TAB && shift);
                    self.select_tab(if back { (a + count - 1) % count } else { (a + 1) % count });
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
                0x31..=0x39 => {
                    // Ctrl+9 is always the last tab, as in other browsers.
                    let index = if vk16 == 0x39 { count.saturating_sub(1) } else { (vk16 - 0x31) as usize };
                    if index < count {
                        self.select_tab(index);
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
    fn field_key(&mut self, vk: u32, control: bool) -> bool {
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
            VK_BACK => {
                if self.field_select_all {
                    self.replace_selection();
                } else if control {
                    // A word at a time.
                    let mut at = self.caret;
                    while at > 0 && self.field_text[at - 1].is_whitespace() {
                        at -= 1;
                    }
                    while at > 0 && !self.field_text[at - 1].is_whitespace() && !"/.?&=#".contains(self.field_text[at - 1]) {
                        at -= 1;
                    }
                    if at == self.caret && at > 0 {
                        at -= 1;
                    }
                    self.field_text.drain(at..self.caret);
                    self.caret = at;
                } else if self.caret > 0 {
                    self.caret -= 1;
                    self.field_text.remove(self.caret);
                }
                self.edited();
            }
            VK_DELETE => {
                if self.field_select_all {
                    self.replace_selection();
                } else if self.caret < len {
                    self.field_text.remove(self.caret);
                }
                self.edited();
            }
            VK_LEFT => {
                if self.field_select_all {
                    self.field_select_all = false;
                    self.caret = 0;
                } else if self.caret > 0 {
                    self.caret -= 1;
                }
                self.caret_on = true;
                self.redraw();
            }
            VK_RIGHT => {
                if self.field_select_all {
                    self.field_select_all = false;
                    self.caret = len;
                } else if self.caret < len {
                    self.caret += 1;
                }
                self.caret_on = true;
                self.redraw();
            }
            VK_HOME => {
                self.caret = 0;
                self.field_select_all = false;
                self.redraw();
            }
            VK_END => {
                self.caret = len;
                self.field_select_all = false;
                self.redraw();
            }
            VK_DOWN => {
                if !self.suggestions.is_empty() {
                    self.picked = Some(self.picked.map_or(0, |p| (p + 1).min(self.suggestions.len() - 1)));
                    self.redraw();
                }
            }
            VK_UP => {
                if let Some(p) = self.picked {
                    self.picked = p.checked_sub(1);
                    self.redraw();
                }
            }
            0x41 /* A */ if control => {
                self.field_select_all = !self.field_text.is_empty();
                self.redraw();
            }
            0x43 /* C */ | 0x58 /* X */ if control => {
                copy_text(self.hwnd, &self.field_string());
                if vk == 0x58 && self.field_select_all {
                    self.replace_selection();
                    self.edited();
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
