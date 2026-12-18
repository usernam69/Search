//! The app's own pages: New Tab, Settings, History, Bookmarks, Downloads.
//!
//! They are real pages in a tab: something you can leave open, come back to
//! with Ctrl+Tab and close with Ctrl+W like any other. Written as HTML here so
//! they scroll and can be searched with Ctrl+F, in the app's own colours, and
//! served under the app's own `search://` scheme.

use crate::data::{bookmarks, history, Bookmark};
use crate::{address, app, shield, theme};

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
        "settings" | "history" | "bookmarks" | "downloads" | "welcome" => text,
        _ => "newtab".into(),
    }
}

pub fn title(page: &str) -> &'static str {
    match page {
        "settings" => "Settings",
        "history" => "History",
        "bookmarks" => "Bookmarks",
        "downloads" => "Downloads",
        "welcome" => "Welcome",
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
<html><head><meta charset="utf-8"><title>{title}</title><style>
:root {{ color-scheme: {scheme}; }}
* {{ box-sizing: border-box; }}
body {{
  margin: 0; padding: 40px 48px 64px; background: {card}; color: {ink};
  font: 13.5px/1.55 "Segoe UI Variable Text", "Segoe UI", system-ui, sans-serif;
}}
h1 {{ font-size: 22px; font-weight: 600; margin: 0 0 4px; letter-spacing: -0.01em; }}
h2 {{ font-size: 13px; font-weight: 600; margin: 34px 0 8px; color: {muted};
     text-transform: uppercase; letter-spacing: 0.06em; }}
p.lede {{ margin: 0 0 28px; color: {muted}; }}
a {{ color: inherit; text-decoration: none; }}
.row {{ display: flex; align-items: center; gap: 12px; padding: 9px 12px; margin: 0 -12px;
        border-radius: 8px; cursor: default; }}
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
.toggle {{ width: 34px; height: 20px; border-radius: 10px; background: {stroke};
           position: relative; transition: background .15s; flex: none; }}
.toggle.on {{ background: {ink}; }}
.toggle::after {{ content: ""; position: absolute; top: 3px; left: 3px; width: 14px; height: 14px;
                  border-radius: 7px; background: {faint}; transition: transform .15s, background .15s; }}
.toggle.on::after {{ transform: translateX(14px); background: {card}; }}
h1 .ic {{ font-size: 17px; margin-right: 10px; vertical-align: -2px; }}
.ic {{ font-family: "Segoe Fluent Icons", "Segoe MDL2 Assets"; font-style: normal; }}
.group h2, h2.g {{ font-size: 11px; margin: 26px 0 8px; }}
.group {{ border: 1px solid {hairline}; border-radius: 10px; background: {popup}; overflow: hidden; }}
.group .switch {{ margin: 0; border-radius: 0; padding: 10px 14px; gap: 14px; }}
.group .switch + .switch {{ border-top: 1px solid {hairline}; }}
.group .switch:hover {{ background: transparent; }}
.switch .main {{ display: flex; align-items: center; gap: 12px; flex: 1; min-width: 0; }}
.tile {{ width: 26px; height: 26px; border-radius: 6px; border: 1px solid {hairline}; flex: none;
         display: flex; align-items: center; justify-content: center; color: {muted}; font-size: 13px; }}
.seg {{ display: flex; background: {field}; border-radius: 7px; padding: 2px; flex: none; }}
.seg span {{ padding: 3px 10px; border-radius: 5px; color: {muted}; font-size: 12px; }}
.seg span.on {{ background: {hover}; color: {ink}; }}
.wrap {{ max-width: 620px; margin: 0 auto; }}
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
  background: {field}; color: inherit; }}
