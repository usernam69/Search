//! The app's colours and measurements, and the few ways it draws: rounded
//! rectangles, a line of text, and the glyphs. Every colour is a light/dark
//! pair, resolved from the system's setting. Drawing goes through GDI+.

use std::cell::RefCell;
use std::ptr::null_mut;

use windows_sys::Win32::Graphics::GdiPlus::*;

use crate::wide::{utf16, wide};

// ---- colours ----

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Colour {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Colour {
    pub fn grey(white: f64) -> Self {
        Self::grey_a(white, 255)
    }
    pub fn grey_a(white: f64, alpha: u8) -> Self {
        let v = (white * 255.0 + 0.5) as u8;
        Colour { r: v, g: v, b: v, a: alpha }
    }
    pub fn rgb(r: f64, g: f64, b: f64) -> Self {
        Colour { r: (r * 255.0 + 0.5) as u8, g: (g * 255.0 + 0.5) as u8, b: (b * 255.0 + 0.5) as u8, a: 255 }
    }
    pub fn argb(self) -> u32 {
        (self.a as u32) << 24 | (self.r as u32) << 16 | (self.g as u32) << 8 | self.b as u32
    }
    /// As a Win32 COLORREF: 0x00BBGGRR.
    pub fn colorref(self) -> u32 {
        (self.b as u32) << 16 | (self.g as u32) << 8 | self.r as u32
    }
    pub fn hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }
}

/// The palette's pairs, by name.
#[derive(Clone, Copy, Debug, Default)]
pub struct Palette {
    pub ground: Colour,
    pub ink: Colour,
    pub muted: Colour,
    pub faint: Colour,
    pub hairline: Colour,
    pub wash: Colour,
    pub pin_live: Colour,
    pub hover: Colour,
    pub frame: Colour,
    pub side_hover: Colour,
    pub side_tile: Colour,
    /// The page's card in a dark window sits a step above the frame.
    pub card: Colour,
    pub field: Colour,
    pub field_stroke: Colour,
    pub popup: Colour,
    /// One of Windows' contrast themes is on: fills alone say nothing.
    pub contrast: bool,
}

impl Palette {
    /// Windows' own colours, while one of its contrast themes is on.
    fn system() -> Option<Self> {
        use windows_sys::Win32::Graphics::Gdi::{GetSysColor, COLOR_BTNFACE, COLOR_GRAYTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT};
        use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
        use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETHIGHCONTRAST};
        let of = |index| {
            let c = unsafe { GetSysColor(index) };
            Colour { r: c as u8, g: (c >> 8) as u8, b: (c >> 16) as u8, a: 255 }
        };
        let mut info: HIGHCONTRASTW = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<HIGHCONTRASTW>() as u32;
        let ok = unsafe { SystemParametersInfoW(SPI_GETHIGHCONTRAST, info.cbSize, (&mut info as *mut HIGHCONTRASTW).cast(), 0) };
        if ok == 0 || info.dwFlags & HCF_HIGHCONTRASTON == 0 {
            return None;
        }
        let (back, ink, face) = (of(COLOR_WINDOW), of(COLOR_WINDOWTEXT), of(COLOR_BTNFACE));
        Some(Palette {
            ground: back,
            ink,
            muted: ink,
            faint: of(COLOR_GRAYTEXT),
            hairline: ink,
            wash: face,
            pin_live: face,
            hover: face,
            frame: back,
            side_hover: face,
            side_tile: back,
            card: back,
            field: back,
            field_stroke: ink,
            popup: back,
            contrast: true,
        })
    }

    pub fn resolve(dark: bool) -> Self {
        let pair = |light: f64, dim: f64| Colour::grey(if dark { dim } else { light });
        Palette {
            ground: pair(1.0, 0.11),
            ink: pair(0.09, 0.93),
            // At least 4.5:1 on every fill it is written on.
            muted: pair(0.41, 0.61),
            faint: pair(0.83, 0.32),
            hairline: pair(0.91, 0.20),
            wash: pair(0.937, 0.175),
            pin_live: pair(0.90, 0.21),
            hover: pair(0.965, 0.15),
            frame: pair(0.955, 0.075),
            side_hover: pair(0.915, 0.13),
            side_tile: pair(0.925, 0.115),
            card: pair(1.0, 0.145),
            field: pair(0.955, 0.175),
            field_stroke: pair(0.895, 0.24),
            popup: pair(1.0, 0.16),
            contrast: false,
        }
    }
}

