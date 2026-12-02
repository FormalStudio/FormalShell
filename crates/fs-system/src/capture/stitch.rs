//! A long shot's stitcher: the frames of a scrolling view joined into one
//! tall picture by matching rows, never by how far the wheel turned, which
//! says nothing reliable about where an app moved its content.
//!
//! The picture is one buffer of rows, a fixed header, the scrolling body and
//! a fixed footer, four bytes a pixel in any channel order. The first frame
//! is all body until one that moved shows which rows held still at the top
//! and the bottom (the header and the footer, kept once) and which columns
//! held still at the sides (a sidebar, left out of the matching). Each frame
//! after is placed against the body around where the last one landed: row
//! hashes vote for an offset, a sum of differences over the whole overlap
//! proves it, and a scan of sampled rows stands in when noise breaks the
//! hashes. A frame that matches nowhere, or as well in two places, is
//! dropped; scrolling back to content already joined brings the next one
//! into overlap again.

use std::collections::{HashMap, HashSet};

pub const MAX_FRAMES: usize = 200;
pub const MAX_ROWS: usize = 32768;
pub const MAX_SECONDS: u64 = 300;

/// Mean difference a channel, 0 to 255, under which two rows are the same.
const SAME: f64 = 2.5;
/// A row this far off its counterpart is a mismatch.
const BAD: f64 = 16.0;
/// The mean over an overlap a match may carry, for noise and a half-pixel
/// blur.
const ERR: f64 = 4.0;
/// A step between neighbouring pixels (r + g + b) that counts as an edge; a
/// row with fewer than two is blank and never votes.
const EDGE: u32 = 48;

/// One frame: `width` by `height` pixels, rows packed.
#[derive(Clone, Copy)]
pub struct Frame<'a> {
    pub width: usize,
    pub height: usize,
    pub pixels: &'a [u8],
}

impl Frame<'_> {
    fn row(&self, y: usize) -> &[u8] {
        &self.pixels[y * self.width * 4..(y + 1) * self.width * 4]
    }
}

/// Why a frame was left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drop {
    /// It overlaps nothing joined so far.
    NoOverlap,
    /// It fits two places equally well.
    Ambiguous,
    /// Its size is not the first frame's.
    Size,
}

impl Drop {
    pub fn reason(self) -> &'static str {
        match self {
            Drop::NoOverlap => "no overlap: scroll back to recover overlap",
            Drop::Ambiguous => "ambiguous match: scroll back to recover overlap",
            Drop::Size => "the frame changed size",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    Frames,
    Rows,
}

impl Limit {
    pub fn reason(self) -> &'static str {
        match self {
            Limit::Frames => "frame limit reached",
            Limit::Rows => "row limit reached",
        }
    }
}

/// What a frame did to the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    First,
    /// Nothing moved.
    Unchanged,
    /// Placed `offset` rows past the last frame, `added` new rows with it.
    Joined { offset: i64, added: usize },
    Dropped(Drop),
    /// A limit stopped it, whatever rows still fitted added.
    Full(Limit),
}

#[derive(Default, Clone)]
pub struct Stitcher {
    width: usize,
    frame_h: usize,
    /// Header, body and footer rows, in that order.
    pixels: Vec<u8>,
    header: usize,
    body: usize,
    footer: usize,
    /// Columns held still at either side over the body.
    left: usize,
    right: usize,
    /// Header, footer and sides found and kept.
    fixed: bool,
    /// The first frame's side columns over the body: the sidebars' colour
    /// a column, which rows a frame adds carry where the sidebar stood.
    fill: Vec<u8>,
    side: Vec<u8>,
    /// Body row of the last frame's first body row, and of the first
    /// frame's.
    pos: i64,
    first: i64,
    /// Each body row's hash over the matched columns.
    hashes: Vec<u64>,
    frames: usize,
    dropped: usize,
    last_offset: i64,
}

