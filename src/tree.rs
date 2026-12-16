//! show_tree: a hierarchy Claude would otherwise type with ├─ and └─ in a code block (a crate's
//! APIs by layer, a folder's layout, a plan's parts), drawn. Each node's name, then in a column
//! its siblings share its note and the names it holds as pills; guides from each node to its
//! children, each top node's in a hue of its own. A click on a node that holds others folds it;
//! the wheel scrolls a long tree; Copy gives it as the text tree it would have been, MD as a list.

use std::sync::Mutex;
use std::time::Instant;

use serde_json::Value;

use crate::bars::{HUES, PAD};
use crate::copy::{self, Clip};
use crate::desk::{self, Desk, Rect};
use crate::panel::{Act, Fit, Hit};
use crate::pics::Band;
use crate::report::{Status, clean, draw_line, marks_html, pitch, plain, tight, wrap};

pub const TOOL: &str = "mcp__crud__show_tree";
/// Nodes shown at most, and how deep.
const MOST_NODES: usize = 500;
const MOST_DEPTH: usize = 10;
/// A tree taller than this many lines scrolls in a window this tall.
const WINDOW_LINES: f32 = 28.0;
/// The most nodes a tree shows open to start with; a larger one starts folded to the deepest
/// level that fits (its top nodes, at least).
const OPEN_NODES: usize = 18;

pub fn definition() -> Value {
    serde_json::json!({
        "name": "show_tree",
        "description": "Show a hierarchy in a panel instead of drawing one with ├─ └─ in a code block: a project's or crate's APIs by layer, a folder's layout, a plan's parts, what calls what. Each node: text (its name), note (what it is or does, in a few words), names (the identifiers it holds, shown as pills), status, children. Text takes **bold** and `code`. You get a short summary back.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "title": {"type": "string"},
                "nodes": {
                    "type": "array",
                    "description": "The top nodes: strings, or {text, note, names, status, children}.",
                    "items": {"anyOf": [{"type": "string"}, {"type": "object", "properties": {
                        "text": {"type": "string"},
                        "note": {"type": "string"},
                        "names": {"type": "array", "items": {"type": "string"}},
                        "status": {"type": "string"},
                        "children": {"type": "array"}
                    }}]}
                }
            },
            "required": ["nodes"]
        }
    })
}

/// What Claude is told, and whether the call was wrong.
pub fn reply(input: &Value) -> (String, bool) {
    let t = Tree::new(input);
    if t.nodes.is_empty() {
        return ("Nothing to show: give nodes.".into(), true);
    }
    let n = t.nodes.len() + t.more;
    (format!("Shown to the user: the tree \"{}\" ({n} node{}). They read it in the conversation, so there's no need to repeat it.", t.title, if n == 1 { "" } else { "s" }), false)
}

/// The call's header: its title.
pub fn title(input: &Value) -> String {
    plain(input.get("title").and_then(Value::as_str).unwrap_or(""))
}

#[derive(Debug)]
struct Node {
    depth: usize,
    text: String,
    note: String,
    names: Vec<String>,
    status: Option<Status>,
    /// What it's under (none for a top node), whether it holds others, whether it's the last
    /// under what it's under, its top node's number (its hue).
    parent: Option<usize>,
    kids: bool,
    last: bool,
    top: usize,
}

#[derive(Debug, Default)]
struct View {
    folded: Vec<usize>,
    copied: Option<(Instant, u8)>,
    scrolls: crate::bars::Scrolls,
}

#[derive(Debug)]
pub struct Tree {
    /// What Claude sent (what's sent to another computer's window).
    pub spec: Value,
    title: String,
    nodes: Vec<Node>,
    /// Nodes past the most shown.
    more: usize,
    pub fit: Fit,
    view: Mutex<View>,
}

impl Tree {
    pub fn new(spec: &Value) -> Tree {
        let mut nodes = Vec::new();
        let (mut left, mut more) = (MOST_NODES, 0);
        add(spec.get("nodes"), 0, None, &mut nodes, &mut left, &mut more);
        let mut top = 0;
        for (k, n) in nodes.iter_mut().enumerate() {
            if n.depth == 0 && k > 0 {
                top += 1;
            }
            n.top = top;
        }
        let view = View { folded: first_folds(&nodes), ..View::default() };
        Tree { spec: spec.clone(), title: clean(spec.get("title").and_then(Value::as_str).unwrap_or("")), nodes, more, fit: Fit::default(), view: Mutex::new(view) }
    }

