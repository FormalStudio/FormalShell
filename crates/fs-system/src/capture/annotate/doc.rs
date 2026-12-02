use super::{Kind, Shape, Tool, Variant};
use crate::capture::{Handle, Region, drag};

/// A selected shape's grip: one of a box's eight, or a line's ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grip {
    Box(Handle),
    Start,
    End,
}

/// What a press started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pressed {
    /// A new shape, growing under the pointer.
    Drawing(u64),
    Moving(u64),
    Resizing(u64),
    /// An existing text box, to be edited in place.
    Text(u64),
    /// Nothing under a select press: the caller's own business (the region).
    Nothing,
}

/// What a press draws with.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pen {
    pub tool: Tool,
    pub variant: Variant,
    pub color: [u8; 4],
    pub level: usize,
    pub unit: f64,
    /// The mosaic's block, off the picture's size (`mosaic_block`).
    pub block: f64,
}

#[derive(Debug, Clone)]
enum Op {
    Draw,
    Move,
    Grip(Grip),
}

#[derive(Debug, Clone)]
struct Drag {
    id: u64,
    op: Op,
    from: Shape,
    x: f64,
    y: f64,
    changed: bool,
}

/// The shapes on one picture, the selection, and the history. Every step
/// the history keeps is a whole copy of the shapes before it: a picture
/// carries tens of shapes, not thousands.
#[derive(Debug, Clone, Default)]
pub struct Doc {
    pub shapes: Vec<Shape>,
    pub selected: Option<u64>,
    undo: Vec<Vec<Shape>>,
    redo: Vec<Vec<Shape>>,
    next: u64,
    drag: Option<Drag>,
    text: Option<(u64, Vec<Shape>)>,
}

impl Doc {
    /// A fresh document over `shapes`, its history empty.
    pub fn with_shapes(shapes: Vec<Shape>) -> Self {
        let next = shapes.iter().map(|s| s.id).max().unwrap_or(0);
        Self { shapes, next, ..Self::default() }
    }

    pub fn shape(&self, id: u64) -> Option<&Shape> {
        self.shapes.iter().find(|s| s.id == id)
    }

    fn shape_mut(&mut self, id: u64) -> Option<&mut Shape> {
        self.shapes.iter_mut().find(|s| s.id == id)
    }

    pub fn undo_depth(&self) -> usize {
        self.undo.len()
    }

    pub fn redo_depth(&self) -> usize {
        self.redo.len()
    }

    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// The text box being edited.
    pub fn editing(&self) -> Option<u64> {
        self.text.as_ref().map(|(id, _)| *id)
    }

    /// The number the next marker carries: one past the highest still on
    /// the picture, so an undone marker's number comes back.
    pub fn next_marker(&self) -> u32 {
        self.shapes.iter().filter_map(|s| if let Kind::Marker { number } = s.kind { Some(number) } else { None }).max().unwrap_or(0) + 1
    }

    fn checkpoint(&mut self) {
        self.undo.push(self.shapes.clone());
        self.redo.clear();
    }

    fn drop_checkpoint(&mut self) {
        if let Some(prev) = self.undo.pop() {
            self.shapes = prev;
        }
    }

    /// The topmost shape under (x, y).
    pub fn hit(&self, x: f64, y: f64, slop: f64) -> Option<u64> {
        self.shapes.iter().rev().find(|s| s.hit(x, y, slop)).map(|s| s.id)
    }

    /// The selected shape's grip under (x, y).
    pub fn grip_at(&self, x: f64, y: f64, reach: f64) -> Option<Grip> {
        let s = self.shape(self.selected?)?;
        s.grips()
            .into_iter()
            .filter(|(_, (gx, gy))| (x - gx).abs() <= reach && (y - gy).abs() <= reach)
            .min_by(|a, b| {
                let d = |(gx, gy): (f64, f64)| (x - gx).powi(2) + (y - gy).powi(2);
                d(a.1).total_cmp(&d(b.1))
            })
            .map(|(g, _)| g)
    }

