//! `/man`: a man page shown in the conversation as groff lays it out here, in a window the wheel
//! scrolls, its sections to jump to. Nothing goes to Claude; a host's tab reads it where it runs.

use std::sync::Mutex;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::desk::{self, Desk, Rect};
use crate::grid::{BOLD, ITALIC};
use crate::panel::Act;
use crate::pics::Band;

/// What `/man` asks (a host too): not offered to Claude, which has local_docs.
pub const TOOL: &str = "man_page";

/// The panel's rows at most: a long page scrolls inside them.
const ROWS: usize = 26;

/// A page as formatted, to show here or send from another computer.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Page {
    /// printf(3)
    pub title: String,
    /// The package and version it's from.
    pub from: String,
    /// groff's text, bold and italic as overstrikes.
    pub text: String,
}

/// A run of text in one style (crate::grid's BOLD, ITALIC).
type Run = (u8, String);

#[derive(Debug)]
pub struct Shown {
    pub page: Page,
    lines: Vec<Vec<Run>>,
    /// Its sections: heading, and the line it's on.
    heads: Vec<(String, usize)>,
    scrolls: Mutex<crate::bars::Scrolls>,
    /// A line's height when last drawn (logical pixels), for a jump to a section.
    line_h: Mutex<f32>,
    copied: Mutex<Option<(Instant, u8)>>,
}

/// A line of groff's with its overstrikes read: each character and its style.
fn styled(line: &str) -> Vec<(char, u8)> {
    let mut out: Vec<(char, u8)> = Vec::with_capacity(line.len());
    let mut back = false;
    for c in line.chars() {
        if c == '\u{8}' {
            back = true;
            continue;
        }
        match out.last_mut().filter(|_| back) {
            // x\bx bold, _\bx italic (_\b_: a bold underscore), _\bx\bx both.
            Some(last) if last.0 == c => last.1 |= BOLD,
            Some(last) if last.0 == '_' => *last = (c, last.1 | ITALIC),
            Some(last) if c == '_' => last.1 |= ITALIC,
            Some(last) => *last = (c, last.1),
            None => out.push((c, 0)),
        }
        back = false;
    }
    out
}

fn plain(l: &[(char, u8)]) -> String {
    l.iter().map(|c| c.0).collect()
}

impl Shown {
    pub fn new(page: Page) -> Shown {
        let mut raw: Vec<Vec<(char, u8)>> = page.text.lines().map(styled).collect();
        // groff's running header and footer ("PRINTF(3)  Library Functions Manual  PRINTF(3)").
        let running = |l: &[(char, u8)]| {
            let p = plain(l);
            !p.starts_with(' ') && p.contains('(') && p.split_whitespace().count() > 1
        };
        if raw.first().is_some_and(|l| running(l)) {
            raw.remove(0);
        }
        while raw.last().is_some_and(|l| plain(l).trim().is_empty()) {
            raw.pop();
        }
        if raw.last().is_some_and(|l| running(l)) {
            raw.pop();
        }
        let mut lines: Vec<Vec<Run>> = Vec::with_capacity(raw.len());
        let mut heads = Vec::new();
        for l in raw {
            let blank = l.iter().all(|c| c.0 == ' ');
            // One blank line between parts, none at the ends.
            if blank && lines.last().is_none_or(|p: &Vec<Run>| p.is_empty()) {
                continue;
            }
            if !blank && l.first().is_some_and(|c| c.0 != ' ') {
                heads.push((plain(&l).trim().to_string(), lines.len()));
            }
            let mut runs: Vec<Run> = Vec::new();
            for (c, st) in l {
                match runs.last_mut() {
                    Some(r) if r.0 == st => r.1.push(c),
                    _ => runs.push((st, c.to_string())),
                }
            }
            if blank {
                runs.clear();
            }
            lines.push(runs);
        }
        while lines.last().is_some_and(Vec::is_empty) {
            lines.pop();
        }
        Shown { page, lines, heads, scrolls: Default::default(), line_h: Mutex::new(0.0), copied: Mutex::new(None) }
    }

    /// The rows it keeps: its lines and header, up to ROWS.
    pub fn rows(&self) -> usize {
        (self.lines.len() + 5).min(ROWS)
    }

    /// Its text, as copied.
    fn text(&self) -> String {
        let mut t = String::new();
        for l in &self.lines {
            for r in l {
                t.push_str(&r.1);
            }
            t.push('\n');
        }
        t
    }
}

