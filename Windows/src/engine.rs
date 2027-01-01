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
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, GetKeyState, VK_CONTROL, VK_MBUTTON, VK_MENU, VK_SHIFT};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::wide::wide;
use crate::window::{self, TabId};
use crate::{address, data::{downloads, history, Progress}, extensions, internal, shield, store};

/// A message the page's key handler posts to its window: a shortcut the
/// window owns. wParam is the key, lParam bit 0 Shift, bit 1 Alt, bit 2 Ctrl.
pub const SHORTCUT_MESSAGE: u32 = WM_APP + 2;
/// A message a page's handler posts when it wants a tab of its own: the URL
/// waits in `POPUPS` under the id in wParam. With 1 in lParam, the page in the
/// tab wParam names has closed itself.
pub const POPUP_MESSAGE: u32 = WM_APP + 3;

/// Edge's furniture a browser of this kind does not use, and SmartScreen,
/// which would send every address to Microsoft. Each is a documented WebView2
/// switch. A page that failed is not tried again behind Search's back: its own
/// page says what happened, and has the button.
const BROWSER_ARGUMENTS: &str = "--disable-features=msSmartScreenProtection,msWebOOUI,msPdfOOUI,msEdgeSplashScreen,msHubApps \
--no-first-run --disable-domain-reliability --disable-auto-reload";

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
    /// In a private window: nothing of it is kept.
    private: bool,
    /// The app's own child window the page sits in: the card's place, with
    /// its round corners and the field, while it is up, cut out of it.
    host: HWND,
    controller: Option<ICoreWebView2Controller>,
    webview: Option<ICoreWebView2>,
    /// Where to go once the controller exists.
    pending: Option<String>,
    /// What to answer with this page, when it was opened by another.
    popup: Option<Popup>,
    page: RECT,
    /// Where the window's own field shows through the page, each with the
    /// radius of its corners.
    holes: Vec<(RECT, i32)>,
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
    static POPUPS: RefCell<HashMap<u64, (TabId, String, Option<Popup>)>> = RefCell::new(HashMap::new());
    static FAILED: Cell<bool> = const { Cell::new(false) };
    static SHUTTING_DOWN: Cell<bool> = const { Cell::new(false) };
    /// The extensions added, as (id, name, on); None until first read.
    static EXTENSIONS: RefCell<Option<Vec<(String, String, bool)>>> = const { RefCell::new(None) };
}

fn state(tab: TabId) -> Option<Rc<RefCell<TabState>>> {
    TABS.with(|t| t.borrow().get(&tab).cloned())
}

