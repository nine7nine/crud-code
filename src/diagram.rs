//! show_diagram: boxes and the links between them (a program's layers and what flows between
//! them, a network, services and who talks to whom), drawn instead of the box-and-arrow line work
//! Claude would type in a code block. Claude gives the structure: boxes (holding boxes, as groups),
//! each with a title, a note, rows of names and what they are, and tags; links with labels and
//! kinds. Crud-Code lays it out to the conversation's width, routes each link around the boxes at
//! right angles, and draws it on the conversation itself (no card behind it), in the reports'
//! hues: each top box and what's in it in a hue of its own, links in their kinds' colours with a
//! legend. Pointing at a box lights its links. Copy gives it as text.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::Value;

use crate::bars::HUES;
use crate::copy::{self, Clip};
use crate::desk::{self, Desk, Rect};
use crate::panel::{Act, Fit, Hit};
use crate::pics::Band;
use crate::report::{Status, clean, draw_line, line_w, plain, tight, wrap};

pub const TOOL: &str = "mcp__crud__show_diagram";
/// Boxes and links shown at most, and how deep boxes go in boxes.
const MOST_BOXES: usize = 150;
const MOST_LINKS: usize = 200;
const MOST_DEPTH: usize = 3;
/// Kinds' colours in turn (soft on the page): none of them red, that's for trouble.
const KIND_HUES: [u32; 9] = [desk::hue::BLUE, desk::hue::SAND, desk::hue::PINK, desk::hue::TEAL, desk::hue::VIOLET, desk::hue::GREEN, desk::hue::SKY, desk::hue::ORCHID, desk::hue::MINT];

pub fn definition() -> Value {
    serde_json::json!({
        "name": "show_diagram",
        "description": "Show boxes and the links between them in a panel, instead of drawing them with characters in a code block: a program's layers and what flows between them, a network, services and who talks to whom. Give the structure; Crud-Code lays it out, routes the links around the boxes and draws it. A box: id, title, note, rows (each [name, what it is] or a string), tags (shown as pills), status, dashed (optional or planned), boxes (the boxes inside it: a group), flow (row or column: how they're laid), row (top boxes with the same row sit side by side; otherwise each has a row of its own, in order). A link: from, to (box ids, or id#row for one of its rows, by number or name), label, kind, both (arrows both ways). kinds: name, label (for the legend), dashed. Text takes **bold** and `code`.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "title": {"type": "string"},
                "boxes": {"type": "array", "description": "The top boxes: strings, or {id, title, note, rows, tags, status, dashed, boxes, flow, row}.", "items": {"anyOf": [{"type": "string"}, {"type": "object", "properties": {
                    "id": {"type": "string"},
                    "title": {"type": "string"},
                    "note": {"type": "string"},
                    "rows": {"type": "array", "items": {"anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}]}},
                    "tags": {"type": "array", "items": {"type": "string"}},
                    "status": {"type": "string"},
                    "dashed": {"type": "boolean"},
                    "boxes": {"type": "array"},
                    "flow": {"type": "string", "enum": ["row", "column"]},
                    "row": {"type": ["integer", "string"]}
                }}]}},
                "links": {"type": "array", "items": {"type": "object", "properties": {
                    "from": {"type": "string"},
                    "to": {"type": "string"},
                    "label": {"type": "string"},
                    "kind": {"type": "string"},
                    "both": {"type": "boolean"}
                }, "required": ["from", "to"]}},
                "kinds": {"type": "array", "items": {"type": "object", "properties": {
                    "name": {"type": "string"},
                    "label": {"type": "string"},
                    "dashed": {"type": "boolean"}
                }, "required": ["name"]}}
            },
            "required": ["boxes"]
        }
    })
}

/// What Claude is told, and whether the call was wrong.
pub fn reply(input: &Value) -> (String, bool) {
    let g = Diagram::new(input, Arc::new(|| {}));
    if g.boxes.is_empty() {
        return ("Nothing to show: give boxes.".into(), true);
    }
    let n = |k: usize, one: &str| format!("{k} {one}{}", if k == 1 { "" } else { "s" });
    let mut s = format!(
        "Shown to the user: the diagram \"{}\" ({}, {}). They see it in the conversation, so there's no need to describe it again.",
        g.title,
        n(g.boxes.len(), "box").replace("boxs", "boxes"),
        n(g.links.len(), "link")
    );
    for p in &g.problems {
        s.push_str(&format!("\nLeft out: {p}"));
    }
    (s, false)
}

/// The call's header: its title.
pub fn title(input: &Value) -> String {
    plain(input.get("title").and_then(Value::as_str).unwrap_or(""))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Flow {
    Row,
    Column,
}

#[derive(Debug, Default)]
struct Node {
    id: String,
    title: String,
    note: String,
    /// Its rows: a name (maybe none) and what it is.
    rows: Vec<(String, String)>,
    tags: Vec<String>,
    status: Option<Status>,
    dashed: bool,
    /// The boxes in it.
    kids: Vec<usize>,
    depth: usize,
    flow: Option<Flow>,
    /// Top boxes: the row it shares with others.
    row: Option<String>,
    /// Its top box's number (its hue).
    top: usize,
}

#[derive(Debug)]
struct Link {
    from: usize,
    to: usize,
    /// The rows they're tied to, if they are.
    from_row: Option<usize>,
    to_row: Option<usize>,
    label: String,
    kind: Option<usize>,
    both: bool,
}

#[derive(Debug)]
struct Kind {
    name: String,
    label: String,
    dashed: bool,
}

#[derive(Debug, Default)]
struct View {
    copied: Option<(Instant, u8)>,
    /// What's drawn: the last diagram laid whole (or, before there's one, its boxes alone).
    shown: Option<Laid>,
    /// Laid for the width it's drawn at now, its links being routed on a worker.
    routing: Option<Box<Routing>>,
}

/// A diagram's boxes laid for a width, waiting on a worker for its links.
#[derive(Debug)]
struct Routing {
    laid: Laid,
    done: Arc<Mutex<Option<Routed>>>,
    stop: Arc<AtomicBool>,
}

/// Each link's points, and where its label goes.
type Routed = (Vec<Vec<(f32, f32)>>, Vec<Option<Rect>>);

/// What wakes the window (a worker's links are routed).
pub struct Wake(pub crate::engine::Waker);

impl std::fmt::Debug for Wake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Wake")
    }
}

#[derive(Debug)]
pub struct Diagram {
    /// What Claude sent (what's sent to another computer's window).
    pub spec: Value,
    title: String,
    boxes: Vec<Node>,
    tops: Vec<usize>,
    links: Vec<Link>,
    kinds: Vec<Kind>,
    /// What was left out, and why (told to Claude).
    problems: Vec<String>,
    pub fit: Fit,
    view: Mutex<View>,
    wake: Wake,
}

fn s(v: &Value, k: &str) -> String {
    clean(v.get(k).and_then(Value::as_str).unwrap_or(""))
}

impl Diagram {
    /// `wake`: called when its links, routed on a worker, are ready to draw.
    pub fn new(spec: &Value, wake: crate::engine::Waker) -> Diagram {
        let mut g = Diagram {
            spec: spec.clone(),
            title: s(spec, "title"),
            boxes: Vec::new(),
            tops: Vec::new(),
            links: Vec::new(),
            kinds: Vec::new(),
            problems: Vec::new(),
            fit: Fit::default(),
            view: Mutex::new(View::default()),
            wake: Wake(wake),
        };
        let mut more = 0;
        for v in spec.get("boxes").and_then(Value::as_array).into_iter().flatten() {
            if let Some(k) = g.add(v, 0, &mut more) {
                g.tops.push(k);
            }
        }
        for (t, &k) in g.tops.clone().iter().enumerate() {
            g.hue_under(k, t);
        }
        if more > 0 {
            g.problems.push(format!("{more} boxes past the {MOST_BOXES} shown (or deeper than {MOST_DEPTH})."));
        }
        for v in spec.get("kinds").and_then(Value::as_array).into_iter().flatten() {
            let name = if v.is_string() { clean(v.as_str().unwrap_or("")) } else { s(v, "name") };
            if !name.is_empty() && !g.kinds.iter().any(|k| k.name == name) {
                g.kinds.push(Kind { label: s(v, "label"), dashed: v.get("dashed").and_then(Value::as_bool).unwrap_or(false), name });
            }
        }
        let ids: HashMap<String, usize> = g.boxes.iter().enumerate().rev().flat_map(|(k, b)| [(b.id.to_lowercase(), k), (plain(&b.title).to_lowercase(), k)]).collect();
        for v in spec.get("links").and_then(Value::as_array).into_iter().flatten() {
            if g.links.len() >= MOST_LINKS {
                g.problems.push(format!("links past the {MOST_LINKS} shown."));
                break;
            }
            let (from, to) = (s(v, "from"), s(v, "to"));
            let end = |e: &str| -> Result<(usize, Option<usize>), String> {
                let find = |id: &str| ids.get(&id.trim().to_lowercase()).copied();
                if let Some(k) = find(e) {
                    return Ok((k, None));
                }
                let (id, row) = e.rsplit_once('#').ok_or_else(|| format!("no box {e}"))?;
                let k = find(id).ok_or_else(|| format!("no box {id}"))?;
                let rows = &g.boxes[k].rows;
                let r = row.trim();
                let at = r.parse::<usize>().ok().filter(|&n| n >= 1 && n <= rows.len()).map(|n| n - 1).or_else(|| {
                    let r = r.to_lowercase();
                    rows.iter().position(|(n, t)| plain(n).to_lowercase() == r || (n.is_empty() && plain(t).to_lowercase().starts_with(&r)))
                });
                at.map(|a| (k, Some(a))).ok_or_else(|| format!("{id} has no row {r}"))
            };
            match (end(&from), end(&to)) {
                (Ok((a, ar)), Ok((b, br))) if a != b || ar != br => {
                    let kind = v.get("kind").and_then(Value::as_str).map(clean).filter(|k| !k.is_empty()).map(|name| match g.kinds.iter().position(|k| k.name == name) {
                        Some(i) => i,
                        None => {
                            g.kinds.push(Kind { label: String::new(), dashed: false, name });
                            g.kinds.len() - 1
                        }
                    });
                    g.links.push(Link { from: a, to: b, from_row: ar, to_row: br, label: s(v, "label"), kind, both: v.get("both").and_then(Value::as_bool).unwrap_or(false) });
                }
                (Ok(_), Ok(_)) => g.problems.push(format!("the link {from} → {to} (a box to itself).")),
                (Err(e), _) | (_, Err(e)) => g.problems.push(format!("the link {from} → {to} ({e}).")),
            }
        }
        g
    }