/// The metrics, in points.
pub mod metrics {
    pub const STRIP: f64 = 52.0;
    pub const CARD_GAP: f64 = 8.0;
    pub const CARD_RADIUS: f64 = 10.0;
    pub const FIELD_RADIUS: f64 = 8.0;
    pub const SIDE: i32 = 232;
    pub const SIDE_MIN: i32 = 176;
    pub const SIDE_MAX: i32 = 440;
    pub const SIDE_ROW: f64 = 28.0;
    pub const SIDE_ROW_ROOMY: f64 = 36.0;
    pub const PIN: f64 = 30.0;
    pub const HELM: f64 = 26.0;
    pub const FIELD_WIDTH: f64 = 560.0;
    pub const SIDE_INSET: f64 = 10.0;
    pub const ROW_GAP: f64 = 2.0;
    pub const PIN_GAP: f64 = 4.0;
    pub const SUGGESTION_ROW: f64 = 46.0;
}

// ---- the theme ----

/// A GDI+ font, freed when the theme is rebuilt.
#[derive(Clone, Copy)]
pub struct Font(*mut GpFont);

#[derive(Clone, Copy)]
pub struct Theme {
    pub scale: f64,
    pub dark: bool,
    pub palette: Palette,
    pub title: Font,
    pub title_roomy: Font,
    pub field: Font,
    pub suggestion: Font,
    pub small: Font,
    pub pin: Font,
    /// The extension prompt's question.
    pub heading: Font,
    /// Segoe's icon font, for the odd symbol.
    pub symbol: Font,
}


thread_local! {
    static THEME: RefCell<Option<Theme>> = const { RefCell::new(None) };
}

/// Sizes are given in points; at 100% a point is a pixel, and at 150% a point
/// is one and a half. Fonts are made in pixels so that GDI+ doesn't apply the
/// screen's DPI a second time on top of that.
fn make_font(family: &str, points: f64, scale: f64) -> Font {
    make_styled(family, points, scale, FontStyleRegular)
}

/// `family` may list several, comma separated: the first this PC has wins,
/// then Segoe UI.
fn make_styled(family: &str, points: f64, scale: f64, style: i32) -> Font {
    unsafe {
        let mut fam: *mut GpFontFamily = null_mut();
        for name in family.split(',').map(str::trim).chain(["Segoe UI"]) {
            let name = wide(name);
            if GdipCreateFontFamilyFromName(name.as_ptr(), null_mut(), &mut fam) == Ok && !fam.is_null() {
                break;
            }
        }
        let mut font: *mut GpFont = null_mut();
        GdipCreateFont(fam, (points * scale) as f32, style, UnitPixel, &mut font);
        if !fam.is_null() {
            GdipDeleteFontFamily(fam);
        }
        Font(font)
    }
}

/// The theme for a window at `scale`, light or dark. The old fonts are freed.
/// The colours a window can be washed in: the setting's value, and its label.
pub const TINTS: [(&str, &str, (u8, u8, u8)); 6] = [
    ("plain", "None", (0, 0, 0)),
    ("blue", "Blue", (37, 99, 235)),
    ("green", "Green", (22, 143, 82)),
    ("rose", "Rose", (214, 51, 108)),
    ("amber", "Amber", (202, 122, 12)),
    ("violet", "Violet", (124, 58, 237)),
];

impl Palette {
    /// Backgrounds take a little of the colour, text and controls more of it.
    fn tinted(mut self, name: &str) -> Palette {
        let Some(&(_, _, hue)) = TINTS.iter().skip(1).find(|t| t.0 == name) else { return self };
        let mix = |c: &mut Colour, part: f64| {
            let to = |from: u8, into: u8| (from as f64 + (into as f64 - from as f64) * part).round() as u8;
            (c.r, c.g, c.b) = (to(c.r, hue.0), to(c.g, hue.1), to(c.b, hue.2));
        };
        for c in [&mut self.ground, &mut self.frame, &mut self.card, &mut self.field, &mut self.popup, &mut self.side_tile, &mut self.pin_live] {
            mix(c, 0.09);
        }
        for c in [&mut self.wash, &mut self.hover, &mut self.side_hover, &mut self.hairline, &mut self.field_stroke] {
            mix(c, 0.22);
        }
        mix(&mut self.ink, 0.30);
        mix(&mut self.muted, 0.25);
        mix(&mut self.faint, 0.25);
        self
    }
}

