# Search for Windows

A small, fast, quiet web browser: a column of tabs down the left, the page as a
card beside it, and one field for an address or a few words. It is Rust with
Win32 and GDI+ for the app, and WebView2 — the Chromium engine Windows already
carries — for pages. The whole app is one exe of about 720 KB.

## Build

Needs Rust through rustup, with the MSVC host (`x86_64-pc-windows-msvc`), and
Visual Studio 2022 Build Tools with the C++ workload for the linker.

```bat
cd Windows
build.bat
```

It writes `build\Search.exe`, the whole app: the WebView2 loader is linked into
it, so there is no DLL beside it. It is a windowed app: no console opens with
it. A second launch hands its link to the first window instead of opening
another.

Pages run in the WebView2 runtime that comes with Windows 11, and with Edge on
Windows 10. On a PC without it, Search says so and offers the download page.
Microsoft updates the runtime itself, so browser fixes arrive without a new
Search build.

## Light by design

- **One browser process for every window.** All tabs share one WebView2
  environment, and its profile lives in `%LOCALAPPDATA%\Search\WebView2`.
- **Tabs you are not looking at sleep.** A restored tab has no page at all
  until it is picked. A tab you leave is hidden, and suspended after five
  minutes off screen, so going straight back to it is instant. A tab playing
  sound turns the suspend down and plays on.
- **Shield stays out of the traffic.** WebView2 hands the app only the requests
  to Shield's own hosts; every other request stays inside the browser.
- **No Edge extras.** SmartScreen, which would send every address to
  Microsoft, Edge's splash screen, its hub apps, password saving and form
  autofill are off.

With Wikipedia, GitHub and BBC News open, the first WebView2 build, which
suspended tabs at once, used 434 MB working set and 0.7 s of CPU over 20 idle
seconds; the CEF build it replaced used 934 MB and 2.3 s on the same PC. Tabs
now stay awake for five minutes, so expect more memory right after browsing.

## What it does

- **One field.** Type an address and you go there; type words and you search.
  Local names — `localhost`, `.local`, private ranges — get `http`; everything
  else `https`. Suggestions come from your history, bookmarks and open tabs,
  and nothing leaves the machine until you press Return.
- **Tabs that stay out of the way.** A column of rows, each the page's own
  title. Pinned pages shrink to a letter at the top. Drag a tab to move it, drag
  the column's edge to widen it, and turn the wheel to scroll a long list. Tabs
  from your last session come back instantly and cost nothing until you pick
  them.
- **A menu at the foot of the column.** The three dots hold History, Downloads,
  Settings and the rest, so nothing needs a shortcut to be found.
- **Shield**, the ad and tracker blocker, on by default: requests to 46 known
  ad and tracker hosts are answered with 403 before they leave the browser, a
  stylesheet hides the empty boxes ads leave behind, and YouTube's ad schedule
  is taken out of the player's own data. Off per site from Settings.
- **Setup.** A new copy opens `search://setup`: look, search engine, import,
  a password manager and the default browser, a step each.
- **The app's own pages.** New Tab, Settings, History, Bookmarks and Downloads
  are pages in a tab, drawn in the app's own colours. New Tab starts with the
  sites you visit most. History can be searched, and one page removed from it.
  Bookmarks can be renamed, removed and brought back.
- **Its own error pages.** A page that will not open says why in plain words,
  with a button to try again.
- **Import from Chrome, Edge and Helium.** Bookmarks and history, per profile,
  from Settings or the setup page. The other browser's files are only read.
- **Your data stays on this PC.** History, bookmarks, the session, closed tabs
  and paused sites are JSON files in `%LOCALAPPDATA%\Search`; settings live in
  `HKCU\Software\Search`.

### Shortcuts

