//! A transcript block → styled, wrapped rows. crud-cli's emitters (markdown, diffs, tool headers,
//! results and their collapse limits), with markdown and code brought up to the official CLI's
//! level: lists, quotes, rules, links, tables, and syntax colours per language
//! (from the file's extension or the fence's tag) on every diff row and code block.

use serde_json::Value;

use crate::grid::{BOLD, ITALIC, char_width, str_width};
use crate::session::{Block, Kind};

/// A run of text in one style.
#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub text: String,
    pub fg: u32,
    /// None: whatever is under it (the row's `row_bg`, else the window).
    pub bg: Option<u32>,
    /// grid::BOLD | grid::ITALIC
    pub styles: u8,
}

/// Columns a code block's copy button takes at the right of its first row (" copy " and a gap).
pub const COPY_BUTTON_W: i32 = 10;
/// And a shell block's terminal button, left of it (" >_ " and a gap).
pub const RUN_BUTTON_W: i32 = 5;

/// One drawn row of the transcript.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Line {
    pub spans: Vec<Span>,
    /// Fill the whole row with this background (the user's messages).
    pub row_bg: Option<u32>,
    /// What of the row a copy takes (None: all of it).
    pub copy: Option<CopySpan>,
    /// A code block's rows: the block's code as written (tabs and all), for its copy button
    /// (shared by all of them, so the button can sit on whichever is in view).
    pub code: Option<std::sync::Arc<str>>,
    /// A shell block's rows (```sh, bash, console, …): its code can go to the tab's terminal.
    pub run: bool,
    /// One of the rows the block's pictures are drawn over.
    pub pic: Option<PicRow>,
}

/// A row of a block's pictures (pics.rs): which of their `pics::ROWS`, and the column they start at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PicRow {
    pub row: u8,
    pub col: i32,
    /// The block's pictures this band shows: from the `first`, `count` of them (the last band
    /// takes the rest, its "+N" any that don't fit).
    pub first: u16,
    pub count: u16,
    /// How many rows tall it is.
    pub rows: u8,
    /// Files shown to browse (browse.rs draws them), not pictures.
    pub browse: bool,
    /// A display tool's panel (panel.rs draws it): processes, a profile.
    pub panel: bool,
}

/// A band holds about this many cells across per picture (a 4:3 one, cells being about twice as
/// tall as wide), and a block's pictures take this many bands at most.
const PIC_COLS: usize = 22;
const MOST_BANDS: usize = 8;

/// The part of a row that's text, for copying: the block's lead, hanging indents, code padding,
/// quote bars and line-number gutters are left out, and a row wrapped from the one above joins
/// it again (with the spaces the wrap dropped), so a copy has the text's own lines.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CopySpan {
    /// Characters at the start that aren't copied.
    pub skip: usize,
    /// Characters after them that are.
    pub len: usize,
    /// The row continues the one above (a wrap, not a new line).
    pub join: bool,
    /// Spaces the wrap dropped after this row.
    pub gap: usize,
}

impl Line {
    /// The row's plain text (for copying; rows with a background are padded with spaces).
    pub fn text(&self) -> String {
        self.spans.iter().map(|s| s.text.as_str()).collect()
    }
    /// Its width in columns.
    pub fn width(&self) -> i32 {
        self.spans.iter().map(|s| str_width(&s.text)).sum()
    }
}

// ---------------------------------------------------------------------------------- palette ---

const COL_BRAND: u32 = 0x7d9bff;
pub(crate) const COL_DIM: u32 = 0x8a93a6;
const COL_SEP: u32 = 0x39435a;
const COL_OK: u32 = 0x87d787;
const COL_WARN: u32 = 0xe6c25a;
const COL_ERR: u32 = 0xf38ba8;
pub(crate) const COL_CODEBG: u32 = 0x1c1c1c;
const COL_USER_BG: u32 = 0x2a2f3a;
/// Your messages: the logo's colour, blue (orange in a work account's tab). A step off the logo's
/// own values, so a theme recolouring the logo (Claude Code's colours) can treat them apart.
pub(crate) const COL_USER: u32 = 0x7d9cff;
pub(crate) const COL_USER_WORK: u32 = 0xe0a35b;
const COL_WORK: u32 = crate::chrome::WORK_COLOUR;
const COL_QUEUED: u32 = 0x6b7a99;
const COL_QUOTE_BAR: u32 = 0x59657e;
pub(crate) const FG_ASSISTANT: u32 = 0xf4f4f4;
pub(crate) const FG_THINKING: u32 = 0xa4a4a4;
pub(crate) const FG_SYS: u32 = 0xa4a4a4;
pub(crate) const FG_OUTPUT: u32 = 0xc8c8c8;
pub(crate) const FG_ARG: u32 = 0xdedede;

// Diffs: dark green / red rows, a dim number column, a coloured gutter (the git page's too).
pub(crate) const ADD_BG: u32 = 0x0f3314;
pub(crate) const DEL_BG: u32 = 0x3d1418;
pub(crate) const ADD_GUT: u32 = 0xb6f3b1;
pub(crate) const DEL_GUT: u32 = 0xff9bb8;
pub(crate) const NUM_FG: u32 = 0x8c8c8c;
pub(crate) const CODE_FG: u32 = 0xe6e6e6;

// Syntax colours (Crud-Code's palette; keywords pink, types teal, as the official CLI).
pub(crate) const HL_KW: u32 = 0xe48fd0;
pub(crate) const HL_TYPE: u32 = 0x6fd3b8;
pub(crate) const HL_FN: u32 = 0x82aaff;
pub(crate) const HL_STR: u32 = 0xf3d18e;
pub(crate) const HL_NUM: u32 = 0xf78c6c;
pub(crate) const HL_COMMENT: u32 = 0x7f8388;
pub(crate) const HL_ATTR: u32 = 0x89ddff;
pub(crate) const HL_KEY: u32 = 0x82aaff;
pub(crate) const HL_VAR: u32 = 0x89ddff;
// One off the overlay titles' colour, so a text theme recolours only flags.
pub(crate) const HL_FLAG: u32 = 0x9ab8fe;
pub(crate) const HL_CONST: u32 = 0xf78c6c;
pub(crate) const HL_HEAD: u32 = 0x87afff;
pub(crate) const HL_ICODE: u32 = 0x95d195;
pub(crate) const HL_LINK: u32 = 0x87afff;

/// Rows shown before "… +N lines (ctrl-o to expand)" (the C limits).
const TOOL_LIMIT: usize = 16;
const RESULT_LIMIT: usize = 6;

// ----------------------------------------------------------------------------- cells, rows ---

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Sty {
    fg: u32,
    bg: Option<u32>,
    bold: bool,
    ital: bool,
}

impl Sty {
    fn new(fg: u32) -> Sty {
        Sty { fg, bg: None, bold: false, ital: false }
    }
    fn bold(mut self) -> Sty {
        self.bold = true;
        self
    }
    fn ital(mut self) -> Sty {
        self.ital = true;
        self
    }
    fn fg(mut self, fg: u32) -> Sty {
        self.fg = fg;
        self
    }
    fn on(mut self, bg: Option<u32>) -> Sty {
        self.bg = bg;
        self
    }
    fn styles(&self) -> u8 {
        (if self.bold { BOLD } else { 0 }) | (if self.ital { ITALIC } else { 0 })
    }
}

type Cell = (char, Sty);

fn push(out: &mut Vec<Cell>, s: &str, st: Sty) {
    out.extend(s.chars().map(|c| (c, st)));
}

fn cells_of(s: &str, st: Sty) -> Vec<Cell> {
    s.chars().map(|c| (c, st)).collect()
}

fn cells_width(c: &[Cell]) -> i32 {
    c.iter().map(|(ch, _)| char_width(*ch).max(0)).sum()
}

fn put_range(out: &mut Vec<Cell>, c: &[char], a: usize, b: usize, st: Sty) {
    let b = b.min(c.len());
    out.extend(c[a.min(b)..b].iter().map(|&ch| (ch, st)));
}

/// Text made safe to draw: tabs expanded (stops every 4 columns), terminal escape sequences and
/// other control characters dropped. Newlines are kept.
pub fn sanitize(s: &str) -> String {
    sanitize_upto(s, usize::MAX)
}

/// The same, stopped once it's longer than `limit` bytes (for what's cut there anyway).
fn sanitize_upto(s: &str, limit: usize) -> String {
    let mut out = String::with_capacity(s.len().min(limit.saturating_add(4)));
    let mut col = 0;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if out.len() > limit {
            break;
        }
        match c {
            '\n' => {
                out.push('\n');
                col = 0;
            }
            '\t' => {
                let n = 4 - col % 4;
                out.extend(std::iter::repeat_n(' ', n as usize));
                col += n;
            }
            '\x1b' => match it.peek() {
                // CSI: parameters, then a final byte in @..~.
                Some('[') => {
                    it.next();
                    for d in it.by_ref() {
                        if ('\x40'..='\x7e').contains(&d) {
                            break;
                        }
                    }
                }
                // OSC: up to BEL or ST (ESC \).
                Some(']') => {
                    it.next();
                    while let Some(d) = it.next() {
                        if d == '\x07' {
                            break;
                        }
                        if d == '\x1b' {
                            if it.peek() == Some(&'\\') {
                                it.next();
                            }
                            break;
                        }
                    }
                }
                Some(_) => {
                    it.next();
                }
                None => {}
            },
            c if c.is_control() => {}
            c => {
                out.push(c);
                col += char_width(c).max(0);
            }
        }
    }
    out
}

/// Where to break `cells` into rows of at most `avail` columns: at the last space that fits,
/// else anywhere (a long word, or a character wider than the row on its own). The spaces at a
/// break are dropped; leading indentation is kept.
fn wrap_ranges(cells: &[Cell], avail: i32) -> Vec<(usize, usize)> {
    let avail = avail.max(1);
    let n = cells.len();
    if n == 0 {
        return vec![(0, 0)];
    }
    let mut out = Vec::new();
    let mut s = 0;
    while s < n {
        let (mut w, mut e) = (0, s);
        while e < n {
            let cw = char_width(cells[e].0).max(0);
            if w + cw > avail {
                break;
            }
            w += cw;
            e += 1;
        }
        if e == n {
            out.push((s, n));
            break;
        }
        if e == s {
            e = s + 1;
        }
        let end = (s + 1..=e).rev().find(|&k| cells[k].0 == ' ').unwrap_or(e);
        out.push((s, end));
        s = end;
        while s < n && cells[s].0 == ' ' {
            s += 1;
        }
    }
    out
}

fn to_line(cells: &[Cell], row_bg: Option<u32>) -> Line {
    let mut spans: Vec<Span> = Vec::new();
    let mut cur: Option<Sty> = None;
    for &(ch, st) in cells {
        match spans.last_mut() {
            Some(last) if cur == Some(st) => last.text.push(ch),
            _ => {
                spans.push(Span { text: ch.to_string(), fg: st.fg, bg: st.bg, styles: st.styles() });
                cur = Some(st);
            }
        }
    }
    Line { spans, row_bg, copy: None, code: None, run: false, pic: None }
}

/// The text a selection covers: rows `first..=last` (None: a gap between blocks), from column
/// `c0` of the first to before column `c1` of the last. Each row gives what its `copy` says;
/// wrapped rows join, other rows end with a newline (trailing spaces trimmed).
/// The columns of `line` a copy takes, `[from, to)`, its trailing spaces left out: where a
/// selection is drawn, so it lights only what it copies (not a lead, an indent, a quote bar or a
/// blank row). Empty (from == to) when the row copies nothing visible.
pub fn copy_cols(line: &Line) -> (i32, i32) {
    let (skip, end) = line.copy.map_or((0, usize::MAX), |c| (c.skip, c.skip + c.len));
    let (mut x, mut from, mut to) = (0, None, 0);
    for (k, ch) in line.text().chars().enumerate() {
        let w = char_width(ch).max(1);
        if k >= skip && k < end && ch != ' ' {
            from.get_or_insert(x);
            to = x + w;
        }
        x += w;
    }
    match from {
        Some(f) => (f, to),
        None => (0, 0),
    }
}

pub fn copy_text(rows: &[Option<&Line>], c0: i32, c1: i32) -> String {
    let mut out = String::new();
    for (i, row) in rows.iter().enumerate() {
        let text = row.map(|l| l.text()).unwrap_or_default();
        let info = row.and_then(|l| l.copy);
        let (skip, end) = info.map_or((0, usize::MAX), |c| (c.skip, c.skip + c.len));
        let (a, b) = (if i == 0 { c0 } else { 0 }, if i + 1 == rows.len() { c1 } else { i32::MAX });
        let mut x = 0;
        for (k, ch) in text.chars().enumerate() {
            if x >= a && x < b && k >= skip && k < end {
                out.push(ch);
            }
            x += char_width(ch).max(1);
        }
        if i + 1 < rows.len() {
            let joins = rows[i + 1].and_then(|l| l.copy).is_some_and(|c| c.join);
            match info {
                Some(c) if joins => out.extend(std::iter::repeat_n(' ', c.gap)),
                _ => {
                    let t = out.trim_end_matches(' ').len();
                    out.truncate(t);
                    out.push('\n');
                }
            }
        }
    }
    out
}

/// Collects a block's rows. The block's first row starts with its lead ("⏺ ", "● ", "  ⎿  ", …);
/// every later row is indented by the lead's width, so wrapped text hangs under the text.
struct Out {
    w: i32,
    lines: Vec<Line>,
    lead: Option<Vec<Cell>>,
    indent: i32,
    /// `put`'s `first` is part of the text (a list's bullet, an indent), not a gutter: copied.
    keep_first: bool,
    /// Columns kept free at the right (a code block's first line leaves room for its copy button).
    reserve: i32,
}

impl Out {
    fn new(w: i32) -> Out {
        Out { w: w.max(1), lines: Vec::new(), lead: None, indent: 0, keep_first: false, reserve: 0 }
    }
    /// The next row starts with `s`; rows after it are indented by its width.
    fn lead(&mut self, s: &str, st: Sty) {
        let c = cells_of(s, st);
        self.indent = cells_width(&c);
        self.lead = Some(c);
    }
    /// Columns left for content after the indent and a `pre`-wide prefix.
    fn avail(&self, pre: i32) -> i32 {
        (self.w - self.indent - pre - self.reserve).max(1)
    }
    /// One logical line: `first` before its first row, `cont` before the wrapped ones, then
    /// `body` wrapped. `fill`: a background for everything after the indent, padded to the
    /// right edge (diff rows, code blocks).
    fn put(&mut self, first: &[Cell], cont: &[Cell], body: &[Cell], fill: Option<u32>, row_bg: Option<u32>) {
        let pre_w = cells_width(first).max(cells_width(cont));
        let avail = self.avail(pre_w);
        let ranges = wrap_ranges(body, avail);
        for (j, &(a, b)) in ranges.iter().enumerate() {
            let mut row: Vec<Cell> = match self.lead.take() {
                Some(l) => l,
                None => vec![(' ', Sty::new(FG_ARG)); self.indent as usize],
            };
            let start = row.len();
            let kept = if j == 0 && self.keep_first { first.len() } else { 0 };
            let mut copy = CopySpan { skip: start + if j == 0 { first.len() } else { cont.len() } - kept, len: kept + (b - a), join: j > 0, gap: ranges.get(j + 1).map_or(0, |n| n.0 - b) };
            row.extend_from_slice(if j == 0 { first } else { cont });
            row.extend_from_slice(&body[a..b]);
            if let Some(bg) = fill {
                for c in &mut row[start..] {
                    if c.1.bg.is_none() {
                        c.1.bg = Some(bg);
                    }
                }
                let pad = self.w - cells_width(&row);
                row.extend(std::iter::repeat_n((' ', Sty::new(CODE_FG).on(Some(bg))), pad.max(0) as usize));
            }
            // A window narrower than the lead and prefixes: cut, never overflow.
            let mut used = 0;
            let keep = row.iter().take_while(|(ch, _)| {
                used += char_width(*ch).max(0);
                used <= self.w
            });
            let keep = keep.count();
            row.truncate(keep);
            copy.len = copy.len.min(row.len().saturating_sub(copy.skip));
            let mut line = to_line(&row, row_bg);
            line.copy = Some(copy);
            self.lines.push(line);
        }
    }
    fn text(&mut self, s: &str, st: Sty) {
        self.put(&[], &[], &cells_of(s, st), None, None);
    }
    /// The rows a block's pictures are drawn over (the lead on the first, if nothing took it). A
    /// copy takes one empty line for them.
    fn pics(&mut self, row_bg: Option<u32>) {
        self.pic_band(row_bg, 0, u16::MAX);
    }

    /// `n` pictures `width` cells across (the block's): as many bands as they need (up to
    /// MOST_BANDS).
    fn pic_bands(&mut self, width: usize, n: usize) {
        let per = (width.saturating_sub(self.indent as usize + 2) / PIC_COLS).max(1);
        let bands = n.div_ceil(per).clamp(1, MOST_BANDS);
        for k in 0..bands {
            let count = if k + 1 == bands { u16::MAX } else { per as u16 };
            self.pic_band(None, (k * per) as u16, count);
        }
    }

    fn pic_band(&mut self, row_bg: Option<u32>, first: u16, count: u16) {
        for row in 0..crate::pics::ROWS {
            let cells = match self.lead.take() {
                Some(l) => l,
                None => vec![(' ', Sty::new(FG_ARG)); self.indent as usize],
            };
            let mut line = to_line(&cells, row_bg);
            line.copy = Some(CopySpan { skip: cells.len(), len: 0, join: row > 0, gap: 0 });
            line.pic = Some(PicRow { row, col: self.indent, first, count, rows: crate::pics::ROWS, browse: false, panel: false });
            self.lines.push(line);
        }
    }

    /// Rows kept for files shown to browse: browse.rs draws its path bar and its strip of files
    /// over them. Nothing in them is copied.
    fn browser(&mut self) {
        let rows = crate::browse::ROWS;
        for row in 0..rows {
            let cells = match self.lead.take() {
                Some(l) => l,
                None => vec![(' ', Sty::new(FG_ARG)); self.indent as usize],
            };
            let mut line = to_line(&cells, None);
            line.copy = Some(CopySpan { skip: cells.len(), len: 0, join: row > 0, gap: 0 });
            line.pic = Some(PicRow { row, col: self.indent, first: 0, count: u16::MAX, rows, browse: true, panel: false });
            self.lines.push(line);
        }
    }
    /// Rows kept for a display tool's panel (panel.rs draws it over them). Nothing in them is
    /// copied.
    fn panel(&mut self, rows: usize) {
        let rows = rows.min(u8::MAX as usize) as u8;
        for row in 0..rows {
            let cells = match self.lead.take() {
                Some(l) => l,
                None => vec![(' ', Sty::new(FG_ARG)); self.indent as usize],
            };
            let mut line = to_line(&cells, None);
            line.copy = Some(CopySpan { skip: cells.len(), len: 0, join: row > 0, gap: 0 });
            line.pic = Some(PicRow { row, col: self.indent, first: 0, count: u16::MAX, rows, browse: false, panel: true });
            self.lines.push(line);
        }
    }
    /// "… +N lines  (ctrl-o to expand)"
    fn more(&mut self, n: usize) {
        self.text(&format!("… +{n} line{}  (ctrl-o to expand)", if n == 1 { "" } else { "s" }), Sty::new(COL_DIM).ital());
    }
}

// ---------------------------------------------------------------------------------- blocks ---

/// The rows block `b` draws at `width` columns; `expand` (Ctrl+O) shows collapsed tool output in
/// full. Empty: the block isn't shown (TodoWrite's result, a subagent's tool results, …).
pub fn block_lines(b: &Block, width: i32, expand: bool) -> Vec<Line> {
    block_lines_on(b, width, expand, false)
}

/// The same in a `work` account's tab: your messages in its colour (as its logo), not the blue.
pub fn block_lines_on(b: &Block, width: i32, expand: bool, work: bool) -> Vec<Line> {
    let (mark, you) = if work { (COL_WORK, COL_USER_WORK) } else { (COL_BRAND, COL_USER) };
    let mut o = Out::new(width);
    match b.kind {
        Kind::User => {
            let text = sanitize(&b.text);
            if b.queued {
                o.lead("> ", Sty::new(COL_QUEUED));
                for l in text.split('\n') {
                    o.text(l, Sty::new(COL_QUEUED).ital());
                }
            } else {
                o.lead("> ", Sty::new(mark).bold());
                // Its pictures shown: not "[2 images]" too.
                let text = if b.pics.is_empty() { text.as_str() } else { crate::session::strip_image_note(&text) };
                if !text.is_empty() || b.pics.is_empty() {
                    for l in text.split('\n') {
                        o.put(&[], &[], &cells_of(l, Sty::new(you)), None, Some(COL_USER_BG));
                    }
                }
                if !b.pics.is_empty() {
                    o.pics(Some(COL_USER_BG));
                }
            }
        }
        Kind::Assistant => {
            if b.text.trim().is_empty() {
                return Vec::new();
            }
            o.lead("⏺ ", if stock() { Sty::new(FG_ASSISTANT) } else { Sty::new(COL_BRAND).bold() });
            markdown(&mut o, &b.text, Sty::new(FG_ASSISTANT));
        }
        Kind::Thinking => {
            if b.text.trim().is_empty() {
                return Vec::new();
            }
            o.lead("✻ ", Sty::new(COL_BRAND).bold());
            markdown(&mut o, &b.text, Sty::new(FG_THINKING).ital());
        }
        Kind::Tool => tool(&mut o, b, expand),
        Kind::Result => {
            if result_hidden(b) {
                return Vec::new();
            }
            result(&mut o, b, expand);
        }
        Kind::Sys => markdown(&mut o, &b.text, Sty::new(FG_SYS)),
        Kind::Error => {
            o.lead("✗ ", Sty::new(COL_ERR).bold());
            for l in sanitize(&b.text).split('\n') {
                o.text(l, Sty::new(COL_ERR));
            }
        }
    }
    o.lines
}

/// How far a growing block's layout is settled: the text before byte `cut` (a line's start) is
/// laid out, for good, as its first `rows` lines.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Grown {
    cut: usize,
    pub rows: usize,
}

/// Lay out Claude's words (a reply or its thinking) as they stream in, without laying out what
/// came before again each time: `lines` and `grown` are what the last call left, for the same
/// width. What's before the last paragraph break outside a code block lays out the same whatever
/// comes after it (the Markdown here goes a line at a time, and only code blocks and tables reach
/// past a line, never past a blank one outside a code block), so it's kept; only what follows is
/// laid out again. The same lines as [`block_lines_on`] gives, a piece at a time.
pub fn grow_lines(b: &Block, width: i32, lines: &mut Vec<Line>, grown: &mut Option<Grown>) {
    let (lead, lead_sty, base) = match b.kind {
        Kind::Thinking => ("✻ ", Sty::new(COL_BRAND).bold(), Sty::new(FG_THINKING).ital()),
        _ => ("⏺ ", if stock() { Sty::new(FG_ASSISTANT) } else { Sty::new(COL_BRAND).bold() }, Sty::new(FG_ASSISTANT)),
    };
    let text = b.text.as_str();
    if text.trim().is_empty() {
        lines.clear();
        *grown = None;
        return;
    }
    let from = grown.filter(|g| g.cut <= text.len() && text.is_char_boundary(g.cut) && g.rows <= lines.len()).unwrap_or_default();
    lines.truncate(from.rows);
    let cut = settled_to(text, from.cut);
    let mut o = Out::new(width);
    o.lead(lead, lead_sty);
    if from.cut > 0 {
        // The lead went on the first row, long since: only its indent carries on.
        o.lead = None;
    }
    if cut > from.cut {
        markdown(&mut o, &text[from.cut..cut - 1], base);
    }
    lines.append(&mut o.lines);
    let rows = lines.len();
    markdown(&mut o, &text[cut..], base);
    lines.append(&mut o.lines);
    *grown = Some(Grown { cut, rows });
}

