//! The screenshot editor's state, shared by its two places (over the held
//! selection, and on a file): the annotation document, the tool and its
//! variants, the ink, a text box being typed into, its toolbar card, and
//! what each key and toolbar word does. The surfaces and the output step
//! are the owner's, in `wayland::capture_edit`.

use fs_system::capture::Region;
use fs_system::capture::annotate::{Doc, Kind, Pen, Pressed, Tool, Variant as Shape, mosaic_block};
use fs_theme::color::Rgba;
use fs_theme::palette::ColorRole;
use fs_theme::theme::Theme;
use serde_json::{Value, json};

use super::marks::{self, Cache};
use crate::paint::Kit;
use crate::scene::Bitmap;
use crate::services::capture::Prefs;
use crate::ui::el::Variant;
use crate::ui::field::{Field, Key, Modifiers, Outcome};
use crate::ui::{El, Ink, w};

/// The open popover under the toolbar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pop {
    #[default]
    None,
    Color,
    Width,
    Rect,
    Arrow,
}

impl Pop {
    pub fn as_str(self) -> &'static str {
        match self {
            Pop::None => "",
            Pop::Color => "color",
            Pop::Width => "width",
            Pop::Rect => "rect",
            Pop::Arrow => "arrow",
        }
    }
}

/// What a key, a word or a click asks of the owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// Handled here: draw again.
    Redraw,
    Done,
    Cancel,
    Save,
    Copy,
    Ocr,
    Reselect,
    Fit,
    /// Done, and the picture pinned over the screen.
    Pin,
}

