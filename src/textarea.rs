//! The file editor's text: a multi-line field with desktop keys (Shift+arrows select, Ctrl+C/X,
//! Ctrl+Z/Y, Ctrl+A), soft-wrapped rows, undo that groups typing, and indentation that follows
//! the file (Enter keeps the line's indent and opens a { or [ ; Tab and Shift+Tab move lines).
//! The line keys most editors share: Ctrl+L selects a line, Ctrl+Shift+K deletes it,
//! Ctrl+Shift+D (or Alt+Shift+arrows) copies it, Alt+arrows move it, Ctrl+Enter opens one.
//!
//! Not the prompt's editor (editor.rs): that one is readline and vim, for a line or two.

use crate::keys::{Key, Mods};

/// A tab's width on screen (it's drawn as this many spaces).
pub const TAB: usize = 4;
const UNDO_MAX: usize = 200;

/// A character's width in cells.
pub fn width(ch: char) -> usize {
    if ch == '\t' { TAB } else { crate::grid::char_width(ch).max(0) as usize }
}

/// One row on screen: `text[start..end]` (no newline), from logical line `line` (0-based);
/// `first` if it's where the line starts (later rows are its wrapped rest).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VRow {
    pub start: usize,
    pub end: usize,
    pub line: usize,
    pub first: bool,
}