fn private(tab: TabId) -> bool {
    state(tab).is_some_and(|s| s.borrow().private)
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

/// A page's wish for a window of its own, unanswered until the new tab's page
/// exists: the two then know each other, as a sign-in window needs. Dropped,
/// it is answered with whatever it was given, so no page waits for ever.
pub struct Popup {
    args: ICoreWebView2NewWindowRequestedEventArgs,
    deferral: ICoreWebView2Deferral,
}

impl Drop for Popup {
    fn drop(&mut self) {
        unsafe {
            let _ = self.args.SetHandled(true);
            let _ = self.deferral.Complete();
        }
    }
}

/// The tab that asked, the address, and the wish itself for a tab to show at
/// once; without it the tab waits in the background.
pub fn take_popup(id: u64) -> Option<(TabId, String, Option<Popup>)> {
    POPUPS.with(|p| p.borrow_mut().remove(&id))
}

/// `tab`'s page, still being made, will answer `popup`.
pub fn adopt(tab: TabId, popup: Popup) {
    if let Some(s) = state(tab) {
        s.borrow_mut().popup = Some(popup);
    }
}

/// Whether the middle button was pressed since this was last asked.
/// shortcut: Windows shares this mark between apps, so another that reads it
/// first makes a middle click open in front; WebView2 has no better answer yet.
pub fn middle_clicked() -> bool {
    unsafe { GetAsyncKeyState(VK_MBUTTON as i32) != 0 }
}

/// A link that wants a window of its own gets a tab, made by the window once
/// this event has returned.
fn post_popup(tab: TabId, url: String, popup: Option<Popup>) {
    thread_local!(static NEXT: Cell<u64> = const { Cell::new(1) });
    let Some(hwnd) = window::hwnd_for_tab(tab) else { return };
    let id = NEXT.with(|n| n.replace(n.get() + 1));
    POPUPS.with(|p| p.borrow_mut().insert(id, (tab, url, popup)));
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
/// the field and its suggestions, which the window paints, taken out.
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
        for (cut, radius) in &s.holes {
            let (l, t, r, b) = (cut.left - s.page.left, cut.top - s.page.top, cut.right - s.page.left, cut.bottom - s.page.top);
            if r <= 0 || b <= 0 || l >= width || t >= height {
                continue;
            }
            let hole = CreateRoundRectRgn(l, t, r + 1, b + 1, radius * 2, radius * 2);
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
    window::with_tab(tab, |w| w.page_url_changed(tab, url));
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
fn accelerator(vk: u32, shift: bool) -> bool {
    (vk < 0x80 && matches!(vk as u8 as char, 'L' | 'T' | 'W' | 'R' | 'D' | 'H' | 'J' | 'N' | 'Q' | 'E'))
        // Without Shift it is the page's: bold.
        || (vk == 'B' as u32 && shift)
        || (vk == 'K' as u32 && shift)
        || matches!(vk, 0xBC /* VK_OEM_COMMA */ | 0x09 /* VK_TAB */ | 0x21 /* VK_PRIOR */ | 0x22 /* VK_NEXT */)
        || (0x31..=0x39).contains(&vk)
}

const MISSING_PAGE: &str = "<!doctype html><html><head><meta charset=\"utf-8\"><title>Not found</title></head>\
<body style=\"font:13.5px Arial,sans-serif;padding:40px 48px;margin:0\">\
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
        let known = ["newtab", "settings", "history", "bookmarks", "downloads", "setup"].contains(&page.as_str());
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

/// Saving passwords was turned on or off: every page hears of it.
pub fn passwords_changed() {
    let tabs: Vec<TabId> = TABS.with(|t| t.borrow().keys().copied().collect());
    for tab in tabs {
        let Some(s4) = webview_of(tab).and_then(|w| unsafe { w.Settings() }.ok()).and_then(|s| s.cast::<ICoreWebView2Settings4>().ok()) else { continue };
        unsafe {
            let _ = s4.SetIsPasswordAutosaveEnabled(crate::app::save_passwords() && !private(tab));
        }
    }
}

/// Every saved password forgotten, through any open page's profile.
pub fn forget_passwords(tab: TabId) -> bool {
    let done = ClearBrowsingDataCompletedHandler::create(Box::new(|_| Ok(())));
    webview_of(tab)
        .and_then(|w| w.cast::<ICoreWebView2_13>().ok())
        .and_then(|w| unsafe { w.Profile() }.ok())
        .and_then(|p| p.cast::<ICoreWebView2Profile2>().ok())
        .is_some_and(|p| unsafe { p.ClearBrowsingData(COREWEBVIEW2_BROWSING_DATA_KINDS_PASSWORD_AUTOSAVE, &done) }.is_ok())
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
        // Search says what went wrong in its own words: see `explain`.
        let _ = settings.SetIsBuiltInErrorPageEnabled(false);
        if let Ok(s4) = settings.cast::<ICoreWebView2Settings4>() {
            let _ = s4.SetIsPasswordAutosaveEnabled(crate::app::save_passwords() && !private(tab));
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
                // Ctrl+Alt is AltGr, which types letters: it stays the page's.
                if !(f5 || f6 || vk == 0x78 /* F9 */ || alt_arrow || (control && !alt && accelerator(vk, shift))) {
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
                let mut p = PWSTR::null();
                web.Source(&mut p)?;
                let url = take(p);
                if let Some(args) = args {
                    let _ = args.IsSuccess(&mut ok);
                    if !ok.as_bool() && !internal::is_internal(&url) {
                        explain(&web, &args, &url);
                    }
                }
                if ok.as_bool() && !url.is_empty() && !internal::is_internal(&url) && !private(tab) {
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
                let mut asked = windows::core::BOOL::default();
                args.IsUserInitiated(&mut asked)?;
                // A plain click is followed; Ctrl, the middle button, or no
                // click at all leaves you where you are.
                let aside = middle_clicked() | (GetAsyncKeyState(VK_CONTROL as i32) < 0);
                if asked.as_bool() && !aside {
                    let deferral = args.GetDeferral()?;
                    post_popup(tab, url, Some(Popup { args, deferral }));
                    return Ok(());
                }
                args.SetHandled(true)?;
                if !url.is_empty() {
                    post_popup(tab, url, None);
                }
                Ok(())
            })),
            &mut token,
        )?;

        // A sign-in window closes itself when it is done.
        web.add_WindowCloseRequested(
            &WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
                if let Some(hwnd) = window::hwnd_for_tab(tab) {
                    PostMessageW(hwnd, POPUP_MESSAGE, tab as WPARAM, 1);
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
                let source = take(p);
                let mut p = PWSTR::null();
                if args.TryGetWebMessageAsString(&mut p).is_err() {
                    return Ok(());
                }
                let action = take(p);
                // The Chrome Web Store may ask for one thing: to add an
                // extension, which Search then asks the person about.
                if source.starts_with("https://chromewebstore.google.com/") {
                    let mut parts = action.splitn(3, ':');
                    if let (Some("add-extension"), Some(id), name) = (parts.next(), parts.next(), parts.next()) {
                        if let (true, Some(hwnd)) = (extensions::is_id(id), window::hwnd_for_tab(tab)) {
                            let name: String = name.unwrap_or("").chars().take(80).collect();
                            extensions::ask(hwnd, id.to_string(), name);
                        }
                    }
                    return Ok(());
                }
                if !source.starts_with(internal::SCHEME) {
                    return Ok(());
                }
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
                // A page that only stopped answering may yet come back.
                if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
                    || kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
                {
                    set_loading(tab, false);
                    window::with_tab(tab, |w| w.page_crashed(tab));
                }
                Ok(())
            })),
            &mut token,
        )?;

        // The engine saves the file and shows its own progress; the Downloads
        // page keeps the list.
        if let Ok(web4) = web.cast::<ICoreWebView2_4>() {
            web4.add_DownloadStarting(
                &DownloadStartingEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    if private(tab) {
                        return Ok(());
                    }
                    let operation = args.DownloadOperation()?;
                    let (mut path, mut url) = (PWSTR::null(), PWSTR::null());
                    args.ResultFilePath(&mut path)?;
                    operation.Uri(&mut url)?;
                    let id = downloads::start(take(path), take(url));
                    operation.add_StateChanged(
                        &StateChangedEventHandler::create(Box::new(move |operation, _| {
                            let Some(operation) = operation else { return Ok(()) };
                            let mut now = COREWEBVIEW2_DOWNLOAD_STATE::default();
                            operation.State(&mut now)?;
                            downloads::update(id, match now {
                                COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED => Progress::Done,
                                COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED => Progress::Stopped,
                                _ => Progress::Going,
                            });
                            window::each(|w| w.reload_page("downloads"));
                            Ok(())
                        })),
                        &mut Default::default(),
                    )?;
                    window::each(|w| w.reload_page("downloads"));
                    Ok(())
                })),
                &mut token,
            )?;
        }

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

        // On the Chrome Web Store, "Add to Search" asks Search.
        let none = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(|_, _| Ok(())));
        web.AddScriptToExecuteOnDocumentCreated(&HSTRING::from(extensions::STORE_SCRIPT), &none)?;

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

