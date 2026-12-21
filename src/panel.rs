//! What a display tool shows in the conversation besides text: worked out off the window's
//! thread when Claude's call comes (Claude's answer waits for it), then kept for the call's
//! result to show.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use serde_json::Value;

/// A panel's rows at most (a line keeps its row in a byte).
pub const MOST_ROWS: usize = 255;

#[derive(Debug)]
pub enum Panel {
    /// show_report: a report card.
    Report(crate::report::Report),
    /// show_sanitizer: a log's problems.
    Sanitizer(crate::sanitizer::Shown),
    /// show_github: repositories, or one.
    Github(crate::github::Shown),
    /// show_table: a table, sortable, to copy.
    Table(crate::table::Table),
    /// show_processes: processes, live.
    Processes(std::sync::Arc<crate::procs::Live>),
    /// show_profile: a flame graph and the hottest functions.
    Profile(crate::profile::Profile),
    /// show_problems: a build's, a check's or a test run's problems.
    Problems(crate::problems::Shown),
    /// `/man`: a man page.
    Man(crate::manpage::Shown),
    /// show_tree: a hierarchy.
    Tree(crate::tree::Tree),
    /// show_diagram: boxes and links.
    Diagram(crate::diagram::Diagram),
}

impl Panel {
    /// What it is, to send to another computer's window.
    pub fn to_wire(&self) -> Option<Value> {
        let to = |v: Result<Value, serde_json::Error>| v.ok();
        Some(match self {
            Panel::Report(r) => serde_json::json!({"report": r.spec}),
            Panel::Table(t) => serde_json::json!({"table": to(serde_json::to_value(t))?}),
            Panel::Github(g) => serde_json::json!({"github": to(serde_json::to_value(&g.data))?}),
            Panel::Sanitizer(s) => serde_json::json!({"sanitizer": to(serde_json::to_value(&s.log))?}),
            Panel::Problems(p) => serde_json::json!({"problems": to(serde_json::to_value(&p.found))?}),
            Panel::Profile(p) => serde_json::json!({"profile": to(serde_json::to_value(p))?}),
            Panel::Processes(l) => serde_json::json!({"processes": l.wire()}),
            Panel::Man(m) => serde_json::json!({"man": to(serde_json::to_value(&m.page))?}),
            Panel::Tree(t) => serde_json::json!({"tree": t.spec}),
            Panel::Diagram(g) => serde_json::json!({"diagram": g.spec}),
        })
    }

    /// One another computer's tab made; `fetch` asks there for a live one's figures now.
    pub fn from_wire(v: &Value, fetch: crate::procs::Fetch, wake: crate::engine::Waker) -> Option<Panel> {
        fn de<T: serde::de::DeserializeOwned>(v: &Value) -> Option<T> {
            serde_json::from_value(v.clone()).ok()
        }
        let (kind, d) = v.as_object()?.iter().next()?;
        Some(match kind.as_str() {
            "report" => Panel::Report(crate::report::Report::new(d)),
            "table" => Panel::Table(de(d)?),
            "github" => Panel::Github(crate::github::Shown::new(de(d)?)),
            "sanitizer" => Panel::Sanitizer(crate::sanitizer::Shown::new(de(d)?)),
            "problems" => Panel::Problems(crate::problems::Shown::new(de(d)?)),
            "profile" => Panel::Profile(de(d)?),
            "man" => Panel::Man(crate::manpage::Shown::new(de(d)?)),
            "tree" => Panel::Tree(crate::tree::Tree::new(d)),
            "diagram" => Panel::Diagram(crate::diagram::Diagram::new(d, wake)),
            "processes" => Panel::Processes(std::sync::Arc::new(crate::procs::Live::remote(d, fetch, wake)?)),
            _ => return None,
        })
    }

    /// A live one's figures now, for another computer's window (keeping it fresh while asked).
    pub fn now(&self) -> Option<Value> {
        match self {
            Panel::Processes(l) => Some(l.now()),
            _ => None,
        }
    }
}

/// What a click on a panel does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Act {
    /// A live panel stops updating, or starts again.
    Stop,
    Resume,
    /// A profile's view: 0 the flame graph, 1 the list.
    Tab(u8),
    /// A profile's flame graph zoomed to this node.
    Zoom(u32),
    /// A sanitizer log's problem: its stacks shown, or not.
    Open(u32),
    /// A sanitizer log: every problem, not the first few.
    More,
    /// A sanitizer log: every problem's stacks, or none.
    Stacks,
    /// A sanitizer log's place, to open: the problem, the stack (`u16::MAX`: UBSan's own place)
    /// and the frame.
    Place(u32, u16, u16),
    /// A page on GitHub to open in the browser (a GitHub panel's link).
    Link(u32),
    /// A table sorted by this column (again: the other way, then not).
    Sort(u16),
    /// A build's problems: errors only, or all again.
    Filter,
    /// Copied: formatted (0), or as Markdown (1).
    Copy(u8),
    /// A report's section folded to its title, or open again.
    Fold(u16),
    /// A long list's window (its number): the wheel scrolls it while the pointer is over it.
    Scroll(u16),
    /// Every bar opened, or, if they all are, every one shut.
    All,
    /// A man page scrolled to its section (its number).
    Jump(u16),
}