/// `/man`'s work, where the tab runs: `name` (printf, printf(3)) formatted `width` wide.
pub fn run(input: &Value, sandbox: Option<&[String]>) -> crate::panel::Done {
    let name = input["name"].as_str().unwrap_or("").trim();
    let cols = input["width"].as_u64().unwrap_or(80).clamp(40, 120) as u16;
    let shown = crate::docs::find_page(name).and_then(|(n, sec, path, _)| {
        let (path, text) = crate::docs::render(path, sandbox, cols, true)?;
        let from = crate::docs::owner(&path, sandbox).unwrap_or_default();
        Ok(Page { title: format!("{n}({sec})"), from, text })
    });
    match shown {
        Ok(page) => crate::panel::Done { text: page.title.clone(), is_error: false, panel: Some(crate::panel::Panel::Man(Shown::new(page))) },
        Err(e) => crate::panel::Done { text: e, is_error: true, panel: None },
    }
}

/// `/man`'s words as asked: a page (printf, printf(3)), or a section then the page (3 printf).
pub fn asked(arg: &str, width: i32) -> Option<Value> {
    let words: Vec<&str> = arg.split_whitespace().collect();
    let name = match words.as_slice() {
        [] => return None,
        [s, n] if s.chars().next().is_some_and(|c| c.is_ascii_digit()) => format!("{n}({s})"),
        _ => words.join(" "),
    };
    Some(serde_json::json!({"name": name, "width": width.clamp(40, 100)}))
}

/// A click: a section jumped to, or copied.
pub fn act(s: &Shown, a: Act) {
    match a {
        Act::Jump(k) => {
            if let Some(&(_, line)) = s.heads.get(k as usize) {
                let h = s.line_h.lock().map_or(0.0, |h| *h);
                if let Ok(mut v) = s.scrolls.lock() {
                    v.to(0, line as f32 * h);
                }
            }
        }
        Act::Copy(k) => {
            if let Ok(mut c) = s.copied.lock() {
                *c = Some((Instant::now(), k));
            }
        }
        _ => {}
    }
}

pub fn clip(s: &Shown) -> crate::copy::Clip {
    crate::copy::Clip::Text(s.text())
}

/// The wheel over its window: whether it moved.
pub fn scroll(s: &Shown, lines: f32) -> bool {
    s.scrolls.lock().is_ok_and(|mut v| v.wheel(0, lines))
}

pub fn draw(d: &mut Desk, band: &Band, s: &Shown, at: (f32, f32), cell: (f32, f32), mouse: (f32, f32), hits: &mut Vec<crate::panel::Hit>) {
    let (cw, ch) = cell;
    let x = at.0 + band.col as f32 * cw;
    let top = at.1 + band.row as f32 * ch;
    let full = band.cols as f32 * cw;
    let w = (full - d.u(10.0)).max(d.u(160.0));
    let bottom = top + band.rows as f32 * ch;
    for &(y0, y1) in &band.open {
        let clip = Rect::new(x - 2.0, at.1 + y0 as f32 * ch, full + 4.0, (y1 - y0) as f32 * ch);
        d.clip(Some(clip));
        let m = clip.contains(mouse.0, mouse.1).then_some(mouse);
        let mut hit = |r: Rect, act: Act| {
            let r = r.and(&clip);
            if r.w > 0.0 && r.h > 0.0 {
                hits.push(crate::panel::Hit { r, block: band.block, act });
            }
        };
        lay(d, s, Rect::new(x, top, w, bottom - top), cell, m, &mut hit);
        d.clip(None);
    }
}