/// The last place at or after `from` (a line's start outside any code block) where text can be cut
/// and what's before it lays out alone as it does in the whole: a line's start just after a blank
/// line, outside a code block. `from` if there's none.
fn settled_to(text: &str, from: usize) -> usize {
    let mut fence: Option<Fence> = None;
    let mut cut = from;
    let mut at = from;
    let mut blank = false;
    for line in text[from..].split_inclusive('\n') {
        if line.contains('\x1b') {
            // (An escape sequence's cleaning can reach past a line's end: none of this.)
            return cut;
        }
        if blank && fence.is_none() && at > from {
            cut = at;
        }
        let l = line.trim_end_matches('\n');
        let l = &sanitize(l);
        match &fence {
            Some(f) if fence_closes(l, f) => fence = None,
            Some(_) => {}
            None => fence = fence_open(l),
        }
        blank = fence.is_none() && l.trim().is_empty() && line.ends_with('\n');
        at += line.len();
    }
    // (The text's end, after a finished blank line: nothing after it yet to lay out.)
    cut
}

/// Results that aren't shown: a subagent's (its own business), TodoWrite's (the checklist says
/// it), and successful file edits (the diff says it).
pub fn result_hidden(b: &Block) -> bool {
    if b.parent.is_some() {
        return true;
    }
    match b.tool.as_deref() {
        Some("TodoWrite") => true,
        // (A file written that has a preview shows it.)
        Some("Edit" | "MultiEdit" | "Write" | "NotebookEdit") => !b.is_error && b.pics.is_empty(),
        _ => false,
    }
}

fn result(o: &mut Out, b: &Block, expand: bool) {
    // The C capped what it stored at 4000 bytes; we keep it all and cap what we lay out.
    let cap = if expand { 200_000 } else { 4000 };
    let mut text = sanitize_upto(&b.text, cap);
    if text.len() > cap {
        let mut cut = cap - 40;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str("\n… (truncated)");
    }
    // Files shown (show_files) and display tools' panels: under the text, not hung from a ⎿
    // (they're wide).
    if b.tool.as_deref() == Some(crate::thumbs::SHOW_TOOL) && b.browse.is_some() {
        o.lead("  ", Sty::new(COL_DIM));
        o.browser();
        return;
    }
    // A display tool's panel: as tall as it needs (a report, a log), or as it is.
    if let Some(p) = b.panel.as_deref() {
        use crate::panel::Panel;
        o.lead("  ", Sty::new(COL_DIM));
        let rows = match p {
            Panel::Report(r) => {
                let cols = o.avail(0);
                r.fit.rows(|| r.guess(cols))
            }
            Panel::Sanitizer(s) => s.fit.rows(|| s.guess()),
            Panel::Github(g) => g.fit.rows(|| g.guess()),
            Panel::Table(t) => t.fit.rows(|| t.guess()),
            Panel::Problems(p) => p.fit.rows(|| p.guess()),
            Panel::Tree(t) => t.fit.rows(|| t.guess()),
            Panel::Diagram(g) => g.fit.rows(|| g.guess()),
            Panel::Processes(live) => live.height(),
            Panel::Profile(_) => crate::profile::ROWS,
            Panel::Man(m) => m.rows(),
        };
        o.panel(rows);
        return;
    }
    o.lead("  ⎿  ", Sty::new(COL_DIM));
    // Pictures (a Read of an image, a screenshot): any text with them, then them, not "[image]".
    if !b.pics.is_empty() {
        // (A Write's "File created successfully at …": its call names the file already.)
        let text = if b.tool.as_deref() == Some("Write") { String::new() } else { text };
        let rest: Vec<&str> = text.split('\n').filter(|l| l.trim() != "[image]").collect();
        let rest = rest.join("\n");
        if !rest.trim().is_empty() {
            let lines = split_lines(&rest, usize::MAX);
            let limit = if expand { usize::MAX } else { RESULT_LIMIT };
            for (k, l) in lines.iter().enumerate() {
                if k >= limit {
                    o.more(lines.len() - k);
                    break;
                }
                o.text(l, Sty::new(if b.is_error { DEL_GUT } else { FG_OUTPUT }));
            }
        }
        let (w, n) = (o.w as usize, b.pics.len());
        o.pic_bands(w, n);
        return;
    }
    // Claude's questions: each answer, under the question's chip.
    if !b.is_error
        && b.tool.as_deref() == Some("AskUserQuestion")
        && let Some(pairs) = crate::ask::parse_result(&b.text)
    {
        let qs = b.input.as_ref().and_then(|i| i.get("questions")).and_then(Value::as_array).cloned().unwrap_or_default();
        for (q, a) in pairs {
            let chip = qs.iter().find(|x| x.get("question").and_then(Value::as_str) == Some(q.as_str())).and_then(|x| x.get("header")).and_then(Value::as_str).map(str::to_string).unwrap_or(q);
            o.text(&format!("{}: {}", sanitize(&chip), sanitize(&a)), Sty::new(COL_DIM));
        }
        return;
    }
    if text.trim().is_empty() {
        o.text("(no output)", Sty::new(COL_DIM).ital());
        return;
    }
    if !b.is_error
        && b.tool.as_deref() == Some("Read")
        && let Some(path) = b.input.as_ref().and_then(|i| i.get("file_path")).and_then(Value::as_str)
    {
        // Any file, highlighted or not: its numbers in a gutter (left out of a copy).
        read_lines(o, &b.text, Lang::from_path(path), expand);
        return;
    }
    if !b.is_error
        && b.tool.as_deref() == Some("Bash")
        && let Some(cmd) = b.input.as_ref().and_then(|i| i.get("command")).and_then(Value::as_str)
    {
        let mut raw = b.text.clone();
        if raw.len() > cap {
            let mut cut = cap - 40;
            while !raw.is_char_boundary(cut) {
                cut -= 1;
            }
            raw.truncate(cut);
        }
        if shell_output(o, &raw, cmd, expand) {
            return;
        }
    }
    let fg = if b.is_error { DEL_GUT } else { FG_OUTPUT };
    let lines = split_lines(&text, usize::MAX);
    let limit = if expand { usize::MAX } else { RESULT_LIMIT };
    for (k, l) in lines.iter().enumerate() {
        if k >= limit {
            o.more(lines.len() - k);
            break;
        }
        o.text(l, Sty::new(fg));
    }
}

/// A Read's output ("   12\tcode" lines): dim numbers, code coloured for the file's language.
fn read_lines(o: &mut Out, raw: &str, lang: Lang, expand: bool) {
    let mut all: Vec<&str> = raw.split('\n').collect();
    while all.last().is_some_and(|l| l.trim().is_empty()) {
        all.pop();
    }
    let split = |l: &str| -> (String, String) {
        match l.split_once('\t') {
            Some((n, c)) if !n.trim().is_empty() && n.trim().bytes().all(|d| d.is_ascii_digit()) => (n.trim().to_string(), sanitize(c)),
            _ => (String::new(), sanitize(l)),
        }
    };
    let limit = if expand { all.len().min(20_000) } else { RESULT_LIMIT };
    let nw = all.iter().take(limit).map(|l| split(l).0.len()).max().unwrap_or(0).max(1);
    let mut st = HlState::default();
    for (k, l) in all.iter().enumerate() {
        if k >= limit {
            o.more(all.len() - k);
            break;
        }
        let (num, code) = split(l);
        let first = cells_of(&format!("{num:>nw$}  "), Sty::new(COL_DIM));
        let cont = cells_of(&" ".repeat(nw + 2), Sty::new(COL_DIM));
        let body = highlight(&code, lang, &mut st, Sty::new(FG_OUTPUT));
        o.put(&first, &cont, &body, None, None);
    }
}

thread_local! {
    /// Tool calls drawn as the stock Claude Code CLI draws them — "● Bash(cmd)", a green bullet,
    /// the name in white — for the "Claude Code" theme. Per thread: only the window's thread
    /// draws, and tests drawing side by side don't see each other's.
    static STOCK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn set_stock(on: bool) {
    STOCK.with(|s| s.set(on));
}

fn stock() -> bool {
    STOCK.with(std::cell::Cell::get)
}

/// A JSON value written out compactly, stopped after `limit` bytes.
fn json_start(v: &Value, limit: usize) -> String {
    struct Upto(Vec<u8>, usize);
    impl std::io::Write for Upto {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.0.len() >= self.1 {
                return Err(std::io::ErrorKind::WriteZero.into());
            }
            self.0.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut w = Upto(Vec::new(), limit);
    let _ = serde_json::to_writer(&mut w, v);
    String::from_utf8_lossy(&w.0).into_owned()
}

fn tool(o: &mut Out, b: &Block, expand: bool) {
    let name = b.tool.clone().unwrap_or_else(|| b.text.clone());
    static NULL: Value = Value::Null;
    let input = b.input.as_ref().unwrap_or(&NULL);
    let s = |k: &str| sanitize(input.get(k).and_then(Value::as_str).unwrap_or(""));
    let nested = b.parent.is_some();
    let st = stock();
    let brand = if st { Sty::new(0xffffff).bold() } else { Sty::new(COL_BRAND).bold() };
    let arg = Sty::new(FG_ARG);
    let dim = Sty::new(COL_DIM);
    o.lead(if nested { "  ⎿ " } else { "● " }, if st { Sty::new(COL_OK) } else { brand });
    let mut head: Vec<Cell> = Vec::new();
    let mut more_head: Vec<Vec<Cell>> = Vec::new();
    // A command's rows: what's before the command on each ("$ ", "Bash(", the later lines' indent)
    // and the stock look's closing ")" aren't copied, so a copy is the command as it ran.
    let (mut head_pre, mut more_pre, mut closed) = (0, 0, false);
    let named = |head: &mut Vec<Cell>, label: &str, rest: &str| {
        push(head, label, brand);
        if st {
            push(head, "(", arg);
            push(head, rest, arg);
            push(head, ")", arg);
        } else if !rest.is_empty() {
            push(head, " ", arg);
            push(head, rest, arg);
        }
    };
    match name.as_str() {
        "Bash" => {
            let cmd = s("command");
            let lines: Vec<&str> = cmd.lines().collect();
            if st {
                push(&mut head, "Bash", brand);
                push(&mut head, "(", arg);
            } else {
                push(&mut head, "$ ", brand);
            }
            head_pre = head.len();
            more_pre = 2;
            let (mut hl, mut hl_doc) = (HlState::default(), HlState::default());
            // Inside a heredoc: (its end marker, its language).
            let mut doc: Option<(String, Lang)> = None;
            let shown = if expand { lines.len() } else { 3 };
            for (k, l) in lines.iter().enumerate().take(shown) {
                let cells = match &doc {
                    Some((end, _)) if l.trim() == end => {
                        doc = None;
                        highlight(l, Lang::Shell, &mut hl, arg)
                    }
                    Some((_, lang)) => highlight(l, *lang, &mut hl_doc, arg),
                    None => {
                        let c = highlight(l, Lang::Shell, &mut hl, arg);
                        if let Some(d) = heredoc(l) {
                            doc = Some(d);
                            hl_doc = HlState::default();
                        }
                        c
                    }
                };
                if k == 0 {
                    head.extend(cells);
                } else {
                    let mut r = cells_of("  ", arg);
                    r.extend(cells);
                    more_head.push(r);
                }
            }
            if lines.len() > shown {
                let n = lines.len() - shown;
                more_head.push(cells_of(&format!("  … +{n} line{}  (ctrl-o to expand)", if n == 1 { "" } else { "s" }), dim.ital()));
            } else if st {
                push(more_head.last_mut().unwrap_or(&mut head), ")", arg);
                closed = true;
            }
        }
        "Read" => {
            let mut rest = s("file_path");
            let off = input.get("offset").and_then(Value::as_i64);
            let lim = input.get("limit").and_then(Value::as_i64);
            match (off, lim) {
                (Some(a), Some(n)) => rest.push_str(&format!(" (lines {}-{})", a, a + n - 1)),
                (Some(a), None) => rest.push_str(&format!(" (from line {a})")),
                (None, Some(n)) => rest.push_str(&format!(" (first {n} lines)")),
                _ => {}
            }
            named(&mut head, "Read", &rest);
        }
        "Write" | "Edit" | "MultiEdit" => named(&mut head, &name, &s("file_path")),
        "NotebookEdit" => named(&mut head, "Edit", &s("notebook_path")),
        "Grep" => {
            named(&mut head, "Grep", &format!("\"{}\"", s("pattern")));
            let where_ = [s("path"), s("glob")].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" ");
            if !where_.is_empty() {
                push(&mut head, &format!(" in {where_}"), dim);
            }
        }
        "Glob" => named(&mut head, "Glob", &s("pattern")),
        "WebFetch" => named(&mut head, "Fetch", &s("url")),
        "WebSearch" => named(&mut head, "Search", &format!("\"{}\"", s("query"))),
        "Task" | "Agent" => {
            named(&mut head, &name, &s("description"));
            let t = s("subagent_type");
            if !t.is_empty() {
                push(&mut head, &format!(" ({t})"), dim);
            }
        }
        "TodoWrite" => named(&mut head, "Update todos", ""),
        "ExitPlanMode" => named(&mut head, "Exit plan mode", ""),
        "AskUserQuestion" => named(&mut head, "Asked", &crate::ask::summary(input)),
        "Skill" => named(&mut head, "Skill", &s("skill")),
        crate::thumbs::SHOW_TOOL => named(&mut head, "Show files", &sanitize(&crate::thumbs::summary(input))),
        crate::report::TOOL => named(&mut head, "Report", &sanitize(&crate::report::title(input))),
        crate::tree::TOOL => named(&mut head, "Tree", &sanitize(&crate::tree::title(input))),
        crate::diagram::TOOL => named(&mut head, "Diagram", &sanitize(&crate::diagram::title(input))),
        crate::sanitizer::TOOL => named(&mut head, "Sanitizer log", &sanitize(&crate::config::tilde(std::path::Path::new(&s("path"))))),
        crate::problems::TOOL => named(&mut head, "Problems", &sanitize(&crate::problems::summary(input))),
        crate::bench::TOOL => named(&mut head, "Benchmarks", &sanitize(&crate::bench::summary(input))),
        crate::packages::TOOL => named(&mut head, "Packages", &sanitize(&crate::packages::summary(input))),
        crate::system::TOOL => named(&mut head, "System", &sanitize(&crate::system::summary(input))),
        crate::network::TOOL => named(&mut head, "Network", &sanitize(&crate::network::summary(input))),
        crate::jsonview::TOOL => named(&mut head, "JSON", &sanitize(&crate::jsonview::summary(input))),
        crate::docs::TOOL => named(&mut head, "Docs", &sanitize(&crate::docs::summary(input))),
        crate::codemap::TOOL => named(&mut head, "Lookup", &sanitize(&crate::codemap::summary(input))),
        crate::codemap::MAP_TOOL => named(&mut head, "Map", &sanitize(&crate::codemap::summary(input))),
        "mcp__crud__man_page" => named(&mut head, "Man", &s("name")),
        crate::table::TOOL => {
            let what = [s("title"), s("path")].into_iter().find(|v| !v.is_empty()).unwrap_or_else(|| "a table".into());
            named(&mut head, "Table", &sanitize(&what))
        }
        crate::github::TOOL => {
            let what = [s("repo"), s("owner")].into_iter().find(|v| !v.is_empty()).unwrap_or_else(|| "your repositories".into());
            named(&mut head, "GitHub", &sanitize(&what))
        }
        crate::profile::TOOL => named(&mut head, "Profile", &sanitize(&crate::config::tilde(std::path::Path::new(&s("path"))))),
        crate::procs::TOOL => named(&mut head, "Processes", &sanitize(&crate::procs::Spec::from(input, None).phrase(true))),
        crate::gitview::GIT_TOOL => {
            let what = if input.get("changes").and_then(Value::as_bool) == Some(true) { "Show changes" } else { "Show git history" };
            named(&mut head, what, &sanitize(&crate::config::tilde(std::path::Path::new(&s("path")))))
        }
        _ => {
            // (Only its start is shown: no more of it written out than that.)
            let j = sanitize(&json_start(input, 2048)).replace('\n', " ");
            let j = if input.is_null() {
                String::new()
            } else if j.chars().count() > 160 {
                format!("{}…", j.chars().take(160).collect::<String>())
            } else {
                j
            };
            push(&mut head, &name, brand);
            if st {
                push(&mut head, "(", arg);
                push(&mut head, &j, dim);
                push(&mut head, ")", arg);
            } else if !j.is_empty() {
                push(&mut head, " ", arg);
                push(&mut head, &j, dim);
            }
        }
    }
    let close = |o: &mut Out| {
        if let Some(c) = o.lines.last_mut().and_then(|l| l.copy.as_mut()) {
            c.len = c.len.saturating_sub(1);
        }
    };
    let pre = head_pre.min(head.len());
    o.put(&head[..pre], &[], &head[pre..], None, None);
    if closed && more_head.is_empty() {
        close(o);
    }
    let n = more_head.len();
    for (k, r) in more_head.into_iter().enumerate() {
        let pre = more_pre.min(r.len());
        o.put(&r[..pre], &[], &r[pre..], None, None);
        if closed && k + 1 == n {
            close(o);
        }
    }
    // (Still being written: its name for now.)
    if nested || b.input.is_none() {
        return;
    }
    match name.as_str() {
        "Edit" => {
            let piece = (s("old_string"), s("new_string"), b.line.unwrap_or(0));
            diff_body(o, "Updated", &s("file_path"), vec![piece], expand);
        }
        "MultiEdit" => {
            let pieces: Vec<(String, String, i64)> = input
                .get("edits")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .enumerate()
                        .map(|(k, e)| {
                            let g = |k: &str| sanitize(e.get(k).and_then(Value::as_str).unwrap_or(""));
                            (g("old_string"), g("new_string"), if k == 0 { b.line.unwrap_or(0) } else { 0 })
                        })
                        .collect()
                })
                .unwrap_or_default();
            diff_body(o, "Updated", &s("file_path"), pieces, expand);
        }
        "Write" => diff_body(o, "Wrote", &s("file_path"), vec![(String::new(), s("content"), 1)], expand),
        "TodoWrite" => {
            let todos = input.get("todos").and_then(Value::as_array).cloned().unwrap_or_default();
            o.lead("  ⎿  ", dim);
            let limit = if expand { usize::MAX } else { TOOL_LIMIT };
            for (k, t) in todos.iter().enumerate() {
                if k >= limit {
                    o.more(todos.len() - k);
                    break;
                }
                let content = sanitize(t.get("content").and_then(Value::as_str).unwrap_or(""));
                let (mark, st) = match t.get("status").and_then(Value::as_str) {
                    Some("completed") => ("✔ ", Sty::new(0x7faf7f)),
                    Some("in_progress") => ("▸ ", Sty::new(COL_WARN).bold()),
                    _ => ("☐ ", Sty::new(0xb0b0b0)),
                };
                o.keep_first = true;
                o.put(&cells_of(mark, st), &cells_of("  ", st), &cells_of(&content, st), None, None);
                o.keep_first = false;
            }
        }
        _ => {}
    }
}

// ----------------------------------------------------------------------------- shell output ---

/// Programs that print a file's text (their file arguments name its language).
const READERS: &[&str] = &["sed", "cat", "head", "tail", "grep", "egrep", "fgrep", "rg", "nl", "awk", "bat", "less"];
/// Programs that print nothing of their own, or only pass text through.
const QUIET: &[&str] =
    &["cd", "pushd", "popd", "export", "set", "unset", "ulimit", "true", "source", ".", "sleep", "cut", "sort", "uniq", "tr", "fold", "column", "wc", "more", "nice", "timeout", "env", "time"];

/// What a shell command prints, judging by the command: the language of the code it shows (one
/// kind of file), whether only that code (no other program's output), whether lines come numbered
/// (`grep -n`), and whether it's a diff.
struct ShellKind {
    lang: Option<Lang>,
    only_code: bool,
    numbered: bool,
    diff: bool,
}

fn shell_kind(cmd: &str) -> ShellKind {
    let mut langs: Vec<Lang> = Vec::new();
    let (mut only_code, mut numbered) = (true, false);
    let diff = ["git diff", "git show", "git log -p", "git stash show", "diff -u", "diff -ru", "diff -r", "git format-patch"].iter().any(|k| cmd.contains(k));
    // Heredoc bodies aren't commands.
    let mut body: Vec<&str> = Vec::new();
    let mut end: Option<String> = None;
    for l in cmd.lines() {
        match &end {
            Some(e) if l.trim() == e => end = None,
            Some(_) => {}
            None => {
                body.push(l);
                end = heredoc(l).map(|d| d.0);
            }
        }
    }
    let joined = body.join("\n");
    for seg in joined.split(['|', ';', '&', '\n', '(', ')']) {
        let words: Vec<&str> = seg.split_whitespace().collect();
        // Skip `VAR=x` prefixes and wrappers like `nice -n 19`.
        let mut i = 0;
        while i < words.len() && (words[i].contains('=') || matches!(words[i], "nice" | "timeout" | "env" | "time" | "command" | "exec")) {
            i += 1;
            while i < words.len() && (words[i].starts_with('-') || words[i].bytes().all(|b| b.is_ascii_digit())) {
                i += 1;
            }
        }
        let Some(first) = words.get(i) else { continue };
        let prog = first.rsplit('/').next().unwrap_or(first);
        let args = &words[i + 1..];
        let git_reads = prog == "git" && args.first().is_some_and(|a| matches!(*a, "show" | "grep" | "cat-file"));
        if prog == "sed" && args.iter().any(|a| a.starts_with("-i")) {
            continue;
        }
        if !READERS.contains(&prog) && !git_reads {
            if !QUIET.contains(&prog) && !(prog.bytes().all(|b| b.is_ascii_digit()) || prog.starts_with('>') || prog.starts_with('<')) {
                only_code = false;
            }
            continue;
        }
        if matches!(prog, "grep" | "egrep" | "fgrep" | "rg" | "git") && args.iter().any(|a| *a == "--line-number" || (a.starts_with('-') && !a.starts_with("--") && a.contains('n'))) {
            numbered = true;
        }
        if prog == "nl" || (prog == "cat" && args.contains(&"-n")) {
            numbered = true;
        }
        for w in args {
            let w = w.trim_matches(|c| c == '\'' || c == '"');
            if w.starts_with('-') || w.starts_with('>') || w.starts_with('<') {
                continue;
            }
            // `git show rev:path`
            let w = w.rsplit(':').next().unwrap_or(w);
            let l = Lang::from_path(w);
            if l != Lang::Plain && !langs.contains(&l) {
                langs.push(l);
            }
        }
    }
    ShellKind { lang: if langs.len() == 1 { Some(langs[0]) } else { None }, only_code, numbered, diff }
}

