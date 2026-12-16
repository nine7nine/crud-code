//! show_report: a report Claude fills in (a status, a summary, and sections of bullets, tables
//! and progress bars), drawn in the conversation as a panel: the status and summary on a line,
//! then the sections as tiles side by side, each folding to its title, a long one showing its
//! first rows until it's opened. It's drawn from the call's input, so a resumed conversation
//! shows it again.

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
/// A section's bullets, rows and bars shown before the rest wait behind "Show N more".
const SHOWN: usize = 12;
/// A section this short (in lines) starts open, if Claude didn't say which do…
const SHORT: usize = 6;
/// …as long as those open come to no more than this.
const OPEN_ROWS: usize = 16;
/// A sparkline's values at most.
const MOST_SPARK: usize = 40;
/// A chart's points (or bars) at most.
const MOST_POINTS: usize = 400;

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
                "spark": {"type": "array", "items": {"type": "number"}, "description": "Sparkline values."}
            }}
        ]
    });
    serde_json::json!({
        "name": "show_report",
        "description": "Show a report: a status, a summary, and sections (bullets, tables, progress, trees, charts) as bars that open. Only to sum up long work with several parts (an overnight run, rounds of builds and tests, benchmarks); a short answer reads better as text. Cells and bullets can carry a status, bar or sparkline; text takes **bold** and `code`.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "title": {"type": "string"},
                "status": status(),
                "summary": {"type": "string", "description": "One or two sentences: the outcome."},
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
                    }, "required": ["label", "done"]}},
                    "tree": {"type": "array", "description": "A hierarchy: strings, or {text, value, status, bar, children}.", "items": {"anyOf": [{"type": "string"}, {"type": "object"}]}},
                    "chart": {"type": "object", "description": "kind line or bars (left out: bars up to 12 points), labels, series [{name, values}], unit.", "properties": {
                        "kind": {"type": "string", "enum": ["line", "bars"]},
                        "labels": {"type": "array", "items": {"type": ["string", "number"]}},
                        "series": {"type": "array", "items": {"type": "object", "properties": {"name": {"type": "string"}, "values": {"type": "array", "items": {"type": ["number", "null"]}}}}},
                        "unit": {"type": "string"}
                    }},
                    "open": {"type": "boolean", "description": "Open at first (left out everywhere: the short ones open)."}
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
    if title.is_empty() && !has("summary") && !has("sections") {
        return ("Nothing to show: give a title and a summary or sections.".into(), true);
    }
    (format!("Shown to the user: the report \"{title}\". They read it in the conversation, so there's no need to repeat or sum it up."), false)
}

/// The call's header: its title.
pub fn title(input: &Value) -> String {
    plain(input.get("title").and_then(Value::as_str).unwrap_or(""))
}

#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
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
    pub(crate) fn mark(self) -> &'static str {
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
pub(crate) fn plain(s: &str) -> String {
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
    /// Shown open at first.
    open: bool,
    /// What its bar shows of it, closed (else a glimpse of its rows or bullets).
    preview: String,
    /// Things within things, in order, each with how deep it is.
    tree: Vec<Node>,
    chart: Option<Chart>,
}

/// A tree's node: how deep, its words, its value (words, a mark, a bar), whether it holds others.
#[derive(Debug)]
struct Node {
    depth: usize,
    text: String,
    value: Val,
    parent: bool,
}

/// Figures drawn: a line over time, or bars side by side.
#[derive(Debug)]
struct Chart {
    line: bool,
    labels: Vec<String>,
    series: Vec<(String, Vec<f64>)>,
    unit: String,
}

impl Chart {
    /// Its points (or bars) along.
    fn len(&self) -> usize {
        self.series.iter().map(|s| s.1.len()).max().unwrap_or(0)
    }
    /// The `i`-th label (or its number).
    fn label(&self, i: usize) -> String {
        self.labels.get(i).cloned().unwrap_or_else(|| (i + 1).to_string())
    }
    fn said(&self, v: f64) -> String {
        if v.is_nan() {
            return "–".into();
        }
        let n = number(v);
        if self.unit.is_empty() {
            n
        } else if self.unit == "%" {
            format!("{n}%")
        } else {
            format!("{n} {}", self.unit)
        }
    }
    /// Lines (rows) it takes, about.
    fn rows(&self) -> usize {
        if self.line { 7 } else { self.len() }
    }
    /// As a table: a label, then each series' value.
    fn table(&self) -> (Vec<(String, bool)>, Vec<copy::Row>) {
        let mut cols = vec![(String::new(), false)];
        cols.extend(self.series.iter().enumerate().map(|(j, s)| (if s.0.is_empty() { format!("{}", j + 1) } else { s.0.clone() }, true)));
        let rows =
            (0..self.len()).map(|i| (false, std::iter::once((self.label(i), None)).chain(self.series.iter().map(|s| (self.said(s.1.get(i).copied().unwrap_or(f64::NAN)), None))).collect())).collect();
        (cols, rows)
    }
}

/// A tree's nodes from `v` (strings, or {text, value, status, bar, children}), at `depth`, into
/// `out`, as many as `left` allows.
fn nodes(v: Option<&Value>, depth: usize, out: &mut Vec<Node>, left: &mut usize) {
    for n in v.and_then(Value::as_array).into_iter().flatten() {
        if *left == 0 {
            return;
        }
        let (text, value, kids) = match n {
            Value::String(t) => (t.trim().to_string(), Val::default(), None),
            Value::Object(o) => {
                let v = serde_json::json!({"value": o.get("value").cloned().unwrap_or(Value::Null), "status": o.get("status").cloned().unwrap_or(Value::Null), "bar": o.get("bar").cloned().unwrap_or(Value::Null)});
                (o.get("text").and_then(Value::as_str).unwrap_or("").trim().to_string(), Val::of(&v), o.get("children"))
            }
            _ => continue,
        };
        *left -= 1;
        let at = out.len();
        out.push(Node { depth, text, value, parent: false });
        if depth < 8 {
            nodes(kids, depth + 1, out, left);
            out[at].parent = out.len() > at + 1;
        }
    }
}

/// A chart from `v`: {kind, labels, series: [{name, values}], unit} (or a bare `values`).
fn chart_of(v: &Value) -> Option<Chart> {
    let o = v.as_object()?;
    let figs = |a: Option<&Value>| -> Vec<f64> { a.and_then(Value::as_array).into_iter().flatten().take(MOST_POINTS).map(|v| v.as_f64().filter(|f| f.is_finite()).unwrap_or(f64::NAN)).collect() };
    let mut series: Vec<(String, Vec<f64>)> = o
        .get("series")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(6)
        .map(|s| (s.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string(), figs(s.get("values"))))
        .filter(|s| s.1.iter().any(|v| !v.is_nan()))
        .collect();
    if series.is_empty() {
        let v = figs(o.get("values"));
        if v.iter().any(|v| !v.is_nan()) {
            series.push((String::new(), v));
        }
    }
    if series.is_empty() {
        return None;
    }
    let labels: Vec<String> = o
        .get("labels")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(MOST_POINTS)
        .map(|l| match l {
            Value::String(s) => s.trim().to_string(),
            Value::Number(n) => number(n.as_f64().unwrap_or(0.0)),
            _ => String::new(),
        })
        .collect();
    let n = series.iter().map(|s| s.1.len()).max().unwrap_or(0);
    let line = match o.get("kind").and_then(Value::as_str) {
        Some("line") => true,
        Some("bars") => false,
        _ => n > 12,
    };
    let unit = o.get("unit").and_then(Value::as_str).unwrap_or("").trim().to_string();
    Some(Chart { line, labels, series, unit })
}

impl Section {
    fn has_body(&self) -> bool {
        !self.text.trim().is_empty() || !self.bullets.is_empty() || !self.rows.is_empty() || !self.columns.is_empty() || !self.progress.is_empty() || !self.tree.is_empty() || self.chart.is_some()
    }
    /// Its bullets, rows, bars and nodes (a chart: about the rows it takes).
    fn items(&self) -> usize {
        self.bullets.len() + self.rows.len() + self.progress.len() + self.tree.len() + self.chart.as_ref().map_or(0, Chart::rows)
    }
    /// About how many lines it takes, open.
    fn size(&self) -> usize {
        self.items() + self.text.lines().filter(|l| !l.trim().is_empty()).map(|l| 1 + l.chars().count() / 120).sum::<usize>() + usize::from(!self.columns.is_empty())
    }
    /// Long: its items scroll in a window as tall as its first SHOWN.
    fn long(&self) -> bool {
        self.items() > SHOWN + 1
    }
    /// The worst its marks say, if a failure or a warning.
    fn worst(&self) -> Option<Status> {
        let marks =
            self.bullets.iter().map(|b| b.status).chain(self.rows.iter().flatten().map(|v| v.status)).chain(self.progress.iter().map(|p| p.status)).chain(self.tree.iter().map(|n| n.value.status));
        let mut worst = None;
        for m in marks.flatten() {
            match m {
                Status::Fail => return Some(Status::Fail),
                Status::Warn => worst = Some(Status::Warn),
                _ => {}
            }
        }
        worst
    }
    /// Anything to show at all.
    fn shows(&self) -> bool {
        !self.title.is_empty() || self.has_body()
    }
}