impl Stitcher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.header + self.body + self.footer
    }

    pub fn frames(&self) -> usize {
        self.frames
    }

    pub fn dropped(&self) -> usize {
        self.dropped
    }

    pub fn last_offset(&self) -> i64 {
        self.last_offset
    }

    /// The fixed rows found at the top and the bottom.
    pub fn fixed_rows(&self) -> (usize, usize) {
        (self.header, self.footer)
    }

    /// The fixed columns found at the left and the right.
    pub fn fixed_columns(&self) -> (usize, usize) {
        (self.left, self.right)
    }

    /// The picture's row the first frame's top landed on: more than 0 once
    /// frames above it were joined. Its header rows stay at the top.
    pub fn origin(&self) -> usize {
        self.first.max(0) as usize
    }

    /// The rows of the picture the last frame covers.
    pub fn view(&self) -> (usize, usize) {
        let band = self.frame_h - self.header - self.footer;
        (self.header + self.pos.max(0) as usize, band.min(self.body))
    }

    fn row(&self, y: usize) -> &[u8] {
        let stride = self.width * 4;
        &self.pixels[y * stride..(y + 1) * stride]
    }

    /// The picture, `width` by `height`, giving its buffer up.
    pub fn into_pixels(self) -> (usize, usize, Vec<u8>) {
        let h = self.height();
        (self.width, h, self.pixels)
    }

    pub fn push(&mut self, f: &Frame) -> Step {
        let step = self.step(f);
        if let Step::Dropped(_) = step {
            self.dropped += 1;
        }
        step
    }

    fn step(&mut self, f: &Frame) -> Step {
        if f.width == 0 || f.height == 0 || f.pixels.len() < f.width * f.height * 4 {
            return Step::Dropped(Drop::Size);
        }
        if self.frames == 0 {
            self.width = f.width;
            self.frame_h = f.height;
            self.pixels = f.pixels[..f.width * f.height * 4].to_vec();
            self.unfix();
            self.frames = 1;
            return Step::First;
        }
        if (f.width, f.height) != (self.width, self.frame_h) {
            return Step::Dropped(Drop::Size);
        }
        if self.frames >= MAX_FRAMES {
            return Step::Full(Limit::Frames);
        }
        let tentative = !self.fixed;
        let before = tentative.then(|| self.clone());
        if tentative && !self.find_fixed(f, (usize::MAX, usize::MAX)) {
            return Step::Unchanged;
        }
        let mut step = self.join(f);
        // Columns the same where they stood that are also the same where the
        // page moved them (a prefix every line of text starts with) are the
        // page, not a sidebar: filled as one, they smear.
        if let (Some(before), Step::Joined { offset, .. }) = (before, step) {
            let sides = before.still_sides(f, (self.header, self.footer), (self.left, self.right), offset);
            if sides != (self.left, self.right) {
                *self = before;
                self.find_fixed(f, sides);
                step = self.join(f);
            }
        }
        if tentative && !matches!(step, Step::Joined { .. } | Step::Full(_)) {
            self.unfix();
        }
        step
    }

    /// Back to the first frame as all body.
    fn unfix(&mut self) {
        self.header = 0;
        self.footer = 0;
        self.body = self.frame_h;
        self.left = 0;
        self.right = 0;
        self.fixed = false;
        self.pos = 0;
        self.first = 0;
        self.hashes.clear();
    }

    /// The header, the footer and the sidebars off the first frame that
    /// moved: rows and columns the same in it and the first frame. False
    /// when too little moved to call it a scroll.
    fn find_fixed(&mut self, f: &Frame, most: (usize, usize)) -> bool {
        let (w, h) = (self.width, self.frame_h);
        let same = |y: usize| row_diff(f.row(y), self.row(y)) <= SAME;
        let top = (0..h).take_while(|&y| same(y)).count();
        if top == h {
            return false;
        }
        let bottom = (0..h - top).take_while(|&k| same(h - 1 - k)).count();
        let band = h - top - bottom;
        if band < (h / 6).max(24).min(h) {
            return false;
        }
        let column = |x: usize| {
            let sum: u64 = (top..h - bottom).map(|y| px_diff(&f.row(y)[x * 4..x * 4 + 4], &self.row(y)[x * 4..x * 4 + 4]) as u64).sum();
            sum as f64 / (band * 3) as f64 <= SAME
        };
        let mut left = (0..w).take_while(|&x| column(x)).count().min(most.0);
        let mut right = (0..w - left).take_while(|&k| column(w - 1 - k)).count().min(most.1);
        if w - left - right < (w / 4).max(32.min(w)) {
            left = 0;
            right = 0;
        }
        let mut fill = vec![0; w * 4];
        for x in (0..left).chain(w - right..w) {
            let mut sum = [0u64; 4];
            for y in top..h - bottom {
                for (s, v) in sum.iter_mut().zip(&self.row(y)[x * 4..x * 4 + 4]) {
                    *s += u64::from(*v);
                }
            }
            for (c, s) in sum.iter().enumerate() {
                fill[x * 4 + c] = (s / band as u64) as u8;
            }
        }
        let mut side = Vec::with_capacity(band * (left + right) * 4);
        for y in top..h - bottom {
            let row = self.row(y);
            side.extend_from_slice(&row[..left * 4]);
            side.extend_from_slice(&row[(w - right) * 4..]);
        }
        self.header = top;
        self.footer = bottom;
        self.body = band;
        self.left = left;
        self.right = right;
        self.fixed = true;
        self.pos = 0;
        self.first = 0;
        self.fill = fill;
        self.side = side;
        self.hashes = (0..band).map(|j| hash(self.body_row(j))).collect();
        true
    }

    /// Of the side columns found still, how many from each edge also fail
    /// to match where the page's move took them, on the first frame against
    /// `f` joined `offset` rows down it.
    fn still_sides(&self, f: &Frame, (top, bottom): (usize, usize), (left, right): (usize, usize), offset: i64) -> (usize, usize) {
        let band = self.frame_h - top - bottom;
        let rows: Vec<(usize, usize)> = (0..band).filter_map(|i| usize::try_from(offset + i as i64).ok().filter(|&j| j < band).map(|j| (top + i, top + j))).collect();
        let moves = |x: usize| {
            if rows.len() < 8 {
                return false;
            }
            let sum: u64 = rows.iter().map(|&(i, j)| px_diff(&f.row(i)[x * 4..x * 4 + 4], &self.row(j)[x * 4..x * 4 + 4]) as u64).sum();
            sum as f64 / (rows.len() * 3) as f64 <= SAME
        };
        let w = self.width;
        ((0..left).take_while(|&x| !moves(x)).count(), (0..right).take_while(|&k| !moves(w - 1 - k)).count())
    }

    fn cols<'a>(&self, row: &'a [u8]) -> &'a [u8] {
        &row[self.left * 4..(self.width - self.right) * 4]
    }

    fn body_row(&self, j: usize) -> &[u8] {
        self.cols(self.row(self.header + j))
    }

    fn join(&mut self, f: &Frame) -> Step {
        let band = self.frame_h - self.header - self.footer;
        let new = |i: usize| self.cols(f.row(self.header + i));
        let body = self.body as i64;
        if self.pos >= 0 && self.pos + band as i64 <= body && (0..band).all(|i| row_diff(new(i), self.body_row(self.pos as usize + i)) <= SAME) {
            return Step::Unchanged;
        }
        let info: Vec<usize> = (0..band).filter(|&i| informative(new(i))).collect();
        if info.len() < 3 {
            return Step::Dropped(Drop::NoOverlap);
        }
        let mut is_info = vec![false; band];
        for &i in &info {
            is_info[i] = true;
        }
        let min_overlap = (band / 6).max(16).min(band) as i64;
        let (lo, hi) = (self.pos - band as i64 + min_overlap, self.pos + band as i64 - min_overlap);
        let hashes: Vec<u64> = (0..band).map(|i| hash(new(i))).collect();
        let seen: HashSet<u64> = info.iter().map(|&i| hashes[i]).collect();

        // The rows at `p`, each also against the blend of its body row and
        // the next: a frame caught half a row into a scroll matches that.
        // Its error, and whether it only fits blended.
        let fit = |i: usize, j: usize| -> (f64, f64) {
            let exact = row_diff(new(i), self.body_row(j));
            let blend = if j + 1 < self.body { half_diff(new(i), self.body_row(j), self.body_row(j + 1)) } else { exact };
            (exact, exact.min(blend))
        };
        let verify = |p: i64| -> Option<(f64, bool)> {
            let (i0, i1) = ((-p).max(0), (body - p).min(band as i64));
            let n = i1 - i0;
            if n < min_overlap {
                return None;
            }
            let allowed = n as usize * 3 / 100;
            let (mut sum, mut sum_exact, mut bad, mut bad_exact, mut voters) = (0.0, 0.0, 0usize, 0usize, 0usize);
            for (i, &voter) in is_info.iter().enumerate().take(i1 as usize).skip(i0 as usize) {
                let (exact, d) = fit(i, (p + i as i64) as usize);
                sum += d;
                sum_exact += exact;
                bad_exact += usize::from(exact > BAD);
                if d > BAD {
                    bad += 1;
                    if bad > allowed {
                        return None;
                    }
                }
                voters += usize::from(voter);
            }
            let err = sum / n as f64;
            let blurred = bad_exact > allowed || sum_exact / n as f64 > ERR;
            (voters >= 3 && err <= ERR).then_some((err, blurred))
        };

        // Hash votes: an informative row found anywhere in the body names
        // an offset, so a frame back over rows joined long ago still lands.
        // A row met in many places (a rule, a blank line's edge) says
        // nothing.
        let (vlo, vhi) = (min_overlap - band as i64, body - min_overlap);
        let mut at: HashMap<u64, Vec<i64>> = HashMap::new();
        for j in 0..body {
            let h = self.hashes[j as usize];
            if seen.contains(&h) {
                at.entry(h).or_default().push(j);
            }
        }
        let mut votes: HashMap<i64, usize> = HashMap::new();
        for &i in &info {
            let places = at.get(&hashes[i]).map_or(&[][..], Vec::as_slice);
            if places.len() > 16 {
                continue;
            }
            for &j in places {
                let p = j - i as i64;
                if (vlo..=vhi).contains(&p) {
                    *votes.entry(p).or_default() += 1;
                }
            }
        }
        let mut ranked: Vec<(i64, usize)> = votes.into_iter().filter(|v| v.1 >= 2).collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let mut verified: Vec<(i64, (f64, bool))> = ranked.iter().take(8).filter_map(|&(p, _)| verify(p).map(|e| (p, e))).collect();

        if verified.is_empty() {
            // Noise breaks hashes; sampled rows compared within a tolerance
            // do not care.
            let step = info.len().div_ceil(64).max(1);
            let sample: Vec<usize> = info.iter().copied().step_by(step).collect();
            let mut near: Vec<(i64, f64)> = Vec::new();
            for p in lo..=hi {
                let (mut inside, mut miss) = (0usize, 0usize);
                for &i in &sample {
                    let j = p + i as i64;
                    if j < 0 || j >= body {
                        continue;
                    }
                    inside += 1;
                    if fit(i, j as usize).1 > BAD {
                        miss += 1;
                        if miss > sample.len() / 10 + 1 {
                            break;
                        }
                    }
                }
                if inside >= 3 && miss * 10 <= inside {
                    near.push((p, miss as f64 / inside as f64));
                }
            }
            near.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
            verified = near.iter().take(16).filter_map(|&(p, _)| verify(p).map(|e| (p, e))).collect();
        }
        verified.sort_by(|a, b| a.1.0.total_cmp(&b.1.0));
        let Some(&(p, (err, blurred))) = verified.first() else { return Step::Dropped(Drop::NoOverlap) };
        // A neighbouring row fits a half-pixel blur nearly as well; any
        // other place that fits as well is a repeat the rows cannot settle.
        if verified.iter().any(|&(q, (e, _))| (q - p).abs() > 1 && e <= err * 1.5 + 0.5) {
            return Step::Dropped(Drop::Ambiguous);
        }
        if p == self.pos {
            return Step::Unchanged;
        }
        if blurred {
            // Placed, but its rows stay out of the picture: the next still
            // frame brings them sharp.
            let offset = p - self.pos;
            self.pos = p;
            self.last_offset = offset;
            self.frames += 1;
            return Step::Joined { offset, added: 0 };
        }
        self.write(f, p)
    }

    /// The frame placed at body row `p`: the rows above or below the body
    /// it brings, as far as the row limit lets them.
    fn write(&mut self, f: &Frame, p: i64) -> Step {
        let (w, stride) = (self.width, self.width * 4);
        let band = self.frame_h - self.header - self.footer;
        let room = MAX_ROWS.saturating_sub(self.height());
        // A sidebar still where the first frame had it is filled under the
        // new rows; one that moved after all scrolled with the content.
        let edge = (self.left + self.right) * 4;
        let sides = edge > 0 && {
            let mut sum = 0u64;
            for i in 0..band {
                let row = f.row(self.header + i);
                let s = &self.side[i * edge..(i + 1) * edge];
                sum += row[..self.left * 4].iter().chain(&row[(w - self.right) * 4..]).zip(s).map(|(a, b)| u64::from(a.abs_diff(*b))).sum::<u64>();
            }
            sum as f64 / (band * edge) as f64 <= SAME
        };
        let make = |i: usize| -> Vec<u8> {
            let mut row = f.row(self.header + i).to_vec();
            if sides {
                for x in (0..self.left).chain(w - self.right..w) {
                    row[x * 4..x * 4 + 4].copy_from_slice(&self.fill[x * 4..x * 4 + 4]);
                }
            }
            row
        };
        let offset = p - self.pos;
        let (mut added, mut cut) = (0usize, false);
        let mut p = p;
        if p < 0 {
            let want = (-p) as usize;
            let k = want.min(room);
            cut = k < want;
            let rows: Vec<Vec<u8>> = (want - k..want).map(make).collect();
            let at = self.header * stride;
            let len = self.pixels.len();
            self.pixels.resize(len + k * stride, 0);
            self.pixels.copy_within(at..len, at + k * stride);
            for (n, row) in rows.iter().enumerate() {
                self.pixels[at + n * stride..at + (n + 1) * stride].copy_from_slice(row);
            }
            let fresh: Vec<u64> = rows.iter().map(|r| hash(self.cols(r))).collect();
            self.hashes.splice(0..0, fresh);
            self.body += k;
            self.first += k as i64;
            p += k as i64;
            added = k;
        } else if p + band as i64 > self.body as i64 {
            let start = (self.body as i64 - p) as usize;
            let want = band - start;
            let k = want.min(room);
            cut = k < want;
            let rows: Vec<Vec<u8>> = (start..start + k).map(make).collect();
            let at = (self.header + self.body) * stride;
            let len = self.pixels.len();
            self.pixels.resize(len + k * stride, 0);
            self.pixels.copy_within(at..len, at + k * stride);
            for (n, row) in rows.iter().enumerate() {
                self.pixels[at + n * stride..at + (n + 1) * stride].copy_from_slice(row);
            }
            let fresh: Vec<u64> = rows.iter().map(|r| hash(self.cols(r))).collect();
            self.hashes.extend(fresh);
            self.body += k;
            added = k;
        }
        self.last_offset = offset;
        self.pos = p;
        self.frames += 1;
        if cut { Step::Full(Limit::Rows) } else { Step::Joined { offset, added } }
    }

    /// Rows `y0` to `y0 + rows` of the picture averaged down to `out_w` by
    /// `out_h`.
    pub fn preview(&self, y0: usize, rows: usize, out_w: usize, out_h: usize) -> Vec<u8> {
        let (sw, h) = (self.width, self.height());
        let y0 = y0.min(h);
        let sh = rows.min(h - y0);
        let mut out = vec![0u8; out_w * out_h * 4];
        if sw == 0 || sh == 0 {
            return out;
        }
        for ty in 0..out_h {
            let a = y0 + ty * sh / out_h;
            let b = (y0 + (ty + 1) * sh / out_h).max(a + 1).min(y0 + sh);
            for tx in 0..out_w {
                let x0 = tx * sw / out_w;
                let x1 = ((tx + 1) * sw / out_w).max(x0 + 1).min(sw);
                let mut sum = [0u32; 4];
                for y in a..b {
                    for px in self.row(y)[x0 * 4..x1 * 4].as_chunks::<4>().0 {
                        for c in 0..4 {
                            sum[c] += u32::from(px[c]);
                        }
                    }
                }
                let n = ((b - a) * (x1 - x0)) as u32;
                for c in 0..4 {
                    out[(ty * out_w + tx) * 4 + c] = ((sum[c] + n / 2) / n) as u8;
                }
            }
        }
        out
    }
}

