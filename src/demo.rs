//! Phase 1's test screen: crud-cli's layout drawn from fixed content with the C version's colours
//! and geometry (legacy/src/crud-cli.c render()), to check the grid, fonts, sprites and chrome.
//! Replaced by the real UI (ui.rs) once the engine is wired up.

use crate::grid::{BOLD, Grid, str_width};

const COL_BRAND: u32 = 0x7d9bff;
const COL_SEP: u32 = 0x39435a;
const COL_OK: u32 = 0x87d787;
const COL_WARN: u32 = 0xe6c25a;
const COL_HINT: u32 = 0x6a6a72;
const COL_CODEBG: u32 = 0x1c1c1c;

pub struct Demo {
    pub input: String,
    pub sent: Vec<String>,
}

fn bar(g: &mut Grid, row: i32, x: i32, w: i32, f: f64, fill: u32) {
    let full = (f.clamp(0.0, 1.0) * w as f64 + 0.5) as i32;
    for i in 0..w {
        g.set_fg(if i < full { fill } else { 0x2b3138 });
        g.put_str_yx(row, x + i, "█");
    }
}

fn usage_row(g: &mut Grid, row: i32, px: i32, panel_w: i32, label: &str, frac: f64, val: &str, reset: &str) {
    let ucol = |pct: f64| if pct > 85.0 { 0xf38ba8 } else if pct > 60.0 { COL_WARN } else { COL_OK };
    g.set_bg_default();
    g.set_fg(0xb2b8c2);
    g.put_str_yx(row, px, label);
    bar(g, row, px + 4, 14, frac, ucol(frac * 100.0));
    let rl = if reset.is_empty() { 0 } else { str_width(reset) + 3 };
    let vx = px + panel_w - str_width(val) - rl;
    g.set_fg(0xdadada);
    g.put_str_yx(row, vx, val);
    if rl > 0 {
        g.set_fg(0x7a828c);
        g.put_str_yx(row, vx + str_width(val), " · ");
        g.set_fg(0xe0a35a);
        g.put_str_yx(row, vx + str_width(val) + 3, reset);
    }
}