fn lay(d: &mut Desk, s: &Shown, area: Rect, (cw, ch): (f32, f32), mouse: Option<(f32, f32)>, hit: &mut dyn FnMut(Rect, Act)) {
    let l = d.look;
    let x = area.x;
    let copied = s.copied.lock().ok().and_then(|c| *c);
    let off = s.scrolls.lock().map_or(0.0, |v| v.off(0, d.s));
    if let Ok(mut h) = s.line_h.lock() {
        *h = ch / d.s;
    }
    // Its title and where it's from; Copy.
    let y = area.y + d.u(2.0);
    let bx = crate::copy::buttons(d, area.r(), y, copied, mouse, false, hit) - d.u(12.0);
    let cy = y + d.u(15.0);
    let mut tx = x + d.u(4.0);
    tx += d.text(tx, cy, &s.page.title, desk::BODY, true, l.fg);
    if !s.page.from.is_empty() && bx - tx > d.u(60.0) {
        let from = d.fit(&format!(" · {}", s.page.from), desk::BODY, false, bx - tx);
        d.text(tx, cy, &from, desk::BODY, false, l.dim);
    }
    // The text's window, under its sections.
    let tabs_y = y + d.u(36.0);
    let tab_h = d.u(22.0);
    let body = Rect::new(x, tabs_y + tab_h + d.u(6.0), area.w, (area.b() - d.u(4.0) - (tabs_y + tab_h + d.u(6.0))).max(ch));
    let win = body.inset(cw, d.u(6.0));
    let full = s.lines.len() as f32 * ch;
    let first = (off / ch).floor() as usize;
    // The section at its top is lit; a click on one goes to it.
    let here = s.heads.iter().rposition(|h| h.1 <= first + 1).unwrap_or(0);
    let mut hx = x + d.u(2.0);
    for (k, (name, _)) in s.heads.iter().enumerate() {
        let tw = d.width(name, desk::SMALL, true) + d.u(18.0);
        if hx + tw > area.r() {
            break;
        }
        let q = Rect::new(hx, tabs_y, tw, tab_h);
        let (lit, hot) = (k == here, mouse.is_some_and(|(mx, my)| q.contains(mx, my)));
        if lit {
            d.fill(q, tab_h / 2.0, desk::mix(l.card, l.accent, if l.light { 0.14 } else { 0.22 }));
        } else if hot {
            d.fill(q, tab_h / 2.0, l.hover);
        }
        d.text(q.x + d.u(9.0), q.cy(), name, desk::SMALL, true, if lit || hot { l.fg } else { l.dim });
        hit(q, Act::Jump(k as u16));
        hx += tw + d.u(4.0);
    }
    d.frame(body, d.u(10.0), l.card, l.card_line);
    // Its lines in view, in the cell font: headings in the accent, bold as bold, italic softly
    // tinted.
    let mark = d.ops.len();
    let soft = desk::mix(l.fg, l.dim, 0.3);
    let tint = desk::mix(l.fg, l.accent, 0.55);
    let last = ((off + win.h) / ch).ceil() as usize + 1;
    for (i, line) in s.lines.iter().enumerate().take(last.min(s.lines.len())).skip(first) {
        let top = win.y - off + i as f32 * ch;
        let head = s.heads.iter().any(|h| h.1 == i);
        let mut col = 0usize;
        for (st, t) in line {
            let (c, st) = match (head, *st) {
                (true, _) => (l.accent, BOLD),
                (false, 0) => (soft, 0),
                (false, st) if st & ITALIC != 0 => (tint, st),
                (false, st) => (l.fg, st),
            };
            d.mono_st(win.x + col as f32 * cw, top, t, c, st);
            col += t.chars().map(|c| crate::grid::char_width(c).clamp(0, 2) as usize).sum::<usize>();
        }
    }
    crate::bars::window(d, mark, win, full, off, Vec::new(), 0, hit);
    if let Ok(mut v) = s.scrolls.lock() {
        v.room(0, full - win.h, d.s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overstrikes_are_bold_and_italic() {
        let st = |s: &str| styled(s).into_iter().map(|(c, st)| format!("{c}{st}")).collect::<String>();
        assert_eq!(st("N\u{8}NA\u{8}A x"), "N1A1 0x0");
        assert_eq!(st("_\u{8}f_\u{8}d"), "f2d2");
        assert_eq!(st("_\u{8}_l\u{8}l"), "_1l1", "a bold underscore");
        assert_eq!(st("_\u{8}x\u{8}x"), "x3");
    }

    #[test]
    fn a_page_without_its_running_lines_in_sections() {
        let text = "LS(1)        User Commands        LS(1)\n\nN\u{8}NA\u{8}AM\u{8}ME\u{8}E\n       ls - list\n\n\n\nD\u{8}DE\u{8}ES\u{8}SC\u{8}C\n       \u{2d}\u{8}\u{2d}a\u{8}a  all\n\nGNU coreutils 9.5     2024-03-01     LS(1)\n";
        let s = Shown::new(Page { title: "ls(1)".into(), from: String::new(), text: text.into() });
        assert_eq!(s.heads, vec![("NAME".to_string(), 0), ("DESC".to_string(), 3)]);
        assert_eq!(s.text(), "NAME\n       ls - list\n\nDESC\n       -a  all\n");
        assert_eq!(s.lines[4][1], (BOLD, "-a".to_string()));
        assert_eq!(s.rows(), 10);
    }

    #[test]
    fn man_words_name_a_page() {
        assert_eq!(asked("printf", 90), Some(serde_json::json!({"name": "printf", "width": 90})));
        assert_eq!(asked("3 printf", 300), Some(serde_json::json!({"name": "printf(3)", "width": 100})));
        assert_eq!(asked("systemd.unit", 10), Some(serde_json::json!({"name": "systemd.unit", "width": 40})));
        assert_eq!(asked("  ", 90), None);
    }
}
