//! The app's own pages: New Tab, Settings, History, Bookmarks, Downloads.
//!
//! They are real pages in a tab: something you can leave open, come back to
//! with Ctrl+Tab and close with Ctrl+W like any other. Written as HTML here so
//! they scroll and can be searched with Ctrl+F, in the app's own colours, and
//! served under the app's own `search://` scheme.

use crate::data::{bookmarks, downloads, history, Bookmark, Progress};
use crate::{address, app, engine, extensions, import, shield, store, theme};

pub const SCHEME: &str = "search://";

/// Whether a URL is one of the app's own pages, under any of its names.
pub fn is_internal(url: &str) -> bool {
    url.starts_with(SCHEME) || url.starts_with("search.internal/") || url.starts_with("https://search.internal/")
}

/// "settings" for "search://settings/?r=3", "newtab" for nothing.
pub fn path(url: &str) -> String {
    let mut text = url;
    for prefix in [SCHEME, "https://search.internal/", "search.internal/"] {
        if let Some(rest) = text.strip_prefix(prefix) {
            text = rest;
            break;
        }
    }
    let text = text.trim_start_matches('/');
    let text = &text[..text.find(['?', '#']).unwrap_or(text.len())];
    let text = text.trim_end_matches('/').to_lowercase();
    match text.as_str() {
        "settings" | "history" | "bookmarks" | "downloads" | "setup" => text,
        // Its first name, which a saved session may still hold.
        "welcome" => "setup".into(),
        _ => "newtab".into(),
    }
}

pub fn title(page: &str) -> &'static str {
    match page {
        "settings" => "Settings",
        "history" => "History",
        "bookmarks" => "Bookmarks",
        "downloads" => "Downloads",
        "setup" => "Setup",
        _ => "New Tab",
    }
}

