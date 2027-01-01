//! What you type has to be a place. This either hands back a URL or hands back
//! nothing — and nothing is worth saying out loud, because the alternative is a
//! browser that silently does something else with your keystrokes.
//!
//! The rules: what counts as a host, when https is put in front and when http
//! is (this machine, the local network), what an email address is not, and how
//! an address is shown back to you for editing.

/// Schemes the window can show itself. Anything else typed with a scheme —
/// mailto:, a custom app link — is somebody else's job and is refused here
/// rather than opening a blank tab.
pub fn ours(scheme: &str) -> bool {
    matches!(scheme, "http" | "https" | "file" | "about" | "data" | "search")
}

fn all_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit())
}

/// The private ranges, where Docker and many offices put their machines. Four
/// numbers and nothing more: 10.io is a website, not 10.0.0.0/8.
pub fn private_range(host: &str) -> bool {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() != 4 {
        return false;
    }
    let mut octets = [0u32; 4];
    for (i, p) in parts.iter().enumerate() {
        if !all_digits(p) || p.len() > 3 {
            return false;
        }
        let Ok(v) = p.parse::<u32>() else { return false };
        if v > 255 {
            return false;
        }
        octets[i] = v;
    }
    octets[0] == 10 || (octets[0] == 192 && octets[1] == 168) || (octets[0] == 172 && (16..=31).contains(&octets[1]))
}

