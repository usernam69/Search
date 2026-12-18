//! The browser engine every tab's page runs in: WebView2, the Chromium engine
//! Windows already carries and Microsoft keeps patched. Search ships no engine
//! of its own; the app is one small exe.
//!
//! Everything WebView2 lives here: the one environment all tabs share, a
//! controller per tab inside a host window of the app's own, the `search://`
//! scheme that serves the app's own pages, Shield's network hook, and the
//! events that turn what a page does into the window's callbacks.
//!
//! It is kept light: one browser process for every window; a tab that is not
//! on screen is hidden, and suspended if it stays off screen; and
//! Shield asks WebView2 for its own hosts' requests only, so every other
//! request stays inside the browser.
//!
//! A handler knows its tab by id only. Each callback looks the tab up again,
//! so one that arrives after its tab or window has gone does nothing. WebView2
//! calls everything on the UI thread.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::rc::Rc;

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::*;
use windows::core::{Interface, HRESULT, HSTRING, PCWSTR, PWSTR};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_MENU, VK_SHIFT};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::wide::wide;
use crate::window::{self, TabId};
use crate::{address, data::history, internal, shield, store};

/// A message the page's key handler posts to its window: a shortcut the
/// window owns. wParam is the key, lParam bit 0 Shift, bit 1 Alt, bit 2 Ctrl.
pub const SHORTCUT_MESSAGE: u32 = WM_APP + 2;
/// A message a page's handler posts when it wants a tab of its own: the URL
/// waits in `POPUPS` under the id in wParam.
pub const POPUP_MESSAGE: u32 = WM_APP + 3;

/// Edge's furniture a browser of this kind does not use, and SmartScreen,
/// which would send every address to Microsoft. Each is a documented WebView2
/// switch.
const BROWSER_ARGUMENTS: &str = "--disable-features=msSmartScreenProtection,msWebOOUI,msPdfOOUI,msEdgeSplashScreen,msHubApps \
--no-first-run --disable-domain-reliability";

// The loader, linked into the exe rather than shipped as WebView2Loader.dll:
// it finds the WebView2 runtime Windows carries and starts its browser.
#[link(name = "WebView2LoaderStatic", kind = "static")]
#[link(name = "version")]
#[link(name = "shlwapi")]
extern "system" {
    #[link_name = "CreateCoreWebView2EnvironmentWithOptions"]
    fn create_environment(folder: PCWSTR, data: PCWSTR, options: *mut c_void, handler: *mut c_void) -> HRESULT;
}

struct TabState {
    /// The app's own child window the page sits in: the card's place, with
    /// its round corners and the caption buttons cut out of it.
    host: HWND,
    controller: Option<ICoreWebView2Controller>,
    webview: Option<ICoreWebView2>,
    /// Where to go once the controller exists.
    pending: Option<String>,
    page: RECT,
    caption: Vec<RECT>,
    radius: i32,
    visible: bool,
    focused: bool,
    muted: bool,
    loading: bool,
    /// When it left the screen; None while on it, or once asleep.
    hidden_since: Option<std::time::Instant>,
    /// The host of the page on screen, which decides what Shield blocks.
    page_host: String,
    /// The Shield script registered with this page, and its id.
    shield_script: String,
    shield_id: String,
}

thread_local! {
    static TABS: RefCell<HashMap<TabId, Rc<RefCell<TabState>>>> = RefCell::new(HashMap::new());
    static ENV: RefCell<Option<ICoreWebView2Environment>> = const { RefCell::new(None) };
    static POPUPS: RefCell<HashMap<u64, (TabId, String)>> = RefCell::new(HashMap::new());
    static FAILED: Cell<bool> = const { Cell::new(false) };
    static SHUTTING_DOWN: Cell<bool> = const { Cell::new(false) };
}

fn state(tab: TabId) -> Option<Rc<RefCell<TabState>>> {
    TABS.with(|t| t.borrow().get(&tab).cloned())
}

fn webview_of(tab: TabId) -> Option<ICoreWebView2> {
    state(tab).and_then(|s| s.borrow().webview.clone())
}

fn environment() -> Option<ICoreWebView2Environment> {
    ENV.with(|e| e.borrow().clone())
}

fn rect_eq(a: &RECT, b: &RECT) -> bool {
    a.left == b.left && a.top == b.top && a.right == b.right && a.bottom == b.bottom
}

fn take(p: PWSTR) -> String {
    take_pwstr(p)
}