fn px_diff(a: &[u8], b: &[u8]) -> u32 {
    u32::from(a[0].abs_diff(b[0])) + u32::from(a[1].abs_diff(b[1])) + u32::from(a[2].abs_diff(b[2]))
}

/// The mean difference a colour channel between two runs of the same
/// columns, alpha left out.
fn row_diff(a: &[u8], b: &[u8]) -> f64 {
    let sum: u64 = a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0.iter()).map(|(p, q)| u64::from(px_diff(p, q))).sum();
    sum as f64 / (a.len() / 4 * 3).max(1) as f64
}

/// [`row_diff`] against the mean of two rows.
fn half_diff(n: &[u8], a: &[u8], b: &[u8]) -> f64 {
    let mut sum = 0u64;
    for ((p, q), r) in n.as_chunks::<4>().0.iter().zip(a.as_chunks::<4>().0.iter()).zip(b.as_chunks::<4>().0.iter()) {
        for c in 0..3 {
            sum += u64::from(p[c].abs_diff((u16::from(q[c]) + u16::from(r[c])).div_ceil(2) as u8));
        }
    }
    sum as f64 / (n.len() / 4 * 3).max(1) as f64
}

fn informative(row: &[u8]) -> bool {
    let sum = |p: &[u8; 4]| u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2]);
    row.as_chunks::<4>().0.iter().zip(row.as_chunks::<4>().0.iter().skip(1)).filter(|(a, b)| sum(a).abs_diff(sum(b)) > EDGE).take(2).count() == 2
}

