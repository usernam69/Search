//! Bookmarks and history brought over from another browser on this PC. Every
//! browser built on Chromium keeps them the same way: `Bookmarks` is JSON,
//! `History` is a SQLite database, one of each per profile. Only read, never
//! written; nothing leaves the PC.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use serde_json::Value;

use crate::data::{bookmarks, history, Bookmark, Visit};
use crate::store;

/// Each browser, and its data under %LOCALAPPDATA%.
const BROWSERS: &[(&str, &str)] = &[
    ("Chrome", "Google\\Chrome\\User Data"),
    ("Edge", "Microsoft\\Edge\\User Data"),
    ("Helium", "imput\\Helium\\User Data"),
];

pub struct Source {
    /// "Chrome", or "Chrome, Work" when it has several profiles.
    pub name: String,
    folder: PathBuf,
}

/// Every profile on this PC with something to bring over.
pub fn sources() -> Vec<Source> {
    let Some(base) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) else { return Vec::new() };
    let mut out = Vec::new();
    for (browser, data) in BROWSERS {
        let data = base.join(data);
        let Ok(entries) = std::fs::read_dir(&data) else { continue };
        let mut folders: Vec<PathBuf> =
            entries.flatten().map(|e| e.path()).filter(|p| p.join("Bookmarks").is_file() || p.join("History").is_file()).collect();
        folders.sort();
        let state = json(&data.join("Local State")).unwrap_or(Value::Null);
        let several = folders.len() > 1;
        for folder in folders {
            let id = folder.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let profile = state["profile"]["info_cache"][&id]["name"].as_str().unwrap_or(&id);
            let name = if several { format!("{browser}, {profile}") } else { browser.to_string() };
            out.push(Source { name, folder });
        }
    }
    out
}

/// Brings `source` over and says how it went. What is already here stays as
/// it is, so doing it twice adds nothing twice.
pub fn run(source: &Source) -> String {
    let kept = match read_bookmarks(&source.folder.join("Bookmarks")) {
        Ok(found) => {
            let mut list = bookmarks::read();
            let (new, count) = missing(found, &list);
            if count > 0 {
                let title = format!("From {}", source.name);
                match list.iter_mut().find(|b| b.is_folder() && b.title == title) {
                    Some(folder) => folder.children.extend(new),
                    None => list.push(Bookmark { title, children: new, ..Default::default() }),
                }
                bookmarks::write(&list);
            }
            format!("Bookmarks: {count} added.")
        }
        Err(e) => format!("Bookmarks could not be read: {e}"),
    };
    let been = match read_history(&source.folder.join("History")) {
        Ok(found) => format!("History: {} added.", history::merge(found)),
        Err(e) => format!("History could not be read: {e}"),
    };
    format!("From {}\n\n{kept}\n{been}", source.name)
}

fn json(path: &Path) -> Result<Value, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

fn read_bookmarks(path: &Path) -> Result<Vec<Bookmark>, String> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    Ok(tree(&json(path)?))
}

/// The bookmarks bar's own rows first, then the other roots as folders.
fn tree(root: &Value) -> Vec<Bookmark> {
    fn node(v: &Value) -> Option<Bookmark> {
        let title = v["name"].as_str().unwrap_or_default().to_string();
        if let Some(children) = v["children"].as_array() {
            return Some(Bookmark { title, children: children.iter().filter_map(node).collect(), ..Default::default() });
        }
        let url = v["url"].as_str().filter(|u| is_page(u))?.to_string();
        Some(Bookmark { title, url, ..Default::default() })
    }
    let mut out = node(&root["roots"]["bookmark_bar"]).map(|b| b.children).unwrap_or_default();
    out.extend(["other", "synced"].iter().filter_map(|r| node(&root["roots"][r])).filter(Bookmark::is_folder));
    out
}

fn is_page(url: &str) -> bool {
    ["http://", "https://", "file:"].iter().any(|p| url.starts_with(p))
}

