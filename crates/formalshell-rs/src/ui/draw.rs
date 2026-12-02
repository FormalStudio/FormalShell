//! Measuring and painting each element. A container lays its children out
//! with the same arithmetic it measured them by, so a paint never disagrees
//! with the size it reported.

use std::sync::OnceLock;
use std::time::Instant;

use fs_theme::palette::ColorRole;
use fs_theme::color::Rgba;
use fs_theme::style::{BoxStyle, Line, Role};
use fs_theme::tokens::WEIGHTS;
use vello_cpu::kurbo::{Affine, Arc, BezPath, Circle, Rect, Shape};

use super::el::{CellState, Font, Kind, Ring, Size, Type, Variant, Weight};
use super::{Cx, El, Hit, HitWhat, Ink, On, Stop, boxes, irect};
use crate::motion::{Kind as Clock, PULSE_MS};
use crate::scene::{Paint, Scene};
use fs_types::IRect;
use crate::text::{self, Family, ShapedText, TextStyle};

fn px(cx: &Cx, t: Type) -> f32 {
    let f = &cx.theme.font_size;
    (match t {
        Type::Caption => f.caption,
        Type::BodySmall => f.body_small,
        Type::Body => f.body,
        Type::Subtitle => f.subtitle,
        Type::Title => f.title,
        Type::Heading => f.heading,
        Type::Display => f.display,
        Type::DisplayLarge => f.display_large,
        Type::Hero => f.display_large * 1.5,
        Type::Field => (f.base_size * fs_theme::tokens::LAUNCHER.field_size).round(),
        Type::Row => (f.base_size * fs_theme::tokens::LAUNCHER.row_size).round(),
    }) as f32
}

fn weight(w: Weight) -> f32 {
    (match w {
        Weight::Normal => WEIGHTS.normal,
        Weight::Medium => WEIGHTS.medium,
        Weight::Semibold => WEIGHTS.semibold,
        Weight::Bold => WEIGHTS.bold,
        Weight::Heavy => WEIGHTS.heavy,
    }) as f32
}

pub fn style(cx: &Cx, font: &Font) -> TextStyle {
    let family = if font.mono { cx.kit.look.mono } else { cx.kit.look.sans };
    TextStyle { family, size: px(cx, font.size), weight: weight(font.weight), tracking: 0.0, wdth: TextStyle::NORMAL_WIDTH, wght: None }
}

pub fn shape(cx: &mut Cx, s: &str, font: &Font) -> ShapedText {
    let st = style(cx, font);
    cx.kit.shape(s, st)
}

/// A Lucide glyph by name, or `distro:<os-release ID>` for that distro's
/// logo (Tux for one the table lacks).
pub fn icon(cx: &mut Cx, name: &str, size: Type) -> ShapedText {
    let g = match name.strip_prefix("distro:") {
        Some(id) => fs_theme::icons::Glyph {
            text: fs_theme::icons::distro_logo(id).unwrap_or(fs_theme::icons::TUX),
            family: fs_theme::icons::SYMBOLS_FAMILY,
        },
        None => fs_theme::icons::glyph(name),
    };
    let st = TextStyle { family: Family::Named(g.family), size: px(cx, size), weight: 400.0, tracking: 0.0, wdth: TextStyle::NORMAL_WIDTH, wght: None };
    cx.kit.shape(g.text, st)
}

/// The text cut to `max` with an ellipsis, or whole.
pub fn elided(cx: &mut Cx, s: &str, font: &Font, max: f64) -> ShapedText {
    let st = style(cx, font);
    cx.kit.elided(s, st, max)
}


/// `text` broken on spaces to lines no wider than `max`, newlines kept, the
/// last line that fits `lines` ending in an ellipsis when words are left.
fn wrapped(cx: &mut Cx, text: &str, font: &Font, max: f64, lines: usize) -> Vec<ShapedText> {
    let st = style(cx, font);
    let key = super::WrapKey { text: text.to_owned(), style: format!("{st:?}"), max: max.to_bits(), lines };
    let frame = cx.ui.frame;
    if let Some(w) = cx.ui.wraps.get_mut(&key) {
        w.seen = frame;
        if let Some(seen) = &mut cx.kit.seen
            && !seen.contains(&st)
        {
            seen.push(st);
        }
        return w.lines.clone();
    }
    let lines = wrap_now(cx, text, font, max, lines);
    cx.ui.wraps.insert(key, super::Wrapped { lines: lines.clone(), seen: frame });
    lines
}

fn wrap_now(cx: &mut Cx, text: &str, font: &Font, max: f64, lines: usize) -> Vec<ShapedText> {
    let mut out: Vec<String> = Vec::new();
    for para in text.split('\n') {
        let mut line = String::new();
        for word in para.split_whitespace() {
            let next = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
            if line.is_empty() || shape(cx, &next, font).width as f64 <= max {
                line = next;
            } else {
                out.push(std::mem::replace(&mut line, word.to_owned()));
            }
        }
        out.push(line);
    }
    let cut = out.len() > lines;
    out.truncate(lines.max(1));
    let last = out.len() - 1;
    out.iter()
        .enumerate()
        .map(|(i, l)| if i == last && cut { elided(cx, &format!("{l}\u{2026}"), font, max) } else { elided(cx, l, font, max) })
        .collect()
}

pub fn resolve(cx: &Cx, ink: Ink) -> Rgba {
    match ink {
        Ink::Fg => cx.ink.0,
        Ink::Dim => cx.ink.1,
        Ink::Muted => cx.theme.colors.get(ColorRole::MutedForeground),
        Ink::Primary => cx.theme.colors.get(ColorRole::Primary),
        Ink::Destructive => cx.theme.colors.get(ColorRole::Destructive),
        Ink::Color(c) => c,
    }
}

/// A launcher row keeps `lg` either side, the token `sm`.
fn cell_pad(s: &fs_theme::tokens::Space, state: &CellState) -> (f64, f64) {
    if let Some(inset) = state.inset {
        return inset;
    }
    let x = cell_pad_x(s, state);
    (x, x)
}

fn cell_pad_x(s: &fs_theme::tokens::Space, state: &CellState) -> f64 {
    if state.row {
        s.lg
    } else if state.card {
        s.md
    } else if state.token {
        s.sm
    } else if state.tight {
        s.xs
    } else {
        s.control_padding_x
    }
}

fn across(cx: &Cx, chip: bool, content: f64) -> f64 {
    let s = &cx.theme.space;
    (if chip { 0.0 } else { s.popup_row_height }).max(content + s.control_padding_y * 2.0)
}

fn button_metrics(cx: &mut Cx, text: &str, icon_name: &str, pad_x: f64) -> (f64, Option<ShapedText>, Option<ShapedText>) {
    let s = cx.theme.space.clone();
    let label = (!text.is_empty()).then(|| shape(cx, text, &Font { size: Type::Body, weight: Weight::Bold, mono: false }));
    let glyph = (!icon_name.is_empty()).then(|| icon(cx, icon_name, Type::Body));
    let mut w = label.as_ref().map_or(0.0, |l| l.width as f64);
    if glyph.is_some() {
        w += cx.theme.font_size.body + if label.is_some() { s.icon_gap } else { 0.0 };
    }
    (w + pad_x * 2.0, label, glyph)
}

fn width_of(el: &El, avail: f64, natural: f64) -> f64 {
    match el.width {
        Size::Fill => avail,
        Size::Px(p) => p,
        Size::Hug => natural.min(avail.max(natural)),
        Size::AtMost(_) => natural.min(avail),
    }
}

/// Child widths along a row: fixed and hugging children first, the rest
/// shared among the filling ones.
fn row_widths(cx: &mut Cx, children: &[El], inner: f64, gap: f64) -> Vec<f64> {
    let gaps = gap * children.len().saturating_sub(1) as f64;
    let mut out = vec![0.0; children.len()];
    let mut used = gaps;
    let mut fills = 0;
    for (i, c) in children.iter().enumerate() {
        match c.width {
            Size::Fill => fills += 1,
            _ => {
                let w = if let Kind::Space { along } = c.kind { along } else { measure(cx, c, inner).0 };
                let w = if let Size::AtMost(share) = c.width { w.min(inner * share) } else { w };
                out[i] = w;
                used += w;
            }
        }
    }
    let share = if fills > 0 { ((inner - used) / fills as f64).max(0.0) } else { 0.0 };
    for (i, c) in children.iter().enumerate() {
        if c.width == Size::Fill {
            out[i] = share;
        }
    }
    out
}

/// The width `el` takes with nothing in it filling: what a floating list's
/// rows need. A filling leaf (a rule, a paragraph) asks for none.
pub(super) fn hug_width(cx: &mut Cx, el: &El) -> f64 {
    let [ps, _, pe, _] = el.pad;
    let own = match &el.kind {
        Kind::Column { children, .. } => children.iter().map(|c| hug_width(cx, c)).fold(0.0, f64::max),
        Kind::Row { gap, children } => {
            let gaps = gap * children.len().saturating_sub(1) as f64;
            children.iter().map(|c| if let Kind::Space { along } = c.kind { along } else { hug_width(cx, c) }).sum::<f64>() + gaps
        }
        Kind::Cell { state, child, .. } => hug_width(cx, child) + cell_pad(&cx.theme.space, state).0 * 2.0,
        // An elided label fills its row, but its whole text is what it needs.
        Kind::Text { text, font, .. } => f64::from(shape(cx, text, font).width),
        _ => {
            return match el.width {
                Size::Fill => 0.0,
                Size::Px(p) => p,
                Size::Hug | Size::AtMost(_) => measure(cx, el, f64::from(u16::MAX)).0,
            };
        }
    };
    match el.width {
        Size::Px(p) => p,
        _ => own + ps + pe,
    }
}

/// (width, height) at `avail` wide.
pub fn measure(cx: &mut Cx, el: &El, avail: f64) -> (f64, f64) {
    let (w, h) = natural(cx, el, avail);
    (w, el.reveal.map_or(h, |r| h * r))
}

/// What `el` measures to whatever share of it shows.
fn natural(cx: &mut Cx, el: &El, avail: f64) -> (f64, f64) {
    // Containers only: they live as long as the tree being drawn, where a
    // separator painted from a temporary could reuse a freed address.
    if !matches!(el.kind, Kind::Column { .. } | Kind::Row { .. } | Kind::Grid { .. }) {
        return measure_now(cx, el, avail);
    }
    let key = (el as *const El as usize, avail.to_bits());
    if let Some(&m) = cx.ui.measured.get(&key) {
        return m;
    }
    let m = measure_now(cx, el, avail);
    cx.ui.measured.insert(key, m);
    m
}

