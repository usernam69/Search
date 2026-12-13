//! The embedded browser engine every tab's page runs in: CEF, shipped beside
//! Search.exe with no dependency on Edge or a WebView2 install.
//!
//! Everything CEF lives here: its process entry point, its settings, its
//! external message pump, the `search://` scheme that serves the app's own
//! pages, and the handlers that turn what a page does into the window's
//! callbacks. The rest of the app speaks only the functions at the bottom.
//!
//! A handler knows its tab by id only. Each callback looks the tab up again,
//! so one that arrives after its tab or window has gone does nothing.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use cef::*;
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::wide::wide;
use crate::window::{self, TabId};
use crate::{address, data::history, internal, shield, store};

const PUMP_MESSAGE: u32 = WM_APP + 0x57;
const FINISH_MESSAGE: u32 = WM_APP + 0x58;
const TICK_TIMER: usize = 0x5657;
const TICK_MS: u32 = 33;
/// The loop's calls come once per Windows message, far more often than CEF
/// needs, so they are spaced out.
const MIN_PUMP_GAP_MS: u64 = 8;
/// A message the page's key handler posts to its window: a shortcut the
/// window owns. wParam is the key, lParam bit 0 Shift and bit 1 Alt.
pub const SHORTCUT_MESSAGE: u32 = WM_APP + 2;
/// A message a page's handler posts when it wants a tab of its own: the URL
/// waits in `PENDING_POPUPS` under the id in wParam.
pub const POPUP_MESSAGE: u32 = WM_APP + 3;

static INITIALIZED: AtomicBool = AtomicBool::new(false);
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
static FINISHED: AtomicBool = AtomicBool::new(false);
static PUMPING: AtomicBool = AtomicBool::new(false);
static FORCED_CLOSE: AtomicBool = AtomicBool::new(false);
static EXIT_CODE: AtomicI32 = AtomicI32::new(0);
static LAST_PUMP: AtomicU64 = AtomicU64::new(0);
static SHUTDOWN_AT: AtomicU64 = AtomicU64::new(0);
static LOAD_SERIAL: AtomicU64 = AtomicU64::new(0);
static PUMP_WINDOW: AtomicIsize = AtomicIsize::new(0);

fn now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn pump_window() -> HWND {
    PUMP_WINDOW.load(Ordering::SeqCst) as HWND
}

fn text(s: &str) -> CefString {
    CefString::from(s)
}

fn string(s: &CefStringUserfree) -> String {
    CefString::from(s).to_string()
}

fn opt(s: Option<&CefString>) -> String {
    s.map(|s| s.to_string()).unwrap_or_default()
}

// ---- state shared with CEF's other threads ----

/// The page host each tab is on, read by Shield on CEF's IO thread.
fn page_hosts() -> &'static Mutex<HashMap<TabId, String>> {
    static HOSTS: OnceLock<Mutex<HashMap<TabId, String>>> = OnceLock::new();
    HOSTS.get_or_init(Default::default)
}

fn set_page_host(tab: TabId, host: String) {
    page_hosts().lock().unwrap_or_else(|e| e.into_inner()).insert(tab, host);
}

fn page_host(tab: TabId) -> String {
    page_hosts().lock().unwrap_or_else(|e| e.into_inner()).get(&tab).cloned().unwrap_or_default()
}

/// The app's own pages, as bytes, by their name: the scheme handler serves
/// them on CEF's IO thread. Keyed by name, not address, because CEF
/// canonicalises "search://settings" to "search://settings/".
fn pages() -> &'static Mutex<HashMap<String, Arc<Vec<u8>>>> {
    static PAGES: OnceLock<Mutex<HashMap<String, Arc<Vec<u8>>>>> = OnceLock::new();
    PAGES.get_or_init(Default::default)
}

fn remember_page(page: &str, html: String) {
    pages().lock().unwrap_or_else(|e| e.into_inner()).insert(page.to_string(), Arc::new(html.into_bytes()));
}

/// Pages read the window's theme, so they are made here on the UI thread.
fn ensure_page(page: &str) {
    let missing = !pages().lock().unwrap_or_else(|e| e.into_inner()).contains_key(page);
    if missing {
        remember_page(page, internal::html(page));
    }
}

fn page_bytes(page: &str) -> Option<Arc<Vec<u8>>> {
    pages().lock().unwrap_or_else(|e| e.into_inner()).get(page).cloned()
}

/// Links that asked for a window of their own, waiting for their window to
/// take them out of a CEF callback.
fn pending_popups() -> &'static Mutex<HashMap<u64, (TabId, String)>> {
    static P: OnceLock<Mutex<HashMap<u64, (TabId, String)>>> = OnceLock::new();
    P.get_or_init(Default::default)
}

pub fn take_popup(id: u64) -> Option<(TabId, String)> {
    pending_popups().lock().unwrap_or_else(|e| e.into_inner()).remove(&id)
}

fn post_popup(tab: TabId, url: String) {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let Some(hwnd) = window::hwnd_for_tab(tab) else { return };
    let id = NEXT.fetch_add(1, Ordering::SeqCst);
    pending_popups().lock().unwrap_or_else(|e| e.into_inner()).insert(id, (tab, url));
    unsafe { PostMessageW(hwnd, POPUP_MESSAGE, id as usize, 0) };
}