/// What went wrong, on the page that did not come: its cause, and what to do.
fn explain(web: &ICoreWebView2, args: &ICoreWebView2NavigationCompletedEventArgs, url: &str) {
    let mut status = COREWEBVIEW2_WEB_ERROR_STATUS::default();
    let mut code = 0;
    unsafe {
        let _ = args.WebErrorStatus(&mut status);
        if let Ok(args) = args.cast::<ICoreWebView2NavigationCompletedEventArgs2>() {
            let _ = args.HttpStatusCode(&mut code);
        }
    }
    let host = address::host(url);
    let (what, why) = match status {
        // Stopped, or turned into a download: the page before is still there.
        COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED => return,
        // The site answered, and its own words are better if it sent any.
        _ if code > 0 => ("The site sent an empty page", format!("{host} answered with error {code} and nothing else.")),
        COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED => ("You are offline", "This PC has no connection to the internet right now.".into()),
        COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED => ("Site not found", format!("Nothing answers to {host}. Check the address for a typing mistake, and that this PC is online.")),
        COREWEBVIEW2_WEB_ERROR_STATUS_TIMEOUT => ("The site took too long", format!("{host} did not answer in time. It may be busy.")),
        COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_COMMON_NAME_IS_INCORRECT
        | COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_EXPIRED
        | COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_REVOKED
        | COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_IS_INVALID => {
            ("The connection is not private", format!("{host} could not prove it is the site you asked for, so Search did not open it. Someone may be in between, or the site's certificate is out of date."))
        }
        COREWEBVIEW2_WEB_ERROR_STATUS_REDIRECT_FAILED => ("The site goes round in circles", format!("{host} kept sending Search on to another address.")),
        COREWEBVIEW2_WEB_ERROR_STATUS_CANNOT_CONNECT
        | COREWEBVIEW2_WEB_ERROR_STATUS_SERVER_UNREACHABLE
        | COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED
        | COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_RESET => ("The site is not answering", format!("{host} refused the connection or dropped it. It may be down.")),
        // A refused connection comes without a reason of its own.
        _ if !host.is_empty() => ("The site is not answering", format!("{host} refused the connection, or the address is not one Search can open.")),
        _ => ("This page did not open", "There is nothing at this address, or Search may not read it.".into()),
    };
    let html = serde_json::to_string(&internal::failure_page(url, what, &why)).unwrap_or_default();
    let script = format!("if (location.protocol === \"chrome-error:\" || !document.body || !document.body.childNodes.length) {{ document.open(); document.write({html}); document.close(); }}");
    let done = ExecuteScriptCompletedHandler::create(Box::new(|_, _| Ok(())));
    unsafe {
        let _ = web.ExecuteScript(&HSTRING::from(script), &done);
    }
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
    let (pending, popup) = {
        let mut st = s.borrow_mut();
        st.controller = Some(controller);
        st.webview = Some(web.clone());
        if st.muted {
            if let Ok(w8) = web.cast::<ICoreWebView2_8>() {
                let _ = unsafe { w8.SetIsMuted(true) };
            }
        }
        (st.pending.take(), st.popup.take())
    };
    register_shield(tab);
    {
        let mut st = s.borrow_mut();
        apply_bounds(&st);
        apply_visibility(&mut st);
    }
    // The page that asked for this one sends it on its way itself.
    let answered = popup.is_some_and(|p| unsafe { p.args.SetNewWindow(&web) }.is_ok());
    if let Some(url) = pending.filter(|_| !answered) {
        unsafe {
            let _ = web.Navigate(&HSTRING::from(url.as_str()));
        }
    }
    window::with_tab(tab, |w| w.attach(tab));
    // Once: later tabs would each ask again, and reload Settings each time.
    if EXTENSIONS.with(|x| x.replace(Some(Vec::new())).is_none()) {
        refresh_extensions();
        apply_color_scheme();
    }
}