    /// Its rows before it's drawn (each node about a line and a half of the conversation's).
    pub fn guess(&self) -> usize {
        let folded = self.view.lock().map(|v| v.folded.clone()).unwrap_or_default();
        3 + (shown(&self.nodes, &folded).len() * 3 / 2).min((WINDOW_LINES * 1.6) as usize)
    }

    /// The nodes that hold others, each open to start with.
    fn starts(&self) -> Vec<(usize, bool)> {
        self.nodes.iter().enumerate().filter(|(_, n)| n.kids).map(|(k, _)| (k, true)).collect()
    }

    /// How many are under node `k`, however deep.
    fn under(&self, k: usize) -> usize {
        self.nodes[k + 1..].iter().take_while(|n| n.depth > self.nodes[k].depth).count()
    }
}

/// Nodes from `v` (strings, or {text, note, names, status, children}), at `depth`, into `out`.
fn add(v: Option<&Value>, depth: usize, parent: Option<usize>, out: &mut Vec<Node>, left: &mut usize, more: &mut usize) {
    let mut prev = None;
    for n in v.and_then(Value::as_array).into_iter().flatten() {
        let (text, note, names, status, kids) = match n {
            Value::String(t) => (clean(t), String::new(), Vec::new(), None, None),
            Value::Object(o) => {
                let s = |k: &str| clean(o.get(k).and_then(Value::as_str).unwrap_or(""));
                let names: Vec<String> = match o.get("names") {
                    Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(clean).filter(|s| !s.is_empty()).collect(),
                    Some(Value::String(s)) => s.split(',').map(clean).filter(|s| !s.is_empty()).collect(),
                    _ => Vec::new(),
                };
                let text = if o.contains_key("text") { s("text") } else { s("name") };
                (text, s("note"), names, Status::of(o.get("status")), o.get("children"))
            }
            _ => continue,
        };
        if text.is_empty() && note.is_empty() && names.is_empty() && kids.is_none_or(|k| k.as_array().is_none_or(Vec::is_empty)) {
            continue;
        }
        if *left == 0 {
            *more += 1 + count(kids);
            continue;
        }
        *left -= 1;
        let at = out.len();
        out.push(Node { depth, text, note, names, status, parent, kids: false, last: false, top: 0 });
        prev = Some(at);
        if depth + 1 < MOST_DEPTH {
            add(kids, depth + 1, Some(at), out, left, more);
        } else {
            *more += count(kids);
        }
        out[at].kids = out.len() > at + 1;
    }
    if let Some(p) = prev {
        out[p].last = true;
    }
}

fn count(v: Option<&Value>) -> usize {
    v.and_then(Value::as_array).into_iter().flatten().map(|n| 1 + count(n.get("children"))).sum()
}

// ----------------------------------------------------------------------------- the panel ---

/// A click on it: a node folds or opens, every one does, or a copy button says so a moment.
pub fn act(t: &Tree, a: Act) {
    let Ok(mut v) = t.view.lock() else { return };
    match a {
        Act::Copy(k) => v.copied = Some((Instant::now(), k)),
        Act::Fold(k) => crate::bars::flip(&mut v.folded, k as usize),
        Act::All => crate::bars::all(&t.starts(), &mut v.folded),
        _ => {}
    }
}

/// The wheel over a long one: whether it scrolled.
pub fn scroll(t: &Tree, lines: f32) -> bool {
    t.view.lock().is_ok_and(|mut v| v.scrolls.wheel(0, lines))
}

/// What a copy button puts on the clipboard: formatted (0), or Markdown (1).
pub fn clip(t: &Tree, k: u8) -> Clip {
    if k == 1 { Clip::Text(markdown(t)) } else { Clip::Rich { html: html(t), plain: text(t) } }
}

/// A node's line as text: its name, note and names.
fn said(n: &Node, md: bool) -> String {
    let mut s = if md && !n.text.is_empty() { format!("**{}**", plain(&n.text)) } else { plain(&n.text) };
    if !n.note.is_empty() {
        s.push_str(&format!("{}{}", if s.is_empty() { "" } else { " — " }, if md { n.note.clone() } else { plain(&n.note) }));
    }
    if !n.names.is_empty() {
        let names: Vec<String> = n.names.iter().map(|x| if md { format!("`{}`", plain(x)) } else { plain(x) }).collect();
        s.push_str(&format!("{}{}", if s.is_empty() { "" } else { ": " }, names.join(", ")));
    }
    if let Some(st) = n.status {
        s.push_str(&format!(" ({})", st.word().to_lowercase()));
    }
    s
}