/// A panel as tall as what it shows. Its text is measured when it's drawn, so the rows it needs
/// are known then (at the window's width, in its fonts); until then, a guess. A change lays its
/// block out again.
#[derive(Debug, Default)]
pub struct Fit {
    rows: AtomicUsize,
    changes: AtomicU64,
}

impl Fit {
    /// The rows to keep for it: those it needed when last drawn, else `guess`.
    pub fn rows(&self, guess: impl FnOnce() -> usize) -> usize {
        match self.rows.load(Ordering::Relaxed) {
            0 => guess(),
            n => n,
        }
        .clamp(1, MOST_ROWS)
    }
    /// Drawn, it needed `rows`: whether that's news (its block is laid out again).
    pub fn found(&self, rows: usize) -> bool {
        let rows = rows.clamp(1, MOST_ROWS);
        if self.rows.swap(rows, Ordering::Relaxed) == rows {
            return false;
        }
        self.changes.fetch_add(1, Ordering::Relaxed);
        true
    }
    /// Changes so far: part of its block's layout key.
    pub fn changes(&self) -> u64 {
        self.changes.load(Ordering::Relaxed)
    }
}

impl Panel {
    /// Its height's changes so far (for those as tall as what they show).
    pub fn changes(&self) -> u64 {
        match self {
            Panel::Report(r) => r.fit.changes(),
            Panel::Sanitizer(s) => s.fit.changes(),
            Panel::Github(g) => g.fit.changes(),
            Panel::Table(t) => t.fit.changes(),
            Panel::Problems(p) => p.fit.changes(),
            Panel::Tree(t) => t.fit.changes(),
            Panel::Diagram(g) => g.fit.changes(),
            Panel::Processes(_) | Panel::Profile(_) | Panel::Man(_) => 0,
        }
    }
}

/// Something in a panel to click: where, in which block.
#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub r: crate::desk::Rect,
    pub block: usize,
    pub act: Act,
}

/// The text size of the tools drawn in bars, for the conversation's at `pt`: their body text as
/// big as the conversation's (their bars and paddings stay as they are).
pub fn zoom(pt: f32) -> f32 {
    (pt / crate::desk::BODY).clamp(0.8, 1.6)
}

/// The tab's panels over the rows kept for them (`at`: the grid's corner, `cell`: a cell's size,
/// `mouse`: where the pointer is, `zoom`: their text's, from [`zoom`]). Backgrounds now; text in
/// `d`, to play after. What to click, and whether a panel found it needs other rows than it has
/// (draw again: it's laid out anew).
#[allow(clippy::too_many_arguments)]
pub fn draw(
    r: &mut crate::render::Renderer,
    d: &mut crate::desk::Desk,
    bands: &[crate::pics::Band],
    blocks: &[crate::session::Block],
    at: (f32, f32),
    cell: (f32, f32),
    mouse: (f32, f32),
    zoom: f32,
) -> (Vec<Hit>, bool) {
    let mut hits = Vec::new();
    let mut refit = false;
    for band in bands.iter().filter(|b| b.panel) {
        let panel = blocks.get(band.block).and_then(|b| b.panel.as_deref());
        // Processes and profiles keep their own sizes.
        d.z = if matches!(panel, Some(Panel::Processes(_) | Panel::Profile(_))) { 1.0 } else { zoom };
        d.block = band.block;
        match panel {
            Some(Panel::Processes(live)) => crate::procs::draw(r, d, band, live, at, cell, mouse, &mut hits),
            Some(Panel::Profile(p)) => crate::profile::draw(r, d, band, p, at, cell, mouse, &mut hits),
            Some(Panel::Report(rep)) => {
                if let Some(rows) = crate::report::draw(d, band, rep, at, cell, mouse, &mut hits) {
                    refit |= rep.fit.found(rows);
                }
            }
            Some(Panel::Sanitizer(s)) => {
                if let Some(rows) = crate::sanitizer::draw(d, band, s, at, cell, mouse, &mut hits) {
                    refit |= s.fit.found(rows);
                }
            }
            Some(Panel::Github(g)) => {
                if let Some(rows) = crate::github::draw(d, band, g, at, cell, mouse, &mut hits) {
                    refit |= g.fit.found(rows);
                }
            }
            Some(Panel::Table(t)) => {
                if let Some(rows) = crate::table::draw(d, band, t, at, cell, mouse, &mut hits) {
                    refit |= t.fit.found(rows);
                }
            }
            Some(Panel::Problems(p)) => {
                if let Some(rows) = crate::problems::draw(d, band, p, at, cell, mouse, &mut hits) {
                    refit |= p.fit.found(rows);
                }
            }
            Some(Panel::Man(m)) => crate::manpage::draw(d, band, m, at, cell, mouse, &mut hits),
            Some(Panel::Tree(t)) => {
                if let Some(rows) = crate::tree::draw(d, band, t, at, cell, mouse, &mut hits) {
                    refit |= t.fit.found(rows);
                }
            }
            Some(Panel::Diagram(g)) => {
                if let Some(rows) = crate::diagram::draw(d, band, g, at, cell, mouse, &mut hits) {
                    refit |= g.fit.found(rows);
                }
            }
            None => {}
        }
    }
    d.z = 1.0;
    (hits, refit)
}