pub fn build(scale: f64, dark: bool) {
    let theme = Theme {
        scale,
        dark,
        palette: Palette::system().unwrap_or_else(|| Palette::resolve(dark).tinted(&crate::app::tint())),
        title: make_font("Arial", 12.5, scale),
        title_roomy: make_font("Arial", 14.0, scale),
        field: make_font("Arial", 13.5, scale),
        suggestion: make_font("Arial", 13.0, scale),
        small: make_font("Arial", 11.0, scale),
        pin: make_font("Arial", 11.5, scale),
        heading: make_styled("Arial", 15.0, scale, FontStyleBold),
        symbol: make_font("Segoe Fluent Icons, Segoe MDL2 Assets", 20.0, scale),
    };
    THEME.with(|t| {
        if let Some(old) = t.borrow_mut().replace(theme) {
            for f in [old.title, old.title_roomy, old.field, old.suggestion, old.small, old.pin, old.heading, old.symbol] {
                if !f.0.is_null() {
                    unsafe { GdipDeleteFont(f.0) };
                }
            }
        }
    });
}

/// The current theme. Built at 100% light if no window has asked yet.
pub fn get() -> Theme {
    if THEME.with(|t| t.borrow().is_none()) {
        build(1.0, false);
    }
    THEME.with(|t| t.borrow().expect("theme"))
}

// ---- geometry ----

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Rect { x, y, w, h }
    }
    pub fn right(&self) -> f64 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f64 {
        self.y + self.h
    }
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    fn gp(&self) -> RectF {
        RectF { X: self.x as f32, Y: self.y as f32, Width: self.w as f32, Height: self.h as f32 }
    }
}

// ---- drawing ----

#[derive(Clone, Copy, PartialEq)]
pub enum Glyph {
    Back,
    Forward,
    Reload,
    Stop,
    Plus,
    Search,
    Lock,
    Speaker,
    SpeakerMute,
    Star,
    Home,
    Bookmark,
    /// The page on screen is kept.
    BookmarkFull,
    Menu,
    Clock,
    Globe,
}