// ---- state on the UI thread ----

struct TabState {
    browser: Option<Browser>,
    host: HWND,
    page: RECT,
    caption: Vec<RECT>,
    radius: i32,
    visible: bool,
    hidden_reported: bool,
    focused: bool,
    muted: bool,
    /// The address whose Shield stylesheet is already in this document, so a
    /// load that reports itself twice does not inject twice.
    injected_for: String,
}

thread_local! {
    static TABS: RefCell<HashMap<TabId, Rc<RefCell<TabState>>>> = RefCell::new(HashMap::new());
    /// Every browser CEF still has open, by its identifier. A tab can be gone
    /// from TABS while its browser is still closing, and CEF must not be shut
    /// down until the last of these has gone.
    static BROWSERS: RefCell<HashMap<i32, Browser>> = RefCell::new(HashMap::new());
}

fn state(tab: TabId) -> Option<Rc<RefCell<TabState>>> {
    TABS.with(|t| t.borrow().get(&tab).cloned())
}

fn browser_of(tab: TabId) -> Option<Browser> {
    state(tab).and_then(|s| s.borrow().browser.clone())
}

fn rect_eq(a: &RECT, b: &RECT) -> bool {
    a.left == b.left && a.top == b.top && a.right == b.right && a.bottom == b.bottom
}

fn apply_bounds(s: &TabState) {
    if s.host.is_null() {
        return;
    }
    let width = s.page.right - s.page.left;
    let height = s.page.bottom - s.page.top;
    if width <= 0 || height <= 0 {
        return;
    }
    unsafe {
        SetWindowPos(s.host, std::ptr::null_mut(), s.page.left, s.page.top, width, height, SWP_NOZORDER | SWP_NOACTIVATE);
        // The page is a card with round corners, and the caption buttons sit
        // over its top right: both are cut out of the browser's own window,
        // which is a plain rectangle.
        let region = CreateRectRgn(0, 0, width, height);
        if region.is_null() {
            return;
        }
        if s.radius > 0 {
            let round = CreateRoundRectRgn(0, 0, width + 1, height + 1, s.radius * 2, s.radius * 2);
            let corners = CreateRectRgn(0, 0, width, height);
            if !round.is_null() && !corners.is_null() {
                CombineRgn(corners, corners, round, RGN_DIFF);
                CombineRgn(region, region, corners, RGN_DIFF);
            }
            if !corners.is_null() {
                DeleteObject(corners);
            }
            if !round.is_null() {
                DeleteObject(round);
            }
        }
        for cut in &s.caption {
            let (l, t, r, b) = (cut.left - s.page.left, cut.top - s.page.top, cut.right - s.page.left, cut.bottom - s.page.top);
            if r <= 0 || b <= 0 || l >= width || t >= height {
                continue;
            }
            let hole = CreateRectRgn(l, t, r, b);
            if !hole.is_null() {
                CombineRgn(region, region, hole, RGN_DIFF);
                DeleteObject(hole);
            }
        }
        // The window owns the region from here.
        SetWindowRgn(s.host, region, 1);
    }
}

fn apply_visibility(s: &mut TabState) {
    if s.host.is_null() {
        return;
    }
    unsafe { ShowWindow(s.host, if s.visible { SW_SHOWNA } else { SW_HIDE }) };
    let hidden = !s.visible;
    if s.hidden_reported != hidden {
        s.hidden_reported = hidden;
        if let Some(host) = s.browser.as_ref().and_then(|b| b.host()) {
            host.was_hidden(hidden as i32);
        }
    }
    if s.visible && s.focused {
        unsafe { SetFocus(s.host) };
        if let Some(host) = s.browser.as_ref().and_then(|b| b.host()) {
            host.set_focus(1);
        }
    }
}

// ---- the app's own pages, as a resource ----

wrap_resource_handler! {
    struct BytesHandler {
        data: Arc<Vec<u8>>,
        at: Arc<Mutex<usize>>,
    }

    impl ResourceHandler {
        fn open(&self, _request: Option<&mut Request>, handle_request: Option<&mut i32>, _callback: Option<&mut Callback>) -> i32 {
            if let Some(h) = handle_request {
                *h = 1;
            }
            1
        }

        fn response_headers(&self, response: Option<&mut Response>, response_length: Option<&mut i64>, _redirect_url: Option<&mut CefString>) {
            if let Some(response) = response {
                response.set_status(200);
                response.set_status_text(Some(&text("OK")));
                response.set_mime_type(Some(&text("text/html")));
                response.set_charset(Some(&text("utf-8")));
            }
            if let Some(len) = response_length {
                *len = self.data.len() as i64;
            }
        }

        fn read(&self, data_out: *mut u8, bytes_to_read: i32, bytes_read: Option<&mut i32>, _callback: Option<&mut ResourceReadCallback>) -> i32 {
            let Some(bytes_read) = bytes_read else { return 0 };
            *bytes_read = 0;
            if data_out.is_null() || bytes_to_read <= 0 {
                return 0;
            }
            let mut at = self.at.lock().unwrap_or_else(|e| e.into_inner());
            let left = self.data.len().saturating_sub(*at);
            if left == 0 {
                return 0;
            }
            let n = left.min(bytes_to_read as usize);
            unsafe { std::ptr::copy_nonoverlapping(self.data.as_ptr().add(*at), data_out, n) };
            *at += n;
            *bytes_read = n as i32;
            1
        }
    }
}