fn measure_now(cx: &mut Cx, el: &El, avail: f64) -> (f64, f64) {
    let s = cx.theme.space.clone();
    let [ps, pt, pe, pb] = el.pad;
    let inner = (avail - ps - pe).max(0.0);
    let (nw, nh) = match &el.kind {
        Kind::Column { gap, children } => {
            let mut w: f64 = 0.0;
            let mut h = 0.0;
            for (i, c) in children.iter().enumerate() {
                let (cw, ch) = if let Kind::Space { along } = c.kind { (0.0, along) } else { measure(cx, c, inner) };
                w = w.max(cw);
                h += ch + if i > 0 { *gap } else { 0.0 };
            }
            (w, h)
        }
        Kind::Row { gap, children } => {
            let widths = row_widths(cx, children, inner, *gap);
            let mut h: f64 = 0.0;
            let mut natural = gap * children.len().saturating_sub(1) as f64;
            for (c, w) in children.iter().zip(&widths) {
                if let Kind::Space { along } = c.kind {
                    natural += along;
                    continue;
                }
                let (cw, ch) = measure(cx, c, *w);
                natural += if c.width == Size::Fill { cw.min(*w) } else { *w };
                h = h.max(ch);
            }
            (natural, h)
        }
        Kind::Grid { columns, gap, children } => {
            let n = (*columns).max(1);
            let cw = ((inner - gap * (n - 1) as f64) / n as f64).max(0.0);
            let mut h = 0.0;
            for (r, line) in children.chunks(n).enumerate() {
                let lh = line.iter().map(|c| measure(cx, c, cw).1).fold(0.0, f64::max);
                h += lh + if r > 0 { *gap } else { 0.0 };
            }
            (inner, h)
        }
        Kind::Space { along } => (*along, *along),
        Kind::Text { text, font, elide, .. } => {
            let t = shape(cx, text, font);
            let mut w = t.width as f64;
            if let Some(g) = &el.gauge {
                w = w.max(shape(cx, g, font).width as f64);
            }
            (if *elide { w.min(inner) } else { w }, t.line_height() as f64)
        }
        Kind::Para { text, font, lines, .. } => {
            let ls = wrapped(cx, text, font, inner, *lines);
            (inner, ls.iter().map(|l| l.line_height() as f64).sum())
        }
        Kind::Picture { size, .. } => *size,
        Kind::Cover { size, .. } => (*size, *size),
        Kind::Icon { name, size, .. } => {
            let t = icon(cx, name, *size);
            (px(cx, *size) as f64, t.line_height() as f64)
        }
        Kind::Marquee { text, max, .. } => {
            let t = shape(cx, text, &Font { size: Type::Body, weight: Weight::Normal, mono: false });
            ((t.width as f64).min(*max), t.line_height() as f64)
        }
        Kind::Cell { state, child, .. } => {
            let (pad_x, pad_y) = cell_pad(&s, state);
            let content_avail = (inner - pad_x * 2.0).max(0.0);
            let (cw, ch) = measure(cx, child, content_avail);
            let h = if state.card || state.group || state.glyph || state.hero { ch + pad_y * 2.0 } else { across(cx, state.chip, ch) };
            (cw + pad_x * 2.0, h)
        }
        Kind::Button { text, icon, square, menu, dot, .. } => {
            if *square {
                (s.control_height, s.control_height)
            } else {
                let chevron = if *menu { s.xs + px(cx, Type::Caption) as f64 } else { 0.0 };
                let dot = if dot.is_some() && icon.is_empty() { cx.theme.font_size.body } else { 0.0 };
                (button_metrics(cx, text, icon, s.control_padding_x).0 + chevron + dot, s.control_height)
            }
        }
        Kind::Switch { .. } => (switch_track(cx.theme).0, s.control_height),
        Kind::Track { .. } => (inner, s.track_thickness),
        Kind::Group { options, squares: true, .. } => {
            let n = options.len() as f64;
            (group_natural(cx, options) * n + s.panel_gap * (n - 1.0).max(0.0), s.panel_row)
        }
        Kind::Group { options, wrap, .. } => {
            let widest = group_natural(cx, options);
            let rows = if *wrap { group_grid(widest, options.len(), inner, s.xs).0 } else { 1 };
            (widest * options.len() as f64 + s.xs * (options.len() + 1) as f64, s.control_height * rows as f64 + s.xs * (rows + 1) as f64)
        }
        Kind::Segmented { options, icons, .. } => {
            let seg = segment_width(cx, options, icons);
            (seg * options.len() as f64 + s.xxs * 2.0, s.control_height)
        }
        Kind::Edit { size, .. } => (inner, shape(cx, "Ag", &Font { size: *size, weight: Weight::Normal, mono: false }).line_height() as f64),
        Kind::Input { error, .. } => {
            let extra = match error {
                Some(e) if !e.is_empty() => s.xs + shape(cx, e, &Font { size: Type::Caption, weight: Weight::Normal, mono: false }).line_height() as f64,
                _ => 0.0,
            };
            (inner, s.control_height + extra)
        }
        Kind::Separator { vertical, .. } => {
            let line = cx.theme.border_width + edge_width(cx);
            if *vertical { (line, s.control_height) } else { (inner, line) }
        }
        Kind::Keycap { key } => {
            let (text, glyph) = keycap(key);
            let w = if glyph.is_empty() {
                shape(cx, &text, &Font { size: Type::Caption, weight: Weight::Medium, mono: true }).width as f64
            } else {
                px(cx, Type::Caption) as f64
            };
            (s.keycap_height.max(w + s.sm * 2.0), s.keycap_height)
        }
        Kind::Ordinal { .. } => (s.lg * 2.0, s.lg * 2.0),
        Kind::Swatch { w, h, .. } => (*w, *h),
        Kind::Ring { indicator: false, .. } => (s.control_height, s.control_height),
        Kind::Ring { indicator: true, .. } => (INDICATOR, INDICATOR),
        Kind::Sparkline(_) => (inner, s.control_height),
        Kind::Matrix { rows } => {
            let side = matrix_module(inner, rows.len()) * rows.len() as f64;
            (inner, side)
        }
        Kind::Custom(w) => w.measure(cx, inner),
    };
    let w = match el.kind {
        Kind::Grid { .. } | Kind::Track { .. } | Kind::Input { .. } | Kind::Edit { .. } | Kind::Sparkline(_) | Kind::Matrix { .. } => avail,
        _ => width_of(el, avail, nw + ps + pe),
    };
    (w, el.height.unwrap_or(nh) + pt + pb)
}

fn edge_width(cx: &Cx) -> f64 {
    cx.theme.box_style(Role::Separator, None).edge.map_or(0.0, |l| l.width)
}

/// One segment's own width: its label and icon inside the control
/// padding, or, an icon alone, a square as tall as the chip.
fn segment_own(cx: &mut Cx, label: &str, icon: &str) -> f64 {
    let s = cx.theme.space;
    if label.is_empty() && !icon.is_empty() {
        return s.control_height - s.xxs * 2.0;
    }
    let text = shape(cx, label, &Font { size: Type::Body, weight: Weight::Bold, mono: false }).width as f64;
    let glyph = if icon.is_empty() { 0.0 } else { cx.theme.font_size.body + if label.is_empty() { 0.0 } else { s.icon_gap } };
    (text + glyph).ceil() + s.control_padding_x * 2.0
}

fn segment_width(cx: &mut Cx, options: &[String], icons: &[String]) -> f64 {
    (0..options.len()).map(|i| segment_own(cx, &options[i], icons.get(i).map_or("", String::as_str))).fold(0.0, f64::max)
}

/// Each segment's offset and width across `width`: equal while the widest
/// label fits an equal share, otherwise each as wide as its own label with
/// the slack shared out, so a long label does not push the row past its
/// parent.
fn segment_spans(cx: &mut Cx, options: &[String], icons: &[String], width: f64) -> Vec<(f64, f64)> {
    let n = options.len().max(1) as f64;
    let equal = width / n;
    if equal >= segment_width(cx, options, icons) {
        return (0..options.len()).map(|i| (equal * i as f64, equal)).collect();
    }
    let own: Vec<f64> = (0..options.len()).map(|i| segment_own(cx, &options[i], icons.get(i).map_or("", String::as_str))).collect();
    let slack = ((width - own.iter().sum::<f64>()) / n).max(0.0);
    let mut x = 0.0;
    own.iter()
        .map(|w| {
            let span = (x, w + slack);
            x += w + slack;
            span
        })
        .collect()
}

/// The text on the cap, or the icon an arrow takes.
pub fn keycap(key: &str) -> (String, &'static str) {
    let raw = key.trim();
    let low = raw.to_lowercase();
    let icon = match low.as_str() {
        // The launcher's foot draws its keys as glyphs.
        "enter-glyph" => "corner-down-left",
        "tab-glyph" => "arrow-right-to-line",
        "shift-glyph" => "arrow-big-up",
        // The Cmd-position key, as a Mac app's menu marks it.
        "super-glyph" => "command",
        "up" => "arrow-up",
        "down" => "arrow-down",
        "left" => "arrow-left",
        "right" => "arrow-right",
        _ => "",
    };
    if !icon.is_empty() {
        return (String::new(), icon);
    }
    let name = match low.as_str() {
        "super" | "mod4" => "Super",
        "alt" | "mod1" => "Alt",
        "ctrl" | "control" => "Ctrl",
        "shift" => "Shift",
        "enter" | "return" => "Enter",
        "escape" | "esc" => "Esc",
        "tab" => "Tab",
        "space" => "Space",
        "backspace" => "Backspace",
        "delete" | "del" => "Del",
        "pageup" => "PgUp",
        "pagedown" => "PgDn",
        "home" => "Home",
        "end" => "End",
        _ => "",
    };
    if !name.is_empty() {
        return (name.into(), "");
    }
    if raw.chars().count() == 1 {
        return (raw.to_uppercase(), "");
    }
    (raw.into(), "")
}

/// A chord as the keys it presses.
pub fn split_chord(chord: &str) -> Vec<String> {
    let s = chord.trim();
    if s.is_empty() {
        return Vec::new();
    }
    if s == "+" {
        return vec!["+".into()];
    }
    let parts: Vec<&str> = s.split('+').collect();
    let mut out = Vec::new();
    for (i, p) in parts.iter().enumerate() {
        let p = p.trim();
        if !p.is_empty() {
            out.push(p.to_owned());
        } else if i == parts.len() - 1 && i > 0 {
            out.push("+".into());
        }
    }
    out
}

fn child_path(path: &str, el: &El, i: usize) -> String {
    match &el.key {
        Some(k) => format!("{path}/{k}"),
        None => format!("{path}/{i}"),
    }
}

/// Paints `el` into `rect` (its full measured box, padding included).
pub fn paint(cx: &mut Cx, el: &El, rect: Rect, path: &str) {
    paint_node(cx, el, rect, path);
    if let Some(list) = &el.float {
        cx.float(rect, (**list).clone(), format!("{path}/float"));
    }
}

fn paint_node(cx: &mut Cx, el: &El, rect: Rect, path: &str) {
    let pulse = el.pulse && cx.theme.motion_enabled;
    if let Some(share) = el.reveal.filter(|r| *r < 1.0) {
        if share <= 0.0 {
            return offscreen(cx, el, rect, path);
        }
        let saved = cx.clip;
        let cut = irect(rect);
        cx.clip = Some(saved.map_or(cut, |c| c.intersect(&cut)));
        paint_shown(cx, el, rect, path, pulse);
        cx.clip = saved;
        return;
    }
    paint_shown(cx, el, rect, path, pulse);
}

