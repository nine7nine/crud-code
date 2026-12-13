//! show_table: a table as a panel in the conversation: figures set right, statuses as pills,
//! percentages as bars, a totals row if asked, sorted by a click on a column's name. From the
//! call's rows, or a CSV or TSV file (read inside a work tab's sandbox). **Copy** puts it on the
//! clipboard formatted (HTML, which mail, Teams, ITGlue, documents and spreadsheets keep, with
//! aligned plain text for what can't take it); **Markdown** copies it as a Markdown table.

use std::io::Read;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::desk::{self, Desk, Rect};
use crate::panel::{Act, Fit, Hit};
use crate::pics::Band;
use crate::report::Status;

pub const TOOL: &str = "mcp__crud__show_table";
/// Rows and columns read at most, and a cell's characters.
const MOST_ROWS: usize = 10_000;
const MOST_COLS: usize = 40;
const MOST_CELL: usize = 500;
/// Rows shown at first, and more each "Show more".
const SHOWN: usize = 25;
const MORE: usize = 100;
/// A file's bytes read at most.
const MOST_BYTES: u64 = 16 << 20;
/// "Copied" stays on its button this long.
pub const COPIED_FOR: Duration = Duration::from_secs(2);

/// What a column holds, which says how it's drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Number,
    Percent,
    Status,
}

#[derive(Clone, Debug)]
pub struct Column {
    pub name: String,
    pub kind: Kind,
    /// Set right (figures), else left.
    pub right: bool,
}

/// A cell: what it says, its figure (for sorting, totals and bars), its status (as a pill).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cell {
    pub text: String,
    pub num: Option<f64>,
    pub status: Option<Status>,
}

/// How it's shown: sorted by a column (descending?), how many rows, and what was copied when.
#[derive(Debug, Default)]
pub struct View {
    pub sort: Option<(usize, bool)>,
    pub shown: usize,
    pub copied: Option<(Instant, u8)>,
}

#[derive(Debug)]
pub struct Table {
    pub title: String,
    pub note: String,
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Cell>>,
    pub totals: Option<Vec<Cell>>,
    /// Rows past those read (MOST_ROWS).
    pub cut: usize,
    /// The file it's from.
    pub source: Option<String>,
    pub view: Mutex<View>,
    pub fit: Fit,
}

// ------------------------------------------------------------------------------- reading ---

/// What Claude is told about it (tools/list).
pub fn definition() -> Value {
    serde_json::json!({
        "name": "show_table",
        "description": "Show the user a table in Crud-Code, the app this conversation runs in, drawn neatly as a panel: figures set right, statuses (ok, failed, warning, running…) as coloured pills, percentages as bars, an optional totals row, and sortable by a click on a column's name. The user can copy it formatted (as HTML, which keeps its look pasted into an email, Teams, ITGlue, a document or a spreadsheet) or as Markdown. Use it instead of writing a Markdown table whenever a reply holds a table of more than a few rows, or the user asks for a table, a comparison, a list of hosts, users, licences, versions or results, figures, or a CSV or TSV file shown. Give the rows as arrays (in the columns' order) or as objects (by column name), numbers as numbers; a cell can be {\"value\": …, \"status\": \"ok\"} to show a status beside it. Or give a CSV or TSV file's path instead of rows. You get back a short note; the user sees the table, so don't repeat it or write it out again.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "title": {"type": "string"},
                "note": {"type": "string", "description": "A line under the title: where the figures are from, when, what they mean."},
                "columns": {"type": "array", "items": {"anyOf": [{"type": "string"}, {"type": "object", "properties": {"name": {"type": "string"}, "align": {"type": "string", "enum": ["left", "right"]}, "format": {"type": "string", "enum": ["text", "number", "percent", "status"]}}, "required": ["name"]}]}, "description": "The columns' names (or objects with name, align, format). Left out with object rows: their keys."},
                "rows": {"type": "array", "items": {"anyOf": [{"type": "array"}, {"type": "object"}]}},
                "totals": {"description": "true: a totals row summing the number columns; or the totals row itself, as a row.", "anyOf": [{"type": "boolean"}, {"type": "array"}, {"type": "object"}]},
                "path": {"type": "string", "description": "A CSV or TSV file to show instead of rows (its first line the columns' names)."},
                "header": {"type": "boolean", "description": "With path: whether its first line is the columns' names (the default)."}
            }
        }
    })
}

/// A number as people write it: whole ones without ".0", others to two places at most.
fn number(n: f64) -> String {
    crate::report::number(n)
}

/// One line, at most MOST_CELL characters.
fn line(s: &str) -> String {
    let t = crate::report::clean(s);
    match t.char_indices().nth(MOST_CELL) {
        Some((cut, _)) => format!("{}…", &t[..cut]),
        None => t,
    }
}

/// The figure a cell's text starts with, for sorting: "1,234", "45%", "$12.50", "3.2 GB" (in
/// bytes), "250 ms" (in seconds).
pub fn figure(s: &str) -> Option<f64> {
    let (n, rest) = leading(s)?;
    // Its unit (a rate's per second set aside): sizes in bytes, times in seconds.
    let unit = rest.trim().to_lowercase();
    let unit = unit.split_whitespace().next().unwrap_or("");
    let times = match unit.strip_suffix("/s").unwrap_or(unit) {
        "k" | "kb" | "kib" => 1024.0,
        "m" | "mb" | "mib" => 1024.0 * 1024.0,
        "g" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        "t" | "tb" | "tib" => 1024f64.powi(4),
        "min" | "mins" | "minute" | "minutes" => 60.0,
        "h" | "hr" | "hour" | "hours" => 3600.0,
        "d" | "day" | "days" => 86_400.0,
        "ms" => 0.001,
        "µ" | "u" | "us" => 1e-6,
        _ => 1.0,
    };
    Some(n * times)
}

/// A time unit's seconds.
fn time_unit(u: &str) -> Option<f64> {
    Some(match u {
        "ms" => 0.001,
        "s" | "sec" | "secs" | "second" | "seconds" => 1.0,
        "m" | "min" | "mins" | "minute" | "minutes" => 60.0,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3600.0,
        "d" | "day" | "days" => 86_400.0,
        "w" | "wk" | "week" | "weeks" => 604_800.0,
        _ => return None,
    })
}