pub fn take_popup(id: u64) -> Option<(TabId, String)> {
    POPUPS.with(|p| p.borrow_mut().remove(&id))
}

/// A link that wants a window of its own gets a tab, made by the window once
/// this event has returned.
fn post_popup(tab: TabId, url: String) {
    thread_local!(static NEXT: Cell<u64> = const { Cell::new(1) });
    let Some(hwnd) = window::hwnd_for_tab(tab) else { return };
    let id = NEXT.with(|n| n.replace(n.get() + 1));
    POPUPS.with(|p| p.borrow_mut().insert(id, (tab, url)));
    unsafe { PostMessageW(hwnd, POPUP_MESSAGE, id as WPARAM, 0) };
}

// ---- the host window ----

unsafe extern "system" fn host_proc(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> isize {
    match message {
        // The page covers it; the card behind is the parent's painting.
        WM_ERASEBKGND => 1,
        _ => DefWindowProcW(hwnd, message, w, l),
    }
}

fn make_host(parent: HWND) -> HWND {
    thread_local!(static REGISTERED: Cell<bool> = const { Cell::new(false) });
    let class = wide("SearchPageHost");
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        if !REGISTERED.with(|r| r.replace(true)) {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(host_proc),
                hInstance: instance,
                lpszClassName: class.as_ptr(),
                ..std::mem::zeroed()
            };
            RegisterClassExW(&wc);
        }
        CreateWindowExW(0, class.as_ptr(), std::ptr::null(), WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS, 0, 0, 1, 1, parent, std::ptr::null_mut(), instance, std::ptr::null())
    }
}

/// The card's shape, as a region the size of the page: round corners, and
/// the caption buttons that sit over its top right taken out.
fn card_region(s: &TabState, width: i32, height: i32) -> HRGN {
    unsafe {
        let region = if s.radius > 0 {
            CreateRoundRectRgn(0, 0, width + 1, height + 1, s.radius * 2, s.radius * 2)
        } else {
            CreateRectRgn(0, 0, width, height)
        };
        if region.is_null() {
            return region;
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
        region
    }
}

unsafe extern "system" fn shape_child(child: HWND, l: LPARAM) -> i32 {
    // WebView2's own windows inside the host, each cut to the card too: the
    // page is drawn in them, not in the host.
    let s = &*(l as *const TabState);
    let width = s.page.right - s.page.left;
    let height = s.page.bottom - s.page.top;
    let region = card_region(s, width, height);
    if !region.is_null() {
        SetWindowRgn(child, region, 1);
    }
    1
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
        let region = card_region(s, width, height);
        if !region.is_null() {
            // The window owns the region from here.
            SetWindowRgn(s.host, region, 1);
        }
    }
    if let Some(c) = &s.controller {
        let bounds = windows::Win32::Foundation::RECT { left: 0, top: 0, right: width, bottom: height };
        unsafe {
            let _ = c.SetBounds(bounds);
            EnumChildWindows(s.host, Some(shape_child), s as *const TabState as LPARAM);
        }
    }
}

/// How long a tab is off screen before it is put to sleep. At once would make
/// going back to the tab you just left wait for it to wake.
const SLEEP_AFTER: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// On screen, or out of the way. A page that is not on screen is hidden, and
/// `sleep_idle` suspends it if it stays that way.
fn apply_visibility(s: &mut TabState) {
    if s.host.is_null() {
        return;
    }
    unsafe { ShowWindow(s.host, if s.visible { SW_SHOWNA } else { SW_HIDE }) };
    let (Some(c), Some(web)) = (&s.controller, &s.webview) else { return };
    unsafe {
        if s.visible {
            s.hidden_since = None;
            if let Ok(w3) = web.cast::<ICoreWebView2_3>() {
                let _ = w3.Resume();
            }
            let _ = c.SetIsVisible(true);
            if s.focused {
                let _ = c.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
            }
        } else {
            s.hidden_since.get_or_insert_with(std::time::Instant::now);
            let _ = c.SetIsVisible(false);
        }
    }
}