fn paint_shown(cx: &mut Cx, el: &El, rect: Rect, path: &str, pulse: bool) {
    if !pulse && el.swap.is_none() && el.badge.is_none() && el.fade.is_none() {
        return paint_body(cx, el, rect, path);
    }
    let saved = cx.alpha;
    let mut rect = rect;
    if let Some(f) = el.fade {
        cx.alpha *= f.clamp(0.0, 1.0);
    }
    if pulse {
        let born = cx.born(path);
        cx.animate();
        cx.alpha *= crate::motion::breathe(born, cx.now);
    }
    if let Some(token) = el.swap {
        let (progress, sign) = cx.swap(path, token);
        let dx = (1.0 - progress) * sign * cx.theme.space.md;
        cx.alpha *= progress as f32;
        rect = Rect::new(rect.x0 + dx, rect.y0, rect.x1 + dx, rect.y1);
    }
    paint_body(cx, el, rect, path);
    if let Some(name) = el.badge {
        badge(cx, rect, name, path);
    }
    cx.alpha = saved;
}

/// The source mark riding a slot's corner: a caption-sized disc in the
/// background colour keeping the glyph readable over the picture under it,
/// reaching `xxs` past the slot.
fn badge(cx: &mut Cx, rect: Rect, name: &str, path: &str) {
    let d = cx.theme.font_size.caption;
    let xxs = cx.theme.space.xxs;
    let disc = IRect::new((rect.x1 + xxs - d).round() as i32, (rect.y1 + xxs - d).round() as i32, d.round() as i32, d.round() as i32);
    let glyph = icon(cx, name, Type::Caption);
    let fill = cx.a(cx.theme.colors.get(ColorRole::Background));
    let ink = cx.a(cx.theme.colors.get(ColorRole::MutedForeground));
    let at = (disc.x + (disc.w - glyph.width) / 2, disc.y + (disc.h - glyph.line_height()) / 2);
    let mut p = cx.painter(&format!("{path}/badge"));
    p.rect(disc, fill, disc.w as f32 / 2.0);
    p.text(&glyph, at, ink, &[]);
    let last = p.last();
    p.finish();
    cx.done(last);
}

fn stop(cx: &mut Cx, el: &El, inner: Rect) {
    let Some(key) = &el.stop else { return };
    let radius = stop_radius(cx, el, inner.height());
    // A squares group's stop is the square the cursor is on, so the halo
    // marks one option rather than the row.
    let rect = match &el.kind {
        Kind::Group { options, cursor_index, squares: true, .. } => {
            let (gap, n) = (cx.theme.space.panel_gap, options.len().max(1));
            let bw = ((inner.width() - gap * (n - 1) as f64) / n as f64).max(0.0);
            let x = inner.x0 + (bw + gap) * (*cursor_index).min(n - 1) as f64;
            Rect::new(x, inner.y0, x + bw, inner.y1)
        }
        _ => inner,
    };
    cx.stop(Stop { key: key.clone(), rect: irect(rect), radius });
}

/// A culled child's stops, and the list it floats: a menu stays open while
/// its trigger is scrolled out of the viewport.
fn offscreen(cx: &mut Cx, el: &El, rect: Rect, path: &str) {
    offscreen_stops(cx, el, rect, path);
    if let Some(list) = &el.float {
        cx.float(rect, (**list).clone(), format!("{path}/float"));
    }
}

/// The stops of a subtree the clip culls, laid out as `paint_body` lays
/// them, with nothing drawn.
pub(super) fn offscreen_stops(cx: &mut Cx, el: &El, rect: Rect, path: &str) {
    let [ps, pt, pe, pb] = el.pad;
    let inner = Rect::new(rect.x0 + ps, rect.y0 + pt, rect.x1 - pe, rect.y1 - pb);
    stop(cx, el, inner);
    match &el.kind {
        Kind::Column { gap, children } => {
            let mut y = inner.y0;
            for (i, c) in children.iter().enumerate() {
                if i > 0 {
                    y += gap;
                }
                if let Kind::Space { along } = c.kind {
                    y += along;
                    continue;
                }
                let (cw, ch) = measure(cx, c, inner.width());
                let x = if c.centred { inner.x0 + (inner.width() - cw) / 2.0 } else { inner.x0 };
                offscreen(cx, c, Rect::new(x, y, x + cw, y + ch), &child_path(path, c, i));
                y += ch;
            }
        }
        Kind::Row { gap, children } => {
            let widths = row_widths(cx, children, inner.width(), *gap);
            let mut x = inner.x0;
            for (i, (c, w)) in children.iter().zip(widths).enumerate() {
                let (cw, ch) = measure(cx, c, w);
                let cw = if c.width == Size::Fill { w } else { cw };
                let y = if el.top { inner.y0 } else { inner.y0 + (inner.height() - ch) / 2.0 };
                offscreen(cx, c, Rect::new(x, y, x + cw, y + ch), &child_path(path, c, i));
                x += w + gap;
            }
        }
        Kind::Grid { columns, gap, children } => {
            let n = (*columns).max(1);
            let cw = ((inner.width() - gap * (n - 1) as f64) / n as f64).max(0.0);
            let mut y = inner.y0;
            for (r, line) in children.chunks(n).enumerate() {
                let lh = line.iter().map(|c| measure(cx, c, cw).1).fold(0.0, f64::max);
                for (k, c) in line.iter().enumerate() {
                    let x = inner.x0 + (cw + gap) * k as f64;
                    let (w, h) = measure(cx, c, cw);
                    offscreen(cx, c, Rect::new(x, y, x + w, y + h), &child_path(path, c, r * n + k));
                }
                y += lh + gap;
            }
        }
        Kind::Cell { state, child, .. } => {
            let (pad_x, _) = cell_pad(&cx.theme.space, state);
            let content_w = (inner.width() - pad_x * 2.0).max(0.0);
            let (cw, ch) = measure(cx, child, content_w);
            let cw = if child.width == Size::Fill { content_w } else { cw };
            let y = inner.y0 + (inner.height() - ch) / 2.0;
            offscreen(cx, child, Rect::new(inner.x0 + pad_x, y, inner.x0 + pad_x + cw, y + ch), &format!("{path}/0"));
        }
        _ => {}
    }
}