/// A duration written as numbers and time units ("1 h 40 min", "2d 4h", "3m12s"): its seconds.
fn duration(s: &str) -> Option<f64> {
    let t = s.trim().to_lowercase();
    let (mut total, mut pairs, mut rest) = (0.0, 0, t.as_str());
    while !rest.is_empty() {
        let end = rest.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(rest.len());
        let n: f64 = rest[..end].parse().ok()?;
        let r = rest[end..].trim_start();
        let uend = r.find(|c: char| !c.is_alphabetic()).unwrap_or(r.len());
        total += n * time_unit(&r[..uend])?;
        pairs += 1;
        rest = r[uend..].trim_start().trim_start_matches(',').trim_start();
    }
    (pairs > 0).then_some(total)
}

/// Seconds as a duration: "2 h 40 min", "45 s".
fn say_duration(secs: f64) -> String {
    let s = secs.round() as u64;
    match s {
        0..60 => format!("{s} s"),
        60..3600 => format!("{} min", s / 60),
        3600..86_400 => format!("{} h {} min", s / 3600, s % 3600 / 60),
        _ => format!("{} d {} h", s / 86_400, s % 86_400 / 3600),
    }
}

/// Bytes as a size: "2.8 TB", "640 GB".
fn say_bytes(b: f64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut v = b;
    let mut k = 0;
    while v >= 1024.0 && k + 1 < units.len() {
        v /= 1024.0;
        k += 1;
    }
    format!("{} {}", if v >= 100.0 || k == 0 { format!("{v:.0}") } else { format!("{v:.1}") }, units[k])
}

/// A number column's total, written as its cells are: their own unit if they share one, sizes
/// or durations added up across units, else nothing.
fn total(cells: &[&Cell]) -> Option<String> {
    let given: Vec<&&Cell> = cells.iter().filter(|c| !c.text.is_empty()).collect();
    let first = given.first()?;
    let parts: Vec<(f64, String)> = given.iter().filter_map(|c| leading(&c.text).map(|(n, r)| (n, r.to_string()))).collect();
    if parts.len() == given.len() && parts.iter().all(|p| p.1 == parts[0].1) {
        let sum: f64 = parts.iter().map(|p| p.0).sum();
        // (Its currency sign kept, and its unit as written.)
        let sign: String = first.text.trim().chars().take_while(|c| matches!(c, '$' | '€' | '£' | '¥')).collect();
        return Some(format!("{sign}{}{}", number((sum * 100.0).round() / 100.0), parts[0].1));
    }
    let size = |t: &str| leading(t).is_some_and(|(_, r)| matches!(r.trim().to_lowercase().as_str(), "b" | "kb" | "kib" | "mb" | "mib" | "gb" | "gib" | "tb" | "tib"));
    if given.iter().all(|c| size(&c.text)) {
        return Some(say_bytes(given.iter().filter_map(|c| figure(&c.text)).sum()));
    }
    if given.iter().all(|c| duration(&c.text).is_some()) {
        return Some(say_duration(given.iter().filter_map(|c| duration(&c.text)).sum()));
    }
    None
}

/// The number a text starts with (after a currency sign or ~), and what follows it.
fn leading(s: &str) -> Option<(f64, &str)> {
    let t = s.trim().trim_start_matches(['$', '€', '£', '¥', '~', '≈', '<', '>', '+']).trim_start();
    let end = t.find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | ',' | '-'))).unwrap_or(t.len());
    let digits = &t[..end];
    if !digits.chars().any(|c| c.is_ascii_digit()) || digits.starts_with(',') {
        return None;
    }
    Some((digits.replace(',', "").parse().ok()?, &t[end..]))
}

/// Whether the text reads as a figure, perhaps with a short unit ("1,234", "45%", "3.2 GB", "12
/// hosts"), not words with a number in, a date or an address.
fn numeric(s: &str) -> bool {
    leading(s).is_some_and(|(_, rest)| {
        let rest = rest.trim();
        rest.split_whitespace().count() <= 1 && rest.chars().count() <= 6
    })
}

/// A cell from what Claude sent.
fn cell(v: &Value) -> Cell {
    match v {
        Value::Null => Cell::default(),
        Value::Bool(b) => Cell { text: if *b { "Yes" } else { "No" }.into(), ..Cell::default() },
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(0.0);
            Cell { text: number(f), num: Some(f), status: None }
        }
        Value::String(s) => {
            let text = line(s);
            Cell { num: duration(&text).or_else(|| figure(&text).filter(|_| numeric(&text))), status: None, text }
        }
        Value::Array(a) => Cell { text: line(&a.iter().map(|x| cell(x).text).collect::<Vec<_>>().join(", ")), ..Cell::default() },
        Value::Object(o) => {
            let inner = o.get("value").or_else(|| o.get("text")).unwrap_or(&Value::Null);
            let mut c = cell(inner);
            c.status = Status::of(o.get("status"));
            c
        }
    }
}

/// A column from its name or {name, align, format}: (name, align, format).
fn column(v: &Value) -> (String, Option<bool>, Option<Kind>) {
    match v {
        Value::Object(o) => {
            let name = ["name", "title", "label", "key"].iter().find_map(|k| o.get(*k).and_then(Value::as_str)).unwrap_or("");
            let right = o.get("align").and_then(Value::as_str).map(|a| a.eq_ignore_ascii_case("right"));
            let kind = o.get("format").or_else(|| o.get("type")).and_then(Value::as_str).and_then(|f| match f.to_lowercase().as_str() {
                "number" | "numeric" | "integer" | "float" | "currency" | "bytes" | "duration" => Some(Kind::Number),
                "percent" | "percentage" | "%" => Some(Kind::Percent),
                "status" | "state" => Some(Kind::Status),
                "text" | "string" => Some(Kind::Text),
                _ => None,
            });
            (line(name), right, kind)
        }
        other => (line(&cell(other).text), None, None),
    }
}

/// What a column's cells say it is: statuses, percentages, figures or text.
fn kind_of(rows: &[Vec<Cell>], c: usize) -> Kind {
    let cells: Vec<&Cell> = rows.iter().filter_map(|r| r.get(c)).filter(|x| !x.text.is_empty()).collect();
    if cells.is_empty() {
        return Kind::Text;
    }
    if cells.iter().all(|x| Status::parse(&x.text).is_some()) {
        return Kind::Status;
    }
    if cells.iter().all(|x| x.num.is_some()) {
        if cells.iter().all(|x| x.text.trim_end().ends_with('%') && x.num.is_some_and(|n| (0.0..=100.0).contains(&n))) {
            return Kind::Percent;
        }
        return Kind::Number;
    }
    Kind::Text
}

