//! The character grid: what notcurses' standard plane was to the C version.
//!
//! The UI draws into a grid of cells with a "pen" (colors + styles), exactly as the C version drew
//! into `ncplane`: erase, set the pen, put strings at (row, col). The renderer turns the grid into
//! pixels. Keeping this model is what lets the screen code port line for line and look the same.
//!
//! Widths follow Unicode (East Asian Wide and emoji take two cells), like the terminal did: a wide
//! character's second cell is a continuation that is never drawn on its own.

use unicode_width::UnicodeWidthChar;

/// Bold and italic, as notcurses' NCSTYLE_* bits.
pub const BOLD: u8 = 1;
pub const ITALIC: u8 = 2;
/// A line under the text (a link under the mouse).
pub const UNDERLINE: u8 = 4;

/// A cell's colour: 24-bit RGB, or none (the theme's default, notcurses' "default" channel). Four
/// bytes where an `Option<u32>` takes eight: a cell is 16 bytes, not 24, and the grid that much
/// quicker to blank, compare and copy every frame.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Ink(u32);

impl Ink {
    pub const NONE: Ink = Ink(u32::MAX);
    pub const fn rgb(c: u32) -> Ink {
        Ink(c & 0xff_ffff)
    }
    pub fn get(self) -> Option<u32> {
        (self != Ink::NONE).then_some(self.0)
    }
    /// Its bits (for hashing).
    pub fn bits(self) -> u32 {
        self.0
    }
}

impl Default for Ink {
    fn default() -> Ink {
        Ink::NONE
    }
}

impl std::fmt::Debug for Ink {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self.get() {
            Some(c) => write!(f, "#{c:06x}"),
            None => f.write_str("default"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Cell {
    pub ch: char,
    /// Foreground, or none for the theme's default.
    pub fg: Ink,
    /// Background, or none for the theme's default.
    pub bg: Ink,
    pub styles: u8,
    /// 0: a one-cell character. 2: the first cell of a two-cell character. 1: its continuation.
    pub wide: u8,
    /// How faded its character is: 0 solid, 255 not there yet (words fading in as they come).
    pub fade: u8,
}

impl Cell {
    pub const BLANK: Cell = Cell { ch: ' ', fg: Ink::NONE, bg: Ink::NONE, styles: 0, wide: 0, fade: 0 };
}

/// A rounded panel drawn under the cells (what a terminal can't: overlays, prompts and
/// selection pills as real shapes). Cells over it should have no background of their own.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Panel {
    /// Rectangle in cell units (fractions allowed): rows y0..y1, columns x0..x1.
    pub y0: f32,
    pub x0: f32,
    pub y1: f32,
    pub x1: f32,
    pub fill: u32,
    pub border: Option<u32>,
    pub shadow: bool,
    /// Corner radius, in cell heights.
    pub radius: f32,
}

/// Light on text in a row (the working line's words, the line above them), what a terminal can't
/// do: shaded smoothly across each glyph, not a letter at a time, and lit letters can rise. Unlit,
/// the text is `ramp[0]`; it brightens through `ramp[1]` to `ramp[2]` where fully lit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sheen {
    /// The row, and its columns x0..x1.
    pub y: i32,
    pub x0: i32,
    pub x1: i32,
    pub light: Light,
    /// A light it's taking over from, and how far it has got (0 still that one, 1 all its own):
    /// one look changing to the next without a cut.
    pub was: Option<(Light, f32)>,
    /// How far a fully lit letter rises, in cell heights.
    pub lift: f32,
    pub ramp: [u32; 3],
}

/// Where a [`Sheen`]'s light is, in columns of the grid (fractions allowed).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Light {
    /// A soft band: its middle (which may be off either end) and half-width.
    Band { at: f32, half: f32 },
    /// Soft swells `every` columns apart, one of them at `at`.
    Waves { at: f32, every: f32 },
    /// Up to three bands of `half` width: each its middle and how strong (0 to 1; 0 none).
    Bands { bands: [(f32, f32); 3], half: f32 },
    /// All of it, this much (0 to 1).
    Even(f32),
}

impl Sheen {
    /// How lit column position `x` is (0 to 1).
    pub fn lit(&self, x: f32) -> f32 {
        let now = self.light.at(x);
        match self.was {
            Some((was, k)) if k < 1.0 => was.at(x) + (now - was.at(x)) * k.max(0.0),
            _ => now,
        }
    }
}