/// Suspends the tabs that have been off screen for a while: their timers stop
/// and Windows can take their memory back. A page playing sound turns this
/// down and plays on.
pub fn sleep_idle() {
    let tabs: Vec<Rc<RefCell<TabState>>> = TABS.with(|t| t.borrow().values().cloned().collect());
    for s in tabs {
        let web = {
            let mut st = s.borrow_mut();
            if !st.hidden_since.is_some_and(|at| at.elapsed() >= SLEEP_AFTER) {
                continue;
            }
            st.hidden_since = None;
            st.webview.clone()
        };
        if let Some(w3) = web.and_then(|w| w.cast::<ICoreWebView2_3>().ok()) {
            let done = TrySuspendCompletedHandler::create(Box::new(|_, _| Ok(())));
            unsafe {
                let _ = w3.TrySuspend(&done);
            }
        }
    }
}

// ---- what a page says ----

/// The page's address, for its tab: one of the app's own pages keeps its
/// name, not an address, so nothing is written to the session or History.
fn report_url(tab: TabId, url: &str) {
    if url.is_empty() {
        return;
    }
    let host = if internal::is_internal(url) { String::new() } else { address::host(url) };
    if let Some(s) = state(tab) {
        s.borrow_mut().page_host = host;
    }
    if !internal::is_internal(url) {
        window::with_tab(tab, |w| w.page_url_changed(tab, url));
    }
}

fn report_state(tab: TabId, web: &ICoreWebView2) {
    let (mut back, mut forward) = (windows::core::BOOL::default(), windows::core::BOOL::default());
    unsafe {
        let _ = web.CanGoBack(&mut back);
        let _ = web.CanGoForward(&mut forward);
    }
    let loading = state(tab).map(|s| s.borrow().loading).unwrap_or(false);
    window::with_tab(tab, |w| w.page_state(tab, loading, back.as_bool(), forward.as_bool()));
}

fn set_loading(tab: TabId, loading: bool) {
    if let Some(s) = state(tab) {
        s.borrow_mut().loading = loading;
    }
}

/// The page keeps Tab, Escape, the arrows and everything else; only the
/// window's own shortcuts are taken, and only with Ctrl.
fn accelerator(vk: u32) -> bool {
    (vk < 0x80 && matches!(vk as u8 as char, 'L' | 'T' | 'W' | 'R' | 'D' | 'H' | 'J' | 'N' | 'Q' | 'E'))
        || matches!(vk, 0xBC /* VK_OEM_COMMA */ | 0x09 /* VK_TAB */ | 0x21 /* VK_PRIOR */ | 0x22 /* VK_NEXT */)
        || (0x31..=0x39).contains(&vk)
}

const MISSING_PAGE: &str = "<!doctype html><html><head><meta charset=\"utf-8\"><title>Not found</title></head>\
<body style=\"font:13.5px 'Segoe UI',system-ui,sans-serif;padding:40px 48px;margin:0\">\
<h1 style=\"font-size:22px;font-weight:600;margin:0 0 4px\">Not found</h1>\
<p style=\"color:#888\">This page is not one of Search's own.</p></body></html>";

fn response(env: &ICoreWebView2Environment, status: i32, reason: &str, body: Option<&[u8]>, headers: &str) -> Option<ICoreWebView2WebResourceResponse> {
    unsafe {
        let stream = body.and_then(|b| SHCreateMemStream(Some(b)));
        env.CreateWebResourceResponse(stream.as_ref(), status, &HSTRING::from(reason), &HSTRING::from(headers)).ok()
    }
}

/// A request WebView2 handed over: one of the app's own pages, or one of
/// Shield's hosts.
fn on_request(tab: TabId, args: &ICoreWebView2WebResourceRequestedEventArgs) -> windows::core::Result<()> {
    let Some(env) = environment() else { return Ok(()) };
    let uri = unsafe {
        let request = args.Request()?;
        let mut p = PWSTR::null();
        request.Uri(&mut p)?;
        take(p)
    };
    if internal::is_internal(&uri) {
        // Made now, on the UI thread, so it shows the settings as they are.
        let page = internal::path(&uri);
        let known = ["newtab", "settings", "history", "bookmarks", "downloads", "welcome"].contains(&page.as_str());
        let html = if known { internal::html(&page) } else { MISSING_PAGE.to_string() };
        let headers = "Content-Type: text/html; charset=utf-8\r\nCache-Control: no-store";
        if let Some(r) = response(&env, 200, "OK", Some(html.as_bytes()), headers) {
            unsafe { args.SetResponse(&r)? };
        }
        return Ok(());
    }
    let page_host = state(tab).map(|s| s.borrow().page_host.clone()).unwrap_or_default();
    if shield::should_block(&uri, &page_host) {
        if let Some(r) = response(&env, 403, "Blocked", None, "") {
            unsafe { args.SetResponse(&r)? };
        }
    }
    Ok(())
}