pub fn url(page: &str) -> String {
    format!("{SCHEME}{page}")
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// A link to a page, only for addresses a page may open: no javascript:.
fn safe_href(url: &str) -> String {
    let low = url.trim().to_lowercase();
    if ["http://", "https://", "file:", "about:", "search://"].iter().any(|p| low.starts_with(p)) {
        escape(url)
    } else {
        "#".into()
    }
}

/// What every page shares: the app's colours and the bridge back to the app.
fn shell(title: &str, body: &str) -> String {
    let t = theme::get();
    let p = t.palette;
    let scheme = if t.dark { "dark" } else { "light" };
    format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width"><title>{title}</title><style>
:root {{ color-scheme: {scheme}; }}
* {{ box-sizing: border-box; }}
body {{
  margin: 0; padding: 40px 48px 64px; background: {card}; color: {ink};
  font: 13.5px/1.55 Arial, sans-serif;
}}
h1 {{ font-size: 22px; font-weight: 600; margin: 0 0 4px; letter-spacing: -0.01em; }}
h2 {{ font-size: 13px; font-weight: 600; margin: 34px 0 8px; color: {muted}; }}
.lede {{ margin: 0 0 28px; color: {muted}; }}
a {{ color: inherit; text-decoration: none; }}
.row {{ display: flex; align-items: center; gap: 12px; padding: 9px 12px; margin: 0 -12px;
        border-radius: 8px; cursor: default; }}
/* A row with buttons of its own. History runs to thousands: only those in
   view are laid out. */
.item {{ display: flex; align-items: center; margin: 0 -12px; padding-right: 6px; border-radius: 8px;
         content-visibility: auto; contain-intrinsic-size: auto 39px; }}
.item:hover {{ background: {wash}; }}
.item .row {{ flex: 1; min-width: 0; margin: 0; }}
.item .row:hover {{ background: none; }}
.item .row:focus-visible, .item button:focus-visible {{ outline-offset: -3px; }}
.item h2 {{ flex: 1; margin: 0; padding: 14px 12px 6px; }}
.item input {{ flex: 1; margin: 4px 12px; }}
.item time {{ width: 62px; flex: none; }}
.x {{ border: 0; background: none; color: {muted}; padding: 0; width: 28px; height: 28px; flex: none; font-size: 12px; }}
.x:hover {{ color: {ink}; background: {stroke}; }}
.bar {{ display: flex; flex-wrap: wrap; align-items: center; gap: 12px; margin-top: 14px; }}
.bar input {{ flex: 1; min-width: 160px; max-width: 320px; }}
.said {{ display: flex; align-items: center; gap: 12px; margin: 12px 0; }}
[hidden] {{ display: none !important; }}
.row .end {{ min-width: 200px; flex: none; display: flex; gap: 8px; align-items: center; justify-content: flex-end; }}
.row:hover {{ background: {wash}; }}
.row .t {{ flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }}
.row .u {{ color: {muted}; font-size: 12px; flex: 1; min-width: 0; overflow: hidden;
           text-overflow: ellipsis; white-space: nowrap; }}
.empty {{ color: {muted}; padding: 8px 0; }}
.section {{ border-top: 1px solid {hairline}; margin-top: 22px; padding-top: 4px; }}
.switch {{ display: flex; align-items: center; justify-content: space-between; gap: 16px;
           padding: 10px 12px; margin: 0 -12px; border-radius: 8px; cursor: default; }}
.switch:hover {{ background: {wash}; }}
.switch .hint {{ color: {muted}; font-size: 12px; margin-top: 1px; }}
.toggle {{ width: 34px; height: 20px; border-radius: 10px; box-shadow: inset 0 0 0 1.5px {muted};
           position: relative; transition: background .15s; flex: none; forced-color-adjust: none; }}
.toggle.on {{ background: {ink}; box-shadow: none; }}
.toggle::after {{ content: ""; position: absolute; top: 3px; left: 3px; width: 14px; height: 14px;
                  border-radius: 7px; background: {muted}; transition: transform .15s, background .15s; }}
.toggle.on::after {{ transform: translateX(14px); background: {card}; }}
h1 .ic {{ font-size: 17px; margin-right: 10px; vertical-align: -2px; }}
.ic {{ font-family: "Segoe Fluent Icons", "Segoe MDL2 Assets"; font-style: normal; }}
h2.g {{ font-size: 12px; margin: 26px 0 8px; }}
.group {{ border: 1px solid {hairline}; border-radius: 10px; background: {popup}; overflow: hidden; }}
.group .switch {{ margin: 0; border-radius: 0; padding: 10px 14px; gap: 14px; }}
.group .switch + .switch {{ border-top: 1px solid {hairline}; }}
.group .switch:hover {{ background: transparent; }}
.switch .main {{ display: flex; align-items: center; gap: 12px; flex: 1; min-width: 0; }}
.tile {{ width: 26px; height: 26px; border-radius: 6px; border: 1px solid {hairline}; flex: none;
         display: flex; align-items: center; justify-content: center; color: {muted}; font-size: 13px; }}
.seg {{ display: flex; background: {field}; border-radius: 7px; padding: 2px; flex: none; forced-color-adjust: none; }}
.seg button {{ padding: 3px 10px; border: 0; border-radius: 5px; background: none; color: {muted}; font-size: 12px; }}
.seg button:hover {{ color: {ink}; }}
.seg button[aria-pressed=true] {{ background: {ink}; color: {card}; }}
.seg button:focus-visible {{ outline-offset: 2px; }}
.wrap {{ max-width: 620px; margin: 0 auto; }}
.wrap.list {{ max-width: 760px; }}
h1 {{ text-wrap: balance; }}
h1 + .item {{ margin-top: 18px; }}
::selection {{ background: {ink}; color: {card}; }}
body.split {{ padding: 0; }}
.split nav {{ position: fixed; top: 0; bottom: 0; left: 0; width: 210px; padding: 22px 12px;
             border-right: 1px solid {hairline}; overflow: auto; }}
.split nav b {{ display: block; padding: 0 8px 12px; font-size: 13px; }}
.split nav input {{ width: 100%; margin-bottom: 14px; padding: 5px 10px; border-color: {hairline}; }}
.split nav a {{ display: flex; align-items: center; gap: 10px; padding: 5px 8px; border-radius: 7px; color: {muted}; }}
.split nav a:hover {{ background: {hover}; }}
.split nav a.on {{ background: {wash}; color: {ink}; }}
.split nav hr {{ border: 0; border-top: 1px solid {hairline}; margin: 10px 8px; }}
.split main {{ margin-left: 210px; padding: 34px 48px 64px; }}
.split main h1 {{ font-size: 17px; margin-bottom: 4px; }}
.split section {{ display: none; }}
.split section.on, .split.finding section {{ display: block; }}
.split.finding section h1 {{ display: none; }}
.split .hide {{ display: none !important; }}
#matching {{ display: none; }}
.split.finding #matching {{ display: block; }}
select, input, button {{ font: inherit; padding: 5px 10px; border-radius: 7px; border: 1px solid {stroke};
  background: {field}; color: {ink}; }}
::placeholder {{ color: {muted}; opacity: 1; }}
button {{ cursor: default; }}
button:hover {{ background: {hover}; }}
:focus-visible {{ outline: 2px solid {ink}; outline-offset: -2px; }}
.key {{ color: {muted}; font-size: 12px; font-variant-numeric: tabular-nums; }}
.bad {{ color: {ink}; font-size: 12px; margin: 6px 0 0; }}
/* The smallest window leaves a page 390 pixels: one column, and the names
   before the addresses. */
@media (max-width: 640px) {{
  body {{ padding: 24px 24px 48px; }}
  .row .u {{ display: none; }}
  .row .end {{ min-width: 0; }}
  .split nav {{ position: static; width: auto; padding: 18px 20px 12px; border: 0; border-bottom: 1px solid {hairline};
               display: flex; flex-wrap: wrap; gap: 2px; }}
  .split nav b, .split nav input {{ flex: 1 0 100%; }}
  .split nav b {{ padding: 0 0 10px; }}
  .split nav hr, .split nav .ic, .group .tile {{ display: none; }}
  .split main {{ margin: 0; padding: 20px 20px 48px; }}
  .group .switch {{ flex-wrap: wrap; }}
  .switch .main {{ flex: 1 1 170px; }}
  .group input {{ max-width: 100%; }}
}}
@media (prefers-reduced-motion: reduce) {{ * {{ transition: none !important; }} }}
</style></head><body>
{body}
<script>
function tell(action) {{
  // A message to the app, not a link: the app does it and redraws the page.
  if (window.chrome && window.chrome.webview) window.chrome.webview.postMessage(action);
}}
document.querySelectorAll("[data-act]").forEach(function (el) {{
  el.addEventListener("click", function () {{ tell(el.dataset.act); }});
}});
// What is not a button by nature takes Tab, Enter and Space like one. The page
// is made again after a change, so the focus is put back where it was.
document.querySelectorAll("[data-act], [data-go], #skip").forEach(function (el) {{
  if (el.tagName !== "BUTTON") {{
    el.tabIndex = 0;
    var toggle = el.querySelector(".toggle");
    el.setAttribute("role", toggle ? "switch" : "button");
    if (toggle) el.setAttribute("aria-checked", toggle.classList.contains("on"));
  }}
  el.addEventListener("keydown", function (e) {{
    if (e.target !== el || (e.key !== "Enter" && e.key !== " ")) return;
    if (el.dataset.act) sessionStorage.setItem("focus", el.dataset.act);
    if (el.tagName !== "BUTTON") {{ e.preventDefault(); el.click(); }}
  }});
  if (el.dataset.act && el.dataset.act === sessionStorage.getItem("focus")) {{
    sessionStorage.removeItem("focus");
    el.focus();
  }}
}});
var engine = document.getElementById("engine");
var custom = document.getElementById("custom");
// An engine of your own needs a place for the words, or it could not be asked.
function usable() {{
  var text = custom.value.trim(), ok = text.indexOf("%s") >= 0 && !/\s/.test(text);
  document.getElementById("bad").hidden = ok || (text === "" && engine && engine.value !== "custom");
  custom.setAttribute("aria-invalid", !document.getElementById("bad").hidden);
  return ok;
}}
if (engine) engine.addEventListener("change", function () {{
  if (engine.value !== "custom" || usable()) tell("engine:" + engine.value); else custom.focus();
}});
if (custom) custom.addEventListener("change", function () {{
  if (usable() || custom.value.trim() === "") tell("custom:" + encodeURIComponent(custom.value));
}});
</script>
</body></html>"#,
        title = escape(title),
        card = p.card.hex(),
        ink = p.ink.hex(),
        muted = p.muted.hex(),
        wash = p.wash.hex(),
        hairline = p.hairline.hex(),
        stroke = p.field_stroke.hex(),
        field = p.field.hex(),
        hover = p.hover.hex(),
        popup = p.popup.hex(),
    )
}

