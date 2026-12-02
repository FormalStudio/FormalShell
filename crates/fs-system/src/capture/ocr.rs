//! Text recognition's pure half: tesseract's argv, its TSV read into words
//! that keep their boxes, grouped into lines in tesseract's reading order,
//! and the document-like selection a drag, a double or a triple click makes
//! over them. Boxes are in the picture's pixels once [`Page::place`] has
//! undone whatever scale the recogniser was handed.

use std::collections::HashMap;

use super::Region;

/// Words tesseract is less sure of than this are noise: a screenshot's
/// icons, rules and gradients read as stray glyphs in the 0 to 30 range.
pub const MIN_CONFIDENCE: f64 = 30.0;

/// tesseract reading a PNG from stdin and writing TSV to stdout.
pub fn argv(lang: &str) -> Vec<String> {
    ["tesseract", "stdin", "stdout", "--oem", "1", "--psm", "3", "-l", lang, "--dpi", "300", "tsv"].map(String::from).to_vec()
}

/// The language data a failed run could not load, off tesseract's stderr
/// (`Failed loading language 'deu'`), joined with `+` as `-l` takes them.
pub fn missing_language(stderr: &str) -> Option<String> {
    let mut langs: Vec<&str> = Vec::new();
    for line in stderr.lines() {
        let Some(rest) = line.split("Failed loading language '").nth(1) else { continue };
        let Some(lang) = rest.split('\'').next().filter(|l| !l.is_empty()) else { continue };
        if !langs.contains(&lang) {
            langs.push(lang);
        }
    }
    (!langs.is_empty()).then(|| langs.join("+"))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    pub text: String,
    pub bounds: Region,
    pub confidence: f64,
    /// Its line's index in [`Page::lines`].
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    /// Its words' reach, so a selection on it is one line-height tall.
    pub bounds: Region,
    /// Its words, a range of [`Page::words`].
    pub first: usize,
    pub end: usize,
}

/// One recognised picture: its words in reading order and the lines they
/// sit on.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Page {
    pub words: Vec<Word>,
    pub lines: Vec<Line>,
}

type Key = (u32, u32, u32, u32);

/// tesseract's TSV, every row of which carries `level page block par line
/// word left top width height conf text`. Level 5 rows are words, grouped
/// into lines by their block, paragraph and line numbers; the order
/// tesseract writes them in is its reading order, one column's blocks
/// before the next's. A line's box is its kept words' and never its own
/// level 4 row, which also spans the dropped words and whatever tesseract
/// grouped with them (a title bar over a window's text). Words under
/// `min_confidence`, empty words and rows that do not parse are dropped.
pub fn parse_tsv(tsv: &str, min_confidence: f64) -> Page {
    let mut rows: Vec<Key> = Vec::new();
    let mut words: HashMap<Key, Vec<(String, Region, f64)>> = HashMap::new();
    for raw in tsv.lines() {
        let f: Vec<&str> = raw.split('\t').collect();
        if f.len() < 11 {
            continue;
        }
        let num = |i: usize| f[i].trim().parse::<f64>().ok();
        let (Some(level), Some(page), Some(block), Some(par), Some(line)) = (num(0), num(1), num(2), num(3), num(4)) else { continue };
        let (Some(x), Some(y), Some(w), Some(h), Some(conf)) = (num(6), num(7), num(8), num(9), num(10)) else { continue };
        if w <= 0.0 || h <= 0.0 {
            continue;
        }
        let key = (page as u32, block as u32, par as u32, line as u32);
        let bounds = Region::new(x, y, w, h);
        let text = f.get(11).map_or("", |t| t.trim());
        if level as u32 != 5 || text.is_empty() || conf < min_confidence {
            continue;
        }
        if !words.contains_key(&key) {
            rows.push(key);
        }
        words.entry(key).or_default().push((text.to_owned(), bounds, conf));
    }
    let mut page = Page::default();
    for key in rows {
        let mut row = words.remove(&key).unwrap_or_default();
        row.sort_by(|a, b| a.1.x.total_cmp(&b.1.x));
        // A word boxed with something beside it (a pill or an icon over
        // it) stands far taller than its neighbours; the line's height
        // leaves it out.
        let mut heights: Vec<f64> = row.iter().map(|w| w.1.height).collect();
        heights.sort_by(f64::total_cmp);
        let tall = heights[heights.len() / 2] * 1.5;
        let reach = |w: &&(String, Region, f64)| w.1.height <= tall;
        let x0 = row.iter().map(|w| w.1.x).fold(f64::INFINITY, f64::min);
        let x1 = row.iter().map(|w| w.1.right()).fold(f64::NEG_INFINITY, f64::max);
        let y0 = row.iter().filter(reach).map(|w| w.1.y).fold(f64::INFINITY, f64::min);
        let y1 = row.iter().filter(reach).map(|w| w.1.bottom()).fold(f64::NEG_INFINITY, f64::max);
        let bounds = Region::new(x0, y0, x1 - x0, y1 - y0);
        let line = page.lines.len();
        let first = page.words.len();
        page.words.extend(row.into_iter().map(|(text, bounds, confidence)| Word { text, bounds, confidence, line }));
        page.lines.push(Line { bounds, first, end: page.words.len() });
    }
    page
}

