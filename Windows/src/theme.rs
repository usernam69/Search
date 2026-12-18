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
}

impl Palette {
    pub fn resolve(dark: bool) -> Self {
        let pair = |light: f64, dim: f64| Colour::grey(if dark { dim } else { light });
        Palette {
            ground: pair(1.0, 0.11),
            ink: pair(0.09, 0.93),
            muted: pair(0.55, 0.58),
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
        }
    }
}

/// The metrics, in points.
pub mod metrics {
    pub const STRIP: f64 = 52.0;
    pub const CARD_GAP: f64 = 8.0;
    pub const CARD_RADIUS: f64 = 10.0;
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
}


thread_local! {
    static THEME: RefCell<Option<Theme>> = const { RefCell::new(None) };
}

/// Sizes are given in points; at 100% a point is a pixel, and at 150% a point
/// is one and a half. Fonts are made in pixels so that GDI+ doesn't apply the
/// screen's DPI a second time on top of that.
fn make_font(family: &str, points: f64, scale: f64) -> Font {
    unsafe {
        let mut fam: *mut GpFontFamily = null_mut();
        let name = wide(family);
        if GdipCreateFontFamilyFromName(name.as_ptr(), null_mut(), &mut fam) != Ok || fam.is_null() {
            let fallback = wide("Segoe UI");
            GdipCreateFontFamilyFromName(fallback.as_ptr(), null_mut(), &mut fam);
        }
        let mut font: *mut GpFont = null_mut();
        GdipCreateFont(fam, (points * scale) as f32, FontStyleRegular, UnitPixel, &mut font);
        if !fam.is_null() {
            GdipDeleteFontFamily(fam);
        }
        Font(font)
    }
}

/// The theme for a window at `scale`, light or dark. The old fonts are freed.
pub fn build(scale: f64, dark: bool) {
    let text = "Segoe UI Variable Text";
    let theme = Theme {
        scale,
        dark,
        palette: Palette::resolve(dark),
        title: make_font(text, 12.5, scale),
        title_roomy: make_font(text, 14.0, scale),
        field: make_font(text, 13.5, scale),
        suggestion: make_font(text, 13.0, scale),
        small: make_font(text, 11.0, scale),
        pin: make_font("Segoe UI Variable Display", 11.5, scale),
    };
    THEME.with(|t| {
        if let Some(old) = t.borrow_mut().replace(theme) {
            for f in [old.title, old.title_roomy, old.field, old.suggestion, old.small, old.pin] {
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
    pub fn union(&self, o: &Rect) -> Rect {
        let l = self.x.min(o.x);
        let t = self.y.min(o.y);
        Rect::new(l, t, self.right().max(o.right()) - l, self.bottom().max(o.bottom()) - t)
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
            GdipSetStringFormatFlags(f, StringFormatFlagsNoWrap as i32);
        }
        Format(f)
    }
    fn measuring() -> Self {
        let mut f = null_mut();
        unsafe {
            GdipCreateStringFormat(0, 0, &mut f);
            GdipSetStringFormatFlags(f, (StringFormatFlagsNoWrap | StringFormatFlagsMeasureTrailingSpaces) as i32);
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
            GdipSetTextRenderingHint(g, TextRenderingHintAntiAliasGridFit);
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
            GdipMeasureString(self.0, t.as_ptr(), t.len() as i32, font.0, &layout, f.0, &mut out, null_mut(), null_mut())
        };
        (if s.is_empty() { 0.0 } else { out.Width as f64 }, out.Height as f64)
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
                Glyph::Bookmark => {
                    let pts = [
                        PointF { X: cx - w * 0.7, Y: cy - h },
                        PointF { X: cx + w * 0.7, Y: cy - h },
                        PointF { X: cx + w * 0.7, Y: cy + h },
                        PointF { X: cx, Y: cy + h * 0.45 },
                        PointF { X: cx - w * 0.7, Y: cy + h },
                    ];
                    let p = Path::new();
                    GdipAddPathPolygon(p.0, pts.as_ptr(), pts.len() as i32);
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