fn new_tab_page() -> String {
    // The field is where you type, and it is up already. Under it: the sites
    // you go to most, then what else a new tab is opened for.
    let mut body = String::from("<div class=\"wrap\" style=\"padding-top:32px\"><h1>Search</h1><p class=\"lede\">Type an address or a few words above. Ctrl+L brings the field back.</p>");
    let sites = history::favourites(6);
    if !sites.is_empty() {
        body.push_str("<h2>Most visited</h2>");
        for v in &sites {
            let site = address::without_www(&address::host(&v.url));
            body.push_str(&format!(
                "<a class=\"row\" href=\"{}\"><span class=\"t\">{}</span><span class=\"u\">{}</span></a>",
                safe_href(&v.url),
                escape(&site),
                escape(&v.title)
            ));
        }
    }
    body.push_str("<h2>Go to</h2>");
    for (keys, what, press) in KEYS.iter().filter(|k| !k.2.is_empty()) {
        body.push_str(&format!("<div class=\"row\" data-act=\"key:{press}\"><span class=\"t\">{what}</span><span class=\"key\">{keys}</span></div>"));
    }
    body.push_str("</div>");
    shell("New Tab", &body)
}

/// The keys, what each does, and, for those worth a row on New Tab, the key
/// to press for it: its code, and 1 with Shift or 0 without.
const KEYS: &[(&str, &str, &str)] = &[
    ("Ctrl+L", "Address field", ""),
    ("Ctrl+T", "New tab", ""),
    ("Ctrl+W", "Close the tab", ""),
    ("Ctrl+Shift+T", "Bring back the tab you just closed", "84:1"),
    ("Ctrl+Tab", "Next tab", ""),
    ("Ctrl+1–9", "A tab by its place", ""),
    ("Ctrl+Shift+K", "Find an open tab", "75:1"),
    ("Ctrl+Shift+N", "New private window", "78:1"),
    ("F9", "Reader view, and back", "120:0"),
    ("Ctrl+Shift+1–3", "Home, School or Work workspace", ""),
    ("Ctrl+Shift+PgUp", "Move the tab up, or down with PgDn", ""),
    ("Ctrl+R", "Reload the page", ""),
    ("Alt+←", "Back", ""),
    ("Ctrl+F", "Find on the page", ""),
    ("Ctrl+D", "Bookmark this page, or take the bookmark away", ""),
    ("Ctrl+Shift+B", "Bookmarks", "66:1"),
    ("Ctrl+H", "History", "72:0"),
    ("Ctrl+J", "Downloads", "74:0"),
    ("Ctrl+,", "Settings", "188:0"),
];

/// A page that is a list, in its column.
fn list_shell(title: &str, body: &str) -> String {
    shell(title, &format!("<div class=\"wrap list\">{body}</div>"))
}

/// A link with buttons of its own after it. `before` goes ahead of the title.
fn item(url: &str, title: &str, attributes: &str, before: &str, buttons: &str) -> String {
    let shown = if title.is_empty() { address::pretty(url) } else { title.to_string() };
    format!(
        "<div class=\"item\" {attributes}><a class=\"row name\" href=\"{}\">{before}<span class=\"t\">{}</span><span class=\"u\">{}</span></a>{buttons}</div>",
        safe_href(url),
        escape(&shown),
        escape(&address::pretty(url))
    )
}

/// A small button that is only an icon, and says what it is for.
fn icon_button(icon: &str, attributes: &str, label: &str) -> String {
    let label = escape(label);
    format!("<button class=\"x\" {attributes} aria-label=\"{label}\" title=\"{label}\"><i class=\"ic\" aria-hidden=\"true\">{icon}</i></button>")
}