/// Tells pages Search's light or dark, through `prefers-color-scheme`: sites
/// with a dark look of their own switch to it at once.
pub fn apply_color_scheme() {
    let scheme = match crate::app::appearance().as_str() {
        "light" => COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT,
        "dark" => COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK,
        _ => COREWEBVIEW2_PREFERRED_COLOR_SCHEME_AUTO,
    };
    if let Some(profile) = profile() {
        unsafe {
            let _ = profile.SetPreferredColorScheme(scheme);
        }
    }
}

// ---- extensions ----

/// The profile every tab shares, through any page that exists.
fn profile() -> Option<ICoreWebView2Profile7> {
    let web = TABS.with(|t| t.borrow().values().find_map(|s| s.borrow().webview.clone()))?;
    unsafe { web.cast::<ICoreWebView2_13>().ok()?.Profile().ok()?.cast::<ICoreWebView2Profile7>().ok() }
}

/// The extensions added, as last read: (id, name, on).
pub fn extensions() -> Vec<(String, String, bool)> {
    EXTENSIONS.with(|x| x.borrow().clone().unwrap_or_default())
}

/// Reads the list again; Settings shows it once it is in.
pub fn refresh_extensions() {
    with_extensions(|list| {
        let mut out = Vec::new();
        for i in 0..count(list) {
            let Ok(ext) = (unsafe { list.GetValueAtIndex(i) }) else { continue };
            let (mut id, mut name, mut on) = (PWSTR::null(), PWSTR::null(), windows::core::BOOL::default());
            unsafe {
                let _ = ext.Id(&mut id);
                let _ = ext.Name(&mut name);
                let _ = ext.IsEnabled(&mut on);
            }
            let id = take(id);
            // The engine's own parts, not yours to remove: its PDF viewer and clipboard.
            if !["mhjfbmdgcfjbbpaeojofohoefgiehjai", "dgiklkfkllikcanfonkcabmbdfmgleag"].contains(&id.as_str()) {
                out.push((id, take(name), on.as_bool()));
            }
        }
        // Only when it changed: at launch a reload would cut Setup's
        // entrance short.
        if EXTENSIONS.with(|x| x.replace(Some(out.clone())) != Some(out)) {
            window::each(|w| {
                w.reload_page("settings");
                w.reload_page("setup");
            });
        }
    });
}