/// As the text tree it would have been.
pub fn text(t: &Tree) -> String {
    let mut out = String::new();
    if !t.title.is_empty() {
        out.push_str(&format!("{}\n\n", plain(&t.title)));
    }
    for (k, n) in t.nodes.iter().enumerate() {
        if n.depth == 0 && k > 0 {
            out.push('\n');
        }
        // What's left of it: a line on for each node above it that has more after it.
        let mut lead = String::new();
        let mut a = n.parent;
        while let Some(p) = a {
            if t.nodes[p].depth > 0 {
                lead.insert_str(0, if t.nodes[p].last { "   " } else { "│  " });
            }
            a = t.nodes[p].parent;
        }
        if n.depth > 0 {
            lead.push_str(if n.last { "└─ " } else { "├─ " });
        }
        out.push_str(&format!("{lead}{}\n", said(n, false)));
    }
    if t.more > 0 {
        out.push_str(&format!("… {} more\n", t.more));
    }
    out
}

/// As a Markdown list.
fn markdown(t: &Tree) -> String {
    let mut out = String::new();
    if !t.title.is_empty() {
        out.push_str(&format!("**{}**\n\n", t.title));
    }
    for n in &t.nodes {
        out.push_str(&format!("{}- {}\n", "  ".repeat(n.depth), said(n, true)));
    }
    out
}

/// As HTML lists, styled inline.
fn html(t: &Tree) -> String {
    let font = copy::FONT;
    let mut h = String::from("<meta charset=\"utf-8\">");
    if !t.title.is_empty() {
        h.push_str(&format!("<p style=\"{font};font-size:16px;font-weight:600;margin:0 0 6px 0\">{}</p>", marks_html(&t.title)));
    }
    let mut depth = 0;
    h.push_str(&format!("<ul style=\"{font};margin:0;padding-left:20px\">"));
    for (k, n) in t.nodes.iter().enumerate() {
        if k > 0 {
            if n.depth > depth {
                h.push_str("<ul style=\"margin:0;padding-left:20px\">");
            } else {
                h.push_str("</li>");
                for _ in n.depth..depth {
                    h.push_str("</ul></li>");
                }
            }
        }
        depth = n.depth;
        let mut li = format!("<b>{}</b>", marks_html(&n.text));
        if !n.note.is_empty() {
            li.push_str(&format!(" — {}", marks_html(&n.note)));
        }
        if !n.names.is_empty() {
            li.push_str(&format!(": {}", n.names.iter().map(|x| marks_html(&format!("`{x}`"))).collect::<Vec<_>>().join(", ")));
        }
        h.push_str(&format!("<li>{li}"));
    }
    h.push_str("</li>");
    for _ in 0..depth {
        h.push_str("</ul></li>");
    }
    h.push_str("</ul>");
    h
}

/// Drawn over its band: the rows it needs (none if none of it is on screen).
pub fn draw(d: &mut Desk, band: &Band, t: &Tree, at: (f32, f32), cell: (f32, f32), mouse: (f32, f32), hits: &mut Vec<Hit>) -> Option<usize> {
    let (cw, ch) = cell;
    let x = at.0 + band.col as f32 * cw;
    let top = at.1 + band.row as f32 * ch;
    let full = band.cols as f32 * cw;
    let w = (full - d.u(10.0)).max(d.u(160.0));
    let mut h = None;
    for &(y0, y1) in &band.open {
        let clip = Rect::new(x - 2.0, at.1 + y0 as f32 * ch, full + 4.0, (y1 - y0) as f32 * ch);
        d.clip(Some(clip));
        let m = clip.contains(mouse.0, mouse.1).then_some(mouse);
        let mut hit = |r: Rect, act: Act| {
            let r = r.and(&clip);
            if r.w > 0.0 && r.h > 0.0 {
                hits.push(Hit { r, block: band.block, act });
            }
        };
        h = Some(lay(d, t, x, top, w, m, &mut hit));
        d.clip(None);
    }
    h.map(|h| (h / ch).ceil() as usize)
}