fn history_page() -> String {
    let visits = history::read();
    let mut body = String::from("<h1>History</h1>");
    if visits.is_empty() {
        body.push_str("<p class=\"empty\">Nothing yet.</p>");
        return list_shell("History", &body);
    }
    body.push_str(
        "<div class=\"bar\"><input id=\"q\" type=\"search\" aria-label=\"Search history\" placeholder=\"Search history\">\
         <button data-act=\"clear-history\">Clear history</button></div>\
         <p class=\"empty\" id=\"none\" role=\"status\" hidden>No page in your history matches.</p>",
    );
    let remove = icon_button("\u{E711}", "data-forget", "Remove from history");
    for v in &visits {
        body.push_str(&item(&v.url, &v.title, &format!("data-at=\"{}\"", v.at), "<time class=\"key\"></time>", &remove));
    }
    // Days and times in the person's own zone and language, which the page
    // knows; the box shows the rows with every word typed in it.
    body.push_str(
        r#"<script>
var rows = Array.from(document.querySelectorAll(".item")), days = [];
var day = new Intl.DateTimeFormat([], { weekday: "long", month: "long", day: "numeric", year: "numeric" });
var hour = new Intl.DateTimeFormat([], { hour: "numeric", minute: "2-digit" });
var before = new Date(); before.setDate(before.getDate() - 1);
var today = day.format(new Date()), yesterday = day.format(before), last = "";
rows.forEach(function (row) {
  var at = row.dataset.at * 1000, name = at ? day.format(at) : "Earlier";
  if (name !== last) {
    last = name;
    var head = document.createElement("h2");
    head.textContent = name === today ? "Today" : name === yesterday ? "Yesterday" : name;
    row.before(head);
    days.push({ head: head, rows: [] });
  }
  days[days.length - 1].rows.push(row);
  row.words = (row.textContent + " " + row.querySelector("a").href).toLowerCase();
  if (at) row.querySelector("time").textContent = hour.format(at);
});
var q = document.getElementById("q");
function filter() {
  var words = q.value.toLowerCase().split(/\s+/), any = false;
  days.forEach(function (d) {
    var some = false;
    d.rows.forEach(function (row) {
      row.hidden = !words.every(function (w) { return row.words.indexOf(w) >= 0; });
      some = some || !row.hidden;
    });
    d.head.hidden = !some;
    any = any || some;
  });
  document.getElementById("none").hidden = any;
}
q.addEventListener("input", filter);
document.addEventListener("click", function (e) {
  var button = e.target.closest("[data-forget]");
  if (!button) return;
  var row = button.closest(".item"), next = row.nextElementSibling;
  while (next && (next.hidden || !next.matches(".item"))) next = next.nextElementSibling;
  tell("forget:" + encodeURIComponent(row.querySelector("a").getAttribute("href")));
  days.forEach(function (d) { d.rows = d.rows.filter(function (r) { return r !== row; }); });
  row.remove();
  filter();
  (next ? next.querySelector("[data-forget]") : q).focus();
});
</script>"#,
    );
    list_shell("History", &body)
}

fn bookmarks_page() -> String {
    let list = bookmarks::read();
    let mut body = String::from("<h1>Bookmarks</h1>");
    if bookmarks::can_undo() {
        body.push_str("<p class=\"said\" role=\"status\">Bookmark removed. <button data-act=\"undo-bookmark\">Undo</button></p>");
    }
    if list.is_empty() {
        body.push_str("<p class=\"empty\">Nothing kept yet. Ctrl+D keeps the page you are on.</p>");
        return list_shell("Bookmarks", &body);
    }
    /// `within` is the place of the folder these are in: "2." for the third.
    fn walk(items: &[Bookmark], within: &str, body: &mut String) {
        for (i, b) in items.iter().enumerate() {
            let place = format!("{within}{i}");
            let name = if b.title.is_empty() { address::pretty(&b.url) } else { b.title.clone() };
            let what = if b.is_folder() { format!("folder {name} and all in it") } else { name.clone() };
            let buttons = icon_button("\u{E70F}", "data-rename", &format!("Rename {name}"))
                + &icon_button("\u{E711}", &format!("data-act=\"unmark:{place}\""), &format!("Remove {what}"));
            let indent = within.matches('.').count() * 16;
            let attributes = format!("data-place=\"{place}\" data-title=\"{}\" style=\"padding-left:{indent}px\"", escape(&name));
            if b.is_folder() {
                body.push_str(&format!("<div class=\"item\" {attributes}><h2 class=\"name\">{}</h2>{buttons}</div>", escape(&name)));
                walk(&b.children, &format!("{place}."), body);
            } else {
                body.push_str(&item(&b.url, &b.title, &attributes, "", &buttons));
            }
        }
    }
    walk(&list, "", &mut body);
    // The name turns into a box to type the new one in: Enter keeps it,
    // Escape leaves it as it was.
    body.push_str(
        r#"<script>
document.querySelectorAll("[data-rename]").forEach(function (button) {
  button.addEventListener("click", function () {
    var row = button.closest(".item"), name = row.querySelector(".name");
    if (name.hidden) return;
    var box = document.createElement("input");
    box.value = row.dataset.title;
    box.setAttribute("aria-label", "New name");
    name.hidden = true;
    name.before(box);
    box.select();
    function end(keep) {
      if (!box.isConnected) return;
      var text = box.value.trim();
      name.hidden = false;
      box.remove();
      if (keep && text && text !== row.dataset.title) tell("rename:" + row.dataset.place + ":" + encodeURIComponent(text));
    }
    box.addEventListener("keydown", function (e) {
      if (e.key === "Enter" || e.key === "Escape") { end(e.key === "Enter"); button.focus(); }
    });
    box.addEventListener("blur", function () { end(true); });
  });
});
</script>"#,
    );
    list_shell("Bookmarks", &body)
}

fn toggle(on: bool) -> &'static str {
    if on {
        "<div class=\"toggle on\"></div>"
    } else {
        "<div class=\"toggle\"></div>"
    }
}

/// One setting: an icon in a tile, what it is, a line on what it does, and
/// whatever changes it.
fn setting(icon: &str, label: &str, hint: &str, control: &str, act: &str) -> String {
    let act = if act.is_empty() { String::new() } else { format!(" data-act=\"{act}\"") };
    format!(
        "<div class=\"switch\"{act}><div class=\"main\"><i class=\"ic tile\" aria-hidden=\"true\">{icon}</i><div><div>{label}</div><div class=\"hint\">{hint}</div></div></div>{control}</div>"
    )
}

fn switch(icon: &str, act: &str, label: &str, hint: &str, on: bool) -> String {
    setting(icon, label, hint, toggle(on), act)
}