    /// Starts moving `id` from (x, y) whatever the tool: a text box taken
    /// by its border while it is edited.
    pub fn grab(&mut self, id: u64, x: f64, y: f64) -> bool {
        let Some(from) = self.shape(id).cloned() else { return false };
        self.checkpoint();
        self.drag = Some(Drag { id, op: Op::Move, from, x, y, changed: false });
        true
    }

    pub fn press(&mut self, pen: &Pen, x: f64, y: f64, slop: f64) -> Pressed {
        self.drag = None;
        if let Some(grip) = self.grip_at(x, y, slop.max(pen.unit * 6.0)) {
            let id = self.selected.unwrap_or_default();
            let from = self.shape(id).cloned().expect("selected shape");
            self.checkpoint();
            self.drag = Some(Drag { id, op: Op::Grip(grip), from, x, y, changed: false });
            return Pressed::Resizing(id);
        }
        if matches!(pen.tool, Tool::Select | Tool::Text) {
            let hit = self.hit(x, y, slop);
            if pen.tool == Tool::Text {
                if let Some(id) = hit.filter(|id| matches!(self.shape(*id).map(|s| &s.kind), Some(Kind::Text { .. }))) {
                    self.selected = Some(id);
                    return Pressed::Text(id);
                }
            } else {
                self.selected = hit;
                let Some(id) = hit else { return Pressed::Nothing };
                let from = self.shape(id).cloned().expect("hit shape");
                self.checkpoint();
                self.drag = Some(Drag { id, op: Op::Move, from, x, y, changed: false });
                return Pressed::Moving(id);
            }
        }
        let kind = match pen.tool {
            Tool::Select => unreachable!(),
            Tool::Rect => Kind::Rect { filled: pen.variant.filled, rounded: pen.variant.rounded },
            Tool::Ellipse => Kind::Ellipse,
            Tool::Arrow => Kind::Arrow { double: pen.variant.double },
            Tool::Line => Kind::Line,
            Tool::Pen => Kind::Pen,
            Tool::Highlighter => Kind::Highlighter,
            Tool::Text => Kind::Text { text: String::new() },
            Tool::Marker => Kind::Marker { number: self.next_marker() },
            Tool::Mosaic => Kind::Mosaic { block: pen.block },
            Tool::Spotlight => Kind::Spotlight,
        };
        self.next += 1;
        let points = if matches!(kind, Kind::Marker { .. }) { vec![(x, y)] } else { vec![(x, y), (x, y)] };
        let shape = Shape { id: self.next, kind, color: pen.color, level: pen.level, unit: pen.unit, points };
        if pen.tool == Tool::Text {
            self.text = Some((shape.id, self.shapes.clone()));
        } else {
            self.checkpoint();
        }
        self.drag = Some(Drag { id: shape.id, op: Op::Draw, from: shape.clone(), x, y, changed: false });
        self.selected = Some(shape.id);
        self.shapes.push(shape);
        Pressed::Drawing(self.next)
    }