/// A box in a recogniser's pixels back in the picture's: divided by the
/// upscale `k`, moved by the crop's origin.
fn placed(r: Region, k: f64, dx: f64, dy: f64) -> Region {
    Region::new(r.x / k + dx, r.y / k + dy, r.width / k, r.height / k)
}

impl Page {
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    /// Every box divided by `k` and moved by (dx, dy).
    pub fn place(mut self, k: f64, dx: f64, dy: f64) -> Self {
        for w in &mut self.words {
            w.bounds = placed(w.bounds, k, dx, dy);
        }
        for l in &mut self.lines {
            l.bounds = placed(l.bounds, k, dx, dy);
        }
        self
    }

    /// `other`'s lines that share no word with this page's, each put
    /// before the first of this page's lines that starts below its middle:
    /// a second read of the same picture filling in what the first missed.
    pub fn merge(self, other: Page) -> Page {
        let overlaps = |r: &Region| {
            self.words.iter().any(|w| {
                let ix = (w.bounds.right().min(r.right()) - w.bounds.x.max(r.x)).max(0.0);
                let iy = (w.bounds.bottom().min(r.bottom()) - w.bounds.y.max(r.y)).max(0.0);
                ix * iy > 0.3 * (w.bounds.width * w.bounds.height).min(r.width * r.height)
            })
        };
        let lines = |p: &Page| p.lines.iter().map(|l| (l.bounds, p.words[l.first..l.end].to_vec())).collect::<Vec<_>>();
        let mut out = lines(&self);
        for (bounds, words) in lines(&other) {
            if words.iter().any(|w| overlaps(&w.bounds)) {
                continue;
            }
            let mid = bounds.y + bounds.height / 2.0;
            let at = out.iter().position(|(b, _)| b.y > mid).unwrap_or(out.len());
            out.insert(at, (bounds, words));
        }
        let mut page = Page::default();
        for (bounds, words) in out {
            let line = page.lines.len();
            let first = page.words.len();
            page.words.extend(words.into_iter().map(|w| Word { line, ..w }));
            page.lines.push(Line { bounds, first, end: page.words.len() });
        }
        page
    }

    /// Words `a..=b` as text: a space between a line's words, a newline
    /// between lines.
    pub fn text_of(&self, a: usize, b: usize) -> String {
        let mut out = String::new();
        let mut last: Option<usize> = None;
        for w in self.words.iter().take(b.saturating_add(1)).skip(a) {
            match last {
                Some(l) if l == w.line => out.push(' '),
                Some(_) => out.push('\n'),
                None => {}
            }
            out.push_str(&w.text);
            last = Some(w.line);
        }
        out
    }

    pub fn text(&self) -> String {
        if self.words.is_empty() { String::new() } else { self.text_of(0, self.words.len() - 1) }
    }

    /// The word a caret at (x, y) lands on: the nearest line, by how far
    /// the point is outside its box, then the word under x or the nearest
    /// along it.
    pub fn caret(&self, x: f64, y: f64) -> Option<usize> {
        let off = |r: &Region| {
            let dx = (r.x - x).max(x - r.right()).max(0.0);
            let dy = (r.y - y).max(y - r.bottom()).max(0.0);
            (dy, dx)
        };
        let line = self.lines.iter().min_by(|a, b| off(&a.bounds).partial_cmp(&off(&b.bounds)).unwrap_or(std::cmp::Ordering::Equal))?;
        (line.first..line.end).min_by(|&a, &b| {
            let d = |i: usize| {
                let r = &self.words[i].bounds;
                (r.x - x).max(x - r.right()).max(0.0)
            };
            d(a).total_cmp(&d(b))
        })
    }