/// A click on a panel in `blocks`.
pub fn act(blocks: &[crate::session::Block], h: &Hit) {
    match blocks.get(h.block).and_then(|b| b.panel.as_deref()) {
        Some(Panel::Processes(live)) => live.stop(h.act == Act::Stop),
        Some(Panel::Profile(p)) => crate::profile::act(p, h.act),
        Some(Panel::Sanitizer(s)) => crate::sanitizer::act(s, h.act),
        Some(Panel::Github(g)) => crate::github::act(g, h.act),
        Some(Panel::Table(t)) => crate::table::act(t, h.act),
        Some(Panel::Report(r)) => crate::report::act(r, h.act),
        Some(Panel::Problems(p)) => crate::problems::act(p, h.act),
        Some(Panel::Man(m)) => crate::manpage::act(m, h.act),
        Some(Panel::Tree(t)) => crate::tree::act(t, h.act),
        Some(Panel::Diagram(g)) => crate::diagram::act(g, h.act),
        _ => {}
    }
}

/// The wheel over a long list's window in a panel (`lines` up, or down if less than none):
/// whether it moved (at its end it doesn't, and the conversation scrolls).
pub fn scroll(blocks: &[crate::session::Block], h: &Hit, lines: f32) -> bool {
    let Act::Scroll(k) = h.act else { return false };
    match blocks.get(h.block).and_then(|b| b.panel.as_deref()) {
        Some(Panel::Report(r)) => crate::report::scroll(r, k, lines),
        Some(Panel::Table(t)) => crate::table::scroll(t, lines),
        Some(Panel::Github(g)) => crate::github::scroll(g, lines),
        Some(Panel::Man(m)) => crate::manpage::scroll(m, lines),
        Some(Panel::Tree(t)) => crate::tree::scroll(t, lines),
        _ => false,
    }
}

/// A long list's scrollbar dragged: list `k` of the panel in `block`, moved down by `px` (logical
/// pixels; up, if less than none).
pub fn drag(blocks: &[crate::session::Block], block: usize, k: u16, px: f32) {
    scroll(blocks, &Hit { r: Default::default(), block, act: Act::Scroll(k) }, -px / crate::bars::WHEEL);
}

/// What a copy button on a panel puts on the clipboard.
pub fn copy(blocks: &[crate::session::Block], h: &Hit) -> Option<crate::copy::Clip> {
    let Act::Copy(k) = h.act else { return None };
    match blocks.get(h.block).and_then(|b| b.panel.as_deref()) {
        Some(Panel::Table(t)) => Some(crate::table::clip(t, k)),
        Some(Panel::Report(r)) => Some(crate::report::clip(r, k)),
        Some(Panel::Problems(p)) => Some(crate::problems::clip(p, k)),
        Some(Panel::Man(m)) => Some(crate::manpage::clip(m)),
        Some(Panel::Tree(t)) => Some(crate::tree::clip(t, k)),
        Some(Panel::Diagram(g)) => Some(crate::diagram::clip(g)),
        _ => None,
    }
}

/// The page a click on a link in a panel opens (GitHub's only).
pub fn link(blocks: &[crate::session::Block], h: &Hit) -> Option<String> {
    let (Some(Panel::Github(g)), Act::Link(k)) = (blocks.get(h.block).and_then(|b| b.panel.as_deref()), h.act) else { return None };
    crate::github::link(g, k).map(str::to_string)
}