/// Light, dark or what Windows does.
fn look_choice() -> String {
    let look = app::appearance();
    let choice = |value: &str, label: &str| format!("<button data-act=\"look:{value}\" aria-pressed=\"{}\">{label}</button>", look == value);
    format!("<div class=\"seg\" role=\"group\" aria-label=\"Appearance\">{}{}{}</div>", choice("light", "Light"), choice("dark", "Dark"), choice("system", "Auto"))
}

/// The colour washed over Search.
fn tint_choice() -> String {
    let current = app::tint();
    let buttons: String = theme::TINTS
        .iter()
        .map(|(value, label, _)| format!("<button data-act=\"tint:{value}\" aria-pressed=\"{}\">{label}</button>", current == *value))
        .collect();
    format!("<div class=\"seg\" role=\"group\" aria-label=\"Color\">{buttons}</div>")
}

/// A titled card of settings.
fn group(title: &str, rows: &str) -> String {
    format!("<h2 class=\"g\">{title}</h2><div class=\"group\">{rows}</div>")
}

/// A row for each browser there is something to bring over from.
fn import_rows() -> String {
    let mut rows = String::new();
    for (i, source) in import::sources().iter().enumerate() {
        rows.push_str(&setting(
            "\u{E8B5}",
            &escape(&source.name),
            "Bookmarks and history. What you have here stays.",
            &format!("<button data-act=\"import:{i}\">Import</button>"),
            "",
        ));
    }
    rows
}

fn settings_page() -> String {
    // Each section: its name, its icon, and its cards of settings.
    let mut sections: Vec<(&str, &str, String)> = Vec::new();

    let mut general = group(
        "Your browser",
        &switch("\u{E7E8}", "confirm", "Ask before quitting", "Ctrl+Q asks before it closes the window and its tabs.", app::confirm_quit()),
    );
    let rows = import_rows();
    if !rows.is_empty() {
        general.push_str(&group("Import from another browser", &rows));
    }
    sections.push(("General", "\u{E713}", general));

    let mut rows = setting("\u{E790}", "Appearance", "Light, dark, or whatever Windows is doing.", &look_choice(), "");
    rows.push_str(&setting("\u{E771}", "Color", "Tints the tabs, the frame and Search's own pages.", &tint_choice(), ""));
    rows.push_str(&switch("\u{E71B}", "showurl", "Always show the address bar", "The page's full address, above the tabs, to click and type in.", app::show_url()));
    rows.push_str(&switch(
        "\u{E793}",
        "darken",
        "Darken pages that stay light",
        "Pages with no dark look of their own are darkened too, while Search is dark. From the next time Search opens.",
        app::darken_pages(),
    ));
    rows.push_str(&switch("\u{E727}", "glass", "Glass", "What is behind the window shows through the tabs and the frame, blurred.", app::glass()));
    sections.push(("Appearance", "\u{E790}", group("Light and dark", &rows)));

    sections.push((
        "Tabs",
        "\u{E8A9}",
        group("Rows", &switch("\u{E8C4}", "roomy", "Roomier tabs", "Taller rows in the column, easier to hit.", app::roomy_tabs())),
    ));

    let mut engines = String::from("<select id=\"engine\" aria-label=\"Search with\">");
    let current = app::engine_id();
    for e in app::ENGINES {
        let selected = if e.id == current { " selected" } else { "" };
        engines.push_str(&format!("<option value=\"{}\"{selected}>{}</option>", e.id, escape(e.title)));
    }
    engines.push_str("</select>");
    let mut rows = setting("\u{E721}", "Search with", "What words typed in the field ask.", &engines, "");
    rows.push_str(&setting(
        "\u{E774}",
        "Custom engine",
        "A search address with %s where the words go. It is used as soon as it is right.\
         <p class=\"bad\" id=\"bad\" role=\"alert\" hidden>Not used yet: put %s where the words go, as in https://example.com/search?q=%s</p>",
        &format!(
            "<input id=\"custom\" aria-label=\"Custom engine address\" placeholder=\"https://example.com/search?q=%s\" style=\"width:240px\" value=\"{}\">",
            escape(&app::custom_engine_template())
        ),
        "",
    ));
    sections.push(("Browsing", "\u{E774}", group("Searching", &rows)));

    let mut rows = switch(
        "\u{EA18}",
        "shield",
        "Block ads and trackers",
        "Third-party ad and tracker requests are stopped before they leave, and the boxes they leave behind never draw.",
        shield::enabled(),
    );
    for host in shield::paused_hosts() {
        let h = escape(&host);
        rows.push_str(&setting("\u{E774}", &h, "Blocking is off for this site.", &format!("<button data-act=\"unpause:{h}\">Turn back on</button>"), ""));
    }
    let mut privacy = group("Blocking", &rows);
    privacy.push_str(&group(
        "Clear",
        &setting("\u{E81C}", "History", "Every address you have been to.", "<button data-act=\"clear-history\">Clear</button>", ""),
    ));
    let mut rows = setting(
        "\u{E7BA}",
        "No warnings about dangerous sites",
        "Microsoft's SmartScreen is off, so the addresses you open are not sent to Microsoft. Search will not warn you that a site or a download is known to be harmful.",
        "",
        "",
    );
    rows.push_str(&setting("\u{E8D7}", "Forms are not saved", "Search does not keep or fill in addresses or cards.", "", ""));
    let mut passwords = switch("\u{E8D7}", "passwords", "Offer to save passwords", "Kept on this PC, encrypted by Windows. Never in a private window.", app::save_passwords());
    passwords.push_str(&setting("\u{E74D}", "Saved passwords", "Removes every password Search has kept.", "<button data-act=\"forget-passwords\">Forget all</button>", ""));
    privacy.push_str(&group("Passwords", &passwords));
    privacy.push_str(&group("What Search leaves out", &rows));
    sections.push(("Privacy", "\u{E72E}", privacy));

    let mut rows = String::new();
    for (id, name, on) in engine::extensions() {
        rows.push_str(&setting(
            "\u{EA86}",
            &escape(&name),
            if on { "On" } else { "Off" },
            &format!("<button data-act=\"ext-remove:{}\">Remove</button>", escape(&id)),
            "",
        ));
    }
    rows.push_str(&setting(
        "\u{E719}",
        "Chrome Web Store",
        "Press \u{201c}Add to Search\u{201d} on an extension's page to add it here.",
        "<button data-act=\"ext-store\">Open</button>",
        "",
    ));
    sections.push(("Extensions", "\u{EA86}", group("Added", &rows)));

    let mut rows = String::new();
    for (keys, what, _) in KEYS {
        rows.push_str(&setting("\u{E765}", what, "", &format!("<span class=\"key\">{keys}</span>"), ""));
    }
    sections.push(("Keyboard & Mouse", "\u{E765}", group("Shortcuts", &rows)));

    sections.push((
        "About",
        "\u{E946}",
        group(
            "Search",
            &setting("\u{E946}", &format!("Version {}", env!("CARGO_PKG_VERSION")), "A browser with nothing in the way, on the engine Windows already has.", "", ""),
        ),
    ));

    let mut nav = String::from("<nav><b>Settings</b><input id=\"find\" type=\"search\" aria-label=\"Find a setting\" placeholder=\"Find a setting\">");
    let mut main = String::from("<main><div class=\"wrap\"><h1 id=\"matching\"></h1><p class=\"empty\" id=\"none\" role=\"status\" hidden>No setting matches.</p>");
    for (i, (name, icon, cards)) in sections.iter().enumerate() {
        if *name == "Privacy" || *name == "About" {
            nav.push_str("<hr>");
        }
        let id = format!("s{i}");
        nav.push_str(&format!("<a data-go=\"{id}\"><i class=\"ic\" aria-hidden=\"true\">{icon}</i>{}</a>", escape(name)));
        main.push_str(&format!("<section id=\"{id}\" data-name=\"{}\"><h1><i class=\"ic\" aria-hidden=\"true\">{icon}</i>{}</h1>{cards}</section>", escape(name), escape(name)));
    }
    nav.push_str("</nav>");
    main.push_str("</div></main>");

    // One section at a time, the one picked last; typing in the box shows
    // every setting that matches, wherever it is.
    let script = r#"<script>
document.body.className = "split";
var links = document.querySelectorAll("nav a"), parts = document.querySelectorAll("section");
function show(id) {
  if (!document.getElementById(id)) id = "s0";
  sessionStorage.setItem("settings", id);
  links.forEach(function (a) { a.classList.toggle("on", a.dataset.go === id); a.setAttribute("aria-current", a.dataset.go === id); });
  parts.forEach(function (s) { s.classList.toggle("on", s.id === id); });
}
links.forEach(function (a) { a.addEventListener("click", function () { find.value = ""; filter(); show(a.dataset.go); }); });
var find = document.getElementById("find");
function filter() {
  var q = find.value.trim().toLowerCase();
  document.body.classList.toggle("finding", q !== "");
  document.getElementById("matching").textContent = "Settings matching “" + find.value.trim() + "”";
  parts.forEach(function (s) {
    var any = false;
    s.querySelectorAll(".switch").forEach(function (r) {
      var hit = q === "" || r.textContent.toLowerCase().indexOf(q) >= 0;
      r.classList.toggle("hide", !hit); any = any || hit;
    });
    s.querySelectorAll(".group").forEach(function (g) {
      g.classList.toggle("hide", !g.querySelector(".switch:not(.hide)"));
      g.previousElementSibling.classList.toggle("hide", !g.querySelector(".switch:not(.hide)"));
    });
    s.classList.toggle("hide", !any);
  });
  document.getElementById("none").hidden = q === "" || !!document.querySelector(".switch:not(.hide)");
}
find.addEventListener("input", filter);
show(sessionStorage.getItem("settings") || "s0");
</script>"#;
    shell("Settings", &format!("{nav}{main}{script}"))
}