    /// The pointer moved to (x, y) with a drag held; `constrain` (Shift)
    /// squares a box, snaps a line to 45 degrees and straightens a trail.
    /// Returns whether a shape changed.
    pub fn motion(&mut self, x: f64, y: f64, constrain: bool) -> bool {
        let Some(d) = self.drag.as_mut() else { return false };
        let (dx, dy) = (x - d.x, y - d.y);
        if !d.changed && dx.abs() < 1.0 && dy.abs() < 1.0 {
            return false;
        }
        d.changed = true;
        let (id, op, from) = (d.id, d.op.clone(), d.from.clone());
        let Some(s) = self.shape_mut(id) else { return false };
        match op {
            Op::Move => {
                *s = from;
                s.translate(dx, dy);
            }
            Op::Grip(Grip::Box(h)) => {
                let r = drag(&from.rect(), h, dx, dy, &Region::new(-1e9, -1e9, 2e9, 2e9), 1.0);
                let height = if matches!(s.kind, Kind::Text { .. }) { from.rect().height } else { r.height };
                s.points = vec![(r.x, r.y), (r.right(), r.y + height)];
            }
            Op::Grip(end) => {
                let i = if end == Grip::Start { 0 } else { 1 };
                let anchor = from.points[1 - i];
                let p = (from.points[i].0 + dx, from.points[i].1 + dy);
                s.points[i] = if constrain { snap(anchor, p) } else { p };
            }
            Op::Draw => {
                let start = from.points[0];
                match s.kind {
                    Kind::Marker { .. } => s.points[0] = (x, y),
                    Kind::Pen | Kind::Highlighter if !constrain => {
                        let last = *s.points.last().unwrap();
                        if (x - last.0).powi(2) + (y - last.1).powi(2) >= (0.75 * s.unit).powi(2) {
                            s.points.push((x, y));
                        }
                    }
                    Kind::Pen | Kind::Highlighter | Kind::Line | Kind::Arrow { .. } => {
                        let p = if constrain { snap(start, (x, y)) } else { (x, y) };
                        s.points = vec![start, p];
                    }
                    _ => {
                        let p = if constrain {
                            let side = dx.abs().max(dy.abs());
                            (start.0 + side * dx.signum(), start.1 + side * dy.signum())
                        } else {
                            (x, y)
                        };
                        s.points = vec![start, p];
                    }
                }
            }
        }
        true
    }

    /// The drag let go. A shape too small to see is dropped with its
    /// history step, as is a select press that moved nothing; a text box
    /// clicked rather than dragged gets `text_width`. Returns the shape the
    /// drag was about, while it is still there.
    pub fn release(&mut self, text_width: f64) -> Option<u64> {
        let d = self.drag.take()?;
        let s = self.shape_mut(d.id)?;
        match d.op {
            Op::Draw => {
                let min = 3.0 * s.unit;
                let r = s.rect();
                let keep = match s.kind {
                    Kind::Marker { .. } => true,
                    Kind::Text { .. } => {
                        if r.width < 24.0 * s.unit {
                            let (x, y) = s.points[0];
                            s.points = vec![(x, y), (x + text_width, y + s.text_size() * 1.4)];
                        } else {
                            s.points = vec![(r.x, r.y), (r.right(), r.y + s.text_size() * 1.4)];
                        }
                        true
                    }
                    Kind::Pen | Kind::Highlighter => {
                        if s.points.len() == 2 && s.points[0] == s.points[1] {
                            s.points.truncate(1);
                        }
                        true
                    }
                    Kind::Line | Kind::Arrow { .. } => r.width.max(r.height) >= min,
                    _ => r.width >= min && r.height >= min,
                };
                if !keep {
                    self.selected = None;
                    self.drop_checkpoint();
                    return None;
                }
                Some(d.id)
            }
            _ => {
                if !d.changed {
                    self.undo.pop();
                }
                Some(d.id)
            }
        }
    }

    /// Opens an existing text box for editing; the edit is one history
    /// step, taken when it ends.
    pub fn edit_text(&mut self, id: u64) {
        if self.text.as_ref().is_none_or(|(t, _)| *t != id) {
            self.text = Some((id, self.shapes.clone()));
        }
        self.selected = Some(id);
    }

    pub fn set_text(&mut self, id: u64, text: &str) {
        if let Some(Shape { kind: Kind::Text { text: t }, .. }) = self.shape_mut(id) {
            *t = text.to_string();
        }
    }

    /// The wrapped text's height, set by whoever shaped it.
    pub fn set_text_height(&mut self, id: u64, height: f64) {
        if let Some(s) = self.shape_mut(id) {
            let r = s.rect();
            s.points = vec![(r.x, r.y), (r.right(), r.y + height)];
        }
    }

    /// Ends the text edit: an empty box goes, and a changed one is one
    /// history step.
    pub fn commit_text(&mut self) {
        let Some((id, before)) = self.text.take() else { return };
        if matches!(self.shape(id).map(|s| &s.kind), Some(Kind::Text { text }) if text.trim().is_empty()) {
            self.shapes.retain(|s| s.id != id);
            if self.selected == Some(id) {
                self.selected = None;
            }
        }
        if self.shapes != before {
            self.undo.push(before);
            self.redo.clear();
        }
    }