/// A host is a name with a dot in it ending in letters, four numbers, or
/// localhost. "hello world" is not a website, and neither is "todo".
pub fn looks_like_host(host: &str) -> bool {
    if host == "localhost" {
        return true;
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() == 4
        && labels.iter().all(|n| all_digits(n) && n.len() <= 3 && n.parse::<u32>().is_ok_and(|v| v <= 255))
    {
        return true;
    }
    if labels.len() < 2 {
        return false;
    }
    for label in &labels {
        if label.is_empty() || label.starts_with('-') || label.ends_with('-') {
            return false;
        }
        if !label.chars().all(|c| c.is_alphanumeric() || c == '-') {
            return false;
        }
    }
    // The last label carries the weight: a dotted thing ending in letters is a
    // domain, a dotted thing ending in digits is a version number.
    let tld = labels[labels.len() - 1];
    tld.chars().count() >= 2 && tld.chars().all(char::is_alphabetic)
}

/// The place `typed` means, or nothing. Only what is typed and committed comes
/// here; suggestions and dropped text never do.
pub fn url(typed: &str) -> Option<String> {
    let text = typed.trim();
    if text.is_empty() || text.contains(char::is_whitespace) {
        return None;
    }
    // Written with a scheme, it is taken at its word.
    if let Some(at) = text.find("://") {
        let scheme = text[..at].to_lowercase();
        return ours(&scheme).then(|| text.to_string());
    }
    let low = text.to_lowercase();
    if low.starts_with("about:") || low.starts_with("data:") {
        return Some(text.to_string());
    }
    // Everything else has to look like a host before it gets a scheme.
    let head = &text[..text.find(['/', '?', '#']).unwrap_or(text.len())];
    if head.contains('@') {
        return None; // an email address
    }
    // This PC by its IPv6 address, [::1]:3000, is a place too.
    if head.starts_with("[::1]") {
        return Some(format!("http://{text}"));
    }
    let host_part = head[..head.find(':').unwrap_or(head.len())].to_lowercase();
    if !looks_like_host(&host_part) {
        return None;
    }
    // A local server almost never has a certificate, so https there is a
    // connection failure rather than a page. The same goes for a device on the
    // network by its name, printer.local or homeassistant.local.
    let local = host_part == "localhost"
        || (host_part.len() > 10 && host_part.ends_with(".localhost"))
        || (host_part.len() > 6 && host_part.ends_with(".local"))
        || host_part == "127.0.0.1"
        || host_part == "0.0.0.0"
        || private_range(&host_part);
    Some(format!("{}{text}", if local { "http://" } else { "https://" }))
}

/// Dev servers say they are listening on 0.0.0.0 — every address this PC has —
/// and print that as the address to open. It is opened as localhost.
pub fn reachable(u: &str) -> Option<String> {
    if host(u) != "0.0.0.0" {
        return None;
    }
    let scheme = u[..u.find(':')?].to_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    Some(u.replacen("0.0.0.0", "localhost", 1))
}

/// The host of an address, for the site card and Shield's per-site switch.
pub fn host(u: &str) -> String {
    let Some(at) = u.find("://") else { return String::new() };
    let mut rest = &u[at + 3..];
    if let Some(r) = rest.strip_prefix("//") {
        rest = r;
    }
    rest = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    if let Some(user) = rest.rfind('@') {
        rest = &rest[user + 1..];
    }
    if rest.starts_with('[') {
        if let Some(close) = rest.find(']') {
            return rest[..=close].to_string();
        }
    }
    rest[..rest.find(':').unwrap_or(rest.len())].to_lowercase()
}

/// A page's address as the field shows it for editing: something that, sent
/// as it is, goes back to the same page.
pub fn editable(page: &str) -> String {
    let Some(at) = page.find("://") else { return page.to_string() };
    let short = &page[at + 3..];
    let mut candidates = vec![short.to_string()];
    // A bare "/" is left off only when nothing follows it.
    let bare_root = short.ends_with('/') && !short.contains('?') && !short.contains('#') && format!("{}/", host(page)) == short;
    if bare_root {
        candidates.insert(0, short[..short.len() - 1].to_string());
    }
    for candidate in candidates {
        if let Some(back) = url(&candidate) {
            if back == page || format!("{back}/") == page {
                return candidate;
            }
        }
    }
    page.to_string()
}

/// An address as a row shows it: without a leading www.
pub fn without_www(a: &str) -> String {
    if a.len() > 4 && a.get(..4).is_some_and(|head| head.eq_ignore_ascii_case("www.")) {
        a[4..].to_string()
    } else {
        a.to_string()
    }
}

/// What a tab says before the page has told us its title: the address, with
/// the parts nobody reads taken off.
pub fn pretty(u: &str) -> String {
    let mut h = host(u);
    if h.is_empty() {
        return u.to_string();
    }
    if h.len() > 4 && h.starts_with("www.") {
        h = h[4..].to_string();
    }
    let rest = u.find("://").map(|at| &u[at + 3..]).unwrap_or("");
    let rest = rest.find(['/', '?', '#']).map(|cut| &rest[cut..]).unwrap_or("");
    if rest.is_empty() || rest == "/" {
        h
    } else {
        format!("{h}{rest}")
    }
}

/// Whether the text is shaped like a Windows path: a drive letter, a UNC path,
/// or a path with forward slashes. A word with a dot in it is a host.
pub fn pathish(text: &str) -> bool {
    let b = text.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
        || text.starts_with("\\\\")
        || text.starts_with("//")
}

/// A Windows path typed into the field, when the file is there. This touches
/// the disk (or the network, for a UNC path), so it is only asked on Return.
pub fn file_from(typed: &str) -> Option<String> {
    let text = typed.trim();
    if !pathish(text) {
        return None;
    }
    std::fs::metadata(text).ok().map(|_| text.to_string())
}

/// A file: address for a path on this PC.
pub fn file_url(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let path = path.replace('\\', "/");
    // A UNC path keeps its server as the host: file://server/share.
    let unc = path.starts_with("//");
    let mut out = String::from(if unc { "file://" } else { "file:///" });
    for &c in path.trim_start_matches('/').as_bytes() {
        if c.is_ascii_alphanumeric() || matches!(c, b'/' | b':' | b'-' | b'_' | b'.' | b'~') {
            out.push(c as char);
        } else {
            out.push_str(&format!("%{c:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places() {
        assert_eq!(url("example.com").as_deref(), Some("https://example.com"));
        assert_eq!(url("localhost:3000").as_deref(), Some("http://localhost:3000"));
        assert_eq!(url("192.168.1.4/admin").as_deref(), Some("http://192.168.1.4/admin"));
        assert_eq!(url("printer.local").as_deref(), Some("http://printer.local"));
        assert_eq!(url("hello world"), None);
        assert_eq!(url("todo"), None);
        assert_eq!(url("me@example.com"), None);
        assert_eq!(url("mailto://x"), None);
        assert_eq!(url("1.2.3"), None);
    }

    #[test]
    fn editing() {
        assert_eq!(editable("https://example.com/"), "example.com");
        assert_eq!(editable("https://example.com/a?b"), "example.com/a?b");
        assert_eq!(editable("http://example.com/"), "http://example.com/");
        assert_eq!(pretty("https://www.example.com/"), "example.com");
        assert_eq!(without_www("日本.jp"), "日本.jp");
        assert_eq!(without_www("WWW.a.com"), "a.com");
        assert_eq!(host("https://user@Example.com:8080/x"), "example.com");
        assert_eq!(reachable("http://0.0.0.0:5173/").as_deref(), Some("http://localhost:5173/"));
    }

    #[test]
    fn files() {
        assert_eq!(file_url("C:\\My Files\\a#b.txt"), "file:///C:/My%20Files/a%23b.txt");
        assert!(pathish("\\\\server\\share"));
        assert!(!pathish("example.com"));
    }
}