pub fn draw(g: &mut Grid, d: &Demo, account: &str) {
    g.erase();
    let (h, w) = g.dim();
    if h < 14 || w < 40 {
        g.set_fg(COL_WARN);
        g.put_str_yx(0, 0, "window too small");
        return;
    }
    // Header: sprite, identity, usage panel, separator (rows 0..5).
    let hy = 1;
    let spr = [" ▐▛███▜▌ ", "▝▜█████▛▘", "  ▘▘ ▝▝  "];
    g.set_fg(COL_BRAND);
    for (r, s) in spr.iter().enumerate() {
        g.put_str_yx(hy + r as i32, 1, s);
    }
    let tx = 12;
    g.set_fg(0xffffff);
    g.set_styles(BOLD);
    g.put_cols_yx(hy, tx, w - tx, "Claude Code 2.1.345");
    g.set_styles(0);
    g.set_fg(0xbcbcbc);
    g.put_cols_yx(hy + 1, tx, w - tx, &format!("opus · {account} · effort high"));
    g.set_fg(0x8c8c8c);
    g.put_cols_yx(hy + 2, tx, w - tx, "~/Github/crud-cli");
    let (panel, px) = (32, w - 1 - 32);
    if px > tx + 30 {
        usage_row(g, hy, px, panel, "5h", 0.42, "42%", "3h");
        usage_row(g, hy + 1, px, panel, "wk", 0.71, "71%", "4d");
        usage_row(g, hy + 2, px, panel, "ctx", 0.18, "36.2k/200k", "");
    }
    g.set_fg(COL_SEP);
    for x in 0..w {
        g.put_str_yx(4, x, "─");
    }

    // Transcript.
    let mut row = 5;
    fn line(g: &mut Grid, row: &mut i32, fg: u32, bg: Option<u32>, s: &str) {
        let w = g.dim().1;
        g.set_fg(fg);
        match bg {
            Some(b) => {
                g.set_bg(b);
                for x in 0..w {
                    g.put_char_yx(*row, x, ' ');
                }
            }
            None => g.set_bg_default(),
        }
        g.put_str_yx(*row, 0, s);
        g.set_bg_default();
        *row += 1;
    }
    line(g, &mut row, 0xffffff, Some(0x2a2f3a), "> rename the grid's put helpers to match notcurses");
    line(g, &mut row, 0xd0d0d0, None, "");
    line(g, &mut row, 0xd0d0d0, None, "I'll rename them so the port reads line for line against the C version.");
    line(g, &mut row, 0xd0d0d0, None, "");
    line(g, &mut row, COL_BRAND, None, "⏺ Edit(src/grid.rs)");
    line(g, &mut row, 0x8a93a6, None, "  ⎿  Updated src/grid.rs with 2 additions and 1 removal");
    line(g, &mut row, 0xffd7d7, Some(0x3b1f24), "     41 - pub fn put(&mut self, y: i32, x: i32, s: &str) -> i32 {");
    line(g, &mut row, 0xd7ffd7, Some(0x1f3b26), "     41 + pub fn put_str_yx(&mut self, y: i32, x: i32, s: &str) -> i32 {");
    line(g, &mut row, 0xd7ffd7, Some(0x1f3b26), "     42 +     self.put_cols_yx(y, x, i32::MAX, s)");
    line(g, &mut row, 0xd0d0d0, None, "");
    g.set_bg(COL_CODEBG);
    g.set_fg(0x82aaff);
    for x in 0..w {
        g.put_char_yx(row, x, ' ');
    }
    g.put_str_yx(row, 2, "fn main() { println!(\"wide: 日本語 · ✦ ✻ ✶ · ☐ ✔ ↯\"); }");
    g.set_bg_default();
    row += 2;
    for s in &d.sent {
        if row >= h - 9 {
            break;
        }
        line(g, &mut row, 0xffffff, Some(0x2a2f3a), &format!("> {s}"));
    }

    // Body/input divider, input box, footer (the C layout for H >= 14).
    let (pad, footer_row) = (1, h - 2);
    let ib_bot = footer_row - 1 - 1;
    let i_top = ib_bot;
    let (box_top, box_bot) = (i_top - 1, ib_bot + 1);
    let r_status = box_top - 2;
    let _ = pad;
    g.set_fg(0xe08aa6);
    g.put_str_yx(box_top - 1, 0, "✻ Noodling…  ");
    g.set_fg(0x9a9aa2);
    g.put_str_yx(box_top - 1, 13, "(12s · ↓ 1.4k tokens)");
    g.set_fg(COL_SEP);
    for x in 0..w {
        g.put_str_yx(r_status, x, "─");
    }
    let bord = 0x59657e;
    g.set_fg(bord);
    g.put_str_yx(box_top, 0, "╭");
    g.put_str_yx(box_bot, 0, "╰");
    for x in 1..w - 1 {
        g.put_str_yx(box_top, x, "─");
        g.put_str_yx(box_bot, x, "─");
    }
    g.put_str_yx(box_top, w - 1, "╮");
    g.put_str_yx(box_bot, w - 1, "╯");
    g.put_str_yx(i_top, 0, "│");
    g.put_str_yx(i_top, w - 1, "│");
    g.set_fg(COL_BRAND);
    g.put_str_yx(i_top, 2, "> ");
    g.set_fg(0xffffff);
    let n = g.put_cols_yx(i_top, 4, w - 5, &d.input);
    // The self-drawn block cursor.
    g.set_fg(0x10131a);
    g.set_bg(0xc7d0e0);
    g.put_char_yx(i_top, 4 + n, ' ');
    g.set_bg_default();

    let segs: [(&str, u32); 12] = [
        ("▸▸ ", 0xb0bcd8),
        ("default", 0xb0bcd8),
        ("  (shift+tab to cycle)", COL_HINT),
        ("    ", 0x4a4a4a),
        ("enter", COL_OK),
        (" send", COL_HINT),
        ("   ", 0x4a4a4a),
        ("esc", 0xe0a35a),
        (" stop", COL_HINT),
        ("   ", 0x4a4a4a),
        ("^c", 0xf38ba8),
        (" quit", COL_HINT),
    ];
    let mut fx = 1;
    for (t, c) in segs {
        let len = str_width(t);
        if fx + len <= w {
            g.set_fg(c);
            g.put_str_yx(footer_row, fx, t);
        }
        fx += len;
    }
    let status = "busy";
    let stx = w - str_width(status) - 1;
    let ses = "session 3f9a2c1e";
    let sesx = w - 1 - 14 - 2 - str_width(ses);
    if sesx > fx + 2 {
        g.set_fg(0x6b6b73);
        g.put_str_yx(footer_row, sesx, ses);
    }
    if stx > fx + 1 {
        g.set_fg(COL_WARN);
        g.put_str_yx(footer_row, stx, status);
    }
}