const MISSING_PAGE: &str = "<!doctype html><html><head><meta charset=\"utf-8\"><title>Not found</title></head>\
<body style=\"font:13.5px 'Segoe UI',system-ui,sans-serif;padding:40px 48px;margin:0\">\
<h1 style=\"font-size:22px;font-weight:600;margin:0 0 4px\">Not found</h1>\
<p style=\"color:#888\">This page is not one of Search's own.</p></body></html>";

wrap_scheme_handler_factory! {
    struct SearchScheme;

    impl SchemeHandlerFactory {
        fn create(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, _scheme_name: Option<&CefString>, request: Option<&mut Request>) -> Option<ResourceHandler> {
            let url = request.map(|r| string(&r.url())).unwrap_or_default();
            let data = page_bytes(&internal::path(&url)).unwrap_or_else(|| Arc::new(MISSING_PAGE.as_bytes().to_vec()));
            Some(BytesHandler::new(data, Arc::new(Mutex::new(0))))
        }
    }
}

// ---- Shield, at the network ----

wrap_resource_request_handler! {
    struct ShieldBlock;

    impl ResourceRequestHandler {
        fn on_before_resource_load(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, _request: Option<&mut Request>, _callback: Option<&mut Callback>) -> ReturnValue {
            ReturnValue::CANCEL
        }
    }
}

// ---- the JS bridge, in the page's process ----

// window.chrome.webview.postMessage(action): the app's own pages say what
// they want done, and the message goes to the browser process, where the
// windows are.
wrap_v8_handler! {
    struct Bridge {
        frame: Frame,
    }

    impl V8Handler {
        fn execute(&self, _name: Option<&CefString>, _object: Option<&mut V8Value>, arguments: Option<&[Option<V8Value>]>, _retval: Option<&mut Option<V8Value>>, _exception: Option<&mut CefString>) -> i32 {
            let Some(Some(arg)) = arguments.and_then(|a| a.first()) else { return 1 };
            if arg.is_string() == 0 {
                return 1;
            }
            let action = string(&arg.string_value());
            if action.is_empty() || self.frame.is_valid() == 0 {
                return 1;
            }
            let Some(mut message) = process_message_create(Some(&text("search.action"))) else { return 1 };
            if let Some(args) = message.argument_list() {
                args.set_size(1);
                args.set_string(0, Some(&text(&action)));
            }
            self.frame.send_process_message(ProcessId::BROWSER, Some(&mut message));
            1
        }
    }
}

wrap_render_process_handler! {
    struct Renderer;

    impl RenderProcessHandler {
        fn on_context_created(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, context: Option<&mut V8Context>) {
            let (Some(frame), Some(context)) = (frame, context) else { return };
            // Only the app's own pages get the bridge: a page on the web has
            // no business flipping the app's settings.
            if frame.is_main() == 0 || !string(&frame.url()).starts_with(internal::SCHEME) {
                return;
            }
            let Some(global) = context.global() else { return };
            let none = V8Propertyattribute::default();
            let chrome = match global.value_bykey(Some(&text("chrome"))) {
                Some(v) if v.is_object() != 0 => v,
                _ => {
                    let Some(mut v) = v8_value_create_object(None, None) else { return };
                    global.set_value_bykey(Some(&text("chrome")), Some(&mut v), none);
                    v
                }
            };
            let webview = match chrome.value_bykey(Some(&text("webview"))) {
                Some(v) if v.is_object() != 0 => v,
                _ => {
                    let Some(mut v) = v8_value_create_object(None, None) else { return };
                    chrome.set_value_bykey(Some(&text("webview")), Some(&mut v), none);
                    v
                }
            };
            let mut handler = Bridge::new(frame.clone());
            if let Some(mut f) = v8_value_create_function(Some(&text("postMessage")), Some(&mut handler)) {
                webview.set_value_bykey(Some(&text("postMessage")), Some(&mut f), none);
            }
        }
    }
}

// ---- the app: the custom scheme, and the pump, in every process ----

wrap_browser_process_handler! {
    struct BrowserSide;

    impl BrowserProcessHandler {
        fn on_context_initialized(&self) {
            let mut factory = SearchScheme::new();
            register_scheme_handler_factory(Some(&text("search")), Some(&text("")), Some(&mut factory));
        }

        fn on_schedule_message_pump_work(&self, _delay_ms: i64) {
            // CEF says when it has work. It is always safe to pump a little
            // early: the worst case is one round that finds nothing to do.
            let hwnd = pump_window();
            if !hwnd.is_null() {
                unsafe { PostMessageW(hwnd, PUMP_MESSAGE, 0, 0) };
            }
        }
    }
}