impl Table {
    /// The table from the call's input and the rows read (a file's, if `read`): or why not.
    pub fn new(input: &Value, read: Option<(Vec<Vec<String>>, String)>) -> Result<Table, String> {
        let s = |k: &str| input.get(k).and_then(Value::as_str).map(line).unwrap_or_default();
        let mut names: Vec<(String, Option<bool>, Option<Kind>)> = input.get("columns").and_then(Value::as_array).map(|a| a.iter().take(MOST_COLS).map(column).collect()).unwrap_or_default();
        let (mut rows, mut cut, source) = (Vec::new(), 0, read.as_ref().map(|r| r.1.clone()));
        match read {
            Some((lines, _)) => {
                let mut it = lines.into_iter();
                if input.get("header").and_then(Value::as_bool) != Some(false)
                    && let Some(head) = it.next()
                    && names.is_empty()
                {
                    names = head.iter().take(MOST_COLS).map(|h| (line(h), None, None)).collect();
                }
                for r in it {
                    if rows.len() == MOST_ROWS {
                        cut += 1;
                        continue;
                    }
                    rows.push(r.iter().take(MOST_COLS).map(|t| cell(&Value::String(t.clone()))).collect::<Vec<_>>());
                }
            }
            None => {
                let given = input.get("rows").and_then(Value::as_array).cloned().unwrap_or_default();
                // Object rows: by column name, their keys the columns if none were named.
                if names.is_empty() {
                    for r in given.iter().filter_map(Value::as_object) {
                        for k in r.keys() {
                            if names.len() < MOST_COLS && !names.iter().any(|n| &n.0 == k) {
                                names.push((line(k), None, None));
                            }
                        }
                    }
                }
                cut = given.len().saturating_sub(MOST_ROWS);
                for r in given.iter().take(MOST_ROWS) {
                    rows.push(match r {
                        Value::Array(a) => a.iter().take(MOST_COLS).map(cell).collect(),
                        Value::Object(o) => names.iter().map(|n| o.get(&n.0).map(cell).unwrap_or_default()).collect(),
                        other => vec![cell(other)],
                    });
                }
            }
        }
        let width = rows.iter().map(Vec::len).max().unwrap_or(0).max(names.len()).min(MOST_COLS);
        if width == 0 {
            return Err("Nothing to show: give rows (or a file's path).".into());
        }
        for r in &mut rows {
            r.resize(width, Cell::default());
        }
        let columns: Vec<Column> = (0..width)
            .map(|c| {
                let (name, right, kind) = names.get(c).cloned().unwrap_or_default();
                let kind = kind.unwrap_or_else(|| kind_of(&rows, c));
                // (A number column's cells are figures even when given as text.)
                Column { name, kind, right: right.unwrap_or(matches!(kind, Kind::Number | Kind::Percent)) }
            })
            .collect();
        for r in &mut rows {
            for (c, x) in r.iter_mut().enumerate() {
                if columns[c].kind == Kind::Status && x.status.is_none() {
                    x.status = Status::parse(&x.text);
                }
                if matches!(columns[c].kind, Kind::Number | Kind::Percent) && x.num.is_none() {
                    x.num = figure(&x.text);
                }
            }
        }
        let totals = match input.get("totals") {
            Some(Value::Bool(true)) => {
                let mut t: Vec<Cell> = columns
                    .iter()
                    .enumerate()
                    .map(|(c, col)| match col.kind {
                        Kind::Number if rows.iter().all(|r| r[c].text.is_empty() || r[c].num.is_some()) => {
                            let cells: Vec<&Cell> = rows.iter().map(|r| &r[c]).collect();
                            let text = total(&cells).unwrap_or_default();
                            Cell { num: figure(&text), status: None, text }
                        }
                        _ => Cell::default(),
                    })
                    .collect();
                if let Some(first) = columns.iter().position(|c| c.kind == Kind::Text)
                    && t[first].text.is_empty()
                {
                    t[first].text = "Total".into();
                }
                Some(t)
            }
            Some(Value::Array(a)) => Some((0..width).map(|c| a.get(c).map(cell).unwrap_or_default()).collect()),
            Some(Value::Object(o)) => Some(columns.iter().map(|c| o.get(&c.name).map(cell).unwrap_or_default()).collect()),
            _ => None,
        };
        Ok(Table { title: s("title"), note: s("note"), columns, rows, totals, cut, source, view: Mutex::new(View { shown: SHOWN, ..View::default() }), fit: Fit::default() })
    }

    /// Rows it might take before it's drawn and known.
    pub fn guess(&self) -> usize {
        let shown = self.view.lock().map_or(SHOWN, |v| v.shown).min(self.rows.len());
        (5.0 + shown as f32 * 1.7 + if self.totals.is_some() { 1.7 } else { 0.0 }).ceil() as usize
    }

    /// The rows in the order shown (sorted, if it is).
    pub fn order(&self) -> Vec<usize> {
        let mut idx: Vec<usize> = (0..self.rows.len()).collect();
        let Some((c, desc)) = self.view.lock().ok().and_then(|v| v.sort) else { return idx };
        let col = &self.columns[c];
        let rank = |s: Option<Status>| match s {
            Some(Status::Fail) => 0,
            Some(Status::Warn) => 1,
            Some(Status::Running) => 2,
            Some(Status::Info) => 3,
            Some(Status::Skipped) => 4,
            Some(Status::Ok) => 5,
            None => 6,
        };
        idx.sort_by(|&a, &b| {
            let (x, y) = (&self.rows[a][c], &self.rows[b][c]);
            // Empty ones last, whichever way.
            match (x.text.is_empty(), y.text.is_empty()) {
                (true, false) => return std::cmp::Ordering::Greater,
                (false, true) => return std::cmp::Ordering::Less,
                _ => {}
            }
            let by = match col.kind {
                Kind::Number | Kind::Percent => x.num.unwrap_or(f64::MIN).total_cmp(&y.num.unwrap_or(f64::MIN)),
                Kind::Status => rank(x.status).cmp(&rank(y.status)),
                Kind::Text => x.text.to_lowercase().cmp(&y.text.to_lowercase()),
            };
            if desc { by.reverse() } else { by }
        });
        idx
    }

    /// What Claude hears: that it was shown, not the table again.
    pub fn reply(&self) -> String {
        let n = self.rows.len() + self.cut;
        let what = if self.title.is_empty() { "a table".to_string() } else { format!("the table \"{}\"", self.title) };
        let from = self.source.as_ref().map_or(String::new(), |f| format!(" from {f}"));
        format!(
            "Shown to the user: {what}{from}, {n} row{} by {} column{}{}. They can sort it by any column and copy it, formatted (for mail, Teams, ITGlue or a document) or as Markdown. Don't repeat it or write it out as a Markdown table.",
            if n == 1 { "" } else { "s" },
            self.columns.len(),
            if self.columns.len() == 1 { "" } else { "s" },
            if self.cut > 0 { format!(" (the first {MOST_ROWS} shown)") } else { String::new() }
        )
    }
}