/// What a key did.
#[derive(Debug, PartialEq, Eq)]
pub enum Did {
    /// Not a key this handles (the editor around it might: Esc, Ctrl+S…).
    Unhandled,
    Moved,
    Changed,
    /// Copy this to the clipboard.
    Copy(String),
    /// Copy this to the clipboard; the text changed.
    Cut(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Grp {
    Type,
    Erase,
}

pub struct TextArea {
    text: String,
    cursor: usize,
    /// Where a selection started (it runs to the cursor).
    anchor: Option<usize>,
    /// The column Up and Down keep to.
    want: Option<usize>,
    undo: Vec<(String, usize)>,
    redo: Vec<(String, usize)>,
    /// The edit in progress, and where the cursor was after it: typing on from there extends it.
    grp: Option<(Grp, usize)>,
    /// Bumped on every change to the text.
    pub rev: u64,
    pub read_only: bool,
    rows: Vec<VRow>,
    laid: Option<(u64, usize)>,
    /// One step of indentation: the file's own (the first indented line's), else two spaces.
    unit: String,
}

impl TextArea {
    pub fn new(text: &str) -> TextArea {
        let text = text.replace("\r\n", "\n");
        let unit = indent_unit(&text);
        let mut t = TextArea { text, cursor: 0, anchor: None, want: None, undo: Vec::new(), redo: Vec::new(), grp: None, rev: 0, read_only: false, rows: Vec::new(), laid: None, unit };
        t.layout(80);
        t
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// The selection, in order (None when there isn't one, or it's empty).
    pub fn selection(&self) -> Option<(usize, usize)> {
        self.anchor.filter(|&a| a != self.cursor).map(|a| (a.min(self.cursor), a.max(self.cursor)))
    }

    pub fn selected(&self) -> Option<&str> {
        self.selection().map(|(a, b)| &self.text[a..b])
    }

    pub fn rows(&self) -> &[VRow] {
        &self.rows
    }

    /// Wrap the text into rows of at most `cols` cells, breaking after a space when a row has
    /// one (a word longer than a row breaks anywhere).
    pub fn layout(&mut self, cols: usize) {
        let cols = cols.max(8);
        if self.laid == Some((self.rev, cols)) {
            return;
        }
        self.rows.clear();
        let mut start = 0;
        for (line, l) in self.text.split('\n').enumerate() {
            let end = start + l.len();
            let (mut s, mut first) = (start, true);
            loop {
                let (mut w, mut cut, mut space) = (0, None, None);
                for (j, ch) in self.text[s..end].char_indices() {
                    let cw = width(ch);
                    if w + cw > cols && j > 0 {
                        cut = Some(s + j);
                        break;
                    }
                    w += cw;
                    if ch == ' ' {
                        space = Some(s + j + 1);
                    }
                }
                let Some(cut) = cut else {
                    self.rows.push(VRow { start: s, end, line, first });
                    break;
                };
                let brk = space.unwrap_or(cut);
                self.rows.push(VRow { start: s, end: brk, line, first });
                (s, first) = (brk, false);
            }
            start = end + 1;
        }
        self.laid = Some((self.rev, cols));
    }

    /// Lay the rows out again if the text changed since (at the same width).
    fn fresh(&mut self) {
        if let Some((rev, cols)) = self.laid
            && rev != self.rev
        {
            self.layout(cols);
        }
    }

    /// The row the cursor (or any offset) is drawn on.
    pub fn row_of(&self, at: usize) -> usize {
        self.rows.partition_point(|r| r.start <= at).saturating_sub(1)
    }

    /// Cells from row `row`'s start to `at`.
    pub fn col_in(&self, row: usize, at: usize) -> usize {
        let r = self.rows[row];
        self.text[r.start..at.clamp(r.start, r.end)].chars().map(width).sum()
    }

    /// Whether row `row` is the last of its line (else the line wraps on to the next).
    fn row_last(&self, row: usize) -> bool {
        self.rows.get(row + 1).is_none_or(|n| n.line != self.rows[row].line)
    }

    /// The offset in row `row` nearest `col` cells in (never past a wrapped row's end: that's
    /// the next row's start).
    pub fn at_col(&self, row: usize, col: usize) -> usize {
        let Some(&r) = self.rows.get(row) else { return self.text.len() };
        let (mut w, mut best) = (0, r.start);
        for (i, ch) in self.text[r.start..r.end].char_indices() {
            let cw = width(ch);
            if w + cw > col {
                // Past the middle of the character: after it.
                if col - w > cw / 2 && cw > 1 {
                    best = r.start + i + ch.len_utf8();
                }
                break;
            }
            w += cw;
            best = r.start + i + ch.len_utf8();
        }
        if best == r.end && r.end > r.start && !self.row_last(row) { self.prev(r.end) } else { best }
    }

    /// 1-based line and column (in characters) of the cursor.
    pub fn line_col(&self) -> (usize, usize) {
        line_col(&self.text, self.cursor)
    }

    // ------------------------------------------------------------------ editing ---

    fn snap(&mut self, g: Option<Grp>) {
        if let (Some(g), Some((pg, at))) = (g, self.grp)
            && g == pg
            && at == self.cursor
        {
            return;
        }
        self.undo.push((self.text.clone(), self.cursor));
        if self.undo.len() > UNDO_MAX {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    fn replace(&mut self, a: usize, b: usize, s: &str, g: Option<Grp>) {
        self.snap(g);
        self.text.replace_range(a..b, s);
        self.cursor = a + s.len();
        self.anchor = None;
        self.want = None;
        self.rev += 1;
        self.grp = g.map(|g| (g, self.cursor));
    }

    /// Typed text: over the selection, or at the cursor.
    pub fn insert(&mut self, s: &str) -> Did {
        if self.read_only || s.is_empty() {
            return Did::Moved;
        }
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        let (a, b, g) = match self.selection() {
            Some((a, b)) => (a, b, None),
            None => (self.cursor, self.cursor, if s.contains('\n') { None } else { Some(Grp::Type) }),
        };
        self.replace(a, b, &s, g);
        Did::Changed
    }

    /// Pasted text: like typing, but its own undo step.
    pub fn paste(&mut self, s: &str) -> Did {
        self.grp = None;
        let d = self.insert(s);
        self.grp = None;
        d
    }

    /// The whole text replaced (Format, Reload, a .bak), undoably; the cursor stays about where
    /// it was.
    pub fn set_text(&mut self, s: &str) {
        let s = s.replace("\r\n", "\n");
        if s == self.text {
            return;
        }
        let at = self.cursor.min(s.len());
        let len = self.text.len();
        self.replace(0, len, &s, None);
        self.cursor = floor_char(&self.text, at);
        self.grp = None;
    }

    pub fn select(&mut self, a: usize, b: usize) {
        let (a, b) = (floor_char(&self.text, a.min(self.text.len())), floor_char(&self.text, b.min(self.text.len())));
        self.anchor = (a != b).then_some(a);
        self.cursor = b;
        self.want = None;
        self.grp = None;
    }

    pub fn undo(&mut self) -> Did {
        let Some((t, c)) = self.undo.pop() else { return Did::Moved };
        self.redo.push((std::mem::replace(&mut self.text, t), self.cursor));
        self.restore(c)
    }

    pub fn redo(&mut self) -> Did {
        let Some((t, c)) = self.redo.pop() else { return Did::Moved };
        self.undo.push((std::mem::replace(&mut self.text, t), self.cursor));
        self.restore(c)
    }

    fn restore(&mut self, c: usize) -> Did {
        self.cursor = floor_char(&self.text, c.min(self.text.len()));
        self.anchor = None;
        self.want = None;
        self.grp = None;
        self.rev += 1;
        Did::Changed
    }

    pub fn can_undo(&self) -> bool {
        !self.read_only && !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.read_only && !self.redo.is_empty()
    }

    /// `a..b` replaced by `s` (a match replaced), its own undo step; the cursor after it.
    pub fn replace_at(&mut self, a: usize, b: usize, s: &str) -> Did {
        if self.read_only || b > self.text.len() || a > b {
            return Did::Moved;
        }
        self.grp = None;
        self.replace(a, b, s, None);
        Did::Changed
    }

    /// Every one of `ranges` (in order, apart) replaced by `s`, as one undo step; the cursor
    /// stays by the text it was at.
    pub fn replace_all(&mut self, ranges: &[(usize, usize)], s: &str) -> Did {
        if self.read_only || ranges.is_empty() {
            return Did::Moved;
        }
        let mut out = String::with_capacity(self.text.len());
        let mut at = 0;
        for &(a, b) in ranges {
            out.push_str(&self.text[at..a]);
            out.push_str(s);
            at = b;
        }
        out.push_str(&self.text[at..]);
        let c = self.cursor;
        let moved: isize = ranges.iter().filter(|r| r.1 <= c).map(|r| s.len() as isize - (r.1 - r.0) as isize).sum();
        let len = self.text.len();
        self.replace(0, len, &out, None);
        self.cursor = floor_char(&self.text, ((c as isize + moved).max(0) as usize).min(self.text.len()));
        Did::Changed
    }

    // ----------------------------------------------------------------- movement ---

    fn prev(&self, at: usize) -> usize {
        self.text[..at].char_indices().next_back().map_or(0, |(i, _)| i)
    }

    fn next(&self, at: usize) -> usize {
        self.text[at..].chars().next().map_or(at, |c| at + c.len_utf8())
    }

    fn word_left(&self, at: usize) -> usize {
        let mut it = self.text[..at].char_indices().rev().peekable();
        while it.next_if(|(_, c)| c.is_whitespace()).is_some() {}
        let Some(&(_, c0)) = it.peek() else { return 0 };
        let k = class(c0);
        let mut pos = at;
        while let Some((i, _)) = it.next_if(|(_, c)| class(*c) == k && !c.is_whitespace()) {
            pos = i;
        }
        pos.min(at)
    }

    fn word_right(&self, at: usize) -> usize {
        let mut it = self.text[at..].char_indices().peekable();
        while it.next_if(|(_, c)| c.is_whitespace()).is_some() {}
        let Some(&(_, c0)) = it.peek() else { return self.text.len() };
        let k = class(c0);
        while it.next_if(|(_, c)| class(*c) == k && !c.is_whitespace()).is_some() {}
        it.peek().map_or(self.text.len(), |(i, _)| at + i)
    }

    fn line_start(&self, at: usize) -> usize {
        self.text[..at].rfind('\n').map_or(0, |i| i + 1)
    }

    fn line_end(&self, at: usize) -> usize {
        self.text[at..].find('\n').map_or(self.text.len(), |i| at + i)
    }

    fn go(&mut self, to: usize, extend: bool) -> Did {
        if extend {
            self.anchor.get_or_insert(self.cursor);
        } else {
            self.anchor = None;
        }
        self.cursor = to;
        self.want = None;
        self.grp = None;
        Did::Moved
    }

    fn vertical(&mut self, n: i64, extend: bool) -> Did {
        if self.rows.is_empty() {
            return Did::Moved;
        }
        let r = self.row_of(self.cursor);
        let col = self.want.unwrap_or_else(|| self.col_in(r, self.cursor));
        let t = (r as i64 + n).clamp(0, self.rows.len() as i64 - 1) as usize;
        let to = if t == r { if n < 0 { 0 } else { self.text.len() } } else { self.at_col(t, col) };
        self.go(to, extend);
        self.want = Some(col);
        Did::Moved
    }

    /// A click on row `row`, `col` cells in: 1 places the cursor (Shift: extends the
    /// selection), 2 selects the word, 3 the line.
    pub fn click(&mut self, row: usize, col: usize, shift: bool, clicks: u8) {
        self.fresh();
        let at = self.at_col(row.min(self.rows.len().saturating_sub(1)), col);
        match clicks {
            2 => {
                let k = self.text[at..].chars().next().map(class);
                let (mut a, mut b) = (at, at);
                while let Some((i, c)) = self.text[..a].char_indices().next_back().filter(|(_, c)| Some(class(*c)) == k && *c != '\n') {
                    let _ = c;
                    a = i;
                }
                while let Some(c) = self.text[b..].chars().next().filter(|c| Some(class(*c)) == k && *c != '\n') {
                    b += c.len_utf8();
                }
                self.select(a, b);
            }
            n if n >= 3 => {
                let (a, b) = (self.line_start(at), self.line_end(at));
                self.select(a, (b + 1).min(self.text.len()));
            }
            _ => {
                self.go(at, shift);
            }
        }
    }

    /// The mouse dragged to row `row`, `col` cells in: the selection runs there.
    pub fn drag(&mut self, row: usize, col: usize) {
        self.fresh();
        let at = self.at_col(row.min(self.rows.len().saturating_sub(1)), col);
        self.go(at, true);
    }

    // ----------------------------------------------------------------- the keys ---

    /// A key; `page` is how many rows PgUp and PgDn move.
    pub fn key(&mut self, k: Key, m: Mods, page: usize) -> Did {
        self.fresh();
        let c = self.cursor;
        let ext = m.shift;
        match k {
            Key::Left | Key::Right if !ext && !m.ctrl && self.selection().is_some() => {
                let (a, b) = self.selection().unwrap_or((c, c));
                self.go(if k == Key::Left { a } else { b }, false)
            }
            Key::Left => self.go(if m.ctrl { self.word_left(c) } else { self.prev(c) }, ext),
            Key::Right => self.go(if m.ctrl { self.word_right(c) } else { self.next(c) }, ext),
            Key::Up | Key::Down if m.alt && m.shift => self.edit(|t| t.duplicate(k == Key::Down)),
            Key::Up | Key::Down if m.alt => self.edit(|t| t.move_lines(k == Key::Down)),
            Key::Up => self.vertical(-1, ext),
            Key::Down => self.vertical(1, ext),
            Key::PgUp => self.vertical(-(page.max(1) as i64), ext),
            Key::PgDown => self.vertical(page.max(1) as i64, ext),
            Key::Home if m.ctrl => self.go(0, ext),
            Key::End if m.ctrl => self.go(self.text.len(), ext),
            Key::Home => {
                let r = self.rows[self.row_of(c)];
                // The first row of a line: to the text after the indent, then to the edge.
                let ind = r.start + self.text[r.start..r.end].len() - self.text[r.start..r.end].trim_start_matches([' ', '\t']).len();
                self.go(if r.first && c != ind { ind } else { r.start }, ext)
            }
            Key::End => {
                let ri = self.row_of(c);
                let r = self.rows[ri];
                self.go(if self.row_last(ri) || r.end == r.start { r.end } else { self.prev(r.end) }, ext)
            }
            Key::Char('a') if m.ctrl => {
                self.select(0, self.text.len());
                Did::Moved
            }
            Key::Char('c') | Key::Insert if m.ctrl => self.selected().map_or(Did::Moved, |s| Did::Copy(s.to_string())),
            Key::Char('x') if m.ctrl => {
                // No selection: the whole line.
                let (a, b) = self.selection().unwrap_or_else(|| (self.line_start(c), (self.line_end(c) + 1).min(self.text.len())));
                if self.read_only {
                    return Did::Copy(self.text[a..b].to_string());
                }
                let s = self.text[a..b].to_string();
                self.replace(a, b, "", None);
                Did::Cut(s)
            }
            Key::Char('z') if m.ctrl && m.shift => self.edit(|t| t.redo()),
            Key::Char('z') if m.ctrl => self.edit(|t| t.undo()),
            Key::Char('y') if m.ctrl => self.edit(|t| t.redo()),
            Key::Char('l') if m.ctrl => {
                // The line; again (whole lines selected), the next one too.
                let (a, b) = self.selection().unwrap_or((c, c));
                let whole = self.selection().is_some() && a == self.line_start(a) && b == self.line_start(b);
                let to = if whole && b == self.text.len() { b } else { (self.line_end(b) + 1).min(self.text.len()) };
                self.select(self.line_start(a), to);
                Did::Moved
            }
            Key::Char('k') if m.ctrl && m.shift => self.edit(|t| t.delete_lines()),
            Key::Char('d') if m.ctrl && m.shift => self.edit(|t| t.duplicate(true)),
            Key::Char(']') if m.ctrl => self.edit(|t| t.shift_lines(true)),
            Key::Char('[') if m.ctrl => self.edit(|t| t.shift_lines(false)),
            Key::Enter if m.ctrl => self.edit(|t| t.open_line(!m.shift)),
            Key::Backspace | Key::Del | Key::Enter | Key::Tab if self.read_only => Did::Moved,
            Key::Backspace => {
                if let Some((a, b)) = self.selection() {
                    self.replace(a, b, "", None);
                    return Did::Changed;
                }
                if c == 0 {
                    return Did::Moved;
                }
                let ls = self.line_start(c);
                let a = if m.ctrl {
                    self.word_left(c)
                } else if c > ls && self.text[ls..c].bytes().all(|b| b == b' ') && self.unit.starts_with(' ') {
                    // In the indent: back to the previous step.
                    let n = self.unit.len();
                    let col = c - ls;
                    ls + (col - 1) / n * n
                } else {
                    self.prev(c)
                };
                self.replace(a, c, "", Some(Grp::Erase));
                Did::Changed
            }
            Key::Del => {
                if let Some((a, b)) = self.selection() {
                    self.replace(a, b, "", None);
                    return Did::Changed;
                }
                let b = if m.ctrl { self.word_right(c) } else { self.next(c) };
                if b > c {
                    self.replace(c, b, "", None);
                }
                Did::Changed
            }
            Key::Enter => {
                let (a, b) = self.selection().unwrap_or((c, c));
                let ls = self.line_start(a);
                let indent: String = self.text[ls..a].chars().take_while(|ch| *ch == ' ' || *ch == '\t').collect();
                let before = self.text[ls..a].trim_end_matches([' ', '\t']).chars().last();
                let after = self.text[b..self.line_end(b)].trim_start().chars().next();
                let mut s = format!("\n{indent}");
                if matches!(before, Some('{' | '[')) {
                    s.push_str(&self.unit);
                }
                let caret = s.len();
                if matches!((before, after), (Some('{'), Some('}')) | (Some('['), Some(']'))) {
                    s.push_str(&format!("\n{indent}"));
                }
                // Spaces left at the end of the line go.
                let a = ls + self.text[ls..a].trim_end_matches([' ', '\t']).len().max(indent.len().min(a - ls));
                self.replace(a, b, &s, None);
                self.cursor = a + caret;
                Did::Changed
            }
            Key::Tab => {
                let multi = self.selection().is_some_and(|(a, b)| self.text[a..b].contains('\n'));
                if m.shift || multi {
                    self.shift_lines(!m.shift)
                } else {
                    let (a, b) = self.selection().unwrap_or((c, c));
                    let u = if self.unit == "\t" {
                        "\t".to_string()
                    } else {
                        // To the next step.
                        let col = self.text[self.line_start(a)..a].chars().map(width).sum::<usize>();
                        " ".repeat(self.unit.len() - col % self.unit.len())
                    };
                    self.replace(a, b, &u, None);
                    Did::Changed
                }
            }
            _ => Did::Unhandled,
        }
    }

    fn edit(&mut self, f: impl FnOnce(&mut TextArea) -> Did) -> Did {
        if self.read_only { Did::Moved } else { f(self) }
    }

    /// Indent (or outdent) every line the selection touches (or the cursor's line); the lines
    /// end up selected.
    fn shift_lines(&mut self, indent: bool) -> Did {
        let (first, last) = self.line_span();
        let mut out = String::new();
        for (i, l) in self.text[first..last].split('\n').enumerate() {
            if i > 0 {
                out.push('\n');
            }
            if indent {
                if !l.is_empty() {
                    out.push_str(&self.unit);
                }
                out.push_str(l);
            } else {
                let cut = if l.starts_with('\t') { 1 } else { l.bytes().take(self.unit.len().max(1)).take_while(|b| *b == b' ').count() };
                out.push_str(&l[cut..]);
            }
        }
        if out == self.text[first..last] {
            return Did::Moved;
        }
        self.replace(first, last, &out, None);
        self.select(first, first + out.len());
        Did::Changed
    }

    /// The lines the selection touches (or the cursor's): from the first's start to the last's
    /// end (not its newline).
    fn line_span(&self) -> (usize, usize) {
        let (a, b) = self.selection().unwrap_or((self.cursor, self.cursor));
        // A selection ending at a line's start doesn't take that line.
        let b = if b > a && b == self.line_start(b) { b - 1 } else { b };
        (self.line_start(a), self.line_end(b))
    }

    /// The selection's lines (or the cursor's) gone, with their newline.
    fn delete_lines(&mut self) -> Did {
        let (first, last) = self.line_span();
        // The newline after them; the last line's, the one before.
        let (a, b) = if last < self.text.len() { (first, last + 1) } else { (first.saturating_sub(1), last) };
        if a == b {
            return Did::Moved;
        }
        self.replace(a, b, "", None);
        self.cursor = self.line_start(a.min(self.text.len()));
        Did::Changed
    }

    /// The selection's lines (or the cursor's) twice; the cursor and selection go with the lower
    /// copy (`down`) or stay with the upper.
    fn duplicate(&mut self, down: bool) -> Did {
        let (first, last) = self.line_span();
        let (c, anchor) = (self.cursor, self.anchor);
        let copy = format!("{}\n", &self.text[first..last]);
        self.replace(first, first, &copy, None);
        let by = if down { copy.len() } else { 0 };
        self.cursor = c + by;
        self.anchor = anchor.map(|a| a + by);
        Did::Changed
    }

    /// The selection's lines (or the cursor's) swapped with the line above or below; the
    /// cursor and selection go with them.
    fn move_lines(&mut self, down: bool) -> Did {
        let (first, last) = self.line_span();
        let (c, anchor) = (self.cursor, self.anchor);
        let lines = self.text[first..last].to_string();
        if down {
            if last >= self.text.len() {
                return Did::Moved;
            }
            let end = self.line_end(last + 1);
            let next = self.text[last + 1..end].to_string();
            self.replace(first, end, &format!("{next}\n{lines}"), None);
            self.cursor = c + next.len() + 1;
            self.anchor = anchor.map(|a| a + next.len() + 1);
        } else {
            if first == 0 {
                return Did::Moved;
            }
            let start = self.line_start(first - 1);
            let prev = self.text[start..first - 1].to_string();
            self.replace(start, last, &format!("{lines}\n{prev}"), None);
            self.cursor = c - prev.len() - 1;
            self.anchor = anchor.map(|a| a - prev.len() - 1);
        }
        Did::Changed
    }

    /// A new line below the cursor's (or above), indented as it is; the cursor on it.
    fn open_line(&mut self, below: bool) -> Did {
        let c = self.cursor;
        let (ls, le) = (self.line_start(c), self.line_end(c));
        let indent: String = self.text[ls..le].chars().take_while(|ch| *ch == ' ' || *ch == '\t').collect();
        if below {
            self.replace(le, le, &format!("\n{indent}"), None);
        } else {
            self.replace(ls, ls, &format!("{indent}\n"), None);
            self.cursor = ls + indent.len();
        }
        Did::Changed
    }
}

/// Where `what` is in `text`, in order and apart: as typed (`case`), or upper and lower case
/// alike.
pub fn find_all(text: &str, what: &str, case: bool) -> Vec<(usize, usize)> {
    if what.is_empty() {
        return Vec::new();
    }
    if case {
        return text.match_indices(what).map(|(i, m)| (i, i + m.len())).collect();
    }
    let mut v = Vec::new();
    if what.is_ascii() {
        // Byte by byte: an ASCII byte is never part of a longer character.
        let (t, w) = (text.as_bytes(), what.as_bytes());
        let mut i = 0;
        while i + w.len() <= t.len() {
            if t[i..i + w.len()].eq_ignore_ascii_case(w) {
                v.push((i, i + w.len()));
                i += w.len();
            } else {
                i += 1;
            }
        }
        return v;
    }
    let w: Vec<char> = what.chars().collect();
    let mut i = 0;
    while i < text.len() {
        let mut j = i;
        let whole = w.iter().all(|wc| match text[j..].chars().next() {
            Some(tc) if tc == *wc || tc.to_lowercase().eq(wc.to_lowercase()) => {
                j += tc.len_utf8();
                true
            }
            _ => false,
        });
        if whole {
            v.push((i, j));
            i = j;
        } else {
            i += text[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    v
}

/// 1-based line and column (in characters) of `at` in `text`.
pub fn line_col(text: &str, at: usize) -> (usize, usize) {
    let at = floor_char(text, at.min(text.len()));
    let ls = text[..at].rfind('\n').map_or(0, |i| i + 1);
    (text[..at].matches('\n').count() + 1, text[ls..at].chars().count() + 1)
}

/// The offset of 1-based `line` and `col` (in bytes) in `text`, clamped to the text.
pub fn offset_of(text: &str, line: usize, col: usize) -> usize {
    let mut start = 0;
    for _ in 1..line.max(1) {
        match text[start..].find('\n') {
            Some(i) => start += i + 1,
            None => return text.len(),
        }
    }
    let end = text[start..].find('\n').map_or(text.len(), |i| start + i);
    floor_char(text, (start + col.saturating_sub(1)).min(end))
}

fn floor_char(s: &str, mut i: usize) -> usize {
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Word characters, spaces, and the rest (Ctrl+arrows stop where the kind changes).
fn class(c: char) -> u8 {
    if c.is_whitespace() {
        0
    } else if c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

/// The file's indent step: what its first indented line starts with (a tab, or 2 to 8 spaces).
pub fn indent_unit(text: &str) -> String {
    for l in text.lines() {
        if l.starts_with('\t') {
            return "\t".into();
        }
        let n = l.bytes().take_while(|b| *b == b' ').count();
        if n > 0 && n < l.len() {
            return " ".repeat(n.clamp(2, 8));
        }
    }
    "  ".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NO: Mods = Mods { ctrl: false, shift: false, alt: false, sup: false };
    const SHIFT: Mods = Mods { ctrl: false, shift: true, alt: false, sup: false };
    const CTRL: Mods = Mods { ctrl: true, shift: false, alt: false, sup: false };
    const CTRL_SHIFT: Mods = Mods { ctrl: true, shift: true, alt: false, sup: false };

    fn at_end(s: &str) -> TextArea {
        let mut t = TextArea::new(s);
        t.select(s.len(), s.len());
        t
    }

    #[test]
    fn typing_is_one_undo_step_and_redo_brings_it_back() {
        let mut t = TextArea::new("");
        for c in ["a", "b", "c"] {
            t.insert(c);
        }
        t.key(Key::Char(' '), NO, 1);
        t.key(Key::Left, NO, 1);
        t.insert("X");
        assert_eq!(t.text(), "abXc");
        t.key(Key::Char('z'), CTRL, 1);
        assert_eq!(t.text(), "abc");
        t.key(Key::Char('z'), CTRL, 1);
        assert_eq!(t.text(), "");
        t.key(Key::Char('z'), CTRL_SHIFT, 1);
        assert_eq!(t.text(), "abc");
        t.key(Key::Char('y'), CTRL, 1);
        assert_eq!(t.text(), "abXc");
    }

    #[test]
    fn shift_selects_and_typing_replaces_it_and_cut_takes_it() {
        let mut t = at_end("hello world");
        t.key(Key::Left, CTRL_SHIFT, 1);
        assert_eq!(t.selected(), Some("world"));
        assert_eq!(t.key(Key::Char('c'), CTRL, 1), Did::Copy("world".into()));
        t.insert("there");
        assert_eq!(t.text(), "hello there");
        t.key(Key::Home, NO, 1);
        t.key(Key::Right, SHIFT, 1);
        assert_eq!(t.key(Key::Char('x'), CTRL, 1), Did::Cut("h".into()));
        assert_eq!(t.text(), "ello there");
        // No selection: Ctrl+X takes the line.
        let mut t = TextArea::new("one\ntwo\n");
        assert_eq!(t.key(Key::Char('x'), CTRL, 1), Did::Cut("one\n".into()));
        assert_eq!(t.text(), "two\n");
    }

    #[test]
    fn enter_keeps_the_indent_and_opens_brackets() {
        let mut t = at_end("{\n  \"a\": {");
        t.key(Key::Enter, NO, 1);
        assert_eq!(t.text(), "{\n  \"a\": {\n    ");
        // Between { and }: the } goes on its own line under the opening one.
        let mut t = TextArea::new("{\n  \"hooks\": {}\n}");
        t.select(14, 14);
        t.key(Key::Enter, NO, 1);
        assert_eq!(t.text(), "{\n  \"hooks\": {\n    \n  }\n}");
        assert_eq!(t.line_col(), (3, 5));
        // A file indented with 4 spaces is continued with 4.
        let mut t = at_end("[\n    1,");
        t.key(Key::Enter, NO, 1);
        assert_eq!(t.text(), "[\n    1,\n    ");
    }

    #[test]
    fn tab_and_shift_tab_move_lines_and_backspace_steps_out_of_the_indent() {
        let mut t = TextArea::new("a\nb\nc");
        t.select(0, 3);
        t.key(Key::Tab, NO, 1);
        assert_eq!(t.text(), "  a\n  b\nc");
        t.key(Key::Tab, SHIFT, 1);
        assert_eq!(t.text(), "a\nb\nc");
        let mut t = at_end("{\n    ");
        t.key(Key::Backspace, NO, 1);
        assert_eq!(t.text(), "{\n  ");
        // Tab without a selection: to the next step.
        let mut t = at_end("x");
        t.key(Key::Tab, NO, 1);
        assert_eq!(t.text(), "x ");
    }

    #[test]
    fn long_lines_wrap_at_spaces_and_the_arrows_follow_the_rows() {
        let mut t = TextArea::new("alpha beta gamma delta\nshort");
        t.layout(12);
        let rows: Vec<&str> = t.rows().iter().map(|r| &t.text()[r.start..r.end]).collect();
        assert_eq!(rows, ["alpha beta ", "gamma delta", "short"]);
        assert!(t.rows()[0].first && !t.rows()[1].first);
        // A cursor at the wrap point is drawn at the start of the next row.
        assert_eq!(t.row_of(11), 1);
        t.select(2, 2);
        t.key(Key::Down, NO, 1);
        assert_eq!(t.cursor(), 13);
        t.key(Key::Down, NO, 1);
        assert_eq!(t.line_col(), (2, 3));
        // End on a wrapped row stays on it.
        t.select(0, 0);
        t.key(Key::End, NO, 1);
        assert_eq!(t.row_of(t.cursor()), 0);
        // A word longer than a row breaks anywhere.
        let mut t = TextArea::new(&"x".repeat(20));
        t.layout(8);
        assert_eq!(t.rows().len(), 3);
    }

    #[test]
    fn clicks_place_select_words_and_lines() {
        let mut t = TextArea::new("  \"model\": \"opus\"\nnext");
        t.layout(80);
        t.click(0, 4, false, 2);
        assert_eq!(t.selected(), Some("model"));
        t.click(0, 0, false, 3);
        assert_eq!(t.selected(), Some("  \"model\": \"opus\"\n"));
        t.click(1, 2, false, 1);
        assert_eq!(t.line_col(), (2, 3));
        t.drag(1, 4);
        assert_eq!(t.selected(), Some("xt"));
    }

    #[test]
    fn read_only_moves_and_copies_but_never_changes() {
        let mut t = TextArea::new("abc");
        t.read_only = true;
        t.insert("x");
        t.key(Key::Backspace, NO, 1);
        t.key(Key::Enter, NO, 1);
        t.key(Key::Char('a'), CTRL, 1);
        assert_eq!(t.key(Key::Char('x'), CTRL, 1), Did::Copy("abc".into()));
        assert_eq!(t.text(), "abc");
        assert_eq!(t.rev, 0);
    }

    #[test]
    fn offsets_and_line_columns_round_trip() {
        let s = "{\n  \"é\": 1\n}";
        let at = offset_of(s, 2, 4);
        assert_eq!(&s[at..at + 2], "é");
        assert_eq!(line_col(s, at), (2, 4));
        assert_eq!(offset_of(s, 9, 1), s.len());
    }

    #[test]
    fn the_line_keys_select_delete_copy_move_and_open_lines() {
        let alt = Mods { alt: true, ..NO };
        let alt_shift = Mods { alt: true, shift: true, ..NO };
        // Ctrl+L: the line, then the next too.
        let mut t = TextArea::new("one\ntwo\nthree");
        t.select(1, 1);
        t.key(Key::Char('l'), CTRL, 1);
        assert_eq!(t.selected(), Some("one\n"));
        t.key(Key::Char('l'), CTRL, 1);
        assert_eq!(t.selected(), Some("one\ntwo\n"));
        // Alt+Down moves the cursor's line, and the cursor with it; Alt+Up back.
        t.select(5, 5);
        t.key(Key::Down, alt, 1);
        assert_eq!(t.text(), "one\nthree\ntwo");
        assert_eq!(&t.text()[t.cursor()..], "wo");
        t.key(Key::Up, alt, 1);
        assert_eq!(t.text(), "one\ntwo\nthree");
        t.select(1, 1);
        assert_eq!(t.key(Key::Up, alt, 1), Did::Moved, "the first line goes no higher");
        // Ctrl+Shift+D (or Alt+Shift+Down): a copy below, the cursor in it; Alt+Shift+Up: in the upper.
        t.select(5, 5);
        t.key(Key::Char('d'), CTRL_SHIFT, 1);
        assert_eq!(t.text(), "one\ntwo\ntwo\nthree");
        assert_eq!(t.line_col(), (3, 2));
        t.key(Key::Up, alt_shift, 1);
        assert_eq!(t.text(), "one\ntwo\ntwo\ntwo\nthree");
        assert_eq!(t.line_col(), (3, 2));
        // Ctrl+Shift+K: the line goes; the last one takes the newline before it.
        t.key(Key::Char('k'), CTRL_SHIFT, 1);
        t.key(Key::Char('k'), CTRL_SHIFT, 1);
        assert_eq!(t.text(), "one\ntwo\nthree");
        t.key(Key::End, CTRL, 1);
        t.key(Key::Char('k'), CTRL_SHIFT, 1);
        assert_eq!(t.text(), "one\ntwo");
        // Ctrl+Enter: a line below, indented as this one; Ctrl+Shift+Enter: above.
        let mut t = TextArea::new("fn x() {\n    a();\n}");
        t.select(15, 15);
        t.key(Key::Enter, CTRL, 1);
        t.insert("b();");
        t.key(Key::Enter, CTRL_SHIFT, 1);
        t.insert("c();");
        assert_eq!(t.text(), "fn x() {\n    a();\n    c();\n    b();\n}");
        // Ctrl+] and Ctrl+[: indent and outdent.
        t.key(Key::Char(']'), CTRL, 1);
        assert!(t.text().contains("\n        c();"));
        t.key(Key::Char('['), CTRL, 1);
        assert!(t.text().contains("\n    c();"));
        // None of it in a file that's only looked at.
        let mut t = TextArea::new("one\ntwo");
        t.read_only = true;
        for (k, m) in [(Key::Down, alt), (Key::Char('d'), CTRL_SHIFT), (Key::Char('k'), CTRL_SHIFT), (Key::Enter, CTRL)] {
            t.key(k, m, 1);
        }
        assert_eq!(t.text(), "one\ntwo");
    }

    #[test]
    fn finding_ignores_case_unless_asked_and_replacing_all_is_one_undo() {
        let text = "Foo foo FOO föö FÖÖ";
        assert_eq!(find_all(text, "foo", true), vec![(4, 7)]);
        assert_eq!(find_all(text, "foo", false), vec![(0, 3), (4, 7), (8, 11)]);
        assert_eq!(find_all(text, "föö", false), vec![(12, 17), (18, 23)]);
        assert_eq!(find_all(text, "", false), vec![]);
        assert_eq!(find_all("aaaa", "aa", false), vec![(0, 2), (2, 4)], "apart, not overlapping");
        let mut t = TextArea::new(text);
        t.select(text.len(), text.len());
        let found = find_all(text, "foo", false);
        t.replace_all(&found, "x");
        assert_eq!(t.text(), "x x x föö FÖÖ");
        assert_eq!(&t.text()[t.cursor()..], "", "the cursor stays by its text");
        t.key(Key::Char('z'), CTRL, 1);
        assert_eq!(t.text(), text);
    }
}