fn count(list: &ICoreWebView2BrowserExtensionList) -> u32 {
    let mut n = 0;
    unsafe {
        let _ = list.Count(&mut n);
    }
    n
}

fn with_extensions(f: impl FnOnce(&ICoreWebView2BrowserExtensionList) + 'static) {
    let Some(profile) = profile() else { return };
    let mut f = Some(f);
    let done = ProfileGetBrowserExtensionsCompletedHandler::create(Box::new(move |result, list| {
        if let (Ok(()), Some(list), Some(f)) = (result, list, f.take()) {
            f(&list);
        }
        Ok(())
    }));
    unsafe {
        let _ = profile.GetBrowserExtensions(&done);
    }
}

/// Adds the unpacked extension in `folder`, then tells `hwnd` how it went.
pub fn add_extension(folder: &std::path::Path, name: String, hwnd: HWND) {
    let Some(profile) = profile() else {
        extensions::notice(hwnd, format!("\u{201c}{name}\u{201d} could not be added: open a page first."));
        return;
    };
    let hwnd = hwnd as isize;
    let path = HSTRING::from(folder.as_os_str());
    let folder = folder.to_path_buf();
    let done = ProfileAddBrowserExtensionCompletedHandler::create(Box::new(move |result, ext| {
        let text = match result {
            Ok(()) => {
                // The engine names an unpacked extension after its folder's
                // path, not the store's id: keep which folder is whose.
                if let Some(ext) = ext {
                    let mut p = PWSTR::null();
                    unsafe {
                        let _ = ext.Id(&mut p);
                    }
                    let store_id = folder.file_name().unwrap_or_default().to_string_lossy();
                    store::set_setting(&format!("extension.{}", take(p)), &store_id);
                }
                format!("\u{201c}{name}\u{201d} was added to Search.")
            }
            Err(e) => {
                let _ = std::fs::remove_dir_all(&folder);
                format!("\u{201c}{name}\u{201d} could not be added: {}", e.message())
            }
        };
        extensions::notice(hwnd as HWND, text);
        refresh_extensions();
        Ok(())
    }));
    unsafe {
        let _ = profile.AddBrowserExtension(&path, &done);
    }
}

