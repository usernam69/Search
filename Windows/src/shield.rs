//! The ad blocker. No settings, no counter, no shield icon going green — it is
//! simply true that the page is lighter.
//!
//! It is enforced at the network level, before anything is rendered: CEF's
//! resource-request hook cancels a request before it leaves the browser, and a
//! stylesheet goes into each page so the empty boxes an ad leaves never draw.
//!
//! The state is read from CEF's IO thread as well as the UI thread, so it
//! lives behind a lock.

use std::collections::BTreeSet;
use std::sync::{Mutex, OnceLock};

use crate::{address, store};

/// Third parties whose only job is to watch or to sell. First-party requests
/// are untouched: a site's own scripts are the site.
const UNWANTED: &[&str] = &[
    "doubleclick.net", "googlesyndication.com", "googleadservices.com",
    "googletagservices.com", "google-analytics.com", "googletagmanager.com",
    "adservice.google.com", "amazon-adsystem.com", "adnxs.com", "adsrvr.org",
    "criteo.com", "criteo.net", "taboola.com", "outbrain.com",
    "rubiconproject.com", "pubmatic.com", "openx.net", "casalemedia.com",
    "smartadserver.com", "sharethrough.com", "indexww.com", "bidswitch.net",
    "33across.com", "teads.tv", "moatads.com", "adroll.com",
    "scorecardresearch.com", "quantserve.com", "chartbeat.com",
    "hotjar.com", "mouseflow.com", "fullstory.com", "clarity.ms",
    "mixpanel.com", "amplitude.com", "segment.com", "segment.io",
    "branch.io", "appsflyer.com", "adjust.com", "analytics.tiktok.com",
    "connect.facebook.net", "ads-twitter.com", "analytics.twitter.com",
];

/// The few slots that are reliably an advertisement and nothing else. Kept
/// deliberately short — a generous cosmetic list is how a blocker starts
/// eating the page it was meant to clean.
const SLOTS: &str = ".adsbygoogle, ins.adsbygoogle, [id^=\"google_ads_\"], [id^=\"div-gpt-ad\"], \
[id^=\"taboola-\"], #taboola-below-article, iframe[src*=\"doubleclick.net\"], \
iframe[src*=\"googlesyndication\"], iframe[src*=\"amazon-adsystem\"], \
.ad-slot, .ad-slot-container, .top-banner-ad-container, .ad-leaderboard, \
.ad-billboard, .ad-giga, .ad-mpu, .ad-mrec, .ad-unit, .adunit, .adslot, \
.dfp-ad, .gpt-ad, .w_ad";

/// Slots with names too plain, or too much a site's own, to hide everywhere —
/// AS and El País call theirs just `.ad` — hidden only on the sites EasyList's
/// own site rules hide them on.
const SLOTS_BY_SITE: &[(&str, &str)] = &[
    ("as.com", ".ad"),
    ("elpais.com", ".ad"),
    ("theguardian.com", ".top-fronts-banner-ad-container"),
    ("independent.co.uk", "#billboard-wrapper"),
    ("the-independent.com", "#billboard-wrapper"),
    ("cnn.com", ".ad-slot-header__wrapper"),
];

const YOUTUBE: &[&str] = &[
    "youtube.com", "www.youtube.com", "m.youtube.com", "music.youtube.com",
    "youtube-nocookie.com", "www.youtube-nocookie.com",
];

struct State {
    enabled: bool,
    /// Sites it is off for — the ones it broke.
    paused: BTreeSet<String>,
}

fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| {
        // One host a line: the smallest file that is also readable by hand.
        let paused = store::read_text("shield-paused.json")
            .lines()
            .map(|l| l.trim().to_lowercase())
            .filter(|l| !l.is_empty())
            .collect();
        Mutex::new(State { enabled: store::setting_bool("shield.on", true), paused })
    })
}

fn lock() -> std::sync::MutexGuard<'static, State> {
    state().lock().unwrap_or_else(|e| e.into_inner())
}

pub fn enabled() -> bool {
    lock().enabled
}

pub fn set_enabled(on: bool) {
    lock().enabled = on;
    store::set_bool("shield.on", on);
}

pub fn paused_on(host: &str) -> bool {
    !host.is_empty() && lock().paused.contains(&host.to_lowercase())
}

pub fn paused_hosts() -> Vec<String> {
    lock().paused.iter().cloned().collect()
}

pub fn pause(host: &str, off: bool) {
    if host.is_empty() {
        return;
    }
    let text = {
        let mut s = lock();
        if off {
            s.paused.insert(host.to_lowercase());
        } else {
            s.paused.remove(&host.to_lowercase());
        }
        s.paused.iter().map(|h| format!("{h}\n")).collect::<String>()
    };
    store::write_text("shield-paused.json", &text);
}

/// Whether `host` is `domain` or a subdomain of it. An ad network's own CDN
/// is the ad network.
fn under(host: &str, domain: &str) -> bool {
    if domain.is_empty() {
        return false;
    }
    host == domain || (host.len() > domain.len() && host.ends_with(domain) && host.as_bytes()[host.len() - domain.len() - 1] == b'.')
}

fn active_for(page_host: &str) -> bool {
    let s = lock();
    s.enabled && !(!page_host.is_empty() && s.paused.contains(&page_host.to_lowercase()))
}