wrap_app! {
    struct SearchApp;

    impl App {
        fn on_register_custom_schemes(&self, registrar: Option<&mut SchemeRegistrar>) {
            // The app's own pages are a standard, secure scheme in every process.
            if let Some(registrar) = registrar {
                let options = sys::cef_scheme_options_t::CEF_SCHEME_OPTION_STANDARD as i32
                    | sys::cef_scheme_options_t::CEF_SCHEME_OPTION_SECURE as i32;
                registrar.add_custom_scheme(Some(&text("search")), options);
            }
        }

        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(BrowserSide::new())
        }

        fn render_process_handler(&self) -> Option<RenderProcessHandler> {
            Some(Renderer::new())
        }
    }
}

// ---- one tab's browser ----

/// The page keeps Tab, Escape, the arrows and everything else; only the
/// window's own shortcuts are taken, and only with Ctrl.
fn accelerator(vk: i32) -> bool {
    let vk = vk as u32;
    matches!(vk as u8 as char, 'L' | 'T' | 'W' | 'R' | 'D' | 'H' | 'J' | 'N' | 'Q' | 'E') && vk < 0x80
        || matches!(vk, 0xBC /* VK_OEM_COMMA */ | 0x09 /* VK_TAB */ | 0x21 /* VK_PRIOR */ | 0x22 /* VK_NEXT */)
        || (0x31..=0x39).contains(&vk)
}

fn main_frame_url(frame: &Option<&mut Frame>) -> Option<String> {
    let frame = frame.as_ref()?;
    (frame.is_main() != 0).then(|| string(&frame.url()))
}

/// What a page's address means for its tab: one of the app's own pages keeps
/// its name, not an address, so nothing is written to the session or History.
fn report_url(tab: TabId, url: &str) {
    if url.is_empty() {
        return;
    }
    if internal::is_internal(url) {
        set_page_host(tab, String::new());
        return;
    }
    set_page_host(tab, address::host(url));
    window::with_tab(tab, |w| w.page_url_changed(tab, url));
}

/// Shield's stylesheet, and YouTube's own ad schedule taken out of its data.
/// Once per document.
fn inject_shield(tab: TabId, frame: &Frame, url: &str) {
    if internal::is_internal(url) {
        return;
    }
    let host = address::host(url);
    if host.is_empty() {
        return;
    }
    let Some(s) = state(tab) else { return };
    {
        let mut s = s.borrow_mut();
        if s.injected_for == url {
            return;
        }
        s.injected_for = url.to_string();
    }
    let css = shield::style_for(&host);
    if !css.is_empty() {
        let script = format!(
            "(function(){{var id='search-shield-style';var old=document.getElementById(id);if(old)old.remove();\
             var s=document.createElement('style');s.id=id;s.textContent={};\
             (document.head||document.documentElement).appendChild(s);}})();",
            js_string(&css)
        );
        frame.execute_java_script(Some(&text(&script)), Some(&text(url)), 0);
    }
    let youtube = shield::youtube_script(&host);
    if !youtube.is_empty() {
        frame.execute_java_script(Some(&text(&youtube)), Some(&text(url)), 0);
    }
}

wrap_life_span_handler! {
    struct LifeSpan {
        tab: TabId,
    }

    impl LifeSpanHandler {
        fn on_after_created(&self, browser: Option<&mut Browser>) {
            let Some(browser) = browser else { return };
            let browser = browser.clone();
            BROWSERS.with(|b| b.borrow_mut().insert(browser.identifier(), browser.clone()));
            let Some(s) = state(self.tab) else {
                // The tab went while its browser was being made.
                if let Some(host) = browser.host() {
                    host.close_browser(1);
                }
                return;
            };
            attach_browser(self.tab, &s, browser);
        }

        fn do_close(&self, browser: Option<&mut Browser>) -> i32 {
            // The app completes every close itself: returning 0 would have CEF
            // send WM_CLOSE to the browser's top-level window, which is the
            // whole app window, not this tab. Destroying the browser's own
            // child window finishes the close, and OnBeforeClose follows.
            if let Some(host) = browser.and_then(|b| b.host()) {
                let hwnd = host.window_handle().0 as HWND;
                if !hwnd.is_null() && unsafe { IsWindow(hwnd) } != 0 {
                    unsafe { DestroyWindow(hwnd) };
                }
            }
            1
        }

        fn on_before_close(&self, browser: Option<&mut Browser>) {
            if let Some(browser) = browser {
                let id = browser.identifier();
                BROWSERS.with(|b| b.borrow_mut().remove(&id));
            }
            let empty = BROWSERS.with(|b| b.borrow().is_empty());
            if SHUTTING_DOWN.load(Ordering::SeqCst) && empty {
                let hwnd = pump_window();
                if !hwnd.is_null() {
                    unsafe { PostMessageW(hwnd, FINISH_MESSAGE, 0, 0) };
                }
            }
        }

        fn on_before_popup(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, _popup_id: i32, target_url: Option<&CefString>, _target_frame_name: Option<&CefString>, _target_disposition: WindowOpenDisposition, _user_gesture: i32, _popup_features: Option<&PopupFeatures>, _window_info: Option<&mut WindowInfo>, _client: Option<&mut Option<Client>>, _settings: Option<&mut BrowserSettings>, _extra_info: Option<&mut Option<DictionaryValue>>, _no_javascript_access: Option<&mut i32>) -> i32 {
            // A link that wants a window of its own gets a tab, behind this one.
            let url = opt(target_url);
            if !url.is_empty() {
                post_popup(self.tab, url);
            }
            1
        }
    }
}

