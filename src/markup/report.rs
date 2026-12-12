//! show_report: a card Claude fills in (a status, a summary, key figures, and sections of
//! bullets, tables and progress bars), drawn in the conversation as text, in its colours, so it
//! reads like the rest and copies like the rest.

use super::*;

pub const TOOL: &str = "mcp__crud__show_report";

/// Rows (bullets, table rows, bars) drawn at most, all sections together.
const MOST_ROWS: usize = 500;
/// A progress bar's cells at most, and a bar in a table cell.
const BAR_W: usize = 24;
const CELL_BAR_W: usize = 10;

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
        "description": "Show the user a report in Crud-Code, the app this conversation runs in: a title, a status, a short summary, key figures as tiles, and sections of bullets, tables and progress bars, drawn neatly in the conversation, in its colours. Use it to sum up work done (a long or overnight run, builds, tests, benchmarks, profiling or fixes), progress on a task, or results the user asked for, instead of long Markdown lists or tables. Keep it concise. Table cells and bullets can carry a status (a coloured mark), a bar or a sparkline. Text takes **bold** and `code`. The user reads it there, so don't repeat or sum it up afterwards.",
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
    sanitize(input.get("title").and_then(Value::as_str).unwrap_or("")).replace('\n', " ")
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Status {
    Ok,
    Warn,
    Fail,
    Running,
    Skipped,
    Info,
}

impl Status {
    fn of(v: Option<&Value>) -> Option<Status> {
        let s = v?.as_str()?.trim().to_lowercase();
        Some(match s.as_str() {
            "done" | "ok" | "pass" | "passed" | "success" | "succeeded" | "good" | "fixed" | "complete" | "completed" => Status::Ok,
            "warning" | "warn" | "partial" | "flaky" | "slow" => Status::Warn,
            "failed" | "fail" | "error" | "bad" | "broken" | "crash" | "crashed" => Status::Fail,
            "running" | "in progress" | "in_progress" | "pending" | "working" | "started" => Status::Running,
            "skipped" | "skip" | "cancelled" | "canceled" | "n/a" => Status::Skipped,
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
            Status::Info => "•",
        }
    }
    fn word(self) -> &'static str {
        match self {
            Status::Ok => "Done",
            Status::Warn => "Warning",
            Status::Fail => "Failed",
            Status::Running => "Running",
            Status::Skipped => "Skipped",
            Status::Info => "Note",
        }
    }
    /// Its colour: the diff's green and red (which text colours recolour), amber, blue, dim.
    fn colour(self) -> u32 {
        match self {
            Status::Ok => ADD_GUT,
            Status::Warn => COL_WARN,
            Status::Fail => DEL_GUT,
            Status::Running => HL_FN,
            Status::Skipped | Status::Info => COL_DIM,
        }
    }
}

/// `s`, its **bold** and `code` drawn, in `base`.
fn rich(s: &str, base: Sty) -> Vec<Cell> {
    let chars: Vec<char> = sanitize(s).replace('\n', " ").chars().collect();
    let mut out = Vec::new();
    inline(&chars, base, &mut out);
    out
}