fn paint_body(cx: &mut Cx, el: &El, rect: Rect, path: &str) {
    let [ps, pt, pe, pb] = el.pad;
    let inner = Rect::new(rect.x0 + ps, rect.y0 + pt, rect.x1 - pe, rect.y1 - pb);
    if cx.clip.is_some_and(|c| !c.intersects(&irect(rect).union(&IRect::new(irect(rect).x - 4, irect(rect).y - 4, irect(rect).w + 8, irect(rect).h + 8)))) {
        // Wholly outside the clip: its nodes go dark and nothing is hit,
        // but its stops stay, so the keys can walk onto a row the
        // viewport does not reach yet.
        offscreen_stops(cx, el, rect, path);
        return;
    }
    stop(cx, el, inner);
    let stop_key = el.stop.clone();
    match &el.kind {
        Kind::Column { gap, children } => {
            let mut y = inner.y0;
            for (i, c) in children.iter().enumerate() {
                if i > 0 {
                    y += gap;
                }
                if let Kind::Space { along } = c.kind {
                    y += along;
                    continue;
                }
                let (cw, ch) = measure(cx, c, inner.width());
                let x = if c.centred { inner.x0 + (inner.width() - cw) / 2.0 } else { inner.x0 };
                paint(cx, c, Rect::new(x, y, x + cw, y + ch), &child_path(path, c, i));
                y += ch;
            }
        }
        Kind::Row { gap, children } => {
            let widths = row_widths(cx, children, inner.width(), *gap);
            let mut x = inner.x0;
            for (i, (c, w)) in children.iter().zip(widths).enumerate() {
                if let Kind::Space { .. } = c.kind {
                    x += w + gap;
                    continue;
                }
                let (cw, ch) = measure(cx, c, w);
                let cw = if c.width == Size::Fill { w } else { cw };
                let ch = if c.stretch { ch.max(inner.height()) } else { ch };
                let y = if el.top { inner.y0 } else { inner.y0 + (inner.height() - ch) / 2.0 };
                paint(cx, c, Rect::new(x, y, x + cw, y + ch), &child_path(path, c, i));
                x += w + gap;
            }
        }
        Kind::Grid { columns, gap, children } => {
            let n = (*columns).max(1);
            let cw = ((inner.width() - gap * (n - 1) as f64) / n as f64).max(0.0);
            let mut y = inner.y0;
            for (r, line) in children.chunks(n).enumerate() {
                let lh = line.iter().map(|c| measure(cx, c, cw).1).fold(0.0, f64::max);
                for (k, c) in line.iter().enumerate() {
                    let x = inner.x0 + (cw + gap) * k as f64;
                    let (w, h) = measure(cx, c, cw);
                    paint(cx, c, Rect::new(x, y, x + w, y + h), &child_path(path, c, r * n + k));
                }
                y += lh + gap;
            }
        }
        Kind::Space { .. } => {}
        Kind::Text { text, font, ink, elide } => {
            let st = style(cx, font);
            let t = if *elide { cx.kit.elided(text, st, inner.width()) } else { cx.kit.shape(text, st) };
            let color = resolve(cx, *ink);
            let color = cx.color(&format!("{path}.ink"), color);
            let color = cx.a(color);
            let y = (inner.y0 + (inner.height() - t.line_height() as f64) / 2.0).round() as i32;
            let x = if el.mid {
                inner.x0 + (inner.width() - t.width as f64) / 2.0
            } else if el.end {
                inner.x1 - t.width as f64
            } else {
                inner.x0
            };
            let mut p = cx.painter(path);
            p.text(&t, (x.round() as i32, y), color, &[]);
            let last = p.last();
            p.finish();
            cx.done(last);
        }
        Kind::Para { text, font, ink, lines } => {
            let ls = wrapped(cx, text, font, inner.width(), *lines);
            let color = resolve(cx, *ink);
            let color = cx.color(&format!("{path}.ink"), color);
            let color = cx.a(color);
            let mut y = inner.y0.round() as i32;
            let mut p = cx.painter(path);
            for l in &ls {
                p.text(l, (inner.x0.round() as i32, y), color, &[]);
                y += l.line_height();
            }
            let last = p.last();
            p.finish();
            cx.done(last);
        }
        Kind::Picture { pic, checked, ringed, badge, well, .. } => {
            let alpha = cx.alpha;
            let r = irect(inner);
            let check = checked.then(|| icon(cx, "check", Type::Body));
            let badge = badge.map(|name| icon(cx, name, Type::Body));
            let t = cx.theme;
            let (ring, disc, ink) = (cx.a(t.colors.get(ColorRole::Card)), cx.a(t.colors.get(ColorRole::Primary)), cx.a(t.colors.get(ColorRole::PrimaryForeground)));
            let (plate, plate_ink) = (cx.a(t.colors.get(ColorRole::Card).with_alpha(0.8)), cx.a(t.colors.get(ColorRole::Foreground)));
            let (outline, gap) = (cx.a(t.colors.get(ColorRole::Ring)), cx.a(t.colors.get(ColorRole::Card)));
            let field = cx.a(t.colors.get(ColorRole::Muted));
            let (d, inset, bw) = ((t.space.control_height - 8.0).round() as i32, t.space.sm.round() as i32, (t.border_width * 2.0).round() as i32);
            let mut p = cx.painter(path);
            match &pic.0 {
                Some(image) => centred(&mut p, image, r, alpha),
                None if *well => p.framed(r, field, t.radii.lg as f32, Rgba::TRANSPARENT, 0.0),
                None => {}
            }
            let (w, h) = pic.0.as_ref().map_or((r.w, r.h), |i| i.size());
            let (x0, y0) = (r.x + (r.w - w) / 2, r.y + (r.h - h) / 2);
            if *ringed {
                // Inside the picture's own edge, so the keyboard's ring round
                // the tile never lands on it; the card's line between keeps
                // the ring off a picture its colour was taken from.
                let radius = t.radii.lg as f32;
                p.framed(IRect::new(x0, y0, w, h), Rgba::TRANSPARENT, radius, outline, bw as f32);
                p.framed(IRect::new(x0 + bw, y0 + bw, w - bw * 2, h - bw * 2), Rgba::TRANSPARENT, (radius - bw as f32).max(0.0), gap, bw as f32);
            }
            if let Some(glyph) = badge {
                let at = IRect::new(x0 + inset, y0 + inset, d, d);
                p.rect(at, plate, d as f32 / 2.0);
                p.text(&glyph, (at.x + (d - glyph.width) / 2, at.y + (d - glyph.line_height()) / 2), plate_ink, &[]);
            }
            if let Some(glyph) = check {
                let at = IRect::new(x0 + w - inset - d, y0 + h - inset - d, d, d);
                // A disc of primary sits on the very picture primary was
                // taken from, so a ring of the card keeps it apart.
                p.rect(IRect::new(at.x - bw, at.y - bw, d + bw * 2, d + bw * 2), ring, (d + bw * 2) as f32 / 2.0);
                p.rect(at, disc, d as f32 / 2.0);
                p.text(&glyph, (at.x + (d - glyph.width) / 2, at.y + (d - glyph.line_height()) / 2), ink, &[]);
            }
            let last = p.last();
            p.finish();
            cx.done(last);
        }
        Kind::Cover { pic, size } => {
            let t = cx.theme;
            let radius = t.cover_radius(*size) as f32;
            let bw = t.border_width;
            let (well, line) = (cx.a(t.colors.get(ColorRole::Muted)), cx.a(t.colors.get(ColorRole::Border)));
            let alpha = cx.alpha;
            let r = irect(inner);
            let mut p = cx.painter(path);
            p.framed(r, well, radius, Rgba::TRANSPARENT, 0.0);
            if let Some(image) = &pic.0 {
                centred(&mut p, image, r, alpha);
            }
            p.framed(r, Rgba::TRANSPARENT, radius, line, bw as f32);
            let last = p.last();
            p.finish();
            cx.done(last);
        }
        Kind::Icon { name, size, ink } => {
            let t = icon(cx, name, *size);
            let color = cx.a(resolve(cx, *ink));
            let x = (inner.x0 + (inner.width() - t.width as f64) / 2.0).round() as i32;
            let y = (inner.y0 + (inner.height() - t.line_height() as f64) / 2.0).round() as i32;
            let mut p = cx.painter(path);
            p.text(&t, (x, y), color, &[]);
            let last = p.last();
            p.finish();
            cx.done(last);
        }
        Kind::Marquee { text, ink, .. } => marquee(cx, inner, text, *ink, path),
        Kind::Cell { state, interactive, child } => cell(cx, el, inner, *state, *interactive, child, path, stop_key),
        Kind::Button { variant, text, icon, enabled, square, menu, dot } => {
            button(cx, el, inner, *variant, (text, icon, *menu, *dot), *enabled, *square, path, None, stop_key, None)
        }
        Kind::Switch { checked, enabled } => switch(cx, el, inner, *checked, *enabled, path, stop_key),
        Kind::Track { value, notch, interactive } => track(cx, el, inner, *value, *notch, *interactive, path, stop_key),
        Kind::Group { options, index, squares: true, .. } => squares(cx, el, inner, options, *index, path, stop_key),
        Kind::Group { options, index, exclusive, cursor_index, wrap, .. } => {
            group(cx, el, inner, options, *index, *exclusive, *cursor_index, *wrap, path, stop_key)
        }
        Kind::Segmented { options, index, icons, tips } => segmented(cx, el, inner, (options, icons, tips), *index, path, stop_key),
        Kind::Input { text, placeholder, focused, error, caret } => {
            let end = text.chars().count();
            let caret = focused.then(|| caret.unwrap_or((end, end)));
            input(cx, inner, text, placeholder, caret, error.as_deref(), path)
        }
        Kind::Edit { text, placeholder, caret, size } => {
            let font = Font { size: *size, weight: Weight::Normal, mono: false };
            let room = irect(inner);
            // The launcher's field: a caret twice the hairline in the
            // wallpaper colour, as the mockup draws it.
            let bold = (cx.theme.border_width.max(1.0) * 2.0) as i32;
            let line = line_parts(cx, text, placeholder, Some(*caret), &font, room.w, bold);
            let ty = room.y + (room.h - line.shown.line_height()) / 2;
            let t = cx.theme;
            let alpha = cx.alpha;
            let mut p = cx.painter(path);
            paint_line(&mut p, t, &line, (room.x, ty), room, alpha, (bold, ColorRole::Primary));
            let last = p.last();
            p.finish();
            cx.done(last);
        }
        Kind::Separator { vertical, bleed, .. } => {
            let b = cx.theme.box_style(Role::Separator, None);
            let bw = cx.theme.border_width;
            let fill = cx.a(b.fill);
            let edge = b.edge.clone().map(|l| (cx.a(l.color), l.width));
            let r = if *vertical {
                IRect::new(inner.x0.round() as i32, inner.y0.round() as i32, bw as i32, inner.height().round() as i32)
            } else {
                IRect::new((inner.x0 - bleed).round() as i32, inner.y0.round() as i32, (inner.width() + bleed * 2.0).round() as i32, bw as i32)
            };
            let mut p = cx.painter(path);
            p.rect(r, fill, 0.0);
            if let Some((c, w)) = edge {
                let w = w.round() as i32;
                let e = if *vertical { IRect::new(r.right(), r.y, w, r.h) } else { IRect::new(r.x, r.bottom(), r.w, w) };
                p.rect(e, c, 0.0);
            }
            let last = p.last();
            p.finish();
            cx.done(last);
        }
        Kind::Keycap { key } => {
            let b = cx.theme.box_style(Role::Keycap, None);
            let ink = if b.ink.a > 0.0 { b.ink } else { cx.theme.colors.get(ColorRole::MutedForeground) };
            let ink = cx.a(ink);
            let (text, glyph) = keycap(key);
            let t = if glyph.is_empty() {
                shape(cx, &text, &Font { size: Type::Caption, weight: Weight::Medium, mono: true })
            } else {
                icon(cx, glyph, Type::Caption)
            };
            let r = irect(inner);
            let radius = cx.theme.box_radius(&b, r.h as f64);
            let alpha = cx.alpha;
            let x = r.x + (r.w - t.width) / 2;
            let y = r.y + (r.h - t.line_height()) / 2;
            let mut p = cx.painter(path);
            boxes::paint(&mut p, r, &b, radius, alpha, 0.0);
            p.text(&t, (x, y), ink, &[]);
            let last = p.last();
            p.finish();
            cx.done(last);
        }
        Kind::Ordinal { n } => {
            let t = shape(cx, &n.to_string(), &Font { size: Type::Caption, weight: Weight::Semibold, mono: true });
            let line = cx.a(cx.theme.colors.get(ColorRole::Border));
            let ink = cx.a(cx.theme.colors.get(ColorRole::MutedForeground));
            let bw = cx.theme.border_width as f32;
            let r = irect(inner);
            let at = (r.x + (r.w - t.width) / 2, r.y + (r.h - t.line_height()) / 2);
            let mut p = cx.painter(path);
            p.framed(r, Rgba::TRANSPARENT, r.w.min(r.h) as f32 / 2.0, line, bw);
            p.text(&t, at, ink, &[]);
            let last = p.last();
            p.finish();
            cx.done(last);
        }
        Kind::Swatch { color, radius, border, .. } => {
            let line = cx.theme.colors.get(ColorRole::Border);
            let bw = if *border { cx.theme.border_width as f32 } else { 0.0 };
            let (fill, line) = (cx.a(*color), cx.a(line));
            let mut p = cx.painter(path);
            p.framed(irect(inner), fill, *radius as f32, line, bw);
            let last = p.last();
            p.finish();
            cx.done(last);
        }
        Kind::Ring { ring: r, indicator: false } => ring(cx, inner, *r, path),
        Kind::Ring { ring: r, indicator: true } => indicator(cx, inner, *r, path),
        Kind::Sparkline(series) => sparkline(cx, inner, series, path),
        Kind::Matrix { rows } => matrix(cx, inner, rows, path),
        Kind::Custom(w) => w.paint(cx, inner, path),
    }
    if let Some(on) = &el.on
        && !matches!(el.kind, Kind::Cell { .. } | Kind::Button { .. } | Kind::Switch { .. } | Kind::Track { .. } | Kind::Group { .. } | Kind::Segmented { .. })
    {
        cx.hit(Hit { rect: irect(inner), path: path.into(), on: Some(on.clone()), tip: el.tip.clone(), stop: None, what: HitWhat::Click });
    } else if el.on.is_none() && el.tip.is_some() && !matches!(el.kind, Kind::Cell { .. } | Kind::Button { .. }) {
        cx.hit(Hit { rect: irect(inner), path: path.into(), on: None, tip: el.tip.clone(), stop: None, what: HitWhat::Hover });
    }
}

fn centred(p: &mut crate::paint::Painter, image: &crate::scene::Bitmap, r: IRect, alpha: f32) {
    let (w, h) = image.size();
    p.image(image, (r.x + (r.w - w) / 2, r.y + (r.h - h) / 2), alpha);
}

fn stop_radius(cx: &Cx, el: &El, h: f64) -> f64 {
    match &el.kind {
        Kind::Cell { state, .. } if state.group => cx.theme.box_radius(&cx.theme.box_style(Role::PanelGroup, None), h),
        Kind::Cell { .. } => cx.theme.box_radius(&cx.theme.box_style(Role::Cell, None), h),
        Kind::Track { .. } => cx.theme.box_radius(&cx.theme.box_style(Role::TrackGroove, None), h),
        Kind::Group { .. } | Kind::Segmented { .. } => cx.theme.box_radius(&cx.theme.box_style(Role::Trough, None), h),
        Kind::Switch { .. } => cx.theme.box_radius(&cx.theme.box_style(Role::SwitchTrack, Some("off")), switch_track(cx.theme).1),
        _ => cx.theme.radii.md,
    }
}