button {{ cursor: default; }}
button:hover {{ background: {hover}; }}
.key {{ color: {muted}; font-size: 12px; }}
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
var engine = document.getElementById("engine");
if (engine) engine.addEventListener("change", function () {{ tell("engine:" + engine.value); }});
var custom = document.getElementById("custom");
if (custom) custom.addEventListener("change", function () {{ tell("custom:" + encodeURIComponent(custom.value)); }});
</script>
</body></html>"#,
        title = escape(title),
        card = p.card.hex(),
        ink = p.ink.hex(),
        muted = p.muted.hex(),
        wash = p.wash.hex(),
        hairline = p.hairline.hex(),
        faint = p.faint.hex(),
        stroke = p.field_stroke.hex(),
        field = p.field.hex(),
        hover = p.hover.hex(),
        popup = p.popup.hex(),
    )
}

fn new_tab_page() -> String {
    // There is no start page: a new tab is empty, and the field is where you
    // type. This one lists the shortcuts.
    let mut body = String::from(
        "<h1>Search</h1><p class=\"lede\">Press Ctrl+L and type an address or a few words.</p>\
         <div class=\"section\"></div><h2>Keyboard</h2>",
    );
    for (keys, what) in KEYS {
        body.push_str(&format!("<div class=\"row\"><span class=\"t\">{what}</span><span class=\"key\">{keys}</span></div>"));
    }
    shell("New Tab", &body)
}

/// The keys, and what each does.
const KEYS: &[(&str, &str)] = &[
    ("Ctrl+L", "the address field"),
    ("Ctrl+T", "a new tab"),
    ("Ctrl+W", "close the tab"),
    ("Ctrl+Shift+T", "the tab you just closed"),
    ("Ctrl+Tab", "the next tab"),
    ("Ctrl+1–9", "a tab by its place"),
    ("Ctrl+R", "reload the page"),
    ("Alt+←", "back"),
    ("Ctrl+F", "find on the page"),
    ("Ctrl+D", "bookmark this page"),
    ("Ctrl+H", "history"),
    ("Ctrl+,", "settings"),
];

fn link_row(url: &str, title: &str) -> String {
    let shown = if title.is_empty() { address::pretty(url) } else { title.to_string() };
    format!(
        "<a class=\"row\" href=\"{}\"><span class=\"t\">{}</span><span class=\"u\">{}</span></a>",
        safe_href(url),
        escape(&shown),
        escape(&address::pretty(url))
    )
}

fn history_page() -> String {
    let visits = history::read();
    let mut body = String::from("<h1>History</h1>");
    if visits.is_empty() {
        body.push_str("<p class=\"empty\">Nothing yet.</p>");
        return shell("History", &body);
    }
    body.push_str(&format!(
        "<p class=\"lede\">{} pages. <button data-act=\"clear-history\">Clear history</button></p>",
        visits.len()
    ));
    for v in &visits {
        body.push_str(&link_row(&v.url, &v.title));
    }
    shell("History", &body)
}

fn bookmarks_page() -> String {
    let list = bookmarks::read();
    let mut body = String::from("<h1>Bookmarks</h1>");
    if list.is_empty() {
        body.push_str("<p class=\"empty\">Nothing kept yet. Ctrl+D keeps the page you are on.</p>");
        return shell("Bookmarks", &body);
    }
    fn walk(items: &[Bookmark], depth: usize, body: &mut String) {
        for b in items {
            if b.is_folder() {
                body.push_str(&format!("<h2 style=\"margin-left:{}px\">{}</h2>", depth * 16, escape(&b.title)));
                walk(&b.children, depth + 1, body);
            } else {
                body.push_str(&link_row(&b.url, &b.title));
            }
        }
    }
    walk(&list, 0, &mut body);
    shell("Bookmarks", &body)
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
        "<div class=\"switch\"{act}><div class=\"main\"><i class=\"ic tile\">{icon}</i><div><div>{label}</div><div class=\"hint\">{hint}</div></div></div>{control}</div>"
    )
}

fn switch(icon: &str, act: &str, label: &str, hint: &str, on: bool) -> String {
    setting(icon, label, hint, toggle(on), act)
}

/// A titled card of settings.
fn group(title: &str, rows: &str) -> String {
    format!("<h2 class=\"g\">{title}</h2><div class=\"group\">{rows}</div>")
}