    fn add(&mut self, v: &Value, depth: usize, more: &mut usize) -> Option<usize> {
        if self.boxes.len() >= MOST_BOXES || depth >= MOST_DEPTH {
            *more += 1;
            return None;
        }
        let mut n = Node { depth, ..Node::default() };
        match v {
            Value::String(t) => n.title = clean(t),
            Value::Object(_) => {
                n.title = s(v, "title");
                n.note = s(v, "note");
                n.id = s(v, "id");
                n.status = Status::of(v.get("status"));
                n.dashed = v.get("dashed").and_then(Value::as_bool).unwrap_or(false);
                n.flow = match v.get("flow").and_then(Value::as_str) {
                    Some("row") => Some(Flow::Row),
                    Some("column") => Some(Flow::Column),
                    _ => None,
                };
                n.row = match v.get("row") {
                    Some(Value::Number(x)) => Some(x.to_string()),
                    Some(Value::String(x)) if !x.trim().is_empty() => Some(x.trim().to_string()),
                    _ => None,
                };
                n.tags = v.get("tags").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(clean).filter(|t| !t.is_empty()).collect();
                for r in v.get("rows").and_then(Value::as_array).into_iter().flatten() {
                    match r {
                        Value::String(t) => n.rows.push((String::new(), clean(t))),
                        Value::Array(a) => {
                            let p = |i: usize| a.get(i).and_then(Value::as_str).map(clean).unwrap_or_default();
                            n.rows.push((p(0), a.iter().skip(1).filter_map(Value::as_str).map(clean).collect::<Vec<_>>().join(" ")));
                        }
                        Value::Object(_) => n.rows.push((s(r, "name"), s(r, "text"))),
                        _ => {}
                    }
                }
            }
            _ => return None,
        }
        if n.id.is_empty() {
            n.id = plain(&n.title);
        }
        let k = self.boxes.len();
        self.boxes.push(n);
        let kids: Vec<usize> = v.get("boxes").and_then(Value::as_array).into_iter().flatten().filter_map(|c| self.add(c, depth + 1, more)).collect();
        self.boxes[k].kids = kids;
        Some(k)
    }

    fn hue_under(&mut self, k: usize, t: usize) {
        self.boxes[k].top = t;
        for c in self.boxes[k].kids.clone() {
            self.hue_under(c, t);
        }
    }

    /// Its rows before it's drawn.
    pub fn guess(&self) -> usize {
        4 + (self.boxes.len() * 3).min(80)
    }

    /// Box `k` and every box in it.
    fn within(&self, k: usize, out: &mut Vec<usize>) {
        out.push(k);
        for &c in &self.boxes[k].kids {
            self.within(c, out);
        }
    }
}

pub fn act(g: &Diagram, a: Act) {
    if let (Act::Copy(k), Ok(mut v)) = (a, g.view.lock()) {
        v.copied = Some((Instant::now(), k));
    }
}

/// What its copy button puts on the clipboard: it as text.
pub fn clip(g: &Diagram) -> Clip {
    Clip::Text(text(g))
}

/// As text: each box under what it's in, then the links.
pub fn text(g: &Diagram) -> String {
    fn put(g: &Diagram, k: usize, out: &mut String) {
        let b = &g.boxes[k];
        let lead = "  ".repeat(b.depth);
        let mut line = format!("{lead}{}", plain(&b.title));
        if !b.note.is_empty() {
            line.push_str(&format!(" — {}", plain(&b.note)));
        }
        if b.dashed {
            line.push_str(" (dashed)");
        }
        out.push_str(&format!("{line}\n"));
        for (n, t) in &b.rows {
            let row = if n.is_empty() { plain(t) } else { format!("{}: {}", plain(n), plain(t)) };
            out.push_str(&format!("{lead}  · {row}\n"));
        }
        if !b.tags.is_empty() {
            out.push_str(&format!("{lead}  [{}]\n", b.tags.iter().map(|t| plain(t)).collect::<Vec<_>>().join(", ")));
        }
        for &c in &b.kids {
            put(g, c, out);
        }
    }
    let mut out = String::new();
    if !g.title.is_empty() {
        out.push_str(&format!("{}\n\n", plain(&g.title)));
    }
    for &k in &g.tops {
        put(g, k, &mut out);
    }
    if !g.links.is_empty() {
        out.push_str("\nLinks:\n");
        for l in &g.links {
            let end = |k: usize, r: Option<usize>| match r {
                Some(r) => format!("{} ({})", plain(&g.boxes[k].title), plain(&g.boxes[k].rows[r].0)),
                None => plain(&g.boxes[k].title),
            };
            let mut line = format!("  {} {} {}", end(l.from, l.from_row), if l.both { "↔" } else { "→" }, end(l.to, l.to_row));
            if !l.label.is_empty() {
                line.push_str(&format!(": {}", plain(&l.label)));
            }
            if let Some(k) = l.kind {
                line.push_str(&format!(" [{}]", g.kinds[k].name));
            }
            out.push_str(&format!("{line}\n"));
        }
    }
    out
}

// ------------------------------------------------------------------------------- layout ---

/// The layout at one width: every box's place, every link's way, the labels' places.
#[derive(Debug, Default, Clone)]
struct Laid {
    /// What it was laid for: the width, and a unit's pixels.
    key: (u32, u32),
    rects: Vec<Rect>,
    /// A group's header (title and note): its height.
    heads: Vec<(f32, f32)>,
    /// Each box's rows: their middles (y).
    rows: Vec<Vec<f32>>,
    /// Each link's points, from where it leaves to where it arrives.
    paths: Vec<Vec<(f32, f32)>>,
    labels: Vec<Option<Rect>>,
    h: f32,
}

/// Sizes, in units (× the desk's).
const MARGIN: f32 = 22.0;
const LANE: f32 = 16.0;
const GAP_X: f32 = 46.0;
const GAP_Y: f32 = 44.0;
const GAP_IN: f32 = 16.0;
const BOX_PAD: f32 = 12.0;
const GROUP_PAD: f32 = 14.0;
const MOST_WANT: f32 = 420.0;
const LEAST_W: f32 = 110.0;
/// How much narrower than it would like a box goes to share a line: past that, it starts the next.
const SNUG: f32 = 0.75;
/// The routing grid's cell.
const CELL: f32 = 6.0;

/// What's measured of a box at a width (and, given colours, drawn).
struct Paint {
    hue: u32,
    alpha: f32,
    /// Its edge: colour, how far in its border goes, its corners' radius, dashed.
    line: u32,
    inset: f32,
    rad: f32,
    dashed: bool,
    /// How tall it's drawn (as tall as the others in its line).
    h: f32,
}

/// A box's title band, `bh` from its top: a stronger tint of its hue than the box, a line under
/// it. A box that's only a title is all band.
fn band(d: &mut Desk, x: f32, y: f32, w: f32, bh: f32, p: &Paint) {
    let l = d.look;
    let c = desk::mix(l.bg, p.hue, if l.light { 0.17 } else { 0.27 });
    let i = p.inset;
    let rad = (p.rad - i).max(0.0);
    let whole = bh >= p.h - 0.5;
    let r = Rect::new(x + i, y + i, w - 2.0 * i, if whole { p.h - 2.0 * i } else { (bh - i).round() });
    d.fill_a(r, rad, c, p.alpha);
    if !whole {
        // Square below: only its top corners are the box's.
        d.fill_a(Rect::new(r.x, r.b() - rad, r.w, rad), 0.0, c, p.alpha);
        let t = d.u(1.0).max(1.0);
        segment(d, (r.x, r.b()), (r.r() - t, r.b()), t, p.dashed.then(|| (d.u(6.0), d.u(4.0))), p.line, p.alpha);
    }
}

/// A box without boxes in it, at (x, y), `w` wide: its height and its rows' middles (from its
/// top). Drawn if `paint` says how.
fn leaf(d: &mut Desk, b: &Node, x: f32, y: f32, w: f32, paint: Option<&Paint>) -> (f32, Vec<f32>) {
    let l = d.look;
    let (px, py) = (d.u(BOX_PAD), d.u(BOX_PAD) * 0.75);
    let iw = (w - 2.0 * px).max(d.u(30.0));
    let lp = tight(d);
    let soft = desk::mix(l.fg, l.dim, 0.3);
    let mut cy = y + py + lp / 2.0;
    let title = if b.title.contains("**") || b.title.is_empty() { b.title.clone() } else { format!("**{}**", b.title) };
    let tl = if title.is_empty() { Vec::new() } else { wrap(d, &title, desk::BODY, iw) };
    // The title on a band of its own, set off from what's under it.
    let more = !b.note.is_empty() || !b.rows.is_empty() || !b.tags.is_empty();
    let bh = py + tl.len() as f32 * lp + py;
    if let Some(p) = paint
        && !tl.is_empty()
    {
        band(d, x, y, w, if more { bh } else { p.h }, p);
    }
    for ln in &tl {
        if paint.is_some() {
            draw_line(d, x + px, cy, ln, desk::BODY, l.fg);
        }
        cy += lp;
    }
    if !tl.is_empty() && more {
        cy += py + py * 0.9;
    }
    if !b.note.is_empty() {
        for ln in wrap(d, &b.note, desk::BODY, iw) {
            if paint.is_some() {
                draw_line(d, x + px, cy, &ln, desk::BODY, soft);
            }
            cy += lp;
        }
    }
    // Rows: names in a column, what they are beside them (wrapping).
    let mut mids = Vec::new();
    if !b.rows.is_empty() {
        cy += d.u(3.0);
        let names = b.rows.iter().filter(|(n, _)| !n.is_empty()).map(|(n, _)| d.width(&plain(n), desk::BODY, false)).fold(0.0, f32::max).min(iw * 0.45);
        // A name with a word too long for its column (narrow): each name on a line of its
        // own, what it is under it, rather than the name cut short.
        let word = b.rows.iter().flat_map(|(n, _)| plain(n).split_whitespace().map(str::to_string).collect::<Vec<_>>()).map(|w| d.width(&w, desk::BODY, false)).fold(0.0, f32::max);
        let gap = if names > 0.0 { d.u(12.0) } else { 0.0 };
        // (Or a word of what they are too long for what's left beside them.)
        let said = b
            .rows
            .iter()
            .filter(|(n, _)| !n.is_empty())
            .flat_map(|(_, t)| plain(t).split_whitespace().map(str::to_string).collect::<Vec<_>>())
            .map(|w| d.width(&w, desk::BODY, false))
            .fold(0.0, f32::max);
        let stacked = word > names + 0.5 || said > iw - names - gap + 0.5;
        for (n, t) in &b.rows {
            let (nl, tx, tw, under) = if n.is_empty() {
                (Vec::new(), x + px, iw, 0)
            } else if stacked {
                let nl = wrap(d, n, desk::BODY, iw);
                let under = nl.len();
                (nl, x + px + d.u(12.0), iw - d.u(12.0), under)
            } else {
                (wrap(d, n, desk::BODY, names.max(d.u(30.0))), x + px + names + gap, (iw - names - gap).max(d.u(40.0)), 0)
            };
            let tl = if t.is_empty() { Vec::new() } else { wrap(d, t, desk::BODY, tw) };
            let lines = if stacked { under + tl.len() } else { nl.len().max(tl.len()) }.max(1);
            mids.push(cy - y);
            if paint.is_some() {
                for (j, ln) in nl.iter().enumerate() {
                    draw_line(d, x + px, cy + j as f32 * lp, ln, desk::BODY, l.fg);
                }
                for (j, ln) in tl.iter().enumerate() {
                    draw_line(d, tx, cy + (under + j) as f32 * lp, ln, desk::BODY, soft);
                }
            }
            cy += lines as f32 * lp + d.u(2.0);
        }
    }
    // Tags: pills, wrapping.
    if !b.tags.is_empty() {
        let ph = d.u(20.0);
        let mut tx = x + px;
        cy += d.u(5.0);
        let mut row_cy = cy - lp / 2.0 + ph / 2.0;
        for t in &b.tags {
            let tw = (d.width(&plain(t), desk::SMALL, true) + d.u(16.0)).min(iw);
            if tx > x + px && tx + tw > x + px + iw {
                tx = x + px;
                row_cy += ph + d.u(5.0);
            }
            if let Some(p) = paint {
                let r = Rect::new(tx.round(), (row_cy - ph / 2.0).round(), tw.round(), ph);
                d.fill_a(r, ph / 2.0, desk::mix(l.bg, p.hue, if l.light { 0.13 } else { 0.2 }), p.alpha);
                let label = d.fit(&plain(t), desk::SMALL, true, tw - d.u(16.0));
                d.text_a(r.x + d.u(8.0), row_cy, &label, desk::SMALL, true, desk::mix(p.hue, l.fg, if l.light { 0.2 } else { 0.45 }), p.alpha);
            }
            tx += tw + d.u(6.0);
        }
        cy = row_cy + ph / 2.0 + lp / 2.0;
    }
    (cy - lp / 2.0 + py - y, mids)
}