/// What the user did to it: copied it, opened or closed sections, scrolled long ones.
#[derive(Debug, Default)]
struct View {
    /// Copied (formatted: 0, Markdown: 1), when: its button says so a moment.
    copied: Option<(Instant, u8)>,
    /// Sections the other way from how they start (closed; a report's only one, open).
    flipped: Vec<usize>,
    /// Those that fold, as they start (each one's number, and whether it starts open), as last
    /// drawn: what "Expand" and "Collapse" turn.
    starts: Vec<(usize, bool)>,
    scrolls: crate::bars::Scrolls,
}

#[derive(Debug)]
pub struct Report {
    title: String,
    status: Option<Status>,
    /// Its status as the call said it ("Healthy", "Expiring"), if a short word.
    said: String,
    summary: String,
    sections: Vec<Section>,
    pub fit: crate::panel::Fit,
    view: Mutex<View>,
    /// What it was made from (to send to another computer's window).
    pub spec: Value,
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
    /// Its status's word: as the call said it, or the status's own.
    fn word(&self, s: Status) -> String {
        if self.said.is_empty() { s.word().to_string() } else { self.said.clone() }
    }

    pub fn new(input: &Value) -> Report {
        let s = |v: Option<&Value>| v.and_then(Value::as_str).map(str::trim).unwrap_or("").to_string();
        let mut left = MOST_ROWS;
        let mut sections = Vec::new();
        let mut said_open = false;
        for v in input.get("sections").and_then(Value::as_array).into_iter().flatten() {
            if left == 0 {
                break;
            }
            let mut sec =
                Section { title: s(v.get("title")), text: s(v.get("text")), open: v.get("open").and_then(Value::as_bool).unwrap_or(false), preview: s(v.get("preview")), ..Section::default() };
            said_open |= v.get("open").is_some_and(Value::is_boolean);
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
            // (Columns none of them named: no header.)
            if sec.columns.iter().all(|c| c.trim().is_empty()) {
                sec.columns.clear();
            }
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
            nodes(v.get("tree"), 0, &mut sec.tree, &mut left);
            sec.chart = v.get("chart").and_then(chart_of);
            sections.push(sec);
        }
        // Nobody said which start open: the short ones do, as far as about a screenful.
        if !said_open {
            let mut room = OPEN_ROWS;
            for sec in sections.iter_mut().filter(|s| !s.title.is_empty() && s.has_body()) {
                let n = sec.size();
                if n <= SHORT && n <= room {
                    sec.open = true;
                    room -= n;
                }
            }
        }
        Report {
            spec: input.clone(),
            title: s(input.get("title")),
            status: Status::of(input.get("status")),
            said: input
                .get("status")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|w| w.chars().count() <= 12 && Status::parse(w).is_some())
                .map(|w| match w.to_lowercase().as_str() {
                    "ok" => "OK".to_string(),
                    w => w[..1].to_uppercase() + &w[1..],
                })
                .unwrap_or_default(),
            summary: s(input.get("summary")),
            sections,
            fit: crate::panel::Fit::default(),
            view: Mutex::new(View::default()),
        }
    }

    /// Rows it might take `cols` cells wide, before it's drawn and known (as it first shows: its
    /// sections closed, an only one open).
    pub fn guess(&self, cols: i32) -> usize {
        let cols = cols.max(20) as f32;
        // (A line of its text is about a row, a character of it about 0.68 of a cell.)
        let lines = |s: &str, room: f32| (s.chars().count() as f32 * 0.68 / room.max(8.0)).ceil().max(1.0);
        let shown: Vec<&Section> = self.sections.iter().filter(|s| s.shows()).collect();
        let mut r: f32 = 1.9;
        if !self.summary.is_empty() {
            r = r.max(0.6 + lines(&self.summary, cols * 0.7)) + 0.5;
        }
        let room = cols - 6.0;
        for s in &shown {
            r += if s.title.is_empty() { 0.0 } else { 1.6 };
            if s.has_body() && (shown.len() == 1 || s.open || s.title.is_empty()) {
                r += 0.4 + s.text.split('\n').filter(|p| !p.trim().is_empty()).map(|p| lines(p, room)).sum::<f32>();
                // (A long one: its first SHOWN, in its window.)
                let mut left = if s.long() { SHOWN } else { s.items() };
                r += s.bullets.iter().take(left).map(|b| lines(&b.text, room - 2.0) + 0.15).sum::<f32>();
                left = left.saturating_sub(s.bullets.len());
                r += s.rows.len().min(left) as f32 * 1.3 + if s.columns.is_empty() { 0.0 } else { 1.1 };
                left = left.saturating_sub(s.rows.len());
                r += s.progress.len().min(left) as f32 * 1.4;
                left = left.saturating_sub(s.progress.len());
                r += s.tree.len().min(left) as f32 * 1.3;
                r += s.chart.as_ref().map_or(0.0, |c| if c.line { 9.0 } else { c.len() as f32 * 1.4 });
            }
        }
        (r + 0.8).ceil() as usize
    }
}

// ---------------------------------------------------------------------------- text, marks ---

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Ink {
    Plain,
    Bold,
    Code,
}

