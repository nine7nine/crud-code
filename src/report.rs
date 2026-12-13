//! show_report: a card Claude fills in (a status, a summary, key figures, and sections of
//! bullets, tables and progress bars), drawn in the conversation as a panel: a header card, the
//! figures as tiles, each section a titled card. It's drawn from the call's input, so a resumed
//! conversation shows it again.

use std::sync::Mutex;
use std::time::Instant;

use serde_json::Value;

use crate::copy::{self, Clip};
use crate::desk::{self, Desk, Look, Rect};
use crate::panel::{Act, Hit};
use crate::pics::Band;

pub const TOOL: &str = "mcp__crud__show_report";
/// Rows (bullets, table rows, bars) drawn at most, all sections together.
const MOST_ROWS: usize = 500;
/// A sparkline's values at most.
const MOST_SPARK: usize = 40;

/// What Claude is told about it (tools/list).
pub fn definition() -> Value {
    let status = || serde_json::json!({"type": "string", "enum": ["done", "running", "warning", "failed", "skipped", "info"]});
    let cell = serde_json::json!({
        "anyOf": [
            {"type": "string"},
            {"type": "number"},
            {"type": "object", "properties": {
                "text": {"type": "string"},
                "status": status(),
                "bar": {"type": "number", "description": "A bar, 0 to 1."},
                "spark": {"type": "array", "items": {"type": "number"}, "description": "A sparkline of these values."}
            }}
        ]
    });
    serde_json::json!({
        "name": "show_report",
        "description": "Show the user a report in Crud-Code, the app this conversation runs in: a title, a status, a short summary, key figures as tiles, and sections of bullets, tables and progress bars, drawn as a neat panel in the conversation. Use it to sum up work done (a long or overnight run, builds, tests, benchmarks, profiling or fixes), progress on a task, or results the user asked for, instead of long Markdown lists or tables. Keep it concise. Table cells and bullets can carry a status (a coloured mark), a bar or a sparkline. Text takes **bold** and `code`. The user reads it there, so don't repeat or sum it up afterwards.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "title": {"type": "string"},
                "status": status(),
                "summary": {"type": "string", "description": "One or two sentences: the outcome."},
                "stats": {"type": "array", "description": "Key figures, as tiles.", "items": {"type": "object", "properties": {
                    "label": {"type": "string"},
                    "value": {"type": ["string", "number"]},
                    "status": status()
                }, "required": ["label", "value"]}},
                "sections": {"type": "array", "items": {"type": "object", "properties": {
                    "title": {"type": "string"},
                    "text": {"type": "string"},
                    "bullets": {"type": "array", "items": {"anyOf": [{"type": "string"}, {"type": "object", "properties": {"text": {"type": "string"}, "status": status()}, "required": ["text"]}]}},
                    "columns": {"type": "array", "items": {"type": "string"}, "description": "A table's header."},
                    "rows": {"type": "array", "items": {"type": "array", "items": cell}},
                    "progress": {"type": "array", "items": {"type": "object", "properties": {
                        "label": {"type": "string"},
                        "done": {"type": "number"},
                        "total": {"type": "number", "description": "Left out: `done` is a percentage."},
                        "status": status()
                    }, "required": ["label", "done"]}}
                }}}
            },
            "required": ["title"]
        }
    })
}

/// What the call says back to Claude, and whether that's an error.
pub fn reply(input: &Value) -> (String, bool) {
    let title = input.get("title").and_then(Value::as_str).unwrap_or("").trim();
    let has = |k: &str| input.get(k).is_some_and(|v| v.as_str().is_some_and(|s| !s.trim().is_empty()) || v.as_array().is_some_and(|a| !a.is_empty()));
    if title.is_empty() && !has("summary") && !has("stats") && !has("sections") {
        return ("Nothing to show: give a title and a summary, figures or sections.".into(), true);
    }
    (format!("Shown to the user: the report \"{title}\". They read it in the conversation, so there's no need to repeat or sum it up."), false)
}

/// The call's header: its title.
pub fn title(input: &Value) -> String {
    plain(input.get("title").and_then(Value::as_str).unwrap_or(""))
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Status {
    Ok,
    Warn,
    Fail,
    Running,
    Skipped,
    Info,
}

impl Status {
    pub(crate) fn of(v: Option<&Value>) -> Option<Status> {
        Status::parse(v?.as_str()?)
    }
    /// A status from its word: "passed", "failed", "warning", "running"….
    pub(crate) fn parse(s: &str) -> Option<Status> {
        let s = s.trim().to_lowercase();
        Some(match s.as_str() {
            "done" | "ok" | "pass" | "passed" | "success" | "succeeded" | "good" | "fixed" | "complete" | "completed" | "enabled" | "active" | "healthy" | "online" | "up" | "connected"
            | "compliant" | "valid" | "available" | "ready" | "approved" | "resolved" | "protected" | "up to date" | "up-to-date" | "current" => Status::Ok,
            "warning" | "warn" | "partial" | "flaky" | "slow" | "degraded" | "expiring" | "outdated" | "out of date" | "stale" | "at risk" | "needs attention" => Status::Warn,
            "failed" | "fail" | "error" | "bad" | "broken" | "crash" | "crashed" | "offline" | "down" | "unhealthy" | "expired" | "non-compliant" | "noncompliant" | "unprotected" | "blocked"
            | "denied" | "rejected" | "critical" | "missing" => Status::Fail,
            "running" | "in progress" | "in_progress" | "pending" | "working" | "started" | "queued" | "waiting" | "scheduled" | "syncing" | "updating" => Status::Running,
            "skipped" | "skip" | "cancelled" | "canceled" | "n/a" | "disabled" | "inactive" | "paused" | "not started" | "unknown" => Status::Skipped,
            "info" | "note" => Status::Info,
            _ => return None,
        })
    }
    fn mark(self) -> &'static str {
        match self {
            Status::Ok => "✓",
            Status::Warn => "!",
            Status::Fail => "✗",
            Status::Running => "◐",
            Status::Skipped => "–",
            Status::Info => "i",
        }
    }
    pub(crate) fn word(self) -> &'static str {
        match self {
            Status::Ok => "Done",
            Status::Warn => "Warning",
            Status::Fail => "Failed",
            Status::Running => "Running",
            Status::Skipped => "Skipped",
            Status::Info => "Note",
        }
    }
    pub(crate) fn colour(self, l: &Look) -> u32 {
        match self {
            Status::Ok => l.ok,
            Status::Warn => l.warn,
            Status::Fail => l.err,
            Status::Running => l.accent,
            Status::Skipped | Status::Info => l.dim,
        }
    }
}

/// A number as people write it: whole ones without ".0", others to two places at most.
pub(crate) fn number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        let s = format!("{n:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// One line of text: no tabs, line breaks or control characters.
pub(crate) fn clean(s: &str) -> String {
    s.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).filter(|c| !c.is_control()).collect::<String>().trim().to_string()
}