/// The tree drawn from (x, top), `w` wide: its height.
fn lay(d: &mut Desk, t: &Tree, x: f32, top: f32, w: f32, mouse: Option<(f32, f32)>, hit: &mut dyn FnMut(Rect, Act)) -> f32 {
    let l = d.look;
    let (copied, folded, off) = match t.view.lock() {
        Ok(v) => (v.copied, v.folded.clone(), v.scrolls.off(0, d.s)),
        Err(_) => (None, Vec::new(), 0.0),
    };
    // Its buttons at the right (its title is the call's own line).
    let y = top + d.u(2.0);
    let bh = d.u(30.0);
    let bx = copy::buttons(d, x + w, y, copied, mouse, true, hit);
    crate::bars::all_button(d, x + d.u(160.0), bx - d.u(8.0), y, &t.starts(), &folded, mouse, hit);
    let card_top = y + bh + d.u(8.0);
    let card_mark = d.ops.len();
    let pad = d.u(PAD);
    let (ix, iw) = (x + pad, w - 2.0 * pad);
    let bp = pitch(d, desk::BODY);
    let lp = tight(d);
    let (ind, m6, t18) = (d.u(22.0), d.u(6.0), d.u(18.0));
    let mark_x = |depth: usize| ix + depth as f32 * ind + m6;
    let text_x = |depth: usize| ix + depth as f32 * ind + t18;
    let shown = shown(&t.nodes, &folded);
    // Siblings' notes start in one column: after the widest of their names (as far as 38% across).
    let mut cols: std::collections::HashMap<Option<usize>, f32> = std::collections::HashMap::new();
    for &k in &shown {
        let n = &t.nodes[k];
        if n.note.is_empty() && n.names.is_empty() {
            continue;
        }
        let tw = d.width(&plain(&n.text), desk::BODY, n.kids || n.depth == 0);
        let e = cols.entry(n.parent).or_insert(0.0);
        *e = e.max(tw.min(iw * 0.38));
    }
    let win_top = card_top + d.u(8.0);
    let mark = d.ops.len();
    let mut inner: Vec<(Rect, Act)> = Vec::new();
    let mut y = win_top - off;
    for &k in &shown {
        let n = &t.nodes[k];
        let hue = HUES[n.top % HUES.len()];
        let guide = desk::mix(l.card, hue, if l.light { 0.38 } else { 0.45 });
        let tx = text_x(n.depth);
        let bold = n.kids || n.depth == 0;
        let label = if bold && !n.text.contains("**") && !n.text.is_empty() { format!("**{}**", n.text) } else { n.text.clone() };
        let right = !n.note.is_empty() || !n.names.is_empty();
        let col = cols.get(&n.parent).copied().unwrap_or(0.0);
        let (label_w, rx) = if right && !n.text.is_empty() {
            (col, tx + col + d.u(16.0))
        } else if right {
            (0.0, tx)
        } else {
            (ix + iw - tx, tx)
        };
        let label_lines = if n.text.is_empty() { Vec::new() } else { wrap(d, &label, desk::BODY, label_w.max(d.u(40.0))) };
        let rw = (ix + iw - rx).max(d.u(60.0));
        let mut right_lines: Vec<(crate::report::Line, u32)> = Vec::new();
        let soft = desk::mix(l.fg, l.dim, 0.35);
        if !n.note.is_empty() {
            right_lines.extend(wrap(d, &n.note, desk::BODY, rw).into_iter().map(|ln| (ln, soft)));
        }
        if !n.names.is_empty() {
            let pills = n.names.iter().map(|x| format!("`{}`", x.replace('`', "'"))).collect::<Vec<_>>().join(" ");
            right_lines.extend(wrap(d, &pills, desk::BODY, rw).into_iter().map(|ln| (ln, l.fg)));
        }
        let lines = label_lines.len().max(right_lines.len()).max(1);
        let rh = d.u(6.0) + bp + (lines - 1) as f32 * lp;
        let cy = y + d.u(3.0) + bp / 2.0;
        // A top node: washed in its hue.
        if n.depth == 0 {
            d.fill(Rect::new(ix - d.u(8.0), y + d.u(1.0), iw + d.u(16.0), rh - d.u(2.0)), d.u(7.0), desk::mix(l.card, hue, if l.light { 0.09 } else { 0.13 }));
        }
        // Folds with a click (lit under the pointer).
        if n.kids {
            let q = Rect::new(ix - d.u(6.0), y + d.u(1.0), iw + d.u(12.0), rh - d.u(2.0));
            if mouse.is_some_and(|(mx, my)| q.contains(mx, my) && my >= win_top) {
                d.fill(q, d.u(7.0), l.hover);
            }
            inner.push((q, Act::Fold(k.min(u16::MAX as usize) as u16)));
        }
        // Guides: down from what it's under to it, and on past it for those above with more to come.
        let th = d.u(1.0).max(1.0);
        if let Some(p) = n.parent {
            let gx = mark_x(t.nodes[p].depth).round();
            d.fill(Rect::new(gx, y, th, if n.last { cy - y } else { rh }), 0.0, guide);
            d.fill(Rect::new(gx, cy.round(), mark_x(n.depth) - gx - d.u(6.0), th), 0.0, guide);
            let mut a = t.nodes[p].parent.map(|_| p);
            while let Some(q) = a {
                if !t.nodes[q].last
                    && let Some(up) = t.nodes[q].parent
                {
                    d.fill(Rect::new(mark_x(t.nodes[up].depth).round(), y, th, rh), 0.0, guide);
                }
                a = t.nodes[q].parent.filter(|&up| t.nodes[up].parent.is_some());
            }
        }
        // Its mark: open or shut, a status, or a dot.
        let mx = mark_x(n.depth);
        let mc = desk::mix(hue, l.fg, 0.35);
        let open = n.kids && !folded.contains(&k);
        if n.kids && open {
            d.fill(Rect::new(mx.round(), cy + d.u(6.0), th, y + rh - cy - d.u(6.0)), 0.0, guide);
        }
        match n.status {
            Some(st) => crate::bars::badge(d, mx, cy, st.mark(), st.colour(&l), d.u(7.0), desk::SMALL),
            None if n.kids && open => d.chevron_down(mx, cy, mc),
            None if n.kids => {
                d.text(mx - d.u(3.5), cy, "›", desk::BIG, false, mc);
            }
            None => {
                let r = d.u(2.5).max(2.0);
                d.fill(Rect::new(mx - r, cy - r, 2.0 * r, 2.0 * r), r, guide);
            }
        }
        for (j, ln) in label_lines.iter().enumerate() {
            draw_line(d, tx, cy + j as f32 * lp, ln, desk::BODY, l.fg);
        }
        if n.kids && !open {
            let lw = label_lines.first().map_or(0.0, |ln| crate::report::line_w(d, ln, desk::BODY));
            let c = t.under(k);
            if !right {
                d.text(tx + lw + d.u(10.0), cy, &format!("{c}"), desk::SMALL, false, soft);
            }
        }
        for (j, (ln, c)) in right_lines.iter().enumerate() {
            draw_line(d, rx, cy + j as f32 * lp, ln, desk::BODY, *c);
        }
        y += rh;
    }
    if t.more > 0 {
        d.text(ix, y + d.u(3.0) + bp / 2.0, &format!("{} more not shown", t.more), desk::SMALL, false, l.dim);
        y += bp + d.u(6.0);
    }
    // Taller than its window: the wheel scrolls it.
    let full = y + off - win_top;
    let most = WINDOW_LINES * lp;
    let view = full.min(most);
    if full > most + 0.5 {
        crate::bars::window(d, mark, Rect::new(x, win_top, w, view), full, off, inner, 0, hit);
        if let Ok(mut v) = t.view.lock() {
            v.scrolls.room(0, full - view, d.s);
        }
    } else {
        for (q, a) in inner {
            hit(q, a);
        }
        if let Ok(mut v) = t.view.lock() {
            v.scrolls.room(0, 0.0, d.s);
        }
    }
    let bottom = win_top + view + d.u(8.0);
    crate::bars::under_card(d, card_mark, Rect::new(x, card_top, w, bottom - card_top));
    bottom + d.u(4.0) - top
}