impl Light {
    /// How lit column position `x` is (0 to 1).
    pub fn at(&self, x: f32) -> f32 {
        use std::f32::consts::PI;
        match *self {
            Light::Band { at, half } => {
                let d = (x - at).abs() / half;
                if d < 1.0 { 0.5 + 0.5 * (d * PI).cos() } else { 0.0 }
            }
            Light::Waves { at, every } => (0.5 + 0.5 * ((x - at) / every * 2.0 * PI).cos()).powi(3),
            Light::Bands { bands, half } => bands
                .iter()
                .map(|&(at, strength)| {
                    let d = (x - at).abs() / half;
                    if d < 1.0 { strength.clamp(0.0, 1.0) * (0.5 + 0.5 * (d * PI).cos()) } else { 0.0 }
                })
                .fold(0.0, f32::max),
            Light::Even(v) => v.clamp(0.0, 1.0),
        }
    }
}

/// A spinner drawn as shapes, not a character: centred on cell (y, x) (as a character there
/// would be), reaching into the cell after it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spinner {
    pub y: i32,
    pub x: i32,
    pub kind: Spin,
    /// Seconds into its animation.
    pub t: f32,
    pub colour: u32,
    /// Its radius, in rows (held clear of the cell two along).
    pub size: f32,
    /// The spinner before it (a new word's): it morphs out of that one, `mix` of the way (0‥1).
    pub prev: Option<Spin>,
    pub mix: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Spin {
    /// Two comets round an ∞, mirrored, swapping loops through its middle together.
    Infinity,
    /// A dot that swells and settles, a ring rippling out from it and fading.
    Pulse,
    /// Petals around a middle, blooming one after another as the flower turns.
    Petals,
    /// Two drops circling, melting into one as they change places and parting again.
    Orbit,
    /// A square turning, its corners melting round and back; a smaller one turning the other way.
    Morph,
    /// An atom: three orbits round a nucleus, an electron going round each.
    Atom,
    /// A triangle turning, its corners melting round and back; a smaller one turning the other way.
    Prism,
}

#[derive(Clone, Copy, Default)]
struct Pen {
    fg: Ink,
    bg: Ink,
    styles: u8,
}

pub struct Grid {
    rows: i32,
    cols: i32,
    cells: Vec<Cell>,
    panels: Vec<Panel>,
    sheens: Vec<Sheen>,
    spinners: Vec<Spinner>,
    /// Rows drawn lower than their place by a fraction of a row (the working line, a little
    /// further from the text above it).
    nudges: Vec<(i32, f32)>,
    pen: Pen,
    cy: i32,
    cx: i32,
}

impl Grid {
    pub fn new(rows: i32, cols: i32) -> Grid {
        let (rows, cols) = (rows.max(1), cols.max(1));
        Grid { rows, cols, cells: vec![Cell::BLANK; (rows * cols) as usize], panels: Vec::new(), sheens: Vec::new(), spinners: Vec::new(), nudges: Vec::new(), pen: Pen::default(), cy: 0, cx: 0 }
    }

    /// (rows, cols), as notcurses_term_dim_yx.
    pub fn dim(&self) -> (i32, i32) {
        (self.rows, self.cols)
    }

    pub fn resize(&mut self, rows: i32, cols: i32) {
        let (rows, cols) = (rows.max(1), cols.max(1));
        if (rows, cols) != (self.rows, self.cols) {
            *self = Grid::new(rows, cols);
        }
    }

    pub fn cell(&self, y: i32, x: i32) -> &Cell {
        &self.cells[(y * self.cols + x) as usize]
    }

    /// Row `y`'s cells.
    pub fn row(&self, y: i32) -> &[Cell] {
        let at = (y * self.cols) as usize;
        &self.cells[at..at + self.cols as usize]
    }

    pub fn panel(&mut self, p: Panel) {
        self.panels.push(p);
    }

    pub fn panels(&self) -> &[Panel] {
        &self.panels
    }

    /// The panel drawn last, to change its shape.
    pub fn last_panel(&mut self) -> Option<&mut Panel> {
        self.panels.last_mut()
    }

    pub fn sheen(&mut self, s: Sheen) {
        self.sheens.push(s);
    }

    pub fn sheens(&self) -> &[Sheen] {
        &self.sheens
    }

    pub fn spinner(&mut self, s: Spinner) {
        self.spinners.push(s);
    }

    pub fn spinners(&self) -> &[Spinner] {
        &self.spinners
    }

