//! Phase 2's live view: a session drawn in crud-cli's layout (header with identity and usage, the
//! transcript, the permission prompt, the working line, the input box, the footer), with the C
//! version's colours. Deliberately plain: Phase 3 ports the full renderer (markdown, diffs,
//! syntax colours, wrap caches, selection, overlays) from legacy/src/crud-cli.c over this.

use std::time::Instant;

use serde_json::Value;

use crate::config::tilde;
use crate::grid::{BOLD, Grid, ITALIC, char_width, str_width};
use crate::session::{Kind, Session, mode_label};

const COL_BRAND: u32 = 0x7d9bff;
const COL_SEP: u32 = 0x39435a;
const COL_OK: u32 = 0x87d787;
const COL_WARN: u32 = 0xe6c25a;
const COL_ERR: u32 = 0xf38ba8;
const COL_HINT: u32 = 0x6a6a72;
const COL_DIM: u32 = 0x8a8a92;
const COL_USER_BG: u32 = 0x2a2f3a;
const COL_PERM_BG: u32 = 0x23221a;
const COL_PERM_SEL: u32 = 0xa3883e;
const COL_WORK: u32 = 0xe0a35a;

/// The input editor's state for one tab (Phase 3 brings the C editor: history, vim, kill ring, …).
#[derive(Default)]
pub struct Editor {
    pub text: String,
    /// Byte index of the cursor.
    pub cursor: usize,
}

impl Editor {
    pub fn insert(&mut self, s: &str) {
        self.text.insert_str(self.cursor, s);
        self.cursor += s.len();
    }
    pub fn backspace(&mut self) {
        if let Some((i, _)) = self.text[..self.cursor].char_indices().next_back() {
            self.text.replace_range(i..self.cursor, "");
            self.cursor = i;
        }
    }
    pub fn delete(&mut self) {
        if let Some(c) = self.text[self.cursor..].chars().next() {
            self.text.replace_range(self.cursor..self.cursor + c.len_utf8(), "");
        }
    }
    pub fn left(&mut self) {
        if let Some((i, _)) = self.text[..self.cursor].char_indices().next_back() {
            self.cursor = i;
        }
    }
    pub fn right(&mut self) {
        if let Some(c) = self.text[self.cursor..].chars().next() {
            self.cursor += c.len_utf8();
        }
    }
    pub fn home(&mut self) {
        self.cursor = self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1);
    }
    pub fn end(&mut self) {
        self.cursor = self.text[self.cursor..].find('\n').map_or(self.text.len(), |i| self.cursor + i);
    }
    pub fn take(&mut self) -> String {
        self.cursor = 0;
        std::mem::take(&mut self.text)
    }
}

/// One drawn row: text runs (text, fg, styles) and an optional full-width background.
struct Row {
    runs: Vec<(String, u32, u8)>,
    bg: Option<u32>,
}

/// Word-wrap `s` to `w` columns (by display width; long words break anywhere).
pub fn wrap(s: &str, w: i32) -> Vec<String> {
    let w = w.max(1);
    let mut out = Vec::new();
    for line in s.split('\n') {
        let mut cur = String::new();
        let mut cw = 0;
        let mut last_space: Option<(usize, i32)> = None; // (byte index, width before it)
        for ch in line.chars() {
            let chw = char_width(ch).max(0);
            if cw + chw > w && ch == ' ' {
                // The line is full exactly at a space: break there, dropping it.
                out.push(std::mem::take(&mut cur));
                cw = 0;
                last_space = None;
                continue;
            }
            if cw + chw > w {
                match last_space {
                    Some((at, at_w)) if at > 0 => {
                        let _ = at_w;
                        let rest = cur.split_off(at);
                        out.push(cur.trim_end().to_string());
                        cur = rest.trim_start().to_string();
                        cw = str_width(&cur);
                        last_space = cur.rfind(' ').map(|i| (i, str_width(&cur[..i])));
                    }
                    _ => {
                        out.push(std::mem::take(&mut cur));
                        cw = 0;
                        last_space = None;
                    }
                }
            }
            if ch == ' ' {
                last_space = Some((cur.len(), cw));
            }
            cur.push(ch);
            cw += chw;
        }
        out.push(cur);
    }
    out
}