/// What shows: the nodes not under a folded one.
fn shown(nodes: &[Node], folded: &[usize]) -> Vec<usize> {
    let mut shown = Vec::new();
    let mut hide: Option<usize> = None;
    for (k, n) in nodes.iter().enumerate() {
        if hide.is_some_and(|dp| n.depth > dp) {
            continue;
        }
        hide = (n.kids && folded.contains(&k)).then_some(n.depth);
        shown.push(k);
    }
    shown
}

/// A large tree's nodes folded to start with: those at the deepest level whose nodes (with all
/// above them) fit in OPEN_NODES, or the top ones.
fn first_folds(nodes: &[Node]) -> Vec<usize> {
    if nodes.len() <= OPEN_NODES {
        return Vec::new();
    }
    let deepest = nodes.iter().map(|n| n.depth).max().unwrap_or(0);
    let mut level = 0;
    while level < deepest && nodes.iter().filter(|n| n.depth <= level + 1).count() <= OPEN_NODES {
        level += 1;
    }
    nodes.iter().enumerate().filter(|(_, n)| n.kids && n.depth == level).map(|(k, _)| k).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desk::Look;

    fn sample() -> Value {
        serde_json::json!({"title": "CodeShift", "nodes": [
            {"text": "codename-jit", "note": "the frontend", "children": [
                {"text": "Compile", "names": ["compile", "compile_quick"]},
                {"text": "Switches", "note": "~75 variables", "children": ["one", {"text": "two", "status": "done"}]}
            ]},
            {"text": "regalloc2", "children": [{"text": "dsp/mod.rs", "note": "the spill model"}]},
            "lonely"
        ]})
    }

    #[test]
    fn a_tree_is_read_and_copied_as_text_and_markdown() {
        let t = Tree::new(&sample());
        let shape: Vec<(usize, bool, bool, usize)> = t.nodes.iter().map(|n| (n.depth, n.kids, n.last, n.top)).collect();
        assert_eq!(shape, [(0, true, false, 0), (1, false, false, 0), (1, true, true, 0), (2, false, false, 0), (2, false, true, 0), (0, true, false, 1), (1, false, true, 1), (0, false, true, 2)]);
        assert_eq!(t.under(0), 4);
        assert_eq!(
            text(&t),
            "CodeShift\n\ncodename-jit — the frontend\n├─ Compile: compile, compile_quick\n└─ Switches — ~75 variables\n   ├─ one\n   └─ two (done)\n\nregalloc2\n└─ dsp/mod.rs — the spill model\n\nlonely\n"
        );
        let md = markdown(&t);
        assert!(md.contains("  - **Compile**: `compile`, `compile_quick`\n") && md.contains("\n    - **two** (done)\n"), "{md}");
        let h = html(&t);
        assert_eq!(h.matches("<ul").count(), h.matches("</ul>").count(), "{h}");
        assert!(reply(&serde_json::json!({"nodes": []})).1);
        assert!(reply(&sample()).0.contains("(8 nodes)"));
    }

    #[test]
    fn a_node_folds_and_a_long_tree_scrolls_in_its_window() {
        let look = Look::new(&crate::theme::palette(&crate::theme::Appearance::default()));
        let height = |t: &Tree| {
            let mut f = desk::test_fonts();
            let mut d = Desk::new(&mut f, look, 1.0);
            let mut folds = 0;
            let mut wins = 0;
            let h = lay(&mut d, t, 0.0, 0.0, 900.0, None, &mut |_, a| match a {
                Act::Fold(_) => folds += 1,
                Act::Scroll(_) => wins += 1,
                _ => {}
            });
            (h, folds, wins)
        };
        let t = Tree::new(&sample());
        let (open, folds, wins) = height(&t);
        assert_eq!((folds, wins), (3, 0), "a fold for each node holding others, no window");
        act(&t, Act::Fold(0));
        let (shut, folds, _) = height(&t);
        assert!(shut < open && folds == 2, "{shut} < {open}");
        act(&t, Act::All);
        assert_eq!(height(&t).0, open, "all open again");
        act(&t, Act::All);
        assert!(height(&t).0 < shut, "all shut");
        act(&t, Act::All);
        assert!(!scroll(&t, -1.0), "a short one doesn't scroll");
        let long = Tree::new(&serde_json::json!({"nodes": [{"text": "a", "children": (0..80).map(|k| format!("leaf {k}")).collect::<Vec<_>>()}]}));
        assert_eq!(height(&long).2, 0, "a large tree starts folded");
        // Three parts of four with three each: the parts and theirs open, the rest folded.
        let leaves = |p: usize| (0..4).map(|q| serde_json::json!({"text": format!("{p}.{q}"), "children": ["x", "y", "z"]})).collect::<Vec<_>>();
        let wide = Tree::new(&serde_json::json!({"nodes": (0..3).map(|p| serde_json::json!({"text": p.to_string(), "children": leaves(p)})).collect::<Vec<_>>()}));
        let folded = wide.view.lock().unwrap().folded.clone();
        assert_eq!(shown(&wide.nodes, &folded).len(), 15, "{folded:?}");
        act(&long, Act::All);
        let (h1, _, wins) = height(&long);
        assert_eq!(wins, 1);
        assert!(scroll(&long, -3.0), "the wheel scrolls it");
        assert_eq!(height(&long).0, h1, "the same height scrolled");
    }
}
