//! Where you have been, what you kept, and what was open last time: the small
//! files the field finishes addresses from and the session comes back from.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{address, store};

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

/// A file that will not read is set aside first: the next write would
/// otherwise replace it with nearly nothing.
fn parse(name: &str) -> Value {
    let text = store::read_text(name);
    serde_json::from_str(&text).unwrap_or_else(|_| {
        if !text.trim().is_empty() {
            let _ = std::fs::copy(store::file(name), store::file(&format!("{name}.bad")));
            store::log(&format!("{name} could not be read; a copy is in {name}.bad"));
        }
        Value::Null
    })
}

/// What History keeps: addresses its page can open again.
fn openable(url: &str) -> bool {
    ["http://", "https://", "file:"].iter().any(|p| url.starts_with(p))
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

    const CEILING: usize = 4000;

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
                    .filter(|v| openable(&v.url))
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
        if !openable(url) {
            return;
        }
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
            visits.truncate(CEILING);
            write(visits);
        });
    }

    /// Another browser's visits, newest first, put among these; how many are
    /// new. They fill the room left under the ceiling and push nothing out.
    pub fn merge(found: Vec<Visit>) -> usize {
        with(|visits| {
            let new = join(visits, found);
            write(visits);
            new
        })
    }

    pub(super) fn join(visits: &mut Vec<Visit>, found: Vec<Visit>) -> usize {
        let have: HashSet<String> = visits.iter().map(|v| v.url.clone()).collect();
        let before = visits.len();
        visits.extend(found.into_iter().filter(|v| !have.contains(&v.url)).take(CEILING.saturating_sub(before)));
        let new = visits.len() - before;
        visits.sort_by(|a, b| b.at.total_cmp(&a.at));
        new
    }

    pub fn clear() {
        with(|visits| {
            visits.clear();
            write(visits);
        });
    }

    pub fn forget(url: &str) {
        with(|visits| {
            visits.retain(|v| v.url != url);
            write(visits);
        });
    }

    /// The sites you go to most, each by the page you go to most there.
    pub fn favourites(count: usize) -> Vec<Visit> {
        with(|visits| pick(visits, count))
    }

    pub(super) fn pick(visits: &[Visit], count: usize) -> Vec<Visit> {
        let mut sites: HashMap<String, (i64, &Visit)> = HashMap::new();
        for v in visits.iter().filter(|v| v.url.starts_with("http")) {
            let site = sites.entry(address::without_www(&address::host(&v.url))).or_insert((0, v));
            site.0 += v.visits as i64;
            // As often visited, the shorter address is the nearer to the front page.
            if (v.visits, site.1.url.len()) > (site.1.visits, v.url.len()) {
                site.1 = v;
            }
        }
        let mut sites: Vec<_> = sites.into_values().collect();
        sites.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.at.total_cmp(&a.1.at)));
        sites.into_iter().take(count).map(|(_, v)| v.clone()).collect()
    }
}