fn fmt_k(n: f64) -> String {
    if n >= 1_000_000.0 {
        format!("{:.1}M", n / 1_000_000.0)
    } else if n >= 10_000.0 {
        format!("{:.0}k", n / 1000.0)
    } else if n >= 1000.0 {
        format!("{:.1}k", n / 1000.0)
    } else {
        format!("{n:.0}")
    }
}

fn fmt_reset(at: i64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let s = (at - now).max(0);
    if s >= 86_400 {
        format!("{}d", (s + 43_200) / 86_400)
    } else if s >= 3600 {
        format!("{}h", (s + 1800) / 3600)
    } else {
        format!("{}m", (s + 59) / 60)
    }
}

fn first_line(s: &str, max: usize) -> String {
    let l = s.lines().next().unwrap_or("");
    if l.chars().count() > max { format!("{}…", l.chars().take(max).collect::<String>()) } else { l.to_string() }
}

/// A tool call's one-line header ("$ ls", "Edit src/main.rs", …).
pub fn tool_header(name: &str, input: Option<&Value>) -> String {
    let get = |k: &str| input.and_then(|i| i.get(k)).and_then(Value::as_str).unwrap_or("");
    match name {
        "Bash" => format!("$ {}", first_line(get("command"), 300)),
        "Read" | "Write" | "Edit" | "NotebookEdit" => format!("{name} {}", get("file_path")),
        "Grep" | "Glob" => format!("{name} {}", get("pattern")),
        "WebFetch" => format!("{name} {}", get("url")),
        "WebSearch" => format!("{name} {}", get("query")),
        "Task" | "Agent" => format!("{name} {}", get("description")),
        "TodoWrite" => "Update todos".into(),
        _ => {
            let j = input.map(|v| v.to_string()).unwrap_or_default();
            format!("{name} {}", first_line(&j, 200))
        }
    }
}

fn transcript(s: &Session, w: i32) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    let push = |rows: &mut Vec<Row>, lead: &str, lead_fg: u32, text: &str, fg: u32, styles: u8, bg: Option<u32>| {
        let indent = str_width(lead);
        for (i, l) in wrap(text, w - indent).into_iter().enumerate() {
            let lead = if i == 0 { lead.to_string() } else { " ".repeat(indent as usize) };
            rows.push(Row { runs: vec![(lead, lead_fg, BOLD), (l, fg, styles)], bg });
        }
    };
    for b in &s.blocks {
        let nested = b.parent.is_some();
        // A subagent's results are its own business; its tool calls show, indented.
        if nested && b.kind == Kind::Result {
            continue;
        }
        if b.kind == Kind::Result && b.tool.as_deref() == Some("TodoWrite") {
            continue;
        }
        if !nested && !rows.is_empty() {
            rows.push(Row { runs: Vec::new(), bg: None });
        }
        match b.kind {
            Kind::User if b.queued => push(&mut rows, "> ", 0x6b7a99, &b.text, 0x6b7a99, ITALIC, None),
            Kind::User => push(&mut rows, "> ", COL_BRAND, &b.text, 0xffffff, 0, Some(COL_USER_BG)),
            Kind::Assistant => push(&mut rows, "⏺ ", COL_BRAND, &b.text, 0xf4f4f4, 0, None),
            Kind::Thinking => push(&mut rows, "✻ ", COL_BRAND, &b.text, 0xa4a4a4, ITALIC, None),
            Kind::Tool => {
                let lead = if nested { "  ⎿ " } else { "● " };
                let h = tool_header(b.tool.as_deref().unwrap_or("tool"), b.input.as_ref());
                push(&mut rows, lead, 0x5fd7d7, &h, if nested { COL_DIM } else { 0xdedede }, 0, None);
                if b.tool.as_deref() == Some("TodoWrite")
                    && let Some(todos) = b.input.as_ref().and_then(|i| i.get("todos")).and_then(Value::as_array)
                {
                    for t in todos {
                        let content = t.get("content").and_then(Value::as_str).unwrap_or("");
                        let (mark, fg) = match t.get("status").and_then(Value::as_str) {
                            Some("completed") => ("✔ ", 0x7faf7f),
                            Some("in_progress") => ("▸ ", COL_WARN),
                            _ => ("☐ ", 0xb0b0b0),
                        };
                        push(&mut rows, &format!("  {mark}"), fg, content, fg, 0, None);
                    }
                }
            }
            Kind::Result => {
                let fg = if b.is_error { 0xff9bb8 } else { 0xcacaca };
                let lines: Vec<&str> = b.text.lines().collect();
                let shown = lines.len().min(6);
                let body = if b.text.trim().is_empty() { "(no output)".to_string() } else { lines[..shown].join("\n") };
                push(&mut rows, "  ⎿  ", COL_DIM, &body, fg, 0, None);
                if lines.len() > shown {
                    push(&mut rows, "     ", COL_DIM, &format!("… +{} lines", lines.len() - shown), COL_DIM, ITALIC, None);
                }
            }
            Kind::Sys => push(&mut rows, "", 0, &b.text, 0xa4a4a4, 0, None),
            Kind::Error => push(&mut rows, "✗ ", COL_ERR, &b.text, COL_ERR, 0, None),
        }
    }
    rows
}