    /// The panels from the `from`th on are over what was drawn before them (a menu, a note): the
    /// spinners under them go, and the lights along a row are cut back to what's beside them.
    /// (Those are drawn after the cells, so they'd show through.) A row they cross is drawn where
    /// it's counted, not lower: what's drawn on it now is theirs, and they aren't moved.
    pub fn cover(&mut self, from: usize) {
        let over = &self.panels[from.min(self.panels.len())..];
        let covers = |p: &Panel, y: i32, x0: i32, x1: i32| p.y0 < (y + 1) as f32 && p.y1 > y as f32 && p.x0 < x1 as f32 && p.x1 > x0 as f32;
        self.spinners.retain(|s| !over.iter().any(|p| covers(p, s.y, s.x, s.x + 1)));
        self.nudges.retain(|n| !over.iter().any(|p| p.y0 < (n.0 + 1) as f32 && p.y1 > n.0 as f32));
        for p in over {
            for s in self.sheens.iter_mut().filter(|s| covers(p, s.y, s.x0, s.x1)) {
                // What's left of it on either side; the wider, if the panel is in the middle.
                let (left, right) = ((s.x0, s.x1.min(p.x0.floor() as i32)), (s.x0.max(p.x1.ceil() as i32), s.x1));
                (s.x0, s.x1) = if left.1 - left.0 >= right.1 - right.0 { left } else { right };
            }
        }
        self.sheens.retain(|s| s.x1 > s.x0);
    }

    /// Draw row `y` lower by `rows` of a row (what's drawn there, not where it's counted).
    pub fn nudge(&mut self, y: i32, rows: f32) {
        self.nudges.push((y, rows));
    }

    /// How much lower row `y` is drawn, in rows.
    pub fn nudged(&self, y: i32) -> f32 {
        self.nudges.iter().find(|n| n.0 == y).map_or(0.0, |n| n.1)
    }

    /// Fade the character at (y, x) (0 solid … 255 gone); off-grid is ignored.
    pub fn fade(&mut self, y: i32, x: i32, fade: u8) {
        if (0..self.rows).contains(&y) && (0..self.cols).contains(&x) {
            self.cells[(y * self.cols + x) as usize].fade = fade;
        }
    }

    /// Recolour the background of cells already drawn (selection highlight); off-grid is ignored.
    pub fn paint_bg(&mut self, y: i32, x0: i32, x1: i32, bg: u32) {
        if y < 0 || y >= self.rows {
            return;
        }
        for x in x0.max(0)..x1.min(self.cols) {
            self.cells[(y * self.cols + x) as usize].bg = Ink::rgb(bg);
        }
    }

    /// Add `styles` to cells already drawn (underlining a link).
    pub fn paint_styles(&mut self, y: i32, x0: i32, x1: i32, styles: u8) {
        if y < 0 || y >= self.rows {
            return;
        }
        for x in x0.max(0)..x1.min(self.cols) {
            self.cells[(y * self.cols + x) as usize].styles |= styles;
        }
    }

    /// Recolour the text of cells already drawn (the current find match).
    pub fn paint_fg(&mut self, y: i32, x0: i32, x1: i32, fg: u32) {
        if y < 0 || y >= self.rows {
            return;
        }
        for x in x0.max(0)..x1.min(self.cols) {
            self.cells[(y * self.cols + x) as usize].fg = Ink::rgb(fg);
        }
    }

    /// Every cell blank in the default colors, the cursor home and the pen reset (ncplane_erase).
    pub fn erase(&mut self) {
        self.cells.fill(Cell::BLANK);
        self.panels.clear();
        self.sheens.clear();
        self.spinners.clear();
        self.nudges.clear();
        self.pen = Pen::default();
        self.cy = 0;
        self.cx = 0;
    }

    pub fn set_fg(&mut self, rgb: u32) {
        self.pen.fg = Ink::rgb(rgb);
    }
    pub fn set_bg(&mut self, rgb: u32) {
        self.pen.bg = Ink::rgb(rgb);
    }
    pub fn set_bg_default(&mut self) {
        self.pen.bg = Ink::NONE;
    }
    pub fn set_fg_default(&mut self) {
        self.pen.fg = Ink::NONE;
    }
    pub fn set_styles(&mut self, styles: u8) {
        self.pen.styles = styles;
    }