/// A cell's box over its states, with the cursor and the hover wash.
#[allow(clippy::too_many_arguments)]
fn cell(cx: &mut Cx, el: &El, r: Rect, state: CellState, interactive: bool, child: &El, path: &str, stop: Option<On>) {
    let t = cx.theme;
    let owned = cx.fill_owned();
    let fill_state = if state.active {
        "active"
    } else if state.selected && !owned {
        "selected"
    } else if state.open {
        "ghostOpen"
    } else if state.ghost {
        "ghost"
    } else {
        "rest"
    };
    let border_state = if state.destructive {
        "destructive"
    } else if state.warning {
        "warning"
    } else if state.ghost {
        "ghost"
    } else {
        "rest"
    };
    let hovered = !state.disabled && (state.hovered || (interactive && cx.hover(path)));
    let mut b = if state.hero {
        t.box_style(Role::Hero, None)
    } else if state.group && state.open {
        BoxStyle { radius: t.box_style(Role::PanelGroup, None).radius, ..t.box_style(Role::PanelChip, Some("on")) }
    } else if state.group {
        t.box_style(Role::PanelGroup, Some(if hovered { "hover" } else { "rest" }))
    } else if state.glyph {
        t.box_style(Role::PanelChip, Some(if state.open { "on" } else { "rest" }))
    } else if state.card {
        t.box_style(Role::Card, None)
    } else if state.token {
        t.box_style(Role::LauncherToken, None)
    } else if state.row {
        let mut b = t.box_style(Role::LauncherRow, Some(if state.selected && !owned { "selected" } else { "rest" }));
        if state.destructive {
            b.border = t.box_style(Role::Cell, Some("destructive")).border;
        }
        b
    } else {
        let mut b = t.box_style(Role::Cell, Some(fill_state));
        let rest_border = t.box_style(Role::Cell, None).border.map_or(Rgba::TRANSPARENT, |l| l.color);
        b.border = Some(t.box_style(Role::Cell, Some(border_state)).border.unwrap_or(Line { color: rest_border, width: 0.0 }));
        b
    };
    let washing = hovered && !state.active && !state.selected;
    let pressed = washing && !state.row && interactive && cx.pressed(path);
    b.wash = t.box_style(if state.row { Role::LauncherRow } else { Role::Cell }, Some(if pressed { "press" } else { "hover" })).wash;
    let (_, ring) = cx.cursor(stop.as_deref());
    let ring = (ring || state.cursor) && !owned && !state.row;
    let b = t.with_cursor(b, ring, !cx.halo_owned() || state.cursor);
    let ri = irect(r);
    let radius = if state.round { ri.w.min(ri.h) as f64 / 2.0 } else if state.small { t.radii.sm } else { t.box_radius(&b, ri.h as f64) };
    let fill = cx.color(&format!("{path}.fill"), b.fill);
    let border = b.border.clone().map(|l| Line { color: cx.color(&format!("{path}.border"), l.color), width: l.width });
    let b = BoxStyle { fill, border, ..b };
    let wash_clock = if state.row { Clock::EffectsFast } else { Clock::Effects };
    let wash = cx.tween(&format!("{path}.wash"), if washing { 1.0 } else { 0.0 }, wash_clock) as f32;
    let fg = if state.token {
        b.ink
    } else if state.row && !state.destructive {
        t.colors.get(ColorRole::Foreground)
    } else if state.active {
        t.colors.get(ColorRole::PrimaryForeground)
    } else if state.destructive {
        t.colors.get(ColorRole::Destructive)
    } else if state.warning {
        t.colors.get(ColorRole::Warning)
    } else if state.selected {
        t.colors.get(ColorRole::AccentForeground)
    } else {
        t.colors.get(ColorRole::Foreground)
    };
    let dim = if (state.active || state.selected) && !state.row { fg } else { t.colors.get(ColorRole::MutedForeground) };
    let fg = cx.color(&format!("{path}.fg"), fg);
    let dim = cx.color(&format!("{path}.dim"), dim);
    let alpha = cx.alpha;
    let base = b.border.as_ref().map_or(Rgba::TRANSPARENT, |l| l.color);
    let mut rim = if state.card { cx.take_rim(path, ri, base) } else { None };
    if state.card {
        cx.ui.cards.push(ri);
    }
    if state.group && let Some(key) = &el.key {
        cx.ui.keyed.push((key.clone(), ri));
    }
    let now = cx.now;
    let mut p = cx.painter(path);
    let spot = boxes::paint_rimmed(&mut p, ri, &b, radius, alpha, wash, rim.as_mut().map(|r| (r, now, vello_cpu::kurbo::Affine::IDENTITY)));
    let last = p.last();
    p.finish();
    if let Some(rim) = rim {
        cx.put_rim(path, rim, spot);
    }
    cx.done(last);

    let (pad_x, _) = cell_pad(&cx.theme.space, &state);
    let content_w = (r.width() - pad_x * 2.0).max(0.0);
    let (cw, ch) = measure(cx, child, content_w);
    let cw = if child.width == Size::Fill { content_w } else { cw };
    let y = r.y0 + (r.height() - ch) / 2.0;
    let saved = cx.ink;
    cx.ink = (fg, dim);
    let under = cx.hits_len();
    paint(cx, child, Rect::new(r.x0 + pad_x, y, r.x0 + pad_x + cw, y + ch), &format!("{path}/0"));
    cx.ink = saved;
    if interactive || el.on.is_some() || el.tip.is_some() {
        let what = if el.on.is_some() { HitWhat::Click } else { HitWhat::Hover };
        cx.hit_at(under, Hit { rect: ri, path: path.into(), on: el.on.clone(), tip: el.tip.clone(), stop, what });
    }
}

#[allow(clippy::too_many_arguments)]
fn button(
    cx: &mut Cx,
    el: &El,
    r: Rect,
    variant: Variant,
    (text, icon_name, menu, dot): (&str, &str, bool, Option<super::el::Dot>),
    enabled: bool,
    square: bool,
    path: &str,
    radius: Option<f64>,
    stop: Option<On>,
    pick: Option<(usize, bool)>,
) {
    let t = cx.theme;
    let hovered = enabled && cx.hover(path);
    let state = if cx.pressed(path) { "press" } else if hovered { "hover" } else { "rest" };
    let mut b = t.box_style(variant.role(), Some(state));
    let held = b.wash.or(t.box_style(variant.role(), Some("hover")).wash);
    let (_, ring) = match pick {
        Some((_, on)) => (on, on && cx.ui_ring()),
        None => cx.cursor(stop.as_deref()),
    };
    b = t.with_cursor(b, ring, !cx.halo_owned());
    let washing = b.wash.is_some();
    b.wash = held;
    let ri = irect(r);
    let radius = radius.unwrap_or_else(|| t.box_radius(&b, ri.h as f64));
    // A press lands under the finger; a click is over before a crossfade
    // into it would show. The release eases back on the usual clock.
    let fill = if cx.pressed(path) { cx.color_now(&format!("{path}.fill"), b.fill) } else { cx.color(&format!("{path}.fill"), b.fill) };
    let border = b.border.clone().map(|l| Line { color: cx.color(&format!("{path}.border"), l.color), width: l.width });
    let b = BoxStyle { fill, border, ..b };
    let wash = cx.tween(&format!("{path}.wash"), if washing { 1.0 } else { 0.0 }, Clock::Effects) as f32;
    let ink = match variant {
        Variant::Default => t.colors.get(ColorRole::PrimaryForeground),
        Variant::Destructive => t.colors.get(ColorRole::DestructiveForeground),
        _ => t.colors.get(ColorRole::Foreground),
    };
    let saved = cx.alpha;
    if !enabled {
        cx.alpha *= 0.5;
    }
    let pad_x = if pick.is_some() { t.space.sm } else { t.space.control_padding_x };
    let s = t.space.clone();
    let body = t.font_size.body;
    let (_, label, glyph) = button_metrics(cx, text, icon_name, pad_x);
    // A label wider than the button it sits in (a group divides its trough
    // evenly) is cut rather than spilling out.
    let chevron = menu.then(|| icon(cx, "chevron-down", Type::Caption));
    let chevron_w = chevron.as_ref().map_or(0.0, |c| s.xs + c.width as f64);
    let budget = (r.width() - pad_x * 2.0 - chevron_w - glyph.as_ref().map_or(0.0, |_| body + if label.is_some() { s.icon_gap } else { 0.0 })).max(0.0);
    let label = match label {
        Some(l) if square => Some(l),
        Some(l) if l.width as f64 > budget + 0.5 => Some(elided(cx, text, &Font { size: Type::Body, weight: Weight::Bold, mono: false }, budget)),
        other => other,
    };
    let dot = dot.filter(|_| glyph.is_none());
    let lead = if glyph.is_some() || dot.is_some() { body + if label.is_some() { s.icon_gap } else { 0.0 } } else { 0.0 };
    let content = label.as_ref().map_or(0.0, |l| l.width as f64) + lead + chevron_w;
    let ink = cx.a(ink);
    let alpha = cx.alpha;
    let mut x = (r.x0 + (r.width() - content) / 2.0).round();
    let mid = r.y0 + r.height() / 2.0;
    // A dot the table's border rings, so white and black read on any fill.
    let dot_ink = dot.map(|(color, d)| (cx.a(color.unwrap_or(ink)), if color.is_some() { cx.a(t.colors.get(ColorRole::Border)) } else { Rgba::TRANSPARENT }, d));
    let mut p = cx.painter(path);
    boxes::paint(&mut p, ri, &b, radius, alpha, wash);
    if let Some(g) = &glyph {
        let gx = (x + (body - g.width as f64) / 2.0).round() as i32;
        p.text(g, (gx, (mid - g.line_height() as f64 / 2.0).round() as i32), ink, &[]);
        x += body + s.icon_gap;
    }
    if let Some((fill, rim, d)) = dot_ink {
        let c = (x + body / 2.0, mid);
        let half = (d / 2.0).max(1.0);
        let box_ = IRect::new((c.0 - half).round() as i32, (c.1 - half).round() as i32, (half * 2.0).round() as i32, (half * 2.0).round() as i32);
        p.framed(box_, fill, half as f32, rim, 1.0);
        x += lead;
    }
    if let Some(l) = &label {
        p.text(l, (x as i32, (mid - l.line_height() as f64 / 2.0).round() as i32), ink, &[]);
        x += l.width as f64;
    }
    if let Some(c) = &chevron {
        let dim = ink.with_alpha(ink.a * 0.7);
        p.text(c, ((x + s.xs).round() as i32, (mid - c.line_height() as f64 / 2.0).round() as i32), dim, &[]);
    }
    let last = p.last();
    p.finish();
    cx.done(last);
    cx.alpha = saved;
    if enabled {
        let what = pick.map_or(HitWhat::Click, |(i, _)| HitWhat::Pick(i));
        cx.hit(Hit { rect: ri, path: path.into(), on: el.on.clone(), tip: el.tip.clone(), stop, what });
    }
}

/// The track's (width, height): the table's width, and the knob with its
/// padding above and below.
fn switch_track(t: &fs_theme::theme::Theme) -> (f64, f64) {
    let (knob, pad) = (t.metric(Role::SwitchKnob, "size"), t.metric(Role::SwitchTrack, "padding"));
    (t.metric(Role::SwitchTrack, "width"), knob + pad * 2.0)
}

