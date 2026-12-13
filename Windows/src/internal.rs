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
        "settings" | "history" | "bookmarks" | "downloads" => text,
        _ => "newtab".into(),
    }
}

pub fn title(page: &str) -> &'static str {
    match page {
        "settings" => "Settings",
        "history" => "History",
        "bookmarks" => "Bookmarks",
        "downloads" => "Downloads",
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
.toggle {{ width: 38px; height: 22px; border-radius: 11px; background: {faint};
           position: relative; transition: background .15s; flex: none; }}
.toggle.on {{ background: {safe}; }}
.toggle::after {{ content: ""; position: absolute; top: 2px; left: 2px; width: 18px; height: 18px;
                  border-radius: 9px; background: #fff; transition: transform .15s; }}
.toggle.on::after {{ transform: translateX(16px); }}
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
var look = document.getElementById("look");
if (look) look.addEventListener("change", function () {{ tell("look:" + look.value); }});
</script>
</body></html>"#,
        title = escape(title),
        card = p.card.hex(),
        ink = p.ink.hex(),
        muted = p.muted.hex(),
        wash = p.wash.hex(),
        hairline = p.hairline.hex(),
        faint = p.faint.hex(),
        safe = p.safe.hex(),
        stroke = p.field_stroke.hex(),
        field = p.field.hex(),
        hover = p.hover.hex(),
    )
}

fn new_tab_page() -> String {
    // There is no start page: a new tab is empty, and the field is where you
    // type. This one lists the shortcuts.
    let mut body = String::from(
        "<h1>Search</h1><p class=\"lede\">Press Ctrl+L and type an address or a few words.</p>\
         <div class=\"section\"></div><h2>Keyboard</h2>",
    );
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
    for (keys, what) in KEYS {
        body.push_str(&format!("<div class=\"row\"><span class=\"t\">{what}</span><span class=\"key\">{keys}</span></div>"));
    }
    shell("New Tab", &body)
}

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

fn switch(act: &str, label: &str, hint: &str, on: bool) -> String {
    format!(
        "<div class=\"switch\" data-act=\"{act}\"><div><div>{label}</div><div class=\"hint\">{hint}</div></div>{}</div>",
        toggle(on)
    )
}

fn settings_page() -> String {
    let mut body = String::from(
        "<h1>Settings</h1><p class=\"lede\">What is simply better is on for everyone. These are the choices.</p>",
    );

    body.push_str("<div class=\"section\"></div><h2>Privacy</h2>");
    body.push_str(&switch(
        "shield",
        "Block ads and trackers",
        "Third-party ad and tracker requests are stopped before they leave, and the boxes they leave behind never draw.",
        shield::enabled(),
    ));
    let paused = shield::paused_hosts();
    if !paused.is_empty() {
        body.push_str("<div class=\"hint\" style=\"margin:10px 0 4px\">Off for these sites:</div>");
        for host in paused {
            body.push_str(&format!(
                "<div class=\"row\"><span class=\"t\">{h}</span><button data-act=\"unpause:{h}\">Turn back on</button></div>",
                h = escape(&host)
            ));
        }
    }

    body.push_str("<div class=\"section\"></div><h2>Search</h2>");
    body.push_str("<div class=\"switch\"><div><div>Search engine</div><div class=\"hint\">What words typed in the field ask.</div></div><select id=\"engine\">");
    let current = app::engine_id();
    for e in app::ENGINES {
        let selected = if e.id == current { " selected" } else { "" };
        body.push_str(&format!("<option value=\"{}\"{selected}>{}</option>", e.id, escape(e.title)));
    }
    body.push_str("</select></div>");
    body.push_str(&format!(
        "<div class=\"switch\"><div><div>Custom engine</div><div class=\"hint\">A search address with %s where the words go.</div></div>\
         <input id=\"custom\" style=\"width:280px\" value=\"{}\"></div>",
        escape(&app::custom_engine_template())
    ));

    body.push_str("<div class=\"section\"></div><h2>Tabs</h2>");
    body.push_str(&switch("roomy", "Roomier tabs", "A taller row in the column, easier to hit.", app::roomy_tabs()));

    body.push_str("<div class=\"section\"></div><h2>Appearance</h2>");
    body.push_str("<div class=\"switch\"><div><div>Light, dark, or Windows' own</div></div><select id=\"look\">");
    let look = app::appearance();
    for (value, label) in [("system", "System"), ("light", "Light"), ("dark", "Dark")] {
        let selected = if look == value { " selected" } else { "" };
        body.push_str(&format!("<option value=\"{value}\"{selected}>{label}</option>"));
    }
    body.push_str("</select></div>");

    body.push_str("<div class=\"section\"></div><h2>General</h2>");
    body.push_str(&switch(
        "confirm",
        "Ask before quitting",
        "Ctrl+Q asks before it closes the window and its tabs.",
        app::confirm_quit(),
    ));
    shell("Settings", &body)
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