/// FNV-1a over the row with each channel's low three bits dropped.
fn hash(row: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for p in row.as_chunks::<4>().0.iter() {
        for &c in &p[..3] {
            h ^= u64::from(c >> 3);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

/// A binary PPM (P6, maxval 255), as `grim -t ppm` writes one, as RGBA.
pub fn parse_ppm(data: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
    let mut at = 2;
    if data.get(..2)? != b"P6" {
        return None;
    }
    let mut field = || -> Option<usize> {
        loop {
            match *data.get(at)? {
                b'#' => {
                    while *data.get(at)? != b'\n' {
                        at += 1;
                    }
                }
                c if c.is_ascii_whitespace() => at += 1,
                _ => break,
            }
        }
        let start = at;
        while data.get(at)?.is_ascii_digit() {
            at += 1;
        }
        std::str::from_utf8(&data[start..at]).ok()?.parse().ok()
    };
    let (w, h, max) = (field()?, field()?, field()?);
    if max != 255 || w == 0 || h == 0 {
        return None;
    }
    let raster = data.get(at + 1..at + 1 + w * h * 3)?;
    let mut out = Vec::with_capacity(w * h * 4);
    for p in raster.as_chunks::<3>().0 {
        out.extend_from_slice(&[p[0], p[1], p[2], 255]);
    }
    Some((w, h, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: usize = 12;

    /// A page `w` by `h`: lines of twelve rows, each on its own background
    /// with a row of dark glyphs through its middle, no two lines alike
    /// unless `repeat`.
    fn page(w: usize, h: usize, repeat: bool) -> Vec<u8> {
        let mut px = vec![0u8; w * h * 4];
        for y in 0..h {
            let line = if repeat { 0 } else { y / LINE };
            let bg = [(40 + line * 37 % 200) as u8, (60 + line * 53 % 180) as u8, (90 + line * 71 % 160) as u8, 255];
            for x in 0..w {
                let r = y % LINE;
                let seed = (line as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ ((x / 3) as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                let ink = (3..9).contains(&r) && (seed >> 29) & 1 == 1;
                let c = if ink { [20, 20, 30, 255] } else { bg };
                px[(y * w + x) * 4..][..4].copy_from_slice(&c);
            }
        }
        px
    }

    struct View {
        w: usize,
        h: usize,
        header: usize,
        footer: usize,
        side: usize,
        noise: u8,
    }

    impl View {
        fn plain(w: usize, h: usize) -> Self {
            Self { w, h, header: 0, footer: 0, side: 0, noise: 0 }
        }

        /// The view scrolled `s` rows down the page, under its fixed parts.
        fn at(&self, page: &[u8], s: usize) -> Vec<u8> {
            let (w, band) = (self.w, self.h - self.header - self.footer);
            let mut px = vec![0u8; w * self.h * 4];
            px[self.header * w * 4..(self.header + band) * w * 4].copy_from_slice(&page[s * w * 4..(s + band) * w * 4]);
            let chrome = |y: usize, x: usize| -> [u8; 4] { if (x / 5 + y / 4).is_multiple_of(3) { [250, 250, 250, 255] } else { [10, 120, 200, 255] } };
            for y in 0..self.h {
                for x in 0..w {
                    let fixed = y < self.header || y >= self.h - self.footer || x < self.side;
                    if fixed {
                        px[(y * w + x) * 4..][..4].copy_from_slice(&chrome(y, x));
                    }
                }
            }
            if self.noise > 0 {
                let mut seed = s as u64 * 7919 + 1;
                for v in px.as_chunks_mut::<4>().0 {
                    for c in &mut v[..3] {
                        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                        let n = (seed >> 33) % (u64::from(self.noise) * 2 + 1);
                        *c = (i32::from(*c) + n as i32 - i32::from(self.noise)).clamp(0, 255) as u8;
                    }
                }
            }
            px
        }

        fn push(&self, st: &mut Stitcher, page: &[u8], s: usize) -> Step {
            let px = self.at(page, s);
            st.push(&Frame { width: self.w, height: self.h, pixels: &px })
        }
    }

    fn rows_of(px: &[u8], w: usize, y0: usize, n: usize) -> &[u8] {
        &px[y0 * w * 4..(y0 + n) * w * 4]
    }

    #[test]
    fn frames_scrolling_down_join_into_the_page() {
        let (w, h) = (96, 160);
        let pg = page(w, 1200, false);
        let v = View::plain(w, h);
        let mut st = Stitcher::new();
        assert_eq!(v.push(&mut st, &pg, 0), Step::First);
        for s in (23..=690).step_by(23) {
            assert!(matches!(v.push(&mut st, &pg, s), Step::Joined { offset: 23, added: 23 }), "frame at {s}");
        }
        assert_eq!(st.height(), 690 + h);
        assert_eq!(st.last_offset(), 23);
        let (pw, ph, px) = st.into_pixels();
        assert_eq!((pw, ph), (w, 690 + h));
        assert_eq!(px, rows_of(&pg, w, 0, ph));
    }

    #[test]
    fn a_prefix_every_line_shares_is_not_a_sidebar() {
        let (w, h) = (96, 160);
        let mut pg = page(w, 1200, false);
        for y in 0..1200 {
            for x in 0..24 {
                let ink = (3..9).contains(&(y % LINE)) && (x / 3) % 2 == 0;
                pg[(y * w + x) * 4..][..4].copy_from_slice(&if ink { [230, 230, 230, 255] } else { [30, 30, 30, 255] });
            }
        }
        let v = View::plain(w, h);
        let mut st = Stitcher::new();
        v.push(&mut st, &pg, 0);
        for s in (LINE * 3..=LINE * 30).step_by(LINE * 3) {
            let r = v.push(&mut st, &pg, s);
            assert!(matches!(r, Step::Joined { .. }), "frame at {s}: {r:?}");
        }
        assert_eq!(st.fixed_columns(), (0, 0));
        let (w, h, px) = st.into_pixels();
        assert_eq!(px, rows_of(&pg, w, 0, h));
    }

    #[test]
    fn a_header_and_a_footer_are_kept_once() {
        let pg = page(96, 1200, false);
        let v = View { w: 96, h: 200, header: 16, footer: 12, side: 0, noise: 0 };
        let mut st = Stitcher::new();
        v.push(&mut st, &pg, 40);
        for s in [70, 101, 150, 199, 260] {
            let r = v.push(&mut st, &pg, s); assert!(matches!(r, Step::Joined { .. }), "frame at {s}: {r:?}");
        }
        assert_eq!(st.fixed_rows(), (16, 12));
        let band = 200 - 28;
        assert_eq!(st.height(), 16 + (260 - 40 + band) + 12);
        let last = v.at(&pg, 260);
        let (w, h, px) = st.into_pixels();
        assert_eq!(rows_of(&px, w, 0, 16), rows_of(&last, w, 0, 16));
        assert_eq!(rows_of(&px, w, 16, 260 - 40 + band), rows_of(&pg, w, 40, 260 - 40 + band));
        assert_eq!(rows_of(&px, w, h - 12, 12), rows_of(&last, w, 200 - 12, 12));
    }

    #[test]
    fn scrolling_back_over_joined_rows_adds_nothing() {
        let pg = page(96, 1200, false);
        let v = View::plain(96, 160);
        let mut st = Stitcher::new();
        v.push(&mut st, &pg, 0);
        for s in [100, 200, 120, 60, 200, 260] {
            let r = v.push(&mut st, &pg, s); assert!(matches!(r, Step::Joined { .. }), "frame at {s}: {r:?}");
        }
        assert_eq!(st.height(), 260 + 160);
        let (w, h, px) = st.into_pixels();
        assert_eq!(px, rows_of(&pg, w, 0, h));
    }

    #[test]
    fn scrolling_up_past_the_first_frame_grows_the_top() {
        let pg = page(96, 1200, false);
        let v = View::plain(96, 160);
        let mut st = Stitcher::new();
        v.push(&mut st, &pg, 400);
        for s in [330, 260, 200] {
            let r = v.push(&mut st, &pg, s); assert!(matches!(r, Step::Joined { .. }), "frame at {s}: {r:?}");
        }
        assert_eq!(st.origin(), 200);
        assert_eq!(st.last_offset(), -60);
        let (w, h, px) = st.into_pixels();
        assert_eq!(h, 360);
        assert_eq!(px, rows_of(&pg, w, 200, h));
    }

    #[test]
    fn a_frame_past_any_overlap_is_dropped_until_one_comes_back() {
        let pg = page(96, 1200, false);
        let v = View::plain(96, 160);
        let mut st = Stitcher::new();
        v.push(&mut st, &pg, 0);
        v.push(&mut st, &pg, 100);
        assert_eq!(v.push(&mut st, &pg, 600), Step::Dropped(Drop::NoOverlap));
        assert_eq!(st.dropped(), 1);
        assert_eq!(st.height(), 260);
        assert!(matches!(v.push(&mut st, &pg, 220), Step::Joined { offset: 120, .. }));
        let (w, h, px) = st.into_pixels();
        assert_eq!(px, rows_of(&pg, w, 0, h));
    }

    #[test]
    fn a_repeating_page_is_ambiguous() {
        let pg = page(96, 1200, true);
        let v = View::plain(96, 160);
        let mut st = Stitcher::new();
        v.push(&mut st, &pg, 0);
        assert_eq!(v.push(&mut st, &pg, 18), Step::Dropped(Drop::Ambiguous));
    }

    #[test]
    fn a_still_frame_is_unchanged_and_a_blank_one_dropped() {
        let pg = page(96, 1200, false);
        let v = View::plain(96, 160);
        let mut st = Stitcher::new();
        v.push(&mut st, &pg, 50);
        assert_eq!(v.push(&mut st, &pg, 50), Step::Unchanged);
        v.push(&mut st, &pg, 90);
        assert_eq!(v.push(&mut st, &pg, 90), Step::Unchanged);
        assert_eq!(st.frames(), 2);
        let blank = vec![200u8; 96 * 160 * 4];
        assert_eq!(st.push(&Frame { width: 96, height: 160, pixels: &blank }), Step::Dropped(Drop::NoOverlap));
        let small = vec![200u8; 96 * 100 * 4];
        assert_eq!(st.push(&Frame { width: 96, height: 100, pixels: &small }), Step::Dropped(Drop::Size));
    }

    #[test]
    fn noise_does_not_move_a_frame() {
        let pg = page(96, 1200, false);
        let v = View { noise: 2, ..View::plain(96, 160) };
        let mut st = Stitcher::new();
        v.push(&mut st, &pg, 0);
        for s in (31..=400).step_by(31) {
            assert!(matches!(v.push(&mut st, &pg, s), Step::Joined { offset: 31, .. }), "frame at {s}");
        }
        assert_eq!(st.height(), 372 + 160);
        let (w, h, px) = st.into_pixels();
        assert!(row_diff(&px, rows_of(&pg, w, 0, h)) < 3.0);
    }

    #[test]
    fn a_half_pixel_blur_still_lands() {
        let (w, h) = (96, 160);
        let pg = page(w, 1200, false);
        let v = View::plain(w, h);
        let mut st = Stitcher::new();
        v.push(&mut st, &pg, 0);
        v.push(&mut st, &pg, 40);
        let (a, b) = (v.at(&pg, 80), v.at(&pg, 81));
        let blur: Vec<u8> = a.iter().zip(&b).map(|(x, y)| ((u16::from(*x) + u16::from(*y)) / 2) as u8).collect();
        assert!(matches!(st.push(&Frame { width: w, height: h, pixels: &blur }), Step::Joined { .. }));
        assert!(matches!(v.push(&mut st, &pg, 130), Step::Joined { .. }));
        assert_eq!(st.height(), 130 + h);
        let (_, ph, px) = st.into_pixels();
        assert_eq!(rows_of(&px, w, ph - h, h), rows_of(&pg, w, 130, h));
    }

    #[test]
    fn a_fixed_sidebar_is_left_out_of_the_match_and_filled_below() {
        let pg = page(128, 1200, false);
        let v = View { side: 20, ..View::plain(128, 160) };
        let mut st = Stitcher::new();
        v.push(&mut st, &pg, 0);
        for s in [37, 90, 150] {
            let r = v.push(&mut st, &pg, s); assert!(matches!(r, Step::Joined { .. }), "frame at {s}: {r:?}");
        }
        assert_eq!(st.fixed_columns(), (20, 0));
        let (w, h, px) = st.into_pixels();
        assert_eq!(h, 150 + 160);
        for y in 0..h {
            assert_eq!(&px[(y * w + 20) * 4..(y + 1) * w * 4], &pg[(y * w + 20) * 4..(y + 1) * w * 4], "row {y}");
        }
        let first = v.at(&pg, 0);
        assert_eq!(&px[..160 * w * 4], &first[..]);
        for y in 160..h {
            for x in 0..20 {
                assert_eq!(&px[(y * w + x) * 4..][..4], &px[(160 * w + x) * 4..][..4], "filled ({x}, {y})");
            }
        }
    }

    #[test]
    fn the_frame_limit_stops_the_shot() {
        let pg = page(48, 2400, false);
        let v = View::plain(48, 160);
        let mut st = Stitcher::new();
        for n in 0..MAX_FRAMES {
            assert!(matches!(v.push(&mut st, &pg, n * 10), Step::First | Step::Joined { .. }), "frame {n}");
        }
        assert_eq!(v.push(&mut st, &pg, MAX_FRAMES * 10), Step::Full(Limit::Frames));
        assert_eq!(st.frames(), MAX_FRAMES);
    }

    #[test]
    fn the_row_limit_cuts_the_picture() {
        let pg = page(24, MAX_ROWS + 1200, false);
        let v = View::plain(24, 400);
        let mut st = Stitcher::new();
        let mut s = 0;
        let mut full = false;
        while s + 400 <= MAX_ROWS + 1200 {
            if let Step::Full(Limit::Rows) = v.push(&mut st, &pg, s) {
                full = true;
                break;
            }
            s += 300;
        }
        assert!(full);
        assert_eq!(st.height(), MAX_ROWS);
        assert_eq!(v.push(&mut st, &pg, s + 300), Step::Full(Limit::Rows));
        let (w, h, px) = st.into_pixels();
        assert_eq!(px, rows_of(&pg, w, 0, h));
    }

    #[test]
    fn the_preview_averages_rows_down() {
        let px: Vec<u8> = [[0u8, 0, 0, 255], [200, 100, 50, 255]].iter().cycle().take(2 * 4).flatten().copied().collect();
        let mut st = Stitcher::new();
        st.push(&Frame { width: 2, height: 4, pixels: &px });
        assert_eq!(st.preview(0, 4, 1, 2), vec![100, 50, 25, 255, 100, 50, 25, 255]);
    }

    #[test]
    fn a_ppm_reads_as_rgba() {
        let mut data = b"P6\n# grim\n2 1\n255\n".to_vec();
        data.extend_from_slice(&[1, 2, 3, 4, 5, 6]);
        assert_eq!(parse_ppm(&data), Some((2, 1, vec![1, 2, 3, 255, 4, 5, 6, 255])));
        assert_eq!(parse_ppm(b"P6\n2 1\n255\n\x01"), None);
        assert_eq!(parse_ppm(b"P3\n1 1\n255\n1 2 3"), None);
    }
}
