# Search

A small, fast, quiet web browser for Windows, by [Office Commun](https://officecommun.com).

## What it is

Search is a browser with nothing in the way. A column of tabs down the left and
the page as a card beside it. There is no toolbar, no start page, no sidebar of
suggestions, no account to sign into, nothing that wants your attention. You
type an address or a few words in one field and you are on the page.

It uses **WebView2**, the Chromium engine Windows already carries, so the whole
app is one small exe and Microsoft keeps the engine patched. Windows 11 has
WebView2 built in; on an older Windows 10 that lacks it, Search offers the
download page.

## What it does

- **One field.** Type an address and you go there; type words and you search.
  It finishes addresses from your own history, bookmarks and open tabs, and
  never sends what you type anywhere until you press Return.
- **Tabs that stay out of the way.** A column of rows, each the page's own
  title. Pinned pages shrink to a letter at the top of the column. Tabs from
  your last session come back instantly and cost nothing until you pick them.
- **An ad blocker that runs before the page.** Third-party trackers and ad
  networks are stopped at the network level, so there is nothing to render and
  nothing to slow down. On by default, off per site if something breaks.
- **The app's own pages.** Settings, History, Bookmarks and Downloads are pages
  drawn in the app's own colours rather than windows of their own.
- **Your data stays on this PC.** History, bookmarks, the session and the sites
  Shield is off for are small JSON files in `%LOCALAPPDATA%\Search`; settings
  live in the registry under `HKCU\Software\Search`. Nothing is synced.

## Building

Needs Rust (rustup, MSVC host) and Visual Studio 2022 Build Tools with the C++
workload, for the linker. Then:

```bat
cd Windows
build.bat
```

It writes `build\Search.exe`, about 460 KB, which is the whole app. See
[Windows/README.md](Windows/README.md) for what it does, the shortcuts, and how
the sources are laid out.

## Licence

See [LICENSE](LICENSE).