    pub fn undo(&mut self) -> bool {
        self.commit_text();
        self.drag = None;
        let Some(prev) = self.undo.pop() else { return false };
        self.redo.push(std::mem::replace(&mut self.shapes, prev));
        self.keep_selection();
        true
    }

    pub fn redo(&mut self) -> bool {
        self.commit_text();
        self.drag = None;
        let Some(next) = self.redo.pop() else { return false };
        self.undo.push(std::mem::replace(&mut self.shapes, next));
        self.keep_selection();
        true
    }

    fn keep_selection(&mut self) {
        if self.selected.is_some_and(|id| self.shape(id).is_none()) {
            self.selected = None;
        }
    }

    pub fn delete_selected(&mut self) -> bool {
        let Some(id) = self.selected.take() else { return false };
        if self.text.as_ref().is_some_and(|(t, _)| *t == id) {
            let (_, before) = self.text.take().unwrap();
            self.shapes.retain(|s| s.id != id);
            if self.shapes != before {
                self.undo.push(before);
                self.redo.clear();
            }
            return true;
        }
        self.checkpoint();
        self.shapes.retain(|s| s.id != id);
        true
    }

    /// A new colour or width picked with a shape selected restyles it.
    pub fn restyle(&mut self, color: [u8; 4], level: usize) -> bool {
        let Some(id) = self.selected else { return false };
        let Some(s) = self.shape(id) else { return false };
        if s.color == color && s.level == level {
            return false;
        }
        let editing = self.editing() == Some(id);
        if !editing {
            self.checkpoint();
        }
        let s = self.shape_mut(id).unwrap();
        s.color = color;
        s.level = level;
        true
    }
}

