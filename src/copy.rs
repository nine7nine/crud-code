//! A panel copied: as HTML with its styles inline (mail and chat drop style sheets), which
//! Outlook, Teams, ITGlue, documents and spreadsheets keep the look of; as lined-up plain text for
//! what can't take HTML; or as Markdown. Shared by tables and reports, with their two buttons.

use std::time::{Duration, Instant};

use crate::desk::{self, Desk, Rect};
use crate::panel::Act;
use crate::report::Status;

/// "Copied" stays on its button this long.
pub const COPIED_FOR: Duration = Duration::from_secs(2);

/// What a copy button puts on the clipboard: HTML and plain text, or Markdown.
pub enum Clip {
    Rich { html: String, plain: String },
    Text(String),
}

/// The type copied pasted into mail: mail's own fonts, dark grey.
pub const FONT: &str = "font-family:'Segoe UI',-apple-system,Helvetica,Arial,sans-serif;font-size:14px;color:#1f2328";
/// Notes and labels.
pub const DIM: &str = "#57606a";
const LINE: &str = "#d0d7de";
const SHADE: &str = "#f6f8fa";

/// A row as copied: in bold (a totals row)? and its cells, each its text and status.
pub type Row = (bool, Vec<(String, Option<Status>)>);

pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// A status's colours in mail (its text, its pill), light whatever the theme.
pub fn colours(s: Status) -> (&'static str, &'static str) {
    match s {
        Status::Ok => ("#1a7f37", "#dafbe1"),
        Status::Warn => ("#9a6700", "#fff8c5"),
        Status::Fail => ("#cf222e", "#ffebe9"),
        Status::Running => ("#0969da", "#ddf4ff"),
        Status::Skipped | Status::Info => (DIM, "#eaeef2"),
    }
}

/// A status as a pill: its text, or its word if it has none.
pub fn pill(text: &str, s: Status) -> String {
    let (fg, bg) = colours(s);
    let text = if text.is_empty() { s.word() } else { text };
    format!("<span style=\"color:{fg};background:{bg};padding:1px 8px;border-radius:10px;font-weight:600;white-space:nowrap\">{}</span>", escape(text))
}

/// A cell's words: its text, or its status's word if it has none.
fn words(cell: &(String, Option<Status>)) -> &str {
    match cell {
        (t, Some(s)) if t.is_empty() => s.word(),
        (t, _) => t,
    }
}

/// A table in HTML: its columns (name, set right?), with their names as a header row if `head`.
pub fn html_table(cols: &[(String, bool)], head: bool, rows: &[Row]) -> String {
    let css = |right: bool| format!("padding:6px 12px;border:1px solid {LINE};text-align:{};vertical-align:top", if right { "right" } else { "left" });
    let mut h = format!("<table style=\"border-collapse:collapse;{FONT};margin:0 0 8px 0\">");
    if head {
        h.push_str("<thead><tr>");
        for (name, right) in cols {
            h.push_str(&format!("<th style=\"{};background:{SHADE};font-weight:600\">{}</th>", css(*right), escape(name)));
        }
        h.push_str("</tr></thead>");
    }
    h.push_str("<tbody>");
    for (bold, cells) in rows {
        h.push_str(&if *bold { format!("<tr style=\"font-weight:600;background:{SHADE}\">") } else { "<tr>".into() });
        for (c, cell) in cells.iter().enumerate() {
            let body = match cell.1 {
                Some(s) => pill(&cell.0, s),
                None => escape(&cell.0),
            };
            h.push_str(&format!("<td style=\"{}\">{body}</td>", css(cols.get(c).is_some_and(|x| x.1))));
        }
        h.push_str("</tr>");
    }
    h.push_str("</tbody></table>");
    h
}