/// `s` in runs, its **bold** and `code` apart.
pub(crate) fn runs(s: &str) -> Vec<(String, Ink)> {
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
pub(crate) type Line = Vec<(f32, String, Ink)>;

fn code_pad(d: &Desk) -> f32 {
    d.u(4.0)
}

fn piece_w(d: &mut Desk, t: &str, ink: Ink, pt: f32) -> f32 {
    d.width(t, pt, ink == Ink::Bold) + if ink == Ink::Code { 2.0 * code_pad(d) } else { 0.0 }
}

/// `s` wrapped to `max` pixels at `pt` (a word too long for a line cut short).
pub(crate) fn wrap(d: &mut Desk, s: &str, pt: f32, max: f32) -> Vec<Line> {
    let space = d.width(" ", pt, false);
    let mut lines: Vec<Line> = Vec::new();
    let mut line: Line = Vec::new();
    let mut x = 0.0;
    for word in words(s) {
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

/// The widest word in `s`: as narrow as it wraps without cutting one.
fn widest_word(d: &mut Desk, s: &str, pt: f32) -> f32 {
    words(s).iter().map(|w| w.iter().map(|(t, ink)| piece_w(d, t, *ink, pt)).sum::<f32>()).fold(0.0, f32::max)
}

/// `s`'s words, each perhaps in pieces of different inks ("`a.rs`,").
fn words(s: &str) -> Vec<Vec<(String, Ink)>> {
    let mut words: Vec<Vec<(String, Ink)>> = Vec::new();
    let mut open = false;
    for (text, ink) in runs(s) {
        // A short piece of code stays whole, on one pill.
        let pieces: Vec<&str> = if ink == Ink::Code && text.chars().count() <= 40 { vec![text.trim()] } else { text.split(' ').collect() };
        for (k, piece) in pieces.into_iter().enumerate() {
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
    words
}

/// A line's width.
pub(crate) fn line_w(d: &mut Desk, line: &Line, pt: f32) -> f32 {
    line.last().map_or(0.0, |(x, t, ink)| x + piece_w(d, t, *ink, pt))
}

/// A line of pieces at (x, cy): plain and bold in `fg`, code on a pill in the accent.
pub(crate) fn draw_line(d: &mut Desk, x: f32, cy: f32, line: &Line, pt: f32, fg: u32) {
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

/// A wrapped line's pitch: closer than lines apart, so a wrapped cell or bullet reads as one.
pub(crate) fn tight(d: &mut Desk) -> f32 {
    (d.line_h(desk::BODY) * 1.02).round()
}

/// Text's line pitch at `pt`.
pub(crate) fn pitch(d: &mut Desk, pt: f32) -> f32 {
    (d.line_h(pt) * crate::bars::LINE).round()
}

/// A status mark on a soft disc (radius `r`); none: a small dot.
fn badge(d: &mut Desk, cx: f32, cy: f32, st: Option<Status>, r: f32, pt: f32) {
    let l = d.look;
    let Some(st) = st else {
        let s = d.u(2.5).max(2.0);
        d.fill(Rect::new(cx - s, cy - s, 2.0 * s, 2.0 * s), s, l.faint);
        return;
    };
    crate::bars::badge(d, cx, cy, st.mark(), st.colour(&l), r, pt);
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
        parts.push(d.u(CELL_BAR));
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

/// What goes before a cell's text: its mark, bar and sparkline, with the gaps after them.
fn val_lead(d: &Desk, v: &Val) -> f32 {
    let gap = d.u(8.0);
    let mut w = 0.0;
    if v.status.is_some() {
        w += d.u(16.0) + gap;
    }
    if v.bar.is_some() {
        w += d.u(CELL_BAR) + gap;
    }
    if !v.spark.is_empty() {
        w += spark_w(d, v.spark.len()) + gap;
    }
    w
}

/// A cell's lines in a column `w` wide: its text wraps (one set right stays one line if it fits).
fn val_lines(d: &mut Desk, v: &Val, w: f32, right: bool) -> usize {
    if v.text.is_empty() || (right && val_w(d, v) <= w + 0.5) {
        return 1;
    }
    let room = (w - val_lead(d, v)).max(d.u(12.0));
    wrap(d, &v.text, desk::BODY, room).len()
}

/// A cell at x, its first line centred on `cy`, `w` wide (set right if `right` and it fits): its
/// text wraps, a line apart.
#[allow(clippy::too_many_arguments)]
fn draw_val(d: &mut Desk, x: f32, cy: f32, w: f32, bw: f32, v: &Val, right: bool, fg: u32, bp: f32) {
    let l = d.look;
    let need = val_w(d, v) + if v.bar.is_some() { bw - d.u(CELL_BAR) } else { 0.0 };
    let gap = d.u(8.0);
    let mut cx = if right && need < w { x + w - need } else { x };
    let c = v.status.map_or(l.accent, |s| s.colour(&l));
    if v.status.is_some() {
        badge(d, cx + d.u(7.0), cy, v.status, d.u(7.0), desk::SMALL);
        cx += d.u(16.0) + gap;
    }
    if let Some(f) = v.bar {
        bar(d, cx, cy, bw, d.u(6.0), f, c);
        cx += bw + gap;
    }
    if !v.spark.is_empty() {
        spark(d, cx, cy, d.u(16.0), &v.spark, desk::mix(c, l.card, 0.15));
        cx += spark_w(d, v.spark.len()) + gap;
    }
    if !v.text.is_empty() {
        for (j, line) in wrap(d, &v.text, desk::BODY, (x + w - cx).max(d.u(12.0))).iter().enumerate() {
            draw_line(d, cx, cy + j as f32 * bp, line, desk::BODY, fg);
        }
    }
}

/// What's drawn since `mark` goes over a card at `r` (drawn now, under it).
pub(crate) fn under_card(d: &mut Desk, mark: usize, r: Rect) {
    crate::bars::under_card(d, mark, r);
}

// -------------------------------------------------------------------------------- copying ---

/// Its ** and ` marks as HTML: bold, and code in a monospaced font on a grey ground.
pub(crate) fn marks_html(s: &str) -> String {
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

/// As HTML with its styles inline, for mail, Teams, ITGlue and documents.
pub fn html(r: &Report) -> String {
    let font = copy::FONT;
    let mut h = String::from("<meta charset=\"utf-8\">");
    if !r.title.is_empty() || r.status.is_some() {
        let pill = r.status.map_or(String::new(), |s| format!(" {}", copy::pill(&r.word(s), s)));
        h.push_str(&format!("<p style=\"{font};font-size:18px;font-weight:600;margin:0 0 6px 0\">{}{pill}</p>", marks_html(&r.title)));
    }
    if !r.summary.is_empty() {
        h.push_str(&format!("<p style=\"{font};margin:0 0 12px 0\">{}</p>", marks_html(&r.summary)));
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
        for n in &s.tree {
            let v = if n.value.text.is_empty() { String::new() } else { format!(" <span style=\"color:{}\">{}</span>", copy::DIM, marks_html(&n.value.text)) };
            h.push_str(&format!("<div style=\"{font};margin:1px 0 1px {}px\">{}{v}</div>", n.depth * 18, marks_html(&n.text)));
        }
        if let Some(c) = &s.chart {
            let (cols, rows) = c.table();
            h.push_str(&copy::html_table(&cols, true, &rows));
        }
    }
    h
}

/// As plain text (for what can't take HTML).
pub fn text(r: &Report) -> String {
    let mut out: Vec<String> = Vec::new();
    if !r.title.is_empty() || r.status.is_some() {
        out.push(match r.status {
            Some(s) if !r.title.is_empty() => format!("{} ({})", plain(&r.title), r.word(s)),
            Some(s) => r.word(s),
            None => plain(&r.title),
        });
    }
    if !r.summary.is_empty() {
        out.push(plain(&r.summary));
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
        out.extend(s.tree.iter().map(|n| format!("{}{}{}", "  ".repeat(n.depth), plain(&n.text), if n.value.text.is_empty() { String::new() } else { format!("  {}", plain(&n.value.text)) })));
        if let Some(c) = &s.chart {
            let (cols, rows) = c.table();
            out.extend(copy::text_table(&cols, true, &rows));
        }
    }
    out.join("\n").trim().to_string() + "\n"
}

/// As Markdown (its own ** and ` marks kept).
pub fn markdown(r: &Report) -> String {
    let md = |s: &str| clean(s);
    let mut out: Vec<String> = Vec::new();
    if !r.title.is_empty() || r.status.is_some() {
        let status = r.status.map_or(String::new(), |s| format!(" · {} {}", s.mark(), r.word(s)));
        out.push(format!("## {}{status}", md(&r.title)).replace("##  · ", "## "));
    }
    if !r.summary.is_empty() {
        out.push(String::new());
        out.push(md(&r.summary));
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
        out.extend(s.tree.iter().map(|n| format!("{}- {}{}", "  ".repeat(n.depth), md(&n.text), if n.value.text.is_empty() { String::new() } else { format!(": {}", md(&n.value.text)) })));
        if let Some(c) = &s.chart {
            out.push(String::new());
            let (cols, rows) = c.table();
            out.extend(copy::md_table(&cols, &rows));
        }
    }
    let mut text = out.join("\n");
    while text.contains("\n\n\n") {
        text = text.replace("\n\n\n", "\n\n");
    }
    text.trim().to_string() + "\n"
}

/// The wheel over long section `k`: whether it scrolled.
pub fn scroll(r: &Report, k: u16, lines: f32) -> bool {
    r.view.lock().is_ok_and(|mut v| v.scrolls.wheel(k as usize, lines))
}

/// A click on it: a copy button says so a moment; a section folds or opens.
pub fn act(r: &Report, a: Act) {
    let Ok(mut v) = r.view.lock() else { return };
    match a {
        Act::Copy(k) => v.copied = Some((Instant::now(), k)),
        Act::Fold(k) => crate::bars::flip(&mut v.flipped, k as usize),
        Act::All => {
            let starts = std::mem::take(&mut v.starts);
            crate::bars::all(&starts, &mut v.flipped);
            v.starts = starts;
        }
        _ => {}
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

use crate::bars::{HUES, PAD};
/// Between a table's columns.
const COL_GAP: f32 = 18.0;

/// The report drawn from (x, top), `w` wide (`mouse`: the pointer, if over it): its height.
fn lay(d: &mut Desk, rep: &Report, x: f32, top: f32, w: f32, mouse: Option<(f32, f32)>, hit: &mut dyn FnMut(Rect, Act)) -> f32 {
    let l = d.look;
    let bp = pitch(d, desk::BODY);
    let (copied, flipped, offs): (_, _, Vec<f32>) = match rep.view.lock() {
        Ok(v) => (v.copied, v.flipped.clone(), (0..rep.sections.len()).map(|k| v.scrolls.off(k, d.s)).collect()),
        Err(_) => (None, Vec::new(), vec![0.0; rep.sections.len()]),
    };
    // Its sections, and how each starts: closed, but a report's only one, and those Claude (or,
    // if it didn't say, their shortness) opened.
    let shown: Vec<usize> = (0..rep.sections.len()).filter(|&k| rep.sections[k].shows()).collect();
    let alone = shown.len() == 1;
    let starts: Vec<(usize, bool)> = shown.iter().filter(|&&k| !rep.sections[k].title.is_empty() && rep.sections[k].has_body()).map(|&k| (k, alone || rep.sections[k].open)).collect();
    // Its status and summary, the buttons beside them (its title is the call's own line).
    let y = top + d.u(2.0);
    let bh = d.u(30.0);
    let bx = copy::buttons(d, x + w, y, copied, mouse, true, hit);
    let bx = crate::bars::all_button(d, x + d.u(160.0), bx - d.u(8.0), y, &starts, &flipped, mouse, hit) + d.u(8.0);
    let cy = y + bh / 2.0;
    let mut sx = x + d.u(2.0);
    if let Some(s) = rep.status {
        let word = rep.word(s);
        let pw = d.width(&word, desk::SMALL, true) + d.u(20.0);
        crate::bars::pill(d, sx + pw, cy, &word, s.colour(&l));
        sx += pw + d.u(10.0);
    }
    let mut bottom = y + bh;
    if !rep.summary.is_empty() {
        let room = bx - d.u(16.0) - sx;
        let (lx, lw, mut ly) = if room >= d.u(140.0) { (sx, room, cy - bp / 2.0) } else { (x + d.u(2.0), w - d.u(4.0), bottom + d.u(4.0)) };
        for line in wrap(d, &rep.summary, desk::BODY, lw) {
            draw_line(d, lx, ly + bp / 2.0, &line, desk::BODY, l.fg);
            ly += bp;
        }
        bottom = bottom.max(ly);
    }
    // The sections in one card, each a bar: a click opens it under its bar, or closes it.
    if shown.is_empty() {
        return bottom + d.u(4.0) - top;
    }
    let pad = d.u(PAD);
    let lead = shown.iter().map(|&k| bar_w(d, &rep.sections[k])).fold(0.0, f32::max).min((w - 2.0 * pad) * 0.4);
    let card_top = bottom + d.u(8.0);
    let mark = d.ops.len();
    let mut y = card_top;
    let mut rooms = Vec::new();
    let cols = shared_cols(d, rep, &shown, w);
    for (j, &k) in shown.iter().enumerate() {
        let open = (alone || rep.sections[k].open) != flipped.contains(&k);
        y = section(d, &rep.sections[k], k, HUES[j % HUES.len()], x, y, w, open.then_some(offs[k]), lead, cols[k].as_deref(), mouse, hit, &mut rooms);
    }
    if let Ok(mut v) = rep.view.lock() {
        for (k, most) in rooms {
            v.scrolls.room(k, most, d.s);
        }
        v.starts = starts;
    }
    y += d.u(3.0);
    under_card(d, mark, Rect::new(x, card_top, w, y - card_top));
    y + d.u(4.0) - top
}

/// A section's title and count, as its bar shows them.
fn bar_w(d: &mut Desk, s: &Section) -> f32 {
    if s.title.is_empty() {
        return 0.0;
    }
    let n = s.items() + s.more;
    d.width(&plain(&s.title), desk::BODY, true) + if n > 1 { d.u(8.0) + d.width(&n.to_string(), desk::SMALL, false) } else { 0.0 } + if s.worst().is_some() { d.u(22.0) } else { 0.0 }
}

/// What a closed section's bar says of it: its table's first column, its bullets, its bars.
fn preview(s: &Section) -> String {
    if !s.preview.is_empty() {
        return plain(&s.preview);
    }
    if !s.rows.is_empty() {
        // Names and values (no header): each with its value.
        if s.columns.is_empty() && s.right.len() >= 2 {
            let pairs = s.rows.iter().map(|r| r.iter().map(|v| plain(&v.text)).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" "));
            return pairs.filter(|p| !p.is_empty()).collect::<Vec<_>>().join("  ·  ");
        }
        // Each row's first words, from its first column that isn't figures (a "#" says little).
        let c = (0..s.right.len()).find(|&c| !s.right[c]).unwrap_or(0);
        let keys = s.rows.iter().filter_map(|r| r.iter().skip(c).map(|v| plain(&v.text)).find(|t| !t.is_empty()));
        return keys.collect::<Vec<_>>().join(", ");
    }
    if !s.bullets.is_empty() {
        return s.bullets.iter().map(|b| plain(&b.text)).collect::<Vec<_>>().join("  ·  ");
    }
    if !s.progress.is_empty() {
        return s.progress.iter().map(|p| format!("{} {}", plain(&p.label), p.said)).collect::<Vec<_>>().join(", ");
    }
    if !s.tree.is_empty() {
        return s
            .tree
            .iter()
            .filter(|n| n.depth == 0)
            .map(|n| if n.value.text.is_empty() { plain(&n.text) } else { format!("{} {}", plain(&n.text), plain(&n.value.text)) })
            .collect::<Vec<_>>()
            .join("  ·  ");
    }
    if let Some(c) = &s.chart {
        if !c.line {
            return (0..c.len()).map(|i| format!("{} {}", c.label(i), c.said(c.series[0].1.get(i).copied().unwrap_or(f64::NAN)))).collect::<Vec<_>>().join("  ·  ");
        }
        let all = || c.series.iter().flat_map(|s| s.1.iter().copied()).filter(|v| !v.is_nan());
        let (lo, hi) = (all().fold(f64::MAX, f64::min), all().fold(f64::MIN, f64::max));
        let names: Vec<&str> = c.series.iter().map(|s| s.0.as_str()).filter(|n| !n.is_empty()).collect();
        let what = if names.is_empty() { format!("{} points", c.len()) } else { names.join(", ") };
        return format!("{what}  ·  {} to {}", c.said(lo), c.said(hi));
    }
    plain(s.text.lines().find(|p| !p.trim().is_empty()).unwrap_or(""))
}

/// Section `k` from `top` in the report's card at `x`, `w` wide: its bar (a chevron, its title
/// and count; closed, the worst of its marks and a glimpse of it from `lead` along), then, open
/// (`open`: how far its list is scrolled), what it holds; how far a long one's list can scroll
/// goes in `rooms`. The y after it.
#[allow(clippy::too_many_arguments)]
fn section(
    d: &mut Desk,
    s: &Section,
    k: usize,
    hue: u32,
    x: f32,
    top: f32,
    w: f32,
    open: Option<f32>,
    lead: f32,
    cols: Option<&[Col]>,
    mouse: Option<(f32, f32)>,
    hit: &mut dyn FnMut(Rect, Act),
    rooms: &mut Vec<(usize, f32)>,
) -> f32 {
    let l = d.look;
    let pad = d.u(PAD);
    let ix = x + pad;
    let tx = ix + d.u(18.0);
    let body = s.has_body();
    let off = open.unwrap_or(0.0);
    let open = body && (open.is_some() || s.title.is_empty());
    let mut y = top + d.u(3.0);
    if !s.title.is_empty() {
        let title = plain(&s.title);
        let worst = s.worst().map(|w| (w.mark(), w.colour(&l)));
        let glimpse = if open || !body { String::new() } else { preview(s) };
        let b = crate::bars::Bar { title: &title, sub: "", count: s.items() + s.more, worst, tail: &[], preview: &glimpse, hue, open, folds: body };
        let (q, under) = crate::bars::bar(d, &b, x, top, w, lead, mouse);
        if body {
            hit(q, Act::Fold(k.min(u16::MAX as usize) as u16));
        }
        y = under;
    }
    if open {
        // (Under its title, and as far in.)
        let inset = if s.title.is_empty() { 0.0 } else { tx - ix };
        y = contents(d, s, k, x + inset, y, w - inset, off, cols, mouse, hit, rooms);
    }
    y
}

/// What section `k` holds, from `top` between `x` and `x + w` (padded): its text, bullets, table
/// and bars; a long one's in a window as tall as its first SHOWN, scrolled `off` (a table's
/// names stay over it), how far it can go put in `rooms`. The y after it.
#[allow(clippy::too_many_arguments)]
fn contents(
    d: &mut Desk,
    s: &Section,
    k: usize,
    x: f32,
    top: f32,
    w: f32,
    off: f32,
    cols: Option<&[Col]>,
    mouse: Option<(f32, f32)>,
    hit: &mut dyn FnMut(Rect, Act),
    rooms: &mut Vec<(usize, f32)>,
) -> f32 {
    let l = d.look;
    let pad = d.u(PAD);
    let bp = pitch(d, desk::BODY);
    let lp = tight(d);
    let (ix, iw) = (x + pad, w - 2.0 * pad);
    let mut y = top + d.u(if s.title.is_empty() { 8.0 } else { 0.0 });
    let total = s.items();
    if !s.text.trim().is_empty() {
        for para in s.text.split('\n').filter(|p| !p.trim().is_empty()) {
            for line in wrap(d, para, desk::BODY, iw) {
                draw_line(d, ix, y + bp / 2.0, &line, desk::BODY, l.fg);
                y += bp;
            }
        }
        if total > 0 {
            y += d.u(6.0);
        }
    }
    let long = s.long();
    let off = if long { off } else { 0.0 };
    // A long table alone: its names stay put over its rows.
    let names_apart = long && s.bullets.is_empty() && !s.columns.is_empty();
    if names_apart {
        y = table(d, s, cols, x, y, w, true, false, 0, mouse).0;
    }
    let win_top = y;
    let mark = d.ops.len();
    // (In the window, the pointer only where it shows.)
    let m = if long { mouse.filter(|&(_, my)| my >= win_top) } else { mouse };
    y -= off;
    // Where its first SHOWN end: the window's foot.
    let mut cut: Option<f32> = None;
    let mut count = 0;
    // Bullets: a mark (its status, or a dot), then the text.
    let tx = ix + d.u(20.0);
    for b in &s.bullets {
        let lines = wrap(d, &b.text, desk::BODY, ix + iw - tx);
        badge(d, ix + d.u(7.0), y + bp / 2.0, b.status, d.u(7.0), desk::SMALL);
        for (j, line) in lines.iter().enumerate() {
            draw_line(d, tx, y + bp / 2.0 + j as f32 * lp, line, desk::BODY, l.fg);
        }
        y += bp + (lines.len() - 1) as f32 * lp + d.u(3.0);
        count += 1;
        if count == SHOWN {
            cut = Some(y);
        }
    }
    if !s.rows.is_empty() || (!s.columns.is_empty() && !names_apart) {
        if !s.bullets.is_empty() {
            y += d.u(6.0);
        }
        let (ny, at) = table(d, s, cols, x, y, w, !names_apart, true, SHOWN.saturating_sub(count), m);
        y = ny;
        cut = cut.or(at);
        count += s.rows.len();
    }
    if !s.progress.is_empty() {
        let lw = s.progress.iter().map(|p| d.width(&plain(&p.label), desk::BODY, false)).fold(0.0, f32::max).min(iw * 0.38);
        let vw = s.progress.iter().map(|p| d.width(&p.said, desk::BODY, false)).fold(0.0, f32::max) + d.u(24.0);
        for p in &s.progress {
            let rh = bp + d.u(8.0);
            let cy = y + rh / 2.0;
            let label = d.fit(&plain(&p.label), desk::BODY, false, lw);
            d.text(ix, cy, &label, desk::BODY, false, l.fg);
            let done = p.status == Some(Status::Ok);
            let c = p.status.map_or(l.accent, |st| st.colour(&l));
            let (bx, br) = (ix + lw + d.u(14.0), ix + iw - vw - d.u(10.0));
            if br > bx + d.u(20.0) {
                bar(d, bx, cy, br - bx, d.u(6.0), p.frac, c);
            }
            d.text_right(ix + iw - d.u(22.0), cy, &p.said, desk::BODY, done, if done { c } else { l.dim });
            if let Some(st) = p.status.filter(|s| !matches!(s, Status::Info | Status::Running)) {
                badge(d, ix + iw - d.u(7.0), cy, Some(st), d.u(7.0), desk::SMALL);
            }
            y += rh;
            count += 1;
            if count == SHOWN {
                cut = Some(y);
            }
        }
    }
    // A tree: each node under its parent, a guide for each level, its value at the right.
    if !s.tree.is_empty() {
        if count > 0 {
            y += d.u(6.0);
        }
        let ind = d.u(18.0);
        let vw = s.tree.iter().map(|n| val_w(d, &n.value)).fold(0.0, f32::max).min(iw * 0.45);
        let guide = desk::mix(l.card, l.fg, if l.light { 0.14 } else { 0.16 });
        let soft = desk::mix(l.fg, l.dim, 0.3);
        for n in &s.tree {
            let rh = bp + d.u(6.0);
            let cy = y + rh / 2.0;
            for lvl in 0..n.depth {
                d.fill(Rect::new((ix + lvl as f32 * ind + d.u(5.0)).round(), y, d.u(1.0).max(1.0), rh), 0.0, guide);
            }
            let tx = ix + n.depth as f32 * ind;
            let t = d.fit(&plain(&n.text), desk::BODY, n.parent, (ix + iw - vw - d.u(16.0) - tx).max(d.u(30.0)));
            d.text(tx, cy, &t, desk::BODY, n.parent, if n.depth == 0 { l.fg } else { soft });
            if vw > 0.0 {
                draw_val(d, ix + iw - vw, cy, vw, d.u(CELL_BAR), &n.value, true, soft, lp);
            }
            y += rh;
            count += 1;
            if count == SHOWN {
                cut = Some(y);
            }
        }
    }
    if let Some(c) = &s.chart {
        if count > 0 {
            y += d.u(6.0);
        }
        y = if c.line { line_chart(d, c, ix, y, iw) } else { bar_chart(d, c, ix, y, iw, &mut count, &mut cut) };
    }
    // A long one: its window, as tall as its first SHOWN, that the wheel scrolls.
    if long && let Some(c) = cut {
        let full = y - (win_top - off);
        let view = c - (win_top - off);
        let win = Rect::new(x, win_top, w, view);
        crate::bars::window(d, mark, win, full, off, Vec::new(), k.min(u16::MAX as usize) as u16, hit);
        rooms.push((k, full - view));
        y = win_top + view;
    }
    y + d.u(8.0)
}

/// A series' colour: the accent alone, else each in a hue of its own (as readable as text).
fn series_colour(l: &desk::Look, c: &Chart, j: usize) -> u32 {
    if c.series.len() == 1 { l.accent } else { desk::mix(crate::bars::HUES[j % crate::bars::HUES.len()], l.fg, 0.35) }
}

/// Bars side by side from `y`, a row each (its label, its series' bars, its value): the y after.
fn bar_chart(d: &mut Desk, c: &Chart, x: f32, y: f32, w: f32, count: &mut usize, cut: &mut Option<f32>) -> f32 {
    let l = d.look;
    let bp = pitch(d, desk::BODY);
    let n = c.len();
    let hi = c.series.iter().flat_map(|s| s.1.iter().copied()).filter(|v| !v.is_nan()).fold(0.0, f64::max);
    let lw = (0..n).map(|i| d.width(&c.label(i), desk::BODY, false)).fold(0.0, f32::max).min(w * 0.38);
    let said = |i: usize| c.series.iter().map(|s| c.said(s.1.get(i).copied().unwrap_or(f64::NAN))).collect::<Vec<_>>().join(" / ");
    let vw = (0..n).map(|i| d.width(&said(i), desk::BODY, false)).fold(0.0, f32::max) + d.u(16.0);
    let (bx, br) = (x + lw + d.u(14.0), x + w - vw);
    let k = c.series.len() as f32;
    let (bh, gap) = (if k > 1.0 { d.u(5.0) } else { d.u(6.0) }, d.u(2.0));
    let mut y = y;
    // Named series: a key first.
    if c.series.len() > 1 {
        let mut kx = bx;
        for (j, s) in c.series.iter().enumerate() {
            let cy = y + bp / 2.0;
            d.fill(Rect::new(kx, (cy - d.u(4.0)).round(), d.u(8.0), d.u(8.0)), d.u(4.0), series_colour(&l, c, j));
            kx += d.u(14.0) + d.text(kx + d.u(14.0), cy, &s.0, desk::SMALL, false, l.dim) + d.u(16.0);
        }
        y += bp;
    }
    for i in 0..n {
        let rh = bp + d.u(8.0);
        let cy = y + rh / 2.0;
        let t = d.fit(&c.label(i), desk::BODY, false, lw);
        d.text(x, cy, &t, desk::BODY, false, l.fg);
        if br > bx + d.u(20.0) {
            let top = cy - (k * bh + (k - 1.0) * gap) / 2.0;
            for (j, s) in c.series.iter().enumerate() {
                let v = s.1.get(i).copied().unwrap_or(f64::NAN);
                let f = if hi > 0.0 && !v.is_nan() { (v / hi).clamp(0.0, 1.0) } else { 0.0 };
                bar(d, bx, top + j as f32 * (bh + gap) + bh / 2.0, br - bx, bh, f, series_colour(&l, c, j));
            }
        }
        d.text_right(x + w, cy, &said(i), desk::BODY, false, desk::mix(l.fg, l.dim, 0.3));
        y += rh;
        *count += 1;
        if *count == SHOWN {
            *cut = Some(y);
        }
    }
    y
}

/// A line over time from `y`, `w` wide: a key for named series, its range at the left, a line
/// for each series, its first, middle and last labels under it. The y after.
fn line_chart(d: &mut Desk, c: &Chart, x: f32, y: f32, w: f32) -> f32 {
    let l = d.look;
    let sp = (d.line_h(desk::SMALL) * crate::bars::SMALL_LINE).round();
    let mut y = y + d.u(4.0);
    if c.series.iter().any(|s| !s.0.is_empty()) {
        let mut kx = x;
        for (j, s) in c.series.iter().enumerate() {
            let cy = y + sp / 2.0;
            d.fill(Rect::new(kx, (cy - d.u(4.0)).round(), d.u(8.0), d.u(8.0)), d.u(4.0), series_colour(&l, c, j));
            kx += d.u(14.0) + d.text(kx + d.u(14.0), cy, &s.0, desk::SMALL, false, l.dim) + d.u(16.0);
        }
        y += sp + d.u(4.0);
    }
    let all = || c.series.iter().flat_map(|s| s.1.iter().copied()).filter(|v| !v.is_nan());
    let (mut lo, mut hi) = (all().fold(f64::MAX, f64::min), all().fold(f64::MIN, f64::max));
    if hi - lo < 1e-9 {
        (lo, hi) = (lo - 1.0, hi + 1.0);
    }
    let marks = [hi, (lo + hi) / 2.0, lo];
    let aw = marks.iter().map(|&v| d.width(&c.said(v), desk::SMALL, false)).fold(0.0, f32::max) + d.u(10.0);
    let (px, pw, ph) = (x + aw, (w - aw).max(d.u(40.0)), d.u(132.0));
    let grid = desk::mix(l.card, l.fg, if l.light { 0.1 } else { 0.12 });
    for (k, &v) in marks.iter().enumerate() {
        let gy = (y + ph * k as f32 / 2.0).round();
        d.fill(Rect::new(px, gy, pw, d.u(1.0).max(1.0)), 0.0, grid);
        d.text_right(px - d.u(10.0), gy, &c.said(v), desk::SMALL, false, l.dim);
    }
    let n = c.len();
    let at = |i: usize, v: f64| (px + if n > 1 { pw * i as f32 / (n - 1) as f32 } else { pw / 2.0 }, y + ph * (1.0 - ((v - lo) / (hi - lo)) as f32));
    let th = d.u(2.0).max(1.0);
    for (j, s) in c.series.iter().enumerate() {
        let col = series_colour(&l, c, j);
        for i in 1..s.1.len() {
            let (a, b) = (s.1[i - 1], s.1[i]);
            if a.is_nan() || b.is_nan() {
                continue;
            }
            let ((x0, y0), (x1, y1)) = (at(i - 1, a), at(i, b));
            // A column at a time, each covering the line's rise across it.
            let mut cx = x0.round();
            while cx < x1.round() {
                let t0 = (cx - x0) / (x1 - x0).max(1.0);
                let t1 = (cx + 1.0 - x0) / (x1 - x0).max(1.0);
                let (ya, yb) = (y0 + (y1 - y0) * t0.clamp(0.0, 1.0), y0 + (y1 - y0) * t1.clamp(0.0, 1.0));
                let (top, bot) = (ya.min(yb), ya.max(yb));
                d.fill(Rect::new(cx, (top - th / 2.0).round(), 1.0, (bot - top + th).round().max(1.0)), 0.0, col);
                cx += 1.0;
            }
        }
        if n <= 40 {
            for (i, &v) in s.1.iter().enumerate().filter(|(_, v)| !v.is_nan()) {
                let (cx, cy) = at(i, v);
                let r = d.u(2.5);
                d.fill(Rect::new((cx - r).round(), (cy - r).round(), 2.0 * r, 2.0 * r), r, col);
            }
        }
    }
    // Its labels under it: the first, the middle and the last.
    let ly = y + ph + sp / 2.0 + d.u(4.0);
    if n > 0 {
        let first = c.label(0);
        d.text(px, ly, &first, desk::SMALL, false, l.dim);
        if n > 2 {
            let mid = c.label(n / 2);
            let mw = d.width(&mid, desk::SMALL, false);
            d.text(at(n / 2, lo).0 - mw / 2.0, ly, &mid, desk::SMALL, false, l.dim);
        }
        if n > 1 {
            d.text_right(px + pw, ly, &c.label(n - 1), desk::SMALL, false, l.dim);
        }
    }
    y + ph + sp + d.u(8.0)
}

/// A table's columns: as narrow as they go without cutting a word (a column of figures doesn't
/// wrap), and as wide as their widest cell or name.
fn col_widths(d: &mut Desk, s: &Section) -> Vec<(f32, f32)> {
    let n = s.right.len().max(s.columns.len()).max(1);
    // (A column's name is never cut.)
    let mut cw: Vec<(f32, f32)> = (0..n).map(|c| s.columns.get(c).map_or(0.0, |h| d.width(&plain(h), desk::SMALL, true))).map(|h| (h, h)).collect();
    for row in &s.rows {
        for (c, v) in row.iter().enumerate().take(n) {
            let hi = val_w(d, v);
            let lo = if s.right.get(c).copied().unwrap_or(false) || v.text.is_empty() { hi } else { val_lead(d, v) + widest_word(d, &v.text, desk::BODY) };
            cw[c] = (cw[c].0.max(lo), cw[c].1.max(hi));
        }
    }
    cw.into_iter().map(|(lo, hi)| (lo.min(hi), hi)).collect()
}

/// A table's column: as narrow as it goes, as wide as it'd be, and how much longer its bars are.
type Col = (f32, f32, f32);

/// A bar's length in a table cell (before any room left over).
const CELL_BAR: f32 = 64.0;

/// Each shown table's columns, by section: a column is as wide as the same column (named the same,
/// as are the ones before it) in the report's other tables, so they line up; and a column of
/// bars takes the room left over (as much as in every table it lines up with), its bars longer,
/// up to a third of the width.
fn shared_cols(d: &mut Desk, rep: &Report, shown: &[usize], w: f32) -> Vec<Option<Vec<Col>>> {
    let mut out = vec![None; rep.sections.len()];
    let ks: Vec<usize> = shown.iter().copied().filter(|&k| !rep.sections[k].rows.is_empty()).collect();
    let mut cols: Vec<Vec<(f32, f32)>> = ks.iter().map(|&k| col_widths(d, &rep.sections[k])).collect();
    let natural = cols.clone();
    // (Tables i and j line up at column c: named the same up to it, or both without names and
    // as many columns.)
    let same = |i: usize, j: usize, c: usize| {
        let (a, b) = (&rep.sections[ks[i]].columns, &rep.sections[ks[j]].columns);
        i == j
            || match (a.is_empty(), b.is_empty()) {
                (true, true) => natural[i].len() == natural[j].len(),
                (false, false) => c < a.len() && c < b.len() && a[..=c] == b[..=c],
                _ => false,
            }
    };
    for (i, col) in cols.iter_mut().enumerate() {
        for (c, wc) in col.iter_mut().enumerate() {
            for (j, n) in natural.iter().enumerate() {
                if c < n.len() && same(i, j, c) {
                    *wc = (wc.0.max(n[c].0), wc.1.max(n[c].1));
                }
            }
        }
    }
    let (pad, gap, inset) = (d.u(PAD), d.u(COL_GAP), d.u(18.0));
    let room: Vec<f32> = ks.iter().zip(&cols).map(|(&k, c)| w - if rep.sections[k].title.is_empty() { 0.0 } else { inset } - 2.0 * pad - gap * c.len().saturating_sub(1) as f32).collect();
    let bars = |i: usize, c: usize| rep.sections[ks[i]].rows.iter().any(|r| r.get(c).is_some_and(|v| v.bar.is_some()));
    // Each table's columns: the tables each lines up with, and whether any has bars in it.
    let groups: Vec<Vec<(Vec<usize>, bool)>> = (0..ks.len())
        .map(|i| {
            (0..cols[i].len())
                .map(|c| {
                    let g: Vec<usize> = (0..ks.len()).filter(|&j| c < cols[j].len() && same(i, j, c)).collect();
                    let barred = g.iter().any(|&j| bars(j, c));
                    (g, barred)
                })
                .collect()
        })
        .collect();
    // What each table has over, for each of its columns of bars.
    let over: Vec<f32> = (0..ks.len())
        .map(|i| {
            let n = groups[i].iter().filter(|g| g.1).count().max(1);
            (room[i] - cols[i].iter().map(|c| c.1).sum::<f32>()).max(0.0) / n as f32
        })
        .collect();
    for (i, &k) in ks.iter().enumerate() {
        let v = (0..cols[i].len())
            .map(|c| {
                let (lo, hi) = cols[i][c];
                let (g, barred) = &groups[i][c];
                if !barred {
                    return (lo, hi, 0.0);
                }
                let extra = g.iter().map(|&j| over[j].min((room[j] / 3.0 - d.u(CELL_BAR)).max(0.0))).fold(f32::MAX, f32::min);
                (lo + extra, hi + extra, extra)
            })
            .collect();
        out[k] = Some(v);
    }
    out
}

/// Columns fitted to `room`: as wide as they'd be if that fits, else each as narrow as it goes
/// and what's left shared by how much more each would take. Narrower still, figures (and other
/// columns that don't wrap) keep their width and the rest share what's left.
fn fit_columns(cols: &[(f32, f32)], room: f32) -> Vec<f32> {
    let (lo, hi): (f32, f32) = cols.iter().fold((0.0, 0.0), |(a, b), (l, h)| (a + l, b + h));
    if hi <= room {
        return cols.iter().map(|c| c.1).collect();
    }
    if lo <= room && hi > lo {
        return cols.iter().map(|(l, h)| l + (room - lo) * (h - l) / (hi - lo)).collect();
    }
    let fixed: f32 = cols.iter().filter(|(l, h)| l >= h).map(|c| c.0).sum();
    let rest = lo - fixed;
    if fixed < room && rest > 0.0 { cols.iter().map(|&(l, h)| if l >= h { l } else { l * (room - fixed) / rest }).collect() } else { cols.iter().map(|(l, _)| l * room / lo.max(1.0)).collect() }
}

/// A section's table in its card at `x`, `w` wide, from `y`: its names (if `names`) and its rows
/// (if `rows`). The y after it, and after its first `cut` rows (if it has more). Text too long
/// for its column wraps.
#[allow(clippy::too_many_arguments)]
fn table(d: &mut Desk, s: &Section, cols: Option<&[Col]>, x: f32, y: f32, w: f32, names: bool, rows: bool, cut: usize, mouse: Option<(f32, f32)>) -> (f32, Option<f32>) {
    let l = d.look;
    let bp = pitch(d, desk::BODY);
    let colgap = d.u(COL_GAP);
    let (ix, iw) = (x + d.u(PAD), w - 2.0 * d.u(PAD));
    let cols: Vec<Col> = cols.map_or_else(|| col_widths(d, s).into_iter().map(|(lo, hi)| (lo, hi, 0.0)).collect(), <[Col]>::to_vec);
    let n = cols.len();
    let right = |c: usize| s.right.get(c).copied().unwrap_or(false);
    let cw = fit_columns(&cols.iter().map(|c| (c.0, c.1)).collect::<Vec<_>>(), iw - colgap * (n - 1) as f32);
    // Its bars' length: longer by what the column has over (less what fitting it took).
    let bw: Vec<f32> = cols.iter().zip(&cw).map(|(&(_, hi, extra), &w)| d.u(CELL_BAR) + (extra - (hi - w).max(0.0)).max(0.0)).collect();
    let xs: Vec<f32> = cw
        .iter()
        .scan(ix, |at, w| {
            let x = *at;
            *at += w + colgap;
            Some(x)
        })
        .collect();
    let mut y = y;
    if names && !s.columns.is_empty() {
        let hh = d.u(24.0);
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
    if !rows {
        return (y, None);
    }
    let lp = tight(d);
    let mut at = None;
    for (k, row) in s.rows.iter().enumerate() {
        if k > 0 {
            d.row_line(x + d.u(1.0), x + w - d.u(1.0), y);
        }
        let cell_bar = d.u(CELL_BAR);
        let longer = |c: usize, v: &Val| if v.bar.is_some() { bw[c] - cell_bar } else { 0.0 };
        let lines = row.iter().enumerate().map(|(c, v)| val_lines(d, v, cw[c] - longer(c, v), right(c))).max().unwrap_or(1);
        let rh = bp + (lines - 1) as f32 * lp + d.u(6.0);
        let q = Rect::new(x + d.u(4.0), y + d.u(2.0), w - d.u(8.0), rh - d.u(4.0));
        if mouse.is_some_and(|(mx, my)| q.contains(mx, my)) {
            d.fill(q, d.u(7.0), l.hover);
        }
        for (c, v) in row.iter().enumerate() {
            draw_val(d, xs[c], y + d.u(3.0) + bp / 2.0, cw[c], bw[c], v, right(c), if c == 0 { l.fg } else { desk::mix(l.fg, l.dim, 0.3) }, lp);
        }
        y += rh;
        if k + 1 == cut && cut < s.rows.len() {
            at = Some(y);
        }
    }
    if s.more > 0 {
        d.text(ix, y + d.u(3.0) + bp / 2.0, &format!("{} more row{} not shown", s.more, if s.more == 1 { "" } else { "s" }), desk::SMALL, false, l.dim);
        y += bp + d.u(6.0);
    }
    (y, at)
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
        assert_eq!((r.title.as_str(), r.status, r.sections.len()), ("Overnight", Some(Status::Ok), 3));
        let runs = &r.sections[1];
        assert_eq!(runs.right, [false, true, false], "a column of figures (\"2h 10m\", 182) is set right");
        assert_eq!((runs.rows[1][2].status, runs.rows[1][2].spark.len()), (Some(Status::Fail), 3));
        let p = &r.sections[2].progress;
        assert_eq!((p[0].said.as_str(), p[0].frac, p[0].status), ("8 / 10", 0.8, None));
        assert_eq!((p[1].said.as_str(), p[1].status), ("100%", Some(Status::Ok)), "done is ticked");
        assert_runs("a **b** `c d` e", &[("a ", Ink::Plain), ("b", Ink::Bold), (" ", Ink::Plain), ("c d", Ink::Code), (" e", Ink::Plain)]);
        assert_runs("a ` lone", &[("a ` lone", Ink::Plain)]);
        assert_runs("a``b", &[("ab", Ink::Plain)]);
        assert_eq!(words("`pacman -T` finds none").len(), 3, "a short piece of code is one word, on one pill");
        assert_eq!(number(1.0 / 3.0), "0.33");
    }

    #[test]
    fn a_report_copies_formatted_as_text_and_as_markdown() {
        let r = Report::new(&sample());
        let h = html(&r);
        assert!(h.starts_with("<meta charset=\"utf-8\"><p style="), "{h}");
        assert!(h.contains(">Overnight <span style=\"color:#1a7f37;background:#dafbe1"), "the status as a pill: {h}");
        assert!(h.contains("Three runs; <b>one</b> crash found and fixed in <code style="), "marks kept: {h}");
        assert!(!h.contains("254") && !h.contains("Run time"), "no figures as boxes (a call giving them, from before, shows none): {h}");
        assert!(h.contains("<li style=\"margin:2px 0\"><span style=\"color:#1a7f37;font-weight:600\">✓</span> Crash in lexer.rs</li>"), "{h}");
        assert!(h.contains(">1 crash</span></td>") && h.contains(">8 / 10</td>"), "{h}");
        let t = text(&r);
        assert!(t.starts_with("Overnight (Done)\nThree runs; one crash found and fixed in lexer.rs.\n\nWhat changed\n------------\n• Parser handles {}\n✓ Crash in lexer.rs\n"), "{t}");
        assert!(t.contains("Run       Time  Result\n------  ------  ---------\nfuzz-1  2h 10m  0 crashes\nfuzz-2     182  1 crash\n"), "{t}");
        assert!(t.ends_with("Progress\n--------\nParser  8 / 10\nDocs      100%\n"), "{t}");
        let m = markdown(&r);
        assert!(m.starts_with("## Overnight · ✓ Done\n\nThree runs; **one** crash found and fixed in `lexer.rs`.\n\n### What changed\n\n- Parser handles `{}`\n- ✓ Crash in lexer.rs\n"), "{m}");
        assert!(m.contains("| Run | Time | Result |\n| --- | ---: | --- |\n| fuzz-1 | 2h 10m | 0 crashes |") && m.ends_with("- Parser: 8 / 10\n- Docs: 100% ✓\n"), "{m}");
        // Its buttons, at the top beside the summary; then each section's title, to fold it.
        let mut f = desk::test_fonts();
        let look = Look::new(&crate::theme::palette(&crate::theme::Appearance::default()));
        let mut d = Desk::new(&mut f, look, 1.0);
        let mut acts = Vec::new();
        let h = lay(&mut d, &r, 0.0, 0.0, 900.0, None, &mut |q, a| acts.push((q, a)));
        assert_eq!(acts.iter().map(|a| a.1).collect::<Vec<_>>(), [Act::Copy(0), Act::Copy(1), Act::All, Act::Fold(0), Act::Fold(1), Act::Fold(2)]);
        assert!(acts.iter().all(|a| a.0.r() <= 900.5 && a.0.y + a.0.h <= h), "{acts:?} in {h}");
        assert!(acts[..3].iter().all(|a| a.0.y < 10.0), "{acts:?}");
        assert!(acts[2].0.r() < acts[1].0.x, "expand or collapse all, left of Copy: {acts:?}");
        act(&r, Act::Copy(0));
        assert!(r.view.lock().unwrap().copied.is_some_and(|c| c.1 == 0));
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
        assert!(!t.iter().any(|s| s.contains("254") || s.contains("Run time")), "no figures in boxes: {t:?}");
        assert!(!t.iter().any(|s| s.contains("Overnight")), "its title is the call's own line, not drawn again: {t:?}");
        for want in ["Done", "What changed", "lexer.rs", "Parser handles", "Run", "fuzz-2", "8 / 10", "100%"] {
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

    fn desk_look() -> Look {
        Look::new(&crate::theme::palette(&crate::theme::Appearance::default()))
    }

    /// The cards drawn (their outer edges), in order.
    fn cards(d: &Desk) -> Vec<Rect> {
        let (line, rad) = (d.look.card_line, d.u(12.0));
        d.ops
            .iter()
            .filter_map(|o| match o {
                desk::Op::Fill { r, rad: rr, c, .. } if *c == line && (*rr - rad).abs() < 0.01 => Some(*r),
                _ => None,
            })
            .collect()
    }

    fn drawn(r: &Report, w: f32) -> (Vec<Rect>, Vec<String>, f32) {
        let mut f = desk::test_fonts();
        let mut d = Desk::new(&mut f, desk_look(), 1.0);
        let h = lay(&mut d, r, 0.0, 0.0, w, None, &mut |_, _| {});
        (cards(&d), texts(&d), h)
    }

    fn bullets(title: &str, n: usize) -> Value {
        serde_json::json!({"title": title, "bullets": (0..n).map(|k| format!("{title} item {k}")).collect::<Vec<_>>()})
    }

    #[test]
    fn its_sections_are_bars_in_one_card_that_open_and_close() {
        let r = Report::new(&sample());
        // Short, they start open; "Collapse" shuts them.
        let (_, t, _) = drawn(&r, 900.0);
        assert!(t.iter().any(|s| s == "Collapse") && t.iter().any(|s| s == "1 crash"), "{t:?}");
        act(&r, Act::All);
        let (c, t, h) = drawn(&r, 900.0);
        assert!(t.iter().any(|s| s == "Expand"), "{t:?}");
        assert_eq!(c.len(), 1, "one card: {c:?}");
        assert!(c[0].h <= 3.0 * (crate::bars::BAR + 3.0) + 3.5, "three bars, closed: {c:?}");
        for want in ["What changed", "Parser handles {}  ·  Crash in lexer.rs", "fuzz-1, fuzz-2", "Parser 8 / 10, Docs 100%"] {
            assert!(t.iter().any(|s| s == want), "a closed bar glimpses what it holds: {want} in {t:?}");
        }
        assert!(!t.iter().any(|s| s.contains("1 crash")), "{t:?}");
        assert!(t.iter().any(|s| s == "✗"), "closed, the worst of its marks shows on its bar: {t:?}");
        act(&r, Act::Fold(1));
        let (c2, t, h2) = drawn(&r, 900.0);
        assert!(t.iter().any(|s| s == "1 crash") && !t.iter().any(|s| s == "fuzz-1, fuzz-2"), "open: what it holds, not the glimpse: {t:?}");
        assert_eq!(t.iter().filter(|s| *s == "✗").count(), 1, "the mark on its row, not again on its bar: {t:?}");
        assert!(h2 > h + 60.0 && c2[0].y == c[0].y, "{h} → {h2}");
        act(&r, Act::Fold(1));
        assert_eq!(drawn(&r, 900.0).2, h, "closed again: as it was");
        // One open of three: "Expand" opens the rest; then it says "Collapse".
        act(&r, Act::Fold(0));
        act(&r, Act::All);
        let (_, t, _) = drawn(&r, 900.0);
        assert!(t.iter().any(|s| s == "1 crash") && t.iter().any(|s| s == "What changed") && t.iter().any(|s| s == "Collapse"), "{t:?}");
        assert!(!t.iter().any(|s| s == "fuzz-1, fuzz-2"), "{t:?}");
        // A report's only section starts open.
        let one = Report::new(&serde_json::json!({"sections": [bullets("a", 3)]}));
        let (_, t, _) = drawn(&one, 900.0);
        assert!(t.iter().any(|s| s == "a item 2"), "{t:?}");
    }

    #[test]
    fn the_short_sections_start_open_unless_claude_said_which() {
        let opens = |v: Value| Report::new(&v).sections.iter().map(|s| s.open).collect::<Vec<_>>();
        // Short ones, as far as about a screenful; a long one closed.
        let v = serde_json::json!({"sections": [bullets("a", 3), bullets("b", 9), bullets("c", 6), bullets("d", 5), bullets("e", 4)]});
        assert_eq!(opens(v), [true, false, true, true, false]);
        // Claude said which: as it said, the others closed.
        let v = serde_json::json!({"sections": [bullets("a", 3), {"title": "b", "bullets": ["x"], "open": true}, bullets("c", 2)]});
        assert_eq!(opens(v), [false, true, false]);
        // A table's names take a line.
        let v = serde_json::json!({"sections": [{"title": "t", "columns": ["x"], "rows": [[1], [2], [3], [4], [5], [6]]}, bullets("a", 6)]});
        assert_eq!(opens(v), [false, true]);
    }

    #[test]
    fn tables_named_alike_line_up_and_bars_take_the_room_left() {
        let r = Report::new(&serde_json::json!({"sections": [
            {"title": "a", "columns": ["Name", "Time"], "rows": [["x", {"text": "1 ms", "bar": 1.0}]]},
            {"title": "b", "columns": ["Name", "Time", "Also"], "rows": [["a much longer name", {"text": "20 ms", "bar": 0.5}, "y"]]},
            {"title": "kv", "columns": ["", ""], "rows": [["Total", "3"]]},
            {"title": "kv2", "columns": ["", ""], "rows": [["A longer key", "4"]]}
        ]}));
        let mut f = desk::test_fonts();
        let mut d = Desk::new(&mut f, desk_look(), 1.0);
        let cols = shared_cols(&mut d, &r, &[0, 1, 2, 3], 900.0);
        let (a, b, kv, kv2) = (cols[0].clone().unwrap(), cols[1].clone().unwrap(), cols[2].clone().unwrap(), cols[3].clone().unwrap());
        assert_eq!((a[0], a[1]), (b[0], b[1]), "the same columns, as wide: {a:?} {b:?}");
        assert!(a[1].2 > 0.0 && a[1].2 <= 900.0 / 3.0, "its bars longer, within a third: {a:?}");
        assert_eq!(kv[0], kv2[0], "tables without names line up too");
        let lone = shared_cols(&mut d, &r, &[0], 900.0);
        assert!(lone[0].as_ref().unwrap()[0].1 < a[0].1, "alone, a column is its own width");
    }

    #[test]
    fn expand_all_steps_aside_when_theres_no_room() {
        let r = Report::new(&sample());
        let mut f = desk::test_fonts();
        let mut d = Desk::new(&mut f, desk_look(), 1.0);
        let mut acts = Vec::new();
        lay(&mut d, &r, 0.0, 0.0, 260.0, None, &mut |q, a| acts.push((q, a)));
        assert!(!acts.iter().any(|a| a.1 == Act::All) && acts.iter().all(|a| a.0.x >= 0.0), "{acts:?}");
    }

    #[test]
    fn a_bar_previews_names_with_their_values_and_its_own_words_first() {
        let r = Report::new(&serde_json::json!({"sections": [
            {"title": "kv", "columns": ["", ""], "rows": [["Size", "9.8 MB"], ["Files", "11"]]},
            {"title": "t", "columns": ["Package", "Size"], "rows": [["a", "1"], ["b", "2"]]},
            {"title": "own", "rows": [["x", "y"]], "preview": "said so"}
        ]}));
        let p: Vec<String> = r.sections.iter().map(preview).collect();
        assert_eq!(p, ["Size 9.8 MB  ·  Files 11", "a, b", "said so"]);
        assert!(r.sections[0].columns.is_empty(), "no names: no header");
    }

    #[test]
    fn a_long_section_scrolls_in_a_window_as_tall_as_its_first_rows() {
        let r = Report::new(&serde_json::json!({"sections": [bullets("x", 30), bullets("y", 13)]}));
        act(&r, Act::Fold(0));
        act(&r, Act::Fold(1));
        let windows = |r: &Report| {
            let mut f = desk::test_fonts();
            let mut d = Desk::new(&mut f, desk_look(), 1.0);
            let mut wins = Vec::new();
            let h = lay(&mut d, r, 0.0, 0.0, 900.0, None, &mut |q, a| {
                if let Act::Scroll(k) = a {
                    wins.push((k, q));
                }
            });
            (h, wins, texts(&d))
        };
        let (h, wins, t) = windows(&r);
        // Only the long one has a window (one more than its first few shows them all), and no
        // "Show more".
        assert_eq!(wins.iter().map(|w| w.0).collect::<Vec<_>>(), [0], "{wins:?}");
        assert!(!t.iter().any(|s| s.starts_with("Show")), "{t:?}");
        let bp = { pitch(&mut Desk::new(&mut desk::test_fonts(), desk_look(), 1.0), desk::BODY) };
        assert!(wins[0].1.h < 14.0 * bp && wins[0].1.h > 11.0 * bp, "about twelve bullets tall: {} ({bp})", wins[0].1.h);
        // The wheel scrolls it down to its end and no further, then back; it keeps its height.
        assert!(scroll(&r, 0, -2.0) && scroll(&r, 0, -100.0) && !scroll(&r, 0, -1.0), "down to its end");
        let (scrolled, _, _) = windows(&r);
        assert_eq!(scrolled, h, "the same height scrolled");
        assert!(scroll(&r, 0, 100.0) && !scroll(&r, 0, 1.0), "back to its top, and no further");
        assert!(!scroll(&r, 1, -1.0), "the short one doesn't scroll");
    }

    #[test]
    fn its_rows_are_a_line_apart_and_long_text_wraps_instead_of_being_cut() {
        let rows: Vec<Value> = (0..7).map(|k| serde_json::json!([format!("pkg{k}"), "short"])).collect();
        let r = Report::new(&serde_json::json!({"sections": [{"title": "deps", "columns": ["Package", "For"], "rows": rows}]}));
        let mut f = desk::test_fonts();
        let mut d = Desk::new(&mut f, desk_look(), 1.0);
        lay(&mut d, &r, 0.0, 0.0, 360.0, None, &mut |_, _| {});
        let bp = pitch(&mut d, desk::BODY);
        let bases: Vec<f32> = d.ops.iter().filter_map(|o| if let desk::Op::Text { base, s, .. } = o { s.starts_with("pkg").then_some(*base) } else { None }).collect();
        assert_eq!(bases.len(), 7);
        assert!(bases.windows(2).all(|w| w[1] - w[0] == bp + 6.0), "a line and a little apart ({bp}): {bases:?}");
        let words = "every one of these words shows somewhere in its narrow column without an ellipsis";
        let r = Report::new(&serde_json::json!({"sections": [{"title": "t", "rows": [["key", words]]}]}));
        let (_, t, _) = drawn(&r, 320.0);
        let all = t.join(" ");
        assert!(words.split(' ').all(|w| all.contains(w)) && !all.contains('…'), "{t:?}");
    }

    #[test]
    fn claude_hears_back_only_that_it_was_shown() {
        let (said, bad) = reply(&serde_json::json!({"title": "Runs", "sections": [{"bullets": ["a"]}]}));
        assert!(!bad && said.contains("Runs") && said.contains("no need to repeat"));
        assert!(reply(&serde_json::json!({})).1);
    }
}