/// Shield's script, registered with a page or brought up to date when Shield
/// has changed: on, off, or paused for a site.
fn register_shield(tab: TabId) {
    let Some(s) = state(tab) else { return };
    let script = shield::document_script();
    let (web, old) = {
        let st = s.borrow();
        if st.shield_script == script && (!st.shield_id.is_empty() || script.is_empty()) {
            return;
        }
        let Some(web) = st.webview.clone() else { return };
        (web, st.shield_id.clone())
    };
    unsafe {
        if !old.is_empty() {
            let _ = web.RemoveScriptToExecuteOnDocumentCreated(&HSTRING::from(old.as_str()));
        }
    }
    {
        let mut st = s.borrow_mut();
        st.shield_script = script.clone();
        st.shield_id.clear();
    }
    if script.is_empty() {
        return;
    }
    let done = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(move |result, id| {
        if result.is_ok() {
            if let Some(s) = state(tab) {
                s.borrow_mut().shield_id = id;
            }
        }
        Ok(())
    }));
    unsafe {
        let _ = web.AddScriptToExecuteOnDocumentCreated(&HSTRING::from(script.as_str()), &done);
    }
}

/// Shield changed: every page gets the script as it now is. The callers
/// reload the pages it applies to.
pub fn shield_changed() {
    let tabs: Vec<TabId> = TABS.with(|t| t.borrow().keys().copied().collect());
    for tab in tabs {
        register_shield(tab);
    }
}