/// A CSV or TSV file's lines, split into cells (quotes, doubled quotes and line breaks in quotes
/// as CSV has them); the delimiter by its name, else its first line.
pub fn split(text: &str, name: &str) -> Vec<Vec<String>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let first = text.lines().next().unwrap_or("");
    let delim = if name.to_lowercase().ends_with(".tsv") || first.contains('\t') {
        '\t'
    } else if first.matches(';').count() > first.matches(',').count() {
        ';'
    } else {
        ','
    };
    let (mut rows, mut row, mut cur, mut quoted) = (Vec::new(), Vec::new(), String::new(), false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' if quoted => quoted = false,
            '"' if cur.is_empty() => quoted = true,
            c if c == delim && !quoted => row.push(std::mem::take(&mut cur)),
            '\r' if !quoted => {}
            '\n' if !quoted => {
                row.push(std::mem::take(&mut cur));
                if row.iter().any(|x| !x.is_empty()) {
                    rows.push(std::mem::take(&mut row));
                } else {
                    row.clear();
                }
                if rows.len() > MOST_ROWS {
                    break;
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() || !row.is_empty() {
        row.push(cur);
        rows.push(row);
    }
    rows
}

/// A file's text: read here, or inside the tab's sandbox (bwrap's arguments) if it has one.
pub fn load(path: &Path, sandbox: Option<&[String]>) -> Result<String, String> {
    let lower = path.to_string_lossy().to_lowercase();
    if [".xlsx", ".xls", ".ods", ".numbers"].iter().any(|e| lower.ends_with(e)) {
        return Err("That's a spreadsheet file, which isn't read yet: save it as CSV, or give its rows.".into());
    }
    let mut out = Vec::new();
    match sandbox {
        None => {
            std::fs::File::open(path).and_then(|f| f.take(MOST_BYTES).read_to_end(&mut out)).map_err(|e| format!("Couldn't read {}: {e}.", path.display()))?;
        }
        Some(args) => {
            let o = std::process::Command::new("bwrap")
                .args(args)
                .args(["--unshare-net", "--", "head", "-c", &MOST_BYTES.to_string(), "--"])
                .arg(path)
                .stdin(std::process::Stdio::null())
                .output()
                .map_err(|e| format!("Couldn't read it in the sandbox: {e}."))?;
            if !o.status.success() {
                return Err(format!("Not found in this tab's sandbox: {}.", path.display()));
            }
            out = o.stdout;
        }
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// The call's work, off the window's thread: what Claude hears, whether it's an error, and the
/// table.
pub fn run(input: &Value, cwd: &Path, sandbox: Option<&[String]>) -> (String, bool, Option<Table>) {
    let read = match input.get("path").and_then(Value::as_str).map(str::trim).filter(|p| !p.is_empty()) {
        None => None,
        Some(p) => {
            let path = crate::config::expand(p);
            let path = if path.is_absolute() { path } else { cwd.join(path) };
            match load(&path, sandbox) {
                Ok(text) => {
                    let name = path.file_name().map_or_else(|| p.to_string(), |n| n.to_string_lossy().into_owned());
                    Some((split(&text, &name), name))
                }
                Err(e) => return (e, true, None),
            }
        }
    };
    match Table::new(input, read) {
        Ok(t) => (t.reply(), false, Some(t)),
        Err(e) => (e, true, None),
    }
}

// ------------------------------------------------------------------------------- copying ---

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Its rows as copied: the order shown, then totals (each row's cells' text).
fn copied_rows(t: &Table) -> Vec<(bool, Vec<&Cell>)> {
    let mut out: Vec<(bool, Vec<&Cell>)> = t.order().into_iter().map(|i| (false, t.rows[i].iter().collect())).collect();
    if let Some(tot) = &t.totals {
        out.push((true, tot.iter().collect()));
    }
    out
}

/// A status's colours for mail (its text, its pill), light whatever the theme.
fn mail_colours(s: Status) -> (&'static str, &'static str) {
    match s {
        Status::Ok => ("#1a7f37", "#dafbe1"),
        Status::Warn => ("#9a6700", "#fff8c5"),
        Status::Fail => ("#cf222e", "#ffebe9"),
        Status::Running => ("#0969da", "#ddf4ff"),
        Status::Skipped | Status::Info => ("#57606a", "#eaeef2"),
    }
}

/// As HTML with its styles inline (mail and chat drop style sheets): what Outlook, Teams,
/// ITGlue, documents and spreadsheets keep the look of.
pub fn html(t: &Table) -> String {
    let font = "font-family:'Segoe UI',-apple-system,Helvetica,Arial,sans-serif;font-size:14px;color:#1f2328";
    let mut h = String::from("<meta charset=\"utf-8\">");
    if !t.title.is_empty() {
        h.push_str(&format!("<p style=\"{font};font-size:16px;font-weight:600;margin:0 0 4px 0\">{}</p>", escape(&t.title)));
    }
    if !t.note.is_empty() {
        h.push_str(&format!("<p style=\"{font};color:#57606a;margin:0 0 8px 0\">{}</p>", escape(&t.note)));
    }
    let cell_css = |right: bool| format!("padding:6px 12px;border:1px solid #d0d7de;text-align:{};vertical-align:top", if right { "right" } else { "left" });
    h.push_str(&format!("<table style=\"border-collapse:collapse;{font}\"><thead><tr>"));
    for c in &t.columns {
        h.push_str(&format!("<th style=\"{};background:#f6f8fa;font-weight:600\">{}</th>", cell_css(c.right), escape(&c.name)));
    }
    h.push_str("</tr></thead><tbody>");
    for (total, row) in copied_rows(t) {
        h.push_str(if total { "<tr style=\"font-weight:600;background:#f6f8fa\">" } else { "<tr>" });
        for (c, x) in row.iter().enumerate() {
            let body = match x.status {
                Some(s) => {
                    let (fg, bg) = mail_colours(s);
                    let text = if x.text.is_empty() { s.word().to_string() } else { x.text.clone() };
                    format!("<span style=\"color:{fg};background:{bg};padding:1px 8px;border-radius:10px;font-weight:600\">{}</span>", escape(&text))
                }
                None => escape(&x.text),
            };
            h.push_str(&format!("<td style=\"{}\">{body}</td>", cell_css(t.columns[c].right)));
        }
        h.push_str("</tr>");
    }
    h.push_str("</tbody></table>");
    h
}

/// As plain text, its columns lined up (for what can't take HTML).
pub fn text(t: &Table) -> String {
    let rows = copied_rows(t);
    let widths: Vec<usize> = (0..t.columns.len()).map(|c| rows.iter().map(|r| r.1[c].text.chars().count()).chain([t.columns[c].name.chars().count()]).max().unwrap_or(0)).collect();
    let fmt = |cells: Vec<&str>| -> String {
        cells
            .iter()
            .enumerate()
            .map(|(c, s)| {
                let pad = widths[c].saturating_sub(s.chars().count());
                if t.columns[c].right { format!("{}{s}", " ".repeat(pad)) } else { format!("{s}{}", " ".repeat(pad)) }
            })
            .collect::<Vec<_>>()
            .join("  ")
            .trim_end()
            .to_string()
    };
    let mut out = Vec::new();
    if !t.title.is_empty() {
        out.push(t.title.clone());
    }
    if !t.note.is_empty() {
        out.push(t.note.clone());
    }
    if !out.is_empty() {
        out.push(String::new());
    }
    out.push(fmt(t.columns.iter().map(|c| c.name.as_str()).collect()));
    out.push(widths.iter().map(|w| "-".repeat(*w)).collect::<Vec<_>>().join("  "));
    for (_, r) in &rows {
        out.push(fmt(r.iter().map(|x| x.text.as_str()).collect()));
    }
    out.join("\n") + "\n"
}

/// As a Markdown table.
pub fn markdown(t: &Table) -> String {
    let esc = |s: &str| s.replace('|', "\\|");
    let mut out = Vec::new();
    if !t.title.is_empty() {
        out.push(format!("**{}**", esc(&t.title)));
        out.push(String::new());
    }
    out.push(format!("| {} |", t.columns.iter().map(|c| esc(&c.name)).collect::<Vec<_>>().join(" | ")));
    out.push(format!("|{}|", t.columns.iter().map(|c| if c.right { " ---: " } else { " --- " }).collect::<Vec<_>>().join("|")));
    for (total, r) in copied_rows(t) {
        let cells: Vec<String> = r.iter().map(|x| if total && !x.text.is_empty() { format!("**{}**", esc(&x.text)) } else { esc(&x.text) }).collect();
        out.push(format!("| {} |", cells.join(" | ")));
    }
    out.join("\n") + "\n"
}

/// A click: sorted by a column (again: the other way, then not), more rows, copied.
pub fn act(t: &Table, a: Act) {
    let Ok(mut v) = t.view.lock() else { return };
    match a {
        Act::Sort(c) => {
            let c = usize::from(c);
            // Figures biggest first; statuses worst first; words A to Z.
            let first_desc = matches!(t.columns.get(c).map(|x| x.kind), Some(Kind::Number | Kind::Percent));
            v.sort = match v.sort {
                Some((k, d)) if k == c && d == first_desc => Some((c, !d)),
                Some((k, _)) if k == c => None,
                _ => Some((c, first_desc)),
            };
        }
        Act::More => v.shown += MORE,
        Act::Copy(k) => v.copied = Some((Instant::now(), k)),
        _ => {}
    }
}

/// What a copy button puts on the clipboard: HTML and plain text, or Markdown.
pub enum Clip {
    Rich { html: String, plain: String },
    Text(String),
}

pub fn clip(t: &Table, k: u8) -> Clip {
    if k == 1 { Clip::Text(markdown(t)) } else { Clip::Rich { html: html(t), plain: text(t) } }
}

// ------------------------------------------------------------------------------- drawing ---

/// The panel over its band: the rows it needs (none if none of it is on screen).
#[allow(clippy::too_many_arguments)]
pub fn draw(d: &mut Desk, band: &Band, t: &Table, at: (f32, f32), cell: (f32, f32), mouse: (f32, f32), hits: &mut Vec<Hit>) -> Option<usize> {
    let (cw, ch) = cell;
    let x = at.0 + band.col as f32 * cw;
    let top = at.1 + band.row as f32 * ch;
    let full = band.cols as f32 * cw;
    // As wide as the conversation: no dead space beside it.
    let w = (full - d.u(10.0)).max(d.u(160.0));
    let most_h = (crate::panel::MOST_ROWS - 2) as f32 * ch;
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
        h = Some(lay(d, t, x, top, w, most_h, m, &mut hit));
        d.clip(None);
    }
    h.map(|h| (h / ch).ceil() as usize)
}

/// A cell's natural width (its text, pill or bar and figure).
fn cell_w(d: &mut Desk, col: &Column, x: &Cell, bold: bool) -> f32 {
    let tw = d.width(&x.text, desk::BODY, bold);
    match (x.status, col.kind) {
        (Some(_), _) => {
            let t = if x.text.is_empty() { x.status.map_or("", |s| s.word()) } else { &x.text };
            d.width(t, desk::SMALL, true) + d.u(20.0)
        }
        (None, Kind::Percent) => tw + d.u(70.0),
        _ => tw,
    }
}

/// The columns' widths across `avail`: each as wide as it needs, the rest of the width to the
/// text ones; if it's too narrow, text ones shrink first (their cells cut short).
fn widths(d: &mut Desk, t: &Table, sample: &[usize], avail: f32) -> Vec<f32> {
    let pad = d.u(12.0);
    let arrow = d.u(14.0);
    let mut natural: Vec<f32> = t
        .columns
        .iter()
        .enumerate()
        .map(|(c, col)| {
            let head = d.width(&col.name, desk::SMALL, true) + arrow;
            let mut most = head;
            for &i in sample {
                most = most.max(cell_w(d, col, &t.rows[i][c], false));
            }
            if let Some(tot) = &t.totals {
                most = most.max(cell_w(d, col, &tot[c], true));
            }
            most + 2.0 * pad
        })
        .collect();
    let sum: f32 = natural.iter().sum();
    let texts: Vec<usize> = (0..natural.len()).filter(|&c| t.columns[c].kind == Kind::Text).collect();
    if sum <= avail {
        // Room over: shared by all, text columns (which can use it) getting twice their share.
        let extra = avail - sum;
        let weight = |c: usize| natural[c] * if t.columns[c].kind == Kind::Text { 2.0 } else { 1.0 };
        let all: f32 = (0..natural.len()).map(weight).sum::<f32>().max(1.0);
        let add: Vec<f32> = (0..natural.len()).map(|c| extra * weight(c) / all).collect();
        for (n, a) in natural.iter_mut().zip(add) {
            *n += a;
        }
        return natural;
    }
    // Too wide: text columns down toward a floor, then everything in proportion.
    let floor = d.u(90.0);
    let mut over = sum - avail;
    let give: f32 = texts.iter().map(|&c| (natural[c] - floor).max(0.0)).sum();
    if give > 0.0 {
        let take = over.min(give);
        for &c in &texts {
            natural[c] -= take * (natural[c] - floor).max(0.0) / give;
        }
        over -= take;
    }
    if over > 0.5 {
        let total: f32 = natural.iter().sum();
        for n in &mut natural {
            *n *= avail / total;
        }
    }
    natural
}

/// The panel drawn from (x, top), `w` wide (`most_h` tall at most): its height.
#[allow(clippy::too_many_arguments)]
fn lay(d: &mut Desk, t: &Table, x: f32, top: f32, w: f32, most_h: f32, mouse: Option<(f32, f32)>, hit: &mut dyn FnMut(Rect, Act)) -> f32 {
    let l = d.look;
    let under = |r: &Rect| mouse.is_some_and(|(mx, my)| r.contains(mx, my));
    let (pad, cpad) = (d.u(16.0), d.u(12.0));
    let tp = crate::report::pitch(d, desk::TITLE);
    let lp = crate::report::pitch(d, desk::SMALL);
    let row_h = d.u(34.0);
    let (sort, shown, copied) = t.view.lock().map(|v| (v.sort, v.shown, v.copied)).unwrap_or((None, SHOWN, None));
    let order = t.order();
    let y0 = top + d.u(4.0);
    let mark = d.ops.len();
    let mut y = y0 + pad;
    // The title, its note, and the copy buttons.
    let mut bx = x + w - pad;
    let by = y + d.u(1.0);
    for (k, label) in [(1u8, "Markdown"), (0u8, "Copy")] {
        let done = copied.is_some_and(|(at, which)| which == k && at.elapsed() < COPIED_FOR);
        let label = if done { "Copied ✓" } else { label };
        let bw = d.width(label, desk::BODY, true) + d.u(26.0);
        let q = Rect::new(bx - bw, by, bw, d.u(30.0));
        d.button(q, label, if k == 0 { desk::Btn::Suggested } else { desk::Btn::Normal }, under(&q));
        hit(q, Act::Copy(k));
        bx = q.x - d.u(8.0);
    }
    let room = bx - d.u(12.0) - (x + pad);
    let n = t.rows.len() + t.cut;
    let count = format!("{n} row{} · {} column{}", if n == 1 { "" } else { "s" }, t.columns.len(), if t.columns.len() == 1 { "" } else { "s" });
    if t.title.is_empty() {
        d.text(x + pad, by + d.u(15.0), &count, desk::BODY, false, l.dim);
        y = by + d.u(30.0) + d.u(10.0);
    } else {
        let title = d.fit(&t.title, desk::TITLE, true, room.max(d.u(40.0)));
        d.text(x + pad, y + tp / 2.0, &title, desk::TITLE, true, l.fg);
        y += tp;
        let sub = if t.note.is_empty() { count.clone() } else { format!("{} · {count}", t.note) };
        let sub = d.fit(&sub, desk::SMALL, false, room.max(d.u(40.0)));
        d.text(x + pad, y + lp / 2.0, &sub, desk::SMALL, false, l.dim);
        y = (y + lp).max(by + d.u(30.0)) + d.u(12.0);
    }
    // The columns, as wide as fit.
    let (tx, tw) = (x + d.u(4.0), w - d.u(8.0));
    let sample: Vec<usize> = order.iter().copied().take(400).collect();
    let cols = widths(d, t, &sample, tw);
    let lefts: Vec<f32> = cols
        .iter()
        .scan(tx, |at, cw| {
            let x0 = *at;
            *at += cw;
            Some(x0)
        })
        .collect();
    // The header: names, the sorted one's arrow; a click sorts.
    let hy = y;
    d.fill(Rect::new(tx, hy, tw, row_h), d.u(6.0), desk::mix(l.card, l.fg, if l.light { 0.04 } else { 0.05 }));
    for (c, col) in t.columns.iter().enumerate() {
        let q = Rect::new(lefts[c], hy, cols[c], row_h);
        let hot = under(&q);
        let arrow = match sort {
            Some((k, true)) if k == c => " ↓",
            Some((k, false)) if k == c => " ↑",
            _ => "",
        };
        let label = d.fit(&format!("{}{arrow}", col.name), desk::SMALL, true, cols[c] - 2.0 * cpad);
        let colour = if hot || !arrow.is_empty() { l.fg } else { l.dim };
        if col.right {
            d.text_right(q.r() - cpad, hy + row_h / 2.0, &label, desk::SMALL, true, colour);
        } else {
            d.text(q.x + cpad, hy + row_h / 2.0, &label, desk::SMALL, true, colour);
        }
        hit(q, Act::Sort(c as u16));
    }
    y += row_h;
    // The rows, as many as asked for and fit.
    let foot_h = d.u(40.0);
    let fit_rows = (((top + most_h - y - foot_h - if t.totals.is_some() { row_h } else { 0.0 } - pad) / row_h).floor().max(1.0)) as usize;
    let showing = shown.min(order.len()).min(fit_rows);
    let draw_row = |d: &mut Desk, y: f32, row: &[Cell], bold: bool| {
        let cy = y + row_h / 2.0;
        for (c, col) in t.columns.iter().enumerate() {
            let x0 = lefts[c];
            let room = cols[c] - 2.0 * cpad;
            let cellv = &row[c];
            if let Some(s) = cellv.status {
                let text = if cellv.text.is_empty() { s.word().to_string() } else { cellv.text.clone() };
                let text = d.fit(&text, desk::SMALL, true, room - d.u(20.0));
                let pw = d.width(&text, desk::SMALL, true) + d.u(20.0);
                let ph = d.u(22.0);
                let px = if col.right { x0 + cols[c] - cpad - pw } else { x0 + cpad };
                let c2 = s.colour(&l);
                d.fill(Rect::new(px, (cy - ph / 2.0).round(), pw, ph), ph / 2.0, desk::mix(l.card, c2, if l.light { 0.14 } else { 0.2 }));
                d.text(px + d.u(10.0), cy, &text, desk::SMALL, true, c2);
                continue;
            }
            if cellv.text.is_empty() {
                continue;
            }
            let text = d.fit(&cellv.text, desk::BODY, bold, room);
            if col.kind == Kind::Percent
                && let Some(p) = cellv.num
            {
                // Its bar just before its figure, whichever side that's on.
                let bw = d.u(56.0).min(room * 0.5);
                let bh = d.u(6.0);
                let gap = d.u(10.0);
                let fig_w = d.width(&text, desk::BODY, bold).max(d.width("100%", desk::BODY, bold));
                let bxx = if col.right { x0 + cols[c] - cpad - fig_w - gap - bw } else { x0 + cpad };
                d.fill(Rect::new(bxx, (cy - bh / 2.0).round(), bw, bh), bh / 2.0, desk::mix(l.card, l.fg, if l.light { 0.1 } else { 0.12 }));
                if p > 0.0 {
                    d.fill(Rect::new(bxx, (cy - bh / 2.0).round(), (bw * (p / 100.0).clamp(0.0, 1.0) as f32).max(bh), bh), bh / 2.0, l.accent);
                }
            }
            if col.right {
                d.text_right(x0 + cols[c] - cpad, cy, &text, desk::BODY, bold, l.fg);
            } else if col.kind == Kind::Percent {
                d.text(x0 + cpad + d.u(66.0).min(room * 0.5 + d.u(10.0)), cy, &text, desk::BODY, bold, l.fg);
            } else {
                d.text(x0 + cpad, cy, &text, desk::BODY, bold, l.fg);
            }
        }
    };
    for (k, &i) in order.iter().take(showing).enumerate() {
        if k > 0 {
            d.row_line(tx + d.u(4.0), tx + tw - d.u(4.0), y);
        }
        let q = Rect::new(tx, y + 1.0, tw, row_h - 2.0);
        if under(&q) {
            d.fill(q, d.u(6.0), l.hover);
        }
        draw_row(d, y, &t.rows[i], false);
        y += row_h;
    }
    if let Some(tot) = &t.totals {
        let line = d.u(2.0).max(1.0);
        d.fill(Rect::new(tx + d.u(4.0), y, tw - d.u(8.0), line), 0.0, l.sep);
        draw_row(d, y, tot, true);
        y += row_h;
    }
    // What isn't shown: more to show, or that Copy has them all.
    let left = order.len() - showing;
    if left > 0 || t.cut > 0 {
        d.row_line(tx + d.u(4.0), tx + tw - d.u(4.0), y);
        let cy = y + foot_h / 2.0;
        if left > 0 && showing < fit_rows {
            let label = format!("Show {} more", left.min(MORE));
            let q = Rect::new(tx, y + d.u(3.0), d.width(&label, desk::BODY, true) + 2.0 * cpad, foot_h - d.u(6.0));
            if under(&q) {
                d.fill(q, d.u(6.0), l.hover);
            }
            d.text(tx + cpad, cy, &label, desk::BODY, true, l.accent);
            hit(q, Act::More);
        }
        let all = if t.cut > 0 {
            format!("The first {MOST_ROWS} rows of {n}")
        } else if showing >= fit_rows {
            format!("{showing} of {} shown: Copy has them all", order.len())
        } else {
            format!("{showing} of {} shown", order.len())
        };
        d.text_right(tx + tw - cpad, cy, &all, desk::SMALL, false, l.faint);
        y += foot_h;
    }
    y += pad - d.u(4.0);
    crate::report::under_card(d, mark, Rect::new(x, y0, w, y - y0));
    y - top + d.u(6.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        serde_json::json!({
            "title": "Backups last night",
            "note": "From the NAS's log",
            "columns": ["Host", "Size", {"name": "Used", "format": "percent"}, "Result"],
            "rows": [["web-01", 120.5, "45%", "passed"], ["db-01", 2048, "91%", "failed"], ["mail", 8, "12%", {"value": "slow", "status": "warn"}]],
            "totals": true
        })
    }

    #[test]
    fn rows_are_read_with_their_kinds_and_totals() {
        let t = Table::new(&sample(), None).unwrap();
        assert_eq!(t.columns.iter().map(|c| (c.kind, c.right)).collect::<Vec<_>>(), [(Kind::Text, false), (Kind::Number, true), (Kind::Percent, true), (Kind::Status, false)]);
        assert_eq!((t.rows[1][1].text.as_str(), t.rows[1][1].num, t.rows[1][3].status), ("2048", Some(2048.0), Some(Status::Fail)));
        assert_eq!((t.rows[2][3].text.as_str(), t.rows[2][3].status), ("slow", Some(Status::Warn)), "a status given with its text");
        let tot = t.totals.as_ref().unwrap();
        assert_eq!((tot[0].text.as_str(), tot[1].text.as_str(), tot[2].text.as_str()), ("Total", "2176.5", ""));
        // Object rows: their keys are the columns.
        let t = Table::new(&serde_json::json!({"rows": [{"User": "ann", "Seats": 3}, {"User": "bob", "Seats": 12, "Plan": "Team"}]}), None).unwrap();
        assert_eq!(t.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["User", "Seats", "Plan"]);
        assert_eq!((t.rows[0][2].text.as_str(), t.rows[1][2].text.as_str()), ("", "Team"));
        assert!(Table::new(&serde_json::json!({"rows": []}), None).is_err());
        assert_eq!(
            (figure("1,234"), figure("3.5 GB"), figure("250 ms"), figure("$12.50"), figure("v2"), figure("n/a")),
            (Some(1234.0), Some(3.5 * 1024f64.powi(3)), Some(0.25), Some(12.5), None, None)
        );
        assert_eq!((figure("12 MB/s"), figure("3 min"), figure("45%")), (Some(12.0 * 1024.0 * 1024.0), Some(180.0), Some(45.0)));
        assert!(numeric("1,234") && numeric("45%") && numeric("3.2 GB") && numeric("12 hosts"));
        assert!(!numeric("Windows 11") && !numeric("v2.1") && !numeric("2026-12-12") && !numeric("10.0.0.1") && !numeric("3 of the servers"));
        assert_eq!(
            (duration("1 h 40 min"), duration("2d 4h"), duration("3m12s"), duration("12 min"), duration("12 hosts"), duration("web-01")),
            (Some(6000.0), Some(187_200.0), Some(192.0), Some(720.0), None, None)
        );
        // Totals in the cells' own units.
        let c = |t: &str| cell(&Value::String(t.into()));
        let tot = |v: &[&str]| total(&v.iter().map(|t| c(t)).collect::<Vec<_>>().iter().collect::<Vec<_>>());
        assert_eq!(tot(&["120.5 GB", "8 GB"]), Some("128.5 GB".into()));
        assert_eq!(tot(&["$12.50", "$7.25"]), Some("$19.75".into()));
        assert_eq!(tot(&["2 TB", "512 GB"]), Some("2.5 TB".into()));
        assert_eq!(tot(&["1 h 40 min", "20 min"]), Some("2 h 0 min".into()));
        assert_eq!(tot(&["3 hosts", "12 users"]), None);
    }

    #[test]
    fn it_sorts_by_a_click_on_a_column_then_back() {
        let t = Table::new(&sample(), None).unwrap();
        let names = |t: &Table| t.order().iter().map(|&i| t.rows[i][0].text.clone()).collect::<Vec<_>>();
        act(&t, Act::Sort(1));
        assert_eq!(names(&t), ["db-01", "web-01", "mail"], "figures: biggest first");
        act(&t, Act::Sort(1));
        assert_eq!(names(&t), ["mail", "web-01", "db-01"]);
        act(&t, Act::Sort(1));
        assert_eq!(names(&t), ["web-01", "db-01", "mail"], "then as given");
        act(&t, Act::Sort(0));
        assert_eq!(names(&t), ["db-01", "mail", "web-01"], "words: A to Z");
        act(&t, Act::Sort(3));
        assert_eq!(names(&t), ["db-01", "mail", "web-01"], "statuses: worst first");
    }

    #[test]
    fn it_copies_as_html_text_and_markdown_in_the_order_shown() {
        let t = Table::new(&sample(), None).unwrap();
        act(&t, Act::Sort(1));
        let h = html(&t);
        assert!(h.starts_with("<meta charset=\"utf-8\"><p style="), "{h}");
        assert!(h.contains(">Backups last night</p>") && h.contains("<th style=\"padding:6px 12px;border:1px solid #d0d7de;text-align:right"), "{h}");
        assert!(h.find("db-01").unwrap() < h.find("web-01").unwrap(), "sorted as shown");
        assert!(h.contains("color:#cf222e;background:#ffebe9") && h.contains(">failed</span>"), "a status as a pill, in mail's colours");
        assert!(h.contains("<tr style=\"font-weight:600;background:#f6f8fa\"><td style=\"padding:6px 12px;border:1px solid #d0d7de;text-align:left;vertical-align:top\">Total</td>"), "{h}");
        let esc = Table::new(&serde_json::json!({"rows": [["<b>&</b>"]]}), None).unwrap();
        assert!(html(&esc).contains("&lt;b&gt;&amp;&lt;/b&gt;"));
        let p = text(&t);
        assert!(p.starts_with("Backups last night\nFrom the NAS's log\n\nHost      Size  Used  Result\n------  ------  ----  ------\ndb-01     2048   91%  failed\n"), "{p}");
        let m = markdown(&t);
        assert!(m.contains("| Host | Size | Used | Result |\n| --- | ---: | ---: | --- |\n| db-01 | 2048 | 91% | failed |"), "{m}");
        assert!(m.contains("| **Total** | **2176.5** |  |  |"), "{m}");
        assert!(matches!(clip(&t, 0), Clip::Rich { .. }) && matches!(clip(&t, 1), Clip::Text(_)));
    }

    #[test]
    fn csv_and_tsv_files_are_split_as_they_should_be() {
        let rows = split("\u{feff}name,note,size\r\n\"Smith, J\",\"said \"\"hi\"\"\",12\n\nb,\"two\nlines\",3\n", "x.csv");
        assert_eq!(rows, [vec!["name", "note", "size"], vec!["Smith, J", "said \"hi\"", "12"], vec!["b", "two\nlines", "3"]]);
        assert_eq!(split("a;b\n1;2\n", "x.txt")[1], ["1", "2"], "semicolons, as some spreadsheets write");
        assert_eq!(split("a\tb\n1,5\t2\n", "x.tsv")[1], ["1,5", "2"]);
        let dir = std::env::temp_dir().join(format!("crud-table-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("hosts.csv"), "Host,Uptime\nweb-01,99.9%\ndb-01,97.5%\n").unwrap();
        let (said, bad, t) = run(&serde_json::json!({"path": "hosts.csv", "title": "Uptime"}), &dir, None);
        assert!(!bad && said.contains("the table \"Uptime\" from hosts.csv, 2 rows by 2 columns"), "{said}");
        assert_eq!(t.unwrap().columns[1].kind, Kind::Percent);
        let (said, bad, _) = run(&serde_json::json!({"path": "book.xlsx"}), &dir, None);
        assert!(bad && said.contains("save it as CSV"), "{said}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn it_draws_as_a_card_with_its_buttons_and_fills_its_width() {
        let mut f = desk::test_fonts();
        let look = desk::Look::new(&crate::theme::palette(&crate::theme::Appearance::default()));
        let t = Table::new(&sample(), None).unwrap();
        for w in [500.0, 1400.0] {
            let mut d = Desk::new(&mut f, look, 1.0);
            let mut acts = Vec::new();
            let h = lay(&mut d, &t, 0.0, 0.0, w, 5000.0, None, &mut |r, a| acts.push((r, a)));
            let texts: Vec<String> = d.ops.iter().filter_map(|o| if let desk::Op::Text { s, .. } = o { Some(s.clone()) } else { None }).collect();
            for want in ["Backups last night", "Copy", "Markdown", "Host", "db-01", "failed", "Total"] {
                assert!(texts.iter().any(|s| s.contains(want)), "{want} in {texts:?}");
            }
            assert!(acts.iter().any(|a| a.1 == Act::Copy(0)) && acts.iter().filter(|a| matches!(a.1, Act::Sort(_))).count() == 4);
            // The header's cells reach across the whole width.
            let last = acts.iter().filter(|a| matches!(a.1, Act::Sort(_))).map(|a| a.0.r()).fold(0.0, f32::max);
            assert!((last - (w - 4.0)).abs() < 1.5, "{last} of {w}");
            assert!(h > 150.0);
        }
        // Many rows: some shown, then "Show more".
        let many = Table::new(&serde_json::json!({"rows": (0..60).map(|i| vec![i]).collect::<Vec<_>>()}), None).unwrap();
        let mut d = Desk::new(&mut f, look, 1.0);
        let mut more = false;
        lay(&mut d, &many, 0.0, 0.0, 800.0, 5000.0, None, &mut |_, a| more |= a == Act::More);
        assert!(more);
        assert!(many.reply().contains("60 rows by 1 column"));
    }
}