/// One line of text without its ** and ` marks (where they'd show as such).
fn plain(s: &str) -> String {
    runs(s).into_iter().map(|(t, _)| t).collect()
}

// ------------------------------------------------------------------------------- the model ---

/// A table cell, or a figure's value: text, a status, a bar, a sparkline.
#[derive(Clone, Debug, Default)]
struct Val {
    text: String,
    status: Option<Status>,
    bar: Option<f64>,
    spark: Vec<f64>,
}

impl Val {
    fn of(v: &Value) -> Val {
        let text = |v: Option<&Value>| match v {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => number(n.as_f64().unwrap_or(0.0)),
            _ => String::new(),
        };
        match v {
            Value::Bool(b) => Val { status: Some(if *b { Status::Ok } else { Status::Fail }), ..Val::default() },
            Value::Object(o) => Val {
                text: text(o.get("text").or_else(|| o.get("value"))),
                status: Status::of(o.get("status")),
                bar: o.get("bar").and_then(Value::as_f64).filter(|f| f.is_finite()).map(|f| f.clamp(0.0, 1.0)),
                spark: o.get("spark").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_f64).filter(|v| v.is_finite()).take(MOST_SPARK).collect()).unwrap_or_default(),
            },
            v => Val { text: text(Some(v)), ..Val::default() },
        }
    }
}

#[derive(Debug)]
struct Stat {
    label: String,
    value: Val,
}

#[derive(Debug)]
struct Bullet {
    status: Option<Status>,
    text: String,
}

#[derive(Debug)]
struct Prog {
    label: String,
    frac: f64,
    said: String,
    status: Option<Status>,
}

#[derive(Debug, Default)]
struct Section {
    title: String,
    text: String,
    bullets: Vec<Bullet>,
    columns: Vec<String>,
    rows: Vec<Vec<Val>>,
    /// Columns of figures, set right.
    right: Vec<bool>,
    /// Rows past the most shown.
    more: usize,
    progress: Vec<Prog>,
}

impl Section {
    fn has_body(&self) -> bool {
        !self.text.trim().is_empty() || !self.bullets.is_empty() || !self.rows.is_empty() || !self.columns.is_empty() || !self.progress.is_empty()
    }
}

#[derive(Debug)]
pub struct Report {
    title: String,
    status: Option<Status>,
    summary: String,
    stats: Vec<Stat>,
    sections: Vec<Section>,
    pub fit: crate::panel::Fit,
    /// Copied (formatted: 0, Markdown: 1), when: its button says so a moment.
    copied: Mutex<Option<(Instant, u8)>>,
}

/// True if the column (after its header) is numbers, figures with units, or empty: set right.
fn numeric(rows: &[&Vec<Value>], c: usize) -> bool {
    let mut any = false;
    for r in rows {
        match r.get(c) {
            None | Some(Value::Null) => {}
            Some(Value::Number(_)) => any = true,
            Some(Value::String(s)) => {
                let t = s.trim();
                if t.is_empty() {
                    continue;
                }
                let first = t.chars().next().is_some_and(|ch| ch.is_ascii_digit() || matches!(ch, '-' | '+' | '~' | '≈' | '<' | '>' | '.'));
                let digits = t.chars().filter(char::is_ascii_digit).count();
                if !first || digits * 2 < t.chars().filter(|c| !c.is_whitespace()).count() {
                    return false;
                }
                any = true;
            }
            Some(_) => return false,
        }
    }
    any
}

impl Report {
    pub fn new(input: &Value) -> Report {
        let s = |v: Option<&Value>| v.and_then(Value::as_str).map(str::trim).unwrap_or("").to_string();
        let mut left = MOST_ROWS;
        let stats = input
            .get("stats")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|t| {
                let mut value = Val::of(t.get("value")?);
                value.status = value.status.or(Status::of(t.get("status")));
                Some(Stat { label: s(t.get("label")), value })
            })
            .take(24)
            .collect();
        let mut sections = Vec::new();
        for v in input.get("sections").and_then(Value::as_array).into_iter().flatten() {
            if left == 0 {
                break;
            }
            let mut sec = Section { title: s(v.get("title")), text: s(v.get("text")), ..Section::default() };
            for b in v.get("bullets").and_then(Value::as_array).into_iter().flatten() {
                let (status, text) = match b {
                    Value::Object(m) => (Status::of(m.get("status")), s(m.get("text"))),
                    Value::String(t) => (None, t.trim().to_string()),
                    _ => continue,
                };
                if left == 0 {
                    break;
                }
                left -= 1;
                sec.bullets.push(Bullet { status, text });
            }
            let rows: Vec<&Vec<Value>> = v.get("rows").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_array).collect();
            sec.columns = v.get("columns").and_then(Value::as_array).into_iter().flatten().map(|c| c.as_str().map_or_else(|| c.to_string(), str::to_string)).collect();
            let take = rows.len().min(left);
            left -= take;
            sec.more = rows.len() - take;
            let ncols = rows.iter().take(take).map(|r| r.len()).chain([sec.columns.len()]).max().unwrap_or(0);
            sec.right = (0..ncols).map(|c| numeric(&rows[..take], c)).collect();
            sec.rows = rows[..take].iter().map(|r| (0..ncols).map(|c| r.get(c).map(Val::of).unwrap_or_default()).collect()).collect();
            for p in v.get("progress").and_then(Value::as_array).into_iter().flatten() {
                if left == 0 {
                    break;
                }
                left -= 1;
                let done = p.get("done").and_then(Value::as_f64).unwrap_or(0.0);
                let total = p.get("total").and_then(Value::as_f64).filter(|t| *t > 0.0);
                let (frac, said) = match total {
                    Some(t) => (done / t, format!("{} / {}", number(done), number(t))),
                    None => (done / 100.0, format!("{}%", number(done))),
                };
                let frac = if frac.is_finite() { frac.clamp(0.0, 1.0) } else { 0.0 };
                let status = Status::of(p.get("status")).or((frac >= 1.0).then_some(Status::Ok));
                sec.progress.push(Prog { label: s(p.get("label")), frac, said, status });
            }
            sections.push(sec);
        }
        Report { title: s(input.get("title")), status: Status::of(input.get("status")), summary: s(input.get("summary")), stats, sections, fit: crate::panel::Fit::default(), copied: Mutex::new(None) }
    }

    /// Rows it might take `cols` cells wide, before it's drawn and known.
    pub fn guess(&self, cols: i32) -> usize {
        let cols = cols.max(20) as f32;
        let lines = |s: &str, share: f32| (s.chars().count() as f32 * 0.68 / (cols * share)).ceil().max(1.0);
        // (With its copy buttons under it.)
        let mut r = 2.4;
        if !self.title.is_empty() || !self.summary.is_empty() {
            r += 2.3 + if self.summary.is_empty() { 0.0 } else { lines(&self.summary, 0.85) * 0.95 };
        }
        if !self.stats.is_empty() {
            let per = (cols / 16.0).floor().max(1.0);
            r += (self.stats.len() as f32 / per).ceil() * 3.4;
        }
        for s in &self.sections {
            r += if s.title.is_empty() { 0.0 } else { 1.6 };
            if !s.has_body() {
                continue;
            }
            r += 0.6;
            r += s.text.split('\n').map(|p| lines(p, 0.9) * 0.95).sum::<f32>() + if s.text.is_empty() { 0.0 } else { 0.9 };
            r += s.bullets.iter().map(|b| (lines(&b.text, 0.85) * 0.95 + 0.8).max(1.75)).sum::<f32>();
            r += (s.rows.len() + usize::from(!s.columns.is_empty()) + usize::from(s.more > 0)) as f32 * 1.55;
            r += s.progress.len() as f32 * 1.85;
        }
        r.ceil() as usize
    }
}