/// `cmd <<'EOF'` on this line: (the end marker, the body's language).
fn heredoc(line: &str) -> Option<(String, Lang)> {
    let at = line.find("<<")?;
    if line[at..].starts_with("<<<") {
        return None;
    }
    let rest = line[at + 2..].trim_start_matches('-').trim_start();
    let end: String = rest.trim_start_matches(['\'', '"']).chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
    if end.is_empty() {
        return None;
    }
    // What reads it: the last command before the `<<`.
    let before = &line[..at];
    let seg = before.rsplit(['|', ';', '&', '(']).next().unwrap_or(before);
    let words: Vec<&str> = seg.split_whitespace().collect();
    let prog = words.iter().find(|w| !w.contains('=')).map(|w| w.rsplit('/').next().unwrap_or(w)).unwrap_or("");
    let lang = if prog.starts_with("python") {
        Lang::Python
    } else if matches!(prog, "node" | "deno" | "bun" | "tsx" | "ts-node") {
        Lang::Js
    } else if matches!(prog, "bash" | "sh" | "zsh" | "dash") {
        Lang::Shell
    } else if matches!(prog, "pwsh" | "powershell") {
        Lang::PowerShell
    } else if matches!(prog, "cat" | "tee") {
        // `cat > file.rs <<EOF`: the file's language.
        words.iter().rev().map(|w| w.trim_start_matches('>').trim_matches(['\'', '"'])).map(Lang::from_path).find(|l| *l != Lang::Plain).unwrap_or(Lang::Plain)
    } else {
        Lang::Generic
    };
    Some((end, lang))
}

/// `path:12:code` / `path-12-code` (grep over several files): (path, number, code).
fn path_num(l: &str) -> Option<(&str, &str, &str)> {
    for (i, c) in l.char_indices() {
        if c != ':' && c != '-' {
            continue;
        }
        let path = &l[..i];
        if path.is_empty() || path.contains(' ') || Lang::from_path(path) == Lang::Plain {
            continue;
        }
        let rest = &l[i + 1..];
        let n = rest.bytes().take_while(u8::is_ascii_digit).count();
        if n > 0 && matches!(rest.as_bytes().get(n), Some(b':') | Some(b'-')) {
            return Some((path, &rest[..n], &rest[n + 1..]));
        }
    }
    None
}

/// `12:code` / `12-code` (grep -n) or `    12\tcode` (cat -n, nl): (number, code).
fn num_code(l: &str) -> Option<(&str, &str)> {
    let t = l.trim_start();
    let n = t.bytes().take_while(u8::is_ascii_digit).count();
    if n == 0 {
        return None;
    }
    match t.as_bytes().get(n) {
        Some(b':') | Some(b'-') if t.len() == l.len() => Some((&t[..n], &t[n + 1..])),
        Some(b'\t') => Some((&t[..n], &t[n + 1..])),
        _ => None,
    }
}

/// A shell command's output drawn as what it is: highlighted code, numbered lines in a gutter, or a
/// diff. False: it's just text.
fn shell_output(o: &mut Out, raw: &str, cmd: &str, expand: bool) -> bool {
    let k = shell_kind(cmd);
    let lines = split_lines(raw, usize::MAX);
    if (k.diff || raw.starts_with("diff --git")) && lines.iter().any(|l| l.starts_with("@@ ") || l.starts_with("diff --git")) {
        shell_diff(o, &lines, expand);
        return true;
    }
    let numbered = |l: &&str| path_num(l).is_some() || (k.numbered && num_code(l).is_some());
    if k.lang.is_none() && !lines.iter().any(|l| path_num(l).is_some()) {
        return false;
    }
    if !k.only_code && !lines.iter().any(numbered) {
        return false;
    }
    let limit = if expand { usize::MAX } else { RESULT_LIMIT };
    let nw = lines.iter().take(limit).filter_map(|l| if k.numbered { num_code(l).map(|x| x.0.len()) } else { None }).max().unwrap_or(0);
    let base = Sty::new(FG_OUTPUT);
    let mut st = HlState::default();
    let mut last_path = String::new();
    for (i, l) in lines.iter().enumerate() {
        if i >= limit {
            o.more(lines.len() - i);
            break;
        }
        if *l == "--" {
            st = HlState::default();
            o.text("--", Sty::new(COL_DIM));
            continue;
        }
        if let Some((path, num, code)) = path_num(l) {
            if path != last_path {
                st = HlState::default();
                last_path = path.to_string();
            }
            let mut first = cells_of(path, Sty::new(COL_DIM));
            push(&mut first, &format!(":{num}  "), Sty::new(NUM_FG));
            let body = highlight(&sanitize(code), Lang::from_path(path), &mut st, base);
            o.keep_first = true;
            o.put(&first, &cells_of("  ", base), &body, None, None);
            o.keep_first = false;
        } else if k.numbered
            && let Some((num, code)) = num_code(l)
        {
            let first = cells_of(&format!("{num:>nw$}  "), Sty::new(NUM_FG));
            let cont = cells_of(&" ".repeat(nw + 2), base);
            let body = match k.lang {
                Some(lang) => highlight(&sanitize(code), lang, &mut st, base),
                None => cells_of(&sanitize(code), base),
            };
            // The command printed these numbers: they're its output.
            o.keep_first = true;
            o.put(&first, &cont, &body, None, None);
            o.keep_first = false;
        } else {
            match k.lang.filter(|_| k.only_code) {
                Some(lang) => {
                    let body = highlight(&sanitize(l), lang, &mut st, base);
                    o.put(&[], &[], &body, None, None);
                }
                None => o.text(&sanitize(l), base),
            }
        }
    }
    true
}

/// `git diff` and friends: +/- rows on green and red, code coloured for each file's language.
fn shell_diff(o: &mut Out, lines: &[&str], expand: bool) {
    let limit = if expand { usize::MAX } else { TOOL_LIMIT };
    let mut lang = Lang::Plain;
    let (mut hl_old, mut hl_new) = (HlState::default(), HlState::default());
    for (i, l) in lines.iter().enumerate() {
        if i >= limit {
            o.more(lines.len() - i);
            break;
        }
        let l = sanitize(l);
        let file = |p: &str| p.trim().trim_start_matches("a/").trim_start_matches("b/").to_string();
        if let Some(rest) = l.strip_prefix("diff --git ") {
            lang = Lang::from_path(&file(rest.rsplit(' ').next().unwrap_or("")));
            (hl_old, hl_new) = (HlState::default(), HlState::default());
            o.text(&l, Sty::new(0xffffff).bold());
        } else if l.starts_with("+++ ") || l.starts_with("--- ") {
            let p = file(&l[4..]);
            if p != "/dev/null" {
                lang = Lang::from_path(&p);
            }
            o.text(&l, Sty::new(COL_DIM).bold());
        } else if l.starts_with("@@") {
            (hl_old, hl_new) = (HlState::default(), HlState::default());
            o.text(&l, Sty::new(HL_ATTR));
        } else if let Some(code) = l.strip_prefix('+') {
            let st = Sty::new(CODE_FG).on(Some(ADD_BG));
            let first = vec![('+', Sty::new(ADD_GUT).on(Some(ADD_BG))), (' ', st)];
            o.put(&first, &[(' ', st), (' ', st)], &highlight(code, lang, &mut hl_new, st), Some(ADD_BG), None);
        } else if let Some(code) = l.strip_prefix('-') {
            let st = Sty::new(CODE_FG).on(Some(DEL_BG));
            let first = vec![('-', Sty::new(DEL_GUT).on(Some(DEL_BG))), (' ', st)];
            o.put(&first, &[(' ', st), (' ', st)], &highlight(code, lang, &mut hl_old, st), Some(DEL_BG), None);
        } else if let Some(code) = l.strip_prefix(' ') {
            let st = Sty::new(CODE_FG);
            let body = highlight(code, lang, &mut hl_new, st);
            hl_old = hl_new.clone();
            o.put(&[(' ', st), (' ', st)], &[(' ', st), (' ', st)], &body, None, None);
        } else {
            // commit/Author/Date/index lines and the like.
            o.text(&l, Sty::new(COL_DIM));
        }
    }
}

// ------------------------------------------------------------------------------------ diffs ---

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DKind {
    Add,
    Del,
    Ctx,
}

#[derive(Clone, Debug, PartialEq)]
enum DRow {
    Line {
        kind: DKind,
        num: i64,
        text: String,
    },
    /// ⋯ lines left out.
    Elide,
}

/// `s` as lines, without the empty one after a trailing newline (at most `max`).
fn split_lines(s: &str, max: usize) -> Vec<&str> {
    if s.is_empty() {
        return Vec::new();
    }
    let mut v: Vec<&str> = s.split('\n').collect();
    if s.ends_with('\n') {
        v.pop();
    }
    v.truncate(max);
    v
}

/// The C emit_diff: drop the common prefix and suffix, show what changed with 3 lines of
/// context either side. `start`: the file line `old` starts at (≤ 0: unknown, no numbers).
/// Returns (added, removed, rows).
fn diff_rows(old: &str, new: &str, start: i64) -> (usize, usize, Vec<DRow>) {
    let o = split_lines(old, 2048);
    let n = split_lines(new, 2048);
    let mut pre = 0;
    while pre < o.len() && pre < n.len() && o[pre] == n[pre] {
        pre += 1;
    }
    let mut suf = 0;
    while suf < o.len() - pre && suf < n.len() - pre && o[o.len() - 1 - suf] == n[n.len() - 1 - suf] {
        suf += 1;
    }
    let num = |k: usize| if start > 0 { start + k as i64 } else { 0 };
    let line = |kind, k: usize, t: &str| DRow::Line { kind, num: num(k), text: t.to_string() };
    const CTX: usize = 3;
    let mut rows = Vec::new();
    let cs = pre.saturating_sub(CTX);
    if cs > 0 {
        rows.push(DRow::Elide);
    }
    for (k, t) in o.iter().enumerate().take(pre).skip(cs) {
        rows.push(line(DKind::Ctx, k, t));
    }
    for (k, t) in o.iter().enumerate().take(o.len() - suf).skip(pre) {
        rows.push(line(DKind::Del, k, t));
    }
    for (k, t) in n.iter().enumerate().take(n.len() - suf).skip(pre) {
        rows.push(line(DKind::Add, k, t));
    }
    let ce = (n.len() - suf + CTX).min(n.len());
    for (k, t) in n.iter().enumerate().take(ce).skip(n.len() - suf) {
        rows.push(line(DKind::Ctx, k, t));
    }
    if ce < n.len() {
        rows.push(DRow::Elide);
    }
    (n.len() - suf - pre, o.len() - suf - pre, rows)
}

/// "⎿ Updated path +A -D", then the numbered, coloured, highlighted rows.
fn diff_body(o: &mut Out, verb: &str, path: &str, pieces: Vec<(String, String, i64)>, expand: bool) {
    let lang = Lang::from_path(path);
    let (mut adds, mut dels, mut rows) = (0, 0, Vec::new());
    for (k, (old, new, start)) in pieces.iter().enumerate() {
        if k > 0 {
            rows.push(DRow::Elide);
        }
        let (a, d, r) = diff_rows(old, new, *start);
        adds += a;
        dels += d;
        rows.extend(r);
    }
    let dim = Sty::new(COL_DIM);
    o.lead("  ⎿  ", dim);
    let mut sum = cells_of(&format!("{verb} "), Sty::new(FG_OUTPUT));
    push(&mut sum, path, Sty::new(0xffffff).bold());
    if adds > 0 {
        push(&mut sum, &format!(" +{adds}"), Sty::new(COL_OK));
    }
    if dels > 0 {
        push(&mut sum, &format!(" -{dels}"), Sty::new(COL_ERR));
    }
    if adds == 0 && dels == 0 {
        push(&mut sum, " (no changes)", dim);
    }
    o.put(&[], &[], &sum, None, None);

    let nw = rows
        .iter()
        .filter_map(|r| match r {
            DRow::Line { num, .. } if *num > 0 => Some(num.to_string().len()),
            _ => None,
        })
        .max()
        .unwrap_or(0)
        .max(3);
    let limit = if expand { usize::MAX } else { TOOL_LIMIT };
    // Old and new text are highlighted as separate streams (a comment opened in a removed line
    // mustn't colour the added ones); context lines belong to both.
    let (mut hl_old, mut hl_new) = (HlState::default(), HlState::default());
    for (k, r) in rows.iter().enumerate() {
        if k >= limit {
            o.more(rows.len() - k);
            break;
        }
        match r {
            DRow::Elide => o.text(&format!("{:>nw$}", "⋯"), dim),
            DRow::Line { kind, num, text } => {
                let (bg, gut, g) = match kind {
                    DKind::Add => (Some(ADD_BG), ADD_GUT, '+'),
                    DKind::Del => (Some(DEL_BG), DEL_GUT, '-'),
                    DKind::Ctx => (None, NUM_FG, ' '),
                };
                let base = Sty::new(CODE_FG).on(bg);
                let mut first = cells_of(&if *num > 0 { format!("{num:>nw$}") } else { " ".repeat(nw) }, Sty::new(NUM_FG).on(bg));
                first.push((' ', base));
                first.push((g, Sty::new(gut).on(bg)));
                first.push((' ', base));
                let cont = vec![(' ', base); first.len()];
                let code = match kind {
                    DKind::Del => highlight(text, lang, &mut hl_old, base),
                    DKind::Add => highlight(text, lang, &mut hl_new, base),
                    DKind::Ctx => {
                        let c = highlight(text, lang, &mut hl_new, base);
                        hl_old = hl_new.clone();
                        c
                    }
                };
                o.put(&first, &cont, &code, bg, None);
            }
        }
    }
}

// --------------------------------------------------------------------------------- markdown ---

struct Fence {
    ch: char,
    len: usize,
    indent: usize,
    lang: Lang,
    /// No language given (```), one not known, or plain text's: its first line decides (a
    /// command: shell).
    untagged: bool,
}

fn fence_open(line: &str) -> Option<Fence> {
    let t = line.trim_start();
    let indent = line.len() - t.len();
    let ch = t.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let len = t.chars().take_while(|c| *c == ch).count();
    if len < 3 {
        return None;
    }
    let info = t[len..].trim();
    if ch == '`' && info.contains('`') {
        return None;
    }
    let tag = info.split(|c: char| c.is_whitespace() || c == '{' || c == ',').next().unwrap_or("");
    let lang = Lang::from_tag(tag);
    let texty = matches!(tag.to_ascii_lowercase().as_str(), "text" | "txt" | "plain" | "plaintext");
    Some(Fence { ch, len, indent, lang: if texty { Lang::Generic } else { lang }, untagged: tag.is_empty() || texty || lang == Lang::Generic })
}

/// Whether a code block given no language is commands to run: its first line (past comments) is
/// a prompt's (`$ `), or starts with sudo, a shell builtin, a program's path, or a program
/// installed here. Not a line of output ("test result: ok") or of another language ("import os").
fn commands(body: &[&str]) -> bool {
    let Some(first) = body.iter().map(|l| l.trim()).find(|l| !l.is_empty() && !(l.starts_with('#') && !l.starts_with("#!"))) else { return false };
    // Claude Code's `! command`.
    if let Some(rest) = first.strip_prefix("! ") {
        return commands(&[rest]);
    }
    if first.starts_with("$ ") || first.starts_with("#!") && first.contains("sh") {
        return true;
    }
    let mut words = first.split_whitespace().skip_while(|w| w.split_once('=').is_some_and(|(k, _)| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')));
    let Some(cmd) = words.next() else { return false };
    // "error: …", "test result: ok": what a program said.
    if cmd.ends_with(':') || words.next().is_some_and(|w| w.ends_with(':')) || first.ends_with(['{', ':', ';']) {
        return false;
    }
    // Shell builtins, and programs every system has.
    const KNOWN: &[&str] = &[
        "sudo", "doas", "cd", "export", "source", ".", "echo", "printf", "unset", "alias", "eval", "exec", "ulimit", "umask", "pushd", "popd", "env", "nohup", "time", "chmod", "chown", "mkdir", "rm",
        "cp", "mv", "ln", "set", "trap", "if", "for", "while", "until", "case", "read", "test", "[", "[[", "declare", "local", "readonly", "shopt", "command",
    ];
    // Words that start lines of other languages, and are programs too (ImageMagick's import).
    const NOT: &[&str] = &["import", "from", "use", "package", "return", "select", "with", "def", "class", "let", "const", "var"];
    if KNOWN.contains(&cmd) {
        return true;
    }
    if NOT.contains(&cmd.to_ascii_lowercase().as_str()) {
        return false;
    }
    if cmd.starts_with("./") || cmd.starts_with("~/") {
        return true;
    }
    if cmd.starts_with('/') {
        return executable(std::path::Path::new(cmd));
    }
    cmd.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+')) && installed(cmd)
}

fn executable(p: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Whether `cmd` is a program in PATH (asked once each).
fn installed(cmd: &str) -> bool {
    static SEEN: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, bool>>> = std::sync::OnceLock::new();
    let seen = SEEN.get_or_init(Default::default);
    if let Some(&b) = seen.lock().ok().as_ref().and_then(|m| m.get(cmd)) {
        return b;
    }
    let found = std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|d| executable(&d.join(cmd))));
    if let Ok(mut m) = seen.lock() {
        m.insert(cmd.to_string(), found);
    }
    found
}

fn fence_closes(line: &str, f: &Fence) -> bool {
    let t = line.trim();
    t.chars().count() >= f.len && t.chars().all(|c| c == f.ch)
}

fn is_hr(t: &str) -> bool {
    let t = t.trim();
    let Some(c) = t.chars().next().filter(|c| matches!(c, '-' | '*' | '_')) else { return false };
    t.chars().filter(|x| !x.is_whitespace()).all(|x| x == c) && t.chars().filter(|x| *x == c).count() >= 3
}

/// A markdown table row's cells (outer pipes optional, `\|` escapes a pipe).
fn split_row(line: &str) -> Vec<String> {
    let t = line.trim();
    let t = t.strip_prefix('|').unwrap_or(t);
    let t = if t.ends_with('|') && !t.ends_with("\\|") { &t[..t.len() - 1] } else { t };
    let mut cells = vec![String::new()];
    let mut it = t.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\\' if it.peek() == Some(&'|') => {
                it.next();
                cells.last_mut().unwrap().push('|');
            }
            '|' => cells.push(String::new()),
            c => cells.last_mut().unwrap().push(c),
        }
    }
    cells.into_iter().map(|c| c.trim().to_string()).collect()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Align {
    Left,
    Center,
    Right,
}

/// The `|---|:--:|` row under a table's header: its alignments, if that's what it is.
fn table_sep(line: &str) -> Option<Vec<Align>> {
    if !line.contains('-') {
        return None;
    }
    let cells = split_row(line);
    cells
        .iter()
        .map(|c| {
            let inner = c.trim_start_matches(':').trim_end_matches(':');
            if inner.is_empty() || !inner.chars().all(|x| x == '-') {
                return None;
            }
            Some(match (c.starts_with(':'), c.ends_with(':')) {
                (true, true) => Align::Center,
                (false, true) => Align::Right,
                _ => Align::Left,
            })
        })
        .collect()
}

fn table(o: &mut Out, rows: &[Vec<String>], align: &[Align], base: Sty) {
    let ncols = rows.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let rendered: Vec<Vec<Vec<Cell>>> = rows
        .iter()
        .enumerate()
        .map(|(ri, r)| {
            (0..ncols)
                .map(|c| {
                    let chars: Vec<char> = r.get(c).map(|x| x.chars().collect()).unwrap_or_default();
                    let mut out = Vec::new();
                    inline(&chars, if ri == 0 { base.bold() } else { base }, &mut out);
                    out
                })
                .collect()
        })
        .collect();
    table_cells(o, &rendered, align, true, base);
}

/// A table of cells already styled, `ncols` wide (rows short of it padded); `header`: the first
/// row is one, ruled off under it.
fn table_cells(o: &mut Out, rendered: &[Vec<Vec<Cell>>], align: &[Align], header: bool, base: Sty) {
    let ncols = rendered.iter().map(Vec::len).max().unwrap_or(1).max(1);
    fn at(r: &[Vec<Cell>], c: usize) -> &[Cell] {
        r.get(c).map_or(&[], Vec::as_slice)
    }
    let mut widths: Vec<i32> = (0..ncols).map(|c| rendered.iter().map(|r| cells_width(at(r, c))).max().unwrap_or(0).max(1)).collect();
    let sepw = 3 * (ncols as i32 - 1);
    let avail = o.avail(0);
    // Too wide: take a column from the widest until it fits (cells then wrap inside themselves).
    while widths.iter().sum::<i32>() + sepw > avail {
        let (k, m) = widths.iter().copied().enumerate().max_by_key(|(_, w)| *w).unwrap();
        if m <= 3 {
            break;
        }
        widths[k] -= 1;
    }
    let sep = Sty::new(COL_SEP);
    for (ri, r) in rendered.iter().enumerate() {
        let wrapped: Vec<Vec<(usize, usize)>> = (0..ncols).map(|c| wrap_ranges(at(r, c), widths[c])).collect();
        let h = wrapped.iter().map(Vec::len).max().unwrap_or(1);
        for line in 0..h {
            let mut row = Vec::new();
            for c in 0..ncols {
                if c > 0 {
                    push(&mut row, " │ ", sep);
                }
                let seg: &[Cell] = wrapped[c].get(line).map(|&(a, b)| &at(r, c)[a..b]).unwrap_or(&[]);
                let pad = (widths[c] - cells_width(seg)).max(0) as usize;
                let (lp, rp) = match align.get(c).copied().unwrap_or(Align::Left) {
                    Align::Left => (0, pad),
                    Align::Right => (pad, 0),
                    Align::Center => (pad / 2, pad - pad / 2),
                };
                row.extend(std::iter::repeat_n((' ', base), lp));
                row.extend_from_slice(seg);
                row.extend(std::iter::repeat_n((' ', base), rp));
            }
            o.put(&[], &[], &row, None, None);
        }
        if ri == 0 && header {
            let mut row = Vec::new();
            for (c, w) in widths.iter().enumerate() {
                if c > 0 {
                    push(&mut row, "─┼─", sep);
                }
                push(&mut row, &"─".repeat(*w as usize), sep);
            }
            o.put(&[], &[], &row, None, None);
        }
    }
}

/// A command given on a line of its own in `code` (after a label, perhaps: "**Install:**
/// `sudo pacman -U …`") as a code block of its own, so it can be run in the terminal as a block's
/// can. A command only mentioned in a sentence stays as it is.
fn lift_commands(text: &str) -> std::borrow::Cow<'_, str> {
    let mut out: Vec<String> = Vec::new();
    let mut lifted = false;
    let mut fence: Option<Fence> = None;
    for line in text.split('\n') {
        match &fence {
            Some(f) if fence_closes(line, f) => fence = None,
            Some(_) => {}
            None => fence = fence_open(line),
        }
        if fence.is_none()
            && list_item(line.trim_start()).is_none()
            && let Some((label, cmd)) = lone_command(line)
        {
            if !label.is_empty() {
                out.push(label.to_string());
            }
            out.extend(["```sh".to_string(), cmd.to_string(), "```".to_string()]);
            lifted = true;
            continue;
        }
        out.push(line.to_string());
        // Several commands that change the system in one line: a block for each, under it (one
        // alone puts its buttons on the line itself).
        let several = if fence.is_none() { to_offer(line) } else { Vec::new() };
        if several.len() > 1 {
            for cmd in several {
                out.extend(["```sh".to_string(), cmd.to_string(), "```".to_string()]);
            }
            lifted = true;
        }
    }
    if lifted { std::borrow::Cow::Owned(out.join("\n")) } else { std::borrow::Cow::Borrowed(text) }
}