/// A group's header (its title and note), `w` wide: its height, and how far across its words go
/// (from its left). Drawn if `paint`.
fn head(d: &mut Desk, b: &Node, x: f32, y: f32, w: f32, paint: bool) -> (f32, f32) {
    let l = d.look;
    let p = d.u(GROUP_PAD);
    let iw = (w - 2.0 * p).max(d.u(30.0));
    let lp = tight(d);
    let mut cy = y + d.u(10.0) + lp / 2.0;
    let title = if b.title.contains("**") || b.title.is_empty() { b.title.clone() } else { format!("**{}**", b.title) };
    let mut most = 0.0f32;
    for ln in wrap(d, &title, desk::BODY, iw) {
        most = most.max(line_w(d, &ln, desk::BODY));
        if paint {
            draw_line(d, x + p, cy, &ln, desk::BODY, l.fg);
        }
        cy += lp;
    }
    if !b.note.is_empty() {
        let soft = desk::mix(l.fg, l.dim, 0.3);
        for ln in wrap(d, &b.note, desk::BODY, iw) {
            most = most.max(line_w(d, &ln, desk::BODY));
            if paint {
                draw_line(d, x + p, cy, &ln, desk::BODY, soft);
            }
            cy += lp;
        }
    }
    (cy - lp / 2.0 + d.u(8.0) - y, p + most + d.u(6.0))
}

/// How narrow a box can go, and how wide it would like to be.
fn want(d: &mut Desk, g: &Diagram, k: usize, flows: &[Flow]) -> (f32, f32) {
    let b = &g.boxes[k];
    if b.kids.is_empty() {
        let p = 2.0 * d.u(BOX_PAD);
        let one = |d: &mut Desk, t: &str, bold: bool| wrap(d, &if bold { format!("**{t}**") } else { t.to_string() }, desk::BODY, f32::MAX).first().map_or(0.0, |ln| line_w(d, ln, desk::BODY));
        let mut w = one(d, &b.title, !b.title.contains("**")).max(one(d, &b.note, false).min(d.u(320.0)));
        let names = b.rows.iter().filter(|(n, _)| !n.is_empty()).map(|(n, _)| d.width(&plain(n), desk::BODY, false)).fold(0.0, f32::max);
        for (n, t) in &b.rows {
            let tw = one(d, t, false).min(d.u(340.0));
            w = w.max(if n.is_empty() { tw } else { names + d.u(12.0) + tw });
        }
        let tags: f32 = b.tags.iter().map(|t| d.width(&plain(t), desk::SMALL, true) + d.u(22.0)).sum();
        w = w.max(tags.min(d.u(380.0)));
        let want = (w + p).clamp(d.u(LEAST_W), d.u(MOST_WANT));
        return (want.min(d.u(LEAST_W) + p), want);
    }
    let p = 2.0 * d.u(GROUP_PAD);
    let kids: Vec<(f32, f32)> = b.kids.iter().map(|&c| want(d, g, c, flows)).collect();
    let least = kids.iter().map(|c| c.0).fold(0.0, f32::max) + p;
    let subs = subtrees(g, &b.kids);
    let gaps: f32 = (1..subs.len()).map(|j| gap_between(d, g, &subs[j - 1], &subs[j], d.u(GAP_IN))).sum();
    let head = d.width(&plain(&b.title), desk::BODY, true) + p;
    let want = match flows[k] {
        Flow::Row => kids.iter().map(|c| c.1).sum::<f32>() + gaps + p,
        Flow::Column => kids.iter().map(|c| c.1).fold(0.0, f32::max) + p,
    };
    (least, want.max(head).max(least))
}

/// A line of boxes: its x offset, and each box with its width and the room before it.
type Line = (f32, Vec<(usize, f32, f32)>);