fn attach_browser(tab: TabId, s: &Rc<RefCell<TabState>>, browser: Browser) {
    {
        let mut st = s.borrow_mut();
        if st.browser.is_some() {
            return;
        }
        st.host = browser.host().map(|h| h.window_handle().0 as HWND).unwrap_or(std::ptr::null_mut());
        if st.muted {
            if let Some(host) = browser.host() {
                host.set_audio_muted(1);
            }
        }
        st.browser = Some(browser);
        apply_bounds(&st);
        apply_visibility(&mut st);
    }
    window::with_tab(tab, |w| w.attach(tab));
}

wrap_load_handler! {
    struct Load {
        tab: TabId,
    }

    impl LoadHandler {
        fn on_loading_state_change(&self, _browser: Option<&mut Browser>, is_loading: i32, can_go_back: i32, can_go_forward: i32) {
            let tab = self.tab;
            window::with_tab(tab, |w| w.page_state(tab, is_loading != 0, can_go_back != 0, can_go_forward != 0));
        }

        fn on_load_start(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, _transition_type: TransitionType) {
            let Some(url) = main_frame_url(&frame) else { return };
            if let Some(s) = state(self.tab) {
                s.borrow_mut().injected_for.clear();
            }
            report_url(self.tab, &url);
        }

        fn on_load_end(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, _http_status_code: i32) {
            let Some(url) = main_frame_url(&frame) else { return };
            report_url(self.tab, &url);
            if let Some(frame) = frame {
                inject_shield(self.tab, frame, &url);
            }
            if !internal::is_internal(&url) && !url.is_empty() {
                let tab = self.tab;
                let title = window::with_tab(tab, |w| w.tab_title(tab)).flatten().unwrap_or_default();
                history::note(&url, &title);
            }
        }

        fn on_load_error(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, error_code: Errorcode, _error_text: Option<&CefString>, _failed_url: Option<&CefString>) {
            if main_frame_url(&frame).is_none() {
                return;
            }
            // A navigation that was cancelled — a redirect, a download, a
            // Shield block — is not a page that stopped working.
            let code = sys::cef_errorcode_t::from(error_code);
            if code == sys::cef_errorcode_t::ERR_ABORTED || code == sys::cef_errorcode_t::ERR_BLOCKED_BY_CLIENT {
                return;
            }
            let tab = self.tab;
            window::with_tab(tab, |w| w.page_crashed(tab));
        }
    }
}

wrap_display_handler! {
    struct Display {
        tab: TabId,
    }

    impl DisplayHandler {
        fn on_address_change(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, url: Option<&CefString>) {
            if main_frame_url(&frame).is_none() {
                return;
            }
            report_url(self.tab, &opt(url));
        }

        fn on_title_change(&self, _browser: Option<&mut Browser>, title: Option<&CefString>) {
            let tab = self.tab;
            let title = opt(title);
            window::with_tab(tab, |w| w.page_title_changed(tab, &title));
        }
    }
}

wrap_request_handler! {
    struct Requests {
        tab: TabId,
    }

    impl RequestHandler {
        fn on_open_urlfrom_tab(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, target_url: Option<&CefString>, target_disposition: WindowOpenDisposition, _user_gesture: i32) -> i32 {
            let new_tab = target_disposition == WindowOpenDisposition::NEW_BACKGROUND_TAB
                || target_disposition == WindowOpenDisposition::NEW_FOREGROUND_TAB
                || target_disposition == WindowOpenDisposition::NEW_WINDOW
                || target_disposition == WindowOpenDisposition::NEW_POPUP;
            if !new_tab {
                return 0;
            }
            let url = opt(target_url);
            if !url.is_empty() {
                post_popup(self.tab, url);
            }
            1
        }

        fn resource_request_handler(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, request: Option<&mut Request>, _is_navigation: i32, _is_download: i32, _request_initiator: Option<&CefString>, _disable_default_handling: Option<&mut i32>) -> Option<ResourceRequestHandler> {
            // CEF's IO thread: only the page host map is read here.
            let url = request.map(|r| string(&r.url()))?;
            shield::should_block(&url, &page_host(self.tab)).then(ShieldBlock::new)
        }

        fn on_render_process_terminated(&self, _browser: Option<&mut Browser>, _status: TerminationStatus, _error_code: i32, _error_string: Option<&CefString>) {
            let tab = self.tab;
            window::with_tab(tab, |w| w.page_crashed(tab));
        }

        fn on_document_available_in_main_frame(&self, browser: Option<&mut Browser>) {
            // The earliest moment a document exists: Shield's stylesheet goes
            // in here, before the page has drawn much of anything.
            let Some(frame) = browser.and_then(|b| b.main_frame()) else { return };
            let url = string(&frame.url());
            inject_shield(self.tab, &frame, &url);
        }
    }
}

