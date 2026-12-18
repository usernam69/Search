//! Where you have been, what you kept, and what was open last time: the small
//! files the field finishes addresses from and the session comes back from.

use std::cell::RefCell;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::store;

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as f64).unwrap_or(0.0)
}

/// A list stored either bare or under a key, as older files did.
fn list_in(root: &Value, key: &str) -> Vec<Value> {
    match root {
        Value::Array(items) => items.clone(),
        Value::Object(map) => map.get(key).and_then(Value::as_array).cloned().unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn parse(name: &str) -> Value {
    serde_json::from_str(&store::read_text(name)).unwrap_or(Value::Null)
}

// ---- history ----

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Visit {
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub at: f64,
    #[serde(default = "one")]
    pub visits: i32,
}

fn one() -> i32 {
    1
}

pub mod history {
    use super::*;

    thread_local! {
        static VISITS: RefCell<Option<Vec<Visit>>> = const { RefCell::new(None) };
    }

    fn with<R>(f: impl FnOnce(&mut Vec<Visit>) -> R) -> R {
        VISITS.with(|cell| {
            let mut slot = cell.borrow_mut();
            let visits = slot.get_or_insert_with(|| {
                list_in(&parse("history.json"), "visits")
                    .into_iter()
                    .filter_map(|v| serde_json::from_value::<Visit>(v).ok())
                    .filter(|v| !v.url.is_empty())
                    .collect()
            });
            f(visits)
        })
    }

    /// The list where it is: the field asks on every keystroke, and a copy of
    /// thousands of visits each time is felt.
    pub fn each(f: impl FnOnce(&[Visit])) {
        with(|v| f(v))
    }

    pub fn read() -> Vec<Visit> {
        with(|v| v.clone())
    }

    fn write(visits: &[Visit]) {
        store::write_text("history.json", &serde_json::to_string(visits).unwrap_or_else(|_| "[]".into()));
    }

    /// One visit merged into the list in memory, then written: the newest
    /// first, and a ceiling, because history is for finishing addresses, not
    /// for keeping every page you ever opened.
    pub fn note(url: &str, title: &str) {
        with(|visits| {
            if let Some(v) = visits.iter_mut().find(|v| v.url == url) {
                v.at = now();
                if !title.is_empty() {
                    v.title = title.to_string();
                }
                v.visits += 1;
            } else {
                visits.push(Visit { url: url.to_string(), title: title.to_string(), at: now(), visits: 1 });
            }
            visits.sort_by(|a, b| b.at.total_cmp(&a.at));
            visits.truncate(4000);
            write(visits);
        });
    }

    pub fn clear() {
        with(|visits| {
            visits.clear();
            write(visits);
        });
    }
}

// ---- bookmarks ----

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Bookmark {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(default)]
    pub title: String,
    /// Empty for a folder.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Bookmark>,
}

impl Bookmark {
    pub fn is_folder(&self) -> bool {
        self.url.is_empty()
    }
}

pub mod bookmarks {
    use super::*;

    pub fn read() -> Vec<Bookmark> {
        list_in(&parse("bookmarks.json"), "bookmarks")
            .into_iter()
            .filter_map(|v| serde_json::from_value(v).ok())
            .collect()
    }

    pub fn write(list: &[Bookmark]) {
        store::write_text("bookmarks.json", &serde_json::to_string(list).unwrap_or_else(|_| "[]".into()));
    }

    /// Whether `url` is kept anywhere in the tree.
    pub fn contains(list: &[Bookmark], url: &str) -> bool {
        list.iter().any(|b| b.url == url || contains(&b.children, url))
    }
}

// ---- session ----

/// A tab as it comes back at launch.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SessionTab {
    pub url: String,
    #[serde(default)]
    pub title: String,
    /// The letter a pinned tab shows.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pin: String,
    /// The name you gave the tab, when you gave it one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// A pin's own page, the one it was pinned at.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub home: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub muted: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Session {
    #[serde(default)]
    pub tabs: Vec<SessionTab>,
    #[serde(default)]
    pub active: i64,
}

/// Kept beside the session while Ctrl+Shift+T can still bring a closed tab back.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ClosedTab {
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub index: usize,
}

pub mod session {
    use super::*;

    pub fn read() -> Session {
        let root = parse("session.json");
        let tabs: Vec<SessionTab> = root
            .get("tabs")
            .and_then(Value::as_array)
            .map(|rows| {
                rows.iter()
                    .filter_map(|v| serde_json::from_value::<SessionTab>(v.clone()).ok())
                    .filter(|t| !t.url.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let mut active = root.get("active").and_then(Value::as_i64).unwrap_or(0);
        if active < 0 || active as usize >= tabs.len() {
            active = 0;
        }
        Session { tabs, active }
    }

    /// Asked for on a timer, so the disk is only touched when something has
    /// changed.
    pub fn write(shape: &Session) {
        thread_local!(static LAST: RefCell<String> = const { RefCell::new(String::new()) });
        let text = serde_json::to_string(shape).unwrap_or_default();
        LAST.with(|last| {
            if *last.borrow() != text {
                store::write_text("session.json", &text);
                *last.borrow_mut() = text;
            }
        });
    }

    pub fn read_closed() -> Vec<ClosedTab> {
        list_in(&parse("closed.json"), "closed")
            .into_iter()
            .filter_map(|v| serde_json::from_value::<ClosedTab>(v).ok())
            .filter(|t| !t.url.is_empty())
            .collect()
    }

    pub fn write_closed(closed: &[ClosedTab]) {
        store::write_text("closed.json", &serde_json::to_string(closed).unwrap_or_else(|_| "[]".into()));
    }
}