/// Takes the extension away, and its files.
pub fn remove_extension(id: String) {
    with_extensions(move |list| {
        for i in 0..count(list) {
            let Ok(ext) = (unsafe { list.GetValueAtIndex(i) }) else { continue };
            let mut p = PWSTR::null();
            unsafe {
                let _ = ext.Id(&mut p);
            }
            if take(p) == id {
                let gone = id.clone();
                let store_id = store::setting(&format!("extension.{id}")).filter(|s| extensions::is_id(s));
                let done = BrowserExtensionRemoveCompletedHandler::create(Box::new(move |_| {
                    if let Some(store_id) = &store_id {
                        let _ = std::fs::remove_dir_all(extensions::folder(store_id));
                    }
                    store::set_setting(&format!("extension.{gone}"), "");
                    refresh_extensions();
                    Ok(())
                }));
                unsafe {
                    let _ = ext.Remove(&done);
                }
            }
        }
    });
}

fn start_controller(tab: TabId) {
    let (Some(env), Some(s)) = (environment(), state(tab)) else { return };
    let (host, private) = {
        let st = s.borrow();
        (st.host, st.private)
    };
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
        let host = windows::Win32::Foundation::HWND(host);
        let asked = if private {
            // Never a page that keeps things where a private one was asked for:
            // a runtime too old for this makes none.
            env.cast::<ICoreWebView2Environment10>().and_then(|env10| {
                let options = env10.CreateCoreWebView2ControllerOptions()?;
                options.SetIsInPrivateModeEnabled(true)?;
                env10.CreateCoreWebView2ControllerWithOptions(host, &options, &done)
            })
        } else {
            env.CreateCoreWebView2Controller(host, &done)
        };
        if let Err(e) = asked {
            store::log(&format!("WebView2: CreateCoreWebView2Controller failed: {e}"));
            window::with_tab(tab, |w| w.page_crashed(tab));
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
        // Chromium's own darkening, for pages with no dark look of their own.
        // It is set as the engine starts, so a change waits for the next start.
        let mut arguments = BROWSER_ARGUMENTS.to_string();
        // Chromium darkens whatever the page asks for, so only while Search is dark.
        let dark = match crate::app::appearance().as_str() {
            "light" => false,
            "dark" => true,
            _ => window::system_dark(),
        };
        if crate::app::darken_pages() && dark {
            arguments.push_str(" --enable-features=WebContentsForceDark");
        }
        options.set_additional_browser_arguments(arguments);
        options.set_are_browser_extensions_enabled(true);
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
pub fn create(tab: TabId, parent: HWND, url: &str, page_host_now: &str, muted: bool, private: bool) -> bool {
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
        private,
        controller: None,
        webview: None,
        pending: Some(target_for(url)),
        popup: None,
        page: RECT { left: 0, top: 0, right: 0, bottom: 0 },
        holes: Vec::new(),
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

pub fn set_bounds(tab: TabId, page: RECT, holes: Vec<(RECT, i32)>, radius: i32) {
    let Some(s) = state(tab) else { return };
    {
        let mut st = s.borrow_mut();
        let same = rect_eq(&st.page, &page)
            && st.radius == radius
            && st.holes.len() == holes.len()
            && st.holes.iter().zip(&holes).all(|(a, b)| rect_eq(&a.0, &b.0));
        if same {
            return;
        }
        st.page = page;
        st.holes = holes;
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

/// The keys are the window's now: a page that was still being made must not
/// take them when it is ready.
pub fn unfocus() {
    TABS.with(|t| {
        for s in t.borrow().values() {
            if let Ok(mut s) = s.try_borrow_mut() {
                s.focused = false;
            }
        }
    });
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

/// The page's article alone, or the page back as it was.
pub fn reader(tab: TabId) {
    if let Some(w) = webview_of(tab) {
        let done = ExecuteScriptCompletedHandler::create(Box::new(|_, _| Ok(())));
        unsafe {
            let _ = w.ExecuteScript(&HSTRING::from(include_str!("reader.js")), &done);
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