wrap_keyboard_handler! {
    struct Keys {
        tab: TabId,
    }

    impl KeyboardHandler {
        fn on_pre_key_event(&self, _browser: Option<&mut Browser>, event: Option<&KeyEvent>, _os_event: Option<&mut cef::sys::tagMSG>, is_keyboard_shortcut: Option<&mut i32>) -> i32 {
            let Some(event) = event else { return 0 };
            if event.type_ != KeyEventType::RAWKEYDOWN {
                return 0;
            }
            let control = sys::cef_event_flags_t::EVENTFLAG_CONTROL_DOWN.0 as u32;
            let shift = sys::cef_event_flags_t::EVENTFLAG_SHIFT_DOWN.0 as u32;
            let alt = sys::cef_event_flags_t::EVENTFLAG_ALT_DOWN.0 as u32;
            let vk = event.windows_key_code;
            let f5 = vk == 0x74;
            let f6 = vk == 0x75;
            let alt_arrow = event.modifiers & alt != 0 && (vk == 0x25 || vk == 0x27);
            if !(f5 || f6 || alt_arrow || (event.modifiers & control != 0 && accelerator(vk))) {
                return 0;
            }
            let Some(hwnd) = window::hwnd_for_tab(self.tab) else { return 0 };
            // Out of the page's callback: changing the tab in here would tear
            // down the browser that is calling.
            let flags = (event.modifiers & shift != 0) as isize
                | (((event.modifiers & alt != 0) as isize) << 1)
                | (((event.modifiers & control != 0) as isize) << 2);
            unsafe { PostMessageW(hwnd, SHORTCUT_MESSAGE, vk as usize, flags) };
            if let Some(s) = is_keyboard_shortcut {
                *s = 1;
            }
            1
        }
    }
}

wrap_client! {
    struct TabClient {
        tab: TabId,
    }

    impl Client {
        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(LifeSpan::new(self.tab))
        }
        fn load_handler(&self) -> Option<LoadHandler> {
            Some(Load::new(self.tab))
        }
        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(Display::new(self.tab))
        }
        fn request_handler(&self) -> Option<RequestHandler> {
            Some(Requests::new(self.tab))
        }
        fn keyboard_handler(&self) -> Option<KeyboardHandler> {
            Some(Keys::new(self.tab))
        }

        fn on_process_message_received(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, source_process: ProcessId, message: Option<&mut ProcessMessage>) -> i32 {
            if source_process != ProcessId::RENDERER {
                return 0;
            }
            let Some(message) = message else { return 0 };
            if string(&message.name()) != "search.action" {
                return 0;
            }
            // Only the app's own pages may ask the app to do anything.
            let from_ours = frame.map(|f| f.is_main() != 0 && string(&f.url()).starts_with(internal::SCHEME)).unwrap_or(false);
            if !from_ours {
                return 1;
            }
            let action = message.argument_list().map(|a| string(&a.string(0))).unwrap_or_default();
            if action.is_empty() {
                return 1;
            }
            let tab = self.tab;
            window::with_tab(tab, |w| w.run_internal_action(tab, &action));
            1
        }
    }
}

// ---- the pump ----

fn finish_shutdown() {
    if FINISHED.swap(true, Ordering::SeqCst) {
        return;
    }
    INITIALIZED.store(false, Ordering::SeqCst);
    let hwnd = PUMP_WINDOW.swap(0, Ordering::SeqCst) as HWND;
    if !hwnd.is_null() {
        unsafe {
            KillTimer(hwnd, TICK_TIMER);
            DestroyWindow(hwnd);
        }
    }
    cef::shutdown();
    unsafe { PostQuitMessage(EXIT_CODE.load(Ordering::SeqCst)) };
}

/// One round of CEF work, never nested inside another.
fn pump_work() {
    if !INITIALIZED.load(Ordering::SeqCst) || FINISHED.load(Ordering::SeqCst) {
        return;
    }
    if PUMPING.swap(true, Ordering::SeqCst) {
        return;
    }
    do_message_loop_work();
    PUMPING.store(false, Ordering::SeqCst);

    if !SHUTTING_DOWN.load(Ordering::SeqCst) || FINISHED.load(Ordering::SeqCst) {
        return;
    }
    // A browser that will not close should not hold the app open for ever.
    let waited = now_ms().saturating_sub(SHUTDOWN_AT.load(Ordering::SeqCst));
    let browsers: Vec<Browser> = BROWSERS.with(|b| b.borrow().values().cloned().collect());
    if browsers.is_empty() {
        let hwnd = pump_window();
        if !hwnd.is_null() {
            unsafe { PostMessageW(hwnd, FINISH_MESSAGE, 0, 0) };
        }
    } else if waited > 2500 && !FORCED_CLOSE.swap(true, Ordering::SeqCst) {
        for browser in browsers {
            if let Some(host) = browser.host() {
                host.close_browser(1);
            }
        }
    }
}

unsafe extern "system" fn pump_proc(hwnd: HWND, message: u32, w: usize, l: isize) -> isize {
    match message {
        PUMP_MESSAGE | WM_TIMER => {
            pump_work();
            0
        }
        FINISH_MESSAGE => {
            finish_shutdown();
            0
        }
        _ => DefWindowProcW(hwnd, message, w, l),
    }
}