fn switch(cx: &mut Cx, el: &El, r: Rect, checked: bool, enabled: bool, path: &str, stop: Option<On>) {
    let t = cx.theme;
    let inset = t.metric(Role::SwitchTrack, "padding");
    let (track_w, track_h) = switch_track(t);
    let size = t.metric(Role::SwitchKnob, "size");
    let (rest, travel) = (inset, track_w - size - inset * 2.0);
    let kx = cx.tween(&format!("{path}.knob"), if checked { rest + travel } else { rest }, Clock::SpatialFast);
    let along = if travel > 0.0 { ((kx - rest) / travel).clamp(0.0, 1.0) as f32 } else { 0.0 };
    let between = |off: BoxStyle<Rgba>, on: BoxStyle<Rgba>| BoxStyle {
        fill: off.fill.mix(on.fill, along),
        wash: off.wash.zip(on.wash).map(|(a, b)| a.mix(b, along)),
        ..off
    };
    let mut track = between(t.box_style(Role::SwitchTrack, Some("off")), t.box_style(Role::SwitchTrack, Some("on")));
    let (_, ring) = cx.cursor(stop.as_deref());
    track = t.with_cursor(track, ring, !cx.halo_owned());
    let knob = between(t.box_style(Role::SwitchKnob, Some("off")), t.box_style(Role::SwitchKnob, Some("on")));
    let hovered = enabled && cx.hover(path);
    let wash = cx.tween(&format!("{path}.wash"), if hovered { 1.0 } else { 0.0 }, Clock::Effects) as f32;
    let tr = Rect::new(r.x0, r.y0 + (r.height() - track_h) / 2.0, r.x0 + track_w, r.y0 + (r.height() + track_h) / 2.0);
    let kr = IRect::new((r.x0 + kx).round() as i32, (tr.y0 + inset).round() as i32, size.round() as i32, size.round() as i32);
    let tri = irect(tr);
    let tr_radius = t.box_radius(&track, tri.h as f64);
    let kn_radius = t.box_radius(&knob, size);
    // A disabled switch dims the way a button does.
    let alpha = if enabled { cx.alpha } else { cx.alpha * 0.5 };
    let mut p = cx.painter(path);
    boxes::paint(&mut p, tri, &track, tr_radius, alpha, wash);
    boxes::paint(&mut p, kr, &knob, kn_radius, alpha, 0.0);
    let last = p.last();
    p.finish();
    cx.done(last);
    if enabled {
        cx.hit(Hit { rect: irect(r), path: path.into(), on: el.on.clone(), tip: el.tip.clone(), stop, what: HitWhat::Switch(checked) });
    }
}

#[allow(clippy::too_many_arguments)]
fn track(cx: &mut Cx, el: &El, r: Rect, value: f64, notch: Option<f64>, interactive: bool, path: &str, stop: Option<On>) {
    let t = cx.theme;
    let mut groove = t.box_style(Role::TrackGroove, None);
    let (_, ring) = cx.cursor(stop.as_deref());
    if ring {
        groove = t.with_cursor(groove, true, !cx.halo_owned());
    } else {
        let cursor = t.box_style(Role::Cursor, None).border.map_or(Rgba::TRANSPARENT, |l| l.color);
        groove.border = Some(Line { color: cursor, width: 0.0 });
    }
    let fill = t.box_style(Role::TrackFill, None);
    let notch_fill = t.box_style(Role::TrackNotch, None).fill;
    let ri = irect(r);
    let radius = t.box_radius(&groove, ri.h as f64);
    let fill_radius = t.box_radius(&fill, ri.h as f64);
    // A slider carries a knob, GNOME's handle: it travels the track less its
    // own width, so it never hangs past either end, and the fill ends under
    // its centre.
    let knob = interactive.then(|| (t.box_style(Role::TrackKnob, None), t.metric(Role::TrackKnob, "size")));
    let inset = knob.as_ref().map_or(0.0, |(_, size)| size / 2.0);
    let travel = (ri.w as f64 - inset * 2.0).max(0.0);
    // The fill paints whole pixels, so the target is the pixel it lands
    // on: a value read off the clock at every draw (the calendar's year)
    // would otherwise retarget the tween each frame and never let it land.
    // Under a drag the fill is the pointer's, so it follows it frame for
    // frame; a key, a wheel or the daemon moving the value travels there.
    let to = (inset + travel * value.clamp(0.0, 1.0)).round();
    let w = if cx.held(path) {
        cx.jump(&format!("{path}.fill"), to, Clock::SpatialFast);
        to
    } else {
        cx.tween(&format!("{path}.fill"), to, Clock::SpatialFast)
    };
    let alpha = cx.alpha;
    let mut p = cx.painter(path);
    boxes::paint(&mut p, ri, &groove, radius, alpha, 0.0);
    p.rect(IRect::new(ri.x, ri.y, w.round() as i32, ri.h), fill.fill.with_alpha(fill.fill.a * alpha), fill_radius as f32);
    if let Some(n) = notch {
        let bw = cx_border(t);
        p.rect(IRect::new(ri.x + (inset + travel * n - bw as f64 / 2.0).round() as i32, ri.y, bw, ri.h), notch_fill.with_alpha(notch_fill.a * alpha), 0.0);
    }
    if let Some((style, size)) = &knob {
        let (cx0, cy) = (r.x0 + w, r.y0 + r.height() / 2.0);
        let kr = IRect::new((cx0 - size / 2.0).round() as i32, (cy - size / 2.0).round() as i32, size.round() as i32, size.round() as i32);
        boxes::paint(&mut p, kr, style, t.box_radius(style, *size), alpha, 0.0);
    }
    let last = p.last();
    p.finish();
    cx.done(last);
    if interactive || el.on.is_some() {
        // The groove is a few pixels tall; the row height is what a pointer
        // can hit.
        let s = cx.theme.space.control_height as i32;
        let hit = IRect::new(ri.x, ri.y + ri.h / 2 - s / 2, ri.w, s);
        cx.hit(Hit { rect: hit, path: path.into(), on: el.on.clone(), tip: el.tip.clone(), stop, what: HitWhat::Track(inset) });
    }
}

fn cx_border(t: &fs_theme::theme::Theme) -> i32 {
    t.border_width.round().max(1.0) as i32
}

fn group_natural(cx: &mut Cx, options: &[super::el::Opt]) -> f64 {
    let s = cx.theme.space.clone();
    options.iter().map(|o| button_metrics(cx, &o.label, &o.icon, s.sm).0).fold(s.control_height - s.xs * 2.0, f64::max)
}

/// Button group wrap: as many columns as fit the widest button, then
/// the fewest rows that hold every option and the fewest columns filling
/// them. (rows, columns).
fn group_grid(natural: f64, count: usize, width: f64, pad: f64) -> (usize, usize) {
    if count == 0 {
        return (1, 1);
    }
    let fit = (((width - pad) / (natural + pad)).floor() as usize).max(1);
    let rows = count.div_ceil(fit);
    (rows, count.div_ceil(rows).max(1))
}

#[allow(clippy::too_many_arguments)]
fn group(cx: &mut Cx, el: &El, r: Rect, options: &[super::el::Opt], index: usize, exclusive: bool, cursor_index: usize, wrap: bool, path: &str, stop: Option<On>) {
    let t = cx.theme;
    let s = t.space.clone();
    let trough = t.box_style(Role::Trough, None);
    let ri = irect(r);
    let tr_radius = t.box_radius(&trough, if wrap { s.control_height + s.xs * 2.0 } else { ri.h as f64 });
    let radius = t.radii.sm.max(tr_radius - s.xs);
    let alpha = cx.alpha;
    let mut p = cx.painter(path);
    boxes::paint(&mut p, ri, &trough, tr_radius, alpha, 0.0);
    let last = p.last();
    p.finish();
    cx.done(last);
    let n = options.len().max(1);
    let cols = if wrap { group_grid(group_natural(cx, options), options.len(), r.width(), s.xs).1 } else { n };
    let bw = ((r.width() - s.xs * 2.0 - s.xs * (cols - 1) as f64) / cols as f64).max(0.0);
    let bh = if wrap { s.control_height } else { (r.height() - s.xs * 2.0).max(0.0) };
    let (on, _) = cx.cursor(stop.as_deref());
    for (i, o) in options.iter().enumerate() {
        let (row, col) = (i / cols, i % cols);
        let x = r.x0 + s.xs + (bw + s.xs) * col as f64;
        let y = r.y0 + s.xs + (bh + s.xs) * row as f64;
        let variant = if exclusive && i == index {
            Variant::Selected
        } else if !exclusive && o.active {
            Variant::Default
        } else {
            Variant::Ghost
        };
        let b = Rect::new(x, y, x + bw, y + bh);
        let child = El::new(Kind::Button { variant, text: o.label.clone(), icon: o.icon.clone(), enabled: o.enabled, square: false, menu: false, dot: None });
        let child = El { on: el.on.clone(), ..child };
        button(cx, &child, b, variant, (&o.label, &o.icon, false, None), o.enabled, false, &format!("{path}/{i}"), Some(radius), stop.clone(), Some((i, on && i == cursor_index)));
    }
}