/// The password managers setup offers: each one's Chrome Web Store id.
pub const PASSWORD_MANAGERS: &[(&str, &str, &str)] = &[
    ("Bitwarden", "nngceckbapebfimnlniiiahkandclblb", "Open source, free on every device."),
    ("Proton Pass", "ghmbeldphafepmbegfdlkpapadhbakde", "Encrypted, from the makers of Proton Mail."),
    ("1Password", "aeblfdkhhhdcdjpifhhbdiojplfjncoa", "Paid, with family and team plans."),
    ("Dashlane", "fdjamakpfbbddfjaooikfcpapjohcfmg", "Passwords and breach alerts."),
    ("iCloud Passwords", "pejdijmoenmkgeppbflobdenhhabjlaj", "The passwords kept on your Apple devices."),
    ("KeePassXC", "oboonakemofpalcgghocfoadofidjkkk", "Works with a KeePassXC database on this PC."),
];

/// The engines, the private ones first, one to pick.
fn engine_cards() -> String {
    let current = app::engine_id();
    let card = |e: &app::Engine| {
        format!("<button data-act=\"engine:{}\" aria-pressed=\"{}\">{}</button>", e.id, e.id == current, escape(e.title))
    };
    let mainstream = |e: &&app::Engine| e.id == "google" || e.id == "bing";
    let mut out = String::new();
    for (title, first) in [("Private", false), ("Mainstream", true)] {
        let cards: String = app::ENGINES.iter().filter(|e| e.id != "custom" && mainstream(e) == first).map(card).collect();
        out.push_str(&format!("<h2 class=\"g\">{title}</h2><div class=\"cards\">{cards}</div>"));
    }
    if current == "custom" {
        out.push_str("<p>You are using a custom engine.</p>");
    }
    out
}