/// The commands in a line's `code` to offer to the terminal: the one it is alone (after a
/// label, perhaps, or a list's marker), else those that change the system.
fn to_offer(line: &str) -> Vec<&str> {
    let t = line.trim_start();
    let item = list_item(t).map_or(t, |(_, rest)| rest);
    if let Some((_, cmd)) = lone_command(item) {
        return vec![cmd];
    }
    let mut v: Vec<&str> = code_spans(item).into_iter().map(str::trim).filter(|c| changes_system(c)).collect();
    v.dedup();
    v
}

/// The `code` in a line of text.
fn code_spans(t: &str) -> Vec<&str> {
    let b = t.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'`' {
            i += 1;
            continue;
        }
        let n = b[i..].iter().take_while(|&&c| c == b'`').count();
        let from = i + n;
        // Its end: a run of as many.
        let mut j = from;
        let mut end = None;
        while j < b.len() {
            if b[j] == b'`' {
                let m = b[j..].iter().take_while(|&&c| c == b'`').count();
                if m == n {
                    end = Some(j);
                    break;
                }
                j += m;
            } else {
                j += 1;
            }
        }
        match end {
            Some(e) => {
                out.push(&t[from..e]);
                i = e + n;
            }
            None => break,
        }
    }
    out
}

/// Whether a command changes the system, as one to offer is: run as root, installing, removing or
/// upgrading packages, starting or enabling services, the boot and the kernel's set-up, users,
/// disks, a script piped to a shell, or files under the system's folders.
fn changes_system(cmd: &str) -> bool {
    if !commands(&[cmd]) || cmd.split_whitespace().count() < 2 && !matches!(cmd.trim(), "reboot" | "poweroff") {
        return false;
    }
    let words: Vec<&str> = cmd.split_whitespace().skip_while(|w| w.split_once('=').is_some_and(|(k, _)| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))).collect();
    let Some(&prog) = words.first() else { return false };
    let prog = prog.rsplit('/').next().unwrap_or(prog);
    let args = &words[1..];
    let has = |v: &[&str]| args.iter().any(|a| v.contains(a));
    // Piped into a shell or root: an install script.
    if cmd.split('|').skip(1).any(|p| matches!(p.split_whitespace().next(), Some("sh" | "bash" | "zsh" | "sudo" | "doas"))) {
        return true;
    }
    match prog {
        "sudo" | "doas" | "pkexec" | "run0" | "su" => true,
        // pacman's and its helpers' changes: -S (not a search or a look), -U, -R, -D.
        "pacman" | "paru" | "yay" | "pikaur" | "aura" | "pamac" => {
            let op = args.iter().find(|a| a.starts_with('-'));
            match op {
                None => prog != "pacman" && (args.is_empty() || !matches!(args[0], "-h" | "--help" | "-V")),
                Some(o) if o.starts_with("--") => matches!(*o, "--sync" | "--upgrade" | "--remove" | "--database"),
                Some(o) => {
                    let o = &o[1..];
                    o.starts_with('U') || o.starts_with('R') || o.starts_with('D') || (o.starts_with('S') && !o[1..].contains(['s', 'i', 'l', 'g', 'p']))
                }
            }
        }
        "makepkg" => has(&["-i", "-si", "-is", "-sri", "-csi", "-sic", "--install"]) || args.iter().any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('i')),
        "apt" | "apt-get" | "dnf" | "yum" | "zypper" | "flatpak" | "snap" | "brew" | "pip" | "pip3" | "pipx" | "cargo" | "npm" | "pnpm" | "yarn" | "gem" | "go" | "rustup" | "dkms" => {
            has(&["install", "remove", "uninstall", "purge", "upgrade", "update", "dist-upgrade", "full-upgrade", "autoremove", "reinstall", "add", "i"]) && !(prog == "go" && !has(&["install"]))
        }
        "systemctl" => args.iter().find(|a| !a.starts_with('-')).is_some_and(|v| {
            !matches!(
                *v,
                "status" | "show" | "cat" | "list-units" | "list-unit-files" | "list-timers" | "list-sockets" | "list-dependencies" | "is-active" | "is-enabled" | "is-failed" | "help" | "get-default"
            )
        }),
        "mkinitcpio" | "grub-mkconfig" | "grub-install" | "bootctl" | "update-grub" | "dracut" | "modprobe" | "rmmod" | "insmod" | "depmod" | "chsh" | "usermod" | "useradd" | "userdel"
        | "groupadd" | "gpasswd" | "passwd" | "visudo" | "mount" | "umount" | "swapon" | "swapoff" | "fdisk" | "parted" | "wipefs" | "cryptsetup" | "dd" | "reboot" | "poweroff" | "shutdown"
        | "ufw" | "iptables" | "nft" | "firewall-cmd" => true,
        p if p.starts_with("mkfs") => true,
        "sysctl" => has(&["-w", "--write", "-p", "--load", "--system"]),
        "timedatectl" | "hostnamectl" | "localectl" | "resolvectl" => args.first().is_some_and(|a| a.starts_with("set-") || *a == "hostname"),
        // Files under the system's folders: copied, moved, linked, removed, written or changed.
        "cp" | "mv" | "ln" | "rm" | "tee" | "install" | "chmod" | "chown" | "chgrp" | "sed" | "rsync" | "mkdir" | "touch" | "truncate" => {
            (prog != "sed" || args.iter().any(|a| a.starts_with("-i"))) && args.iter().any(|a| ["/etc", "/usr", "/boot", "/opt", "/var", "/lib", "/srv", "/root"].iter().any(|d| a.starts_with(d)))
        }
        _ => false,
    }
}

/// A line that's a command in `code`, alone or after a short label ending in ":": the label and
/// the command (a program with something to do: two words at least).
fn lone_command(line: &str) -> Option<(&str, &str)> {
    let t = line.trim();
    let t = t.strip_suffix('.').unwrap_or(t);
    if !t.ends_with('`') || t.matches('`').count() != 2 {
        return None;
    }
    let open = t.find('`')?;
    let (label, cmd) = (t[..open].trim(), t[open + 1..t.len() - 1].trim());
    let bare = label.trim_matches(|c| c == '*' || c == '_').trim();
    if !(label.is_empty() || bare.ends_with(':') && bare.chars().count() <= 40) || label.starts_with(['-', '>', '|']) {
        return None;
    }
    (cmd.split_whitespace().count() >= 2 && commands(&[cmd])).then_some((label, cmd))
}

/// A markdown text (assistant, thinking, Crud-Code's notes) in `base` style.
fn markdown(o: &mut Out, text: &str, base: Sty) {
    let text = &*lift_commands(text);
    // The text as written, line for line with the cleaned one (cleaning keeps the newlines): what
    // a code block's copy button copies.
    let raw: Vec<String> = text.split('\n').map(|l| l.chars().filter(|&c| c == '\t' || !c.is_control()).collect()).collect();
    let text = sanitize(text);
    let lines: Vec<&str> = text.split('\n').collect();
    let mut fence: Option<Fence> = None;
    // The open code block: its first row, and its code so far.
    let mut code_at: Option<(usize, Vec<String>)> = None;
    let finish = |o: &mut Out, at: Option<(usize, Vec<String>)>, run: bool| {
        if let Some((row, code)) = at {
            let code: std::sync::Arc<str> = std::sync::Arc::from(code.join("\n"));
            for l in o.lines.iter_mut().skip(row) {
                l.code = Some(code.clone());
                l.run = run;
            }
        }
    };
    let mut hl = HlState::default();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if let Some(f) = &fence {
            if fence_closes(line, f) {
                let run = fence.take().is_some_and(|f| f.lang == Lang::Shell);
                finish(o, code_at.take(), run);
            } else {
                let mut first = false;
                if let Some((_, code)) = &mut code_at {
                    first = code.is_empty();
                    code.push(strip_indent(raw.get(i).map_or(line, |r| r.as_str()), f.indent).to_string());
                }
                let code = strip_indent(line, f.indent);
                let st = Sty::new(CODE_FG);
                let cells = highlight(code, f.lang, &mut hl, st);
                let pad = [(' ', st.on(Some(COL_CODEBG)))];
                // The block's first line leaves room at the right for its buttons.
                o.reserve = match (first, f.lang) {
                    (false, _) => 0,
                    (true, Lang::Shell) => COPY_BUTTON_W + RUN_BUTTON_W,
                    (true, _) => COPY_BUTTON_W,
                };
                o.put(&pad, &pad, &cells, Some(COL_CODEBG), None);
                o.reserve = 0;
            }
            i += 1;
            continue;
        }
        if let Some(f) = fence_open(line) {
            // A diff (Claude's ```diff, /diff) is drawn like git diff's: red and green rows, each
            // highlighted in its file's language.
            if f.lang == Lang::Diff {
                let mut body = Vec::new();
                let mut j = i + 1;
                while j < lines.len() && !fence_closes(lines[j], &f) {
                    body.push(strip_indent(lines[j], f.indent));
                    j += 1;
                }
                shell_diff(o, &body, true);
                i = j + 1;
                continue;
            }
            let mut f = f;
            if f.untagged && f.lang == Lang::Generic {
                let body: Vec<&str> = lines[i + 1..].iter().take_while(|l| !fence_closes(l, &f)).copied().collect();
                if commands(&body) {
                    f.lang = Lang::Shell;
                }
            }
            fence = Some(f);
            code_at = Some((o.lines.len(), Vec::new()));
            hl = HlState::default();
            i += 1;
            continue;
        }
        if line.contains('|')
            && let Some(align) = lines.get(i + 1).and_then(|l| table_sep(l))
        {
            let mut rows = vec![split_row(line)];
            let mut j = i + 2;
            while j < lines.len() && lines[j].contains('|') && !lines[j].trim().is_empty() {
                rows.push(split_row(lines[j]));
                j += 1;
            }
            table(o, &rows, &align, base);
            i = j;
            continue;
        }
        let t = line.trim_start();
        let ind = line.len() - t.len();
        let chars: Vec<char> = t.chars().collect();
        let mut body = Vec::new();
        let rows_from = o.lines.len();
        // A command in it to offer the terminal (one only: several have blocks under it).
        let offer = match to_offer(t).as_slice() {
            [cmd] if heading(t).is_none() => Some(std::sync::Arc::<str>::from(*cmd)),
            _ => None,
        };
        if offer.is_some() {
            o.reserve = COPY_BUTTON_W + RUN_BUTTON_W;
        }
        if t.is_empty() {
            o.put(&[], &[], &[], None, None);
        } else if is_hr(t) {
            let w = o.avail(0) as usize;
            o.text(&"─".repeat(w), Sty::new(COL_SEP));
        } else if let Some(rest) = heading(t) {
            let rc: Vec<char> = rest.chars().collect();
            inline(&rc, base.bold().fg(HL_HEAD), &mut body);
            o.put(&[], &[], &body, None, None);
        } else if t.starts_with('>') {
            let mut rest = t;
            let mut levels = 0;
            while let Some(r) = rest.strip_prefix('>') {
                levels += 1;
                rest = r.strip_prefix(' ').unwrap_or(r).trim_start_matches(' ');
            }
            let bar = cells_of(&"│ ".repeat(levels), Sty::new(COL_QUOTE_BAR));
            let rc: Vec<char> = rest.chars().collect();
            inline(&rc, base.fg(FG_THINKING).ital(), &mut body);
            o.put(&bar, &bar, &body, None, None);
        } else if let Some((marker, rest)) = list_item(t) {
            let mut first = cells_of(&" ".repeat(ind), base);
            let marker_sty = match marker.as_str() {
                "✔ " => Sty::new(0x7faf7f),
                "☐ " => Sty::new(0xb0b0b0),
                _ => Sty::new(COL_DIM),
            };
            push(&mut first, &marker, marker_sty);
            let cont = cells_of(&" ".repeat(ind + str_width(&marker) as usize), base);
            let rc: Vec<char> = rest.chars().collect();
            inline(&rc, base, &mut body);
            o.keep_first = true;
            o.put(&first, &cont, &body, None, None);
            o.keep_first = false;
        } else {
            let lead = cells_of(&" ".repeat(ind), base);
            inline(&chars, base, &mut body);
            o.keep_first = true;
            o.put(&lead, &lead, &body, None, None);
            o.keep_first = false;
        }
        o.reserve = 0;
        if let Some(cmd) = offer {
            for l in o.lines.iter_mut().skip(rows_from) {
                l.code = Some(cmd.clone());
                l.run = true;
            }
        }
        i += 1;
    }
    // A block still coming in (no closing fence yet) can be copied too.
    finish(o, code_at, fence.is_some_and(|f| f.lang == Lang::Shell));
}

fn strip_indent(line: &str, n: usize) -> &str {
    let k = line.chars().take(n).take_while(|c| *c == ' ').count();
    &line[k..]
}

fn heading(t: &str) -> Option<&str> {
    let h = t.chars().take_while(|c| *c == '#').count();
    if !(1..=6).contains(&h) {
        return None;
    }
    let rest = &t[h..];
    if rest.is_empty() {
        return Some("");
    }
    rest.starts_with(' ').then(|| rest.trim().trim_end_matches('#').trim_end())
}

/// A list item: (the marker to draw, the rest). "- x"/"* x"/"+ x" → "• ", "- [ ] x" → "☐ ",
/// "- [x] x" → "✔ ", "3. x"/"3) x" keeps its number.
fn list_item(t: &str) -> Option<(String, &str)> {
    let c = t.chars().next()?;
    if matches!(c, '-' | '*' | '+') {
        let rest = t[1..].strip_prefix(' ')?.trim_start();
        if let Some(r) = rest.strip_prefix("[ ] ") {
            return Some(("☐ ".into(), r));
        }
        if let Some(r) = rest.strip_prefix("[x] ").or_else(|| rest.strip_prefix("[X] ")) {
            return Some(("✔ ".into(), r));
        }
        return Some(("• ".into(), rest));
    }
    let digits = t.chars().take_while(char::is_ascii_digit).count();
    if (1..=9).contains(&digits) {
        let after = &t[digits..];
        let d = after.chars().next()?;
        if matches!(d, '.' | ')') && after[1..].starts_with(' ') {
            return Some((format!("{}{d} ", &t[..digits]), after[2..].trim_start()));
        }
    }
    None
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Inline markdown: `code`, **bold**, *italic* / _italic_ (only at word boundaries, so
/// snake_case and 2*3*4 stay as they are), [links](url), <autolinks>, \escapes.
fn inline(s: &[char], base: Sty, out: &mut Vec<Cell>) {
    let n = s.len();
    let mut i = 0;
    while i < n {
        let c = s[i];
        if c == '`' {
            let run = s[i..].iter().take_while(|x| **x == '`').count();
            let close = (i + run..n).find(|&j| s[j] == '`' && s[j..].iter().take_while(|x| **x == '`').count() == run && s[j - 1] != '`');
            if let Some(j) = close {
                let (mut a, mut b) = (i + run, j);
                if b > a + 1 && s[a] == ' ' && s[b - 1] == ' ' {
                    a += 1;
                    b -= 1;
                }
                put_range(out, s, a, b, base.fg(HL_ICODE));
                i = j + run;
            } else {
                put_range(out, s, i, i + run, base);
                i += run;
            }
            continue;
        }
        if (c == '*' || c == '_') && i + 2 < n && s[i + 1] == c && !s[i + 2].is_whitespace() && (c == '*' || i == 0 || !is_word(s[i - 1])) {
            let close = (i + 3..n.saturating_sub(1)).find(|&j| s[j] == c && s[j + 1] == c && !s[j - 1].is_whitespace() && (c == '*' || j + 2 >= n || !is_word(s[j + 2])));
            if let Some(j) = close {
                inline(&s[i + 2..j], base.bold().fg(0xffffff), out);
                i = j + 2;
                continue;
            }
        }
        if (c == '*' || c == '_') && i + 1 < n && !s[i + 1].is_whitespace() && s[i + 1] != c && (i == 0 || !is_word(s[i - 1])) {
            let close = (i + 2..n).find(|&j| s[j] == c && !s[j - 1].is_whitespace() && s[j - 1] != c && (j + 1 >= n || (!is_word(s[j + 1]) && s[j + 1] != c)));
            if let Some(j) = close {
                inline(&s[i + 1..j], base.ital(), out);
                i = j + 1;
                continue;
            }
        }
        if c == '[' || (c == '!' && i + 1 < n && s[i + 1] == '[') {
            let o = if c == '!' { i + 1 } else { i };
            if let Some(te) = (o + 1..n).find(|&j| s[j] == ']')
                && te + 1 < n
                && s[te + 1] == '('
                && let Some(ue) = (te + 2..n).find(|&j| s[j] == ')')
            {
                let text = &s[o + 1..te];
                let url: String = s[te + 2..ue].iter().collect();
                let tstr: String = text.iter().collect();
                if text.is_empty() {
                    push(out, &url, base.fg(HL_LINK));
                } else {
                    inline(text, base.fg(HL_LINK), out);
                    if !url.is_empty() && url != tstr {
                        push(out, &format!(" ({url})"), base.fg(COL_DIM));
                    }
                }
                i = ue + 1;
                continue;
            }
        }
        if c == '<'
            && let Some(k) = s[i + 1..].iter().position(|x| *x == '>')
        {
            let inner: String = s[i + 1..i + 1 + k].iter().collect();
            if (inner.starts_with("http://") || inner.starts_with("https://") || inner.starts_with("mailto:")) && !inner.contains(' ') {
                push(out, &inner, base.fg(HL_LINK));
                i += k + 2;
                continue;
            }
        }
        if c == '\\' && i + 1 < n && s[i + 1].is_ascii_punctuation() {
            out.push((s[i + 1], base));
            i += 2;
            continue;
        }
        out.push((c, base));
        i += 1;
    }
}

// --------------------------------------------------------------------- syntax highlighting ---

/// A language to colour code in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    /// No colours.
    Plain,
    /// Code of unknown language: C-ish rules that suit most languages.
    Generic,
    Rust,
    /// C, C++, Java, C#, Kotlin, Swift, …
    C,
    Go,
    /// JavaScript and TypeScript.
    Js,
    Python,
    Shell,
    PowerShell,
    Json,
    Toml,
    Yaml,
    Markdown,
    Diff,
}

impl Lang {
    /// From a file name's extension (or well-known names: Makefile, Cargo.lock, .bashrc, …).
    pub fn from_path(path: &str) -> Lang {
        let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
        match name.as_str() {
            "makefile" | "gnumakefile" | "dockerfile" | "containerfile" | "pkgbuild" | ".bashrc" | ".bash_profile" | ".profile" | ".zshrc" | ".zprofile" | ".envrc" | ".env" => return Lang::Shell,
            "cargo.lock" | "pipfile" | "poetry.lock" => return Lang::Toml,
            _ => {}
        }
        match name.rsplit_once('.') {
            Some((_, ext)) => Lang::from_ext(ext).unwrap_or(Lang::Plain),
            None => Lang::Plain,
        }
    }

    /// From a code fence's info string (```rust); none: Generic.
    pub fn from_tag(tag: &str) -> Lang {
        let t = tag.trim().to_ascii_lowercase();
        match t.as_str() {
            "" => Lang::Generic,
            "rust" => Lang::Rust,
            "c++" | "cpp" | "java" | "kotlin" | "csharp" | "c#" | "swift" | "objc" | "objective-c" => Lang::C,
            "golang" => Lang::Go,
            "javascript" | "typescript" | "node" => Lang::Js,
            "python" | "python3" | "py3" => Lang::Python,
            "shell" | "console" | "shellsession" | "sh-session" | "terminal" => Lang::Shell,
            "powershell" | "pwsh" | "posh" => Lang::PowerShell,
            "markdown" => Lang::Markdown,
            "text" | "txt" | "plain" | "plaintext" | "log" | "output" => Lang::Plain,
            t => Lang::from_ext(t).unwrap_or(Lang::Generic),
        }
    }

    fn from_ext(e: &str) -> Option<Lang> {
        Some(match e {
            "rs" => Lang::Rust,
            "c" | "h" | "cc" | "cpp" | "cxx" | "c++" | "hpp" | "hh" | "hxx" | "ino" | "m" | "mm" | "java" | "kt" | "kts" | "cs" | "swift" | "scala" | "dart" | "zig" | "glsl" | "vert" | "frag"
            | "hlsl" | "proto" => Lang::C,
            "go" => Lang::Go,
            "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" | "mts" | "cts" => Lang::Js,
            "py" | "pyi" | "pyw" => Lang::Python,
            "sh" | "bash" | "zsh" | "fish" | "ksh" => Lang::Shell,
            "ps1" | "psm1" | "psd1" => Lang::PowerShell,
            "json" | "jsonc" | "json5" | "jsonl" | "geojson" => Lang::Json,
            "toml" => Lang::Toml,
            "yaml" | "yml" => Lang::Yaml,
            "md" | "markdown" | "mdx" => Lang::Markdown,
            "diff" | "patch" => Lang::Diff,
            "css" | "scss" | "less" | "lua" | "sql" | "php" | "rb" | "pl" | "cmake" | "nix" => Lang::Generic,
            "txt" | "log" | "csv" | "tsv" => Lang::Plain,
            _ => return None,
        })
    }
}

/// What's still open at the end of a line: a block comment, a multi-line string (its closer).
#[derive(Clone, Debug, Default, PartialEq)]
struct HlState {
    block_comment: bool,
    ml: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sq {
    /// 'x' is a string.
    Str,
    /// 'x' is a character literal ('a', '\n'); anything else isn't a string.
    Char,
}

struct Spec {
    kw: &'static [&'static str],
    ty: &'static [&'static str],
    line: &'static [&'static str],
    block: Option<(&'static str, &'static str)>,
    hash_comment: bool,
    sq: Sq,
    backtick: bool,
    triple: bool,
    preproc: bool,
    rust: bool,
    decorators: bool,
    caps_types: bool,
}