/// Items (with how narrow they go and how wide they'd be) in lines `room` wide, `gaps[i]` the
/// room between item i and the one before it: each line's items, their widths and the room before
/// each. An item shares a line only going at most a little narrower than it would like (not down
/// to its narrowest, cutting its words short while there's room below). A line's items share
/// what's over by how wide they'd be (stretching at most `stretch` times, the line then centred:
/// its x offset).
fn lines(items: &[(usize, f32, f32)], gaps: &[f32], room: f32, stretch: f32) -> Vec<Line> {
    let mut out: Vec<Vec<usize>> = Vec::new();
    let mut cur: Vec<usize> = Vec::new();
    let mut used = 0.0;
    for (i, it) in items.iter().enumerate() {
        let snug = it.1.max(it.2 * SNUG).min(room);
        if !cur.is_empty() && used + gaps[i] + snug > room {
            out.push(std::mem::take(&mut cur));
            used = 0.0;
        }
        used = if cur.is_empty() { snug } else { used + gaps[i] + snug };
        cur.push(i);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out.into_iter()
        .map(|line| {
            let before = |j: usize| if j == 0 { 0.0 } else { gaps[line[j]] };
            let between: f32 = (0..line.len()).map(before).sum();
            let wants: f32 = line.iter().map(|&i| items[i].2).sum();
            let f = ((room - between) / wants.max(1.0)).min(stretch);
            let mut ws: Vec<(usize, f32, f32)> = line
                .iter()
                .enumerate()
                .map(|(j, &i)| {
                    let (k, lo, hi) = items[i];
                    (k, (hi * f).max(lo).min(room), before(j))
                })
                .collect();
            // Wider than the room (each at its narrowest): shrink them alike.
            let total: f32 = ws.iter().map(|w| w.1).sum::<f32>() + between;
            if total > room + 0.5 {
                let f = (room - between).max(1.0) / (total - between).max(1.0);
                for w in &mut ws {
                    w.1 *= f;
                }
            }
            let total: f32 = ws.iter().map(|w| w.1).sum::<f32>() + between;
            (((room - total) / 2.0).max(0.0), ws)
        })
        .collect()
}

/// The boxes each of `kids` is and holds.
fn subtrees(g: &Diagram, kids: &[usize]) -> Vec<Vec<usize>> {
    kids.iter()
        .map(|&c| {
            let mut v = Vec::new();
            g.within(c, &mut v);
            v
        })
        .collect()
}

/// The room across between two boxes side by side (`a` and `b`: each and what's in it): `base`,
/// or as much as a labelled link between them needs, so its label sits between them rather than
/// on them.
fn gap_between(d: &mut Desk, g: &Diagram, a: &[usize], b: &[usize], base: f32) -> f32 {
    g.links
        .iter()
        .filter(|li| !li.label.is_empty() && (a.contains(&li.from) && b.contains(&li.to) || b.contains(&li.from) && a.contains(&li.to)))
        .map(|li| d.width(&plain(&li.label), desk::SMALL, true) + d.u(16.0) + d.u(36.0))
        .fold(base, f32::max)
}

/// The room down between group `k`'s lines of boxes: more where a labelled link joins two of
/// them, so its label sits between them rather than on them.
fn down_gap(d: &mut Desk, g: &Diagram, k: usize) -> f32 {
    let gap = d.u(GAP_IN);
    let subs = subtrees(g, &g.boxes[k].kids);
    let kid_of = |b: usize| subs.iter().position(|s| s.contains(&b));
    let joined = g.links.iter().any(|li| !li.label.is_empty() && matches!((kid_of(li.from), kid_of(li.to)), (Some(a), Some(z)) if a != z));
    if joined { gap + tight(d) + d.u(8.0) } else { gap }
}

/// Box `k` placed at (x, y), `w` wide, at least `least` tall (its boxes placed in it): its height.
#[allow(clippy::too_many_arguments)]
fn place(d: &mut Desk, g: &Diagram, k: usize, x: f32, y: f32, w: f32, least: f32, flows: &[Flow], wants: &[(f32, f32)], laid: &mut Laid) -> f32 {
    let b = &g.boxes[k];
    if b.kids.is_empty() {
        let (h, mids) = leaf(d, b, x, y, w, None);
        let h = h.max(least);
        laid.rects[k] = Rect::new(x, y, w, h);
        laid.rows[k] = mids.into_iter().map(|m| y + m).collect();
        return h;
    }
    let p = d.u(GROUP_PAD);
    let (hh, hw) = head(d, b, x, y, w, false);
    laid.heads[k] = (hh, hw);
    let (ix, iw) = (x + p, w - 2.0 * p);
    let down = down_gap(d, g, k);
    let mut cy = y + hh;
    match flows[k] {
        Flow::Column => {
            for (j, &c) in b.kids.iter().enumerate() {
                if j > 0 {
                    cy += down;
                }
                cy += place(d, g, c, ix, cy, iw, 0.0, flows, wants, laid);
            }
        }
        Flow::Row => {
            let items: Vec<(usize, f32, f32)> = b.kids.iter().map(|&c| (c, wants[c].0, wants[c].1)).collect();
            let subs = subtrees(g, &b.kids);
            let gaps: Vec<f32> = (0..subs.len()).map(|j| if j == 0 { 0.0 } else { gap_between(d, g, &subs[j - 1], &subs[j], d.u(GAP_IN)).min(iw / 3.0) }).collect();
            for (j, (off, line)) in lines(&items, &gaps, iw, f32::MAX).into_iter().enumerate() {
                if j > 0 {
                    cy += down;
                }
                let lh = line.iter().map(|&(c, cw, _)| place(d, g, c, ix, cy, cw, 0.0, flows, wants, laid)).fold(0.0, f32::max);
                let mut cx = ix + off;
                for (c, cw, gap) in line {
                    cx += gap;
                    place(d, g, c, cx, cy, cw, lh, flows, wants, laid);
                    cx += cw;
                }
                cy += lh;
            }
        }
    }
    let h = (cy + p - y).max(least);
    laid.rects[k] = Rect::new(x, y, w, h);
    h
}

/// The whole diagram laid `w` wide: boxes in their rows, links routed, labels placed.
fn layout(d: &mut Desk, g: &Diagram, w: f32) -> Laid {
    let n = g.boxes.len();
    let mut laid = Laid { rects: vec![Rect::new(0.0, 0.0, 0.0, 0.0); n], heads: vec![(0.0, 0.0); n], rows: vec![Vec::new(); n], ..Laid::default() };
    let m = d.u(MARGIN);
    // Across, a lane each side for links going round (what isn't used goes, below).
    let mx = d.u(LANE);
    let room = (w - 2.0 * mx).max(d.u(120.0));
    let gx = d.u(GAP_X);
    let labelled = g.links.iter().any(|l| !l.label.is_empty());
    let gy = d.u(GAP_Y) + if labelled { tight(d) } else { 0.0 };
    // The top boxes' rows: those named alike side by side, the rest each on its own.
    let mut rows: Vec<(Option<&str>, Vec<usize>)> = Vec::new();
    for &k in &g.tops {
        match g.boxes[k].row.as_deref() {
            Some(r) => match rows.iter_mut().find(|(n, _)| *n == Some(r)) {
                Some((_, v)) => v.push(k),
                None => rows.push((Some(r), vec![k])),
            },
            None => rows.push((None, vec![k])),
        }
    }
    // How each group lays its boxes: as said, else a top one alone in its row across, one beside
    // others down, one in a box across.
    let mut flows = vec![Flow::Row; n];
    for (k, b) in g.boxes.iter().enumerate() {
        flows[k] = b.flow.unwrap_or(if b.depth == 0 && rows.iter().any(|(_, v)| v.len() > 1 && v.contains(&k)) { Flow::Column } else { Flow::Row });
    }
    let mut wants = vec![(0.0, 0.0); n];
    for k in (0..n).rev() {
        wants[k] = want(d, g, k, &flows);
    }
    let mut y = m;
    for (j, (_, row)) in rows.iter().enumerate() {
        let items: Vec<(usize, f32, f32)> = row.iter().map(|&k| (k, wants[k].0, wants[k].1)).collect();
        // Top boxes side by side that a labelled link joins: as far apart as the label needs.
        let subs = subtrees(g, row);
        let gaps: Vec<f32> = (0..subs.len()).map(|j| if j == 0 { 0.0 } else { gap_between(d, g, &subs[j - 1], &subs[j], gx).min(room / 3.0) }).collect();
        // Groups fill the width; boxes alone take up to half as much again as they'd like.
        let groups = row.iter().any(|&k| !g.boxes[k].kids.is_empty());
        for (i, (off, line)) in lines(&items, &gaps, room, if groups { f32::MAX } else { 1.5 }).into_iter().enumerate() {
            if j + i > 0 {
                y += gy;
            }
            let lh = line.iter().map(|&(k, cw, _)| place(d, g, k, mx, y, cw, 0.0, &flows, &wants, &mut laid)).fold(0.0, f32::max);
            let mut cx = mx + off;
            for (k, cw, gap) in line {
                cx += gap;
                place(d, g, k, cx, y, cw, lh, &flows, &wants, &mut laid);
                cx += cw;
            }
            y += lh;
        }
    }
    laid.h = y + m;
    // Flush left, as the panels are, keeping a lane for links going round: rows narrower than
    // the width were centred in it.
    let left = laid.rects.iter().map(|r| r.x).fold(f32::MAX, f32::min);
    let s = (left - mx).floor();
    if s.is_finite() && s > 0.0 {
        laid.rects.iter_mut().for_each(|r| r.x -= s);
    }
    laid.paths = vec![Vec::new(); g.links.len()];
    laid.labels = vec![None; g.links.len()];
    laid
}

/// A link, for routing: from, to, from's row, to's row, its label's width (0: none) and its
/// width on two lines (0: it can't be split).
type RouteLink = (usize, usize, Option<usize>, Option<usize>, f32, f32);

/// What routing needs, its own (it's done on a worker): the boxes as laid, the links and their
/// labels' widths, the desk's scale (for its units), and whether it's still wanted.
struct RouteIn {
    scale: f32,
    w: f32,
    h: f32,
    rects: Vec<Rect>,
    heads: Vec<(f32, f32)>,
    rows: Vec<Vec<f32>>,
    leaf: Vec<bool>,
    links: Vec<RouteLink>,
    stop: Arc<AtomicBool>,
}

impl RouteIn {
    fn new(d: &mut Desk, g: &Diagram, laid: &Laid, w: f32, stop: Arc<AtomicBool>) -> RouteIn {
        let links = g
            .links
            .iter()
            .map(|l| {
                let said = plain(&l.label);
                let lw = if said.is_empty() { 0.0 } else { d.width(&said, desk::SMALL, true) + d.u(16.0) };
                let two = split_label(&said).map_or(0.0, |(a, b)| d.width(a, desk::SMALL, true).max(d.width(b, desk::SMALL, true)) + d.u(16.0));
                (l.from, l.to, l.from_row, l.to_row, lw, two)
            })
            .collect();
        RouteIn { scale: d.s, w, h: laid.h, rects: laid.rects.clone(), heads: laid.heads.clone(), rows: laid.rows.clone(), leaf: g.boxes.iter().map(|b| b.kids.is_empty()).collect(), links, stop }
    }

    /// As the desk's `u`.
    fn u(&self, v: f32) -> f32 {
        (v * self.scale).round()
    }
}

// ------------------------------------------------------------------------------ routing ---

/// The routing grid over the diagram: which cells are in boxes, what each costs to pass, how
/// links already use it (along, across).
struct Grid {
    c: f32,
    nx: usize,
    ny: usize,
    blocked: Vec<bool>,
    extra: Vec<u32>,
    used: Vec<[u8; 2]>,
    /// The searches' scratch, per (cell, way): cheapest cost, where from, which search set it.
    best: Vec<u32>,
    prev: Vec<u32>,
    stamp: Vec<u32>,
    stamp_now: u32,
    /// The search's end ports, per cell: its way out of its box and what ending there costs.
    end_stamp: Vec<u32>,
    end_dir: Vec<u8>,
    end_cost: Vec<u32>,
    /// States looked at so far, by all its searches.
    spent: usize,
}

/// How much the search's guess of what's left counts (above 1: fast, nearly the cheapest), and
/// how many states it looks at before trying again pulled harder toward the goal.
const GUESS: u32 = 2;
const GUESS_HARD: u32 = 6;
const BUDGET: usize = 20_000;
/// States looked at for all of a diagram's links, past which each gets only a quick look (an
/// elbow if that finds nothing): a few hundred milliseconds at most, however big it is.
const ALL_BUDGET: usize = 1_500_000;

/// How far round the two boxes (cells) a link's way is looked for first.
const ROOM_AROUND: i32 = 16;

/// Costs (× 4): a step, a turn, running along another link, crossing one.
const STEP: u32 = 4;
const TURN: u32 = 22;
const ALONG: u32 = 8;
const ACROSS: u32 = 6;
const NEAR: u32 = 3;
const ON_EDGE: u32 = 8;

/// Directions: right, down, left, up.
const DIRS: [(i32, i32); 4] = [(1, 0), (0, 1), (-1, 0), (0, -1)];

impl Grid {
    fn new(r: &RouteIn) -> Grid {
        let c = r.u(CELL).max(3.0);
        let (nx, ny) = ((r.w / c).ceil() as usize + 1, (r.h / c).ceil() as usize + 1);
        let n = nx * ny;
        let mut grid = Grid {
            c,
            nx,
            ny,
            blocked: vec![false; n],
            extra: vec![0; n],
            used: vec![[0, 0]; n],
            best: vec![0; n * 4],
            prev: vec![0; n * 4],
            stamp: vec![0; n * 4],
            stamp_now: 0,
            end_stamp: vec![0; n],
            end_dir: vec![0; n],
            end_cost: vec![0; n],
            spent: 0,
        };
        let pad = c * 0.75;
        for (k, &leaf) in r.leaf.iter().enumerate() {
            let (heads, r) = (&r.heads, r.rects[k]);
            if leaf {
                grid.mark(Rect::new(r.x - pad, r.y - pad, r.w + 2.0 * pad, r.h + 2.0 * pad), |gr, i| gr.blocked[i] = true);
            } else {
                // A group: its header is in the way; its edges cost a little to run along.
                // (Only where its words are: a link can pass beside them.)
                let (hh, hw) = heads[k];
                grid.mark(Rect::new(r.x, r.y, hw.min(r.w), hh), |gr, i| gr.blocked[i] = true);
                let e = c * 0.6;
                for edge in [
                    Rect::new(r.x - e, r.y - e, r.w + 2.0 * e, 2.0 * e),
                    Rect::new(r.x - e, r.b() - e, r.w + 2.0 * e, 2.0 * e),
                    Rect::new(r.x - e, r.y - e, 2.0 * e, r.h + 2.0 * e),
                    Rect::new(r.r() - e, r.y - e, 2.0 * e, r.h + 2.0 * e),
                ] {
                    grid.mark(edge, |gr, i| gr.extra[i] += ON_EDGE);
                }
            }
        }
        // Next to a box: a little dearer (links keep to the middle of the ways between).
        let near: Vec<usize> = (0..nx * ny)
            .filter(|&i| {
                let (x, y) = ((i % nx) as i32, (i / nx) as i32);
                !grid.blocked[i] && DIRS.iter().any(|&(dx, dy)| grid.at(x + dx, y + dy).is_some_and(|j| grid.blocked[j]))
            })
            .collect();
        for i in near {
            grid.extra[i] += NEAR;
        }
        grid
    }

    fn at(&self, x: i32, y: i32) -> Option<usize> {
        (x >= 0 && y >= 0 && (x as usize) < self.nx && (y as usize) < self.ny).then(|| y as usize * self.nx + x as usize)
    }

    fn cell(&self, x: f32, y: f32) -> (i32, i32) {
        ((x / self.c).floor() as i32, (y / self.c).floor() as i32)
    }

    fn mid(&self, i: usize) -> (f32, f32) {
        (((i % self.nx) as f32 + 0.5) * self.c, ((i / self.nx) as f32 + 0.5) * self.c)
    }

    /// Every cell whose middle is in `r`.
    fn mark(&mut self, r: Rect, f: impl Fn(&mut Grid, usize)) {
        let (x0, y0) = self.cell(r.x + self.c / 2.0, r.y + self.c / 2.0);
        let (x1, y1) = self.cell(r.r() - self.c / 2.0, r.b() - self.c / 2.0);
        for y in y0.max(0)..=y1 {
            for x in x0.max(0)..=x1 {
                if let Some(i) = self.at(x, y) {
                    f(self, i);
                }
            }
        }
    }

    /// Where a link can leave (or reach) box `r`: the free cells just outside it, each with the
    /// way away from it and what starting there costs (its side facing `toward`, its middle,
    /// cheapest). Tied to a row: beside that row only.
    fn ports(&self, r: Rect, row: Option<f32>, toward: (f32, f32)) -> Vec<(usize, usize, u32)> {
        let off = self.c * 0.75 + self.c / 2.0;
        let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        let (dx, dy) = (toward.0 - cx, toward.1 - cy);
        let len = (dx * dx + dy * dy).sqrt().max(1.0);
        let side = |nx: f32, ny: f32| ((1.0 - (nx * dx + ny * dy) / len) * 20.0) as u32;
        let mut out = Vec::new();
        let mut push = |x: f32, y: f32, dir: usize, cost: u32| {
            let (gx, gy) = self.cell(x, y);
            if let Some(i) = self.at(gx, gy)
                && !self.blocked[i]
            {
                out.push((i, dir, cost));
            }
        };
        if let Some(ry) = row {
            push(r.r() + off, ry, 0, side(1.0, 0.0));
            push(r.x - off, ry, 2, side(-1.0, 0.0));
            return out;
        }
        let inset = (self.c * 1.5).min(r.w / 2.0);
        let mut x = r.x + inset;
        while x <= r.r() - inset + 0.1 {
            let mid = ((x - cx).abs() / self.c / 3.0) as u32;
            push(x, r.y - off, 3, side(0.0, -1.0) + mid);
            push(x, r.b() + off, 1, side(0.0, 1.0) + mid);
            x += self.c;
        }
        let inset = (self.c * 1.5).min(r.h / 2.0);
        let mut y = r.y + inset;
        while y <= r.b() - inset + 0.1 {
            let mid = ((y - cy).abs() / self.c / 3.0) as u32;
            push(r.x - off, y, 2, side(-1.0, 0.0) + mid);
            push(r.r() + off, y, 0, side(1.0, 0.0) + mid);
            y += self.c;
        }
        out
    }

    /// The cheapest way from a start port to an end one (turns, running along other links and
    /// hugging boxes cost): its cells, with the first and last ports' ways out of their boxes.
    /// Looked for near the two boxes first (where nearly every way is), then anywhere.
    fn way(&mut self, starts: &[(usize, usize, u32)], ends: &[(usize, usize, u32)], goal: Rect) -> Option<(Vec<usize>, usize, usize)> {
        let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        for &(i, _, _) in starts.iter().chain(ends) {
            let (x, y) = ((i % self.nx) as i32, (i / self.nx) as i32);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
        }
        let all = (0, 0, self.nx as i32 - 1, self.ny as i32 - 1);
        let near = (x0 - ROOM_AROUND, y0 - ROOM_AROUND, x1 + ROOM_AROUND, y1 + ROOM_AROUND);
        let near = (near.0.max(0), near.1.max(0), near.2.min(all.2), near.3.min(all.3));
        // Then, past its budget (corridors full, the way round long), pulled harder toward the
        // goal: a fair way soon rather than the best one late.
        let cells = |w: (i32, i32, i32, i32)| ((w.2 - w.0 + 1) * (w.3 - w.1 + 1)) as usize;
        // The whole diagram's budget spent (a big one, its ways crowded): a quick look only.
        if self.spent > ALL_BUDGET {
            return self.search(starts, ends, goal, near, GUESS_HARD, BUDGET / 4);
        }
        // Last, anywhere, unhurried (its guess not pulled: no cell looked at twice the same way),
        // as long as it takes to look at every cell each way: a long way round is still a way,
        // an elbow straight through boxes isn't.
        self.search(starts, ends, goal, near, GUESS, BUDGET.min(cells(near) * 6))
            .or_else(|| self.search(starts, ends, goal, near, GUESS_HARD, cells(near) * 2))
            .or_else(|| self.search(starts, ends, goal, all, 1, cells(all) * 4))
    }

    /// A* over (cell, way going) within `win` (cells, both ends in it), its guess weighted
    /// toward the goal: a way that's nearly the cheapest, found fast.
    #[allow(clippy::too_many_arguments)]
    fn search(&mut self, starts: &[(usize, usize, u32)], ends: &[(usize, usize, u32)], goal: Rect, win: (i32, i32, i32, i32), guess: u32, budget: usize) -> Option<(Vec<usize>, usize, usize)> {
        // This search's marks (the scratch is the grid's, kept between links).
        self.stamp_now = self.stamp_now.wrapping_add(1);
        if self.stamp_now == 0 {
            self.stamp.fill(0);
            self.end_stamp.fill(0);
            self.stamp_now = 1;
        }
        let now = self.stamp_now;
        for &(i, dir, cost) in ends {
            if self.end_stamp[i] != now || cost < self.end_cost[i] {
                (self.end_stamp[i], self.end_dir[i], self.end_cost[i]) = (now, dir as u8, cost);
            }
        }
        let (c, nx) = (self.c, self.nx);
        let h = |i: usize| -> u32 {
            let (x, y) = (((i % nx) as f32 + 0.5) * c, ((i / nx) as f32 + 0.5) * c);
            let dx = (goal.x - x).max(x - goal.r()).max(0.0);
            let dy = (goal.y - y).max(y - goal.b()).max(0.0);
            (((dx + dy) / c).max(1.0) as u32 - 1) * STEP * guess
        };
        // The queue: (cost so far + guess) above the state, smallest first.
        let key = |f: u32, s: usize| Reverse(((f as u64) << 32) | s as u64);
        let mut heap = BinaryHeap::new();
        for &(i, dir, cost) in starts {
            let s = i * 4 + dir;
            if self.stamp[s] != now || cost < self.best[s] {
                (self.stamp[s], self.best[s], self.prev[s]) = (now, cost, u32::MAX);
                heap.push(key(cost + h(i), s));
            }
        }
        let mut popped = 0usize;
        while let Some(Reverse(k)) = heap.pop() {
            let s = (k & 0xffff_ffff) as usize;
            let (i, dir) = (s / 4, s % 4);
            let cost = self.best[s];
            // (Queued again since, cheaper: this one's stale.)
            if (k >> 32) as u32 != cost + h(i) {
                continue;
            }
            popped += 1;
            self.spent += 1;
            if popped > budget {
                return None;
            }
            // Reached only going into the box (against its port's way out): an arrowhead
            // on a line that comes in sideways reads as a broken corner.
            if self.end_stamp[i] == now && dir == (self.end_dir[i] as usize + 2) % 4 {
                let mut cells = vec![i];
                let mut at = s;
                while self.prev[at] != u32::MAX {
                    at = self.prev[at] as usize;
                    cells.push(at / 4);
                }
                cells.reverse();
                let first = starts.iter().find(|p| p.0 == cells[0]).map_or(dir, |p| p.1);
                return Some((cells, first, self.end_dir[i] as usize));
            }
            let (x, y) = ((i % self.nx) as i32, (i / self.nx) as i32);
            // A start port is left straight out, so its dot isn't on a corner.
            let leaving = self.prev[s] == u32::MAX;
            for (nd, &(dx, dy)) in DIRS.iter().enumerate() {
                if nd == (dir + 2) % 4 || (leaving && nd != dir) {
                    continue;
                }
                let (jx, jy) = (x + dx, y + dy);
                if jx < win.0 || jy < win.1 || jx > win.2 || jy > win.3 {
                    continue;
                }
                let j = jy as usize * self.nx + jx as usize;
                if self.blocked[j] {
                    continue;
                }
                let axis = nd % 2;
                let u = self.used[j];
                let mut step = STEP + self.extra[j] + if nd != dir { TURN } else { 0 };
                if u[axis] > 0 {
                    step += ALONG * u[axis] as u32;
                }
                if u[1 - axis] > 0 {
                    step += ACROSS;
                }
                if self.end_stamp[j] == now {
                    step += self.end_cost[j];
                }
                let nc = cost + step;
                let ns = j * 4 + nd;
                if self.stamp[ns] != now || nc < self.best[ns] {
                    (self.stamp[ns], self.best[ns], self.prev[ns]) = (now, nc, s as u32);
                    heap.push(key(nc + h(j), ns));
                }
            }
        }
        None
    }

    /// A way's cells taken: along its axis, for the next links to keep off.
    fn take(&mut self, cells: &[usize]) {
        for p in cells.windows(2) {
            let axis = if p[0] / self.nx == p[1] / self.nx { 0 } else { 1 };
            for &i in p {
                self.used[i][axis] = self.used[i][axis].saturating_add(1);
            }
        }
    }
}

/// Where a box's side is met by a line from a cell's middle going `away` from it (its port).
fn edge(r: Rect, (x, y): (f32, f32), away: usize) -> (f32, f32) {
    match away {
        0 => (r.r(), y),
        1 => (x, r.b()),
        2 => (r.x, y),
        _ => (x, r.y),
    }
}

/// Points without those in the middle of a straight run.
fn corners(pts: Vec<(f32, f32)>) -> Vec<(f32, f32)> {
    let mut out: Vec<(f32, f32)> = Vec::new();
    for p in pts {
        if out.last().is_some_and(|q| (q.0 - p.0).abs() < 0.01 && (q.1 - p.1).abs() < 0.01) {
            continue;
        }
        if out.len() >= 2 {
            let (a, b) = (out[out.len() - 2], out[out.len() - 1]);
            let straight = ((a.0 - b.0).abs() < 0.01 && (b.0 - p.0).abs() < 0.01) || ((a.1 - b.1).abs() < 0.01 && (b.1 - p.1).abs() < 0.01);
            if straight {
                out.pop();
            }
        }
        out.push(p);
    }
    out
}

/// Every link's way round the boxes, and its label's place; None if it stopped being wanted.
fn route(r: &RouteIn) -> Option<Routed> {
    let mut grid = Grid::new(r);
    let mid = |r: Rect| (r.x + r.w / 2.0, r.y + r.h / 2.0);
    // Shorter links first: the plain ones get the straight ways.
    let mut order: Vec<usize> = (0..r.links.len()).collect();
    let dist = |k: usize| {
        let (a, b) = (mid(r.rects[r.links[k].0]), mid(r.rects[r.links[k].1]));
        (a.0 - b.0).abs() + (a.1 - b.1).abs()
    };
    order.sort_by(|&a, &b| dist(a).total_cmp(&dist(b)));
    let mut paths = vec![Vec::new(); r.links.len()];
    for k in order {
        if r.stop.load(Ordering::Relaxed) {
            return None;
        }
        let (from, to, from_row, to_row, _, _) = r.links[k];
        let (ra, rb) = (r.rects[from], r.rects[to]);
        let row = |b: usize, n: Option<usize>| n.and_then(|n| r.rows[b].get(n).copied());
        let (rya, ryb) = (row(from, from_row), row(to, to_row));
        let toward_b = (rb.x + rb.w / 2.0, ryb.unwrap_or(rb.y + rb.h / 2.0));
        let toward_a = (ra.x + ra.w / 2.0, rya.unwrap_or(ra.y + ra.h / 2.0));
        let starts = grid.ports(ra, rya, toward_b);
        let ends = grid.ports(rb, ryb, toward_a);
        paths[k] = match grid.way(&starts, &ends, rb) {
            Some((cells, out_a, out_b)) => {
                let mut pts = vec![edge(ra, grid.mid(cells[0]), out_a)];
                pts.extend(cells.iter().map(|&i| grid.mid(i)));
                pts.push(edge(rb, grid.mid(*cells.last().unwrap_or(&cells[0])), out_b));
                grid.take(&cells);
                corners(pts)
            }
            // No way round (boxes walled in): straight across, with an elbow.
            None => {
                let (a, b) = (mid(ra), mid(rb));
                if (a.1 - b.1).abs() > (a.0 - b.0).abs() {
                    let (y0, y1) = if b.1 > a.1 { (ra.b(), rb.y) } else { (ra.y, rb.b()) };
                    corners(vec![(a.0, y0), (a.0, (y0 + y1) / 2.0), (b.0, (y0 + y1) / 2.0), (b.0, y1)])
                } else {
                    let (x0, x1) = if b.0 > a.0 { (ra.r(), rb.x) } else { (ra.x, rb.r()) };
                    corners(vec![(x0, a.1), ((x0 + x1) / 2.0, a.1), ((x0 + x1) / 2.0, b.1), (x1, b.1)])
                }
            }
        };
    }
    let labels = place_labels(r, &paths);
    Some((paths, labels))
}

/// A straight run of a link's line: its ends.
type Run = ((f32, f32), (f32, f32));

/// Where a label is free, or else where it covers least (and how much).
type Spot = (Option<Rect>, Option<(f32, Rect)>);

/// A label's height on two lines.
const LABEL_TWO: f32 = 34.0;

/// A label in two lines: split at the space nearest its middle.
fn split_label(s: &str) -> Option<(&str, &str)> {
    let half = s.len() / 2;
    let at = s.char_indices().filter(|&(_, c)| c == ' ').map(|(i, _)| i).min_by_key(|&i| i.abs_diff(half))?;
    Some((s[..at].trim_end(), s[at + 1..].trim_start())).filter(|(a, b)| !a.is_empty() && !b.is_empty())
}

/// Each label beside its link (the longer runs first, their middles first) where it's out of
/// every box and other label; else where it covers least.
fn place_labels(r: &RouteIn, paths: &[Vec<(f32, f32)>]) -> Vec<Option<Rect>> {
    let (w, lh, near) = (r.w, r.u(20.0), r.u(3.0));
    let mut taken: Vec<Rect> = (0..r.rects.len()).filter(|&k| r.leaf[k]).map(|k| r.rects[k]).collect();
    taken.extend((0..r.rects.len()).filter(|&k| !r.leaf[k]).map(|k| Rect::new(r.rects[k].x, r.rects[k].y, r.heads[k].1.min(r.rects[k].w), r.heads[k].0)));
    let mut labels = vec![None; r.links.len()];
    // (Past these, the labels placed: covering one of them is worse than a box's edge.)
    let boxes = taken.len();
    let on_page = |q: &Rect| q.x >= 0.0 && q.r() <= w;
    let over = |q: &Rect, t: &Rect| {
        let o = q.and(&t.inset(-near, -near));
        o.w.max(0.0) * o.h.max(0.0)
    };
    // A label `lw` by `lh` beside (or on) a run, free: its middle first, then further out, a little
    // at a time while the label stays along it. None free: where it covers least.
    let look = |runs: &[Run], lw: f32, lh: f32, taken: &[Rect]| -> Spot {
        let mut least: Option<(f32, Rect)> = None;
        for &(a, b) in runs {
            let flat = (a.1 - b.1).abs() < 0.01;
            let len = (a.0 - b.0).abs() + (a.1 - b.1).abs();
            let need = if flat { lw + r.u(8.0) } else { lh + r.u(6.0) };
            if len < need {
                continue;
            }
            let step = r.u(12.0);
            let n = ((len - need) / 2.0 / step).floor() as i32;
            for i in 0..=n {
                for side in [1.0, -1.0] {
                    if i == 0 && side < 0.0 {
                        continue;
                    }
                    let t = 0.5 + side * i as f32 * step / len;
                    let (mx, my) = (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
                    let cands = if flat {
                        vec![Rect::new(mx - lw / 2.0, my - lh / 2.0, lw, lh), Rect::new(mx - lw / 2.0, my - lh - r.u(4.0), lw, lh)]
                    } else {
                        vec![Rect::new(mx + r.u(6.0), my - lh / 2.0, lw, lh), Rect::new(mx - r.u(6.0) - lw, my - lh / 2.0, lw, lh), Rect::new(mx - lw / 2.0, my - lh / 2.0, lw, lh)]
                    };
                    for q in cands {
                        if !on_page(&q) {
                            continue;
                        }
                        let c: f32 = taken.iter().enumerate().map(|(i, t)| over(&q, t) * if i < boxes { 1.0 } else { 4.0 }).sum();
                        if c <= 0.0 {
                            return (Some(q), None);
                        }
                        if least.is_none_or(|(l, _)| c < l) {
                            least = Some((c, q));
                        }
                    }
                }
            }
        }
        (None, least)
    };
    for (k, &(_, _, _, _, lw, two)) in r.links.iter().enumerate() {
        if lw <= 0.0 {
            continue;
        }
        let mut runs: Vec<Run> = paths[k].windows(2).map(|p| (p[0], p[1])).collect();
        runs.sort_by(|a, b| {
            let len = |r: &Run| (r.0.0 - r.1.0).abs() + (r.0.1 - r.1.1).abs();
            len(b).total_cmp(&len(a))
        });
        // On one line; with no room for that, on two (split near its middle); else where it
        // covers least.
        let (at, least) = look(&runs, lw, lh, &taken);
        let (at, least) = match at {
            None if two > 0.0 => {
                let (at2, least2) = look(&runs, two, r.u(LABEL_TWO), &taken);
                let least = match (least, least2) {
                    (Some(a), Some(b)) => Some(if b.0 < a.0 { b } else { a }),
                    (a, b) => a.or(b),
                };
                (at2, least)
            }
            _ => (at, least),
        };
        let q = at.or(least.map(|l| l.1)).unwrap_or_else(|| {
            let (a, b) = runs.first().copied().unwrap_or(((0.0, 0.0), (0.0, 0.0)));
            let (mx, my) = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
            Rect::new((mx - lw / 2.0).clamp(0.0, (w - lw).max(0.0)), my - lh / 2.0, lw, lh)
        });
        taken.push(q);
        labels[k] = Some(q);
    }
    labels
}

// ------------------------------------------------------------------------------ drawing ---

/// Drawn over its band: the rows it needs (none if none of it is on screen).
pub fn draw(d: &mut Desk, band: &Band, g: &Diagram, at: (f32, f32), cell: (f32, f32), mouse: (f32, f32), hits: &mut Vec<Hit>) -> Option<usize> {
    let (cw, ch) = cell;
    let x = at.0 + band.col as f32 * cw;
    let top = at.1 + band.row as f32 * ch;
    let full = band.cols as f32 * cw;
    let w = (full - d.u(10.0)).max(d.u(200.0));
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
        h = Some(lay(d, g, x, top, w, m, &mut hit));
        d.clip(None);
    }
    h.map(|h| (h / ch).ceil() as usize)
}

/// A link's colour: its kind's, or the text's, softened.
fn link_colour(d: &Desk, l: &Link) -> u32 {
    match l.kind {
        Some(k) => d.look.soft(KIND_HUES[k % KIND_HUES.len()]),
        None => desk::mix(d.look.fg, d.look.dim, 0.3),
    }
}

/// A line from a to b (straight across or down), `t` thick, dashed if `dash`, crisp on the
/// pixel grid.
#[allow(clippy::too_many_arguments)]
fn segment(d: &mut Desk, a: (f32, f32), b: (f32, f32), t: f32, dash: Option<(f32, f32)>, c: u32, alpha: f32) {
    let (ax, ay, bx, by) = (a.0.round(), a.1.round(), b.0.round(), b.1.round());
    let half = (t / 2.0).floor();
    let across = (ay - by).abs() < 0.5;
    let (from, to) = if across { (ax.min(bx), ax.max(bx)) } else { (ay.min(by), ay.max(by)) };
    let piece = |d: &mut Desk, s: f32, e: f32| {
        let r = if across { Rect::new(s - half, ay - half, e - s + t, t) } else { Rect::new(ax - half, s - half, t, e - s + t) };
        d.fill_a(r, 0.0, c, alpha);
    };
    match dash {
        None => piece(d, from, to),
        Some((on, off)) => {
            let mut s = from;
            while s < to {
                piece(d, s, (s + on).min(to));
                s += on + off;
            }
        }
    }
}

/// An arrowhead with its tip at `tip`, pointing the way `dir` goes, `size` long.
fn arrow(d: &mut Desk, tip: (f32, f32), dir: usize, size: f32, c: u32, alpha: f32) {
    let (tx, ty) = (tip.0.round(), tip.1.round());
    let n = size.round().max(3.0) as i32;
    for k in 0..n {
        // k pixels back from the tip: a strip as wide as the head is there.
        let half = ((k as f32) * 0.62).round();
        let r = match dir {
            0 => Rect::new(tx - k as f32 - 1.0, ty - half, 1.0, 2.0 * half + 1.0),
            1 => Rect::new(tx - half, ty - k as f32 - 1.0, 2.0 * half + 1.0, 1.0),
            2 => Rect::new(tx + k as f32, ty - half, 1.0, 2.0 * half + 1.0),
            _ => Rect::new(tx - half, ty + k as f32, 2.0 * half + 1.0, 1.0),
        };
        d.fill_a(r, 0.0, c, alpha);
    }
}

/// Which way a run from a to b goes.
fn dir_of(a: (f32, f32), b: (f32, f32)) -> usize {
    if (a.1 - b.1).abs() < 0.01 {
        if b.0 >= a.0 { 0 } else { 2 }
    } else if b.1 >= a.1 {
        1
    } else {
        3
    }
}

/// A box's outline as dashes, `t` thick.
fn dashed_outline(d: &mut Desk, r: Rect, t: f32, c: u32, alpha: f32) {
    let dash = Some((d.u(6.0), d.u(4.0)));
    let rad = d.u(6.0);
    segment(d, (r.x + rad, r.y), (r.r() - rad, r.y), t, dash, c, alpha);
    segment(d, (r.x + rad, r.b() - t), (r.r() - rad, r.b() - t), t, dash, c, alpha);
    segment(d, (r.x, r.y + rad), (r.x, r.b() - rad), t, dash, c, alpha);
    segment(d, (r.r() - t, r.y + rad), (r.r() - t, r.b() - rad), t, dash, c, alpha);
}

/// The diagram drawn from (x, top), `w` wide: its height.
/// Diagrams whose links are being routed now (a snapshot waits for them).
static ROUTING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether a diagram's links are being routed.
pub fn routing() -> bool {
    ROUTING.load(Ordering::Relaxed) > 0
}

/// A routing run, counted while it lasts.
struct Busy;

impl Busy {
    fn new() -> Busy {
        ROUTING.fetch_add(1, Ordering::Relaxed);
        Busy
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        ROUTING.fetch_sub(1, Ordering::Relaxed);
    }
}

fn lay(d: &mut Desk, g: &Diagram, x: f32, top: f32, w: f32, mouse: Option<(f32, f32)>, hit: &mut dyn FnMut(Rect, Act)) -> f32 {
    let l = d.look;
    let Ok(mut view) = g.view.lock() else { return d.u(40.0) };
    // Its buttons at the right (its title is the call's own line).
    let y = top + d.u(2.0);
    copy::buttons(d, x + w, y, view.copied, mouse, false, hit);
    let oy = y + d.u(30.0) + d.u(4.0);
    let key = (w.to_bits(), d.u(100.0).to_bits());
    // Links routed since: what's drawn now.
    let routed = view.routing.as_ref().and_then(|r| r.done.lock().ok()?.take());
    if let Some((paths, labels)) = routed
        && let Some(r) = view.routing.take()
    {
        view.shown = Some(Laid { paths, labels, ..r.laid });
    }
    let wanted = view.routing.as_ref().map(|r| r.laid.key).or(view.shown.as_ref().map(|l| l.key));
    if wanted != Some(key) {
        // Laid for this width: its boxes now (here: they're measured in the window's fonts),
        // its links on a worker. Until they're done the last whole diagram stays (or, the
        // first time, its boxes alone).
        if let Some(r) = view.routing.take() {
            r.stop.store(true, Ordering::Relaxed);
        }
        let mut laid = layout(d, g, w);
        laid.key = key;
        if g.links.is_empty() {
            view.shown = Some(laid);
        } else {
            let stop = Arc::new(AtomicBool::new(false));
            let input = RouteIn::new(d, g, &laid, w, stop.clone());
            let done = Arc::new(Mutex::new(None));
            let (into, wake, busy) = (done.clone(), g.wake.0.clone(), Busy::new());
            let work = move || {
                let _busy = busy;
                if let Some(r) = route(&input)
                    && let Ok(mut d) = into.lock()
                {
                    *d = Some(r);
                    drop(d);
                    wake();
                }
            };
            if std::thread::Builder::new().name("diagram".into()).spawn(work).is_err() {
                // (No thread to be had: done here.)
                let input = RouteIn::new(d, g, &laid, w, stop.clone());
                if let Some((paths, labels)) = route(&input) {
                    laid.paths = paths;
                    laid.labels = labels;
                }
                view.shown = Some(laid);
            } else {
                if view.shown.is_none() {
                    view.shown = Some(laid.clone());
                }
                view.routing = Some(Box::new(Routing { laid, done, stop }));
            }
        }
    }
    let Some(laid) = view.shown.as_ref() else { return d.u(40.0) };
    let at = |r: Rect| Rect::new(x + r.x, oy + r.y, r.w, r.h);
    // What the pointer is on: the innermost box under it, and every box in that.
    let lit: Vec<usize> = mouse
        .and_then(|(mx, my)| (0..g.boxes.len()).filter(|&k| at(laid.rects[k]).contains(mx, my)).max_by_key(|&k| g.boxes[k].depth))
        .map(|k| {
            let mut v = Vec::new();
            g.within(k, &mut v);
            v
        })
        .unwrap_or_default();
    let t = d.u(1.5).round().max(1.0);
    let bw = d.u(1.0).max(1.0);
    // Groups first (outermost first), then the boxes in them.
    let mut order: Vec<usize> = (0..g.boxes.len()).collect();
    order.sort_by_key(|&k| (g.boxes[k].kids.is_empty(), g.boxes[k].depth));
    for &k in &order {
        let b = &g.boxes[k];
        let r = at(laid.rects[k]);
        let hue = HUES[b.top % HUES.len()];
        let group = !b.kids.is_empty();
        let rad = d.u(if group { 12.0 } else { 9.0 });
        let fill = desk::mix(
            l.bg,
            hue,
            match (group, l.light) {
                (true, true) => 0.035,
                (true, false) => 0.06,
                (false, true) => 0.07,
                (false, false) => 0.13,
            },
        );
        let line = match b.status {
            Some(s) => s.colour(&l),
            None => desk::mix(
                l.bg,
                hue,
                match (group, l.light) {
                    (true, true) => 0.45,
                    (true, false) => 0.5,
                    (false, true) => 0.62,
                    (false, false) => 0.72,
                },
            ),
        };
        let line = if lit.contains(&k) && !group { desk::mix(line, l.fg, 0.35) } else { line };
        if b.dashed {
            d.fill(r, rad, fill);
            dashed_outline(d, r, bw, line, 1.0);
        } else {
            d.frame(r, rad, fill, line);
            if b.status.is_some() {
                d.frame(r.inset(bw, bw), (rad - bw).max(0.0), fill, line);
            }
        }
        if group {
            head(d, b, r.x, r.y, r.w, true);
        } else {
            let inset = if b.status.is_some() && !b.dashed { 2.0 * bw } else { bw };
            leaf(d, b, r.x, r.y, r.w, Some(&Paint { hue, alpha: 1.0, line, inset, rad, dashed: b.dashed, h: r.h }));
        }
    }
    // Links over them: lines, a dot where each leaves, arrowheads where it arrives; the ones
    // to or from the box the pointer is on lit, the rest faint.
    let size = d.u(7.0);
    for (k, li) in g.links.iter().enumerate() {
        let pts: Vec<(f32, f32)> = laid.paths[k].iter().map(|&(px, py)| (x + px, oy + py)).collect();
        if pts.len() < 2 {
            continue;
        }
        let c = link_colour(d, li);
        let alpha = if lit.is_empty() || lit.contains(&li.from) || lit.contains(&li.to) { 1.0 } else { 0.22 };
        let dash = li.kind.filter(|&kd| g.kinds[kd].dashed).map(|_| (d.u(6.0), d.u(4.0)));
        let n = pts.len();
        let mut runs: Vec<((f32, f32), (f32, f32))> = pts.windows(2).map(|p| (p[0], p[1])).collect();
        // (The line stops where its arrowheads start.)
        let pull = |a: (f32, f32), b: (f32, f32), by: f32| {
            let dir = dir_of(a, b);
            let (dx, dy) = DIRS[dir];
            (b.0 - dx as f32 * by, b.1 - dy as f32 * by)
        };
        let last = runs.len() - 1;
        runs[last].1 = pull(runs[last].0, runs[last].1, size - 1.0);
        if li.both {
            runs[0].0 = pull(runs[0].1, runs[0].0, size - 1.0);
        }
        for (a, b) in runs {
            segment(d, a, b, t, dash, c, alpha);
        }
        arrow(d, pts[n - 1], dir_of(pts[n - 2], pts[n - 1]), size, c, alpha);
        if li.both {
            arrow(d, pts[0], dir_of(pts[1], pts[0]), size, c, alpha);
        } else {
            let r = d.u(3.0);
            d.fill_a(Rect::new((pts[0].0 - r).round(), (pts[0].1 - r).round(), 2.0 * r, 2.0 * r), r, c, alpha);
        }
    }
    // Labels: a pill on the page, edged in the link's colour.
    for (k, li) in g.links.iter().enumerate() {
        let Some(r) = laid.labels.get(k).copied().flatten() else { continue };
        let r = at(r);
        let c = link_colour(d, li);
        let alpha = if lit.is_empty() || lit.contains(&li.from) || lit.contains(&li.to) { 1.0 } else { 0.3 };
        let q = Rect::new(r.x.round(), r.y.round(), r.w.ceil(), r.h.round());
        let rad = (q.h / 2.0).min(d.u(10.0));
        d.fill_a(q, rad, c, alpha);
        d.fill_a(q.inset(bw, bw), (rad - bw).max(0.0), desk::mix(l.bg, c, if l.light { 0.1 } else { 0.16 }), alpha);
        let said = plain(&li.label);
        // (Placed on two lines: no room for it on one.)
        let lines = match split_label(&said) {
            Some((a, b)) if q.h > d.u(27.0) => vec![(a, -d.u(7.0)), (b, d.u(7.0))],
            _ => vec![(said.as_str(), 0.0)],
        };
        let fg = desk::mix(c, l.fg, if l.light { 0.25 } else { 0.5 });
        for (t, dy) in lines {
            let t = d.fit(t, desk::SMALL, true, q.w - d.u(16.0) + 1.0);
            d.text_a(q.x + d.u(8.0), q.y + q.h / 2.0 + dy, &t, desk::SMALL, true, fg, alpha);
        }
    }
    let mut bottom = oy + laid.h;
    // The legend: each kind's line and what it is.
    let kinds: Vec<(usize, &Kind)> = g.kinds.iter().enumerate().filter(|(k, _)| g.links.iter().any(|li| li.kind == Some(*k))).collect();
    if !kinds.is_empty() {
        let soft = desk::mix(l.fg, l.dim, 0.3);
        // Under the diagram's left edge, wherever it sits.
        let left = x + laid.rects.iter().map(|r| r.x).fold(f32::MAX, f32::min).min(w / 2.0);
        let (mut lx, mut ly) = (left, bottom + d.u(12.0));
        let lh = tight(d);
        for (k, kd) in kinds {
            let said = if kd.label.is_empty() { plain(&kd.name) } else { plain(&kd.label) };
            let iw = d.u(28.0) + d.u(8.0) + d.width(&said, desk::BODY, false);
            if lx > left && lx + iw > x + w - d.u(MARGIN) {
                lx = left;
                ly += lh + d.u(4.0);
            }
            let c = d.look.soft(KIND_HUES[k % KIND_HUES.len()]);
            segment(d, (lx, ly), (lx + d.u(28.0), ly), t, kd.dashed.then(|| (d.u(6.0), d.u(4.0))), c, 1.0);
            d.text(lx + d.u(36.0), ly, &said, desk::BODY, false, soft);
            lx += iw + d.u(24.0);
        }
        bottom = ly + lh / 2.0 + d.u(10.0);
    }
    drop(view);
    bottom + d.u(4.0) - top
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Laid whole, here: its boxes, then its links.
    fn whole(d: &mut Desk, g: &Diagram, w: f32) -> Laid {
        let mut laid = layout(d, g, w);
        let (paths, labels) = route(&RouteIn::new(d, g, &laid, w, Arc::new(AtomicBool::new(false)))).expect("not stopped");
        (laid.paths, laid.labels) = (paths, labels);
        laid
    }

    #[test]
    fn a_long_label_splits_near_its_middle() {
        assert_eq!(split_label("copy 2: robocopy via service endpoint"), Some(("copy 2: robocopy", "via service endpoint")));
        assert_eq!(split_label("outbound"), None);
    }

    #[test]
    fn a_box_goes_to_the_next_line_rather_than_far_narrower_than_it_would_be() {
        // Three wanting 400 in 900: two share a line, the third goes below,
        // rather than all three cut to their narrowest.
        let items = [(0, 120.0, 400.0), (1, 120.0, 400.0), (2, 120.0, 400.0)];
        let out = lines(&items, &[0.0, 20.0, 20.0], 900.0, f32::MAX);
        assert_eq!(out.len(), 2);
        assert!(out[0].1.iter().all(|&(_, w, _)| w >= 400.0 * SNUG));
        // The room before each: none for a line's first.
        assert_eq!(out[0].1.iter().map(|i| i.2).collect::<Vec<_>>(), [0.0, 20.0]);
        assert_eq!(out[1].1[0].2, 0.0);
    }

    #[test]
    fn only_boxes_a_labelled_link_joins_are_set_apart_for_it() {
        let spec = serde_json::json!({"boxes": [{"id": "g", "title": "G", "boxes": ["a", "b", "c"]}], "links": [{"from": "b", "to": "c", "label": "a label as long as this one is"}]});
        let g = Diagram::new(&spec, Arc::new(|| {}));
        let mut f = desk::test_fonts();
        let mut d = Desk::new(&mut f, look(), 1.0);
        let laid = layout(&mut d, &g, 1400.0);
        let id = |s: &str| g.boxes.iter().position(|b| b.id == s).unwrap();
        let (a, b, c) = (laid.rects[id("a")], laid.rects[id("b")], laid.rects[id("c")]);
        assert!(b.x - a.r() < d.u(GAP_IN) + 1.0, "a and b: the usual room");
        assert!(c.x - b.r() > d.width("a label as long as this one is", desk::SMALL, true), "b and c: room for the label");
    }
    use crate::desk::Look;

    fn sample() -> Value {
        serde_json::json!({
            "title": "Engine",
            "boxes": [
                {"id": "editor", "title": "Editor", "note": "UI thread", "rows": [["Document", "codename-core"], ["Cell", "op primitives"]]},
                {"id": "compile", "title": "Compile worker", "rows": [["compile()", "Cell → CellProgram"], "a plain row"], "tags": ["codename-jit"]},
                {"id": "rt", "title": "Audio thread", "row": 2, "boxes": [{"id": "clock", "title": "Clock::advance"}, {"id": "plan", "title": "Plan::run", "dashed": true}]},
                {"id": "io", "title": "Backends", "row": 2, "boxes": ["JACK", "offline.rs"]}
            ],
            "links": [
                {"from": "editor", "to": "compile", "label": "job"},
                {"from": "compile#compile()", "to": "plan", "label": "Box<Plan>", "kind": "lock-free"},
                {"from": "JACK", "to": "clock", "both": true, "kind": "lock-free"},
                {"from": "editor", "to": "nowhere"},
                {"from": "plan#3", "to": "clock"}
            ],
            "kinds": [{"name": "lock-free", "label": "rtrb queue", "dashed": true}]
        })
    }

    #[test]
    fn it_reads_boxes_in_boxes_and_links_by_id_title_and_row() {
        let g = Diagram::new(&sample(), Arc::new(|| {}));
        assert_eq!(g.boxes.iter().map(|b| b.title.as_str()).collect::<Vec<_>>(), ["Editor", "Compile worker", "Audio thread", "Clock::advance", "Plan::run", "Backends", "JACK", "offline.rs"]);
        assert_eq!((g.tops.clone(), g.boxes[2].kids.clone(), g.boxes[6].top), (vec![0, 1, 2, 5], vec![3, 4], 3));
        assert_eq!(g.links.len(), 3);
        assert_eq!((g.links[1].from, g.links[1].from_row, g.links[1].to, g.links[1].kind), (1, Some(0), 4, Some(0)));
        assert_eq!((g.links[2].from, g.links[2].both), (6, true), "a box found by its title");
        assert_eq!(g.problems, ["the link editor → nowhere (no box nowhere).", "the link plan#3 → clock (plan has no row 3)."]);
        let (said, bad) = reply(&sample());
        assert!(!bad && said.contains("(8 boxes, 3 links)") && said.contains("Left out: the link editor → nowhere"), "{said}");
        assert!(reply(&serde_json::json!({"boxes": []})).1);
    }

    #[test]
    fn copies_as_text() {
        let g = Diagram::new(&sample(), Arc::new(|| {}));
        let t = text(&g);
        assert!(t.starts_with("Engine\n\nEditor — UI thread\n  · Document: codename-core\n"), "{t}");
        assert!(t.contains("  Plan::run (dashed)\n") && t.contains("  Compile worker (compile()) → Plan::run: Box<Plan> [lock-free]\n") && t.contains("  JACK ↔ Clock::advance [lock-free]\n"), "{t}");
    }

    fn look() -> Look {
        Look::new(&crate::theme::palette(&crate::theme::Appearance::default()))
    }

    #[test]
    fn boxes_are_laid_without_overlapping_and_links_go_round_them() {
        let g = Diagram::new(&sample(), Arc::new(|| {}));
        let mut f = desk::test_fonts();
        let mut d = Desk::new(&mut f, look(), 1.0);
        for w in [1100.0, 700.0, 380.0] {
            let laid = whole(&mut d, &g, w);
            // Every box inside the width, inside what it's in, apart from its siblings.
            let parent = |k: usize| g.boxes.iter().position(|b| b.kids.contains(&k));
            for (k, b) in g.boxes.iter().enumerate() {
                let r = laid.rects[k];
                assert!(r.x >= 0.0 && r.r() <= w + 0.5 && r.w > 0.0 && r.h > 0.0, "{w}: {} at {r:?}", b.title);
                if let Some(p) = parent(k) {
                    let pr = laid.rects[p];
                    assert!(r.x >= pr.x && r.r() <= pr.r() + 0.5 && r.y >= pr.y && r.b() <= pr.b() + 0.5, "{w}: {} out of its group", b.title);
                }
                for (j, o) in g.boxes.iter().enumerate() {
                    if j != k && parent(j) == parent(k) {
                        let i = r.and(&laid.rects[j]);
                        assert!(i.w <= 0.5 || i.h <= 0.5, "{w}: {} over {}", b.title, o.title);
                    }
                }
            }
            // Each link: a path of straight runs, through no box but its own two.
            for (k, l) in g.links.iter().enumerate() {
                let p = &laid.paths[k];
                assert!(p.len() >= 2, "{w}: link {k}");
                for s in p.windows(2) {
                    assert!((s[0].0 - s[1].0).abs() < 0.01 || (s[0].1 - s[1].1).abs() < 0.01, "{w}: link {k} runs at a slant: {p:?}");
                }
                for (j, b) in g.boxes.iter().enumerate() {
                    if !b.kids.is_empty() || j == l.from || j == l.to {
                        continue;
                    }
                    let r = laid.rects[j].inset(1.0, 1.0);
                    for s in p.windows(2) {
                        let seg = Rect::new(s[0].0.min(s[1].0), s[0].1.min(s[1].1), (s[0].0 - s[1].0).abs().max(0.5), (s[0].1 - s[1].1).abs().max(0.5));
                        let i = seg.and(&r);
                        assert!(i.w <= 0.0 || i.h <= 0.0, "{w}: link {k} goes through {}", b.title);
                    }
                }
            }
        }
    }

    #[test]
    fn it_draws_on_the_page_with_no_card_behind_it() {
        let woken = Arc::new(AtomicBool::new(false));
        let w2 = woken.clone();
        let g = Diagram::new(&sample(), Arc::new(move || w2.store(true, Ordering::SeqCst)));
        let mut f = desk::test_fonts();
        let mut d = Desk::new(&mut f, look(), 1.0);
        // Its boxes at once; its links once a worker has routed them (the window woken).
        let texts = |d: &Desk| -> Vec<String> { d.ops.iter().filter_map(|o| if let desk::Op::Text { s, .. } = o { Some(s.clone()) } else { None }).collect() };
        lay(&mut d, &g, 0.0, 0.0, 900.0, None, &mut |_, _| {});
        assert!(texts(&d).iter().any(|t| t.contains("Compile worker")) && !texts(&d).iter().any(|t| t.contains("Box<Plan>")), "boxes first, no labels yet");
        let t0 = Instant::now();
        while !woken.load(Ordering::SeqCst) {
            assert!(t0.elapsed() < std::time::Duration::from_secs(10), "routed and woken");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        d.ops.clear();
        let h = lay(&mut d, &g, 0.0, 0.0, 900.0, None, &mut |_, _| {});
        assert!(h > 200.0);
        let texts = texts(&d);
        for want in ["Editor", "Compile worker", "Audio thread", "JACK", "job", "Box<Plan>", "rtrb queue"] {
            assert!(texts.iter().any(|t| t.contains(want)), "{want} in {texts:?}");
        }
        // Nothing as wide as the panel is filled behind it all.
        let wide = d.ops.iter().any(|o| matches!(o, desk::Op::Fill { r, .. } if r.w >= 880.0 && r.h >= h * 0.8));
        assert!(!wide, "a card behind the diagram");
    }

    /// How long laying out takes (its boxes, on the window's thread; its links, on a worker),
    /// from a diagram as big as Claude might send to the most it may: run by hand, in release.
    #[test]
    #[ignore]
    fn how_long_laying_out_takes() {
        for (groups, per, links) in [(4usize, 5usize, 15usize), (6, 6, 40), (8, 6, 80), (15, 9, 200)] {
            let mut boxes = Vec::new();
            for gi in 0..groups {
                let kids: Vec<serde_json::Value> = (0..per)
                    .map(|k| serde_json::json!({"id": format!("b{gi}_{k}"), "title": format!("Service {gi}.{k}"), "note": "does a thing here", "rows": [["port", "8080 tcp"], ["db", "postgres"]]}))
                    .collect();
                boxes.push(serde_json::json!({"id": format!("g{gi}"), "title": format!("Group {gi}"), "boxes": kids, "row": gi / 2}));
            }
            let n = groups * per;
            let ls: Vec<serde_json::Value> = (0..links)
                .map(|i| {
                    let a = (i * 7) % n;
                    let b = (i * 13 + 5) % n;
                    serde_json::json!({"from": format!("b{}_{}", a / per, a % per), "to": format!("b{}_{}", b / per, b % per), "label": if i % 3 == 0 { "calls" } else { "" }})
                })
                .collect();
            let g = Diagram::new(&serde_json::json!({"title": "big", "boxes": boxes, "links": ls}), Arc::new(|| {}));
            let mut f = desk::test_fonts();
            let mut d = Desk::new(&mut f, look(), 1.0);
            for w in [1400.0f32, 900.0] {
                let t0 = std::time::Instant::now();
                let laid = layout(&mut d, &g, w);
                let boxes = t0.elapsed();
                let input = RouteIn::new(&mut d, &g, &laid, w, Arc::new(AtomicBool::new(false)));
                let t1 = std::time::Instant::now();
                let _ = route(&input);
                eprintln!("{} boxes {} links at {w}: boxes {boxes:?}, links {:?}", g.boxes.len(), g.links.len(), t1.elapsed());
            }
        }
    }
}