    /// The word whose box holds (x, y), `reach` pixels of grace.
    pub fn word_at(&self, x: f64, y: f64, reach: f64) -> Option<usize> {
        self.words.iter().position(|w| {
            let r = w.bounds;
            Region::new(r.x - reach, r.y - reach, r.width + reach * 2.0, r.height + reach * 2.0).contains(x, y)
        })
    }

    /// Whether (x, y) is over recognised text: inside a line's box.
    pub fn over_text(&self, x: f64, y: f64) -> bool {
        self.lines.iter().any(|l| l.bounds.contains(x, y))
    }

    /// The whole line word `i` is on, as a word range.
    pub fn line_span(&self, i: usize) -> Option<(usize, usize)> {
        let l = self.lines.get(self.words.get(i)?.line)?;
        Some((l.first, l.end - 1))
    }

    /// What a selection of words `a..=b` paints: one box per line it
    /// touches, from its first selected word's left edge to its last's
    /// right edge, a line tall. Two selected lines one under the other meet
    /// halfway across the gap between them, as a document's selection does.
    pub fn highlight(&self, a: usize, b: usize) -> Vec<Region> {
        let (a, b) = (a.min(b), a.max(b));
        if self.words.is_empty() || a >= self.words.len() {
            return Vec::new();
        }
        let b = b.min(self.words.len() - 1);
        let (la, lb) = (self.words[a].line, self.words[b].line);
        let mut out: Vec<Region> = Vec::new();
        for li in la..=lb {
            let l = &self.lines[li];
            let first = if li == la { a } else { l.first };
            let last = if li == lb { b } else { l.end - 1 };
            let (x0, x1) = (self.words[first].bounds.x, self.words[last].bounds.right());
            out.push(Region::new(x0, l.bounds.y, x1 - x0, l.bounds.height));
        }
        let pad = |r: &Region| r.height * 0.15;
        let n = out.len();
        let mut tops: Vec<f64> = out.iter().map(|r| r.y - pad(r)).collect();
        let mut bottoms: Vec<f64> = out.iter().map(|r| r.bottom() + pad(r)).collect();
        for i in 1..n {
            let (up, down) = (out[i - 1], out[i]);
            let gap = down.y - up.bottom();
            let beside = up.x < down.right() && down.x < up.right();
            if beside && gap >= 0.0 && gap <= up.height.max(down.height) {
                let mid = up.bottom() + gap / 2.0;
                bottoms[i - 1] = mid;
                tops[i] = mid;
            }
        }
        out.iter().enumerate().map(|(i, r)| Region::new(r.x, tops[i], r.width, bottoms[i] - tops[i])).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n";

    /// A row at `at`: its level, block, paragraph, line and word numbers.
    fn row(at: (u32, u32, u32, u32, u32), b: (u32, u32, u32, u32), conf: f64, text: &str) -> String {
        let (level, block, par, line, word) = at;
        format!("{level}\t1\t{block}\t{par}\t{line}\t{word}\t{}\t{}\t{}\t{}\t{conf}\t{text}\n", b.0, b.1, b.2, b.3)
    }

    /// One block, two lines of two words, with the page, block and
    /// paragraph rows tesseract writes around them.
    fn two_lines() -> String {
        let mut t = String::from(HEAD);
        t += &row((1, 0, 0, 0, 0), (0, 0, 400, 200), -1.0, "");
        t += &row((2, 1, 0, 0, 0), (10, 10, 200, 60), -1.0, "");
        t += &row((3, 1, 1, 0, 0), (10, 10, 200, 60), -1.0, "");
        t += &row((4, 1, 1, 1, 0), (10, 8, 200, 24), -1.0, "");
        t += &row((5, 1, 1, 1, 1), (10, 10, 80, 20), 96.5, "Hello");
        t += &row((5, 1, 1, 1, 2), (100, 10, 110, 20), 95.1, "world");
        t += &row((4, 1, 1, 2, 0), (10, 40, 200, 24), -1.0, "");
        t += &row((5, 1, 1, 2, 1), (10, 42, 60, 20), 91.0, "second");
        t += &row((5, 1, 1, 2, 2), (80, 42, 60, 20), 90.0, "line");
        t
    }

    #[test]
    fn word_rows_become_words_on_their_lines_and_other_levels_are_skipped() {
        let p = parse_tsv(&two_lines(), MIN_CONFIDENCE);
        assert_eq!(p.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["Hello", "world", "second", "line"]);
        assert_eq!(p.words.iter().map(|w| w.line).collect::<Vec<_>>(), [0, 0, 1, 1]);
        assert_eq!(p.lines.len(), 2);
        assert_eq!((p.lines[1].first, p.lines[1].end), (2, 4));
        assert_eq!(p.lines[0].bounds, Region::new(10.0, 10.0, 200.0, 20.0));
        assert_eq!(p.text(), "Hello world\nsecond line");
    }

    #[test]
    fn words_under_the_confidence_floor_and_blank_words_are_dropped() {
        let mut t = String::from(HEAD);
        t += &row((4, 1, 1, 1, 0), (0, 0, 300, 20), -1.0, "");
        t += &row((5, 1, 1, 1, 1), (0, 0, 40, 20), 12.0, "~=");
        t += &row((5, 1, 1, 1, 2), (50, 0, 60, 20), 88.0, "kept");
        t += &row((5, 1, 1, 1, 3), (120, 0, 20, 20), 95.0, "  ");
        t += &row((4, 1, 1, 2, 0), (0, 30, 300, 20), -1.0, "");
        t += &row((5, 1, 1, 2, 1), (0, 30, 40, 20), 3.0, "|");
        let p = parse_tsv(&t, MIN_CONFIDENCE);
        assert_eq!(p.text(), "kept");
        assert_eq!(p.lines.len(), 1, "a line with no word left goes too");
        assert_eq!(p.lines[0].bounds.x, 50.0, "the line reaches only as far as its kept words");
    }

    #[test]
    fn a_line_row_spanning_dropped_words_does_not_stretch_the_line() {
        let mut t = String::from(HEAD);
        t += &row((4, 1, 1, 1, 0), (0, 0, 300, 60), -1.0, "");
        t += &row((5, 1, 1, 1, 1), (0, 0, 120, 12), 8.0, "~title~");
        t += &row((5, 1, 1, 1, 2), (0, 40, 80, 20), 92.0, "EDITOR");
        let p = parse_tsv(&t, MIN_CONFIDENCE);
        assert_eq!(p.lines[0].bounds, Region::new(0.0, 40.0, 80.0, 20.0));
    }

    #[test]
    fn a_word_boxed_with_a_pill_over_it_does_not_stretch_its_line() {
        let mut t = String::from(HEAD);
        t += &row((5, 1, 1, 1, 1), (0, 10, 100, 50), 90.0, "FORMALSHELL");
        t += &row((5, 1, 1, 1, 2), (110, 40, 60, 20), 92.0, "EDITOR");
        t += &row((5, 1, 1, 1, 3), (180, 40, 40, 20), 92.0, "TEXT");
        let p = parse_tsv(&t, MIN_CONFIDENCE);
        assert_eq!(p.lines[0].bounds, Region::new(0.0, 40.0, 220.0, 20.0));
    }

    #[test]
    fn a_second_read_adds_only_the_lines_the_first_missed_in_place() {
        let mut light = String::from(HEAD);
        light += &row((5, 1, 1, 1, 1), (0, 0, 60, 20), 90.0, "title");
        light += &row((5, 1, 1, 2, 1), (0, 100, 60, 20), 90.0, "footer");
        let mut dark = String::from(HEAD);
        dark += &row((5, 1, 1, 1, 1), (2, 1, 58, 19), 40.0, "tit1e");
        dark += &row((5, 2, 1, 1, 1), (0, 50, 80, 20), 90.0, "terminal");
        dark += &row((5, 2, 1, 1, 2), (90, 50, 40, 20), 90.0, "text");
        let p = parse_tsv(&light, MIN_CONFIDENCE).merge(parse_tsv(&dark, MIN_CONFIDENCE));
        assert_eq!(p.text(), "title\nterminal text\nfooter");
        assert_eq!(p.words.iter().map(|w| w.line).collect::<Vec<_>>(), [0, 1, 1, 2]);
        assert_eq!((p.lines[1].first, p.lines[1].end), (1, 3));
    }

    #[test]
    fn a_line_reads_left_to_right_whatever_order_its_rows_came_in() {
        let mut t = String::from(HEAD);
        t += &row((5, 1, 1, 1, 2), (100, 0, 50, 20), 90.0, "second");
        t += &row((5, 1, 1, 1, 1), (0, 0, 50, 20), 90.0, "first");
        assert_eq!(parse_tsv(&t, MIN_CONFIDENCE).text(), "first second");
    }

    #[test]
    fn two_columns_read_one_after_the_other_not_across() {
        let mut t = String::from(HEAD);
        for (block, x, words) in [(1, 0, ["left", "one", "left", "two"]), (2, 500, ["right", "one", "right", "two"])] {
            for line in 0..2u32 {
                let y = line * 30;
                t += &row((4, block, 1, line + 1, 0), (x, y, 200, 22), -1.0, "");
                t += &row((5, block, 1, line + 1, 1), (x, y + 1, 80, 20), 92.0, words[line as usize * 2]);
                t += &row((5, block, 1, line + 1, 2), (x + 90, y + 1, 80, 20), 92.0, words[line as usize * 2 + 1]);
            }
        }
        let p = parse_tsv(&t, MIN_CONFIDENCE);
        assert_eq!(p.text(), "left one\nleft two\nright one\nright two");
        assert_eq!(p.caret(560.0, 35.0).map(|i| p.words[i].text.as_str()), Some("right"), "a caret on the right column lands there");
    }

    #[test]
    fn an_empty_read_and_garbage_both_come_out_empty() {
        assert!(parse_tsv("", MIN_CONFIDENCE).is_empty());
        assert!(parse_tsv(HEAD, MIN_CONFIDENCE).is_empty());
        let garbage = "Estimating resolution as 211\nnot\ta\trow\n5\t1\tx\t1\t1\t1\t0\t0\t9\t9\t90\tword\n5\t1\t1\t1\t1\t1\t0\t0\t0\t0\t90\tflat\n";
        assert!(parse_tsv(garbage, MIN_CONFIDENCE).is_empty());
        assert_eq!(parse_tsv(&two_lines(), 101.0).text(), "");
    }

    #[test]
    fn placing_undoes_the_upscale_and_adds_the_crop() {
        let p = parse_tsv(&two_lines(), MIN_CONFIDENCE).place(2.0, 100.0, 50.0);
        assert_eq!(p.words[0].bounds, Region::new(105.0, 55.0, 40.0, 10.0));
        assert_eq!(p.lines[0].bounds.y, 55.0);
    }

    #[test]
    fn a_caret_takes_the_nearest_line_then_the_word_along_it() {
        let p = parse_tsv(&two_lines(), MIN_CONFIDENCE);
        assert_eq!(p.caret(120.0, 15.0), Some(1));
        assert_eq!(p.caret(95.0, 15.0), Some(0), "between two words, the nearer");
        assert_eq!(p.caret(500.0, 50.0), Some(3), "past a line's end, its last word");
        assert_eq!(p.caret(20.0, 190.0), Some(2), "under the text, the last line");
        assert_eq!(Page::default().caret(0.0, 0.0), None);
        assert_eq!(p.word_at(20.0, 15.0, 0.0), Some(0));
        assert_eq!(p.word_at(95.0, 15.0, 0.0), None);
        assert_eq!(p.line_span(3), Some((2, 3)));
        assert!(p.over_text(95.0, 15.0) && !p.over_text(300.0, 15.0));
    }

    #[test]
    fn a_selection_highlights_one_line_tall_band_per_line_meeting_its_neighbour() {
        let p = parse_tsv(&two_lines(), MIN_CONFIDENCE);
        let one = p.highlight(1, 1);
        assert_eq!(one.len(), 1);
        assert_eq!((one[0].x, one[0].width), (100.0, 110.0));
        assert!(one[0].y < 8.0 && one[0].bottom() > 32.0, "a line tall and a little over: {:?}", one[0]);
        let both = p.highlight(3, 1);
        assert_eq!(both.len(), 2);
        assert_eq!((both[0].x, both[0].right()), (100.0, 210.0), "the first line from the anchor word on");
        assert_eq!((both[1].x, both[1].right()), (10.0, 140.0), "the last line up to the focus word");
        assert_eq!(both[0].bottom(), both[1].y, "the two bands meet");
        assert_eq!(p.text_of(1, 3), "world\nsecond line");
    }

    #[test]
    fn a_missing_language_is_named_off_stderr() {
        let err = "Error opening data file /usr/share/tessdata/deu.traineddata\nPlease make sure the TESSDATA_PREFIX environment variable is set to your \"tessdata\" directory.\nFailed loading language 'deu'\nFailed loading language 'jpn'\nTesseract couldn't load any languages!\n";
        assert_eq!(missing_language(err).as_deref(), Some("deu+jpn"));
        assert_eq!(missing_language("Estimating resolution as 300\n"), None);
        assert!(argv("eng").windows(2).any(|w| w == ["-l", "eng"]));
    }
}