fn wire(tab: TabId, controller: &ICoreWebView2Controller, web: &ICoreWebView2) -> windows::core::Result<()> {
    let mut token = Default::default();
    unsafe {
        let settings = web.Settings()?;
        // Nothing of the browser's own furniture: pages look like pages.
        let _ = settings.SetIsStatusBarEnabled(false);
        if let Ok(s4) = settings.cast::<ICoreWebView2Settings4>() {
            let _ = s4.SetIsPasswordAutosaveEnabled(false);
            let _ = s4.SetIsGeneralAutofillEnabled(false);
        }

        controller.add_AcceleratorKeyPressed(
            &AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
                args.KeyEventKind(&mut kind)?;
                if kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN && kind != COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN {
                    return Ok(());
                }
                let mut vk = 0u32;
                args.VirtualKey(&mut vk)?;
                let down = |k: u16| GetKeyState(k as i32) < 0;
                let (control, shift, alt) = (down(VK_CONTROL), down(VK_SHIFT), down(VK_MENU));
                let f5 = vk == 0x74;
                let f6 = vk == 0x75;
                let alt_arrow = alt && (vk == 0x25 || vk == 0x27);
                if !(f5 || f6 || alt_arrow || (control && accelerator(vk))) {
                    return Ok(());
                }
                let Some(hwnd) = window::hwnd_for_tab(tab) else { return Ok(()) };
                // Out of the page's event: changing the tab in here would
                // close the page that is calling.
                let flags = shift as isize | ((alt as isize) << 1) | ((control as isize) << 2);
                PostMessageW(hwnd, SHORTCUT_MESSAGE, vk as WPARAM, flags);
                args.SetHandled(true)?;
                Ok(())
            })),
            &mut token,
        )?;

        web.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |sender, _| {
                set_loading(tab, true);
                if let Some(web) = sender {
                    report_state(tab, &web);
                }
                Ok(())
            })),
            &mut token,
        )?;

        web.add_SourceChanged(
            &SourceChangedEventHandler::create(Box::new(move |sender, _| {
                let Some(web) = sender else { return Ok(()) };
                let mut p = PWSTR::null();
                web.Source(&mut p)?;
                report_url(tab, &take(p));
                Ok(())
            })),
            &mut token,
        )?;

        web.add_HistoryChanged(
            &HistoryChangedEventHandler::create(Box::new(move |sender, _| {
                if let Some(web) = sender {
                    report_state(tab, &web);
                }
                Ok(())
            })),
            &mut token,
        )?;

        web.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
                set_loading(tab, false);
                let Some(web) = sender else { return Ok(()) };
                report_state(tab, &web);
                let mut ok = windows::core::BOOL::default();
                if let Some(args) = args {
                    let _ = args.IsSuccess(&mut ok);
                }
                let mut p = PWSTR::null();
                web.Source(&mut p)?;
                let url = take(p);
                if ok.as_bool() && !url.is_empty() && !internal::is_internal(&url) {
                    let title = window::with_tab(tab, |w| w.tab_title(tab)).flatten().unwrap_or_default();
                    history::note(&url, &title);
                }
                Ok(())
            })),
            &mut token,
        )?;

        web.add_DocumentTitleChanged(
            &DocumentTitleChangedEventHandler::create(Box::new(move |sender, _| {
                let Some(web) = sender else { return Ok(()) };
                let mut p = PWSTR::null();
                web.DocumentTitle(&mut p)?;
                let title = take(p);
                window::with_tab(tab, |w| w.page_title_changed(tab, &title));
                Ok(())
            })),
            &mut token,
        )?;

        web.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut p = PWSTR::null();
                args.Uri(&mut p)?;
                let url = take(p);
                args.SetHandled(true)?;
                if !url.is_empty() {
                    post_popup(tab, url);
                }
                Ok(())
            })),
            &mut token,
        )?;

        web.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                // Only the app's own pages may ask the app to do anything.
                let mut p = PWSTR::null();
                args.Source(&mut p)?;
                if !take(p).starts_with(internal::SCHEME) {
                    return Ok(());
                }
                let mut p = PWSTR::null();
                if args.TryGetWebMessageAsString(&mut p).is_err() {
                    return Ok(());
                }
                let action = take(p);
                if !action.is_empty() {
                    window::with_tab(tab, |w| w.run_internal_action(tab, &action));
                }
                Ok(())
            })),
            &mut token,
        )?;

        web.add_ProcessFailed(
            &ProcessFailedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                args.ProcessFailedKind(&mut kind)?;
                if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
                    || kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE
                    || kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
                {
                    set_loading(tab, false);
                    window::with_tab(tab, |w| w.page_crashed(tab));
                }
                Ok(())
            })),
            &mut token,
        )?;

        // The site's icon, for the tab's row. Older runtimes have no icons.
        if let Ok(web15) = web.cast::<ICoreWebView2_15>() {
            web15.add_FaviconChanged(
                &FaviconChangedEventHandler::create(Box::new(move |sender, _| {
                    let Some(web15) = sender.and_then(|w| w.cast::<ICoreWebView2_15>().ok()) else { return Ok(()) };
                    let done = GetFaviconCompletedHandler::create(Box::new(move |result, stream| {
                        let icon = if result.is_ok() { stream.and_then(crate::theme::Icon::from_stream) } else { None };
                        window::with_tab(tab, |w| w.page_icon_changed(tab, icon));
                        Ok(())
                    }));
                    web15.GetFavicon(COREWEBVIEW2_FAVICON_IMAGE_FORMAT_PNG, &done)
                })),
                &mut token,
            )?;
        }

        // The app's own pages, and Shield's hosts: nothing else is handed over.
        web.AddWebResourceRequestedFilter(&HSTRING::from("search://*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)?;
        for filter in shield::request_filters() {
            web.AddWebResourceRequestedFilter(&HSTRING::from(filter.as_str()), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)?;
        }
        web.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_, args| match args {
                Some(args) => on_request(tab, &args),
                None => Ok(()),
            })),
            &mut token,
        )?;
    }
    Ok(())
}

/// A tab's controller has been made: wired, shaped, and sent where it was
/// going.
fn attach(tab: TabId, controller: ICoreWebView2Controller) {
    let Some(s) = state(tab) else {
        // The tab went while its page was being made.
        unsafe {
            let _ = controller.Close();
        }
        return;
    };
    let Ok(web) = (unsafe { controller.CoreWebView2() }) else {
        unsafe {
            let _ = controller.Close();
        }
        window::with_tab(tab, |w| w.page_crashed(tab));
        return;
    };
    if let Err(e) = wire(tab, &controller, &web) {
        store::log(&format!("WebView2: a page could not be wired: {e}"));
    }
    let pending = {
        let mut st = s.borrow_mut();
        st.controller = Some(controller);
        st.webview = Some(web.clone());
        if st.muted {
            if let Ok(w8) = web.cast::<ICoreWebView2_8>() {
                let _ = unsafe { w8.SetIsMuted(true) };
            }
        }
        st.pending.take()
    };
    register_shield(tab);
    {
        let mut st = s.borrow_mut();
        apply_bounds(&st);
        apply_visibility(&mut st);
    }
    if let Some(url) = pending {
        unsafe {
            let _ = web.Navigate(&HSTRING::from(url.as_str()));
        }
    }
    window::with_tab(tab, |w| w.attach(tab));
}