fn make_pump_window() -> bool {
    if !pump_window().is_null() {
        return true;
    }
    let class = wide("SearchCefPump");
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(pump_proc),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(0, class.as_ptr(), class.as_ptr(), 0, 0, 0, 0, 0, HWND_MESSAGE, std::ptr::null_mut(), instance, std::ptr::null());
        PUMP_WINDOW.store(hwnd as isize, Ordering::SeqCst);
        !hwnd.is_null()
    }
}

// ---- the interface ----

fn module_path() -> std::path::PathBuf {
    std::env::current_exe().unwrap_or_default()
}

fn app_folder() -> std::path::PathBuf {
    module_path().parent().map(|p| p.to_path_buf()).unwrap_or_default()
}

/// The profile CEF keeps beside the app's other files.
pub fn user_data_folder() -> std::path::PathBuf {
    let folder = store::folder().join("CEF");
    let _ = std::fs::create_dir_all(&folder);
    folder
}

/// Called before anything else. A CEF helper process runs its own entry point
/// here and gets the code to exit with; the browser process gets None.
pub fn pre_main() -> Option<i32> {
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
    let args = args::Args::new();
    let mut app = SearchApp::new();
    let code = cef::execute_process(Some(args.as_main_args()), Some(&mut app), std::ptr::null_mut());
    (code >= 0).then_some(code)
}

/// CEF, in the browser process.
pub fn initialize() -> bool {
    if INITIALIZED.load(Ordering::SeqCst) {
        return true;
    }
    if !make_pump_window() {
        store::log("CEF: the message pump window could not be made");
        return false;
    }
    let path = |p: std::path::PathBuf| CefString::from(p.to_string_lossy().as_ref());
    let settings = Settings {
        browser_subprocess_path: path(module_path()),
        root_cache_path: path(user_data_folder()),
        cache_path: path(user_data_folder().join("Cache")),
        log_file: path(store::file("cef.log")),
        resources_dir_path: path(app_folder()),
        locales_dir_path: path(app_folder().join("locales")),
        log_severity: LogSeverity::WARNING,
        // The app's own message loop drives CEF, and CEF says when it has work.
        external_message_pump: 1,
        multi_threaded_message_loop: 0,
        windowless_rendering_enabled: 0,
        // The app is its own helper process, so there is no sandbox to start.
        no_sandbox: 1,
        persist_session_cookies: 1,
        ..Default::default()
    };
    let args = args::Args::new();
    let mut app = SearchApp::new();
    if cef::initialize(Some(args.as_main_args()), Some(&settings), Some(&mut app), std::ptr::null_mut()) != 1 {
        EXIT_CODE.store(get_exit_code(), Ordering::SeqCst);
        store::log("CEF: initialize failed");
        return false;
    }
    INITIALIZED.store(true, Ordering::SeqCst);
    unsafe { SetTimer(pump_window(), TICK_TIMER, TICK_MS, None) };
    true
}

/// Every browser asked to close; CEF shuts down when the last has gone.
pub fn shutdown() {
    if !INITIALIZED.load(Ordering::SeqCst) || FINISHED.load(Ordering::SeqCst) {
        return;
    }
    if SHUTTING_DOWN.swap(true, Ordering::SeqCst) {
        return;
    }
    SHUTDOWN_AT.store(now_ms(), Ordering::SeqCst);
    let browsers: Vec<Browser> = BROWSERS.with(|b| b.borrow().values().cloned().collect());
    for browser in &browsers {
        if let Some(host) = browser.host() {
            host.close_browser(0);
        }
    }
    // With nothing to close, CEF shuts down as soon as the loop comes back
    // round — never from inside one of its own callbacks.
    if browsers.is_empty() {
        let hwnd = pump_window();
        if !hwnd.is_null() {
            unsafe { PostMessageW(hwnd, FINISH_MESSAGE, 0, 0) };
        } else {
            unsafe { PostQuitMessage(0) };
        }
    }
}

/// Called by the app's message loop between Windows messages.
pub fn pump() {
    let now = now_ms();
    if now.saturating_sub(LAST_PUMP.load(Ordering::SeqCst)) < MIN_PUMP_GAP_MS {
        return;
    }
    LAST_PUMP.store(now, Ordering::SeqCst);
    pump_work();
}

pub fn exit_code() -> i32 {
    EXIT_CODE.load(Ordering::SeqCst)
}

pub fn ready() -> bool {
    INITIALIZED.load(Ordering::SeqCst) && !SHUTTING_DOWN.load(Ordering::SeqCst)
}

/// A string as a JavaScript literal, quotes and all.
pub fn js_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Where a tab goes: one of the app's own pages under its one name, made
/// ready to serve, or the address as it is.
fn target_for(url: &str) -> String {
    if url.is_empty() {
        let page = "newtab";
        ensure_page(page);
        return internal::url(page);
    }
    if internal::is_internal(url) {
        let page = internal::path(url);
        ensure_page(&page);
        return internal::url(&page);
    }
    url.to_string()
}