    /// Put `s` at (y, x) (-1 keeps the cursor's coordinate) with the pen; the cursor advances by
    /// display width. Stops at the right edge (no wrap), as a non-scrolling plane does. Returns the
    /// columns written.
    pub fn put_str_yx(&mut self, y: i32, x: i32, s: &str) -> i32 {
        self.put_cols_yx(y, x, i32::MAX, s)
    }

    /// Like `put_str_yx`, writing at most `max` columns (the C version's `ncplane_putnstr_yx`
    /// limits were column budgets).
    pub fn put_cols_yx(&mut self, y: i32, x: i32, max: i32, s: &str) -> i32 {
        if y >= 0 {
            self.cy = y;
        }
        if x >= 0 {
            self.cx = x;
        }
        let start = self.cx;
        // Plain ASCII over plain cells (most of what's written): straight into the row.
        if self.cy >= 0 && self.cy < self.rows && self.cx >= 0 {
            let n = (max.min(self.cols - self.cx).max(0) as usize).min(s.len());
            let run = &s.as_bytes()[..n];
            let at = (self.cy * self.cols + self.cx) as usize;
            if run.iter().all(|b| b.wrapping_sub(b' ') < 0x5f) && self.cells[at..at + n].iter().all(|c| c.wide == 0) {
                let p = self.pen;
                for (cell, &b) in self.cells[at..at + n].iter_mut().zip(run) {
                    *cell = Cell { ch: b as char, fg: p.fg, bg: p.bg, styles: p.styles, wide: 0, fade: 0 };
                }
                self.cx += n as i32;
                return n as i32;
            }
        }
        for ch in s.chars() {
            let w = char_width(ch);
            if w == 0 {
                continue;
            }
            if self.cx - start + w > max || !self.put_at(self.cy, self.cx, ch, w) {
                break;
            }
            self.cx += w;
        }
        self.cx - start
    }

    /// Put one character at (y, x) and advance the cursor.
    pub fn put_char_yx(&mut self, y: i32, x: i32, ch: char) -> i32 {
        let mut b = [0u8; 4];
        self.put_str_yx(y, x, ch.encode_utf8(&mut b))
    }

    fn put_at(&mut self, y: i32, x: i32, ch: char, w: i32) -> bool {
        if y < 0 || y >= self.rows || x < 0 || x + w > self.cols {
            return false;
        }
        // Writing over half of a wide character blanks its other half.
        self.unwide(y, x);
        if w == 2 {
            self.unwide(y, x + 1);
        }
        let p = self.pen;
        let i = (y * self.cols + x) as usize;
        self.cells[i] = Cell { ch, fg: p.fg, bg: p.bg, styles: p.styles, wide: if w == 2 { 2 } else { 0 }, fade: 0 };
        if w == 2 {
            self.cells[i + 1] = Cell { ch: ' ', fg: p.fg, bg: p.bg, styles: p.styles, wide: 1, fade: 0 };
        }
        true
    }

    fn unwide(&mut self, y: i32, x: i32) {
        let i = (y * self.cols + x) as usize;
        match self.cells[i].wide {
            2 if x + 1 < self.cols => self.cells[i + 1] = Cell { wide: 0, ..self.cells[i + 1] },
            1 if x > 0 => self.cells[i - 1] = Cell { ch: ' ', wide: 0, ..self.cells[i - 1] },
            _ => {}
        }
    }
}

/// Display width in cells: 0 for controls and combining marks, 2 for wide characters, else 1.
#[inline]
pub fn char_width(ch: char) -> i32 {
    // Most text is ASCII: what prints takes a cell, a tab counts one, the rest none.
    if (ch as u32) < 0x7f {
        return i32::from(ch >= ' ' || ch == '\t');
    }
    ch.width().map_or(0, |w| w as i32)
}

/// Display width of a string in cells.
/// The longest prefix of `s` that fits in `max` columns.
pub fn clip_cols(s: &str, max: i32) -> &str {
    let mut w = 0;
    for (i, ch) in s.char_indices() {
        let cw = char_width(ch).max(0);
        if w + cw > max {
            return &s[..i];
        }
        w += cw;
    }
    s
}