fn bar(g: &mut Grid, row: i32, x: i32, w: i32, f: f64, fill: u32) {
    let full = (f.clamp(0.0, 1.0) * w as f64 + 0.5) as i32;
    for i in 0..w {
        g.set_fg(if i < full { fill } else { 0x2b3138 });
        g.put_str_yx(row, x + i, "█");
    }
}

fn usage_row(g: &mut Grid, row: i32, px: i32, panel_w: i32, label: &str, frac: Option<f64>, val: &str, reset: &str) {
    let ucol = |pct: f64| if pct > 85.0 { COL_ERR } else if pct > 60.0 { COL_WARN } else { COL_OK };
    g.set_bg_default();
    g.set_fg(0xb2b8c2);
    g.put_str_yx(row, px, label);
    bar(g, row, px + 4, 14, frac.unwrap_or(0.0), ucol(frac.unwrap_or(0.0) * 100.0));
    let rl = if reset.is_empty() { 0 } else { str_width(reset) + 3 };
    let vx = px + panel_w - str_width(val) - rl;
    g.set_fg(if frac.is_some() { 0xdadada } else { COL_HINT });
    g.put_str_yx(row, vx, val);
    if rl > 0 {
        g.set_fg(0x7a828c);
        g.put_str_yx(row, vx + str_width(val), " · ");
        g.set_fg(COL_WORK);
        g.put_str_yx(row, vx + str_width(val) + 3, reset);
    }
}

fn hline(g: &mut Grid, row: i32, fg: u32) {
    let w = g.dim().1;
    g.set_fg(fg);
    g.set_bg_default();
    for x in 0..w {
        g.put_str_yx(row, x, "─");
    }
}

fn fill_row(g: &mut Grid, row: i32, x0: i32, x1: i32, bg: u32) {
    g.set_bg(bg);
    for x in x0..x1 {
        g.put_char_yx(row, x, ' ');
    }
}

/// The model's display name ("Opus 5.5") from the engine's list, else the id.
fn model_name(s: &Session) -> String {
    let models = s.init.as_ref().map(|r| r.models.as_slice()).unwrap_or(&[]);
    models.iter().filter(|m| m.value != "default").find(|m| m.resolved == s.model).map(|m| m.display.clone()).unwrap_or_else(|| if s.model.is_empty() { "…".into() } else { s.model.clone() })
}