/// A tab's browser, made the first time the tab is shown.
pub fn create(tab: TabId, parent: HWND, url: &str, page_host_now: &str, muted: bool) -> bool {
    if parent.is_null() || !ready() {
        return false;
    }
    if state(tab).is_some() {
        return true;
    }
    let target = target_for(url);
    set_page_host(tab, page_host_now.to_string());
    let s = Rc::new(RefCell::new(TabState {
        browser: None,
        host: std::ptr::null_mut(),
        page: RECT { left: 0, top: 0, right: 0, bottom: 0 },
        caption: Vec::new(),
        radius: 0,
        visible: true,
        hidden_reported: false,
        focused: false,
        muted,
        injected_for: String::new(),
    }));
    TABS.with(|t| t.borrow_mut().insert(tab, s.clone()));

    // A browser inside the app's own window, not one of CEF's Chrome-style
    // windows: the window draws everything but the page.
    let info = WindowInfo { runtime_style: RuntimeStyle::ALLOY, ..Default::default() }
        .set_as_child(cef::sys::HWND(parent.cast()), &Rect { x: 0, y: 0, width: 1, height: 1 });
    let mut client = TabClient::new(tab);
    let settings = BrowserSettings::default();
    let browser = browser_host_create_browser_sync(Some(&info), Some(&mut client), Some(&text(&target)), Some(&settings), None, None);
    match browser {
        Some(browser) => {
            // OnAfterCreated may have attached it already.
            attach_browser(tab, &s, browser);
            true
        }
        None => {
            TABS.with(|t| t.borrow_mut().remove(&tab));
            false
        }
    }
}

pub fn has(tab: TabId) -> bool {
    browser_of(tab).is_some()
}

/// The tab's browser asked to close. From here no callback reaches the tab.
pub fn destroy(tab: TabId) {
    let s = TABS.with(|t| t.borrow_mut().remove(&tab));
    page_hosts().lock().unwrap_or_else(|e| e.into_inner()).remove(&tab);
    let Some(s) = s else { return };
    let browser = s.borrow_mut().browser.take();
    if let Some(host) = browser.and_then(|b| b.host()) {
        // Hidden first, so a page that takes a moment to close is never seen
        // over the next one.
        let hwnd = host.window_handle().0 as HWND;
        if !hwnd.is_null() {
            unsafe { ShowWindow(hwnd, SW_HIDE) };
        }
        // A page with an unload handler may hold the close; force it after
        // that, as a tab that has been closed must go.
        if host.try_close_browser() == 0 {
            host.close_browser(1);
        }
    }
}

pub fn set_visible(tab: TabId, visible: bool) {
    let Some(s) = state(tab) else { return };
    let mut s = s.borrow_mut();
    s.visible = visible;
    apply_visibility(&mut s);
}

pub fn set_bounds(tab: TabId, page: RECT, caption: Vec<RECT>, radius: i32) {
    let Some(s) = state(tab) else { return };
    let mut s = s.borrow_mut();
    let same = rect_eq(&s.page, &page)
        && s.radius == radius
        && s.caption.len() == caption.len()
        && s.caption.iter().zip(&caption).all(|(a, b)| rect_eq(a, b));
    if same {
        return;
    }
    s.page = page;
    s.caption = caption;
    s.radius = radius;
    apply_bounds(&s);
}

pub fn focus(tab: TabId) {
    let Some(s) = state(tab) else { return };
    TABS.with(|t| {
        for (id, other) in t.borrow().iter() {
            if *id != tab {
                if let Ok(mut o) = other.try_borrow_mut() {
                    o.focused = false;
                }
            }
        }
    });
    let mut s = s.borrow_mut();
    s.focused = true;
    if !s.host.is_null() {
        unsafe { SetFocus(s.host) };
    }
    if let Some(host) = s.browser.as_ref().and_then(|b| b.host()) {
        host.set_focus(1);
    }
}

pub fn navigate(tab: TabId, url: &str) {
    if url.is_empty() {
        return;
    }
    let target = target_for(url);
    if let Some(frame) = browser_of(tab).and_then(|b| b.main_frame()) {
        frame.load_url(Some(&text(&target)));
    }
}

/// One of the app's own pages, made again: a switch flipped on the Settings
/// page. It is loaded from a fresh address, so CEF asks the scheme for the new
/// bytes rather than showing the ones it has.
pub fn load_internal(tab: TabId, page: &str) {
    remember_page(page, internal::html(page));
    let serial = LOAD_SERIAL.fetch_add(1, Ordering::SeqCst) + 1;
    if let Some(frame) = browser_of(tab).and_then(|b| b.main_frame()) {
        frame.load_url(Some(&text(&format!("{}?r={serial}", internal::url(page)))));
    }
}

pub fn go_back(tab: TabId) {
    if let Some(b) = browser_of(tab) {
        b.go_back();
    }
}

pub fn go_forward(tab: TabId) {
    if let Some(b) = browser_of(tab) {
        b.go_forward();
    }
}

pub fn reload(tab: TabId) {
    if let Some(b) = browser_of(tab) {
        b.reload();
    }
}

pub fn stop(tab: TabId) {
    if let Some(b) = browser_of(tab) {
        b.stop_load();
    }
}

pub fn set_muted(tab: TabId, muted: bool) {
    let Some(s) = state(tab) else { return };
    let mut s = s.borrow_mut();
    s.muted = muted;
    if let Some(host) = s.browser.as_ref().and_then(|b| b.host()) {
        host.set_audio_muted(muted as i32);
    }
}