fn settings_page() -> String {
    // Each section: its name, its icon, and its cards of settings.
    let mut sections: Vec<(&str, &str, String)> = Vec::new();

    sections.push((
        "General",
        "\u{E713}",
        group(
            "Your browser",
            &switch("\u{E7E8}", "confirm", "Ask before quitting", "Ctrl+Q asks before it closes the window and its tabs.", app::confirm_quit()),
        ),
    ));

    let look = app::appearance();
    let mut seg = String::from("<div class=\"seg\">");
    for (value, label) in [("light", "Light"), ("dark", "Dark"), ("system", "Auto")] {
        let on = if look == value { " class=\"on\"" } else { "" };
        seg.push_str(&format!("<span{on} data-act=\"look:{value}\">{label}</span>"));
    }
    seg.push_str("</div>");
    let mut rows = setting("\u{E790}", "Appearance", "Light, dark, or whatever Windows is doing.", &seg, "");
    rows.push_str(&switch("\u{E71B}", "showurl", "Always show the address bar", "The page's full address, above the tabs, to click and type in.", app::show_url()));
    rows.push_str(&switch("\u{E727}", "glass", "Glass", "What is behind the window shows through the tabs and the frame, blurred.", app::glass()));
    sections.push(("Appearance", "\u{E790}", group("Light and dark", &rows)));

    sections.push((
        "Tabs",
        "\u{E8A9}",
        group("Tabs", &switch("\u{E8C4}", "roomy", "Roomier tabs", "Taller rows in the column, easier to hit.", app::roomy_tabs())),
    ));

    let mut engines = String::from("<select id=\"engine\">");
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
        "A search address with %s where the words go.",
        &format!("<input id=\"custom\" style=\"width:240px\" value=\"{}\">", escape(&app::custom_engine_template())),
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
    sections.push(("Privacy", "\u{E72E}", privacy));

    let mut rows = String::new();
    for (keys, what) in KEYS {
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

    let mut nav = String::from("<nav><b>Settings</b><input id=\"find\" placeholder=\"Find a setting\">");
    let mut main = String::from("<main><div class=\"wrap\"><h1 id=\"matching\"></h1>");
    for (i, (name, icon, cards)) in sections.iter().enumerate() {
        if *name == "Privacy" || *name == "About" {
            nav.push_str("<hr>");
        }
        let id = format!("s{i}");
        nav.push_str(&format!("<a data-go=\"{id}\"><i class=\"ic\">{icon}</i>{}</a>", escape(name)));
        main.push_str(&format!("<section id=\"{id}\" data-name=\"{}\"><h1><i class=\"ic\">{icon}</i>{}</h1>{cards}</section>", escape(name), escape(name)));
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
  links.forEach(function (a) { a.classList.toggle("on", a.dataset.go === id); });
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
}
find.addEventListener("input", filter);
show(sessionStorage.getItem("settings") || "s0");
</script>"#;
    shell("Settings", &format!("{nav}{main}{script}"))
}

/// The first thing a new copy shows: what Search is, and the few choices
/// worth making before the first page.
fn welcome_page() -> String {
    let look = app::appearance();
    let mut seg = String::from("<div class=\"seg\" style=\"display:inline-flex\">");
    for (value, label) in [("light", "Light"), ("dark", "Dark"), ("system", "Auto")] {
        let on = if look == value { " class=\"on\"" } else { "" };
        seg.push_str(&format!("<span{on} data-act=\"look:{value}\">{label}</span>"));
    }
    seg.push_str("</div>");
    let steps = [
        ("Search", "A browser with nothing in the way. Under half a megabyte, the engine already in Windows, and as little around the page as we could manage.".to_string()),
        ("Light or dark.", format!("<p>The tabs, the frame and Search's own pages follow what you pick. Auto follows Windows.</p>{seg}")),
        ("Ads and trackers, gone.", format!("<p>They are stopped before they leave, and the boxes they leave behind never draw.</p><div class=\"one\">{}</div>", switch("\u{EA18}", "shield", "Block ads and trackers", "On for every site; one click turns it off for one.", shield::enabled()))),
        ("The address, always there.", format!("<p>The page's address sits above the tabs. Turn it off and Ctrl+L brings it back when you want it.</p><div class=\"one\">{}</div>", switch("\u{E71B}", "showurl", "Always show the address bar", "Click it to type an address or a few words.", app::show_url()))),
    ];
    let mut body = String::from("<div class=\"welcome\">");
    for (i, (title, text)) in steps.iter().enumerate() {
        let text = if i == 0 { format!("<p>{text}</p>") } else { text.clone() };
        body.push_str(&format!("<div class=\"step\" id=\"w{i}\"><div class=\"logo\">S</div><h1>{title}</h1>{text}</div>"));
    }
    body.push_str("<div class=\"foot\"><div class=\"dots\">");
    for i in 0..steps.len() {
        body.push_str(&format!("<span id=\"d{i}\"></span>"));
    }
    body.push_str("</div><span><a id=\"skip\">Skip</a><button id=\"next\">Continue</button></span></div></div>");
    body.push_str(&format!(
        r#"<style>
body {{ display: flex; align-items: center; justify-content: center; min-height: 100vh; padding: 0; }}
.welcome {{ width: 100%; max-width: 560px; text-align: center; }}
.step {{ display: none; }}
.step.on {{ display: block; }}
.logo {{ display: inline-block; width: 82px; height: 36px; line-height: 36px; border-radius: 18px; background: {ink}; color: {card};
        font-size: 22px; font-weight: 500; text-align: left; padding-left: 16px; margin-bottom: 20px; }}
.welcome h1 {{ font-size: 28px; margin: 0 0 10px; }}
.welcome p {{ color: {muted}; max-width: 380px; margin: 0 auto 22px; }}
.one {{ max-width: 420px; margin: 0 auto; text-align: left; }}
.foot {{ position: fixed; left: 48px; right: 48px; bottom: 32px; display: flex; align-items: center; justify-content: space-between; }}
.dots {{ display: flex; gap: 6px; margin-left: 30%; }}
.dots span {{ width: 6px; height: 6px; border-radius: 3px; background: {faint}; }}
.dots span.on {{ background: {ink}; }}
#skip {{ color: {muted}; margin-right: 14px; font-size: 12.5px; }}
#next {{ background: {ink}; color: {card}; border: 0; border-radius: 16px; padding: 6px 16px; font-weight: 600; }}
</style>
<script>
var count = {count};
function step(n) {{
  sessionStorage.setItem("welcome", n);
  for (var i = 0; i < count; i++) {{
    document.getElementById("w" + i).classList.toggle("on", i === n);
    document.getElementById("d" + i).classList.toggle("on", i === n);
  }}
  document.getElementById("next").textContent = n === count - 1 ? "Start browsing" : "Continue";
}}
var at = +(sessionStorage.getItem("welcome") || 0);
document.getElementById("next").addEventListener("click", function () {{
  if (at < count - 1) step(++at); else tell("welcome-done");
}});
document.getElementById("skip").addEventListener("click", function () {{ tell("welcome-done"); }});
step(at);
</script>"#,
        count = steps.len(),
        ink = theme::get().palette.ink.hex(),
        card = theme::get().palette.card.hex(),
        muted = theme::get().palette.muted.hex(),
        faint = theme::get().palette.faint.hex(),
    ));
    shell("Welcome", &body)
}

fn downloads_page() -> String {
    shell(
        "Downloads",
        "<h1>Downloads</h1><p class=\"empty\">Nothing yet. Search does not download files.</p>",
    )
}

/// The page itself.
pub fn html(page: &str) -> String {
    match page {
        "settings" => settings_page(),
        "history" => history_page(),
        "bookmarks" => bookmarks_page(),
        "downloads" => downloads_page(),
        "welcome" => welcome_page(),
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
        assert_eq!(safe_href("javascript:alert(1)"), "#");
    }
}