// ---------------------------------------------------------------------------- text, marks ---

#[derive(Clone, Copy, Debug, PartialEq)]
enum Ink {
    Plain,
    Bold,
    Code,
}

/// `s` in runs, its **bold** and `code` apart.
fn runs(s: &str) -> Vec<(String, Ink)> {
    let ch: Vec<char> = clean(s).chars().collect();
    let mut out: Vec<(String, Ink)> = Vec::new();
    let mut cur = String::new();
    let (mut bold, mut code) = (false, false);
    let mut flush = |cur: &mut String, bold: bool, code: bool| {
        if !cur.is_empty() {
            let ink = if code {
                Ink::Code
            } else if bold {
                Ink::Bold
            } else {
                Ink::Plain
            };
            // (Runs of one ink side by side, as an empty `` makes, are one.)
            match out.last_mut() {
                Some((prev, i)) if *i == ink => prev.push_str(&std::mem::take(cur)),
                _ => out.push((std::mem::take(cur), ink)),
            }
        }
    };
    let mut i = 0;
    while i < ch.len() {
        if ch[i] == '`' && (code || ch[i + 1..].contains(&'`')) {
            flush(&mut cur, bold, code);
            code = !code;
            i += 1;
        } else if !code && ch[i] == '*' && ch.get(i + 1) == Some(&'*') {
            flush(&mut cur, bold, code);
            bold = !bold;
            i += 2;
        } else {
            cur.push(ch[i]);
            i += 1;
        }
    }
    flush(&mut cur, bold, code);
    out
}

/// A laid-out line: its pieces, each at its x from the line's start.
type Line = Vec<(f32, String, Ink)>;

fn code_pad(d: &Desk) -> f32 {
    d.u(4.0)
}

fn piece_w(d: &mut Desk, t: &str, ink: Ink, pt: f32) -> f32 {
    d.width(t, pt, ink == Ink::Bold) + if ink == Ink::Code { 2.0 * code_pad(d) } else { 0.0 }
}