| Keys | What |
| --- | --- |
| `Ctrl+L`, `F6`, `Ctrl+E` | the address field |
| `Ctrl+T` / `Ctrl+Shift+T` | a new tab / the tab you just closed |
| `Ctrl+W` / `Ctrl+Shift+W` | close the tab / the window |
| `Ctrl+Tab`, `Ctrl+PageDown` | the next tab (`Shift` for the one before) |
| `Ctrl+1`–`9` | a tab by its place |
| `Ctrl+Shift+PageUp` / `Ctrl+Shift+PageDown` | move the tab up / down |
| `Ctrl+R`, `F5` | reload |
| `Alt+←` / `Alt+→` | back / forward |
| `Ctrl+D` | bookmark this page, or take the bookmark away |
| `Ctrl+Shift+B` | Bookmarks |
| `Ctrl+H` / `Ctrl+J` / `Ctrl+,` | History / Downloads / Settings |
| `Ctrl+N` / `Ctrl+Shift+N` | a new window |
| `Ctrl+Q` | quit |
| `Esc` | close the field |

## How it is laid out

| Part | Where |
| --- | --- |
| The entry point: one instance, the loop | `src/main.rs` |
| Colours, metrics, fonts, drawing helpers (GDI+) | `src/theme.rs` |
| What a typed address means | `src/address.rs` |
| The search engines and the settings | `src/app.rs` |
| History, bookmarks, the session, closed tabs | `src/data.rs` |
| The app's own pages | `src/internal.rs` |
| Extensions from the Chrome Web Store | `src/extensions.rs` |
| Bookmarks and history from other browsers | `src/import.rs` |
| Shield's hosts, selectors and YouTube scripts | `src/shield.rs` |
| The window: tabs, the field, layout, drawing, the pointer and the keys | `src/window.rs` |
| WebView2: the environment, `search://`, Shield's hook, the events | `src/engine.rs` |
| The folder, the files, the settings | `src/store.rs` |
| UTF-16 strings for Win32 | `src/wide.rs` |
| The icon, version and manifest | `res/` |
| The icon, a magnifying glass | `make-icon.py` |

## Three things Windows makes different

- **The address field is cut out of the page.** WebView2's page is a child
  window that Windows composites above everything the app window paints, so
  while the field is up, its shape is taken out of the page's window region and
  the window draws the field and suggestions there. The page does not move.
- **No caption.** `WM_NCCALCSIZE` takes the title bar away, the band the app
  paints is the drag area, and close, minimise and maximise are drawn as
  three lights at the top left.
- **Text is ClearType, grayscale under Glass.** ClearType writes no alpha, so
  a see-through window cannot use it.

## Also in

- **Private window** (`Ctrl+Shift+N`): no history, session, closed tabs or
  download list; cookies go when it closes.
- **Tab search** (`Ctrl+Shift+K`) and **reader view** (`F9`).
- **Workspaces** Home, School and Work (`Ctrl+Shift+1` to `3`).
- **Split view**: right-click a tab, Show Beside This Tab. Not kept across
  restarts.
- **Passwords** are saved only if you turn it on in Settings, Privacy.
- **Color** in Settings, Appearance.

## Install

After `build.bat`, run `powershell -ExecutionPolicy Bypass -File install.ps1`.
Add `-Uninstall` to remove it.

## Not here yet

The bookmarks bar, automatic updates, and full screen-reader support: tab
changes and suggestions are spoken, but the tabs and address field cannot be
browsed.

## Files

```
Windows/
  Cargo.toml         the crate: webview2-com, windows-sys, serde
  build.rs           embeds res/Search.rc
  build.bat          cargo build, then stage build\
  make-icon.py       draw res/search.ico, the magnifying glass
  res/               search.ico, Search.rc, Search.manifest
  src/main.rs        the entry point and the message loop
  src/address.rs     what a typed address means
  src/app.rs         the engines and the settings
  src/data.rs        history, bookmarks, the session, closed tabs
  src/engine.rs      WebView2
  src/extensions.rs  extensions from the Chrome Web Store
  src/import.rs      bookmarks and history from Chrome, Edge and Helium
  src/internal.rs    the app's own pages
  src/shield.rs      the block lists, the slots, the YouTube scripts
  src/store.rs       the folder, the files, the settings
  src/theme.rs       colours, metrics, fonts, drawing helpers
  src/wide.rs        UTF-16 strings
  src/window.rs      the window, its tabs and its messages
```