/// The file and line a click on a place in a panel opens (a relative one is in `cwd`).
pub fn place(blocks: &[crate::session::Block], h: &Hit, cwd: &std::path::Path) -> Option<(std::path::PathBuf, Option<u32>)> {
    let Act::Place(k, st, fr) = h.act else { return None };
    let (file, line) = match blocks.get(h.block).and_then(|b| b.panel.as_deref()) {
        Some(Panel::Sanitizer(s)) => {
            let f = s.log.issues.get(k as usize)?.frame(st, fr)?;
            (f.file.clone()?, f.line)
        }
        Some(Panel::Problems(p)) => {
            let at = crate::problems::place(p, k, st, fr)?;
            (at.file.clone(), at.line)
        }
        _ => return None,
    };
    let path = if file.starts_with('/') || file.starts_with('~') { file } else { cwd.join(file).to_string_lossy().into_owned() };
    Some((crate::browse::on_disk(&path)?, line))
}

/// A call's work, done: what Claude hears, whether that's an error, and what's shown.
pub struct Done {
    pub text: String,
    pub is_error: bool,
    pub panel: Option<Panel>,
}

/// Which call a panel is for: the tool and its arguments, as both the call (to Crud-Code's
/// server) and its result (in the conversation) have them.
pub fn key(tool: &str, args: &Value) -> String {
    format!("{}\n{}", tool.trim_start_matches("mcp__crud__"), args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panel_keeps_its_guess_until_drawn_then_what_it_needed() {
        let fit = Fit::default();
        assert_eq!(fit.rows(|| 12), 12);
        assert!(fit.found(20), "news: lay it out again");
        assert_eq!((fit.rows(|| 12), fit.changes()), (20, 1));
        assert!(!fit.found(20), "the same again: nothing to do");
        assert_eq!(fit.changes(), 1);
        assert!(fit.found(9999) && fit.rows(|| 0) == MOST_ROWS, "no taller than a line can say");
    }

    #[test]
    fn panels_made_on_another_computer_show_here() {
        let wake: crate::engine::Waker = std::sync::Arc::new(|| {});
        let none = || -> crate::procs::Fetch { Box::new(|| None) };
        let trip = |p: &Panel, f| Panel::from_wire(&p.to_wire().unwrap(), f, wake.clone()).unwrap();
        let spec = serde_json::json!({"title": "Disk", "sections": [{"title": "Use", "bullets": ["/ 40%"]}]});
        assert!(matches!(trip(&Panel::Report(crate::report::Report::new(&spec)), none()), Panel::Report(r) if r.spec == spec));
        let t = crate::table::Table::new(&serde_json::json!({"title": "T", "columns": ["a", "b"], "rows": [[1, "x"], [2, "y"]]}), None).unwrap();
        let Panel::Table(back) = trip(&Panel::Table(t), none()) else { panic!() };
        assert_eq!((back.title.as_str(), back.rows.len(), back.columns.len()), ("T", 2, 2));
        assert!(matches!(trip(&Panel::Problems(crate::problems::Shown::new(crate::problems::Found::default())), none()), Panel::Problems(_)));
        assert!(matches!(trip(&Panel::Sanitizer(crate::sanitizer::Shown::new(crate::sanitizer::Log::default())), none()), Panel::Sanitizer(_)));
        let spec = serde_json::json!({"title": "Web", "boxes": [{"id": "a", "title": "nginx"}, {"id": "b", "title": "app"}], "links": [{"from": "a", "to": "b", "label": "proxy"}]});
        let Panel::Diagram(g) = trip(&Panel::Diagram(crate::diagram::Diagram::new(&spec, wake.clone())), none()) else { panic!() };
        let crate::copy::Clip::Text(text) = crate::diagram::clip(&g) else { panic!("copied as text") };
        assert!(g.spec == spec && text.contains("app") && text.contains("proxy"), "{text}");
        // Processes: what's there, then its figures asked from there while it's shown.
        let me = std::process::id();
        let live = std::sync::Arc::new(crate::procs::Live::new(crate::procs::Spec::from(&serde_json::json!({"pids": [me]}), None), wake.clone()));
        let there = live.now();
        assert!(there["rows"].as_array().is_some_and(|r| r.iter().any(|r| r["pid"] == me)));
        let mut later = there.clone();
        later["title"] = "asked again".into();
        let Panel::Processes(here) = trip(&Panel::Processes(live), Box::new(move || Some(later.clone()))) else { panic!() };
        assert_eq!(here.view.lock().unwrap().rows.first().map(|r| r.pid), Some(me));
        here.drawn();
        let t0 = std::time::Instant::now();
        while here.view.lock().unwrap().title != "asked again" {
            assert!(t0.elapsed() < std::time::Duration::from_secs(5), "its figures come from there");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}