/// The squares group: each option a `panel.chip` box, the chosen one `on`,
/// with a ghost button over it for the glyph and the hover; the halo
/// rides the cursor's square off its stop (`paint_body`).
#[allow(clippy::too_many_arguments)]
fn squares(cx: &mut Cx, el: &El, r: Rect, options: &[super::el::Opt], index: usize, path: &str, stop: Option<On>) {
    let t = cx.theme;
    let gap = t.space.panel_gap;
    let n = options.len().max(1);
    let bw = ((r.width() - gap * (n - 1) as f64) / n as f64).max(0.0);
    for (i, o) in options.iter().enumerate() {
        let x = r.x0 + (bw + gap) * i as f64;
        let b = Rect::new(x, r.y0, x + bw, r.y1);
        let chip = t.box_style(Role::PanelChip, Some(if i == index { "on" } else { "rest" }));
        let radius = t.box_radius(&chip, b.height());
        let alpha = if o.enabled { cx.alpha } else { cx.alpha * 0.5 };
        let mut p = cx.painter(&format!("{path}/{i}.chip"));
        boxes::paint(&mut p, irect(b), &chip, radius, alpha, 0.0);
        let last = p.last();
        p.finish();
        cx.done(last);
        // The button carries the hover and the hit; the glyph is drawn here,
        // larger than a button's and in the chip's own ink.
        let child = El::new(Kind::Button { variant: Variant::Ghost, text: o.label.clone(), icon: String::new(), enabled: o.enabled, square: false, menu: false, dot: None });
        let child = El { on: el.on.clone(), ..child };
        button(cx, &child, b, Variant::Ghost, (&o.label, "", false, None), o.enabled, false, &format!("{path}/{i}"), Some(radius), stop.clone(), Some((i, false)));
        if !o.icon.is_empty() {
            let g = icon(cx, &o.icon, Type::Heading);
            let ink = chip.ink.with_alpha(chip.ink.a * alpha);
            let gx = (b.x0 + (b.width() - g.width as f64) / 2.0).round() as i32;
            let gy = (b.y0 + (b.height() - g.line_height() as f64) / 2.0).round() as i32;
            let mut p = cx.painter(&format!("{path}/{i}.glyph"));
            p.text(&g, (gx, gy), ink, &[]);
            let last = p.last();
            p.finish();
            cx.done(last);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn segmented(cx: &mut Cx, el: &El, r: Rect, (options, icons, tips): (&[String], &[String], &[String]), index: usize, path: &str, stop: Option<On>) {
    let t = cx.theme;
    let s = t.space.clone();
    let (_, ring) = cx.cursor(stop.as_deref());
    let trough = t.with_cursor(t.box_style(Role::Trough, None), ring, !cx.halo_owned());
    let chip = t.box_style(Role::SegmentedChip, None);
    let hover_wash = t.box_style(Role::ButtonGhost, Some("hover")).wash.unwrap_or(Rgba::TRANSPARENT);
    let press_wash = t.box_style(Role::ButtonGhost, Some("press")).wash.unwrap_or(Rgba::TRANSPARENT);
    let ri = irect(r);
    let tr_radius = t.box_radius(&trough, ri.h as f64);
    let radius = t.radii.sm.max(tr_radius - s.xxs);
    let spans = segment_spans(cx, options, icons, r.width() - s.xxs * 2.0);
    let (at, cw) = spans.get(index).copied().unwrap_or((0.0, 0.0));
    let x = cx.tween(&format!("{path}.chip"), s.xxs + at, Clock::SpatialFast);
    let chip_w = cx.tween(&format!("{path}.chipw"), cw, Clock::SpatialFast);
    let fg = t.colors.get(ColorRole::Foreground);
    let muted = t.colors.get(ColorRole::MutedForeground);
    let mut labels = Vec::new();
    for (i, o) in options.iter().enumerate() {
        let sp = format!("{path}/{i}");
        let hovered = cx.hover(&sp);
        let pressed = cx.pressed(&sp);
        let ink = cx.color(&format!("{sp}.ink"), if i == index || hovered { fg } else { muted });
        let wash = cx.tween(&format!("{sp}.wash"), if i != index && (hovered || pressed) { 1.0 } else { 0.0 }, Clock::Effects) as f32;
        let shaped = (!o.is_empty()).then(|| shape(cx, o, &Font { size: Type::Body, weight: Weight::Bold, mono: false }));
        let glyph = icons.get(i).filter(|g| !g.is_empty()).map(|g| icon(cx, g, Type::Body));
        labels.push((shaped, glyph, ink, wash, if pressed { press_wash } else { hover_wash }));
    }
    let alpha = cx.alpha;
    let mut p = cx.painter(path);
    boxes::paint(&mut p, ri, &trough, tr_radius, alpha, 0.0);
    let cr = IRect::new((r.x0 + x).round() as i32, (r.y0 + s.xxs).round() as i32, chip_w.round() as i32, (r.height() - s.xxs * 2.0).round() as i32);
    if !options.is_empty() {
        boxes::paint(&mut p, cr, &chip, radius, alpha, 0.0);
    }
    let body = t.font_size.body;
    for (i, (l, g, ink, wash, wc)) in labels.iter().enumerate() {
        let (at, sw) = spans[i];
        let sr = IRect::new((r.x0 + s.xxs + at).round() as i32, cr.y, sw.round() as i32, cr.h);
        if *wash > 0.0 {
            p.rect(sr, wc.with_alpha(wc.a * wash * alpha), radius as f32);
        }
        let ink = ink.with_alpha(ink.a * alpha);
        let content = l.as_ref().map_or(0.0, |l| l.width as f64) + g.as_ref().map_or(0.0, |_| body + if l.is_some() { s.icon_gap } else { 0.0 });
        let mut x = sr.x as f64 + (sr.w as f64 - content) / 2.0;
        if let Some(g) = g {
            let gx = (x + (body - g.width as f64) / 2.0).round() as i32;
            p.text(g, (gx, sr.y + (sr.h - g.line_height()) / 2), ink, &[]);
            x += body + s.icon_gap;
        }
        if let Some(l) = l {
            p.text(l, (x.round() as i32, sr.y + (sr.h - l.line_height()) / 2), ink, &[]);
        }
    }
    let last = p.last();
    p.finish();
    cx.done(last);
    for (i, (at, sw)) in spans.iter().enumerate() {
        let sr = IRect::new((r.x0 + s.xxs + at).round() as i32, cr.y, sw.round() as i32, cr.h);
        let tip = tips.get(i).filter(|t| !t.is_empty()).cloned();
        cx.hit(Hit { rect: sr, path: format!("{path}/{i}"), on: el.on.clone(), tip, stop: stop.clone(), what: HitWhat::Pick(i) });
    }
}

/// `caret` is none on an unfocused field.
fn input(cx: &mut Cx, r: Rect, text: &str, placeholder: &str, caret: Option<(usize, usize)>, error: Option<&str>, path: &str) {
    let focused = caret.is_some();
    let t = cx.theme;
    let s = t.space.clone();
    let state = if error.is_some() { "error" } else if focused { "focus" } else { "rest" };
    let mut b = t.box_style(Role::Input, Some(state));
    b.rings.clear();
    let focus_ring = t.box_style(Role::Input, Some("focus")).rings.into_iter().next();
    let frame = IRect::new(r.x0.round() as i32, r.y0.round() as i32, r.width().round() as i32, s.control_height as i32);
    let radius = t.box_radius(&t.box_style(Role::Input, None), frame.h as f64);
    let fill = cx.color(&format!("{path}.fill"), b.fill);
    let border = b.border.clone().map(|l| Line { color: cx.color(&format!("{path}.border"), l.color), width: l.width });
    let b = BoxStyle { fill, border, ..b };
    let ring_a = cx.tween(&format!("{path}.ring"), if focused { 1.0 } else { 0.0 }, Clock::Effects) as f32;
    let body = Font { size: Type::Body, weight: Weight::Normal, mono: false };
    // An entry's own padding, `_entries.scss`'s 9px.
    let inner_w = (frame.w as f64 - s.md * 2.0).max(0.0);
    let caret_w = t.border_width.max(1.0) as i32;
    let line = line_parts(cx, text, placeholder, caret, &body, inner_w as i32, caret_w);
    let err = error.filter(|e| !e.is_empty()).map(|e| {
        let st = style(cx, &Font { size: Type::Caption, weight: Weight::Normal, mono: false });
        cx.kit.shape(e, st)
    });
    let destructive = t.colors.get(ColorRole::Destructive);
    let alpha = cx.alpha;
    let tx = frame.x + s.md as i32;
    let ty = frame.y + (frame.h - line.shown.line_height()) / 2;
    let mut p = cx.painter(path);
    if let Some(ring) = focus_ring.filter(|_| ring_a > 0.0) {
        let sp = ring.spread.round() as i32;
        p.rect(IRect::new(frame.x - sp, frame.y - sp, frame.w + sp * 2, frame.h + sp * 2), ring.color.with_alpha(ring.color.a * ring_a * alpha), (radius + ring.spread) as f32);
    }
    boxes::paint(&mut p, frame, &b, radius, alpha, 0.0);
    paint_line(&mut p, t, &line, (tx, ty), IRect::new(tx, frame.y, inner_w as i32, frame.h), alpha, (caret_w, ColorRole::Foreground));
    if let Some(e) = &err {
        p.text(e, (frame.x, frame.bottom() + s.xs as i32), destructive.with_alpha(destructive.a * alpha), &[]);
    }
    let last = p.last();
    p.finish();
    cx.done(last);
}

/// One field's line, shaped: the text or its placeholder, the caret's x
/// along it, the selection's span, and how far it scrolls left so the caret
/// stays in a room `room` wide. No caret is an unfocused field.
struct LineParts {
    shown: ShapedText,
    empty: bool,
    caret: Option<i32>,
    selection: Option<(i32, i32)>,
    scroll: i32,
}

fn line_parts(cx: &mut Cx, text: &str, placeholder: &str, caret: Option<(usize, usize)>, font: &Font, room: i32, caret_w: i32) -> LineParts {
    let empty = text.is_empty();
    if empty {
        let gap = if caret.is_some() { caret_w } else { 0 };
        let shown = elided(cx, placeholder, font, f64::from((room - gap).max(0)));
        return LineParts { shown, empty, caret: caret.map(|_| 0), selection: None, scroll: 0 };
    }
    let shown = shape(cx, text, font);
    let Some((at, anchor)) = caret else {
        return LineParts { shown, empty, caret: None, selection: None, scroll: 0 };
    };
    let whole = shown.width;
    let mut x_at = |n: usize| match text.char_indices().nth(n) {
        Some((0, _)) => 0,
        Some((b, _)) => shape(cx, &text[..b], font).width,
        None => whole,
    };
    let x = x_at(at);
    let other = if anchor == at { x } else { x_at(anchor) };
    let scroll = (x + caret_w - room).max(0);
    LineParts { shown, empty, caret: Some(x), selection: (other != x).then(|| (x.min(other), x.max(other))), scroll }
}

/// The line at `at`, cut to `room`: the selection's fill behind the text it
/// covers, that text in `primaryForeground`, and the caret, which holds
/// still rather than blinking (a blink is a clock) and steps aside while
/// anything is selected.
fn paint_line(p: &mut crate::paint::Painter, t: &fs_theme::theme::Theme, line: &LineParts, at: (i32, i32), room: IRect, alpha: f32, caret: (i32, ColorRole)) {
    let (caret_w, caret_ink) = caret;
    let h = line.shown.line_height();
    let x0 = at.0 - line.scroll;
    let clip = p.clip.map_or(room, |c| c.intersect(&room));
    let (w, bh) = line.shown.box_size();
    let pad = if line.empty && line.caret.is_some() { caret_w } else { 0 };
    let bounds = IRect::new(x0 + pad - text::PAD, at.1 - text::PAD, w, bh);
    let ink = if line.empty { t.colors.get(ColorRole::MutedForeground) } else { t.colors.get(ColorRole::Foreground) };
    let sel = line.selection.map(|(a, b)| IRect::new(x0 + a, at.1, b - a, h));
    if let Some(r) = sel {
        let style = t.box_style(Role::InputSelection, None);
        let fill = style.fill;
        p.shape_in(r, Paint::Rect { fill: fill.with_alpha(fill.a * alpha), radius: t.box_radius(&style, f64::from(h)) as f32 }, clip);
    }
    p.text_in(&line.shown, bounds, Affine::IDENTITY, Some(clip), ink.with_alpha(ink.a * alpha), &[]);
    if let Some(r) = sel {
        let on = t.colors.get(ColorRole::PrimaryForeground);
        p.text_in(&line.shown, bounds, Affine::IDENTITY, Some(clip.intersect(&r)), on.with_alpha(on.a * alpha), &[]);
    }
    if let Some(x) = line.caret.filter(|_| sel.is_none()) {
        let cx = (x0 + x).min(room.x + room.w - caret_w);
        p.rect(IRect::new(cx, at.1, caret_w, h), t.colors.get(caret_ink).with_alpha(alpha), 0.0);
    }
}

fn marquee(cx: &mut Cx, r: Rect, text: &str, ink: Ink, path: &str) {
    let font = Font { size: Type::Body, weight: Weight::Normal, mono: false };
    let t = shape(cx, text, &font);
    let color = cx.a(resolve(cx, ink));
    let look = cx.kit.look.clone();
    let ri = irect(r);
    let overflow = t.width > ri.w;
    let gap = (look.body as f64 * 2.5).round();
    let loop_w = t.width as f64 + gap;
    let mut scroll = 0.0;
    if overflow && look.motion {
        // Hold, then one whole loop at a steady speed.
        let hold = look.marquee_hold / 1000.0;
        let run = loop_w / look.marquee_px.max(1.0);
        let born = cx.born(path);
        let period = hold + run;
        let at = cx.now.saturating_duration_since(born).as_secs_f64() % period;
        if at < hold {
            let resume = cx.now + std::time::Duration::from_secs_f64(hold - at);
            cx.wake_at(resume);
        } else {
            scroll = (at - hold) * look.marquee_px;
            cx.animate();
        }
    }
    let y = ri.y + (ri.h - t.line_height()) / 2;
    let (w, h) = t.box_size();
    let mut p = cx.painter(path);
    let clip = Some(p.clip.map_or(ri, |c| c.intersect(&ri)));
    let copies: &[f64] = if overflow { &[0.0, 1.0] } else { &[0.0] };
    for k in copies {
        let x = ri.x as f64 - scroll + k * loop_w;
        let bounds = IRect::new(x.round() as i32 - text::PAD, y - text::PAD, w, h);
        p.text_in(&t, bounds, Affine::IDENTITY, clip, color, &[]);
    }
    let last = p.last();
    p.finish();
    cx.done(last);
}

/// Newest at the right edge, one step per
/// sample of `capacity`, the value read against `ceiling` from the bottom.
fn points(values: &[f64], w: f64, h: f64, ceiling: f64, capacity: usize) -> Vec<(f64, f64)> {
    if values.is_empty() || capacity < 2 {
        return Vec::new();
    }
    let step = w / (capacity - 1) as f64;
    let n = values.len();
    let ceiling = if ceiling > 0.0 { ceiling } else { 1.0 };
    values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let x = w - (n - 1 - i) as f64 * step;
            let y = h - (v / ceiling).clamp(0.0, 1.0) * h;
            (x, y)
        })
        .collect()
}

/// The largest whole module `n` of which fit across `width`.
fn matrix_module(width: f64, n: usize) -> f64 {
    if n == 0 { 0.0 } else { (width / n as f64).floor().max(1.0) }
}

/// The QR canvas: the quiet zone in whichever of
/// foreground and background is lighter, the modules in the darker, one
/// rect per run of set modules along a row.
fn matrix(cx: &mut Cx, r: Rect, rows: &[String], path: &str) {
    let n = rows.len();
    let m = matrix_module(r.width(), n);
    if m <= 0.0 {
        return;
    }
    let side = m * n as f64;
    let x0 = (r.x0 + ((r.width() - side) / 2.0).floor()).round();
    let y0 = r.y0.round();
    let (fg, bg) = (cx.theme.colors.get(ColorRole::Foreground), cx.theme.colors.get(ColorRole::Background));
    let light = |c: Rgba| c.r.max(c.g).max(c.b) + c.r.min(c.g).min(c.b);
    let (module, quiet) = if light(fg) < light(bg) { (fg, bg) } else { (bg, fg) };
    let (module, quiet) = (cx.a(module), cx.a(quiet));
    let mut p = cx.painter(path);
    p.rect(irect(Rect::new(x0, y0, x0 + side, y0 + side)), quiet, 0.0);
    for (y, row) in rows.iter().enumerate() {
        let bits = row.as_bytes();
        let mut x = 0;
        while x < bits.len() {
            if bits[x] != b'1' {
                x += 1;
                continue;
            }
            let start = x;
            while x < bits.len() && bits[x] == b'1' {
                x += 1;
            }
            let rx = x0 + start as f64 * m;
            let ry = y0 + y as f64 * m;
            p.rect(irect(Rect::new(rx, ry, rx + (x - start) as f64 * m, ry + m)), module, 0.0);
        }
    }
    let last = p.last();
    p.finish();
    cx.done(last);
}

/// Where a turning ring's arc starts, the same for every ring on screen:
/// one turn every two pulses, slow enough to read as work rather than
/// alarm, stretched by the motion scale like every other clock.
pub fn ring_turn(now: Instant, motion_scale: f64) -> f64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    let ms = now.saturating_duration_since(*EPOCH.get_or_init(|| now)).as_secs_f64() * 1000.0;
    (ms / (PULSE_MS * 2.0 * motion_scale.max(f64::EPSILON))).fract() * std::f64::consts::TAU
}