/// `s` wrapped to `max` pixels at `pt` (a word too long for a line cut short).
fn wrap(d: &mut Desk, s: &str, pt: f32, max: f32) -> Vec<Line> {
    let space = d.width(" ", pt, false);
    let mut lines: Vec<Line> = Vec::new();
    let mut line: Line = Vec::new();
    let mut x = 0.0;
    // Words, each perhaps in pieces of different inks ("`a.rs`,").
    let mut words: Vec<Vec<(String, Ink)>> = Vec::new();
    let mut open = false;
    for (text, ink) in runs(s) {
        for (k, piece) in text.split(' ').enumerate() {
            if k > 0 {
                open = false;
            }
            if piece.is_empty() {
                continue;
            }
            match words.last_mut() {
                Some(w) if open => w.push((piece.to_string(), ink)),
                _ => words.push(vec![(piece.to_string(), ink)]),
            }
            open = true;
        }
    }
    for word in words {
        let widths: Vec<f32> = word.iter().map(|(t, ink)| piece_w(d, t, *ink, pt)).collect();
        let ww: f32 = widths.iter().sum();
        if !line.is_empty() {
            // (Half a pixel's grace: a cell's width is its text's, to the float.)
            if x + space + ww > max + 0.5 {
                lines.push(std::mem::take(&mut line));
                x = 0.0;
            } else {
                x += space;
            }
        }
        for ((t, ink), w) in word.into_iter().zip(widths) {
            let (t, w) = if x + w > max + 0.5 { (d.fit(&t, pt, ink == Ink::Bold, (max - x).max(0.0)), max - x) } else { (t, w) };
            line.push((x, t, ink));
            x += w;
        }
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

/// A line's width.
fn line_w(d: &mut Desk, line: &Line, pt: f32) -> f32 {
    line.last().map_or(0.0, |(x, t, ink)| x + piece_w(d, t, *ink, pt))
}

/// A line of pieces at (x, cy): plain and bold in `fg`, code on a pill in the accent.
fn draw_line(d: &mut Desk, x: f32, cy: f32, line: &Line, pt: f32, fg: u32) {
    let l = d.look;
    // Words of one ink in a row as one piece of text (spaced as they were laid out).
    let mut joined: Vec<(f32, String, Ink)> = Vec::new();
    for (dx, t, ink) in line {
        match joined.last_mut() {
            Some((_, prev, i)) if i == ink && *ink != Ink::Code => {
                prev.push(' ');
                prev.push_str(t);
            }
            _ => joined.push((*dx, t.clone(), *ink)),
        }
    }
    for (dx, t, ink) in &joined {
        match ink {
            Ink::Plain => {
                d.text(x + dx, cy, t, pt, false, fg);
            }
            Ink::Bold => {
                d.text(x + dx, cy, t, pt, true, fg);
            }
            Ink::Code => {
                let pad = code_pad(d);
                let w = d.width(t, pt, false);
                let h = (d.line_h(pt) + d.u(2.0)).round();
                d.fill(Rect::new(x + dx, (cy - h / 2.0).round(), w + 2.0 * pad, h), d.u(4.0), desk::mix(l.card, l.fg, if l.light { 0.07 } else { 0.09 }));
                d.text(x + dx + pad, cy, t, pt, false, l.accent);
            }
        }
    }
}

/// Text's line pitch at `pt`.
pub(crate) fn pitch(d: &mut Desk, pt: f32) -> f32 {
    (d.line_h(pt) * 1.32).round()
}

/// A status mark on a soft disc (radius `r`); none: a small dot.
fn badge(d: &mut Desk, cx: f32, cy: f32, st: Option<Status>, r: f32, pt: f32) {
    let l = d.look;
    let Some(st) = st else {
        let s = d.u(2.5).max(2.0);
        d.fill(Rect::new(cx - s, cy - s, 2.0 * s, 2.0 * s), s, l.faint);
        return;
    };
    let c = st.colour(&l);
    d.fill(Rect::new((cx - r).round(), (cy - r).round(), 2.0 * r, 2.0 * r), r, desk::mix(l.card, c, if l.light { 0.16 } else { 0.24 }));
    let w = d.width(st.mark(), pt, true);
    d.text(cx - w / 2.0, cy, st.mark(), pt, true, c);
}

/// A rounded label in `c`, its right edge at `right`: its width.
fn pill(d: &mut Desk, right: f32, cy: f32, text: &str, c: u32) -> f32 {
    let l = d.look;
    let h = d.u(22.0);
    let w = d.width(text, desk::SMALL, true) + d.u(20.0);
    let r = Rect::new(right - w, (cy - h / 2.0).round(), w, h);
    d.fill(r, h / 2.0, desk::mix(l.card, c, if l.light { 0.14 } else { 0.2 }));
    d.text(r.x + d.u(10.0), cy, text, desk::SMALL, true, c);
    w
}

/// A bar `w` wide, `frac` of it in `c`, on a track.
fn bar(d: &mut Desk, x: f32, cy: f32, w: f32, h: f32, frac: f64, c: u32) {
    let l = d.look;
    let y = (cy - h / 2.0).round();
    d.fill(Rect::new(x, y, w, h), h / 2.0, desk::mix(l.card, l.fg, if l.light { 0.1 } else { 0.12 }));
    if frac > 0.0 {
        d.fill(Rect::new(x, y, (w * frac as f32).max(h), h), h / 2.0, c);
    }
}

fn spark_w(d: &Desk, n: usize) -> f32 {
    n as f32 * d.u(6.0) - d.u(2.0)
}

/// A sparkline of `vals`, `h` tall, centred on `cy`: lowest to highest.
fn spark(d: &mut Desk, x: f32, cy: f32, h: f32, vals: &[f64], c: u32) {
    let (lo, hi) = vals.iter().fold((f64::MAX, f64::MIN), |(a, b), &v| (a.min(v), b.max(v)));
    let (bw, step) = (d.u(4.0), d.u(6.0));
    for (k, &v) in vals.iter().enumerate() {
        let f = if hi > lo { ((v - lo) / (hi - lo)) as f32 } else { 0.5 };
        let bh = (h * (0.15 + 0.85 * f)).max(2.0).round();
        d.fill(Rect::new(x + k as f32 * step, (cy + h / 2.0 - bh).round(), bw, bh), d.u(1.5), c);
    }
}

/// A cell's width: its mark, bar, sparkline and text.
fn val_w(d: &mut Desk, v: &Val) -> f32 {
    let gap = d.u(8.0);
    let mut parts: Vec<f32> = Vec::new();
    if v.status.is_some() {
        parts.push(d.u(16.0));
    }
    if v.bar.is_some() {
        parts.push(d.u(64.0));
    }
    if !v.spark.is_empty() {
        parts.push(spark_w(d, v.spark.len()));
    }
    if !v.text.is_empty() {
        let line = wrap(d, &v.text, desk::BODY, f32::MAX);
        parts.push(line.first().map_or(0.0, |l| line_w(d, l, desk::BODY)));
    }
    parts.iter().sum::<f32>() + gap * parts.len().saturating_sub(1) as f32
}

/// A cell at (x, cy), `w` wide (set right if `right`).
fn draw_val(d: &mut Desk, x: f32, cy: f32, w: f32, v: &Val, right: bool, fg: u32) {
    let l = d.look;
    let need = val_w(d, v);
    let gap = d.u(8.0);
    let mut cx = if right && need < w { x + w - need } else { x };
    let c = v.status.map_or(l.accent, |s| s.colour(&l));
    if v.status.is_some() {
        badge(d, cx + d.u(8.0), cy, v.status, d.u(8.0), desk::SMALL);
        cx += d.u(16.0) + gap;
    }
    if let Some(f) = v.bar {
        bar(d, cx, cy, d.u(64.0), d.u(6.0), f, c);
        cx += d.u(64.0) + gap;
    }
    if !v.spark.is_empty() {
        spark(d, cx, cy, d.u(16.0), &v.spark, desk::mix(c, l.card, 0.15));
        cx += spark_w(d, v.spark.len()) + gap;
    }
    if !v.text.is_empty() {
        let lines = wrap(d, &v.text, desk::BODY, (x + w - cx).max(d.u(12.0)));
        if let Some(line) = lines.first() {
            draw_line(d, cx, cy, line, desk::BODY, fg);
        }
    }
}

/// What's drawn since `mark` goes over a card at `r` (drawn now, under it).
pub(crate) fn under_card(d: &mut Desk, mark: usize, r: Rect) {
    let over: Vec<desk::Op> = d.ops.drain(mark..).collect();
    d.card(r);
    d.ops.extend(over);
}

// -------------------------------------------------------------------------------- copying ---

/// Its ** and ` marks as HTML: bold, and code in a monospaced font on a grey ground.
fn marks_html(s: &str) -> String {
    runs(s)
        .into_iter()
        .map(|(t, ink)| match ink {
            Ink::Plain => copy::escape(&t),
            Ink::Bold => format!("<b>{}</b>", copy::escape(&t)),
            Ink::Code => format!("<code style=\"font-family:Consolas,'Courier New',monospace;font-size:13px;background:#eff1f3;padding:1px 4px;border-radius:4px\">{}</code>", copy::escape(&t)),
        })
        .collect()
}

/// A cell as copied: its text (a bar's percentage if it has none), its status.
fn copy_cell(v: &Val) -> (String, Option<Status>) {
    let mut t = plain(&v.text);
    if t.is_empty()
        && let Some(b) = v.bar
    {
        t = format!("{}%", number((b * 100.0).round()));
    }
    (t, v.status)
}

/// A section's table as copied: its columns (name, set right?), whether they're named, its rows.
fn copy_table(s: &Section) -> (Vec<(String, bool)>, bool, Vec<copy::Row>) {
    let cols = s.right.iter().enumerate().map(|(c, r)| (s.columns.get(c).map(|n| plain(n)).unwrap_or_default(), *r)).collect();
    (cols, !s.columns.is_empty(), s.rows.iter().map(|r| (false, r.iter().map(copy_cell).collect())).collect())
}

/// Its progress bars as rows: what, and how far (with its status).
fn copy_progress(s: &Section) -> Vec<copy::Row> {
    s.progress.iter().map(|p| (false, vec![(plain(&p.label), None), (p.said.clone(), p.status)])).collect()
}

/// A stat's value as words: its mark (✓ ✗ !) and text.
fn stat_words(st: &Stat) -> String {
    let (t, status) = copy_cell(&st.value);
    match status.filter(|s| *s != Status::Info) {
        Some(s) if t.is_empty() => s.word().to_string(),
        Some(s) => format!("{} {t}", s.mark()),
        None => t,
    }
}

/// As HTML with its styles inline, for mail, Teams, ITGlue and documents.
pub fn html(r: &Report) -> String {
    let font = copy::FONT;
    let mut h = String::from("<meta charset=\"utf-8\">");
    if !r.title.is_empty() || r.status.is_some() {
        let pill = r.status.map_or(String::new(), |s| format!(" {}", copy::pill(s.word(), s)));
        h.push_str(&format!("<p style=\"{font};font-size:18px;font-weight:600;margin:0 0 6px 0\">{}{pill}</p>", marks_html(&r.title)));
    }
    if !r.summary.is_empty() {
        h.push_str(&format!("<p style=\"{font};margin:0 0 12px 0\">{}</p>", marks_html(&r.summary)));
    }
    // Its figures as boxes, four to a row.
    if !r.stats.is_empty() {
        h.push_str(&format!("<table style=\"border-collapse:collapse;{font};margin:0 0 12px 0\">"));
        for row in r.stats.chunks(4) {
            h.push_str("<tr>");
            for st in row {
                let colour = st.value.status.map_or("#1f2328", |s| copy::colours(s).0);
                h.push_str(&format!(
                    "<td style=\"padding:8px 18px 8px 12px;border:1px solid #d0d7de;vertical-align:top\"><div style=\"font-size:20px;font-weight:600;color:{colour}\">{}</div><div style=\"font-size:12px;color:{}\">{}</div></td>",
                    copy::escape(&stat_words(st)),
                    copy::DIM,
                    marks_html(&st.label)
                ));
            }
            h.push_str("</tr>");
        }
        h.push_str("</table>");
    }
    for s in &r.sections {
        if !s.title.is_empty() {
            h.push_str(&format!("<p style=\"{font};font-size:15px;font-weight:600;margin:14px 0 6px 0\">{}</p>", marks_html(&s.title)));
        }
        for para in s.text.split('\n').filter(|p| !p.trim().is_empty()) {
            h.push_str(&format!("<p style=\"{font};margin:0 0 8px 0\">{}</p>", marks_html(para)));
        }
        if !s.bullets.is_empty() {
            h.push_str(&format!("<ul style=\"{font};margin:0 0 8px 0;padding-left:22px\">"));
            for b in &s.bullets {
                let mark = b.status.filter(|s| *s != Status::Info).map_or(String::new(), |st| format!("<span style=\"color:{};font-weight:600\">{}</span> ", copy::colours(st).0, st.mark()));
                h.push_str(&format!("<li style=\"margin:2px 0\">{mark}{}</li>", marks_html(&b.text)));
            }
            h.push_str("</ul>");
        }
        if !s.rows.is_empty() || !s.columns.is_empty() {
            let (cols, head, rows) = copy_table(s);
            h.push_str(&copy::html_table(&cols, head, &rows));
            if s.more > 0 {
                h.push_str(&format!("<p style=\"{font};color:{};margin:0 0 8px 0\">{} more rows not shown</p>", copy::DIM, s.more));
            }
        }
        if !s.progress.is_empty() {
            h.push_str(&copy::html_table(&[(String::new(), false), (String::new(), true)], false, &copy_progress(s)));
        }
    }
    h
}

/// As plain text (for what can't take HTML).
pub fn text(r: &Report) -> String {
    let mut out: Vec<String> = Vec::new();
    if !r.title.is_empty() || r.status.is_some() {
        out.push(match r.status {
            Some(s) if !r.title.is_empty() => format!("{} ({})", plain(&r.title), s.word()),
            Some(s) => s.word().to_string(),
            None => plain(&r.title),
        });
    }
    if !r.summary.is_empty() {
        out.push(plain(&r.summary));
    }
    if !r.stats.is_empty() {
        out.push(String::new());
        out.extend(r.stats.iter().map(|st| format!("{}: {}", plain(&st.label), stat_words(st))));
    }
    for s in &r.sections {
        out.push(String::new());
        if !s.title.is_empty() {
            let t = plain(&s.title);
            out.push(t.clone());
            out.push("-".repeat(t.chars().count()));
        }
        out.extend(s.text.split('\n').filter(|p| !p.trim().is_empty()).map(plain));
        out.extend(s.bullets.iter().map(|b| format!("{} {}", b.status.filter(|s| *s != Status::Info).map_or("•", |st| st.mark()), plain(&b.text))));
        if !s.rows.is_empty() || !s.columns.is_empty() {
            let (cols, head, rows) = copy_table(s);
            out.extend(copy::text_table(&cols, head, &rows));
            if s.more > 0 {
                out.push(format!("({} more rows not shown)", s.more));
            }
        }
        out.extend(copy::text_table(&[(String::new(), false), (String::new(), true)], false, &copy_progress(s)));
    }
    out.join("\n").trim().to_string() + "\n"
}

/// As Markdown (its own ** and ` marks kept).
pub fn markdown(r: &Report) -> String {
    let md = |s: &str| clean(s);
    let mut out: Vec<String> = Vec::new();
    if !r.title.is_empty() || r.status.is_some() {
        let status = r.status.map_or(String::new(), |s| format!(" · {} {}", s.mark(), s.word()));
        out.push(format!("## {}{status}", md(&r.title)).replace("##  · ", "## "));
    }
    if !r.summary.is_empty() {
        out.push(String::new());
        out.push(md(&r.summary));
    }
    if !r.stats.is_empty() {
        out.push(String::new());
        let cols: Vec<(String, bool)> = r.stats.iter().map(|st| (plain(&st.label), false)).collect();
        out.extend(copy::md_table(&cols, &[(true, r.stats.iter().map(|st| (stat_words(st), None)).collect())]));
    }
    for s in &r.sections {
        out.push(String::new());
        if !s.title.is_empty() {
            out.push(format!("### {}", md(&s.title)));
            out.push(String::new());
        }
        for para in s.text.split('\n').filter(|p| !p.trim().is_empty()) {
            out.push(md(para));
            out.push(String::new());
        }
        out.extend(s.bullets.iter().map(|b| format!("- {}{}", b.status.filter(|s| *s != Status::Info).map_or(String::new(), |st| format!("{} ", st.mark())), md(&b.text))));
        if !s.rows.is_empty() || !s.columns.is_empty() {
            if !s.bullets.is_empty() {
                out.push(String::new());
            }
            let (cols, _, rows) = copy_table(s);
            out.extend(copy::md_table(&cols, &rows));
            if s.more > 0 {
                out.push(String::new());
                out.push(format!("*{} more rows not shown*", s.more));
            }
        }
        out.extend(s.progress.iter().map(|p| format!("- {}: {}{}", md(&p.label), p.said, if p.status == Some(Status::Ok) { " ✓" } else { "" })));
    }
    let mut text = out.join("\n");
    while text.contains("\n\n\n") {
        text = text.replace("\n\n\n", "\n\n");
    }
    text.trim().to_string() + "\n"
}

/// A click on its copy buttons: the button says so a moment.
pub fn act(r: &Report, a: Act) {
    if let (Act::Copy(k), Ok(mut c)) = (a, r.copied.lock()) {
        *c = Some((Instant::now(), k));
    }
}

/// What a copy button puts on the clipboard: formatted (0), or Markdown (1).
pub fn clip(r: &Report, k: u8) -> Clip {
    if k == 1 { Clip::Text(markdown(r)) } else { Clip::Rich { html: html(r), plain: text(r) } }
}

// -------------------------------------------------------------------------------- drawing ---

/// The report over its band: the rows it needs (none if none of it is on screen).
pub fn draw(d: &mut Desk, band: &Band, rep: &Report, at: (f32, f32), cell: (f32, f32), mouse: (f32, f32), hits: &mut Vec<Hit>) -> Option<usize> {
    let (cw, ch) = cell;
    let x = at.0 + band.col as f32 * cw;
    let top = at.1 + band.row as f32 * ch;
    let full = band.cols as f32 * cw;
    // As wide as the conversation: no dead space beside it.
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
        h = Some(lay(d, rep, x, top, w, m, &mut hit));
        d.clip(None);
    }
    h.map(|h| (h / ch).ceil() as usize)
}

/// The report drawn from (x, top), `w` wide (`mouse`: the pointer, if over it): its height.
fn lay(d: &mut Desk, rep: &Report, x: f32, top: f32, w: f32, mouse: Option<(f32, f32)>, hit: &mut dyn FnMut(Rect, Act)) -> f32 {
    let l = d.look;
    let pad = d.u(16.0);
    let gap = d.u(10.0);
    let bp = pitch(d, desk::BODY);
    let mut y = top + d.u(4.0);

    // The header: its status (a disc and a pill), title and summary.
    if !rep.title.is_empty() || !rep.summary.is_empty() {
        let vp = d.u(14.0);
        let icon = d.u(17.0);
        let tx = x + pad + if rep.status.is_some() { icon * 2.0 + d.u(14.0) } else { 0.0 };
        let pill_w = rep.status.map_or(0.0, |s| d.width(s.word(), desk::SMALL, true) + d.u(32.0));
        let tp = if rep.title.is_empty() { 0.0 } else { pitch(d, desk::BIG) };
        let sum = if rep.summary.is_empty() { Vec::new() } else { wrap(d, &rep.summary, desk::BODY, x + w - pad - tx) };
        let text_h = tp + if sum.is_empty() { 0.0 } else { d.u(2.0) + sum.len() as f32 * bp };
        let h = vp * 2.0 + text_h.max(icon * 2.0);
        d.card(Rect::new(x, y, w, h));
        if rep.status.is_some() {
            badge(d, x + pad + icon, y + vp + icon, rep.status, icon, desk::BIG);
        }
        let mut ty = y + vp + ((icon * 2.0 - text_h).max(0.0) / 2.0).round();
        let first_cy = ty + if tp > 0.0 { tp / 2.0 } else { bp / 2.0 };
        if let Some(s) = rep.status {
            pill(d, x + w - pad, first_cy, s.word(), s.colour(&l));
        }
        if tp > 0.0 {
            let t = d.fit(&plain(&rep.title), desk::BIG, true, (x + w - pad - pill_w - tx).max(d.u(40.0)));
            d.text(tx, ty + tp / 2.0, &t, desk::BIG, true, l.fg);
            ty += tp + d.u(2.0);
        }
        for line in &sum {
            draw_line(d, tx, ty + bp / 2.0, line, desk::BODY, desk::mix(l.fg, l.dim, 0.25));
            ty += bp;
        }
        y += h + gap;
    }

    // Key figures: tiles, as many to a row as fit, all as wide.
    if !rep.stats.is_empty() {
        let tp = d.u(14.0);
        let vh = pitch(d, desk::TITLE);
        let lh = pitch(d, desk::SMALL);
        let mut most = 0.0f32;
        for s in &rep.stats {
            let mark = s.value.status.filter(|s| *s != Status::Info).map_or(0.0, |st| d.width(st.mark(), desk::BIG, true) + d.u(6.0));
            let v = d.width(&plain(&s.value.text), desk::TITLE, true) + mark + if s.value.spark.is_empty() { 0.0 } else { spark_w(d, s.value.spark.len()) + d.u(10.0) };
            most = most.max(v.max(d.width(&plain(&s.label), desk::SMALL, false)) + 2.0 * tp);
        }
        let n = rep.stats.len();
        let mut per = n;
        while per > 1 && (w - gap * (per - 1) as f32) / (per as f32) < most {
            per -= 1;
        }
        let tw = ((w - gap * (per - 1) as f32) / per as f32).floor();
        let th = tp + vh + lh + d.u(10.0);
        for (k, s) in rep.stats.iter().enumerate() {
            let r = Rect::new(x + (k % per) as f32 * (tw + gap), y + (k / per) as f32 * (th + gap), tw, th);
            d.card(r);
            let c = s.value.status.map_or(l.fg, |st| st.colour(&l));
            let vcy = r.y + tp + vh / 2.0;
            let mut vx = r.x + tp;
            if let Some(st) = s.value.status.filter(|s| *s != Status::Info) {
                vx += d.text(vx, vcy, st.mark(), desk::BIG, true, c) + d.u(6.0);
            }
            let room = r.r() - tp - vx - if s.value.spark.is_empty() { 0.0 } else { spark_w(d, s.value.spark.len()) + d.u(10.0) };
            let v = d.fit(&plain(&s.value.text), desk::TITLE, true, room.max(d.u(20.0)));
            vx += d.text(vx, vcy, &v, desk::TITLE, true, c);
            if !s.value.spark.is_empty() {
                let sw = spark_w(d, s.value.spark.len());
                spark(d, (r.r() - tp - sw).max(vx + d.u(10.0)), vcy, d.u(20.0), &s.value.spark, desk::mix(s.value.status.map_or(l.accent, |st| st.colour(&l)), l.card, 0.15));
            }
            let label = d.fit(&plain(&s.label), desk::SMALL, false, tw - 2.0 * tp);
            d.text(r.x + tp, vcy + vh / 2.0 + lh / 2.0, &label, desk::SMALL, false, l.dim);
        }
        let rows = n.div_ceil(per);
        y += rows as f32 * th + (rows - 1) as f32 * gap + gap;
    }

    // Sections: a title, then a card of its text, bullets, table and progress bars.
    for s in &rep.sections {
        if !s.title.is_empty() {
            y += d.u(6.0);
            let t = d.fit(&plain(&s.title), desk::BODY, true, w - d.u(8.0));
            d.text(x + d.u(4.0), y + bp / 2.0, &t, desk::BODY, true, l.accent);
            y += bp + d.u(6.0);
        }
        if !s.has_body() {
            y += gap;
            continue;
        }
        let mark = d.ops.len();
        let card_top = y;
        let (ix, iw) = (x + pad, w - 2.0 * pad);
        let mut first = true;
        let line_above = |d: &mut Desk, y: f32, first: &mut bool| {
            if !*first {
                d.row_line(x + d.u(1.0), x + w - d.u(1.0), y);
            }
            *first = false;
        };
        if !s.text.trim().is_empty() {
            line_above(d, y, &mut first);
            y += d.u(10.0);
            for para in s.text.split('\n').filter(|p| !p.trim().is_empty()) {
                for line in wrap(d, para, desk::BODY, iw) {
                    draw_line(d, ix, y + bp / 2.0, &line, desk::BODY, l.fg);
                    y += bp;
                }
            }
            y += d.u(10.0);
        }
        for b in &s.bullets {
            line_above(d, y, &mut first);
            let tx = ix + d.u(28.0);
            let lines = wrap(d, &b.text, desk::BODY, ix + iw - tx);
            let rh = (lines.len() as f32 * bp + d.u(16.0)).max(d.u(38.0));
            let ty = y + ((rh - lines.len() as f32 * bp) / 2.0).round();
            badge(d, ix + d.u(9.0), ty + bp / 2.0, b.status, d.u(9.0), desk::SMALL);
            for (k, line) in lines.iter().enumerate() {
                draw_line(d, tx, ty + k as f32 * bp + bp / 2.0, line, desk::BODY, l.fg);
            }
            y += rh;
        }
        if !s.rows.is_empty() || !s.columns.is_empty() {
            line_above(d, y, &mut first);
            y = table(d, s, x, y, w, pad, mouse);
        }
        if !s.progress.is_empty() {
            let lw = s.progress.iter().map(|p| d.width(&plain(&p.label), desk::BODY, false)).fold(0.0, f32::max).min(iw * 0.38);
            let vw = s.progress.iter().map(|p| d.width(&p.said, desk::BODY, false)).fold(0.0, f32::max) + d.u(28.0);
            for p in &s.progress {
                line_above(d, y, &mut first);
                let rh = d.u(40.0);
                let cy = y + rh / 2.0;
                let label = d.fit(&plain(&p.label), desk::BODY, false, lw);
                d.text(ix, cy, &label, desk::BODY, false, l.fg);
                let done = p.status == Some(Status::Ok);
                let c = p.status.map_or(l.accent, |st| st.colour(&l));
                let (bx, br) = (ix + lw + d.u(18.0), ix + iw - vw - d.u(14.0));
                if br > bx + d.u(20.0) {
                    bar(d, bx, cy, br - bx, d.u(8.0), p.frac, c);
                }
                d.text_right(ix + iw - d.u(28.0), cy, &p.said, desk::BODY, done, if done { c } else { l.dim });
                if let Some(st) = p.status.filter(|s| !matches!(s, Status::Info | Status::Running)) {
                    badge(d, ix + iw - d.u(9.0), cy, Some(st), d.u(9.0), desk::SMALL);
                }
                y += rh;
            }
        }
        under_card(d, mark, Rect::new(x, card_top, w, y - card_top));
        y += gap;
    }
    // Under it all: copy it, formatted for mail, Teams and documents, or as Markdown.
    let copied = rep.copied.lock().ok().and_then(|c| *c);
    copy::buttons(d, x + w, y, copied, mouse, true, hit);
    y + d.u(34.0) - top
}

/// A section's table, from `y` in its card: the y after it.
fn table(d: &mut Desk, s: &Section, x: f32, y: f32, w: f32, pad: f32, mouse: Option<(f32, f32)>) -> f32 {
    let l = d.look;
    let n = s.right.len().max(s.columns.len()).max(1);
    let colgap = d.u(22.0);
    let (ix, iw) = (x + pad, w - 2.0 * pad);
    let mut cw: Vec<f32> = (0..n).map(|c| s.columns.get(c).map_or(0.0, |h| d.width(&plain(h), desk::SMALL, true))).collect();
    for row in &s.rows {
        for (c, v) in row.iter().enumerate() {
            cw[c] = cw[c].max(val_w(d, v));
        }
    }
    // Too wide: the text columns give way (to a floor), then all of them.
    let total = cw.iter().sum::<f32>() + colgap * (n - 1) as f32;
    if total > iw {
        let floor = d.u(56.0);
        let give: f32 = (0..n).filter(|&c| !s.right.get(c).copied().unwrap_or(false)).map(|c| (cw[c] - floor).max(0.0)).sum();
        let over = total - iw;
        if give > 0.0 {
            for c in (0..n).filter(|&c| !s.right.get(c).copied().unwrap_or(false)) {
                cw[c] -= (cw[c] - floor).max(0.0) * (over / give).min(1.0);
            }
        }
        let total = cw.iter().sum::<f32>() + colgap * (n - 1) as f32;
        if total > iw {
            let k = (iw - colgap * (n - 1) as f32).max(0.0) / cw.iter().sum::<f32>().max(1.0);
            cw.iter_mut().for_each(|c| *c *= k);
        }
    }
    let xs: Vec<f32> = cw
        .iter()
        .scan(ix, |at, w| {
            let x = *at;
            *at += w + colgap;
            Some(x)
        })
        .collect();
    let right = |c: usize| s.right.get(c).copied().unwrap_or(false);
    let mut y = y;
    if !s.columns.is_empty() {
        let hh = d.u(32.0);
        for (c, h) in s.columns.iter().enumerate().take(n) {
            let t = d.fit(&plain(h), desk::SMALL, true, cw[c]);
            if right(c) {
                d.text_right(xs[c] + cw[c], y + hh / 2.0, &t, desk::SMALL, true, l.dim);
            } else {
                d.text(xs[c], y + hh / 2.0, &t, desk::SMALL, true, l.dim);
            }
        }
        y += hh;
    }
    let rh = d.u(36.0);
    for (k, row) in s.rows.iter().enumerate() {
        if k > 0 || !s.columns.is_empty() {
            d.row_line(x + d.u(1.0), x + w - d.u(1.0), y);
        }
        let q = Rect::new(x + d.u(5.0), y + d.u(3.0), w - d.u(10.0), rh - d.u(6.0));
        if mouse.is_some_and(|(mx, my)| q.contains(mx, my)) {
            d.fill(q, d.u(7.0), l.hover);
        }
        for (c, v) in row.iter().enumerate() {
            draw_val(d, xs[c], y + rh / 2.0, cw[c], v, right(c), if c == 0 { l.fg } else { desk::mix(l.fg, l.dim, 0.3) });
        }
        y += rh;
    }
    if s.more > 0 {
        d.row_line(x + d.u(1.0), x + w - d.u(1.0), y);
        d.text(ix, y + rh / 2.0, &format!("{} more row{}", s.more, if s.more == 1 { "" } else { "s" }), desk::SMALL, false, l.faint);
        y += rh;
    }
    y
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        serde_json::json!({
            "title": "Overnight",
            "status": "done",
            "summary": "Three runs; **one** crash found and fixed in `lexer.rs`.",
            "stats": [{"label": "Tests", "value": 254, "status": "ok"}, {"label": "Run time", "value": "3 h 12 m"}],
            "sections": [
                {"title": "What changed", "bullets": ["Parser handles `{}`", {"text": "Crash in lexer.rs", "status": "fixed"}]},
                {"title": "Runs", "columns": ["Run", "Time", "Result"], "rows": [["fuzz-1", "2h 10m", {"status": "ok", "text": "0 crashes"}], ["fuzz-2", 182, {"status": "failed", "text": "1 crash", "spark": [1, 3, 2]}]]},
                {"title": "Progress", "progress": [{"label": "Parser", "done": 8, "total": 10}, {"label": "Docs", "done": 100}]}
            ]
        })
    }

    /// The text drawn, in order.
    fn texts(d: &Desk) -> Vec<String> {
        d.ops.iter().filter_map(|o| if let desk::Op::Text { s, .. } = o { Some(s.clone()) } else { None }).collect()
    }

    #[test]
    fn a_report_is_read_into_its_parts() {
        let r = Report::new(&sample());
        assert_eq!((r.title.as_str(), r.status, r.stats.len(), r.sections.len()), ("Overnight", Some(Status::Ok), 2, 3));
        assert_eq!(r.stats[0].value.text, "254");
        let runs = &r.sections[1];
        assert_eq!(runs.right, [false, true, false], "a column of figures (\"2h 10m\", 182) is set right");
        assert_eq!((runs.rows[1][2].status, runs.rows[1][2].spark.len()), (Some(Status::Fail), 3));
        let p = &r.sections[2].progress;
        assert_eq!((p[0].said.as_str(), p[0].frac, p[0].status), ("8 / 10", 0.8, None));
        assert_eq!((p[1].said.as_str(), p[1].status), ("100%", Some(Status::Ok)), "done is ticked");
        assert_runs("a **b** `c d` e", &[("a ", Ink::Plain), ("b", Ink::Bold), (" ", Ink::Plain), ("c d", Ink::Code), (" e", Ink::Plain)]);
        assert_runs("a ` lone", &[("a ` lone", Ink::Plain)]);
        assert_runs("a``b", &[("ab", Ink::Plain)]);
        assert_eq!(number(1.0 / 3.0), "0.33");
    }

    #[test]
    fn a_report_copies_formatted_as_text_and_as_markdown() {
        let r = Report::new(&sample());
        let h = html(&r);
        assert!(h.starts_with("<meta charset=\"utf-8\"><p style="), "{h}");
        assert!(h.contains(">Overnight <span style=\"color:#1a7f37;background:#dafbe1"), "the status as a pill: {h}");
        assert!(h.contains("Three runs; <b>one</b> crash found and fixed in <code style="), "marks kept: {h}");
        assert!(h.contains("color:#1a7f37\">✓ 254</div>") && h.contains(">Run time</div>"), "figures as boxes: {h}");
        assert!(h.contains("<li style=\"margin:2px 0\"><span style=\"color:#1a7f37;font-weight:600\">✓</span> Crash in lexer.rs</li>"), "{h}");
        assert!(h.contains(">1 crash</span></td>") && h.contains(">8 / 10</td>"), "{h}");
        let t = text(&r);
        assert!(
            t.starts_with(
                "Overnight (Done)\nThree runs; one crash found and fixed in lexer.rs.\n\nTests: ✓ 254\nRun time: 3 h 12 m\n\nWhat changed\n------------\n• Parser handles {}\n✓ Crash in lexer.rs\n"
            ),
            "{t}"
        );
        assert!(t.contains("Run       Time  Result\n------  ------  ---------\nfuzz-1  2h 10m  0 crashes\nfuzz-2     182  1 crash\n"), "{t}");
        assert!(t.ends_with("Progress\n--------\nParser  8 / 10\nDocs      100%\n"), "{t}");
        let m = markdown(&r);
        assert!(m.starts_with("## Overnight · ✓ Done\n\nThree runs; **one** crash found and fixed in `lexer.rs`.\n\n| Tests | Run time |\n| --- | --- |\n| **✓ 254** | **3 h 12 m** |\n\n### What changed\n\n- Parser handles `{}`\n- ✓ Crash in lexer.rs\n"), "{m}");
        assert!(m.contains("| Run | Time | Result |\n| --- | ---: | --- |\n| fuzz-1 | 2h 10m | 0 crashes |") && m.ends_with("- Parser: 8 / 10\n- Docs: 100% ✓\n"), "{m}");
        // Its buttons, under it all.
        let mut f = desk::test_fonts();
        let look = Look::new(&crate::theme::palette(&crate::theme::Appearance::default()));
        let mut d = Desk::new(&mut f, look, 1.0);
        let mut acts = Vec::new();
        let h = lay(&mut d, &r, 0.0, 0.0, 900.0, None, &mut |q, a| acts.push((q, a)));
        assert_eq!(acts.iter().map(|a| a.1).collect::<Vec<_>>(), [Act::Copy(1), Act::Copy(0)]);
        assert!(acts.iter().all(|a| a.0.r() <= 900.5 && a.0.y + a.0.h <= h), "{acts:?} in {h}");
        act(&r, Act::Copy(0));
        assert!(r.copied.lock().unwrap().is_some_and(|c| c.1 == 0));
    }

    fn assert_runs(s: &str, want: &[(&str, Ink)]) {
        let got = runs(s);
        let same = got.len() == want.len() && got.iter().zip(want).all(|((t, i), (wt, wi))| t == wt && i == wi);
        assert!(same, "{s:?}: {got:?}");
    }

    #[test]
    fn it_draws_as_cards_and_its_height_follows_its_width() {
        let mut f = desk::test_fonts();
        let look = Look::new(&crate::theme::palette(&crate::theme::Appearance::default()));
        let r = Report::new(&sample());
        let mut d = Desk::new(&mut f, look, 1.0);
        let wide = lay(&mut d, &r, 0.0, 0.0, 900.0, None, &mut |_, _| {});
        let t = texts(&d);
        for want in ["Overnight", "Done", "254", "Tests", "What changed", "lexer.rs", "Parser handles", "Run", "fuzz-2", "1 crash", "8 / 10", "100%"] {
            assert!(t.iter().any(|s| s.contains(want)), "{want} in {t:?}");
        }
        assert!(!t.iter().any(|s| s.contains("**") || s.contains('`')), "marks aren't shown: {t:?}");
        let mut d = Desk::new(&mut f, look, 1.0);
        let narrow = lay(&mut d, &r, 0.0, 0.0, 260.0, None, &mut |_, _| {});
        assert!(narrow > wide, "narrower, taller: {narrow} vs {wide}");
        // Every bit of text stays inside the panel.
        for o in &d.ops {
            if let desk::Op::Text { x, .. } = o {
                assert!(*x >= 0.0 && *x < 260.0, "{o:?}");
            }
        }
    }

    #[test]
    fn claude_hears_back_only_that_it_was_shown() {
        let (said, bad) = reply(&serde_json::json!({"title": "Runs", "sections": [{"bullets": ["a"]}]}));
        assert!(!bad && said.contains("Runs") && said.contains("no need to repeat"));
        assert!(reply(&serde_json::json!({})).1);
    }
}