/// Whether a request to `url` from a page on `page_host` is one to stop.
/// Third-party ad and tracker hosts only: a site's own scripts are the site.
pub fn should_block(url: &str, page_host: &str) -> bool {
    if !active_for(page_host) {
        return false;
    }
    let scheme = url.split(':').next().unwrap_or("").to_lowercase();
    if scheme != "http" && scheme != "https" {
        return false;
    }
    let host = address::host(url);
    if host.is_empty() {
        return false;
    }
    // First party: the page's own host, or anything it shares a name with.
    if under(&host, page_host) || under(page_host, &host) {
        return false;
    }
    UNWANTED.iter().any(|domain| under(&host, domain))
}

pub fn is_youtube(host: &str) -> bool {
    YOUTUBE.contains(&host)
}

/// The stylesheet that hides the slots, for a page on `page_host`.
pub fn style_for(page_host: &str) -> String {
    if !active_for(page_host) {
        return String::new();
    }
    let mut css = format!("{SLOTS} {{ display: none !important; }}\n");
    for (site, selector) in SLOTS_BY_SITE {
        if under(page_host, site) {
            css.push_str(&format!("{selector} {{ display: none !important; }}\n"));
        }
    }
    css
}

/// YouTube's own ads, taken out of the player's data before it reads it. Only
/// on YouTube's hosts, and only while Shield is on and not paused there.
pub fn youtube_script(page_host: &str) -> String {
    if !active_for(page_host) || !is_youtube(page_host) {
        return String::new();
    }
    format!("{YOUTUBE_PAGE}\n{YOUTUBE_SKIPPER}")
}

/// YouTube announces its ads in the player's own data, so the ad schedule is
/// taken out of that data before the player reads it. Nothing else is
/// touched; an answer of any other shape is handed on as it came.
const YOUTUBE_PAGE: &str = r#"
(function () {
  'use strict';
  var hosts = ['youtube.com','www.youtube.com','m.youtube.com','music.youtube.com','youtube-nocookie.com','www.youtube-nocookie.com'];
  if (hosts.indexOf(location.hostname) < 0) return;
  var apply = Reflect.apply, owns = Object.prototype.hasOwnProperty,
      define = Object.defineProperty, isArray = Array.isArray;
  var ads = ['adPlacements', 'adSlots', 'playerAds', 'adBreakHeartbeatParams'];
  var marks = ['responseContext', 'playabilityStatus', 'streamingData', 'videoDetails'];
  function plain(o) { return o !== null && typeof o === 'object' && !isArray(o); }
  function youtubes(o) {
    for (var i = 0; i < marks.length; i++) if (apply(owns, o, [marks[i]])) return true;
    return false;
  }
  function strip(o) {
    if (!plain(o) || !youtubes(o)) return;
    for (var i = 0; i < ads.length; i++) if (apply(owns, o, [ads[i]])) delete o[ads[i]];
  }
  function one(o) {
    if (!plain(o)) return;
    strip(o);
    if (apply(owns, o, ['playerResponse'])) strip(o.playerResponse);
  }
  function prune(value) {
    try {
      if (isArray(value)) {
        for (var i = 0; i < value.length && i < 8; i++) one(value[i]);
      } else {
        one(value);
      }
    } catch (e) {}
    return value;
  }
  try {
    var parse = JSON.parse;
    if (typeof parse === 'function') {
      define(JSON, 'parse', {
        value: ({ parse(text, reviver) { return prune(apply(parse, JSON, arguments)); } }).parse,
        writable: true, enumerable: false, configurable: true
      });
    }
  } catch (e) {}
  try {
    var json = typeof Response === 'function' && Response.prototype.json;
    var then = Promise.prototype.then;
    if (typeof json === 'function') {
      define(Response.prototype, 'json', {
        value: ({ json() { return apply(then, apply(json, this, []), [prune]); } }).json,
        writable: true, enumerable: true, configurable: true
      });
    }
  } catch (e) {}
  ['ytInitialPlayerResponse', 'ytInitialData'].forEach(function (name) {
    try {
      if (apply(owns, window, [name])) return;
      var held;
      define(window, name, {
        get: function () { return held; },
        set: function (value) { held = prune(value); },
        enumerable: true, configurable: true
      });
    } catch (e) {}
  });
})();
"#;

/// An ad that plays all the same goes by muted and fast, and the video comes
/// back as it was. It never seeks: an ad stitched into the video itself would
/// make a jump to "the end" the end of the video.
const YOUTUBE_SKIPPER: &str = r#"
(function () {
  'use strict';
  var hosts = ['youtube.com','www.youtube.com','m.youtube.com','music.youtube.com','youtube-nocookie.com','www.youtube-nocookie.com'];
  if (hosts.indexOf(location.hostname) < 0) return;
  var held = new WeakMap();
  function look(event) {
    var video = event.target;
    if (!(video instanceof HTMLVideoElement)) return;
    var player = video.closest('.html5-video-player');
    var ad = !!player && player.classList.contains('ad-showing');
    var was = held.get(video);
    try {
      if (ad) {
        if (!was) {
          was = { muted: video.muted, rate: video.playbackRate };
          held.set(video, was);
          video.muted = true;
        }
        if (video.playbackRate !== 16) video.playbackRate = 16;
      } else if (was) {
        held.delete(video);
        video.playbackRate = was.rate;
        video.muted = was.muted;
      }
    } catch (e) {}
  }
  ['playing', 'timeupdate', 'durationchange', 'emptied'].forEach(function (type) {
    document.addEventListener(type, look, true);
  });
})();
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_third_parties_only() {
        assert!(under("cdn.doubleclick.net", "doubleclick.net"));
        assert!(!under("notdoubleclick.net", "doubleclick.net"));
        assert!(!under("example.com", ""));
    }
}