/// A number as people write it: whole ones without ".0", others to two places at most.
fn number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        let s = format!("{n:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// A bar `w` cells wide, `frac` of it drawn in `fg` and the rest dim: a heavy line, with a half
/// cell at its end (rows of them keep apart, as whole blocks wouldn't).
fn bar(frac: f64, w: usize, fg: u32) -> Vec<Cell> {
    let frac = if frac.is_finite() { frac.clamp(0.0, 1.0) } else { 0.0 };
    let halves = (frac * (w * 2) as f64).round() as usize;
    (0..w)
        .map(|k| match halves.saturating_sub(k * 2) {
            0 if k * 2 == halves && k > 0 => ('╺', Sty::new(COL_SEP)),
            0 => ('━', Sty::new(COL_SEP)),
            1 => ('╸', Sty::new(fg)),
            _ => ('━', Sty::new(fg)),
        })
        .collect()
}

/// A sparkline of `vals`, lowest to highest (short of a whole cell, so rows keep apart).
fn spark(vals: &[f64]) -> String {
    const LEVELS: [char; 7] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇'];
    let vals: Vec<f64> = vals.iter().copied().filter(|v| v.is_finite()).collect();
    let (lo, hi) = vals.iter().fold((f64::MAX, f64::MIN), |(a, b), &v| (a.min(v), b.max(v)));
    vals.iter().map(|&v| if hi > lo { LEVELS[(((v - lo) / (hi - lo)) * 6.0).round() as usize] } else { LEVELS[3] }).collect()
}

/// A table cell, a bullet's or a figure's value: text, a number, or a status, bar, sparkline
/// and text.
fn cell(v: &Value, base: Sty) -> Vec<Cell> {
    match v {
        Value::String(s) => rich(s, base),
        Value::Number(n) => cells_of(&number(n.as_f64().unwrap_or(0.0)), base),
        Value::Bool(b) => {
            let s = if *b { Status::Ok } else { Status::Fail };
            cells_of(s.mark(), Sty::new(s.colour()).bold())
        }
        Value::Object(o) => {
            let mut out = Vec::new();
            let st = Status::of(o.get("status"));
            if let Some(s) = st {
                push(&mut out, s.mark(), Sty::new(s.colour()).bold());
            }
            if let Some(f) = o.get("bar").and_then(Value::as_f64) {
                if !out.is_empty() {
                    push(&mut out, " ", base);
                }
                out.extend(bar(f, CELL_BAR_W, st.map_or(HL_FN, Status::colour)));
            }
            if let Some(vals) = o.get("spark").and_then(Value::as_array) {
                let vals: Vec<f64> = vals.iter().filter_map(Value::as_f64).collect();
                if !vals.is_empty() {
                    if !out.is_empty() {
                        push(&mut out, " ", base);
                    }
                    push(&mut out, &spark(&vals), Sty::new(st.map_or(HL_FN, Status::colour)));
                }
            }
            let text = match o.get("text").or_else(|| o.get("value")) {
                Some(Value::String(s)) => rich(s, base),
                Some(Value::Number(n)) => cells_of(&number(n.as_f64().unwrap_or(0.0)), base),
                _ => Vec::new(),
            };
            if !text.is_empty() && !out.is_empty() {
                push(&mut out, " ", base);
            }
            out.extend(text);
            out
        }
        _ => Vec::new(),
    }
}

/// True if the column (after its header) is numbers, figures with units, or empty: set right.
fn numeric(rows: &[Vec<Value>], c: usize) -> bool {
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

/// The report `input` describes, into `o` (under the result's lead).
pub(super) fn draw(o: &mut Out, input: &Value) {
    let text = Sty::new(FG_ASSISTANT);
    let dim = Sty::new(COL_DIM);
    let mut rows_left = MOST_ROWS;
    let mut drawn = false;
    // A blank row between parts.
    let gap = |o: &mut Out, drawn: &mut bool| {
        if *drawn {
            o.text("", text);
        }
        *drawn = true;
    };

    // Its status and summary: "✓ Done  Three runs, one crash found and fixed."
    let status = Status::of(input.get("status"));
    let summary = input.get("summary").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    if status.is_some() || summary.is_some() {
        let mut first = Vec::new();
        if let Some(s) = status {
            push(&mut first, &format!("{} {}", s.mark(), s.word()), Sty::new(s.colour()).bold());
            push(&mut first, "  ", text);
        }
        let cont = vec![(' ', text); if summary.is_some() { cells_width(&first) as usize } else { 0 }];
        let body = summary.map(|s| rich(s, text)).unwrap_or_default();
        o.keep_first = true;
        o.put(&first, &cont, &body, None, None);
        o.keep_first = false;
        drawn = true;
    }

    // Key figures: tiles, as many to a row as fit, the value over its label.
    let stats = input.get("stats").and_then(Value::as_array).cloned().unwrap_or_default();
    let tiles: Vec<(Vec<Cell>, Vec<Cell>)> = stats
        .iter()
        .filter_map(|s| {
            let st = Status::of(s.get("status"));
            let fg = st.map_or(FG_ASSISTANT, Status::colour);
            let mut value = Vec::new();
            if let Some(st) = st.filter(|s| !matches!(s, Status::Info)) {
                push(&mut value, &format!("{} ", st.mark()), Sty::new(fg).bold());
            }
            value.extend(cell(s.get("value")?, Sty::new(fg).bold()));
            let label = rich(s.get("label").and_then(Value::as_str).unwrap_or(""), dim);
            Some((value, label))
        })
        .collect();
    if !tiles.is_empty() {
        gap(o, &mut drawn);
        let avail = o.avail(0);
        let mut row: Vec<&(Vec<Cell>, Vec<Cell>)> = Vec::new();
        let mut used = 0;
        let flush = |o: &mut Out, row: &mut Vec<&(Vec<Cell>, Vec<Cell>)>| {
            let (mut top, mut bottom) = (Vec::new(), Vec::new());
            for (k, (v, l)) in row.iter().enumerate() {
                let w = cells_width(v).max(cells_width(l));
                if k > 0 {
                    push(&mut top, "    ", text);
                    push(&mut bottom, "    ", text);
                }
                top.extend_from_slice(v);
                top.extend(std::iter::repeat_n((' ', text), (w - cells_width(v)) as usize));
                bottom.extend_from_slice(l);
                bottom.extend(std::iter::repeat_n((' ', text), (w - cells_width(l)) as usize));
            }
            o.put(&[], &[], &top, None, None);
            o.put(&[], &[], &bottom, None, None);
            row.clear();
        };
        for t in &tiles {
            let w = cells_width(&t.0).max(cells_width(&t.1));
            let need = if row.is_empty() { w } else { w + 4 };
            if !row.is_empty() && used + need > avail {
                flush(o, &mut row);
                used = 0;
            }
            used += if row.is_empty() { w } else { w + 4 };
            row.push(t);
        }
        if !row.is_empty() {
            flush(o, &mut row);
        }
    }

    // Sections: a heading, then any of text, bullets, a table, progress bars, in that order.
    let sections = input.get("sections").and_then(Value::as_array).cloned().unwrap_or_default();
    for s in &sections {
        if rows_left == 0 {
            break;
        }
        gap(o, &mut drawn);
        if let Some(t) = s.get("title").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()) {
            o.put(&[], &[], &rich(t, Sty::new(HL_HEAD).bold()), None, None);
        }
        if let Some(t) = s.get("text").and_then(Value::as_str) {
            for para in sanitize(t).split('\n') {
                o.put(&[], &[], &rich(para, text), None, None);
            }
        }
        for b in s.get("bullets").and_then(Value::as_array).into_iter().flatten() {
            if rows_left == 0 {
                break;
            }
            rows_left -= 1;
            let (st, body) = match b {
                Value::Object(m) => (Status::of(m.get("status")), m.get("text").and_then(Value::as_str).unwrap_or("")),
                Value::String(t) => (None, t.as_str()),
                _ => continue,
            };
            let first = match st {
                Some(st) => cells_of(&format!("{} ", st.mark()), Sty::new(st.colour()).bold()),
                None => cells_of("• ", dim),
            };
            o.keep_first = true;
            o.put(&first, &cells_of("  ", text), &rich(body, text), None, None);
            o.keep_first = false;
        }
        let rows: Vec<Vec<Value>> = s.get("rows").and_then(Value::as_array).into_iter().flatten().filter_map(|r| r.as_array().cloned()).collect();
        let head: Vec<String> = s.get("columns").and_then(Value::as_array).into_iter().flatten().map(|c| c.as_str().map_or_else(|| c.to_string(), str::to_string)).collect();
        if !rows.is_empty() || !head.is_empty() {
            let take = rows.len().min(rows_left);
            rows_left -= take;
            let ncols = rows.iter().take(take).map(Vec::len).chain([head.len()]).max().unwrap_or(1).max(1);
            let align: Vec<Align> = (0..ncols).map(|c| if numeric(&rows[..take], c) { Align::Right } else { Align::Left }).collect();
            let mut grid: Vec<Vec<Vec<Cell>>> = Vec::new();
            if !head.is_empty() {
                grid.push((0..ncols).map(|c| rich(head.get(c).map_or("", String::as_str), text.bold())).collect());
            }
            for r in &rows[..take] {
                grid.push((0..ncols).map(|c| r.get(c).map(|v| cell(v, Sty::new(FG_OUTPUT))).unwrap_or_default()).collect());
            }
            table_cells(o, &grid, &align, !head.is_empty(), Sty::new(FG_OUTPUT));
            if take < rows.len() {
                o.text(&format!("… {} more rows", rows.len() - take), dim.ital());
            }
        }
        let progress: Vec<&Value> = s.get("progress").and_then(Value::as_array).into_iter().flatten().collect();
        if !progress.is_empty() {
            let labels: Vec<Vec<Cell>> = progress.iter().map(|p| rich(p.get("label").and_then(Value::as_str).unwrap_or(""), text)).collect();
            let avail = o.avail(0);
            let lw = labels.iter().map(|l| cells_width(l)).max().unwrap_or(0).min(avail * 2 / 5);
            for (p, label) in progress.iter().zip(&labels) {
                if rows_left == 0 {
                    break;
                }
                rows_left -= 1;
                let done = p.get("done").and_then(Value::as_f64).unwrap_or(0.0);
                let total = p.get("total").and_then(Value::as_f64).filter(|t| *t > 0.0);
                let (frac, said) = match total {
                    Some(t) => (done / t, format!("{} / {}", number(done), number(t))),
                    None => (done / 100.0, format!("{}%", number(done))),
                };
                let st = Status::of(p.get("status")).or((frac >= 1.0).then_some(Status::Ok));
                let fg = st.map_or(HL_FN, Status::colour);
                let bw = (avail - lw - 2 - said.chars().count() as i32 - 4).clamp(4, BAR_W as i32) as usize;
                let mut row: Vec<Cell> = label
                    .iter()
                    .copied()
                    .take_while({
                        let mut w = 0;
                        move |(ch, _)| {
                            w += char_width(*ch).max(0);
                            w <= lw
                        }
                    })
                    .collect();
                let pad = (lw - cells_width(&row)).max(0) as usize + 2;
                row.extend(std::iter::repeat_n((' ', text), pad));
                row.extend(bar(frac, bw, fg));
                push(&mut row, "  ", text);
                push(&mut row, &said, Sty::new(if st == Some(Status::Ok) { fg } else { FG_OUTPUT }));
                if let Some(s) = st.filter(|s| !matches!(s, Status::Info | Status::Running)) {
                    push(&mut row, &format!(" {}", s.mark()), Sty::new(s.colour()).bold());
                }
                o.put(&[], &[], &row, None, None);
            }
        }
    }
    if !drawn {
        o.text("(an empty report)", dim.ital());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(input: Value, w: i32) -> Vec<String> {
        let mut o = Out::new(w);
        draw(&mut o, &input);
        o.lines.iter().map(|l| l.text().trim_end().to_string()).collect()
    }

    #[test]
    fn a_report_shows_its_status_figures_bullets_tables_and_bars() {
        let r = serde_json::json!({
            "title": "Overnight",
            "status": "done",
            "summary": "Three runs; **one** crash found and fixed.",
            "stats": [{"label": "Tests", "value": 254, "status": "ok"}, {"label": "Run time", "value": "3 h 12 m"}],
            "sections": [
                {"title": "What changed", "bullets": ["Parser handles `{}`", {"text": "Crash in lexer.rs", "status": "fixed"}]},
                {"title": "Runs", "columns": ["Run", "Time", "Result"], "rows": [["fuzz-1", "2h 10m", {"status": "ok", "text": "0 crashes"}], ["fuzz-2", 182, {"status": "failed", "text": "1 crash"}]]},
                {"title": "Progress", "progress": [{"label": "Parser", "done": 8, "total": 10}, {"label": "Docs", "done": 100}]}
            ]
        });
        let t = text(r, 80);
        let all = t.join("\n");
        assert_eq!(t[0], "✓ Done  Three runs; one crash found and fixed.", "{all}");
        assert!(t.iter().any(|l| l.starts_with("✓ 254") && l.contains("3 h 12 m")), "figures side by side: {all}");
        assert!(t.iter().any(|l| l.starts_with("Tests") && l.contains("Run time")), "{all}");
        assert!(t.iter().any(|l| l == "• Parser handles {}"), "{all}");
        assert!(t.iter().any(|l| l == "✓ Crash in lexer.rs"), "a status marks the bullet: {all}");
        assert!(t.iter().any(|l| l.starts_with("Run    │   Time │ Result")), "a column of figures is set right, its header too: {all}");
        assert!(t.iter().any(|l| l.contains("fuzz-2") && l.contains("182") && l.contains("✗ 1 crash")), "{all}");
        let bar = t.iter().find(|l| l.starts_with("Parser")).unwrap();
        assert!(bar.contains('━') && bar.ends_with("8 / 10"), "{bar}");
        assert!(t.iter().any(|l| l.starts_with("Docs") && l.ends_with("100% ✓")), "done is ticked: {all}");
        // A narrow window: the figures go one to a row, and nothing overflows.
        let narrow = text(serde_json::json!({"title": "x", "stats": [{"label": "aaaaaaaaaa", "value": 1}, {"label": "bbbbbbbbbb", "value": 2}]}), 20);
        assert_eq!(narrow.len(), 4, "{narrow:?}");
    }

    #[test]
    fn bars_and_sparklines_scale() {
        let b: Vec<(char, u32)> = bar(0.5, 4, HL_FN).iter().map(|c| (c.0, c.1.fg)).collect();
        assert_eq!(b, [('━', HL_FN), ('━', HL_FN), ('╺', COL_SEP), ('━', COL_SEP)]);
        let b: String = bar(0.3, 4, HL_FN).iter().map(|c| c.0).collect();
        assert_eq!(b, "━╺━━", "a gap where the dim part starts");
        let b: String = bar(0.375, 4, HL_FN).iter().map(|c| c.0).collect();
        assert_eq!(b, "━╸━━", "a half cell");
        assert_eq!(bar(0.0, 3, HL_FN).iter().map(|c| c.1.fg).collect::<Vec<_>>(), [COL_SEP; 3]);
        assert_eq!(spark(&[1.0, 2.0, 3.0, 8.0]), "▁▂▃▇");
        assert_eq!(spark(&[5.0, 5.0]), "▄▄");
        assert_eq!(number(3.0), "3");
        assert_eq!(number(2.5), "2.5");
        assert_eq!(number(1.0 / 3.0), "0.33");
    }

    #[test]
    fn claude_hears_back_only_that_it_was_shown() {
        let (said, bad) = reply(&serde_json::json!({"title": "Runs", "sections": [{"bullets": ["a"]}]}));
        assert!(!bad && said.contains("Runs") && said.contains("no need to repeat"));
        assert!(reply(&serde_json::json!({})).1);
    }
}