fn password_rows() -> String {
    let have: Vec<String> = engine::extensions().iter().filter_map(|(id, _, _)| store::setting(&format!("extension.{id}"))).collect();
    let mut rows = String::new();
    for (name, id, what) in PASSWORD_MANAGERS {
        debug_assert!(extensions::is_id(id));
        let control = if have.iter().any(|h| h == id) {
            "<span class=\"key\">Added</span>".to_string()
        } else {
            format!("<button data-act=\"ext-add:{id}\" aria-label=\"Add {name}\">Add</button>")
        };
        rows.push_str(&setting("\u{E8D7}", name, what, &control, ""));
    }
    rows
}

/// Setup's mark: a magnifying glass, the lens then the handle drawn in.
const MARK: &str = "<svg class=\"logo\" viewBox=\"0 0 64 64\" aria-hidden=\"true\"><circle cx=\"27\" cy=\"27\" r=\"18\" pathLength=\"1\"/><path d=\"M40 40 55 55\" pathLength=\"1\"/></svg>";

/// The first thing a new copy shows, one choice to a step: what Search does,
/// where it searches, what to bring over, passwords, the default browser.
fn setup_page() -> String {
    let card = |rows: &str| format!("<div class=\"group\">{rows}</div>");
    let does = [
        setting("\u{E790}", "Appearance", "Light, dark, or whatever Windows is doing.", &look_choice(), ""),
        switch("\u{EA18}", "shield", "Block ads and trackers", "Stopped before they leave. Right-click a tab to turn it off for a site.", shield::enabled()),
        switch("\u{E71B}", "showurl", "Always show the address bar", "The page's full address, above the tabs.", app::show_url()),
    ]
    .concat();
    let mut steps = vec![
        ("Welcome to Search", "<p>A browser with nothing in the way. A few choices, then you're off.</p>".to_string()),
        ("Make it yours", format!("<p>All of this can be changed later in Settings.</p>{}", card(&does))),
        ("Pick a search engine", format!("<p>What the words you type in the address field ask.</p>{}", engine_cards())),
    ];
    let rows = import_rows();
    if !rows.is_empty() {
        steps.push(("Bring your things", format!("<p>Copy bookmarks and history from the browser you use now. Nothing is changed there.</p>{}", card(&rows))));
    }
    steps.push(("Passwords", format!("<p>Search does not save passwords. A password manager does, if you want one.</p>{}", card(&password_rows()))));
    let default = if store::is_default_browser() {
        "<p>Search is your default browser.</p>".to_string()
    } else {
        "<p>Links from other apps would open in Search. Windows asks you to confirm in its own Settings.</p>\
         <button data-act=\"default-browser\">Make Search the default</button>"
            .to_string()
    };
    steps.push(("Default browser", default));
    steps.push(("You're set", "<p>Press Ctrl+L and type where you want to go.</p>".to_string()));

    let mut body = String::from("<div class=\"setup\">");
    for (i, (title, text)) in steps.iter().enumerate() {
        let logo = if i == 0 || i == steps.len() - 1 { MARK } else { "" };
        body.push_str(&format!("<div class=\"step\" id=\"w{i}\">{logo}<h1>{title}</h1>{text}</div>"));
    }
    body.push_str("<div class=\"foot\"><button id=\"prev\">Back</button><div class=\"dots\" aria-hidden=\"true\">");
    for i in 0..steps.len() {
        body.push_str(&format!("<span id=\"d{i}\"></span>"));
    }
    body.push_str("</div><span><a id=\"skip\">Skip</a><button id=\"next\">Continue</button></span></div></div>");
    body.push_str(&format!(
        r#"<style>
body {{ display: flex; align-items: center; justify-content: center; min-height: 100vh; padding: 40px 24px 90px; }}
.setup {{ width: 100%; max-width: 560px; text-align: center; }}
.step {{ display: none; }}
.step.on {{ display: block; }}
.logo {{ display: block; width: 76px; height: 76px; margin: 0 auto 18px; fill: none; stroke: {ink}; stroke-width: 7; stroke-linecap: round; }}
/* Only on a step just arrived at: a switch makes the page again, which must
   not play it all a second time. */
.step.in > * {{ animation: rise .5s cubic-bezier(.2,.7,.2,1) both; }}
.step.in > :nth-child(2) {{ animation-delay: .06s; }}
.step.in > :nth-child(3) {{ animation-delay: .12s; }}
.step.in > :nth-child(4) {{ animation-delay: .18s; }}
.step.in > :nth-child(5) {{ animation-delay: .24s; }}
.step.in > :nth-child(6) {{ animation-delay: .3s; }}
.step.in > .logo {{ animation: none; }}
.step.in .logo * {{ stroke-dasharray: 1 2; animation: draw .7s cubic-bezier(.4,0,.2,1) both; }}
.step.in .logo path {{ animation-delay: .6s; animation-duration: .3s; }}
@keyframes rise {{ from {{ opacity: 0; transform: translateY(14px); }} }}
@keyframes draw {{ from {{ stroke-dashoffset: 1; opacity: 0; }} 1% {{ opacity: 1; }} to {{ stroke-dashoffset: 0; }} }}
.setup h1 {{ font-size: 28px; margin: 0 0 10px; }}
.setup p {{ color: {muted}; max-width: 380px; margin: 0 auto 22px; }}
.setup .group {{ text-align: left; }}
.setup .group .hint {{ text-align: left; }}
.cards {{ display: grid; grid-template-columns: repeat(3, 1fr); gap: 8px; }}
.cards button {{ padding: 12px 8px; }}
.cards button[aria-pressed=true] {{ background: {ink}; color: {card}; }}
.setup .seg {{ display: inline-flex; }}
.foot {{ position: fixed; left: 0; right: 0; bottom: 0; padding: 20px 48px; background: {card}; display: grid; grid-template-columns: 1fr auto 1fr; align-items: center; }}
.foot > :last-child {{ justify-self: end; }}
.dots {{ display: flex; gap: 6px; }}
.dots span {{ width: 6px; height: 6px; border-radius: 3px; border: 1px solid {muted}; transition: width .25s, background .25s; }}
.dots span.on {{ width: 18px; background: {ink}; border-color: {ink}; }}
#skip {{ color: {muted}; margin-right: 14px; font-size: 12.5px; }}
#prev {{ justify-self: start; border: 0; background: none; color: {muted}; }}
#prev:hover, #skip:hover {{ color: {ink}; }}
/* Setup moves even with Windows' animation effects off: asked for. The one
   transition needs saying again, over the rule every page shares. */
.dots span {{ transition: width .25s, background .25s !important; }}
@media (max-width: 640px), (max-height: 520px) {{
  body {{ padding: 24px 24px 72px; }}
  .cards {{ grid-template-columns: repeat(2, 1fr); }}
  .logo {{ display: none; }}
  .foot {{ padding: 12px 24px; }}
}}
#next {{ background: {ink}; color: {card}; border: 0; border-radius: 16px; padding: 6px 16px; font-weight: 600; }}
</style>
<script>
var count = {count};
function step(n) {{
  sessionStorage.setItem("setup", n);
  for (var i = 0; i < count; i++) {{
    document.getElementById("w" + i).classList.toggle("on", i === n);
    document.getElementById("d" + i).classList.toggle("on", i === n);
  }}
  document.getElementById("next").textContent = n === count - 1 ? "Start browsing" : "Continue";
  document.getElementById("skip").hidden = n === count - 1;
  document.getElementById("prev").style.visibility = n ? "" : "hidden";
}}
function arrive() {{ document.getElementById("w" + at).classList.add("in"); }}
var fresh = sessionStorage.getItem("setup") === null;
var at = +(sessionStorage.getItem("setup") || 0);
document.getElementById("next").addEventListener("click", function () {{
  if (at < count - 1) {{ step(++at); arrive(); }} else tell("welcome-done");
}});
document.getElementById("prev").addEventListener("click", function () {{ if (at > 0) {{ step(--at); arrive(); }} }});
document.getElementById("skip").addEventListener("click", function () {{ tell("welcome-done"); }});
step(at);
if (fresh) arrive();
</script>"#,
        count = steps.len(),
        ink = theme::get().palette.ink.hex(),
        card = theme::get().palette.card.hex(),
        muted = theme::get().palette.muted.hex(),
    ));
    shell("Setup", &body)
}