/// The swatches: the table's eight and the wallpaper's `primary`, by
/// name, label and colour.
pub fn palette(theme: &Theme) -> Vec<(String, String, Rgba)> {
    let mut out: Vec<(String, String, Rgba)> = fs_theme::table()["annotate"]["colors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| Some((c["name"].as_str()?.to_owned(), c["label"].as_str()?.to_owned(), Rgba::parse(c["hex"].as_str()?)?)))
        .collect();
    out.push(("primary".into(), "Wallpaper".into(), theme.colors.get(ColorRole::Primary)));
    out
}

const TOOL_ICONS: [(Tool, &str, &str); 11] = [
    (Tool::Select, "mouse-pointer-2", "Select"),
    (Tool::Rect, "square", "Rectangle"),
    (Tool::Ellipse, "circle", "Ellipse"),
    (Tool::Arrow, "move-up-right", "Arrow"),
    (Tool::Line, "slash", "Line"),
    (Tool::Pen, "pencil", "Pen"),
    (Tool::Highlighter, "highlighter", "Highlighter"),
    (Tool::Text, "type", "Text"),
    (Tool::Marker, "list-ordered", "Numbered marker"),
    (Tool::Mosaic, "grid-3x3", "Mosaic"),
    (Tool::Spotlight, "spotlight", "Spotlight"),
];

const RECTS: [(&str, &str, bool, bool); 4] =
    [("rect-outline", "Outline", false, false), ("rect-filled", "Filled", true, false), ("rect-rounded", "Rounded", false, true), ("rect-rounded-filled", "Rounded filled", true, true)];

/// The dot each width shows, in points.
const WIDTH_DOTS: [f64; 3] = [4.0, 7.0, 11.0];

pub struct Editor {
    pub doc: Doc,
    pub tool: Tool,
    pub variant: Shape,
    pub color: String,
    pub level: usize,
    pub pop: Pop,
    /// Picture pixels per point.
    pub unit: f64,
    pub block: f64,
    pub base: Bitmap,
    pub field: Option<Field>,
    pub cache: Cache,
    /// A Copy text run in flight.
    pub reading: bool,
}

impl Editor {
    pub fn new(base: Bitmap, unit: f64, prefs: &Prefs) -> Self {
        let (w, h) = (f64::from(base.pixmap.width()), f64::from(base.pixmap.height()));
        Self {
            doc: Doc::default(),
            tool: Tool::parse(&prefs.tool).unwrap_or(Tool::Select),
            variant: Shape::default(),
            color: prefs.color.clone(),
            level: prefs.width.min(2),
            pop: Pop::None,
            unit,
            block: mosaic_block(w, h, unit),
            base,
            field: None,
            cache: Cache::default(),
            reading: false,
        }
    }

    /// The picture's whole box, in its pixels.
    pub fn bounds(&self) -> Region {
        Region::new(0.0, 0.0, f64::from(self.base.pixmap.width()), f64::from(self.base.pixmap.height()))
    }

    pub fn prefs(&self, mut prefs: Prefs) -> Prefs {
        prefs.tool = self.tool.as_str().to_owned();
        prefs.color = self.color.clone();
        prefs.width = self.level;
        prefs
    }

    pub fn ink(&self, theme: &Theme) -> [u8; 4] {
        let p = palette(theme);
        p.iter().find(|(n, ..)| *n == self.color).or(p.first()).map_or([255, 0, 0, 255], |(_, _, c)| c.to_u8())
    }

    pub fn pen(&self, theme: &Theme) -> Pen {
        Pen { tool: self.tool, variant: self.variant, color: self.ink(theme), level: self.level, unit: self.unit, block: self.block }
    }

    pub fn editing(&self) -> Option<u64> {
        self.field.as_ref().and(self.doc.editing())
    }

    fn set_tool(&mut self, t: Tool) {
        self.commit_text();
        self.tool = t;
        self.pop = Pop::None;
        if t != Tool::Select {
            self.doc.selected = None;
        }
    }

    pub fn open_text(&mut self, id: u64) {
        let text = match self.doc.shape(id).map(|s| &s.kind) {
            Some(Kind::Text { text }) => text.clone(),
            _ => return,
        };
        self.doc.edit_text(id);
        self.field = Some(Field::new(text));
    }

    pub fn commit_text(&mut self) {
        if self.field.take().is_some() || self.doc.editing().is_some() {
            self.doc.commit_text();
        }
    }

    /// A key typed while a text box is open. Escape and Return end it;
    /// anything else is the field's, so no tool letter fires.
    pub fn text_key(&mut self, key: Key, mods: Modifiers, utf8: Option<&str>) -> Outcome {
        let Some(id) = self.editing() else { return Outcome::Pass };
        let field = self.field.as_mut().expect("an open field");
        let out = field.key(key, mods, utf8.filter(|t| !t.chars().any(char::is_control)));
        if matches!(out, Outcome::Edited | Outcome::Cut(_)) {
            let text = field.text().to_owned();
            self.doc.set_text(id, &text);
        }
        out
    }

    pub fn paste(&mut self, text: &str) -> bool {
        let Some(id) = self.editing() else { return false };
        let field = self.field.as_mut().expect("an open field");
        if field.paste(&text.replace('\n', " ")) {
            let text = field.text().to_owned();
            self.doc.set_text(id, &text);
        }
        true
    }

    /// The text boxes' heights for their wrapped words.
    pub fn settle(&mut self, kit: &mut Kit) {
        let boxes: Vec<(u64, f64)> = self.doc.shapes.iter().filter(|s| matches!(s.kind, Kind::Text { .. })).map(|s| (s.id, marks::text_height(kit, s))).collect();
        for (id, h) in boxes {
            if self.doc.shape(id).is_some_and(|s| (s.rect().height - h).abs() > 0.5) {
                self.doc.set_text_height(id, h);
            }
        }
    }

    /// A press at (x, y) in picture pixels, `reach` pixels of grace: false
    /// when nothing here took it (a select press on bare picture).
    pub fn press(&mut self, x: f64, y: f64, reach: f64, theme: &Theme) -> bool {
        if self.pop != Pop::None {
            self.pop = Pop::None;
            return true;
        }
        if let Some(id) = self.editing() {
            let r = self.doc.shape(id).map(|s| s.rect()).unwrap_or(Region::new(0.0, 0.0, 0.0, 0.0));
            let outer = Region::new(r.x - reach, r.y - reach, r.width + reach * 2.0, r.height + reach * 2.0);
            let inner = Region::new(r.x + reach, r.y + reach, r.width - reach * 2.0, r.height - reach * 2.0);
            if outer.contains(x, y) && !inner.contains(x, y) {
                self.doc.grab(id, x, y);
                return true;
            }
            if r.contains(x, y) {
                return true;
            }
            self.commit_text();
            return true;
        }
        match self.doc.press(&self.pen(theme), x, y, reach) {
            Pressed::Nothing => false,
            Pressed::Text(id) => {
                self.open_text(id);
                true
            }
            _ => true,
        }
    }

    pub fn motion(&mut self, x: f64, y: f64, constrain: bool) -> bool {
        self.doc.motion(x, y, constrain)
    }

    pub fn release(&mut self) {
        let id = self.doc.release(240.0 * self.unit);
        if let Some(id) = id
            && self.field.is_none()
            && self.tool == Tool::Text
            && matches!(self.doc.shape(id).map(|s| &s.kind), Some(Kind::Text { .. }))
        {
            self.field = Some(Field::new(String::new()));
            self.doc.edit_text(id);
        }
    }

    /// A key by its name: a letter, `shift+<letter>`, `ctrl+<key>`, and
    /// the named keys.
    pub fn key(&mut self, name: &str, theme: &Theme) -> Result<Act, String> {
        let tool = |t: Tool| Some(t);
        let pick = match name {
            "v" => tool(Tool::Select),
            "r" => tool(Tool::Rect),
            "e" => tool(Tool::Ellipse),
            "a" => tool(Tool::Arrow),
            "w" => tool(Tool::Line),
            "d" => tool(Tool::Pen),
            "h" => tool(Tool::Highlighter),
            "t" => tool(Tool::Text),
            "b" => tool(Tool::Marker),
            "g" => tool(Tool::Mosaic),
            "shift+b" => tool(Tool::Spotlight),
            _ => None,
        };
        if let Some(t) = pick {
            self.set_tool(t);
            return Ok(Act::Redraw);
        }
        Ok(match name {
            "escape" if self.pop != Pop::None => {
                self.pop = Pop::None;
                Act::Redraw
            }
            "escape" if self.editing().is_some() => {
                self.commit_text();
                Act::Redraw
            }
            "escape" => Act::Cancel,
            "return" if self.editing().is_some() => {
                self.commit_text();
                Act::Redraw
            }
            "return" => Act::Done,
            "shift+d" => {
                self.set_tool(Tool::Rect);
                self.variant.filled = !self.variant.filled;
                Act::Redraw
            }
            "q" => return self.word("color", theme),
            "1" | "2" | "3" => return self.word(&format!("width-{}", name.parse::<usize>().unwrap_or(2) - 1), theme),
            "z" | "ctrl+z" => return self.word("undo", theme),
            "x" | "ctrl+shift+z" | "ctrl+y" => return self.word("redo", theme),
            "delete" | "backspace" => return self.word("delete", theme),
            "ctrl+0" => Act::Fit,
            "ctrl+c" => Act::Copy,
            "ctrl+s" => Act::Save,
            "p" => Act::Pin,
            _ => return Err(format!("unknown key {name}")),
        })
    }

    /// A toolbar control by its `screenshot tool` word.
    pub fn word(&mut self, name: &str, theme: &Theme) -> Result<Act, String> {
        if let Some(t) = Tool::parse(name) {
            let has_menu = matches!(t, Tool::Rect | Tool::Arrow);
            if self.tool == t && has_menu {
                let pop = if t == Tool::Rect { Pop::Rect } else { Pop::Arrow };
                self.pop = if self.pop == pop { Pop::None } else { pop };
            } else {
                self.set_tool(t);
            }
            return Ok(Act::Redraw);
        }
        if let Some((_, _, filled, rounded)) = RECTS.iter().find(|r| r.0 == name) {
            self.set_tool(Tool::Rect);
            self.variant.filled = *filled;
            self.variant.rounded = *rounded;
            return Ok(Act::Redraw);
        }
        Ok(match name {
            "arrow-straight" | "arrow-double" => {
                self.set_tool(Tool::Arrow);
                self.variant.double = name == "arrow-double";
                Act::Redraw
            }
            "color" => {
                self.pop = if self.pop == Pop::Color { Pop::None } else { Pop::Color };
                Act::Redraw
            }
            "width" => {
                self.pop = if self.pop == Pop::Width { Pop::None } else { Pop::Width };
                Act::Redraw
            }
            "undo" => {
                self.field = None;
                self.doc.undo();
                Act::Redraw
            }
            "redo" => {
                self.field = None;
                self.doc.redo();
                Act::Redraw
            }
            "delete" => {
                if self.editing().is_some() {
                    self.field = None;
                }
                self.doc.delete_selected();
                Act::Redraw
            }
            "ocr" => Act::Ocr,
            "save" => Act::Save,
            "copy" => Act::Copy,
            "pin" => Act::Pin,
            "reselect" => Act::Reselect,
            "fit" => Act::Fit,
            "close" | "cancel" => Act::Cancel,
            "done" => Act::Done,
            _ => {
                if let Some(c) = name.strip_prefix("color-").filter(|c| palette(theme).iter().any(|(n, ..)| n == c)) {
                    self.color = c.to_owned();
                    self.pop = Pop::None;
                    let ink = self.ink(theme);
                    self.doc.restyle(ink, self.level);
                } else if let Some(n) = name.strip_prefix("width-").and_then(|n| n.parse::<usize>().ok()).filter(|n| *n < 3) {
                    self.level = n;
                    self.pop = Pop::None;
                    let ink = self.doc.selected.and_then(|id| self.doc.shape(id)).map_or(self.ink(theme), |s| s.color);
                    self.doc.restyle(ink, n);
                } else {
                    return Err(format!("unknown tool \"{name}\""));
                }
                Act::Redraw
            }
        })
    }

    /// The tools card's row. `place` adds the way back to the selection.
    pub fn toolbar(&self, theme: &Theme, place: bool) -> El {
        let s = &theme.space;
        let mut parts = Vec::new();
        if place {
            parts.push(w::icon_button("arrow-left").on("reselect").tip("Reselect"));
            parts.push(w::separator_vertical());
        }
        for (t, glyph, label) in TOOL_ICONS {
            let glyph = match t {
                Tool::Arrow if self.variant.double => "move-diagonal",
                Tool::Rect if self.variant.rounded => "square-round-corner",
                _ => glyph,
            };
            let mut b = w::icon_toggle(glyph, self.tool == t).on(t.as_str()).tip(format!("{label} ({})", t.key()));
            if t == Tool::Rect && self.pop == Pop::Rect {
                let rows = RECTS.iter().map(|(word, text, filled, rounded)| {
                    let current = self.variant.filled == *filled && self.variant.rounded == *rounded;
                    let hint = if *word == "rect-filled" { vec![w::caption("Shift+D").ink(Ink::Muted)] } else { Vec::new() };
                    w::menu_item(s, "", *text, current, hint).on(*word)
                });
                b = b.float(w::column(0.0, rows.collect()));
            }
            if t == Tool::Arrow && self.pop == Pop::Arrow {
                let rows = [("arrow-straight", "Straight", false), ("arrow-double", "Double-headed", true)]
                    .map(|(word, text, double)| w::menu_item(s, "", text, self.variant.double == double, Vec::new()).on(word));
                b = b.float(w::column(0.0, rows.to_vec()));
            }
            parts.push(b);
        }
        parts.push(w::separator_vertical());
        let palette = palette(theme);
        let ink = palette.iter().find(|(n, ..)| *n == self.color).or(palette.first()).map_or(Rgba::BLACK, |p| p.2);
        let mut color = w::dot_menu_button(Some(ink), 14.0, self.pop == Pop::Color).on("color").tip("Colour (Q)");
        if self.pop == Pop::Color {
            let swatches = palette.iter().map(|(name, label, c)| {
                w::dot_button(Some(*c), 16.0).variant(if *name == self.color { Variant::Selected } else { Variant::Ghost }).on(format!("color-{name}")).tip(label.clone())
            });
            color = color.float(w::grid(3, s.xs, swatches.collect()));
        }
        let mut width = w::dot_menu_button(None, WIDTH_DOTS[self.level.min(2)], self.pop == Pop::Width).on("width").tip("Stroke width");
        if self.pop == Pop::Width {
            let dots = WIDTH_DOTS.iter().enumerate().map(|(i, d)| {
                w::dot_button(None, *d).variant(if i == self.level { Variant::Selected } else { Variant::Ghost }).on(format!("width-{i}")).tip(["Thin", "Medium", "Thick"][i])
            });
            width = width.float(w::row(s.xs, dots.collect()));
        }
        parts.extend([color, width, w::separator_vertical()]);
        parts.push(w::icon_button("undo-2").enabled(self.doc.undo_depth() > 0).on("undo").tip("Undo (Ctrl+Z)"));
        parts.push(w::icon_button("redo-2").enabled(self.doc.redo_depth() > 0).on("redo").tip("Redo (Ctrl+Shift+Z)"));
        parts.push(w::separator_vertical());
        parts.push(w::icon_button("scan-text").enabled(!self.reading).on("ocr").tip("Copy text"));
        parts.push(w::icon_button("download").on("save").tip("Save"));
        parts.push(w::icon_button("copy").on("copy").tip("Copy"));
        parts.push(w::icon_button("pin").on("pin").tip("Pin (P)"));
        parts.push(w::separator_vertical());
        parts.push(w::icon_button("x").on("close").tip("Cancel (Escape)"));
        parts.push(w::icon_button("check").variant(Variant::Default).on("done").tip("Done (Return)"));
        w::row(s.xs, parts)
    }

    /// The editor's part of `screenshot status`, in picture pixels.
    pub fn status(&self) -> Value {
        let shapes: Vec<Value> = self
            .doc
            .shapes
            .iter()
            .map(|s| {
                let b = s.rect();
                let mut v = json!({
                    "id": s.id,
                    "kind": s.kind.as_str(),
                    "box": {"x": b.x.round(), "y": b.y.round(), "width": b.width.round(), "height": b.height.round()},
                    "color": format!("#{:02x}{:02x}{:02x}", s.color[0], s.color[1], s.color[2]),
                    "width": s.level,
                    "points": s.points.len(),
                });
                match &s.kind {
                    Kind::Marker { number } => v["number"] = json!(number),
                    Kind::Text { text } => v["text"] = json!(text),
                    Kind::Rect { filled, rounded } => {
                        v["filled"] = json!(filled);
                        v["rounded"] = json!(rounded);
                    }
                    Kind::Arrow { double } => v["double"] = json!(double),
                    _ => {}
                }
                v
            })
            .collect();
        json!({
            "tool": self.tool.as_str(),
            "variant": {"filled": self.variant.filled, "rounded": self.variant.rounded, "double": self.variant.double},
            "color": self.color,
            "width": self.level,
            "popover": self.pop.as_str(),
            "shapes": shapes,
            "selected": self.doc.selected,
            "undo": self.doc.undo_depth(),
            "redo": self.doc.redo_depth(),
            "unit": self.unit,
            "block": self.block,
            "picture": {"width": self.base.pixmap.width(), "height": self.base.pixmap.height()},
            "text": {
                "editing": self.editing().is_some(),
                "id": self.editing(),
                "text": self.field.as_ref().map(|f| f.text().to_owned()).unwrap_or_default(),
                "caret": self.field.as_ref().map(|f| f.caret()),
            },
            "reading": self.reading,
        })
    }
}

/// A grip's side, in points, as the held region draws its own.
pub const GRIP: i32 = 8;

/// What the overlay draws over the annotations and the export leaves out:
/// the selected shape's outline and grips, and an open text box's frame
/// and caret, through `to` under `clip`.
pub fn chrome(p: &mut crate::paint::Painter, ed: &Editor, to: vello_cpu::kurbo::Affine, clip: fs_types::IRect, kit: &mut Kit, theme: &Theme) {
    let primary = theme.colors.get(ColorRole::Primary);
    let fill = theme.colors.get(ColorRole::Background);
    let line = theme.border_width.round().max(1.0) as i32;
    let saved = p.clip;
    p.clip = Some(clip);
    let boxed = |r: Region| {
        let b = to.transform_rect_bbox(vello_cpu::kurbo::Rect::new(r.x, r.y, r.right(), r.bottom()));
        fs_types::IRect::new(b.x0.round() as i32, b.y0.round() as i32, b.width().round() as i32, b.height().round() as i32)
    };
    if let Some(s) = ed.doc.selected.and_then(|id| ed.doc.shape(id)) {
        let editing = ed.editing() == Some(s.id);
        let outline = match s.kind {
            Kind::Rect { .. } | Kind::Ellipse | Kind::Mosaic { .. } | Kind::Spotlight | Kind::Text { .. } => Some(s.rect()),
            Kind::Line | Kind::Arrow { .. } => None,
            _ => Some(s.bounds()),
        };
        if let Some(r) = outline {
            let b = boxed(r);
            p.framed(fs_types::IRect::new(b.x - line, b.y - line, b.w + line * 2, b.h + line * 2), Rgba::TRANSPARENT, 0.0, primary.with_alpha(if editing { 1.0 } else { 0.7 }), line as f32);
        }
        if !editing || matches!(s.kind, Kind::Text { .. }) {
            for (_, (gx, gy)) in s.grips() {
                let c = to * vello_cpu::kurbo::Point::new(gx, gy);
                let g = fs_types::IRect::new(c.x.round() as i32 - GRIP / 2, c.y.round() as i32 - GRIP / 2, GRIP, GRIP);
                p.framed(g, fill, 2.0, primary, line as f32);
            }
        }
        if editing && let (Kind::Text { text }, Some(field)) = (&s.kind, ed.field.as_ref()) {
            let size = s.text_size();
            let style = marks::text_style(kit, size, false);
            let lines = marks::wrap(kit, text, style, s.rect().width);
            let caret = field.caret().min(text.len());
            let (i, (a, _)) = lines.ranges.iter().enumerate().rfind(|(_, (a, _))| *a <= caret).map_or((0, (0, 0)), |(i, r)| (i, *r));
            let before = f64::from(kit.shape(&text[a..caret], style).width);
            let r = s.rect();
            let x = r.x + lines.inset + before;
            let y = r.y + lines.inset + i as f64 * lines.advance + (lines.advance - size * 1.15) / 2.0;
            let top = to * vello_cpu::kurbo::Point::new(x, y);
            let bottom = to * vello_cpu::kurbo::Point::new(x, y + size * 1.15);
            let k = to.as_coeffs()[0];
            let wide = (2.0 * ed.unit * k).round().max(1.0) as i32;
            let ink = marks::rgba(s.color);
            p.rect(fs_types::IRect::new(top.x.round() as i32, top.y.round() as i32, wide, (bottom.y - top.y).round() as i32), ink, 0.0);
        }
    }
    p.clip = saved;
}
