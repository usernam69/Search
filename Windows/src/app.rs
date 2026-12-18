//! What every window shares: the search engines, the settings the Settings
//! page reads and writes, and what a line typed in the field means.

use crate::{address, internal, shield, store, window};

pub struct Engine {
    pub id: &'static str,
    pub title: &'static str,
    /// `%s` where the words go.
    pub url: &'static str,
}

pub const ENGINES: &[Engine] = &[
    Engine { id: "google", title: "Google", url: "https://www.google.com/search?q=%s" },
    Engine { id: "duckduckgo", title: "DuckDuckGo", url: "https://duckduckgo.com/?q=%s" },
    Engine { id: "bing", title: "Bing", url: "https://www.bing.com/search?q=%s" },
    Engine { id: "ecosia", title: "Ecosia", url: "https://www.ecosia.org/search?q=%s" },
    Engine { id: "startpage", title: "Startpage", url: "https://www.startpage.com/sp/search?query=%s" },
    Engine { id: "kagi", title: "Kagi", url: "https://kagi.com/search?q=%s" },
    Engine { id: "brave", title: "Brave Search", url: "https://search.brave.com/search?q=%s" },
    Engine { id: "qwant", title: "Qwant", url: "https://www.qwant.com/?q=%s" },
    Engine { id: "custom", title: "Custom", url: "" },
];

pub fn current_engine() -> &'static Engine {
    let id = engine_id();
    ENGINES.iter().find(|e| e.id == id).unwrap_or(&ENGINES[0])
}

// ---- settings ----

pub fn engine_id() -> String {
    store::setting("search.engine").unwrap_or_else(|| "google".into())
}
pub fn set_engine_id(id: &str) {
    if ENGINES.iter().any(|e| e.id == id) {
        store::set_setting("search.engine", id);
    }
}
pub fn custom_engine_template() -> String {
    store::setting("search.custom").unwrap_or_default()
}
pub fn set_custom_engine_template(text: &str) {
    store::set_setting("search.custom", text.trim());
}

pub fn shield_on() -> bool {
    shield::enabled()
}
pub fn set_shield_on(on: bool) {
    shield::set_enabled(on);
    window::each(|w| w.reload_shield());
}

pub fn glass() -> bool {
    store::setting_bool("appearance.glass", false)
}
pub fn set_glass(on: bool) {
    store::set_bool("appearance.glass", on);
    window::each(|w| w.apply_theme_now());
}

pub fn roomy_tabs() -> bool {
    store::setting_bool("sidebar.roomy", false)
}
pub fn set_roomy_tabs(on: bool) {
    store::set_bool("sidebar.roomy", on);
    window::each(|w| w.relayout());
}

/// "system", "light" or "dark".
pub fn appearance() -> String {
    match store::setting("appearance").as_deref() {
        Some("light") => "light".into(),
        Some("dark") => "dark".into(),
        _ => "system".into(),
    }
}
pub fn set_appearance(look: &str) {
    let look = match look {
        "light" | "dark" => look,
        _ => "system",
    };
    store::set_setting("appearance", look);
    window::each(|w| w.apply_theme_now());
}

pub fn confirm_quit() -> bool {
    store::setting_bool("general.confirmQuit", false)
}
pub fn set_confirm_quit(on: bool) {
    store::set_bool("general.confirmQuit", on);
}

pub fn show_url() -> bool {
    store::setting_bool("address.show", true)
}
pub fn set_show_url(on: bool) {
    store::set_bool("address.show", on);
    window::each(|w| w.sync_url_bar());
}

// ---- the field's one job ----

/// The unreserved set goes as it is; everything else as UTF-8 bytes, %XX each.
pub fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for &b in text.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `%XX` sequences back to text; anything malformed is kept as it is.
pub fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The engine's address for `words`.
pub fn search_url(words: &str) -> String {
    let engine = current_engine();
    let mut template = engine.url.to_string();
    if engine.id == "custom" {
        template = custom_engine_template();
        if template.is_empty() || !template.contains("%s") {
            template = ENGINES[0].url.to_string();
        }
        if !template.contains("://") {
            template = format!("https://{template}");
        }
    }
    match template.find("%s") {
        Some(at) => format!("{}{}{}", &template[..at], percent_encode(words), &template[at + 2..]),
        None => template,
    }
}

/// The address `typed` means: one of the app's pages, a file on this PC, a
/// place, or words to search. Empty for nothing typed.
pub fn resolve(typed: &str) -> String {
    let text = typed.trim();
    if text.is_empty() {
        return String::new();
    }
    let low = text.to_lowercase();
    for page in ["settings", "history", "bookmarks", "downloads"] {
        if low == page || low == format!("search://{page}") {
            return internal::url(page);
        }
    }
    if low.starts_with("search://") {
        return internal::url(&internal::path(text));
    }
    if let Some(path) = address::file_from(text) {
        return address::file_url(&path);
    }
    if let Some(url) = address::url(text) {
        return address::reachable(&url).unwrap_or(url);
    }
    search_url(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoding() {
        assert_eq!(percent_encode("a b/ü"), "a%20b%2F%C3%BC");
        assert_eq!(percent_decode("a%20b%2F%C3%BC"), "a b/ü");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz%4"), "%zz%4");
    }
}