fn downloads_page() -> String {
    let list = downloads::read();
    let mut body = String::from("<h1>Downloads</h1>");
    if list.is_empty() {
        body.push_str("<p class=\"empty\">Nothing yet. Files you download are listed here.</p>");
        return list_shell("Downloads", &body);
    }
    body.push_str("<div class=\"bar lede\"><button data-act=\"clear-downloads\">Clear list</button> The files stay where they are.</div>");
    for d in &list {
        let path = std::path::Path::new(&d.path);
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let there = d.progress == Progress::Done && path.exists();
        let from = address::pretty(&d.url);
        let state = match d.progress {
            Progress::Going => "Downloading",
            Progress::Stopped => "Stopped",
            Progress::Done if there => "",
            Progress::Done => "Moved or deleted",
        };
        let end = if there {
            format!("<button data-act=\"file-open:{0}\">Open</button><button data-act=\"file-show:{0}\">Show in folder</button>", d.id)
        } else {
            let again = d.progress != Progress::Going && d.url.starts_with("http");
            let again = if again { format!("<button data-act=\"file-again:{}\">Download again</button>", d.id) } else { String::new() };
            format!("<span class=\"key\">{state}</span>{again}")
        };
        body.push_str(&format!("<div class=\"row\"><span class=\"t\" title=\"{0}\">{0}</span><span class=\"u\">{1}</span><span class=\"end\">{end}</span></div>", escape(&name), escape(&from)));
    }
    list_shell("Downloads", &body)
}

/// In place of a page that did not come: what happened, and what to do now.
pub fn failure_page(url: &str, what: &str, why: &str) -> String {
    let words = address::without_www(&address::host(url));
    let engine = app::current_engine().title;
    let instead = if words.is_empty() {
        String::new()
    } else {
        format!("<a class=\"button\" href=\"{}\">Search {} for {}</a>", safe_href(&app::search_url(&words)), escape(engine), escape(&words))
    };
    shell(
        what,
        &format!(
            "<style>.button {{ padding: 6px 12px; border-radius: 7px; border: 1px solid {}; }} .bar button {{ padding: 6px 12px; }}</style>\
             <div class=\"wrap\" style=\"margin-top:12vh\"><h1>{what}</h1><p class=\"lede\">{}</p><p class=\"key\" style=\"overflow-wrap:anywhere\">{}</p>\
             <div class=\"bar\"><button onclick=\"location.reload()\">Try again</button>{instead}</div>\
             <p class=\"key\">Ctrl+L to change the address.</p></div>",
            theme::get().palette.field_stroke.hex(),
            escape(why),
            escape(url)
        ),
    )
}

/// The page itself.
pub fn html(page: &str) -> String {
    match page {
        "settings" => settings_page(),
        "history" => history_page(),
        "bookmarks" => bookmarks_page(),
        "downloads" => downloads_page(),
        "setup" => setup_page(),
        _ => new_tab_page(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert_eq!(path("search://settings/?r=3"), "settings");
        assert_eq!(path("https://search.internal/history"), "history");
        assert_eq!(path("search://"), "newtab");
        assert_eq!(path("search://nope"), "newtab");
        assert_eq!(path("search://welcome"), "setup");
        assert_eq!(safe_href("javascript:alert(1)"), "#");
    }
}