pub fn str_width(s: &str) -> i32 {
    s.chars().map(char_width).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_stop_at_the_edge_and_advance_by_width() {
        let mut g = Grid::new(2, 6);
        g.set_fg(0x112233);
        assert_eq!(g.put_str_yx(0, 0, "ab日c"), 5);
        assert_eq!(g.cell(0, 2).ch, '日');
        assert_eq!(g.cell(0, 2).wide, 2);
        assert_eq!(g.cell(0, 3).wide, 1);
        assert_eq!(g.cell(0, 4).ch, 'c');
        assert_eq!(g.put_str_yx(1, 4, "xyz"), 2);
        assert_eq!(g.cell(1, 5).fg.get(), Some(0x112233));
    }

    #[test]
    fn a_row_a_menu_covers_is_drawn_where_its_counted() {
        let mut g = Grid::new(6, 10);
        // The working line, lower than its row; then a menu over rows 2..5.
        g.nudge(4, 0.5);
        g.nudge(0, 0.22);
        let under = g.panels().len();
        g.panel(Panel { y0: 2.0, x0: 0.0, y1: 5.0, x1: 10.0, fill: 0, border: None, shadow: false, radius: 0.3 });
        g.cover(under);
        assert_eq!((g.nudged(4), g.nudged(0)), (0.0, 0.22), "the menu's text and its highlight stay together");
    }

    #[test]
    fn a_cell_is_sixteen_bytes() {
        assert_eq!(std::mem::size_of::<Cell>(), 16);
        assert_eq!(Ink::rgb(0x12345678).get(), Some(0x345678));
        assert_eq!(Ink::NONE.get(), None);
    }

    #[test]
    fn plain_text_written_quickly_lands_as_one_character_at_a_time_would() {
        // The way every character went before: one at a time.
        fn slowly(g: &mut Grid, y: i32, x: i32, max: i32, s: &str) -> i32 {
            if y >= 0 {
                g.cy = y;
            }
            if x >= 0 {
                g.cx = x;
            }
            let start = g.cx;
            for ch in s.chars() {
                let w = char_width(ch);
                if w == 0 {
                    continue;
                }
                if g.cx - start + w > max || !g.put_at(g.cy, g.cx, ch, w) {
                    break;
                }
                g.cx += w;
            }
            g.cx - start
        }
        let fresh = || {
            let mut g = Grid::new(3, 12);
            g.put_str_yx(0, 0, "ab日本cd語e");
            g.set_fg(0x445566);
            g.put_str_yx(1, 3, "plain words");
            g
        };
        for (y, x, max) in
            [(0, 0, 99), (0, 1, 99), (0, 2, 3), (0, 3, 99), (0, 9, 2), (1, 0, 99), (1, 5, 4), (2, 11, 99), (2, 12, 99), (3, 0, 99), (-1, 0, 99), (-1, -1, 99), (1, -1, 5), (1, 2, 0), (1, 2, -3)]
        {
            for s in ["", "x", "hello there", "tab\there", "ctl\u{7}x", "wide 日 too", "\u{7f}"] {
                let (mut quick, mut slow) = (fresh(), fresh());
                quick.set_fg(0x778899);
                slow.set_fg(0x778899);
                let (a, b) = (quick.put_cols_yx(y, x, max, s), slowly(&mut slow, y, x, max, s));
                assert_eq!((a, quick.cx), (b, slow.cx), "{s:?} at ({y}, {x}) in {max}");
                assert_eq!(quick.cells, slow.cells, "{s:?} at ({y}, {x}) in {max}");
            }
        }
        for ch in (0..0x80u8).map(char::from).chain(['é', '日', '\u{301}']) {
            assert_eq!(char_width(ch), if ch == '\t' { 1 } else { ch.width().map_or(0, |w| w as i32) }, "{ch:?}");
        }
    }

    #[test]
    fn a_wide_char_that_does_not_fit_is_dropped() {
        let mut g = Grid::new(1, 3);
        assert_eq!(g.put_str_yx(0, 2, "日"), 0);
        assert_eq!(g.cell(0, 2).ch, ' ');
    }

    #[test]
    fn overwriting_half_a_wide_char_blanks_the_other_half() {
        let mut g = Grid::new(1, 4);
        g.put_str_yx(0, 1, "日");
        g.put_char_yx(0, 2, 'x');
        assert_eq!(g.cell(0, 1), &Cell { ch: ' ', wide: 0, ..*g.cell(0, 1) });
        assert_eq!(g.cell(0, 2).ch, 'x');
    }

    #[test]
    fn column_budget_limits_output() {
        let mut g = Grid::new(1, 20);
        assert_eq!(g.put_cols_yx(0, 0, 4, "hello"), 4);
        assert_eq!(g.cell(0, 4).ch, ' ');
    }
}