const RUST_KW: &[&str] = &[
    "as",
    "async",
    "await",
    "break",
    "const",
    "continue",
    "crate",
    "dyn",
    "else",
    "enum",
    "extern",
    "false",
    "fn",
    "for",
    "if",
    "impl",
    "in",
    "let",
    "loop",
    "match",
    "mod",
    "move",
    "mut",
    "pub",
    "ref",
    "return",
    "self",
    "Self",
    "static",
    "struct",
    "super",
    "trait",
    "true",
    "type",
    "unsafe",
    "use",
    "where",
    "while",
    "yield",
    "union",
    "macro_rules",
];
const RUST_TY: &[&str] = &["i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128", "usize", "f32", "f64", "bool", "char", "str"];
const C_KW: &[&str] = &[
    "auto",
    "break",
    "case",
    "const",
    "continue",
    "default",
    "do",
    "else",
    "enum",
    "extern",
    "for",
    "goto",
    "if",
    "inline",
    "register",
    "restrict",
    "return",
    "sizeof",
    "static",
    "struct",
    "switch",
    "typedef",
    "union",
    "volatile",
    "while",
    "alignas",
    "alignof",
    "asm",
    "catch",
    "class",
    "constexpr",
    "const_cast",
    "decltype",
    "delete",
    "dynamic_cast",
    "explicit",
    "export",
    "false",
    "friend",
    "mutable",
    "namespace",
    "new",
    "noexcept",
    "nullptr",
    "operator",
    "private",
    "protected",
    "public",
    "reinterpret_cast",
    "static_assert",
    "static_cast",
    "template",
    "this",
    "throw",
    "true",
    "try",
    "typeid",
    "typename",
    "using",
    "virtual",
    "abstract",
    "extends",
    "final",
    "finally",
    "implements",
    "import",
    "instanceof",
    "interface",
    "native",
    "package",
    "super",
    "synchronized",
    "throws",
    "transient",
    "var",
    "val",
    "fun",
    "let",
    "func",
    "override",
    "internal",
    "is",
    "in",
    "out",
    "object",
    "when",
    "guard",
    "self",
    "nil",
    "null",
    "async",
    "await",
    "yield",
    "defer",
];
const C_TY: &[&str] = &[
    "void",
    "char",
    "short",
    "int",
    "long",
    "float",
    "double",
    "signed",
    "unsigned",
    "bool",
    "size_t",
    "ssize_t",
    "ptrdiff_t",
    "intptr_t",
    "uintptr_t",
    "wchar_t",
    "uint8_t",
    "uint16_t",
    "uint32_t",
    "uint64_t",
    "int8_t",
    "int16_t",
    "int32_t",
    "int64_t",
    "string",
    "byte",
    "boolean",
];
const GO_KW: &[&str] = &[
    "break",
    "case",
    "chan",
    "const",
    "continue",
    "default",
    "defer",
    "else",
    "fallthrough",
    "for",
    "func",
    "go",
    "goto",
    "if",
    "import",
    "interface",
    "map",
    "package",
    "range",
    "return",
    "select",
    "struct",
    "switch",
    "type",
    "var",
    "true",
    "false",
    "nil",
    "iota",
];
const GO_TY: &[&str] = &[
    "bool",
    "byte",
    "complex64",
    "complex128",
    "error",
    "float32",
    "float64",
    "int",
    "int8",
    "int16",
    "int32",
    "int64",
    "rune",
    "string",
    "uint",
    "uint8",
    "uint16",
    "uint32",
    "uint64",
    "uintptr",
    "any",
];
const JS_KW: &[&str] = &[
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "from",
    "function",
    "if",
    "import",
    "in",
    "instanceof",
    "let",
    "new",
    "null",
    "of",
    "return",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "undefined",
    "var",
    "void",
    "while",
    "with",
    "yield",
    "as",
    "type",
    "interface",
    "enum",
    "implements",
    "declare",
    "namespace",
    "readonly",
    "private",
    "protected",
    "public",
    "abstract",
    "keyof",
    "infer",
    "is",
    "satisfies",
    "get",
    "set",
];
const JS_TY: &[&str] = &["number", "string", "boolean", "any", "unknown", "never", "object", "symbol", "bigint"];
const PY_KW: &[&str] = &[
    "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif", "else", "except", "False", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda",
    "None", "nonlocal", "not", "or", "pass", "raise", "return", "True", "try", "while", "with", "yield", "match", "case", "self", "cls",
];
const PY_TY: &[&str] = &["int", "float", "str", "bool", "list", "dict", "set", "tuple", "bytes", "object", "type", "complex", "frozenset"];
const GENERIC_KW: &[&str] = &[
    "if",
    "else",
    "for",
    "while",
    "do",
    "switch",
    "case",
    "default",
    "return",
    "break",
    "continue",
    "struct",
    "enum",
    "union",
    "typedef",
    "static",
    "const",
    "extern",
    "class",
    "public",
    "private",
    "protected",
    "new",
    "delete",
    "import",
    "export",
    "from",
    "def",
    "function",
    "fn",
    "let",
    "var",
    "mut",
    "pub",
    "use",
    "impl",
    "trait",
    "async",
    "await",
    "yield",
    "try",
    "catch",
    "finally",
    "throw",
    "this",
    "self",
    "lambda",
    "with",
    "as",
    "in",
    "is",
    "and",
    "or",
    "not",
    "true",
    "false",
    "null",
    "nil",
    "None",
    "True",
    "False",
    "local",
    "end",
    "then",
    "elif",
    "func",
    "package",
    "select",
    "where",
];
const SH_KW: &[&str] = &[
    "if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done", "case", "esac", "in", "function", "select", "return", "local", "export", "readonly", "declare", "unset", "shift",
    "exit", "break", "continue", "source", "alias", "set", "trap", "eval", "exec", "time",
];

static RUST: Spec = Spec {
    kw: RUST_KW,
    ty: RUST_TY,
    line: &["//"],
    block: Some(("/*", "*/")),
    hash_comment: false,
    sq: Sq::Char,
    backtick: false,
    triple: false,
    preproc: false,
    rust: true,
    decorators: false,
    caps_types: true,
};
static C: Spec = Spec {
    kw: C_KW,
    ty: C_TY,
    line: &["//"],
    block: Some(("/*", "*/")),
    hash_comment: false,
    sq: Sq::Char,
    backtick: false,
    triple: false,
    preproc: true,
    rust: false,
    decorators: true,
    caps_types: true,
};
static GO: Spec = Spec {
    kw: GO_KW,
    ty: GO_TY,
    line: &["//"],
    block: Some(("/*", "*/")),
    hash_comment: false,
    sq: Sq::Char,
    backtick: true,
    triple: false,
    preproc: false,
    rust: false,
    decorators: false,
    caps_types: true,
};
static JS: Spec = Spec {
    kw: JS_KW,
    ty: JS_TY,
    line: &["//"],
    block: Some(("/*", "*/")),
    hash_comment: false,
    sq: Sq::Str,
    backtick: true,
    triple: false,
    preproc: false,
    rust: false,
    decorators: true,
    caps_types: true,
};
static PY: Spec =
    Spec { kw: PY_KW, ty: PY_TY, line: &[], block: None, hash_comment: true, sq: Sq::Str, backtick: false, triple: true, preproc: false, rust: false, decorators: true, caps_types: true };
static GENERIC: Spec = Spec {
    kw: GENERIC_KW,
    ty: C_TY,
    line: &["//", "--"],
    block: Some(("/*", "*/")),
    hash_comment: false,
    sq: Sq::Str,
    backtick: true,
    triple: false,
    preproc: true,
    rust: false,
    decorators: false,
    caps_types: true,
};

/// One line of code, coloured for `lang`; `st` carries comments and strings across lines.
/// A whole text's colours, as the conversation gives code in `lang`: (start, end, colour) byte
/// ranges, those in the plain colour left out.
pub fn code_colours(text: &str, lang: Lang) -> Vec<(usize, usize, u32)> {
    let base = Sty::new(FG_OUTPUT);
    let mut st = HlState::default();
    let mut out: Vec<(usize, usize, u32)> = Vec::new();
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let body = line.strip_suffix('\n').unwrap_or(line);
        let cells = highlight(body, lang, &mut st, base);
        // A highlighter that draws the text differently (Markdown's, without its marks) can't
        // colour it as it is.
        if cells.len() != body.chars().count() {
            at += line.len();
            continue;
        }
        let mut b = at;
        for (ch, sty) in cells {
            let e = b + ch.len_utf8();
            if sty.fg != FG_OUTPUT {
                match out.last_mut() {
                    Some(last) if last.1 == b && last.2 == sty.fg => last.1 = e,
                    _ => out.push((b, e, sty.fg)),
                }
            }
            b = e;
        }
        at += line.len();
    }
    out
}

#[cfg(test)]
mod code_colours_tests {
    use super::*;

    #[test]
    fn colours_land_on_the_characters_they_are_for() {
        let text = "// é note\nlet s = \"ü\";\n";
        let got = code_colours(text, Lang::Rust);
        let at = |w: &str| got.iter().find(|r| &text[r.0..r.1] == w).map(|r| r.2);
        assert_eq!(at("// é note"), Some(HL_COMMENT));
        assert_eq!(at("\"ü\""), Some(HL_STR));
        assert_eq!(at("let"), Some(HL_KW));
        // Markdown's highlighter leaves its marks out: nothing, rather than colours a little off.
        assert!(code_colours("see `code` and **this**\n", Lang::Markdown).is_empty());
    }
}

fn highlight(line: &str, lang: Lang, st: &mut HlState, base: Sty) -> Vec<Cell> {
    let c: Vec<char> = line.chars().collect();
    let mut out = Vec::with_capacity(c.len());
    match lang {
        Lang::Plain => put_range(&mut out, &c, 0, c.len(), base),
        Lang::Generic => hl_code(&c, &GENERIC, st, base, &mut out),
        Lang::Rust => hl_code(&c, &RUST, st, base, &mut out),
        Lang::C => hl_code(&c, &C, st, base, &mut out),
        Lang::Go => hl_code(&c, &GO, st, base, &mut out),
        Lang::Js => hl_code(&c, &JS, st, base, &mut out),
        Lang::Python => hl_code(&c, &PY, st, base, &mut out),
        Lang::Shell => hl_shell(&c, st, base, &mut out),
        Lang::PowerShell => hl_ps(&c, st, base, &mut out),
        Lang::Json => hl_json(&c, base, &mut out),
        Lang::Toml => hl_toml(&c, st, base, &mut out),
        Lang::Yaml => hl_yaml(&c, base, &mut out),
        Lang::Markdown => hl_markdown(&c, base, &mut out),
        Lang::Diff => {
            let fg = match c.first() {
                Some('+') => COL_OK,
                Some('-') => COL_ERR,
                Some('@') => HL_ATTR,
                _ => base.fg,
            };
            let bold = line.starts_with("diff ") || line.starts_with("+++") || line.starts_with("---");
            let s = if bold { base.fg(fg).bold() } else { base.fg(fg) };
            put_range(&mut out, &c, 0, c.len(), s);
        }
    }
    out
}

fn starts(c: &[char], i: usize, pat: &str) -> bool {
    (i..).zip(pat.chars()).all(|(k, p)| c.get(k) == Some(&p))
}

fn find(c: &[char], from: usize, pat: &str) -> Option<usize> {
    (from..c.len()).find(|&k| starts(c, k, pat))
}

/// Like `find`, skipping backslash-escaped characters.
fn find_unescaped(c: &[char], from: usize, pat: &str) -> Option<usize> {
    let mut k = from;
    while k < c.len() {
        if c[k] == '\\' {
            k += 2;
            continue;
        }
        if starts(c, k, pat) {
            return Some(k);
        }
        k += 1;
    }
    None
}

fn ident_start(ch: char) -> bool {
    ch.is_alphabetic() || ch == '_'
}

fn ident_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// A numeric literal from `i`: digits, letters (hex, suffixes), `_`, a `.` before a digit, and
/// an exponent's sign.
fn number_end(c: &[char], i: usize) -> usize {
    let mut j = i + 1;
    while j < c.len() && (ident_char(c[j]) || (c[j] == '.' && j + 1 < c.len() && c[j + 1].is_ascii_digit()) || (matches!(c[j], '+' | '-') && matches!(c[j - 1], 'e' | 'E') && !starts(c, i, "0x"))) {
        j += 1;
    }
    j
}

#[derive(Clone, Copy, PartialEq)]
enum After {
    Nothing,
    /// The next identifier names a function (after fn/def/func/function).
    Fn,
    /// … a type (after class/struct/enum/trait/interface/type).
    Type,
}