/// `found` without what `have` already keeps and the folders that leaves
/// empty, and how many bookmarks that is.
fn missing(found: Vec<Bookmark>, have: &[Bookmark]) -> (Vec<Bookmark>, usize) {
    let (mut out, mut count) = (Vec::new(), 0);
    for mut b in found {
        if b.is_folder() {
            let (children, n) = missing(b.children, have);
            if n > 0 {
                b.children = children;
                out.push(b);
                count += n;
            }
        } else if !bookmarks::contains(have, &b.url) {
            out.push(b);
            count += 1;
        }
    }
    (out, count)
}

// ---- history ----

// The SQLite that is part of Windows 10 and later.
#[link(name = "winsqlite3", kind = "raw-dylib")]
extern "system" {
    fn sqlite3_open_v2(file: *const c_char, db: *mut *mut c_void, flags: c_int, vfs: *const c_char) -> c_int;
    fn sqlite3_prepare_v2(db: *mut c_void, sql: *const c_char, len: c_int, statement: *mut *mut c_void, tail: *mut *const c_char) -> c_int;
    fn sqlite3_step(statement: *mut c_void) -> c_int;
    fn sqlite3_column_text(statement: *mut c_void, column: c_int) -> *const c_char;
    fn sqlite3_column_int64(statement: *mut c_void, column: c_int) -> i64;
    fn sqlite3_finalize(statement: *mut c_void) -> c_int;
    fn sqlite3_close(db: *mut c_void) -> c_int;
}
const SQLITE_OPEN_READONLY: c_int = 1;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;

fn read_history(path: &Path) -> Result<Vec<Visit>, String> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    // The browser holds its own file locked while it runs: a copy is read.
    let copy = store::file("import.db");
    let result = std::fs::copy(path, &copy).map_err(|e| e.to_string()).and_then(|_| visits(&copy));
    let _ = std::fs::remove_file(&copy);
    result
}

fn visits(path: &Path) -> Result<Vec<Visit>, String> {
    let file = CString::new(path.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
    let sql = c"SELECT url, title, visit_count, last_visit_time FROM urls WHERE hidden = 0 AND last_visit_time > 0 ORDER BY last_visit_time DESC LIMIT 4000";
    let mut out = Vec::new();
    unsafe {
        let (mut db, mut statement) = (null_mut(), null_mut());
        let mut status = sqlite3_open_v2(file.as_ptr(), &mut db, SQLITE_OPEN_READONLY, std::ptr::null());
        if status == 0 {
            status = sqlite3_prepare_v2(db, sql.as_ptr(), -1, &mut statement, null_mut());
        }
        if status == 0 {
            let text = |column| {
                let p = sqlite3_column_text(statement, column);
                if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
            };
            loop {
                status = sqlite3_step(statement);
                if status != SQLITE_ROW {
                    break;
                }
                let url = text(0);
                if is_page(&url) {
                    out.push(Visit {
                        url,
                        title: text(1),
                        at: unix(sqlite3_column_int64(statement, 3)),
                        visits: sqlite3_column_int64(statement, 2).clamp(1, i32::MAX as i64) as i32,
                    });
                }
            }
        }
        sqlite3_finalize(statement);
        sqlite3_close(db);
        if status != SQLITE_DONE { Err(format!("the database gave error {status}")) } else { Ok(out) }
    }
}

/// Chromium counts microseconds from 1601; Search, seconds from 1970.
fn unix(chromium: i64) -> f64 {
    (chromium / 1_000_000 - 11_644_473_600) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_is_missing() {
        let file = r#"{"roots":{"bookmark_bar":{"name":"Bar","children":[
            {"name":"A","url":"https://a.b/"},{"name":"Script","url":"javascript:alert(1)"},
            {"name":"Folder","children":[{"name":"C","url":"https://c.d/"}]},
            {"name":"Known","children":[{"name":"E","url":"https://e.f/"}]}]},
            "other":{"name":"Other","children":[]}}}"#;
        let have = [Bookmark { url: "https://e.f/".into(), ..Default::default() }];
        let (new, count) = missing(tree(&serde_json::from_str(file).unwrap()), &have);
        assert_eq!(count, 2);
        assert_eq!(new.iter().map(|b| b.title.as_str()).collect::<Vec<_>>(), ["A", "Folder"]);
        assert_eq!(missing(new.clone(), &new).1, 0);
    }

    #[test]
    fn time() {
        assert_eq!(unix(13_344_473_600_000_000), 1_700_000_000.0);
    }
}