/// Which place between the letters of `text` is nearest `x` pixels along it.
pub fn caret_at(text: &[char], font: Font, x: f64) -> usize {
    let mut pixel = [0u8; 4];
    let Some((g, _pixels)) = Gfx::over_pixels(pixel.as_mut_ptr(), 1, 1) else { return text.len() };
    let width = |n: usize| g.measure(&text[..n].iter().collect::<String>(), font).0;
    let (mut low, mut high) = (0, text.len());
    while low < high {
        let mid = (low + high) / 2;
        if (width(mid) + width(mid + 1)) / 2.0 <= x {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    low
}

/// Paints `hwnd` (`w` by `h`) in one go, through a 32-bit picture with
/// alpha: nothing flickers, and glass can show through. Call on WM_PAINT.
pub fn paint_window(hwnd: windows_sys::Win32::Foundation::HWND, w: i32, h: i32, paint: impl FnOnce(&Gfx)) {
    use windows_sys::Win32::Graphics::Gdi::*;
    let (w, h) = (w.max(1), h.max(1));
    unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let dc = BeginPaint(hwnd, &mut ps);
        let memory = CreateCompatibleDC(dc);
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = w;
        info.bmiHeader.biHeight = -h;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let mut bits = null_mut();
        let bitmap = CreateDIBSection(memory, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        let old = SelectObject(memory, bitmap);
        if let Some((g, _pixels)) = Gfx::over_pixels(bits.cast(), w, h) {
            paint(&g);
        }
        BitBlt(dc, 0, 0, w, h, memory, 0, 0, SRCCOPY);
        SelectObject(memory, old);
        DeleteObject(bitmap);
        DeleteDC(memory);
        EndPaint(hwnd, &ps);
    }
}

/// The bitmap a graphics from `Gfx::over_pixels` paints through.
pub struct Pixels(*mut GpBitmap);

impl Drop for Pixels {
    fn drop(&mut self) {
        unsafe { GdipDisposeImage(self.0.cast()) };
    }
}

/// A site's icon, decoded once and drawn at any size.
pub struct Icon {
    bitmap: *mut GpBitmap,
    // GDI+ reads from the stream for as long as the bitmap lives.
    _stream: windows::Win32::System::Com::IStream,
}

impl Icon {
    pub fn from_stream(stream: windows::Win32::System::Com::IStream) -> Option<Icon> {
        let mut bitmap = null_mut();
        let ok = unsafe { GdipCreateBitmapFromStream(windows::core::Interface::as_raw(&stream), &mut bitmap) } == Ok;
        (ok && !bitmap.is_null()).then_some(Icon { bitmap, _stream: stream })
    }
}

impl Drop for Icon {
    fn drop(&mut self) {
        unsafe { GdipDisposeImage(self.bitmap.cast()) };
    }
}

impl std::fmt::Debug for Icon {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Icon")
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Align {
    Left,
    Centre,
}

/// One painting pass: a GDI+ graphics over a device context.
pub struct Gfx(*mut GpGraphics);

struct Path(*mut GpPath);
impl Path {
    fn new() -> Self {
        let mut p = null_mut();
        unsafe { GdipCreatePath(FillModeAlternate, &mut p) };
        Path(p)
    }
}
impl Drop for Path {
    fn drop(&mut self) {
        unsafe { GdipDeletePath(self.0) };
    }
}

struct Brush(*mut GpSolidFill);
impl Brush {
    fn new(c: Colour) -> Self {
        let mut b = null_mut();
        unsafe { GdipCreateSolidFill(c.argb(), &mut b) };
        Brush(b)
    }
    fn gp(&self) -> *mut GpBrush {
        self.0.cast()
    }
}
impl Drop for Brush {
    fn drop(&mut self) {
        unsafe { GdipDeleteBrush(self.0.cast()) };
    }
}

struct Pen(*mut GpPen);
impl Pen {
    fn new(c: Colour, width: f64) -> Self {
        let mut p = null_mut();
        unsafe {
            GdipCreatePen1(c.argb(), width as f32, UnitPixel, &mut p);
            GdipSetPenStartCap(p, LineCapRound);
            GdipSetPenEndCap(p, LineCapRound);
            GdipSetPenLineJoin(p, LineJoinRound);
        }
        Pen(p)
    }
}
impl Drop for Pen {
    fn drop(&mut self) {
        unsafe { GdipDeletePen(self.0) };
    }
}

struct Format(*mut GpStringFormat);
impl Format {
    fn new(align: Align, ellipsis: bool) -> Self {
        let mut f = null_mut();
        unsafe {
            GdipCreateStringFormat(0, 0, &mut f);
            GdipSetStringFormatLineAlign(f, StringAlignmentCenter);
            GdipSetStringFormatAlign(
                f,
                match align {
                    Align::Left => StringAlignmentNear,
                    Align::Centre => StringAlignmentCenter,
                },
            );
            GdipSetStringFormatTrimming(f, if ellipsis { StringTrimmingEllipsisCharacter } else { StringTrimmingNone });
            GdipSetStringFormatFlags(f, StringFormatFlagsNoWrap);
        }
        Format(f)
    }
    fn measuring() -> Self {
        let (mut plain, mut f) = (null_mut(), null_mut());
        unsafe {
            // Typographic: the default format pads each end of a line, which
            // left the caret a gap away from the last letter.
            GdipStringFormatGetGenericTypographic(&mut plain);
            GdipCloneStringFormat(plain, &mut f);
            let mut flags = 0;
            GdipGetStringFormatFlags(f, &mut flags);
            GdipSetStringFormatFlags(f, flags | (StringFormatFlagsNoWrap | StringFormatFlagsMeasureTrailingSpaces));
        }
        Format(f)
    }
}
impl Drop for Format {
    fn drop(&mut self) {
        unsafe { GdipDeleteStringFormat(self.0) };
    }
}

fn rounded(path: &Path, r: Rect, radius: f64) {
    let d = (radius * 2.0).min(r.w.min(r.h));
    unsafe {
        if d <= 0.5 {
            GdipAddPathRectangle(path.0, r.x as f32, r.y as f32, r.w as f32, r.h as f32);
            return;
        }
        let (x, y, d) = (r.x as f32, r.y as f32, d as f32);
        let (rt, bt) = (r.right() as f32, r.bottom() as f32);
        GdipAddPathArc(path.0, x, y, d, d, 180.0, 90.0);
        GdipAddPathArc(path.0, rt - d, y, d, d, 270.0, 90.0);
        GdipAddPathArc(path.0, rt - d, bt - d, d, d, 0.0, 90.0);
        GdipAddPathArc(path.0, x, bt - d, d, d, 90.0, 90.0);
        GdipClosePathFigure(path.0);
    }
}

impl Gfx {
    /// A graphics over a 32-bit premultiplied pixel buffer (a DIB section's
    /// bits), so what is painted keeps its alpha for the glass behind it.
    pub fn over_pixels(bits: *mut u8, width: i32, height: i32) -> Option<(Self, Pixels)> {
        const PIXEL_FORMAT_32BPP_PARGB: i32 = 0x000E_200B;
        let mut bitmap = null_mut();
        let mut g = null_mut();
        unsafe {
            if GdipCreateBitmapFromScan0(width, height, width * 4, PIXEL_FORMAT_32BPP_PARGB, bits, &mut bitmap) != Ok {
                return None;
            }
            GdipGetImageGraphicsContext(bitmap.cast(), &mut g);
            GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
            GdipSetPixelOffsetMode(g, PixelOffsetModeHalf);
            // ClearType: sharp without being blocky. With glass it has no
            // solid colour behind it to blend into, and leaves fringes.
            // shortcut: grey smoothing on glass; DirectWrite if that matters.
            GdipSetTextRenderingHint(g, if crate::app::glass() { TextRenderingHintAntiAlias } else { TextRenderingHintClearTypeGridFit });
        }
        Some((Gfx(g), Pixels(bitmap)))
    }

    /// Painting from here on stays inside `r`, until `unclip`.
    pub fn clip(&self, r: Rect) {
        unsafe { GdipSetClipRect(self.0, r.x as f32, r.y as f32, r.w as f32, r.h as f32, CombineModeReplace) };
    }

    pub fn unclip(&self) {
        unsafe { GdipResetClip(self.0) };
    }

    pub fn fill(&self, r: Rect, c: Colour) {
        let b = Brush::new(c);
        unsafe { GdipFillRectangle(self.0, b.gp(), r.x as f32, r.y as f32, r.w as f32, r.h as f32) };
    }

    pub fn round_rect(&self, r: Rect, radius: f64, c: Colour) {
        let p = Path::new();
        rounded(&p, r, radius);
        let b = Brush::new(c);
        unsafe { GdipFillPath(self.0, b.gp(), p.0) };
    }

    pub fn round_rect_stroke(&self, r: Rect, radius: f64, c: Colour, width: f64) {
        let p = Path::new();
        rounded(&p, r, radius);
        let pen = Pen::new(c, width);
        unsafe { GdipDrawPath(self.0, pen.0, p.0) };
    }

    /// The four corners outside a rounded rectangle, filled: what is left of
    /// a plain rectangle under them is a card with round corners.
    pub fn round_corners(&self, r: Rect, radius: f64, c: Colour) {
        let p = Path::new();
        unsafe { GdipAddPathRectangle(p.0, r.x as f32, r.y as f32, r.w as f32, r.h as f32) };
        rounded(&p, r, radius);
        let b = Brush::new(c);
        unsafe { GdipFillPath(self.0, b.gp(), p.0) };
    }

    pub fn line(&self, x1: f64, y1: f64, x2: f64, y2: f64, c: Colour, width: f64) {
        let pen = Pen::new(c, width);
        unsafe { GdipDrawLine(self.0, pen.0, x1 as f32, y1 as f32, x2 as f32, y2 as f32) };
    }

    /// One line of text in a box, centred vertically, cut with an ellipsis
    /// when `ellipsis` and it does not fit.
    pub fn text(&self, s: &str, font: Font, c: Colour, r: Rect, align: Align, ellipsis: bool) {
        if s.is_empty() || font.0.is_null() {
            return;
        }
        let t = utf16(s);
        let b = Brush::new(c);
        let f = Format::new(align, ellipsis);
        let rect = r.gp();
        unsafe { GdipDrawString(self.0, t.as_ptr(), t.len() as i32, font.0, &rect, f.0, b.gp()) };
    }

    /// Text that wraps inside `r`, from its top left.
    pub fn paragraph(&self, s: &str, font: Font, c: Colour, r: Rect) {
        if s.is_empty() || font.0.is_null() {
            return;
        }
        let t = utf16(s);
        let b = Brush::new(c);
        let mut f = null_mut();
        let rect = r.gp();
        unsafe {
            GdipCreateStringFormat(0, 0, &mut f);
            GdipSetStringFormatTrimming(f, StringTrimmingEllipsisWord);
            GdipDrawString(self.0, t.as_ptr(), t.len() as i32, font.0, &rect, f, b.gp());
            GdipDeleteStringFormat(f);
        }
    }

    /// One line of text from a point, never clipped by a layout box: the
    /// field's text, which scrolls. Returns nothing; measure with `width`.
    pub fn text_at(&self, s: &str, font: Font, c: Colour, x: f64, y: f64) {
        if s.is_empty() || font.0.is_null() {
            return;
        }
        let t = utf16(s);
        let b = Brush::new(c);
        let f = Format::measuring();
        let rect = RectF { X: x as f32, Y: y as f32, Width: 0.0, Height: 0.0 };
        unsafe { GdipDrawString(self.0, t.as_ptr(), t.len() as i32, font.0, &rect, f.0, b.gp()) };
    }

    /// The width and height one line of `s` takes.
    pub fn measure(&self, s: &str, font: Font) -> (f64, f64) {
        if font.0.is_null() {
            return (0.0, 0.0);
        }
        let probe = if s.is_empty() { "Ag" } else { s };
        let t = utf16(probe);
        let f = Format::measuring();
        let layout = RectF { X: 0.0, Y: 0.0, Width: 0.0, Height: 0.0 };
        let mut out = RectF { X: 0.0, Y: 0.0, Width: 0.0, Height: 0.0 };
        unsafe {
            GdipMeasureString(self.0, t.as_ptr(), t.len() as i32, font.0, &layout, f.0, &mut out, null_mut(), null_mut());
        }
        (if s.is_empty() { 0.0 } else { out.Width as f64 }, out.Height as f64)
    }

    /// Part of a circle, from `start` degrees on for `sweep`.
    pub fn arc(&self, r: Rect, start: f64, sweep: f64, c: Colour, width: f64) {
        let pen = Pen::new(c, width);
        unsafe { GdipDrawArc(self.0, pen.0, r.x as f32, r.y as f32, r.w as f32, r.h as f32, start as f32, sweep as f32) };
    }

    pub fn image(&self, icon: &Icon, r: Rect) {
        unsafe {
            GdipSetInterpolationMode(self.0, InterpolationModeHighQualityBicubic);
            GdipDrawImageRectI(self.0, icon.bitmap.cast(), r.x.round() as i32, r.y.round() as i32, r.w.round() as i32, r.h.round() as i32);
        }
    }

    pub fn glyph(&self, kind: Glyph, r: Rect, c: Colour, weight: f64) {
        let pen = Pen::new(c, weight);
        let brush = Brush::new(c);
        let cx = (r.x + r.w / 2.0) as f32;
        let cy = (r.y + r.h / 2.0) as f32;
        let w = (r.w * 0.30) as f32;
        let h = (r.h * 0.30) as f32;
        let g = self.0;
        unsafe {
            match kind {
                Glyph::Back => {
                    GdipDrawLine(g, pen.0, cx + w * 0.55, cy - h, cx - w * 0.55, cy);
                    GdipDrawLine(g, pen.0, cx - w * 0.55, cy, cx + w * 0.55, cy + h);
                }
                Glyph::Forward => {
                    GdipDrawLine(g, pen.0, cx - w * 0.55, cy - h, cx + w * 0.55, cy);
                    GdipDrawLine(g, pen.0, cx + w * 0.55, cy, cx - w * 0.55, cy + h);
                }
                Glyph::Reload => {
                    let p = Path::new();
                    let rr = w * 0.9;
                    GdipAddPathArc(p.0, cx - rr, cy - rr, rr * 2.0, rr * 2.0, -50.0, 285.0);
                    GdipDrawPath(g, pen.0, p.0);
                    let a = (-50.0f32).to_radians();
                    let (ex, ey) = (cx + rr * a.cos(), cy + rr * a.sin());
                    GdipFillEllipse(g, brush.gp(), ex - 1.2, ey - 1.2, 2.4, 2.4);
                }
                Glyph::Stop => {
                    GdipDrawLine(g, pen.0, cx - w * 0.6, cy - h * 0.6, cx + w * 0.6, cy + h * 0.6);
                    GdipDrawLine(g, pen.0, cx + w * 0.6, cy - h * 0.6, cx - w * 0.6, cy + h * 0.6);
                }
                Glyph::Plus => {
                    GdipDrawLine(g, pen.0, cx - w * 0.9, cy, cx + w * 0.9, cy);
                    GdipDrawLine(g, pen.0, cx, cy - w * 0.9, cx, cy + w * 0.9);
                }
                Glyph::Search => {
                    let rr = w * 0.75;
                    let p = Path::new();
                    GdipAddPathEllipse(p.0, cx - rr - w * 0.25, cy - rr - w * 0.25, rr * 2.0, rr * 2.0);
                    GdipDrawPath(g, pen.0, p.0);
                    GdipDrawLine(g, pen.0, cx + rr * 0.6, cy + rr * 0.6, cx + rr * 1.35, cy + rr * 1.35);
                }
                Glyph::Lock => {
                    GdipDrawRectangle(g, pen.0, cx - w * 0.75, cy - h * 0.1, w * 1.5, h * 1.2);
                    let p = Path::new();
                    GdipAddPathArc(p.0, cx - w * 0.45, cy - h * 1.05, w * 0.9, h * 1.1, 180.0, 180.0);
                    GdipDrawPath(g, pen.0, p.0);
                }
                Glyph::Star => {
                    let p = Path::new();
                    let mut pts = Vec::with_capacity(10);
                    for i in 0..10 {
                        let rad = if i % 2 == 0 { w * 1.05 } else { w * 0.45 };
                        let a = (-90.0f32 + 36.0 * i as f32).to_radians();
                        pts.push(PointF { X: cx + rad * a.cos(), Y: cy + rad * a.sin() });
                    }
                    GdipAddPathPolygon(p.0, pts.as_ptr(), pts.len() as i32);
                    GdipFillPath(g, brush.gp(), p.0);
                }
                Glyph::Home => {
                    let pts = [
                        PointF { X: cx - w, Y: cy - h * 0.1 },
                        PointF { X: cx, Y: cy - h * 1.05 },
                        PointF { X: cx + w, Y: cy - h * 0.1 },
                        PointF { X: cx + w * 0.75, Y: cy - h * 0.3 },
                        PointF { X: cx + w * 0.75, Y: cy + h },
                        PointF { X: cx - w * 0.75, Y: cy + h },
                        PointF { X: cx - w * 0.75, Y: cy - h * 0.3 },
                    ];
                    let p = Path::new();
                    GdipAddPathPolygon(p.0, pts.as_ptr(), pts.len() as i32);
                    GdipDrawPath(g, pen.0, p.0);
                }
                Glyph::Menu => {
                    for i in -1..=1 {
                        let x = cx + i as f32 * w * 0.8;
                        let d = w * 0.22;
                        GdipFillEllipse(g, brush.gp(), x - d, cy - d, d * 2.0, d * 2.0);
                    }
                }
                Glyph::Clock => {
                    GdipDrawEllipse(g, pen.0, cx - w, cy - w, w * 2.0, w * 2.0);
                    GdipDrawLine(g, pen.0, cx, cy - w * 0.55, cx, cy);
                    GdipDrawLine(g, pen.0, cx, cy, cx + w * 0.45, cy + w * 0.25);
                }
                Glyph::Globe => {
                    GdipDrawEllipse(g, pen.0, cx - w, cy - w, w * 2.0, w * 2.0);
                    GdipDrawEllipse(g, pen.0, cx - w * 0.42, cy - w, w * 0.84, w * 2.0);
                    GdipDrawLine(g, pen.0, cx - w, cy, cx + w, cy);
                }
                Glyph::Bookmark | Glyph::BookmarkFull => {
                    let pts = [
                        PointF { X: cx - w * 0.7, Y: cy - h },
                        PointF { X: cx + w * 0.7, Y: cy - h },
                        PointF { X: cx + w * 0.7, Y: cy + h },
                        PointF { X: cx, Y: cy + h * 0.45 },
                        PointF { X: cx - w * 0.7, Y: cy + h },
                    ];
                    let p = Path::new();
                    GdipAddPathPolygon(p.0, pts.as_ptr(), pts.len() as i32);
                    if kind == Glyph::BookmarkFull {
                        GdipFillPath(g, brush.gp(), p.0);
                    }
                    GdipDrawPath(g, pen.0, p.0);
                }
                Glyph::Speaker | Glyph::SpeakerMute => {
                    let p = Path::new();
                    let pts = [
                        PointF { X: cx - w, Y: cy - h * 0.35 },
                        PointF { X: cx - w * 0.45, Y: cy - h * 0.35 },
                        PointF { X: cx + w * 0.1, Y: cy - h },
                        PointF { X: cx + w * 0.1, Y: cy + h },
                        PointF { X: cx - w * 0.45, Y: cy + h * 0.35 },
                        PointF { X: cx - w, Y: cy + h * 0.35 },
                    ];
                    GdipAddPathPolygon(p.0, pts.as_ptr(), pts.len() as i32);
                    GdipFillPath(g, brush.gp(), p.0);
                    if kind == Glyph::Speaker {
                        let wv = Path::new();
                        GdipAddPathArc(wv.0, cx + w * 0.1, cy - h * 0.55, w * 0.8, h * 1.1, -70.0, 140.0);
                        GdipDrawPath(g, pen.0, wv.0);
                    } else {
                        GdipDrawLine(g, pen.0, cx + w * 0.5, cy - h * 0.45, cx + w * 1.1, cy + h * 0.45);
                        GdipDrawLine(g, pen.0, cx + w * 1.1, cy - h * 0.45, cx + w * 0.5, cy + h * 0.45);
                    }
                }
            }
        }
    }
}

impl Drop for Gfx {
    fn drop(&mut self) {
        unsafe { GdipDeleteGraphics(self.0) };
    }
}

/// GDI+ for the life of the app.
pub fn startup() {
    let input = GdiplusStartupInput {
        GdiplusVersion: 1,
        DebugEventCallback: 0,
        SuppressBackgroundThread: 0,
        SuppressExternalCodecs: 0,
    };
    let mut token = 0usize;
    unsafe { GdiplusStartup(&mut token, &input, null_mut()) };
}

#[cfg(test)]
mod tint_tests {
    use super::*;

    fn light(c: Colour) -> f64 {
        let f = |v: u8| {
            let v = v as f64 / 255.0;
            if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * f(c.r) + 0.7152 * f(c.g) + 0.0722 * f(c.b)
    }

    /// Every colour, light and dark, leaves the text easy to read.
    #[test]
    fn tinted_text_stays_readable() {
        for dark in [false, true] {
            let plain = Palette::resolve(dark);
            assert_eq!(Palette::resolve(dark).tinted("plain").ground.hex(), plain.ground.hex());
            for (name, _, _) in TINTS.iter().skip(1) {
                let p = Palette::resolve(dark).tinted(name);
                assert_ne!(p.ground.hex(), plain.ground.hex(), "{name}");
                for ground in [p.ground, p.card] {
                    let (a, b) = (light(p.ink), light(ground));
                    let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                    assert!(ratio >= 7.0, "{name} dark={dark}: {ratio:.1}");
                }
            }
        }
    }
}