/// A ring's strokes: the `track.groove` circle and, over it, the arc from
/// twelve o'clock in `fill` (a turning ring's quarter starts at `turn`).
/// `d` is the outer diameter, `width` the stroke.
pub fn ring_strokes(centre: (f64, f64), d: f64, width: f64, ring: Ring, turn: f64, groove: Rgba, fill: Rgba) -> Vec<(BezPath, Rgba, f64)> {
    use std::f64::consts::{FRAC_PI_2, TAU};
    let r = (d - width) / 2.0;
    let circle = || Circle::new(centre, r).to_path(0.1);
    let arc = |start: f64, sweep: f64| Arc::new(centre, (r, r), start, sweep, 0.0).to_path(0.1);
    let mut strokes = vec![(circle(), groove, width)];
    match ring {
        Ring::Progress(f) if f >= 0.999 => strokes.push((circle(), fill, width)),
        Ring::Progress(f) if f > 0.0 => strokes.push((arc(-FRAC_PI_2, TAU * f), fill, width)),
        Ring::Progress(_) => {}
        Ring::Unknown => strokes.push((arc(-FRAC_PI_2 + turn, TAU / 4.0), fill, width)),
        Ring::Done | Ring::Failed => strokes.push((circle(), fill, width)),
    }
    strokes
}

fn ring(cx: &mut Cx, inner: Rect, r: Ring, path: &str) {
    let t = cx.theme;
    let d = inner.width().min(inner.height());
    let centre = (inner.center().x, inner.center().y);
    let groove = cx.a(t.box_style(Role::TrackGroove, None).fill);
    let fill = cx.a(match r {
        Ring::Failed => t.colors.get(ColorRole::Destructive),
        _ => t.box_style(Role::TrackFill, None).fill,
    });
    let turn = if r == Ring::Unknown && t.motion_enabled {
        cx.animate();
        ring_turn(cx.now, cx.theme.motion_scale)
    } else {
        0.0
    };
    let mark = match r {
        Ring::Done => Some(("check", t.colors.get(ColorRole::Foreground))),
        Ring::Failed => Some(("x", t.colors.get(ColorRole::Destructive))),
        _ => None,
    };
    let mark = mark.map(|(name, ink)| (icon(cx, name, Type::Caption), cx.a(ink)));
    let strokes = ring_strokes(centre, d, t.space.xs, r, turn, groove, fill);
    let bounds = Scene::cover(Rect::new(centre.0 - d / 2.0, centre.1 - d / 2.0, centre.0 + d / 2.0, centre.1 + d / 2.0), Affine::IDENTITY, 2.0);
    let mut p = cx.painter(path);
    p.shape(bounds, Paint::Shape { fill: None, strokes });
    if let Some((glyph, ink)) = mark {
        let at = ((centre.0 - glyph.width as f64 / 2.0).round() as i32, (centre.1 - glyph.line_height() as f64 / 2.0).round() as i32);
        p.text(&glyph, at, ink, &[]);
    }
    let last = p.last();
    p.finish();
    cx.done(last);
}

fn sparkline(cx: &mut Cx, r: Rect, series: &super::el::Series, path: &str) {
    let t = cx.theme;
    let primary = cx.a(t.colors.get(ColorRole::Primary));
    let muted = cx.a(t.colors.get(ColorRole::MutedForeground));
    let line = cx.a(t.colors.get(ColorRole::Border));
    let stroke = t.space.xxs;
    let bw = cx_border(t);
    let ri = irect(r);
    let poly = |vals: &[f64]| -> BezPath {
        let mut path = BezPath::new();
        for (i, (x, y)) in points(vals, r.width(), r.height(), series.ceiling, series.capacity).into_iter().enumerate() {
            let pt = (r.x0 + x, r.y0 + y);
            if i == 0 { path.move_to(pt) } else { path.line_to(pt) }
        }
        path
    };
    let main = poly(&series.values);
    let mut area = main.clone();
    let pts = points(&series.values, r.width(), r.height(), series.ceiling, series.capacity);
    let mut strokes = Vec::new();
    if series.secondary.len() > 1 {
        strokes.push((poly(&series.secondary), muted, stroke));
    }
    let fill = if pts.len() > 1 {
        area.line_to((r.x0 + pts[pts.len() - 1].0, r.y1));
        area.line_to((r.x0 + pts[0].0, r.y1));
        area.close_path();
        strokes.push((main, primary, stroke));
        Some((area, primary.with_alpha(primary.a * 0.15)))
    } else {
        None
    };
    let mut p = cx.painter(path);
    p.rect(IRect::new(ri.x, ri.bottom() - bw, ri.w, bw), line, 0.0);
    p.shape(Scene::cover(r, Affine::IDENTITY, stroke + 1.0), Paint::Shape { fill, strokes });
    let last = p.last();
    p.finish();
    cx.done(last);
}

// Portions from Pond (BSD-3-Clause, Copyright 2026 Butterfly Interaction Inc.)
/// Pond's install indicator: 16px across, a 2.5px groove at a fifth of
/// the ink, the arc from twelve o'clock in the ink, Pond's check once done
/// and a bold `!` once failed (`title`, the table's nearest to Pond's 16px).
const INDICATOR: f64 = 16.0;
const INDICATOR_STROKE: f64 = 2.5;

fn indicator(cx: &mut Cx, inner: Rect, r: Ring, path: &str) {
    let t = cx.theme;
    let centre = (inner.center().x, inner.center().y);
    let ink = t.colors.get(ColorRole::Foreground);
    let mark = match r {
        Ring::Done => Some((icon(cx, "check", Type::Body), cx.a(ink))),
        Ring::Failed => Some((shape(cx, "!", &Font { size: Type::Title, weight: Weight::Bold, mono: false }), cx.a(t.colors.get(ColorRole::Destructive)))),
        _ => None,
    };
    // Pond draws an unknown measure as the bare groove; that reads as a
    // frozen 0% through a long build, so it turns like the panel's ring.
    let turn = if r == Ring::Unknown && t.motion_enabled {
        cx.animate();
        ring_turn(cx.now, cx.theme.motion_scale)
    } else {
        0.0
    };
    let groove = cx.a(Rgba { a: ink.a * 0.2, ..ink });
    let fill = cx.a(ink);
    let mut p = cx.painter(path);
    match mark {
        Some((glyph, ink)) => {
            let at = ((centre.0 - glyph.width as f64 / 2.0).round() as i32, (centre.1 - glyph.line_height() as f64 / 2.0).round() as i32);
            p.text(&glyph, at, ink, &[]);
        }
        None => {
            let strokes = ring_strokes(centre, INDICATOR, INDICATOR_STROKE, r, turn, groove, fill);
            let half = INDICATOR / 2.0;
            let bounds = Scene::cover(Rect::new(centre.0 - half, centre.1 - half, centre.0 + half, centre.1 + half), Affine::IDENTITY, 2.0);
            p.shape(bounds, Paint::Shape { fill: None, strokes });
        }
    }
    let last = p.last();
    p.finish();
    cx.done(last);
}