/// `p` turned about `a` to the nearest 45 degrees, its length kept.
fn snap(a: (f64, f64), p: (f64, f64)) -> (f64, f64) {
    let (dx, dy) = (p.0 - a.0, p.1 - a.1);
    let len = (dx * dx + dy * dy).sqrt();
    let step = std::f64::consts::FRAC_PI_4;
    let angle = (dy.atan2(dx) / step).round() * step;
    (a.0 + len * angle.cos(), a.1 + len * angle.sin())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pen(tool: Tool) -> Pen {
        Pen { tool, variant: Variant::default(), color: [255, 0, 0, 255], level: 1, unit: 1.0, block: 8.0 }
    }

    fn draw(doc: &mut Doc, tool: Tool, a: (f64, f64), b: (f64, f64)) -> Option<u64> {
        doc.press(&pen(tool), a.0, a.1, 4.0);
        doc.motion(b.0, b.1, false);
        doc.release(200.0)
    }

    #[test]
    fn drawing_undo_and_redo_walk_the_history() {
        let mut d = Doc::default();
        draw(&mut d, Tool::Rect, (10.0, 10.0), (60.0, 60.0)).unwrap();
        draw(&mut d, Tool::Ellipse, (100.0, 10.0), (160.0, 60.0)).unwrap();
        assert_eq!(d.shapes.len(), 2);
        assert_eq!((d.undo_depth(), d.redo_depth()), (2, 0));
        assert!(d.undo());
        assert_eq!(d.shapes.len(), 1);
        assert!(d.undo());
        assert!(d.shapes.is_empty());
        assert!(!d.undo());
        assert!(d.redo());
        assert_eq!(d.shapes[0].kind.as_str(), "rect");
        draw(&mut d, Tool::Line, (0.0, 0.0), (40.0, 0.0)).unwrap();
        assert_eq!(d.redo_depth(), 0, "a new shape drops the redo branch");
    }

    #[test]
    fn a_shape_too_small_leaves_no_history() {
        let mut d = Doc::default();
        assert!(draw(&mut d, Tool::Rect, (10.0, 10.0), (11.0, 11.0)).is_none());
        assert!(d.shapes.is_empty());
        assert_eq!(d.undo_depth(), 0);
    }

    #[test]
    fn markers_count_up_and_an_undone_number_comes_back() {
        let mut d = Doc::default();
        for x in [10.0, 60.0, 110.0] {
            draw(&mut d, Tool::Marker, (x, 10.0), (x, 10.0)).unwrap();
        }
        let numbers: Vec<u32> = d.shapes.iter().map(|s| if let Kind::Marker { number } = s.kind { number } else { 0 }).collect();
        assert_eq!(numbers, [1, 2, 3]);
        d.undo();
        assert_eq!(d.next_marker(), 3);
        draw(&mut d, Tool::Marker, (160.0, 10.0), (160.0, 10.0)).unwrap();
        assert_eq!(d.shapes.last().unwrap().kind, Kind::Marker { number: 3 });
    }

    #[test]
    fn select_moves_a_shape_as_one_step_and_a_bare_click_adds_none() {
        let mut d = Doc::default();
        draw(&mut d, Tool::Rect, (10.0, 10.0), (60.0, 60.0)).unwrap();
        assert_eq!(d.press(&pen(Tool::Select), 10.0, 20.0, 4.0), Pressed::Moving(d.shapes[0].id));
        d.release(0.0);
        assert_eq!(d.undo_depth(), 1);
        d.press(&pen(Tool::Select), 10.0, 20.0, 4.0);
        d.motion(30.0, 30.0, false);
        d.release(0.0);
        assert_eq!(d.shapes[0].points[0], (30.0, 20.0));
        assert_eq!(d.undo_depth(), 2);
        assert_eq!(d.press(&pen(Tool::Select), 300.0, 300.0, 4.0), Pressed::Nothing);
        assert_eq!(d.selected, None);
    }

    #[test]
    fn a_selected_box_resizes_by_its_grip() {
        let mut d = Doc::default();
        let id = draw(&mut d, Tool::Ellipse, (10.0, 10.0), (60.0, 60.0)).unwrap();
        assert_eq!(d.selected, Some(id));
        assert_eq!(d.press(&pen(Tool::Select), 60.0, 60.0, 4.0), Pressed::Resizing(id));
        d.motion(100.0, 80.0, false);
        d.release(0.0);
        assert_eq!(d.shape(id).unwrap().rect(), Region::new(10.0, 10.0, 90.0, 70.0));
    }

    #[test]
    fn delete_removes_the_selection_and_undo_restores_it() {
        let mut d = Doc::default();
        draw(&mut d, Tool::Arrow, (0.0, 0.0), (100.0, 0.0)).unwrap();
        assert!(d.delete_selected());
        assert!(d.shapes.is_empty());
        d.undo();
        assert_eq!(d.shapes.len(), 1);
    }

    #[test]
    fn a_text_edit_is_one_step_and_an_empty_box_goes() {
        let mut d = Doc::default();
        let id = draw(&mut d, Tool::Text, (10.0, 10.0), (10.0, 10.0)).unwrap();
        assert_eq!(d.editing(), Some(id));
        assert_eq!(d.shape(id).unwrap().rect().width, 200.0);
        d.set_text(id, "h");
        d.set_text(id, "hello");
        d.commit_text();
        assert_eq!(d.undo_depth(), 1);
        draw(&mut d, Tool::Text, (10.0, 100.0), (10.0, 100.0)).unwrap();
        d.commit_text();
        assert_eq!(d.shapes.len(), 1);
        assert_eq!(d.undo_depth(), 1);
    }

    #[test]
    fn shift_snaps_a_line_to_45_degrees() {
        let mut d = Doc::default();
        d.press(&pen(Tool::Line), 0.0, 0.0, 4.0);
        d.motion(100.0, 10.0, true);
        d.release(0.0);
        let (x, y) = d.shapes[0].points[1];
        assert!((y).abs() < 1e-9 && (x - 100.498).abs() < 0.01);
    }
}
