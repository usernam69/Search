# Search for Windows

A small, fast, quiet web browser: a column of tabs down the left, the page as a
card beside it, and one field for an address or a few words. It is Rust with
Win32 and GDI+ for the app, and its own bundled CEF (Chromium Embedded
Framework) for pages — no browser, runtime, or installer has to be present on
the PC.

## Build

Needs:

- Rust through rustup, with the MSVC host (`x86_64-pc-windows-msvc`).
- CMake, and Visual Studio 2022 Build Tools with the C++ workload: the `cef`
  crate builds CEF's C++ wrapper library with them.

```bat
cd Windows
build.bat
```

Cargo downloads CEF 158 once, into its own output folder, and builds
`Search.exe`. `build.bat` then stages `build\`: `Search.exe`, `libcef.dll` and
the files CEF needs beside it, and the en-US locale (Chromium falls back to it
for every other language). Ship the whole folder, about 340 MB, almost all of
it `libcef.dll`. The same exe is CEF's helper processes, so there is one
binary of the app's own. It is a windowed app: no console opens with it. A
second launch hands its link to the first window instead of opening another.

## What it does

- **One field.** Type an address and you go there; type words and you search.
  Local names — `localhost`, `.local`, private ranges — get `http`; everything
  else `https`. Suggestions come from your history, bookmarks and open tabs,
  and nothing leaves the machine until you press Return.
- **Tabs that stay out of the way.** A column of rows, each the page's own
  title. Pinned pages shrink to a letter at the top. Tabs from your last
  session come back instantly and cost nothing until you pick them.
- **Shield**, the ad and tracker blocker, on by default: requests to 46 known
  ad and tracker hosts are answered with 403 before they leave the browser, a
  stylesheet hides the empty boxes ads leave behind, and YouTube's ad schedule
  is taken out of the player's own data. Off per site from Settings.
- **The app's own pages.** New Tab, Settings, History, Bookmarks and Downloads
  are pages in a tab, drawn in the app's own colours.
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
| `Ctrl+R`, `F5` | reload |
| `Alt+←` / `Alt+→` | back / forward |
| `Ctrl+D` | bookmark this page |
| `Ctrl+H` / `Ctrl+J` / `Ctrl+,` | History / Downloads / Settings |
| `Ctrl+N` / `Ctrl+Shift+N` | a new window |
| `Ctrl+Q` | quit |
| `Esc` | close the field |

## How it is laid out

| Part | Where |
| --- | --- |
| The entry point: CEF's helper processes, one instance, the loop | `src/main.rs` |
| Colours, metrics, fonts, drawing helpers (GDI+) | `src/theme.rs` |
| What a typed address means | `src/address.rs` |
| The search engines and the settings | `src/app.rs` |
| History, bookmarks, the session, closed tabs | `src/data.rs` |
| The app's own pages | `src/internal.rs` |
| Shield's hosts, selectors and YouTube scripts | `src/shield.rs` |
| The window: tabs, the field, layout, drawing, the pointer and the keys | `src/window.rs` |
| CEF: settings, the message pump, `search://`, the handlers | `src/engine.rs` |
| The folder, the files, the settings | `src/store.rs` |
| UTF-16 strings for Win32 | `src/wide.rs` |
| The icon, version and manifest | `res/` |
| The icon, drawn from the logomark's own path | `make-icon.py` |

## Two things Windows makes different

- **The address field steps the page down.** CEF's page is a child window
  that Windows composites above everything the app window paints, so while the
  field is up, the page is laid out below it and comes back when the field
  closes. The field and its
  suggestions are drawn by the window itself.
- **No caption.** `WM_NCCALCSIZE` takes the title bar away, the band the app
  paints is the drag area, and minimise, maximise and close are drawn at the
  top right as Windows draws them.
- **Text is grayscale on the window's own pass.** ClearType writes no alpha,
  and the window paints into a 32-bit section and hands it over in one go.

## Not here yet

Downloads (the page lists them, nothing starts them), private tabs, the
bookmarks bar, reader mode, split view and extensions.

## Files

```
Windows/
  Cargo.toml         the crate: cef, windows-sys, serde
  build.rs           embeds res/Search.rc
  build.bat          cargo build, then stage build\
  make-icon.py       draw res/search.ico from the logomark's path
  res/               search.ico, Search.rc, Search.manifest
  src/main.rs        the entry point and the message loop
  src/address.rs     what a typed address means
  src/app.rs         the engines and the settings
  src/data.rs        history, bookmarks, the session, closed tabs
  src/engine.rs      CEF
  src/internal.rs    the app's own pages
  src/shield.rs      the block lists, the slots, the YouTube scripts
  src/store.rs       the folder, the files, the settings
  src/theme.rs       colours, metrics, fonts, drawing helpers
  src/wide.rs        UTF-16 strings
  src/window.rs      the window, its tabs and its messages
```