fn start_controller(tab: TabId) {
    let (Some(env), Some(s)) = (environment(), state(tab)) else { return };
    let host = s.borrow().host;
    let done = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |result, controller| {
        match (result, controller) {
            (Ok(()), Some(controller)) => attach(tab, controller),
            (result, _) => {
                store::log(&format!("WebView2: a page could not be made: {result:?}"));
                window::with_tab(tab, |w| w.page_crashed(tab));
            }
        }
        Ok(())
    }));
    unsafe {
        if let Err(e) = env.CreateCoreWebView2Controller(windows::Win32::Foundation::HWND(host), &done) {
            store::log(&format!("WebView2: CreateCoreWebView2Controller failed: {e}"));
        }
    }
}

// ---- the interface ----

/// The profile WebView2 keeps beside the app's other files.
pub fn user_data_folder() -> std::path::PathBuf {
    let folder = store::folder().join("WebView2");
    let _ = std::fs::create_dir_all(&folder);
    folder
}

/// The environment every tab shares, asked for now and ready a moment later.
/// False when WebView2 cannot start at all: no runtime on this PC.
pub fn initialize() -> bool {
    if environment().is_some() {
        return true;
    }
    let options = CoreWebView2EnvironmentOptions::default();
    let scheme = CoreWebView2CustomSchemeRegistration::new("search".to_string());
    unsafe {
        options.set_additional_browser_arguments(BROWSER_ARGUMENTS.to_string());
        // The app's own pages are a secure scheme with a name after `//`.
        scheme.set_treat_as_secure(true);
        scheme.set_has_authority_component(true);
        options.set_scheme_registrations(vec![Some(scheme.into())]);
    }
    let options: ICoreWebView2EnvironmentOptions = options.into();
    let done = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(|result, env| {
        match (result, env) {
            (Ok(()), Some(env)) => {
                ENV.with(|e| *e.borrow_mut() = Some(env));
                // Tabs asked for before it was ready.
                let waiting: Vec<TabId> = TABS.with(|t| t.borrow().keys().copied().collect());
                for tab in waiting {
                    start_controller(tab);
                }
            }
            (result, _) => {
                FAILED.with(|f| f.set(true));
                store::log(&format!("WebView2: the environment could not be made: {result:?}"));
                let tabs: Vec<TabId> = TABS.with(|t| t.borrow().keys().copied().collect());
                for tab in tabs {
                    window::with_tab(tab, |w| w.page_crashed(tab));
                }
            }
        }
        Ok(())
    }));
    let folder = HSTRING::from(user_data_folder().to_string_lossy().as_ref());
    let hr = unsafe { create_environment(PCWSTR::null(), PCWSTR(folder.as_ptr()), options.as_raw(), done.as_raw()) };
    if hr.is_err() {
        store::log(&format!("WebView2: no runtime ({hr:?})"));
        FAILED.with(|f| f.set(true));
        return false;
    }
    true
}

/// Every page closed and the app's loop told to end. WebView2's own
/// processes leave with the app.
pub fn shutdown() {
    if SHUTTING_DOWN.with(|s| s.replace(true)) {
        return;
    }
    let tabs: Vec<TabId> = TABS.with(|t| t.borrow().keys().copied().collect());
    for tab in tabs {
        destroy(tab);
    }
    ENV.with(|e| e.borrow_mut().take());
    unsafe { PostQuitMessage(0) };
}

pub fn ready() -> bool {
    !FAILED.with(|f| f.get()) && !SHUTTING_DOWN.with(|s| s.get())
}

/// Where a tab goes: one of the app's own pages under its one name, or the
/// address as it is.
fn target_for(url: &str) -> String {
    if url.is_empty() {
        return internal::url("newtab");
    }
    if internal::is_internal(url) {
        return internal::url(&internal::path(url));
    }
    url.to_string()
}