/// A table in plain text, its columns lined up (their names over a rule if `head`).
pub fn text_table(cols: &[(String, bool)], head: bool, rows: &[Row]) -> Vec<String> {
    let n = cols.len();
    let widths: Vec<usize> = (0..n).map(|c| rows.iter().filter_map(|r| r.1.get(c)).map(|x| words(x).chars().count()).chain(head.then(|| cols[c].0.chars().count())).max().unwrap_or(0)).collect();
    let line = |cells: Vec<&str>| -> String {
        let parts: Vec<String> = cells
            .iter()
            .enumerate()
            .map(|(c, s)| {
                let pad = widths.get(c).copied().unwrap_or(0).saturating_sub(s.chars().count());
                if cols.get(c).is_some_and(|x| x.1) { format!("{}{s}", " ".repeat(pad)) } else { format!("{s}{}", " ".repeat(pad)) }
            })
            .collect();
        parts.join("  ").trim_end().to_string()
    };
    let mut out = Vec::new();
    if head {
        out.push(line(cols.iter().map(|c| c.0.as_str()).collect()));
        out.push(widths.iter().map(|w| "-".repeat(*w)).collect::<Vec<_>>().join("  "));
    }
    for (_, cells) in rows {
        out.push(line(cells.iter().map(words).collect()));
    }
    out
}

/// A table in Markdown (bold rows' cells in bold).
pub fn md_table(cols: &[(String, bool)], rows: &[Row]) -> Vec<String> {
    let esc = |s: &str| s.replace('|', "\\|");
    let mut out = vec![
        format!("| {} |", cols.iter().map(|c| esc(&c.0)).collect::<Vec<_>>().join(" | ")),
        format!("|{}|", cols.iter().map(|c| if c.1 { " ---: " } else { " --- " }).collect::<Vec<_>>().join("|")),
    ];
    for (bold, cells) in rows {
        let cells: Vec<String> = cells
            .iter()
            .map(|x| {
                let t = esc(words(x));
                if *bold && !t.is_empty() { format!("**{t}**") } else { t }
            })
            .collect();
        out.push(format!("| {} |", cells.join(" | ")));
    }
    out
}

/// Copy (formatted) and, with `md`, Markdown, as buttons ending at `right` from `y`: where they
/// start.
#[allow(clippy::too_many_arguments)]
pub fn buttons(d: &mut Desk, right: f32, y: f32, copied: Option<(Instant, u8)>, mouse: Option<(f32, f32)>, md: bool, hit: &mut dyn FnMut(Rect, Act)) -> f32 {
    let mut bx = right;
    let kinds: &[(u8, &str)] = if md { &[(1, "Markdown"), (0, "Copy")] } else { &[(0, "Copy")] };
    for &(k, label) in kinds {
        let done = copied.is_some_and(|(at, which)| which == k && at.elapsed() < COPIED_FOR);
        let label = if done { "Copied ✓" } else { label };
        let bw = d.width(label, desk::BODY, true) + d.u(26.0);
        let q = Rect::new(bx - bw, y, bw, d.u(30.0));
        let hot = mouse.is_some_and(|(mx, my)| q.contains(mx, my));
        d.button(q, label, if k == 0 { desk::Btn::Suggested } else { desk::Btn::Normal }, hot);
        hit(q, Act::Copy(k));
        bx = q.x - d.u(8.0);
    }
    bx + d.u(8.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_copy_in_each_form() {
        let cols = [("Host".to_string(), false), ("Size".to_string(), true), ("Result".to_string(), false)];
        let rows: Vec<Row> = vec![
            (false, vec![("web-01".into(), None), ("12 GB".into(), None), (String::new(), Some(Status::Ok))]),
            (true, vec![("Total".into(), None), ("12 GB".into(), None), (String::new(), None)]),
        ];
        let h = html_table(&cols, true, &rows);
        assert!(h.contains("<th style=\"padding:6px 12px;border:1px solid #d0d7de;text-align:right;vertical-align:top;background:#f6f8fa;font-weight:600\">Size</th>"), "{h}");
        assert!(h.contains(">Done</span>") && h.contains("<tr style=\"font-weight:600;background:#f6f8fa\">"), "{h}");
        assert!(!html_table(&cols, false, &rows).contains("<th"));
        assert_eq!(text_table(&cols, true, &rows), ["Host     Size  Result", "------  -----  ------", "web-01  12 GB  Done", "Total   12 GB"]);
        assert_eq!(md_table(&cols, &rows), ["| Host | Size | Result |", "| --- | ---: | --- |", "| web-01 | 12 GB | Done |", "| **Total** | **12 GB** |  |"]);
        assert_eq!(escape("<a href=\"x\">&</a>"), "&lt;a href=&quot;x&quot;&gt;&amp;&lt;/a&gt;");
    }
}