// ---- downloads ----

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Progress {
    Going,
    Done,
    Stopped,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Download {
    pub id: u64,
    pub path: String,
    pub url: String,
    pub progress: Progress,
}

pub mod downloads {
    use super::*;

    thread_local! {
        static LIST: RefCell<Option<Vec<Download>>> = const { RefCell::new(None) };
    }

    /// What the file says, at launch: nothing is still going from last time.
    pub(super) fn load(root: &Value) -> Vec<Download> {
        let mut list: Vec<Download> = list_in(root, "downloads").into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect();
        for d in list.iter_mut().filter(|d| d.progress == Progress::Going) {
            d.progress = Progress::Stopped;
        }
        list
    }

    fn with<R>(f: impl FnOnce(&mut Vec<Download>) -> R) -> R {
        LIST.with(|cell| f(cell.borrow_mut().get_or_insert_with(|| load(&parse("downloads.json")))))
    }

    fn write(list: &[Download]) {
        store::write_text("downloads.json", &serde_json::to_string(list).unwrap_or_else(|_| "[]".into()));
    }

    /// The newest first.
    pub fn read() -> Vec<Download> {
        with(|list| list.clone())
    }

    pub fn start(path: String, url: String) -> u64 {
        with(|list| {
            let id = list.iter().map(|d| d.id).max().unwrap_or(0) + 1;
            list.insert(0, Download { id, path, url, progress: Progress::Going });
            list.truncate(200);
            write(list);
            id
        })
    }

    pub fn update(id: u64, progress: Progress) {
        with(|list| {
            if let Some(d) = list.iter_mut().find(|d| d.id == id) {
                d.progress = progress;
                write(list);
            }
        });
    }

    /// Empties the list, but for what is still going. The files stay.
    pub fn clear() {
        with(|list| {
            list.retain(|d| d.progress == Progress::Going);
            write(list);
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

    thread_local! {
        /// The list as it was before the last removal, to put back.
        static BEFORE: RefCell<Option<(Instant, Vec<Bookmark>)>> = const { RefCell::new(None) };
    }

    pub fn write(list: &[Bookmark]) {
        BEFORE.with(|b| b.borrow_mut().take());
        store::write_text("bookmarks.json", &serde_json::to_string(list).unwrap_or_else(|_| "[]".into()));
    }

    /// Whether a removal is recent enough to offer to undo.
    pub fn can_undo() -> bool {
        BEFORE.with(|b| b.borrow().as_ref().is_some_and(|(at, _)| at.elapsed().as_secs() < 120))
    }

    pub fn undo() {
        if let Some((_, list)) = BEFORE.with(|b| b.borrow_mut().take()) {
            write(&list);
        }
    }

    fn write_shorter(before: Vec<Bookmark>, after: &[Bookmark]) {
        write(after);
        BEFORE.with(|b| *b.borrow_mut() = Some((Instant::now(), before)));
    }

    /// The list a bookmark is in and its place there: "2.0" is the first
    /// thing in the third folder.
    pub(super) fn find<'a>(list: &'a mut Vec<Bookmark>, place: &str) -> Option<(&'a mut Vec<Bookmark>, usize)> {
        let (first, rest) = place.split_once('.').map_or((place, None), |(a, b)| (a, Some(b)));
        let i = first.parse().ok().filter(|i: &usize| *i < list.len())?;
        match rest {
            Some(rest) => find(&mut list[i].children, rest),
            None => Some((list, i)),
        }
    }

    pub fn remove(place: &str) {
        let mut list = read();
        let before = list.clone();
        if let Some((within, i)) = find(&mut list, place) {
            within.remove(i);
            write_shorter(before, &list);
        }
    }

    pub fn rename(place: &str, title: &str) {
        let mut list = read();
        if let Some((within, i)) = find(&mut list, place) {
            within[i].title = title.to_string();
            write(&list);
        }
    }

    /// Takes `url` out wherever it is kept.
    pub fn remove_url(url: &str) {
        fn without(list: &[Bookmark], url: &str) -> Vec<Bookmark> {
            list.iter().filter(|b| b.url != url).map(|b| Bookmark { children: without(&b.children, url), ..b.clone() }).collect()
        }
        let list = read();
        let after = without(&list, url);
        write_shorter(list, &after);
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
    /// Which workspace it is in; 0 is Home.
    #[serde(default)]
    pub space: u8,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imported_history_pushes_nothing_out() {
        let visit = |url: String, at: f64| Visit { url, title: String::new(), at, visits: 1 };
        let mut mine = vec![visit("https://mine/".into(), 1.0)];
        let found: Vec<Visit> = (0..4000).map(|i| visit(format!("https://new/{i}"), 9000.0 - i as f64)).collect();
        assert_eq!(history::join(&mut mine, found.clone()), 3999);
        assert_eq!((mine.len(), mine[3999].url.as_str()), (4000, "https://mine/"));
        assert_eq!(history::join(&mut mine, found), 0);
    }

    #[test]
    fn favourites_are_one_page_for_each_site() {
        let visit = |url: &str, visits, at| Visit { url: url.into(), title: String::new(), at, visits };
        let seen = [
            visit("https://a.com/longer", 2, 1.0),
            visit("https://www.a.com/", 2, 2.0),
            visit("https://b.com/", 3, 3.0),
            visit("file:///c:/x", 99, 4.0),
        ];
        let urls: Vec<String> = history::pick(&seen, 5).into_iter().map(|v| v.url).collect();
        assert_eq!(urls, ["https://www.a.com/", "https://b.com/"]);
        assert_eq!(history::pick(&seen, 1).len(), 1);
    }

    #[test]
    fn bookmarks_are_found_by_place() {
        let kept = |title: &str, children| Bookmark { title: title.into(), children, ..Default::default() };
        let mut list = vec![kept("a", vec![]), kept("folder", vec![kept("b", vec![]), kept("c", vec![])])];
        let (within, i) = bookmarks::find(&mut list, "1.1").unwrap();
        assert_eq!(within[i].title, "c");
        assert!(bookmarks::find(&mut list, "1.2").is_none());
        assert!(bookmarks::find(&mut list, "x").is_none());
    }

    #[test]
    fn downloads_left_going_come_back_stopped() {
        let file = r#"[{"id":2,"path":"C:\\a.zip","url":"https://a.b/a.zip","progress":"Going"},
            {"id":1,"path":"C:\\b.zip","url":"https://a.b/b.zip","progress":"Done"}, {"broken":true}]"#;
        let list = downloads::load(&serde_json::from_str(file).unwrap());
        assert_eq!(list.iter().map(|d| (d.id, d.progress)).collect::<Vec<_>>(), [(2, Progress::Stopped), (1, Progress::Done)]);
    }
}