/// A tab's page, made the first time the tab is shown.
pub fn create(tab: TabId, parent: HWND, url: &str, page_host_now: &str, muted: bool) -> bool {
    if parent.is_null() || !ready() {
        return false;
    }
    if state(tab).is_some() {
        return true;
    }
    let host = make_host(parent);
    if host.is_null() {
        return false;
    }
    let s = Rc::new(RefCell::new(TabState {
        host,
        controller: None,
        webview: None,
        pending: Some(target_for(url)),
        page: RECT { left: 0, top: 0, right: 0, bottom: 0 },
        caption: Vec::new(),
        radius: 0,
        visible: true,
        focused: false,
        muted,
        loading: true,
        hidden_since: None,
        page_host: page_host_now.to_string(),
        shield_script: String::new(),
        shield_id: String::new(),
    }));
    TABS.with(|t| t.borrow_mut().insert(tab, s));
    // Before the environment is ready the tab waits; it is made with the rest.
    if environment().is_some() {
        start_controller(tab);
    }
    true
}

pub fn has(tab: TabId) -> bool {
    state(tab).is_some()
}

/// The tab's page closed. From here no event reaches the tab.
pub fn destroy(tab: TabId) {
    let Some(s) = TABS.with(|t| t.borrow_mut().remove(&tab)) else { return };
    let (controller, host) = {
        let mut st = s.borrow_mut();
        st.webview = None;
        (st.controller.take(), st.host)
    };
    unsafe {
        if !host.is_null() {
            ShowWindow(host, SW_HIDE);
        }
        if let Some(c) = controller {
            let _ = c.Close();
        }
        if !host.is_null() {
            DestroyWindow(host);
        }
    }
}

pub fn set_visible(tab: TabId, visible: bool) {
    let Some(s) = state(tab) else { return };
    let changed = {
        let mut st = s.borrow_mut();
        let changed = st.visible != visible;
        st.visible = visible;
        changed
    };
    if changed || visible {
        apply_visibility(&mut s.borrow_mut());
    }
}

pub fn set_bounds(tab: TabId, page: RECT, caption: Vec<RECT>, radius: i32) {
    let Some(s) = state(tab) else { return };
    {
        let mut st = s.borrow_mut();
        let same = rect_eq(&st.page, &page)
            && st.radius == radius
            && st.caption.len() == caption.len()
            && st.caption.iter().zip(&caption).all(|(a, b)| rect_eq(a, b));
        if same {
            return;
        }
        st.page = page;
        st.caption = caption;
        st.radius = radius;
    }
    apply_bounds(&s.borrow());
}

/// The window moved: WebView2 places a page's own popups (a select's list,
/// a date picker) from where it last heard the window was.
pub fn parent_moved(tab: TabId) {
    if let Some(c) = state(tab).and_then(|s| s.borrow().controller.clone()) {
        unsafe {
            let _ = c.NotifyParentWindowPositionChanged();
        }
    }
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
    let controller = {
        let mut st = s.borrow_mut();
        st.focused = true;
        st.controller.clone()
    };
    if let Some(c) = controller {
        unsafe {
            let _ = c.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
        }
    }
}

pub fn navigate(tab: TabId, url: &str) {
    if url.is_empty() {
        return;
    }
    let target = target_for(url);
    let Some(s) = state(tab) else { return };
    let web = s.borrow().webview.clone();
    match web {
        Some(web) => unsafe {
            let _ = web.Navigate(&HSTRING::from(target.as_str()));
        },
        None => s.borrow_mut().pending = Some(target),
    }
}

/// One of the app's own pages, made again: a switch flipped on the Settings
/// page. Pages are made as they are asked for, and never cached.
pub fn load_internal(tab: TabId, page: &str) {
    navigate(tab, &internal::url(page));
}

pub fn go_back(tab: TabId) {
    if let Some(w) = webview_of(tab) {
        unsafe {
            let _ = w.GoBack();
        }
    }
}

pub fn go_forward(tab: TabId) {
    if let Some(w) = webview_of(tab) {
        unsafe {
            let _ = w.GoForward();
        }
    }
}

pub fn reload(tab: TabId) {
    if let Some(w) = webview_of(tab) {
        unsafe {
            let _ = w.Reload();
        }
    }
}

pub fn stop(tab: TabId) {
    if let Some(w) = webview_of(tab) {
        unsafe {
            let _ = w.Stop();
        }
    }
}

pub fn set_muted(tab: TabId, muted: bool) {
    let Some(s) = state(tab) else { return };
    let web = {
        let mut st = s.borrow_mut();
        st.muted = muted;
        st.webview.clone()
    };
    if let Some(w8) = web.and_then(|w| w.cast::<ICoreWebView2_8>().ok()) {
        unsafe {
            let _ = w8.SetIsMuted(muted);
        }
    }
}