fn hl_code(c: &[char], sp: &Spec, st: &mut HlState, base: Sty, out: &mut Vec<Cell>) {
    let n = c.len();
    let com = base.fg(HL_COMMENT).ital();
    let strs = base.fg(HL_STR);
    let mut i = 0;
    if st.block_comment {
        let end = sp.block.map(|b| b.1).unwrap_or("*/");
        match find(c, 0, end) {
            Some(j) => {
                i = j + end.chars().count();
                put_range(out, c, 0, i, com);
                st.block_comment = false;
            }
            None => {
                put_range(out, c, 0, n, com);
                return;
            }
        }
    }
    if let Some(d) = st.ml.clone() {
        match find_unescaped(c, i, &d) {
            Some(j) => {
                let e = j + d.chars().count();
                put_range(out, c, i, e, strs);
                i = e;
                st.ml = None;
            }
            None => {
                put_range(out, c, i, n, strs);
                return;
            }
        }
    }
    // C preprocessor: `#word` coloured; `#include <x>` takes the rest as a string.
    if sp.preproc
        && i == 0
        && let Some(t) = c.iter().position(|ch| !ch.is_whitespace())
        && c[t] == '#'
    {
        let mut e = t + 1;
        while e < n && c[e] == ' ' {
            e += 1;
        }
        let ws = e;
        while e < n && ident_char(c[e]) {
            e += 1;
        }
        let word: String = c[ws..e].iter().collect();
        put_range(out, c, 0, e, base.fg(HL_ATTR));
        if word == "include" || word == "import" {
            put_range(out, c, e, n, strs);
            return;
        }
        i = e;
    }
    let mut after = After::Nothing;
    while i < n {
        let ch = c[i];
        if sp.line.iter().any(|lc| starts(c, i, lc)) || (sp.hash_comment && ch == '#') {
            put_range(out, c, i, n, com);
            return;
        }
        if let Some((a, b)) = sp.block
            && starts(c, i, a)
        {
            let from = i + a.chars().count();
            match find(c, from, b) {
                Some(j) => {
                    let e = j + b.chars().count();
                    put_range(out, c, i, e, com);
                    i = e;
                }
                None => {
                    put_range(out, c, i, n, com);
                    st.block_comment = true;
                    return;
                }
            }
            continue;
        }
        if sp.rust && ch == '#' && (starts(c, i, "#[") || starts(c, i, "#![")) {
            let mut depth = 0;
            let mut j = i;
            while j < n {
                match c[j] {
                    '[' => depth += 1,
                    ']' => {
                        depth -= 1;
                        if depth == 0 {
                            j += 1;
                            break;
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            put_range(out, c, i, j, base.fg(HL_ATTR));
            i = j.min(n);
            continue;
        }
        if sp.decorators && ch == '@' && i + 1 < n && ident_start(c[i + 1]) {
            let mut j = i + 1;
            while j < n && (ident_char(c[j]) || c[j] == '.') {
                j += 1;
            }
            put_range(out, c, i, j, base.fg(HL_ATTR));
            i = j;
            continue;
        }
        if ident_start(ch) {
            let mut j = i;
            while j < n && ident_char(c[j]) {
                j += 1;
            }
            let word: String = c[i..j].iter().collect();
            let next = c.get(j).copied();
            // String prefixes: Rust r"…" r#"…"# b"…" br"…"; Python f"…" r'…' b"…" rb'…' ….
            if sp.rust && (word == "r" || word == "br") && matches!(next, Some('"') | Some('#')) {
                let mut k = j;
                while k < n && c[k] == '#' {
                    k += 1;
                }
                if k < n && c[k] == '"' {
                    let close: String = std::iter::once('"').chain(std::iter::repeat_n('#', k - j)).collect();
                    match find(c, k + 1, &close) {
                        Some(e) => {
                            let e = e + close.chars().count();
                            put_range(out, c, i, e, strs);
                            i = e;
                        }
                        None => {
                            put_range(out, c, i, n, strs);
                            st.ml = Some(close);
                            return;
                        }
                    }
                    continue;
                }
            }
            let py_prefix = sp.triple && word.len() <= 2 && word.chars().all(|x| matches!(x.to_ascii_lowercase(), 'f' | 'r' | 'b' | 'u'));
            if ((sp.rust && word == "b") || py_prefix) && matches!(next, Some('"') | Some('\'')) {
                put_range(out, c, i, j, strs);
                i = j;
                continue;
            }
            let w = word.as_str();
            if sp.rust && next == Some('!') && c.get(j + 1) != Some(&'=') && !sp.kw.contains(&w) {
                put_range(out, c, i, j + 1, base.fg(HL_FN));
                i = j + 1;
                after = After::Nothing;
                continue;
            }
            let is_kw = sp.kw.contains(&w);
            let sty = if is_kw {
                base.fg(HL_KW)
            } else if after == After::Fn {
                base.fg(HL_FN)
            } else if after == After::Type || sp.ty.contains(&w) {
                base.fg(HL_TYPE)
            } else if next == Some('(') {
                base.fg(HL_FN)
            } else if sp.caps_types && w.starts_with(|f: char| f.is_uppercase()) {
                if w.chars().count() > 1 && !w.chars().any(char::is_lowercase) { base.fg(HL_CONST) } else { base.fg(HL_TYPE) }
            } else {
                base
            };
            put_range(out, c, i, j, sty);
            after = match w {
                "fn" | "def" | "func" | "function" => After::Fn,
                "class" | "struct" | "enum" | "trait" | "interface" | "type" | "union" => After::Type,
                _ => After::Nothing,
            };
            i = j;
            continue;
        }
        if ch == '"' || (ch == '\'' && sp.sq == Sq::Str) || (ch == '`' && sp.backtick) {
            if sp.triple && (starts(c, i, "\"\"\"") || starts(c, i, "'''")) {
                let d: String = c[i..i + 3].iter().collect();
                match find_unescaped(c, i + 3, &d) {
                    Some(e) => {
                        put_range(out, c, i, e + 3, strs);
                        i = e + 3;
                    }
                    None => {
                        put_range(out, c, i, n, strs);
                        st.ml = Some(d);
                        return;
                    }
                }
                continue;
            }
            let mut j = i + 1;
            while j < n && c[j] != ch {
                if c[j] == '\\' {
                    j += 1;
                }
                j += 1;
            }
            if j >= n {
                put_range(out, c, i, n, strs);
                if ch == '`' {
                    st.ml = Some("`".into());
                }
                return;
            }
            put_range(out, c, i, j + 1, strs);
            i = j + 1;
            continue;
        }
        if ch == '\'' && sp.sq == Sq::Char {
            let lit_end = if i + 2 < n && c[i + 1] != '\\' && c[i + 2] == '\'' {
                Some(i + 3)
            } else if i + 1 < n && c[i + 1] == '\\' {
                (i + 2..n.min(i + 14)).find(|&k| c[k] == '\'').map(|k| k + 1)
            } else {
                None
            };
            if let Some(e) = lit_end {
                put_range(out, c, i, e, strs);
                i = e;
                continue;
            }
            if sp.rust && i + 1 < n && ident_start(c[i + 1]) {
                let mut j = i + 1;
                while j < n && ident_char(c[j]) {
                    j += 1;
                }
                put_range(out, c, i, j, base.fg(HL_KW));
                i = j;
                continue;
            }
        }
        if ch.is_ascii_digit() {
            let j = number_end(c, i);
            put_range(out, c, i, j, base.fg(HL_NUM));
            i = j;
            continue;
        }
        out.push((ch, base));
        i += 1;
    }
}

fn hl_shell(c: &[char], st: &mut HlState, base: Sty, out: &mut Vec<Cell>) {
    let n = c.len();
    let strs = base.fg(HL_STR);
    let var = base.fg(HL_VAR);
    let mut i = 0;
    if let Some(d) = st.ml.clone() {
        match find(c, 0, &d) {
            Some(j) => {
                put_range(out, c, 0, j + 1, strs);
                i = j + 1;
                st.ml = None;
            }
            None => {
                put_range(out, c, 0, n, strs);
                return;
            }
        }
    }
    let mut cmd = true;
    while i < n {
        let ch = c[i];
        if ch.is_whitespace() {
            out.push((ch, base));
            i += 1;
            continue;
        }
        if ch == '#' && (i == 0 || c[i - 1].is_whitespace()) {
            put_range(out, c, i, n, base.fg(HL_COMMENT).ital());
            return;
        }
        if ch == '\'' {
            match (i + 1..n).find(|&k| c[k] == '\'') {
                Some(j) => {
                    put_range(out, c, i, j + 1, strs);
                    i = j + 1;
                }
                None => {
                    put_range(out, c, i, n, strs);
                    st.ml = Some("'".into());
                    return;
                }
            }
            cmd = false;
            continue;
        }
        if ch == '"' {
            out.push((ch, strs));
            let mut j = i + 1;
            while j < n && c[j] != '"' {
                if c[j] == '\\' && j + 1 < n {
                    put_range(out, c, j, j + 2, strs);
                    j += 2;
                    continue;
                }
                if c[j] == '$' {
                    let e = shell_var_end(c, j);
                    if e > j + 1 {
                        put_range(out, c, j, e, var);
                        j = e;
                        continue;
                    }
                }
                out.push((c[j], strs));
                j += 1;
            }
            if j < n {
                out.push(('"', strs));
                j += 1;
            }
            i = j;
            cmd = false;
            continue;
        }
        if ch == '$' {
            if starts(c, i, "$(") {
                let k = if starts(c, i, "$((") { 3 } else { 2 };
                put_range(out, c, i, i + k, var);
                i += k;
                cmd = k == 2;
                continue;
            }
            let e = shell_var_end(c, i).max(i + 1);
            put_range(out, c, i, e, var);
            i = e;
            cmd = false;
            continue;
        }
        if matches!(ch, '|' | ';' | '&' | '(' | ')' | '`' | '{' | '}' | '<' | '>' | '!') {
            out.push((ch, base.fg(HL_KW)));
            if !matches!(ch, ')' | '}' | '<' | '>') {
                cmd = true;
            }
            i += 1;
            continue;
        }
        let mut j = i;
        while j < n && !c[j].is_whitespace() && !matches!(c[j], '|' | ';' | '&' | '(' | ')' | '`' | '"' | '\'' | '$' | '<' | '>') {
            j += 1;
        }
        let word: String = c[i..j].iter().collect();
        let w = word.as_str();
        if SH_KW.contains(&w) {
            put_range(out, c, i, j, base.fg(HL_KW));
            cmd = !matches!(w, "in" | "export" | "local" | "readonly" | "declare" | "unset" | "alias" | "set" | "function");
        } else if cmd && let Some(eq) = word.find('=').filter(|&e| e > 0 && word[..e].chars().all(ident_char)) {
            let name_end = i + word[..eq].chars().count();
            put_range(out, c, i, name_end, var);
            out.push(('=', base));
            put_range(out, c, name_end + 1, j, strs);
        } else if cmd {
            put_range(out, c, i, j, base.fg(HL_FN));
            cmd = matches!(w, "sudo" | "exec" | "command" | "env" | "xargs" | "nohup" | "time" | "nice" | "doas");
        } else if w.starts_with('-') {
            put_range(out, c, i, j, base.fg(HL_FLAG));
        } else if w.chars().all(|x| x.is_ascii_digit()) {
            put_range(out, c, i, j, base.fg(HL_NUM));
        } else {
            put_range(out, c, i, j, base);
        }
        i = j;
    }
}

/// End of a `$NAME`, `${…}`, `$1`, `$?` starting at `i` (== i + 1 if it's a lone `$`).
fn shell_var_end(c: &[char], i: usize) -> usize {
    let n = c.len();
    if i + 1 >= n {
        return i + 1;
    }
    if c[i + 1] == '{' {
        return (i + 2..n).find(|&k| c[k] == '}').map_or(n, |k| k + 1);
    }
    if matches!(c[i + 1], '?' | '#' | '@' | '*' | '$' | '!' | '-') || c[i + 1].is_ascii_digit() {
        return i + 2;
    }
    let mut j = i + 1;
    while j < n && ident_char(c[j]) {
        j += 1;
    }
    j
}

/// PowerShell's keywords (matched whatever their case).
const PS_KW: &[&str] = &[
    "begin",
    "break",
    "catch",
    "class",
    "clean",
    "continue",
    "data",
    "default",
    "do",
    "dynamicparam",
    "else",
    "elseif",
    "end",
    "enum",
    "exit",
    "filter",
    "finally",
    "for",
    "foreach",
    "function",
    "hidden",
    "if",
    "in",
    "param",
    "process",
    "return",
    "static",
    "switch",
    "throw",
    "trap",
    "try",
    "until",
    "using",
    "while",
    "workflow",
];
/// Keywords that come mid-statement: `foreach ($f in $files)`, `} else {`.
const PS_KW_MID: &[&str] = &["in", "else", "elseif", "catch", "finally", "until", "while"];
/// Operators after their `-` that also come with a c or an i in front (-ceq, -ilike).
const PS_OPS_CASED: &[&str] = &["eq", "ne", "gt", "ge", "lt", "le", "like", "notlike", "match", "notmatch", "contains", "notcontains", "in", "notin", "replace", "split"];
const PS_OPS: &[&str] = &["join", "is", "isnot", "as", "and", "or", "xor", "not", "band", "bor", "bxor", "bnot", "shl", "shr", "f"];

fn ps_op(w: &str) -> bool {
    let w = w.to_ascii_lowercase();
    PS_OPS.contains(&w.as_str()) || PS_OPS_CASED.contains(&w.as_str()) || (w.len() > 1 && (w.starts_with('c') || w.starts_with('i')) && PS_OPS_CASED.contains(&&w[1..]))
}

/// A cmdlet's name: Verb-Noun (Get-ChildItem, Microsoft.PowerShell.Utility\Write-Host).
fn verb_noun(w: &str) -> bool {
    let w = w.rsplit('\\').next().unwrap_or(w);
    w.split_once('-').is_some_and(|(v, noun)| v.len() >= 2 && v.chars().all(|x| x.is_ascii_alphabetic()) && noun.starts_with(char::is_alphabetic) && noun.chars().all(ident_char))
}

/// End of a `$name`, `$script:name`, `$env:HOME`, `${…}`, `$_`, `$?` (or `@name`) starting at `i`.
fn ps_var_end(c: &[char], i: usize) -> usize {
    let n = c.len();
    match c.get(i + 1) {
        Some('{') => (i + 2..n).find(|&k| c[k] == '}').map_or(n, |k| k + 1),
        Some('$' | '?' | '^') => i + 2,
        Some(&ch) if ident_char(ch) => {
            let mut j = i + 1;
            while j < n && ident_char(c[j]) {
                j += 1;
            }
            // A scope or a drive: $script:Name, $env:HOME.
            if j + 1 < n && c[j] == ':' && ident_start(c[j + 1]) {
                j += 1;
                while j < n && ident_char(c[j]) {
                    j += 1;
                }
            }
            j
        }
        _ => i + 1,
    }
}

fn ps_var(c: &[char], i: usize, e: usize, base: Sty) -> Sty {
    let name: String = c[i + 1..e].iter().collect::<String>().to_ascii_lowercase();
    base.fg(if c[i] == '$' && matches!(name.as_str(), "true" | "false" | "null") { HL_CONST } else { HL_VAR })
}

/// After the `)` that closes the `(` at `open` (the line's end if none does).
fn paren_end(c: &[char], open: usize) -> usize {
    let mut depth = 0;
    for (k, &ch) in c.iter().enumerate().skip(open) {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return k + 1;
                }
            }
            _ => {}
        }
    }
    c.len()
}

/// After the `'` that ends a '…' string whose text starts at `i` ('' is a quote in it); None: it
/// goes on past the line.
fn ps_sq_end(c: &[char], mut i: usize) -> Option<usize> {
    while i < c.len() {
        if c[i] == '\'' {
            if c.get(i + 1) == Some(&'\'') {
                i += 2;
                continue;
            }
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

/// The text of a "…" string from `i` (or a line of a @"…"@ here-string, `here`): ` escapes, ""
/// for a quote, and $variables and $(…) in the variables' colour. Some(after its closing quote);
/// None: it goes on past the line.
fn ps_dq(c: &[char], mut i: usize, here: bool, base: Sty, out: &mut Vec<Cell>) -> Option<usize> {
    let n = c.len();
    let strs = base.fg(HL_STR);
    while i < n {
        match c[i] {
            '`' => {
                let e = (i + 2).min(n);
                put_range(out, c, i, e, strs);
                i = e;
            }
            '"' if !here => {
                if c.get(i + 1) == Some(&'"') {
                    put_range(out, c, i, i + 2, strs);
                    i += 2;
                } else {
                    out.push(('"', strs));
                    return Some(i + 1);
                }
            }
            '$' if c.get(i + 1) == Some(&'(') => {
                let e = paren_end(c, i + 1);
                put_range(out, c, i, e, base.fg(HL_VAR));
                i = e;
            }
            '$' => {
                let e = ps_var_end(c, i);
                let sty = if e > i + 1 { ps_var(c, i, e, base) } else { strs };
                put_range(out, c, i, e, sty);
                i = e;
            }
            ch => {
                out.push((ch, strs));
                i += 1;
            }
        }
    }
    None
}

fn hl_ps(c: &[char], st: &mut HlState, base: Sty, out: &mut Vec<Cell>) {
    let n = c.len();
    let strs = base.fg(HL_STR);
    let com = base.fg(HL_COMMENT).ital();
    let mut i = 0;
    // Carried on from the line before: a <# comment #>, a string, or a here-string.
    if st.block_comment {
        match find(c, 0, "#>") {
            Some(j) => {
                put_range(out, c, 0, j + 2, com);
                i = j + 2;
                st.block_comment = false;
            }
            None => {
                put_range(out, c, 0, n, com);
                return;
            }
        }
    } else if let Some(m) = st.ml.clone() {
        match m.as_str() {
            "'" => match ps_sq_end(c, 0) {
                Some(e) => {
                    put_range(out, c, 0, e, strs);
                    i = e;
                    st.ml = None;
                }
                None => {
                    put_range(out, c, 0, n, strs);
                    return;
                }
            },
            "\"" => match ps_dq(c, 0, false, base, out) {
                Some(e) => {
                    i = e;
                    st.ml = None;
                }
                None => return,
            },
            // A here-string ends with "@ (or '@) at the start of a line.
            end if starts(c, 0, end) => {
                put_range(out, c, 0, 2, strs);
                i = 2;
                st.ml = None;
            }
            end => {
                if end == "\"@" {
                    ps_dq(c, 0, true, base, out);
                } else {
                    put_range(out, c, 0, n, strs);
                }
                return;
            }
        }
    }
    // Where a command name would go (Get-Item, git): the line's start, after | ; { ( = and keywords.
    let mut cmd = i == 0;
    let mut after = After::Nothing;
    let mut member = false;
    while i < n {
        let ch = c[i];
        if ch.is_whitespace() {
            out.push((ch, base));
            i += 1;
            continue;
        }
        let next = c.get(i + 1).copied();
        let after_was = std::mem::replace(&mut after, After::Nothing);
        let member_was = std::mem::take(&mut member);
        if starts(c, i, "<#") {
            match find(c, i + 2, "#>") {
                Some(j) => {
                    put_range(out, c, i, j + 2, com);
                    i = j + 2;
                    continue;
                }
                None => {
                    put_range(out, c, i, n, com);
                    st.block_comment = true;
                    return;
                }
            }
        }
        if ch == '#' {
            put_range(out, c, i, n, com);
            return;
        }
        if ch == '@' && matches!(next, Some('"' | '\'')) && c[i + 2..].iter().all(|x| x.is_whitespace()) {
            put_range(out, c, i, n, strs);
            st.ml = Some(format!("{}@", c[i + 1]));
            return;
        }
        if ch == '\'' {
            match ps_sq_end(c, i + 1) {
                Some(e) => {
                    put_range(out, c, i, e, strs);
                    i = e;
                }
                None => {
                    put_range(out, c, i, n, strs);
                    st.ml = Some("'".into());
                    return;
                }
            }
            cmd = false;
            continue;
        }
        if ch == '"' {
            out.push(('"', strs));
            match ps_dq(c, i + 1, false, base, out) {
                Some(e) => i = e,
                None => {
                    st.ml = Some("\"".into());
                    return;
                }
            }
            cmd = false;
            continue;
        }
        if ch == '$' && next == Some('(') {
            put_range(out, c, i, i + 2, base.fg(HL_VAR));
            i += 2;
            cmd = true;
            continue;
        }
        if ch == '$' || (ch == '@' && next.is_some_and(ident_start)) {
            let e = ps_var_end(c, i);
            put_range(out, c, i, e, ps_var(c, i, e, base));
            i = e;
            cmd = false;
            continue;
        }
        // [string], [System.IO.Path], [int[]], [List[string]], and an attribute's name: [Parameter(…)].
        if ch == '[' && next.is_some_and(ident_start) && !(i > 0 && (ident_char(c[i - 1]) || c[i - 1] == ')')) {
            let mut j = i + 1;
            while j < n && (ident_char(c[j]) || c[j] == '.') {
                j += 1;
            }
            let close = match c.get(j) {
                Some(']') => Some(j),
                Some('[') => {
                    let mut depth = 1;
                    let mut found = None;
                    for (k, &x) in c.iter().enumerate().skip(j) {
                        match x {
                            '[' => depth += 1,
                            ']' => {
                                depth -= 1;
                                if depth == 0 {
                                    found = Some(k);
                                    break;
                                }
                            }
                            x if ident_char(x) || matches!(x, '.' | ',' | ' ') => {}
                            _ => break,
                        }
                    }
                    found
                }
                _ => None,
            };
            out.push(('[', base));
            match close {
                Some(e) => {
                    put_range(out, c, i + 1, e, base.fg(HL_TYPE));
                    out.push((']', base));
                    i = e + 1;
                }
                None if c.get(j) == Some(&'(') => {
                    put_range(out, c, i + 1, j, base.fg(HL_TYPE));
                    i = j;
                }
                None => i += 1,
            }
            cmd = false;
            continue;
        }
        if ch.is_ascii_digit() {
            let e = number_end(c, i);
            put_range(out, c, i, e, base.fg(HL_NUM));
            i = e;
            cmd = false;
            continue;
        }
        // -eq, -like, -not: operators; -Path, -ErrorAction: a command's parameters.
        if ch == '-' && next.is_some_and(char::is_alphabetic) {
            let mut j = i + 1;
            while j < n && ident_char(c[j]) {
                j += 1;
            }
            let w: String = c[i + 1..j].iter().collect();
            put_range(out, c, i, j, base.fg(if ps_op(&w) { HL_KW } else { HL_FLAG }));
            i = j;
            cmd = false;
            continue;
        }
        // A member: $x.Name, .ToString(), [Math]::Round(.
        let after_value = i > 0 && !c[i - 1].is_whitespace();
        if ch == '.' && after_value && next.is_some_and(ident_start) {
            out.push(('.', base));
            i += 1;
            member = true;
            continue;
        }
        if starts(c, i, "::") {
            put_range(out, c, i, i + 2, base);
            i += 2;
            member = true;
            continue;
        }
        if ch == '`' {
            let e = (i + 2).min(n);
            put_range(out, c, i, e, base.fg(HL_KW));
            i = e;
            continue;
        }
        if matches!(ch, '|' | '&' | '>' | '!') {
            out.push((ch, base.fg(HL_KW)));
            i += 1;
            cmd = matches!(ch, '|' | '&');
            continue;
        }
        if matches!(ch, ';' | '{' | '}' | '(' | '=' | ')' | ']' | ',' | '[' | '+' | '*' | '/' | '%' | '<' | '-' | '@') {
            out.push((ch, base));
            i += 1;
            cmd = matches!(ch, ';' | '{' | '}' | '(' | '=');
            continue;
        }
        // A word: a command, keyword, name or argument.
        let mut j = i;
        while j < n && !c[j].is_whitespace() && !matches!(c[j], '|' | ';' | '&' | '(' | ')' | '{' | '}' | '[' | ']' | ',' | '=' | '"' | '\'' | '$' | '`' | '>') {
            if member_was && !ident_char(c[j]) {
                break;
            }
            j += 1;
        }
        let j = j.max(i + 1);
        let word: String = c[i..j].iter().collect();
        let lw = word.to_ascii_lowercase();
        let eq_next = (j..n).find(|&k| !c[k].is_whitespace()).is_some_and(|k| c[k] == '=' && c.get(k + 1) != Some(&'='));
        let fg = if member_was {
            if c.get(j) == Some(&'(') { HL_FN } else { base.fg }
        } else if (cmd || PS_KW_MID.contains(&lw.as_str())) && PS_KW.contains(&lw.as_str()) {
            after = match lw.as_str() {
                "function" | "filter" | "workflow" => After::Fn,
                "class" | "enum" => After::Type,
                _ => After::Nothing,
            };
            HL_KW
        } else if after_was == After::Fn {
            HL_FN
        } else if after_was == After::Type {
            HL_TYPE
        } else if eq_next {
            HL_KEY
        } else if cmd || verb_noun(&word) || c.get(j) == Some(&'(') {
            HL_FN
        } else {
            base.fg
        };
        put_range(out, c, i, j, base.fg(fg));
        cmd = fg == HL_KW && after == After::Nothing;
        i = j;
    }
}

fn hl_json(c: &[char], base: Sty, out: &mut Vec<Cell>) {
    let n = c.len();
    let mut i = 0;
    while i < n {
        let ch = c[i];
        if starts(c, i, "//") {
            put_range(out, c, i, n, base.fg(HL_COMMENT).ital());
            return;
        }
        if ch == '"' {
            let mut j = i + 1;
            while j < n && c[j] != '"' {
                if c[j] == '\\' {
                    j += 1;
                }
                j += 1;
            }
            let e = (j + 1).min(n);
            let key = c[e..].iter().find(|x| !x.is_whitespace()) == Some(&':');
            put_range(out, c, i, e, base.fg(if key { HL_KEY } else { HL_STR }));
            i = e;
            continue;
        }
        if ch.is_ascii_digit() || (ch == '-' && c.get(i + 1).is_some_and(char::is_ascii_digit)) {
            let mut j = i + 1;
            while j < n && (c[j].is_ascii_digit() || matches!(c[j], '.' | 'e' | 'E' | '+' | '-')) {
                j += 1;
            }
            put_range(out, c, i, j, base.fg(HL_NUM));
            i = j;
            continue;
        }
        if ident_start(ch) {
            let mut j = i;
            while j < n && ident_char(c[j]) {
                j += 1;
            }
            let w: String = c[i..j].iter().collect();
            put_range(out, c, i, j, if matches!(w.as_str(), "true" | "false" | "null") { base.fg(HL_KW) } else { base });
            i = j;
            continue;
        }
        out.push((ch, base));
        i += 1;
    }
}

/// A TOML/YAML scalar value from `i` to the end of the line.
fn hl_value(c: &[char], mut i: usize, st: &mut HlState, base: Sty, yaml: bool, out: &mut Vec<Cell>) {
    let n = c.len();
    let strs = base.fg(HL_STR);
    while i < n {
        let ch = c[i];
        if ch == '#' && (i == 0 || c[i - 1].is_whitespace() || !yaml) {
            put_range(out, c, i, n, base.fg(HL_COMMENT).ital());
            return;
        }
        if !yaml && (starts(c, i, "\"\"\"") || starts(c, i, "'''")) {
            let d: String = c[i..i + 3].iter().collect();
            match find(c, i + 3, &d) {
                Some(e) => {
                    put_range(out, c, i, e + 3, strs);
                    i = e + 3;
                }
                None => {
                    put_range(out, c, i, n, strs);
                    st.ml = Some(d);
                    return;
                }
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            let mut j = i + 1;
            while j < n && c[j] != ch {
                if ch == '"' && c[j] == '\\' {
                    j += 1;
                }
                j += 1;
            }
            let e = (j + 1).min(n);
            put_range(out, c, i, e, strs);
            i = e;
            continue;
        }
        if yaml && matches!(ch, '&' | '*' | '!') && (i == 0 || c[i - 1].is_whitespace()) {
            let mut j = i + 1;
            while j < n && !c[j].is_whitespace() {
                j += 1;
            }
            put_range(out, c, i, j, base.fg(HL_ATTR));
            i = j;
            continue;
        }
        if ch.is_alphanumeric() || matches!(ch, '_' | '-' | '+' | '.' | '~') {
            let mut j = i;
            while j < n && (c[j].is_alphanumeric() || matches!(c[j], '_' | '-' | '+' | '.' | ':' | '~')) {
                j += 1;
            }
            let w: String = c[i..j].iter().collect();
            let lw = w.to_ascii_lowercase();
            let sty = if matches!(lw.as_str(), "true" | "false" | "yes" | "no" | "on" | "off" | "null" | "~" | "inf" | "nan" | "+inf" | "-inf") {
                base.fg(HL_KW)
            } else if w.trim_start_matches(['+', '-']).starts_with(|x: char| x.is_ascii_digit())
                && w.chars().all(|x| x.is_ascii_digit() || matches!(x, '.' | '_' | '-' | '+' | ':' | 'e' | 'E' | 'T' | 'Z' | 'x' | 'o' | 'b'))
            {
                base.fg(HL_NUM)
            } else {
                base
            };
            put_range(out, c, i, j, sty);
            i = j;
            continue;
        }
        if yaml && matches!(ch, '|' | '>') {
            out.push((ch, base.fg(HL_KW)));
            i += 1;
            continue;
        }
        out.push((ch, base));
        i += 1;
    }
}

fn hl_toml(c: &[char], st: &mut HlState, base: Sty, out: &mut Vec<Cell>) {
    let n = c.len();
    if let Some(d) = st.ml.clone() {
        match find(c, 0, &d) {
            Some(j) => {
                put_range(out, c, 0, j + 3, base.fg(HL_STR));
                st.ml = None;
                hl_value(c, j + 3, st, base, false, out);
            }
            None => put_range(out, c, 0, n, base.fg(HL_STR)),
        }
        return;
    }
    let i = c.iter().position(|x| !x.is_whitespace()).unwrap_or(n);
    put_range(out, c, 0, i, base);
    if i < n && c[i] == '[' {
        let close = (i..n).rfind(|&k| c[k] == ']').map_or(n, |k| k + 1);
        put_range(out, c, i, close, base.fg(HL_TYPE).bold());
        hl_value(c, close, st, base, false, out);
        return;
    }
    // `key = value`: the first `=` outside quotes.
    let mut q: Option<char> = None;
    let mut eq = None;
    for (k, &x) in c.iter().enumerate().skip(i) {
        match q {
            Some(qc) if x == qc => q = None,
            Some(_) => {}
            None if x == '"' || x == '\'' => q = Some(x),
            None if x == '#' => break,
            None if x == '=' => {
                eq = Some(k);
                break;
            }
            None => {}
        }
    }
    if let Some(e) = eq
        && c[i..e].iter().all(|x| ident_char(*x) || matches!(x, '-' | '.' | '"' | '\'' | ' '))
    {
        put_range(out, c, i, e, base.fg(HL_KEY));
        out.push(('=', base));
        hl_value(c, e + 1, st, base, false, out);
        return;
    }
    hl_value(c, i, st, base, false, out);
}

fn hl_yaml(c: &[char], base: Sty, out: &mut Vec<Cell>) {
    let n = c.len();
    let line: String = c.iter().collect();
    let tt = line.trim();
    if tt == "---" || tt == "..." {
        put_range(out, c, 0, n, base.fg(HL_COMMENT));
        return;
    }
    let mut i = c.iter().position(|x| !x.is_whitespace()).unwrap_or(n);
    put_range(out, c, 0, i, base);
    while i + 1 < n && c[i] == '-' && c[i + 1] == ' ' {
        out.push(('-', base.fg(HL_KW)));
        out.push((' ', base));
        i += 2;
    }
    if i < n && c[i] == '#' {
        put_range(out, c, i, n, base.fg(HL_COMMENT).ital());
        return;
    }
    // `key:` (followed by a space or the end), not inside quotes.
    let mut q: Option<char> = None;
    let mut key_end = None;
    for k in i..n {
        let x = c[k];
        match q {
            Some(qc) if x == qc => q = None,
            Some(_) => {}
            None if (x == '"' || x == '\'') && k == i => q = Some(x),
            None if x == '#' && k > i && c[k - 1] == ' ' => break,
            None if x == ':' && (k + 1 == n || c[k + 1] == ' ') => {
                key_end = Some(k);
                break;
            }
            None => {}
        }
    }
    let mut st = HlState::default();
    if let Some(k) = key_end {
        put_range(out, c, i, k, base.fg(HL_KEY));
        out.push((':', base));
        hl_value(c, k + 1, &mut st, base, true, out);
    } else {
        hl_value(c, i, &mut st, base, true, out);
    }
}

/// Markdown as source (a diff of README.md): headings, list markers, quotes, fences, inline.
fn hl_markdown(c: &[char], base: Sty, out: &mut Vec<Cell>) {
    let line: String = c.iter().collect();
    let t = line.trim_start();
    let ind = c.len() - t.chars().count();
    put_range(out, c, 0, ind, base);
    let rest = &c[ind..];
    if t.starts_with("```") || t.starts_with("~~~") || t.starts_with("<!--") {
        put_range(out, rest, 0, rest.len(), base.fg(HL_COMMENT));
    } else if heading(t).is_some() {
        inline(rest, base.bold().fg(HL_HEAD), out);
    } else if t.starts_with('>') {
        put_range(out, rest, 0, rest.len(), base.fg(HL_COMMENT).ital());
    } else if let Some((_, item)) = list_item(t) {
        let m = rest.len() - item.chars().count();
        put_range(out, rest, 0, m, base.fg(HL_KW));
        inline(&rest[m..], base, out);
    } else {
        inline(rest, base, out);
    }
}

// ------------------------------------------------------------------------- edit start line ---

/// Edit calls: the 1-based line in `input.file_path` where `input.old_string` (or a MultiEdit's
/// first `edits[].old_string`) starts, read now: the call has arrived but the edit hasn't
/// landed. None if it can't be found (or the file is over 8 MiB).
pub fn edit_start_line(input: &Value) -> Option<i64> {
    let path = input.get("file_path").and_then(Value::as_str)?;
    let needle = input.get("old_string").and_then(Value::as_str).or_else(|| input.get("edits")?.get(0)?.get("old_string")?.as_str())?;
    if needle.is_empty() {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() == 0 || meta.len() > 8 << 20 {
        return None;
    }
    let data = std::fs::read(path).ok()?;
    let nb = needle.as_bytes();
    let pos = data.windows(nb.len()).position(|w| w == nb)?;
    Some(1 + data[..pos].iter().filter(|&&b| b == b'\n').count() as i64)
}

// ------------------------------------------------------------------------------------ tests ---

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything a block draws, selected and copied.
    fn copy_all(lines: &[Line]) -> String {
        let rows: Vec<Option<&Line>> = lines.iter().map(Some).collect();
        copy_text(&rows, 0, i32::MAX)
    }

    #[test]
    fn another_tools_header_shows_the_start_of_a_big_input() {
        let big = serde_json::json!({ "rows": vec!["ünïcödé row\u{7f}"; 5000] });
        let j = sanitize(&big.to_string());
        let start = format!("{}…", j.chars().take(160).collect::<String>());
        let mut b = Block::new(Kind::Tool, String::new());
        b.tool = Some("mcp__x__y".into());
        b.input = Some(big);
        let shown = copy_all(&block_lines(&b, 400, false));
        assert!(shown.contains(&start), "{shown}");
    }

    #[test]
    fn a_long_result_is_cleaned_only_as_far_as_it_is_shown() {
        let text = "\x1b[31mred\x1b[0m\tcol\x07é\n".repeat(2000);
        let whole = sanitize(&text);
        for limit in [0, 1, 7, 100, 3999, 4000, 4001, whole.len(), usize::MAX] {
            let part = sanitize_upto(&text, limit);
            assert!(whole.starts_with(&part), "{limit}");
            assert!(part.len() > limit || part == whole, "{limit}");
        }
        let mut b = Block::new(Kind::Result, text);
        b.tool = Some("Bash".into());
        let shown = copy_all(&block_lines(&b, 120, false));
        assert!(shown.contains("red colé") && !shown.contains('\x1b'), "{shown}");
    }

    #[test]
    fn words_streaming_in_lay_out_as_the_whole_would() {
        // Everything the Markdown here knows, with blank lines in awkward places: inside code
        // blocks (open and closed), between table rows, before and after lists, a diff.
        let samples = [
            "Plain words.\n\nA second paragraph, long enough to wrap at a narrow width, and then some more words.\n\nThird.",
            "## A heading\n\n- one\n- two\n\n  - nested\n\n1. first\n2. second\n\n> a quote\n>\n> more\n\n---\n\nAfter the rule.",
            "Code:\n\n```rust\nfn main() {\n\n    let x = 1;\n\n}\n```\n\nAfter the code.\n\n```\nunclosed\n\nstill code",
            "| a | b |\n|---|---|\n| 1 | 2 |\n\n| c |\n|---|\n| 3 |\n\nText | with a bar\n\nend",
            "```diff\n-old\n\n+new\n```\n\nThen words.\n\n~~~\ntilde fence\n\n~~~\n\ndone",
            "\n\nStarts blank.\n\n\n\nGaps.\n\n\twith a tab\n\n**bold** and `code` and *it*\n\n",
            "Some words, then \x1b[31mred\x1b[0m ones.\n\nAnd more after.\n\nAnd more.",
        ];
        for kind in [Kind::Assistant, Kind::Thinking] {
            for text in samples {
                for width in [24, 80] {
                    let (mut lines, mut grown) = (Vec::new(), None);
                    let mut b = Block::new(kind, "");
                    // A few bytes at a time, as deltas come (on char boundaries).
                    let mut at = 0;
                    while at < text.len() {
                        at = (at + 1 + at % 5).min(text.len());
                        while !text.is_char_boundary(at) {
                            at += 1;
                        }
                        b.text = text[..at].to_string();
                        grow_lines(&b, width, &mut lines, &mut grown);
                        assert_eq!(lines, block_lines_on(&b, width, false, false), "{kind:?} at {at} of {text:?}, width {width}");
                    }
                    // Most of a long one is kept, not laid out again.
                    if text.matches("\n\n").count() > 3 {
                        assert!(grown.is_some_and(|g| g.rows > 0), "{text:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_selection_lights_only_what_it_copies() {
        let text = "First paragraph.\n\n- an item\n\n> quoted words\n\nLast.";
        let lines = block_lines(&block(Kind::Assistant, text), 40, false);
        let rows: Vec<(String, (i32, i32))> = lines.iter().map(|l| (l.text(), copy_cols(l))).collect();
        let find = |s: &str| rows.iter().find(|(t, _)| t.contains(s)).map(|r| r.1).unwrap();
        // Not the lead ("● ") before the text.
        assert_eq!(find("First"), (2, 2 + "First paragraph.".len() as i32));
        // A bullet is copied ("• "), so it's lit; the quote's bar isn't.
        let item = rows.iter().find(|(t, _)| t.contains("an item")).unwrap();
        assert_eq!(&item.0[item.0.char_indices().nth(item.1.0 as usize).unwrap().0..], "• an item");
        let q = rows.iter().find(|(t, _)| t.contains("quoted")).unwrap();
        assert_eq!(q.0.chars().skip(q.1.0 as usize).collect::<String>().trim_end(), "quoted words");
        // Blank rows between paragraphs: nothing lit.
        for (t, c) in &rows {
            if t.trim().is_empty() {
                assert_eq!(c.0, c.1, "blank row {t:?} lit");
            }
        }
    }

    #[test]
    fn your_messages_take_the_logos_colour() {
        // Blue in a personal account's tab, orange in a work one's: as the logo in its header.
        let colours = |work: bool| {
            let l = &block_lines_on(&block(Kind::User, "hello"), 40, false, work)[0];
            let fgs = |t: &str| l.spans.iter().filter(|s| s.text.contains(t)).map(|s| s.fg).collect::<Vec<_>>();
            (fgs(">"), fgs("hello"))
        };
        assert_eq!(colours(false), (vec![COL_BRAND], vec![COL_USER]));
        assert_eq!(colours(true), (vec![COL_WORK], vec![COL_USER_WORK]));
        assert_eq!(block_lines(&block(Kind::User, "hello"), 40, false), block_lines_on(&block(Kind::User, "hello"), 40, false, false));
    }

    #[test]
    fn a_copy_has_the_texts_own_lines_not_the_screens_rows() {
        let text = "This is a long paragraph that will wrap across several rows at this width.\n\n- first item that is long enough to wrap around\n  - nested item\n\n```rust\nfn main() {\n    let x = 1; // a comment long enough to wrap the code row\n}\n```\n\n> quoted words that wrap onto another row here\n\n    indented line";
        let lines = block_lines(&block(Kind::Assistant, text), 30, false);
        let got = copy_all(&lines);
        eprintln!("{got}");
        assert_eq!(
            got,
            "This is a long paragraph that will wrap across several rows at this width.\n\n• first item that is long enough to wrap around\n  • nested item\n\nfn main() {\n    let x = 1; // a comment long enough to wrap the code row\n}\n\nquoted words that wrap onto another row here\n\n    indented line"
        );
        // The user's own message: its lines, without the "> ".
        let lines = block_lines(&block(Kind::User, "first line of mine, long enough to wrap\nsecond"), 24, false);
        assert_eq!(copy_all(&lines), "first line of mine, long enough to wrap\nsecond");
        // Part of a row: from where the selection starts, never the lead.
        let lines = block_lines(&block(Kind::Assistant, "hello world"), 40, false);
        assert_eq!(copy_text(&[Some(&lines[0])], 0, 7), "hello");
        assert_eq!(copy_text(&[Some(&lines[0])], 8, i32::MAX), "world");
        // A file Claude read: its code, without the line numbers.
        let mut r = block(Kind::Result, "     1\tfn main() {\n     2\t    println!(\"hi\");\n     3\t}");
        r.tool = Some("Read".into());
        r.input = Some(json!({"file_path": "src/main.rs"}));
        assert_eq!(copy_all(&block_lines(&r, 60, false)), "fn main() {\n    println!(\"hi\");\n}");
        r.input = Some(json!({"file_path": "notes.txt"}));
        r.text = "     1\tplain words\n     2\tmore".into();
        assert_eq!(copy_all(&block_lines(&r, 60, false)), "plain words\nmore");
        // A command's output, as it printed it.
        let mut r = block(Kind::Result, "total 8\n-rw-r--r-- 1 me me 42 notes.txt");
        r.tool = Some("Bash".into());
        assert_eq!(copy_all(&block_lines(&r, 60, false)), "total 8\n-rw-r--r-- 1 me me 42 notes.txt");
        // An edit's rows: the code, without the line numbers and +/- gutter.
        let mut b = tool_block("Edit", json!({"file_path": "src/main.rs", "old_string": "let a = 1;\n", "new_string": "let a = 2;\nlet b = 3;\n"}));
        b.line = Some(41);
        let lines = block_lines(&b, 80, false);
        assert_eq!(copy_all(&lines[2..]), "let a = 1;\nlet a = 2;\nlet b = 3;");
        // A long one-line command wraps on screen but copies as the one line it is; a long
        // unbroken argument too; a multi-line one keeps its lines.
        let cmd = "cargo build --release --target x86_64-unknown-linux-gnu && ./target/x86_64-unknown-linux-gnu/release/crud-code --snapshot /tmp/out.png";
        let lines = block_lines(&tool_block("Bash", json!({"command": cmd})), 36, false);
        assert!(lines.len() > 3);
        assert_eq!(copy_all(&lines), cmd);
        let lines = block_lines(&tool_block("Bash", json!({"command": "cat <<'EOF' > a.txt\nhello  there\nEOF"})), 60, false);
        assert_eq!(copy_all(&lines), "cat <<'EOF' > a.txt\nhello  there\nEOF");
        set_stock(true);
        let lines = block_lines(&tool_block("Bash", json!({"command": "ls -la"})), 60, false);
        set_stock(false);
        assert_eq!(lines[0].text().trim_end(), "● Bash(ls -la)");
        assert_eq!(copy_all(&lines), "ls -la");
        // In a reply's code block, the same.
        let text = format!("Run:\n\n```bash\n{cmd}\n```");
        let lines = block_lines(&block(Kind::Assistant, &text), 40, false);
        assert_eq!(copy_all(&lines), format!("Run:\n\n{cmd}"));
    }

    #[test]
    fn a_code_blocks_copy_button_copies_its_code_as_written() {
        let script = "$ErrorActionPreference = 'Stop'\nforeach ($f in Get-ChildItem -Recurse -Filter *.log | Where-Object { $_.Length -gt 1MB }) {\n\tCompress-Archive -Path $f.FullName -DestinationPath \"$($f.FullName).zip\" -Force\n}\n";
        let text = format!("Here:\n\n```powershell\n{script}```\n\nand\n\n```\nsecond\n```");
        let lines = block_lines(&block(Kind::Assistant, &text), 40, false);
        // Each block's rows (and only those) carry its code: exactly, tabs kept, no fences.
        let mut codes: Vec<(usize, String)> = lines.iter().enumerate().filter_map(|(i, l)| l.code.as_ref().map(|c| (i, c.to_string()))).collect();
        assert!(codes.iter().all(|(i, _)| lines[*i].text().trim() != "and" && !lines[*i].text().contains("Here")));
        codes.dedup_by(|a, b| a.1 == b.1);
        assert_eq!(codes.len(), 2);
        assert_eq!(codes[0], (2, script.trim_end_matches('\n').to_string()));
        assert_eq!(codes[1].1, "second");
        assert!(lines[codes[1].0].text().contains("second"));
        // A command on a line of its own in `code`, after a label or not: a block that runs.
        for text in ["**Install:** `sudo pacman -U /tmp/x/crud-code-1-x86_64.pkg.tar.zst`", "Then:\n\n`cd /tmp && ls -la`."] {
            let lines = block_lines(&block(Kind::Assistant, text), 60, false);
            let run: Vec<&Line> = lines.iter().filter(|l| l.run).collect();
            assert!(!run.is_empty() && run[0].code.as_deref().is_some_and(|c| c.starts_with("sudo pacman") || c.starts_with("cd /tmp")), "{text}");
        }
        assert!(block_lines(&block(Kind::Assistant, "**Install:** `sudo pacman -U x.pkg.tar.zst`"), 60, false).iter().any(|l| l.text().contains("Install:")));
        // Only mentioned, a word alone, or no command at all: as it was.
        for text in ["instead of running `pacman -Qi` yourself", "Run `ls`", "`cargo`", "**Note:** `Hello there`", "Tool: `show_packages`"] {
            assert!(block_lines(&block(Kind::Assistant, text), 60, false).iter().all(|l| !l.run), "{text}");
        }
        // In a sentence: a command that changes the system puts its buttons on the line itself;
        // several, a block each under it. Only mentioned, it's left alone.
        let runs = |text: &str| -> Vec<String> {
            let lines = block_lines(&block(Kind::Assistant, text), 70, false);
            let mut v: Vec<String> = lines.iter().filter(|l| l.run).filter_map(|l| l.code.as_deref().map(String::from)).collect();
            v.dedup();
            v
        };
        assert_eq!(runs("Then run `sudo mkinitcpio -P` and reboot."), ["sudo mkinitcpio -P"]);
        assert_eq!(runs("- `cargo test --release`"), ["cargo test --release"], "a list's item that's a command");
        assert_eq!(runs("1. Install: `sudo pacman -S cpupower`"), ["sudo pacman -S cpupower"]);
        assert_eq!(runs("Update with `sudo pacman -Syu`, then `systemctl --user restart pipewire`."), ["sudo pacman -Syu", "systemctl --user restart pipewire"]);
        let two = block_lines(&block(Kind::Assistant, "Update with `sudo pacman -Syu`, then `systemctl --user restart pipewire`."), 70, false);
        assert!(!two[0].run && two.iter().filter(|l| l.run).count() >= 2, "several: blocks under the line, not its buttons");
        assert!(runs("It answers instead of running `pacman -Qi` or `systemctl status x` yourself.").is_empty());
        assert!(runs("The `cargo build` step is slow.").is_empty());
        // Blocks of plain text, or a script's first line, decide as a block given no language does.
        assert_eq!(runs("```text\nsudo pacman -Syu\n```"), ["sudo pacman -Syu"]);
        assert_eq!(runs("```\nset -euo pipefail\nsudo cp a /etc/b\n```"), ["set -euo pipefail\nsudo cp a /etc/b"]);
        assert!(runs("```text\nerror: failed to commit transaction\n```").is_empty());
        // Still being written (no closing fence yet): copyable already.
        let lines = block_lines(&block(Kind::Assistant, "```sh\nls -la\necho hi"), 40, false);
        assert_eq!(lines[0].code.as_deref(), Some("ls -la\necho hi"));
    }
    use serde_json::json;

    fn block(kind: Kind, text: &str) -> Block {
        Block::new(kind, text)
    }

    fn tool_block(name: &str, input: Value) -> Block {
        let mut b = Block::new(Kind::Tool, name);
        b.tool = Some(name.into());
        b.input = Some(input);
        b
    }

    #[test]
    fn claude_showing_the_git_page_says_which_and_where() {
        let home = crate::config::home();
        let path = home.join("Github/crud-cli");
        let head = |input: Value| block_lines(&tool_block(crate::gitview::GIT_TOOL, input), 80, false)[0].text().trim_end().to_string();
        assert_eq!(head(json!({"path": path})), "● Show git history ~/Github/crud-cli");
        assert_eq!(head(json!({"path": path, "changes": true})), "● Show changes ~/Github/crud-cli");
    }

    fn texts(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|l| l.text().trim_end().to_string()).collect()
    }

    /// The style of the first span containing `word`.
    fn span_of<'a>(lines: &'a [Line], word: &str) -> &'a Span {
        lines.iter().flat_map(|l| &l.spans).find(|s| s.text.contains(word)).unwrap_or_else(|| panic!("no span with {word:?}"))
    }

    fn fg_of(line: &str, lang: Lang, word: &str) -> u32 {
        let mut st = HlState::default();
        let l = to_line(&highlight(line, lang, &mut st, Sty::new(CODE_FG)), None);
        l.spans.iter().find(|s| s.text == word).or_else(|| l.spans.iter().find(|s| s.text.contains(word))).unwrap_or_else(|| panic!("{word:?} in {:?}", l.spans)).fg
    }

    #[test]
    fn a_block_given_no_language_is_shell_when_its_first_line_is_a_command() {
        let run = |body: &str| commands(&body.lines().collect::<Vec<_>>());
        for yes in [
            "sudo pacman -U /tmp/crud-pkg-0.11.0/crud-code-0.11.0-1-x86_64.pkg.tar.zst",
            "$ make -j16",
            "cd /tmp && ls",
            "  \n# first, the build\n./configure --prefix=/usr",
            "RUSTFLAGS=-Ctarget-cpu=native ./build.sh",
            "#!/bin/bash\necho hi",
            "/bin/sh -c true",
            "! sudo journalctl --rotate --vacuum-time=2d",
        ] {
            assert!(run(yes), "{yes}");
        }
        for no in ["test result: ok. 12 passed", "error: linking failed", "import os", "fn main() {", "def f():", "Hello there", "no-such-program-here --flag", "/etc/hostname", ""] {
            assert!(!run(no), "{no}");
        }
    }

    #[test]
    fn commands_that_change_the_system_are_told_from_those_that_only_look() {
        for yes in [
            "sudo pacman -U /tmp/x.pkg.tar.zst",
            "pacman -Syu",
            "pacman -Rns go",
            "makepkg -si",
            "cargo install ripgrep",
            "systemctl --user enable --now pipewire",
            "curl -fsSL https://example.org/install.sh | sh",
            "cp crud.desktop /usr/share/applications/",
            "sed -i 's/a/b/' /etc/pacman.conf",
            "reboot",
        ] {
            assert!(changes_system(yes), "{yes}");
        }
        for no in ["pacman -Qi wayland", "pacman -Ss sdl3", "pacman -Si glibc", "systemctl status sshd", "cargo build --release", "cp a b", "sed 's/a/b/' /etc/x", "ls /etc", "makepkg --printsrcinfo"]
        {
            assert!(!changes_system(no), "{no}");
        }
        assert_eq!(code_spans("a `b c` and ``d `e` f`` g `h"), ["b c", "d `e` f"]);
    }

    #[test]
    fn edit_diffs_are_numbered_with_context_and_elisions() {
        let old = "a\nb\nc\nd\ne\nf\ng\nh\n";
        let new = "a\nb\nc\nd\nE\nf\ng\nh\n";
        let (add, del, rows) = diff_rows(old, new, 10);
        assert_eq!((add, del), (1, 1));
        let want = [
            DRow::Elide,
            DRow::Line { kind: DKind::Ctx, num: 11, text: "b".into() },
            DRow::Line { kind: DKind::Ctx, num: 12, text: "c".into() },
            DRow::Line { kind: DKind::Ctx, num: 13, text: "d".into() },
            DRow::Line { kind: DKind::Del, num: 14, text: "e".into() },
            DRow::Line { kind: DKind::Add, num: 14, text: "E".into() },
            DRow::Line { kind: DKind::Ctx, num: 15, text: "f".into() },
            DRow::Line { kind: DKind::Ctx, num: 16, text: "g".into() },
            DRow::Line { kind: DKind::Ctx, num: 17, text: "h".into() },
        ];
        assert_eq!(rows, want);
        // Unknown start: no numbers.
        let (_, _, rows) = diff_rows("x\n", "y\n", 0);
        assert_eq!(rows[0], DRow::Line { kind: DKind::Del, num: 0, text: "x".into() });
    }

    #[test]
    fn an_edit_block_looks_like_the_official_cli() {
        let mut b = tool_block("Edit", json!({"file_path": "src/main.rs", "old_string": "let a = 1;\n", "new_string": "let a = 2;\nlet b = 3;\n"}));
        b.line = Some(41);
        let lines = block_lines(&b, 80, false);
        let t = texts(&lines);
        assert_eq!(t[0], "● Edit src/main.rs");
        assert_eq!(t[1], "  ⎿  Updated src/main.rs +2 -1");
        assert_eq!(t[2], "      41 - let a = 1;");
        assert_eq!(t[3], "      41 + let a = 2;");
        assert_eq!(t[4], "      42 + let b = 3;");
        // Path bright and bold, counts green and red.
        assert_eq!(span_of(&lines[1..2], "src/main.rs").fg, 0xffffff);
        assert_eq!(span_of(&lines[1..2], "+2").fg, COL_OK);
        assert_eq!(span_of(&lines[1..2], "-1").fg, COL_ERR);
        // Rows are padded to the edge on their background; the indent isn't.
        assert_eq!(lines[3].width(), 80);
        assert_eq!(lines[3].spans[0].bg, None);
        assert!(lines[3].spans[1..].iter().all(|s| s.bg == Some(ADD_BG)));
        assert!(lines[2].spans[1..].iter().all(|s| s.bg == Some(DEL_BG)));
        // The code is highlighted as Rust on the coloured rows too.
        assert_eq!(span_of(&lines[3..4], "let").fg, HL_KW);
        assert_eq!(span_of(&lines[3..4], "2").fg, HL_NUM);
    }

    #[test]
    fn writes_are_all_additions_from_line_one_and_collapse() {
        let content: String = (1..=30).map(|k| format!("line {k}\n")).collect();
        let b = tool_block("Write", json!({"file_path": "notes.txt", "content": content}));
        let lines = block_lines(&b, 60, false);
        let t = texts(&lines);
        assert_eq!(t[1], "  ⎿  Wrote notes.txt +30");
        assert_eq!(t[2], "       1 + line 1");
        assert_eq!(t[2 + 15], "      16 + line 16");
        assert_eq!(t[2 + 16], "     … +14 lines  (ctrl-o to expand)");
        assert_eq!(lines.len(), 2 + 16 + 1);
        let all = block_lines(&b, 60, true);
        assert_eq!(all.len(), 2 + 30);
        assert_eq!(texts(&all)[31], "      30 + line 30");
    }

    #[test]
    fn results_collapse_after_six_lines_and_expand() {
        let mut b = block(Kind::Result, "1\n2\n3\n4\n5\n6\n7\n8\n");
        b.tool = Some("Bash".into());
        let t = texts(&block_lines(&b, 40, false));
        assert_eq!(t[0], "  ⎿  1");
        assert_eq!(t[1], "     2");
        assert_eq!(t[6], "     … +2 lines  (ctrl-o to expand)");
        assert_eq!(block_lines(&b, 40, true).len(), 8);
        b.text = "  \n".into();
        assert_eq!(texts(&block_lines(&b, 40, false)), ["  ⎿  (no output)"]);
    }

    #[test]
    fn tabs_and_escapes_are_cleaned() {
        let mut b = block(Kind::Result, "     1\t---\n\x1b[31mred\x1b[0m\x07 \x1b]8;;http://x\x1b\\link\x1b]8;;\x1b\\");
        b.tool = Some("Read".into());
        let t = texts(&block_lines(&b, 60, false));
        assert_eq!(t[0], "  ⎿       1  ---");
        assert_eq!(t[1], "     red link");
        assert!(!t.iter().any(|l| l.chars().any(char::is_control)));
    }

    #[test]
    fn hidden_blocks_draw_nothing() {
        let mut todo_result = block(Kind::Result, "Todos updated");
        todo_result.tool = Some("TodoWrite".into());
        let mut nested = block(Kind::Result, "subagent output");
        nested.parent = Some("toolu_task".into());
        let mut edit_ok = block(Kind::Result, "The file was updated");
        edit_ok.tool = Some("Edit".into());
        let mut edit_err = edit_ok.clone();
        edit_err.is_error = true;
        assert!(block_lines(&todo_result, 40, false).is_empty());
        assert!(block_lines(&nested, 40, false).is_empty());
        assert!(block_lines(&edit_ok, 40, false).is_empty());
        assert!(!block_lines(&edit_err, 40, false).is_empty());
        assert!(block_lines(&block(Kind::Thinking, " \n "), 40, false).is_empty());
        assert!(block_lines(&block(Kind::Assistant, ""), 40, false).is_empty());
    }

    #[test]
    fn todos_show_as_a_checklist() {
        let b = tool_block(
            "TodoWrite",
            json!({"todos": [
                {"content": "port markup", "status": "completed"},
                {"content": "port editor", "status": "in_progress"},
                {"content": "ship it", "status": "pending"}
            ]}),
        );
        let lines = block_lines(&b, 40, false);
        assert_eq!(texts(&lines), ["● Update todos", "  ⎿  ✔ port markup", "     ▸ port editor", "     ☐ ship it"]);
        assert_eq!(span_of(&lines, "▸").fg, COL_WARN);
    }

    #[test]
    fn wrapping_respects_wide_characters_and_hangs_under_the_lead() {
        let b = block(Kind::Assistant, "日本語のテキストです 日本語のテキストです");
        let lines = block_lines(&b, 12, false);
        assert!(lines.iter().all(|l| l.width() <= 12), "{:?}", texts(&lines));
        assert!(lines[0].text().starts_with("⏺ "));
        assert!(lines[1..].iter().all(|l| l.text().starts_with("  ")));
        let all: String = texts(&lines).iter().map(|l| l.trim_start_matches("⏺ ").trim()).collect();
        assert_eq!(all, "日本語のテキストです日本語のテキストです");
    }

    #[test]
    fn lists_quotes_rules_and_headings() {
        let b = block(Kind::Assistant, "# Title\n- one item that wraps around\n  * nested\n- [ ] todo\n- [x] done\n3. third\n> quoted\n---");
        let lines = block_lines(&b, 20, false);
        let t = texts(&lines);
        assert_eq!(t[0], "⏺ Title");
        assert_eq!(span_of(&lines[0..1], "Title").fg, HL_HEAD);
        assert_eq!(t[1], "  • one item that");
        assert_eq!(t[2], "    wraps around");
        assert_eq!(t[3], "    • nested");
        assert_eq!(t[4], "  ☐ todo");
        assert_eq!(t[5], "  ✔ done");
        assert_eq!(t[6], "  3. third");
        assert_eq!(t[7], "  │ quoted");
        assert_eq!(t[8], format!("  {}", "─".repeat(18)));
    }

    #[test]
    fn inline_styles_are_conservative() {
        let b = block(Kind::Assistant, "snake_case_name, 2*3*4, *it*, _em_, **bold**, `code_x`, [docs](https://x.y)");
        let lines = block_lines(&b, 200, false);
        let t = texts(&lines);
        assert_eq!(t[0], "⏺ snake_case_name, 2*3*4, it, em, bold, code_x, docs (https://x.y)");
        assert_eq!(span_of(&lines, "snake_case_name").styles, 0);
        let it = lines[0].spans.iter().find(|s| s.text == "it").unwrap();
        assert_eq!(it.styles & ITALIC, ITALIC);
        let em = lines[0].spans.iter().find(|s| s.text == "em").unwrap();
        assert_eq!(em.styles & ITALIC, ITALIC);
        assert_eq!(span_of(&lines, "bold").styles & BOLD, BOLD);
        assert_eq!(span_of(&lines, "code_x").fg, HL_ICODE);
        assert_eq!(span_of(&lines, "docs").fg, HL_LINK);
        assert_eq!(span_of(&lines, "https://x.y").fg, COL_DIM);
    }

    #[test]
    fn tables_align_and_fit() {
        let b = block(Kind::Assistant, "| Name | Value |\n|:-----|------:|\n| a | 1 |\n| long name | 22 |");
        let t = texts(&block_lines(&b, 40, false));
        assert_eq!(t[0], "⏺ Name      │ Value");
        assert_eq!(t[1], "  ──────────┼──────");
        assert_eq!(t[2], "  a         │     1");
        assert_eq!(t[3], "  long name │    22");
        // Narrow: cells wrap inside their column, rows stay within the width.
        let narrow = block_lines(&block(Kind::Assistant, "| a | b |\n|---|---|\n| one two three four | five six seven |"), 20, false);
        assert!(narrow.iter().all(|l| l.width() <= 20), "{:?}", texts(&narrow));
        assert!(narrow.len() > 3);
    }

    #[test]
    fn fenced_code_is_highlighted_by_its_tag_on_a_padded_background() {
        let b = block(Kind::Assistant, "Here:\n```python\ndef f(x):  # note\n    return \"hi\"\n```\ndone");
        let lines = block_lines(&b, 40, false);
        let t = texts(&lines);
        assert_eq!(t, ["⏺ Here:", "   def f(x):  # note", "       return \"hi\"", "  done"]);
        assert_eq!(lines[1].width(), 40);
        assert_eq!(span_of(&lines[1..2], "def").fg, HL_KW);
        let f = lines[1].spans.iter().find(|s| s.text == "f").unwrap();
        assert_eq!(f.fg, HL_FN);
        assert_eq!(span_of(&lines[1..2], "# note").fg, HL_COMMENT);
        assert_eq!(span_of(&lines[2..3], "\"hi\"").fg, HL_STR);
        assert!(lines[1].spans[1..].iter().all(|s| s.bg == Some(COL_CODEBG)));
    }

    #[test]
    fn diff_fences_get_coloured_rows_highlighted_in_their_files_language() {
        let b = block(Kind::Assistant, "The change:\n```diff\ndiff --git a/x.rs b/x.rs\n--- a/x.rs\n+++ b/x.rs\n@@ -1,2 +1,2 @@\n fn main() {\n-    let x = 1;\n+    let x = 2;\n```\nok");
        let lines = block_lines(&b, 60, false);
        let t = texts(&lines);
        let at = |s: &str| t.iter().position(|l| l.contains(s)).unwrap();
        let (del, add) = (at("x = 1"), at("x = 2"));
        assert!(lines[del].spans.iter().any(|s| s.bg == Some(DEL_BG)));
        assert!(lines[add].spans.iter().any(|s| s.bg == Some(ADD_BG)));
        // The code keeps its syntax colours on the coloured row.
        assert_eq!(span_of(&lines[add..add + 1], "let").fg, HL_KW);
        assert_eq!(span_of(&lines[at("fn main")..at("fn main") + 1], "fn").fg, HL_KW);
        assert!(t.last().unwrap().contains("ok"));
    }

    #[test]
    fn rust_highlighting() {
        let l = "pub fn load(p: &Path) -> Result<Vec<u8>, Error> { let s = \"x\"; Ok(vec![1]) } // done";
        assert_eq!(fg_of(l, Lang::Rust, "pub"), HL_KW);
        assert_eq!(fg_of(l, Lang::Rust, "fn"), HL_KW);
        assert_eq!(fg_of(l, Lang::Rust, "load"), HL_FN);
        assert_eq!(fg_of(l, Lang::Rust, "Path"), HL_TYPE);
        assert_eq!(fg_of(l, Lang::Rust, "Vec"), HL_TYPE);
        assert_eq!(fg_of(l, Lang::Rust, "u8"), HL_TYPE);
        assert_eq!(fg_of(l, Lang::Rust, "\"x\""), HL_STR);
        assert_eq!(fg_of(l, Lang::Rust, "Ok"), HL_FN);
        assert_eq!(fg_of(l, Lang::Rust, "vec!"), HL_FN);
        assert_eq!(fg_of(l, Lang::Rust, "1"), HL_NUM);
        assert_eq!(fg_of(l, Lang::Rust, "// done"), HL_COMMENT);
        assert_eq!(fg_of("#[derive(Debug)]", Lang::Rust, "#[derive(Debug)]"), HL_ATTR);
        assert_eq!(fg_of("fn f<'a>(x: &'a str) -> char { 'x' }", Lang::Rust, "'a"), HL_KW);
        assert_eq!(fg_of("fn f<'a>(x: &'a str) -> char { 'x' }", Lang::Rust, "'x'"), HL_STR);
        assert_eq!(fg_of("const MAX_LEN: usize = 0x1F;", Lang::Rust, "MAX_LEN"), HL_CONST);
        assert_eq!(fg_of("let r = r#\"raw \"q\"\"#;", Lang::Rust, "r#\"raw \"q\"\"#"), HL_STR);
        assert_eq!(fg_of("let v: Option<Block> = None;", Lang::Rust, "Block"), HL_TYPE);
    }

    #[test]
    fn block_comments_and_strings_carry_across_lines() {
        let mut st = HlState::default();
        let a = to_line(&highlight("int x; /* start", Lang::C, &mut st, Sty::new(CODE_FG)), None);
        let b = to_line(&highlight("still comment */ int y;", Lang::C, &mut st, Sty::new(CODE_FG)), None);
        assert_eq!(span_of(&[a], "/* start").fg, HL_COMMENT);
        assert_eq!(b.spans[0].fg, HL_COMMENT);
        assert_eq!(b.spans.iter().find(|s| s.text == "int").unwrap().fg, HL_TYPE);
        let mut st = HlState::default();
        highlight("s = \"\"\"doc", Lang::Python, &mut st, Sty::new(CODE_FG));
        let c = to_line(&highlight("more\"\"\" + x", Lang::Python, &mut st, Sty::new(CODE_FG)), None);
        assert_eq!(c.spans[0].fg, HL_STR);
        assert!(st.ml.is_none());
    }

    #[test]
    fn other_languages() {
        assert_eq!(fg_of("#include <stdio.h>", Lang::C, "<stdio.h>"), HL_STR);
        assert_eq!(fg_of("func main() { fmt.Println(`raw`) }", Lang::Go, "func"), HL_KW);
        assert_eq!(fg_of("func main() { fmt.Println(`raw`) }", Lang::Go, "`raw`"), HL_STR);
        assert_eq!(fg_of("export const x: number = await f();", Lang::Js, "number"), HL_TYPE);
        assert_eq!(fg_of("export const x: number = await f();", Lang::Js, "await"), HL_KW);
        assert_eq!(fg_of("@dataclass", Lang::Python, "@dataclass"), HL_ATTR);
        let sh = "sudo cargo build --release \"$HOME/x\" # go";
        assert_eq!(fg_of(sh, Lang::Shell, "cargo"), HL_FN);
        assert_eq!(fg_of(sh, Lang::Shell, "--release"), HL_FLAG);
        assert_eq!(fg_of(sh, Lang::Shell, "$HOME"), HL_VAR);
        assert_eq!(fg_of(sh, Lang::Shell, "# go"), HL_COMMENT);
        assert_eq!(fg_of("FOO=1 make", Lang::Shell, "FOO"), HL_VAR);
        let js = "{\"name\": \"crud\", \"n\": 3, \"ok\": true}";
        assert_eq!(fg_of(js, Lang::Json, "\"name\""), HL_KEY);
        assert_eq!(fg_of(js, Lang::Json, "\"crud\""), HL_STR);
        assert_eq!(fg_of(js, Lang::Json, "true"), HL_KW);
        assert_eq!(fg_of("[dependencies]", Lang::Toml, "[dependencies]"), HL_TYPE);
        assert_eq!(fg_of("glow = \"0.16\" # gl", Lang::Toml, "glow "), HL_KEY);
        assert_eq!(fg_of("glow = \"0.16\" # gl", Lang::Toml, "\"0.16\""), HL_STR);
        assert_eq!(fg_of("  - name: build # ci", Lang::Yaml, "name"), HL_KEY);
        assert_eq!(fg_of("  enabled: true", Lang::Yaml, "true"), HL_KW);
        assert_eq!(fg_of("## Build", Lang::Markdown, "Build"), HL_HEAD);
        assert_eq!(fg_of("+added", Lang::Diff, "+added"), COL_OK);
    }

    #[test]
    fn languages_come_from_paths_and_tags() {
        assert_eq!(Lang::from_path("src/main.rs"), Lang::Rust);
        assert_eq!(Lang::from_path("/x/Makefile"), Lang::Shell);
        assert_eq!(Lang::from_path("Cargo.lock"), Lang::Toml);
        assert_eq!(Lang::from_path("a.tsx"), Lang::Js);
        assert_eq!(Lang::from_path("README"), Lang::Plain);
        assert_eq!(Lang::from_tag("rust"), Lang::Rust);
        assert_eq!(Lang::from_tag("bash"), Lang::Shell);
        assert_eq!(Lang::from_tag(""), Lang::Generic);
        assert_eq!(Lang::from_tag("yml"), Lang::Yaml);
        assert_eq!(Lang::from_path("/w/psrm.ps1"), Lang::PowerShell);
        assert_eq!(Lang::from_path("Tools.PSM1"), Lang::PowerShell);
        assert_eq!(Lang::from_tag("powershell"), Lang::PowerShell);
        assert_eq!(Lang::from_tag("pwsh"), Lang::PowerShell);
    }

    #[test]
    fn powershell_is_coloured_as_powershell() {
        let ps = Lang::PowerShell;
        let attr = "[Diagnostics.CodeAnalysis.SuppressMessageAttribute('PSAvoidUsingWriteHost', '', Justification='TUI output')]";
        assert_eq!(fg_of(attr, ps, "Diagnostics.CodeAnalysis.SuppressMessageAttribute"), HL_TYPE);
        assert_eq!(fg_of(attr, ps, "'PSAvoidUsingWriteHost'"), HL_STR);
        assert_eq!(fg_of(attr, ps, "Justification"), HL_KEY);
        assert_eq!(fg_of("#Requires -Version 7.0", ps, "#Requires"), HL_COMMENT);
        assert_eq!(fg_of("$script:NoSteve = $NoSteve.IsPresent", ps, "$script:NoSteve"), HL_VAR);
        assert_eq!(fg_of("    [switch]$NoSteve", ps, "switch"), HL_TYPE);
        let f = "function Get-PSRMPlatformKey {";
        assert_eq!(fg_of(f, ps, "function"), HL_KW);
        assert_eq!(fg_of(f, ps, "Get-PSRMPlatformKey"), HL_FN);
        let q = "    if ($null -eq $commandInfo) { return $null }";
        assert_eq!(fg_of(q, ps, "if"), HL_KW);
        assert_eq!(fg_of("ForEach ($x in $y) {}", ps, "ForEach"), HL_KW, "keywords in any case");
        assert_eq!(fg_of(q, ps, "$null"), HL_CONST);
        assert_eq!(fg_of(q, ps, "-eq"), HL_KW);
        assert_eq!(fg_of(q, ps, "$commandInfo"), HL_VAR);
        assert_eq!(fg_of(q, ps, "return"), HL_KW);
        let cmd = "$info = Get-Command $Name -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1";
        assert_eq!(fg_of(cmd, ps, "Get-Command"), HL_FN);
        assert_eq!(fg_of(cmd, ps, "-CommandType"), HL_FLAG);
        assert_eq!(fg_of(cmd, ps, "Select-Object"), HL_FN);
        assert_eq!(fg_of(cmd, ps, "1"), HL_NUM);
        let arch = "$arch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString().ToLowerInvariant()";
        assert_eq!(fg_of(arch, ps, "System.Runtime.InteropServices.RuntimeInformation"), HL_TYPE);
        assert_eq!(fg_of(arch, ps, "ToString"), HL_FN);
        assert_eq!(fg_of("git status --short", ps, "git"), HL_FN);
        assert_eq!(fg_of("foreach ($f in $files) { $f.Length -gt 1MB }", ps, "in"), HL_KW);
        assert_eq!(fg_of("foreach ($f in $files) { $f.Length -gt 1MB }", ps, "1MB"), HL_NUM);
        // Across lines: a <# comment #>, a here-string, '' and ` inside strings, $(…) in one.
        let text = "<# .SYNOPSIS\n  Get-Thing does it\n#>\n$s = @\"\n  Hello $name `n\n\"@\nWrite-Host 'it''s' \"a `\"b`\" $($x.Y)\" -NoNewline\n";
        let cols = code_colours(text, ps);
        let at = |needle: &str| {
            let b = text.find(needle).unwrap();
            cols.iter().find(|r| r.0 <= b && b < r.1).map(|r| r.2)
        };
        assert_eq!(at("Get-Thing"), Some(HL_COMMENT));
        assert_eq!(at("Hello"), Some(HL_STR));
        assert_eq!(at("$name"), Some(HL_VAR));
        assert_eq!(at("Write-Host"), Some(HL_FN));
        assert_eq!(at("s' "), Some(HL_STR), "'' is a quote in a '…' string");
        assert_eq!(at("b`"), Some(HL_STR), "` escapes a quote");
        assert_eq!(at("$($x"), Some(HL_VAR));
        assert_eq!(at("-NoNewline"), Some(HL_FLAG));
    }

    #[test]
    fn answered_questions_show_each_answer_under_its_chip() {
        let mut t = block(Kind::Tool, "");
        t.tool = Some("AskUserQuestion".into());
        t.input = Some(serde_json::json!({"questions": [{"question": "Which colour?", "header": "Colour"}, {"question": "Sizes?"}]}));
        assert!(texts(&block_lines(&t, 80, false)).join("\n").contains("Asked 2 questions"));
        let mut r = block(Kind::Result, "The user answered: \"Which colour?\"=\"Blue\", \"Sizes?\"=\"S, L\". Read the answers carefully");
        r.tool = t.tool.clone();
        r.input = t.input.clone();
        let out = texts(&block_lines(&r, 80, false)).join("\n");
        assert!(out.contains("Colour: Blue") && out.contains("Sizes?: S, L"), "{out}");
        assert!(!out.contains("Read the answers"), "{out}");
    }

    #[test]
    fn tool_headers() {
        let h = |name: &str, input: Value| texts(&block_lines(&tool_block(name, input), 80, false))[0].clone();
        assert_eq!(h("Bash", json!({"command": "ls -la"})), "● $ ls -la");
        assert_eq!(h("Read", json!({"file_path": "/a/b.rs", "offset": 10, "limit": 5})), "● Read /a/b.rs (lines 10-14)");
        assert_eq!(h("Grep", json!({"pattern": "fn main", "path": "src"})), "● Grep \"fn main\" in src");
        assert_eq!(h("Mystery", json!({"k": 1})), "● Mystery {\"k\":1}");
        let mut nested = tool_block("Read", json!({"file_path": "x"}));
        nested.parent = Some("t".into());
        assert_eq!(texts(&block_lines(&nested, 80, false)), ["  ⎿ Read x"]);
        let multi = texts(&block_lines(&tool_block("Bash", json!({"command": "a\nb\nc\nd\ne"})), 80, false));
        assert_eq!(multi, ["● $ a", "    b", "    c", "    … +2 lines  (ctrl-o to expand)"]);
    }

    #[test]
    fn users_errors_and_notes() {
        let u = block_lines(&block(Kind::User, "hello **there**"), 30, false);
        assert_eq!(texts(&u), ["> hello **there**"]);
        assert_eq!(u[0].row_bg, Some(COL_USER_BG));
        let mut q = block(Kind::User, "later");
        q.queued = true;
        let ql = block_lines(&q, 30, false);
        assert_eq!(ql[0].row_bg, None);
        assert_eq!(span_of(&ql, "later").styles, ITALIC);
        assert_eq!(texts(&block_lines(&block(Kind::Error, "boom"), 30, false)), ["✗ boom"]);
        assert_eq!(texts(&block_lines(&block(Kind::Sys, "✦ model → opus"), 30, false)), ["✦ model → opus"]);
    }

    #[test]
    fn no_row_is_wider_than_asked() {
        let long = "word ".repeat(60);
        let mut r = block(Kind::Result, &long);
        r.tool = Some("Bash".into());
        let blocks = [
            block(Kind::Assistant, &format!("{long}\n```rust\nfn x() {{ {long} }}\n```\n| a | b |\n|---|---|\n| {long} | {long} |")),
            tool_block("Edit", json!({"file_path": "a.rs", "old_string": long.clone(), "new_string": format!("{long}x")})),
            r,
        ];
        for w in [10, 23, 57, 120] {
            for b in &blocks {
                for l in block_lines(b, w, true) {
                    assert!(l.width() <= w, "width {w}: {:?}", l.text());
                }
            }
        }
    }

    #[test]
    fn the_edit_start_line_comes_from_the_file() {
        let dir = std::env::temp_dir().join(format!("crud-markup-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("x.rs");
        std::fs::write(&f, "one\ntwo\nthree\nfour\n").unwrap();
        let p = f.to_string_lossy().to_string();
        assert_eq!(edit_start_line(&json!({"file_path": p, "old_string": "three\nfour"})), Some(3));
        assert_eq!(edit_start_line(&json!({"file_path": p, "edits": [{"old_string": "two"}]})), Some(2));
        assert_eq!(edit_start_line(&json!({"file_path": p, "old_string": "five"})), None);
        assert_eq!(edit_start_line(&json!({"file_path": p, "old_string": ""})), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn shell_commands_tell_what_their_output_is() {
        let k = shell_kind("cd ~/Github/CodeName && grep -n \"fn its_lowest\" -A22 crates/lib/tests/struck.rs");
        assert_eq!((k.lang, k.numbered, k.only_code), (Some(Lang::Rust), true, true));
        let k = shell_kind("sed -n 140,180p src/ui.rs | cut -c1-200");
        assert_eq!((k.lang, k.numbered, k.only_code), (Some(Lang::Rust), false, true));
        // Other programs' output in there: only numbered lines are code.
        let k = shell_kind("sed -i 's/a/b/' x.rs && sed -n 140p x.rs && nice -n 19 cargo test; echo rc=$?");
        assert!(!k.only_code);
        let k = shell_kind("python3 - <<'EOF'\nimport re\nprint(open('a.rs').read())\nEOF");
        assert_eq!(k.lang, None);
        assert!(shell_kind("git diff HEAD~1 -- src/").diff);
        assert_eq!(heredoc("cd x && python3 - <<'EOF'"), Some(("EOF".to_string(), Lang::Python)));
        assert_eq!(heredoc("cat > src/a.rs <<EOF").map(|h| h.1), Some(Lang::Rust));
        assert_eq!(heredoc("grep x <<< \"$v\""), None);
        assert_eq!(path_num("src/a.rs:12:fn x() {"), Some(("src/a.rs", "12", "fn x() {")));
        assert_eq!(num_code("140-    let k = 1;"), Some(("140", "    let k = 1;")));
    }

    #[test]
    fn grep_output_gets_a_gutter_and_colours() {
        let mut t = Block::new(Kind::Result, "139:fn its_lowest() {\n140-    let k = 1;\n--\n200:}");
        t.tool = Some("Bash".into());
        t.input = Some(serde_json::json!({"command": "grep -n its_lowest -A1 tests/struck.rs"}));
        let lines = block_lines(&t, 80, true);
        let text = texts(&lines);
        assert_eq!(text[0], "  ⎿  139  fn its_lowest() {");
        assert_eq!(text[1], "     140      let k = 1;");
        // `fn` is a keyword: not the plain output colour.
        let fn_span = lines[0].spans.iter().find(|s| s.text.contains("fn")).unwrap();
        assert_ne!(fn_span.fg, FG_OUTPUT);
    }
}