/// Draw session `s` with input `ed`; `scroll` is in rows from the bottom (clamped here).
pub fn draw(g: &mut Grid, s: &Session, ed: &Editor, scroll: &mut usize, now: Instant) {
    g.erase();
    let (h, w) = g.dim();
    if h < 14 || w < 40 {
        g.set_fg(COL_WARN);
        g.put_str_yx(0, 0, "window too small");
        return;
    }
    let work = s.account.is_work();

    // Header: sprite, identity, usage, separator.
    let hy = 1;
    g.set_fg(if work { COL_WORK } else { COL_BRAND });
    for (r, l) in [" ▐▛███▜▌ ", "▝▜█████▛▘", "  ▘▘ ▝▝  "].iter().enumerate() {
        g.put_str_yx(hy + r as i32, 1, l);
    }
    let tx = 12;
    let init = s.init.as_ref();
    g.set_fg(0xffffff);
    g.set_styles(BOLD);
    let version = init.map(|r| r.version.as_str()).unwrap_or("");
    g.put_cols_yx(hy, tx, w - tx, &format!("Claude Code {version}"));
    g.set_styles(0);
    let mut who = format!("{} · {}", model_name(s), s.account.name);
    if let Some(r) = init {
        if !r.account.plan.is_empty() {
            who.push_str(&format!(" ({})", r.account.plan));
        }
        // The organization means something on a team plan; on a personal one it's just your name.
        let org_plan = ["Team", "Enterprise"].iter().any(|k| r.account.plan.contains(k));
        if org_plan && !r.account.organization.is_empty() {
            who.push_str(&format!(" · {}", r.account.organization));
        }
    }
    if let Some(e) = &s.opts.effort {
        who.push_str(&format!(" · effort {e}"));
    }
    g.set_fg(0xbcbcbc);
    g.put_cols_yx(hy + 1, tx, w - tx, &who);
    g.set_fg(0x8c8c8c);
    g.put_cols_yx(hy + 2, tx, w - tx, &tilde(&s.cwd));
    let (panel, px) = (32, w - 1 - 32);
    if px > tx + 30 {
        let five = s.five_hour.map(|x| x.used);
        let week = s.seven_day.map(|x| x.used);
        let pct = |f: Option<f64>| f.map(|f| format!("{:.0}%", f * 100.0)).unwrap_or_else(|| "–".into());
        usage_row(g, hy, px, panel, "5h", five, &pct(five), &s.five_hour.map(|x| fmt_reset(x.resets_at)).unwrap_or_default());
        usage_row(g, hy + 1, px, panel, "wk", week, &pct(week), &s.seven_day.map(|x| fmt_reset(x.resets_at)).unwrap_or_default());
        let win = s.context_window.unwrap_or(200_000) as f64;
        let ctx = (s.context_tokens > 0).then(|| s.context_tokens as f64 / win);
        let ctx_val = if s.context_tokens > 0 { format!("{}/{}", fmt_k(s.context_tokens as f64), fmt_k(win)) } else { "–".into() };
        usage_row(g, hy + 2, px, panel, "ctx", ctx, &ctx_val, "");
    }
    hline(g, 4, COL_SEP);

    // Bottom up: footer, input box, working line, separator.
    let footer = h - 2;
    let inner = w - 6;
    let in_lines = wrap(&ed.text, inner);
    let n_in = (in_lines.len() as i32).clamp(1, 8);
    let box_bot = footer - 1;
    let i_top = box_bot - n_in;
    let box_top = i_top - 1;
    let r_sep = box_top - 2;

    // The permission prompt sits above the separator, over the end of the transcript.
    let opts = s.perm_options();
    let mut body_bot = r_sep; // exclusive
    if let Some(p) = &s.perm {
        let desc = if p.description.is_empty() { tool_header(&p.tool, Some(&p.input)) } else { p.description.clone() };
        let head = tool_header(&p.tool, Some(&p.input));
        let mut lines: Vec<(String, u32, u8, bool)> = Vec::new();
        let title = if p.tool == "ExitPlanMode" { "Ready to code?".to_string() } else { format!("Allow {}?", p.tool) };
        lines.push((title, 0xffffff, BOLD, false));
        for l in wrap(&head, w - 6).into_iter().take(4) {
            lines.push((l, 0xdedede, 0, false));
        }
        if desc != head {
            for l in wrap(&desc, w - 6).into_iter().take(2) {
                lines.push((l, COL_DIM, ITALIC, false));
            }
        }
        lines.push((String::new(), 0, 0, false));
        for (i, o) in opts.iter().enumerate() {
            lines.push((format!("{}. {o}", i + 1), if i == s.perm_sel { 0x10131a } else { 0xdedede }, if i == s.perm_sel { BOLD } else { 0 }, i == s.perm_sel));
        }
        let ph = lines.len() as i32 + 2;
        let top = (r_sep - ph).max(5);
        body_bot = top;
        for y in top..r_sep {
            fill_row(g, y, 0, w, COL_PERM_BG);
        }
        g.set_fg(COL_PERM_SEL);
        g.set_bg(COL_PERM_BG);
        g.put_str_yx(top, 0, "╭");
        g.put_str_yx(r_sep - 1, 0, "╰");
        for x in 1..w - 1 {
            g.put_str_yx(top, x, "─");
            g.put_str_yx(r_sep - 1, x, "─");
        }
        g.put_str_yx(top, w - 1, "╮");
        g.put_str_yx(r_sep - 1, w - 1, "╯");
        for (k, (t, fg, st, sel)) in lines.iter().enumerate() {
            let y = top + 1 + k as i32;
            if y >= r_sep - 1 {
                break;
            }
            g.set_fg(COL_PERM_SEL);
            g.set_bg(COL_PERM_BG);
            g.put_str_yx(y, 0, "│");
            g.put_str_yx(y, w - 1, "│");
            if *sel {
                fill_row(g, y, 2, w - 2, COL_PERM_SEL);
            } else {
                g.set_bg(COL_PERM_BG);
            }
            g.set_fg(*fg);
            g.set_styles(*st);
            g.put_cols_yx(y, 3, w - 6, t);
            g.set_styles(0);
        }
        g.set_bg_default();
    }

    // Transcript, bottom-anchored.
    let rows = transcript(s, w);
    let avail = (body_bot - 5).max(0) as usize;
    let max_scroll = rows.len().saturating_sub(avail);
    *scroll = (*scroll).min(max_scroll);
    let end = rows.len() - *scroll;
    let start = end.saturating_sub(avail);
    for (k, row) in rows[start..end].iter().enumerate() {
        let y = 5 + k as i32;
        if let Some(bg) = row.bg {
            fill_row(g, y, 0, w, bg);
        }
        let mut x = 0;
        for (t, fg, st) in &row.runs {
            g.set_fg(*fg);
            g.set_styles(*st);
            x += g.put_cols_yx(y, x, w - x, t);
        }
        g.set_styles(0);
        g.set_bg_default();
    }
    if *scroll > 0 {
        let note = format!(" ↓ {} more ", *scroll);
        g.set_fg(0x10131a);
        g.set_bg(COL_BRAND);
        g.put_str_yx(body_bot - 1, w - str_width(&note) - 1, &note);
        g.set_bg_default();
    }

    // Working line.
    hline(g, r_sep, COL_SEP);
    if s.busy {
        let t = s.turn_started.map(|t| now.duration_since(t)).unwrap_or_default();
        let frames = ['✻', '✶', '✷', '✸', '✹', '✺'];
        let f = frames[(t.as_millis() / 120) as usize % frames.len()];
        let toks = if s.think_est > 0.0 { s.think_est } else { s.turn_bytes as f64 / 4.0 };
        g.set_fg(0xe08aa6);
        let lead = format!("{f} {}…  ", s.status);
        g.put_str_yx(box_top - 1, 0, &lead);
        g.set_fg(0x9a9aa2);
        g.put_str_yx(box_top - 1, str_width(&lead), &format!("({}s · ↓ {} tokens · esc to interrupt)", t.as_secs(), fmt_k(toks)));
    }

    // Input box, border coloured by permission mode (work tabs keep their colour).
    let bord = match s.permission_mode.as_str() {
        "acceptEdits" => 0xb48ead,
        "plan" => 0x5fafaf,
        "bypassPermissions" => COL_ERR,
        _ if work => 0x8a6a40,
        _ => 0x59657e,
    };
    g.set_fg(bord);
    g.put_str_yx(box_top, 0, "╭");
    g.put_str_yx(box_bot, 0, "╰");
    for x in 1..w - 1 {
        g.put_str_yx(box_top, x, "─");
        g.put_str_yx(box_bot, x, "─");
    }
    g.put_str_yx(box_top, w - 1, "╮");
    g.put_str_yx(box_bot, w - 1, "╯");
    for y in i_top..box_bot {
        g.set_fg(bord);
        g.put_str_yx(y, 0, "│");
        g.put_str_yx(y, w - 1, "│");
    }
    g.set_fg(COL_BRAND);
    g.put_str_yx(i_top, 2, "> ");
    // Cursor: its (line, column) in the wrapped text; keep it in view.
    let before = wrap(&ed.text[..ed.cursor], inner);
    let cur_line = before.len() as i32 - 1;
    let cur_col = before.last().map(|l| str_width(l)).unwrap_or(0);
    let first = (cur_line - n_in + 1).max(0);
    g.set_fg(0xffffff);
    for (k, l) in in_lines.iter().skip(first as usize).take(n_in as usize).enumerate() {
        g.put_cols_yx(i_top + k as i32, 4, inner, l);
    }
    if ed.text.is_empty() {
        g.set_fg(COL_HINT);
        let hint = if s.busy { "type to queue a message" } else if s.perm.is_some() { "↑↓ choose · enter answer · esc deny" } else { "ask Claude…" };
        g.put_cols_yx(i_top, 5, inner - 1, hint);
    }
    let (cy, cx) = (i_top + cur_line - first, 4 + cur_col.min(inner));
    let under = {
        let c = g.cell(cy, cx).ch;
        if c == '\0' { ' ' } else { c }
    };
    g.set_fg(0x10131a);
    g.set_bg(0xc7d0e0);
    g.put_char_yx(cy, cx, if ed.text.is_empty() { ' ' } else { under });
    g.set_bg_default();

    // Footer.
    let segs: [(&str, u32); 10] = [
        ("▸▸ ", 0xb0bcd8),
        (mode_label(&s.permission_mode), 0xb0bcd8),
        ("  (shift+tab to cycle)", COL_HINT),
        ("    ", 0),
        ("enter", COL_OK),
        (" send", COL_HINT),
        ("   ", 0),
        ("esc", COL_WORK),
        (" stop", COL_HINT),
        ("", 0),
    ];
    let mut fx = 1;
    for (t, c) in segs {
        let len = str_width(t);
        if fx + len <= w {
            g.set_fg(c);
            g.put_str_yx(footer, fx, t);
        }
        fx += len;
    }
    let status = if s.alive { s.status.as_str() } else { "no engine" };
    let stx = w - str_width(status) - 1;
    let sid = if s.session_id.is_empty() { "new session".to_string() } else { format!("session {}", &s.session_id[..s.session_id.len().min(8)]) };
    let sesx = stx - 3 - str_width(&sid);
    if sesx > fx + 2 {
        g.set_fg(0x6b6b73);
        g.put_str_yx(footer, sesx, &sid);
    }
    if stx > fx + 1 {
        g.set_fg(match status {
            "idle" => COL_OK,
            "no engine" | "engine exited" => COL_ERR,
            _ => COL_WARN,
        });
        g.put_str_yx(footer, stx, status);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_breaks_at_spaces_and_keeps_blank_lines() {
        assert_eq!(wrap("hello world foo", 11), ["hello world", "foo"]);
        assert_eq!(wrap("a\n\nb", 10), ["a", "", "b"]);
        assert_eq!(wrap("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(wrap("日本語日本", 4), ["日本", "語日", "本"]);
    }

    #[test]
    fn the_editor_moves_by_characters() {
        let mut e = Editor::default();
        e.insert("añb");
        e.left();
        e.backspace();
        assert_eq!(e.text, "ab");
        e.home();
        e.delete();
        assert_eq!((e.text.as_str(), e.cursor), ("b", 0));
    }
}
