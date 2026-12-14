//! Files shown with show_files, to browse: a path bar (a click on a folder in it goes there),
//! then the folder's folders and files in a strip a few rows tall that scrolls sideways (‹ ›, a
//! trackpad, Shift+wheel). Only for looking: nothing here changes a file, and nothing goes to
//! Claude. A click on a folder goes into it; on a picture, shows it whole; on any other file,
//! opens it in its usual app.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use crate::desk::{self, Desk, Rect};
use crate::pics::{Band, Pic, Pics, tex_key};
use crate::render::{Renderer, rgba};
use crate::session::Block;

/// Rows: the path bar's, and each file's in the strip; at most this many files down it.
const BAR_ROWS: u8 = 2;
const ENTRY_ROWS: u8 = 3;
const MOST_DOWN: usize = 8;
/// A column of files is as wide as its widest name, between these (in cells, past the preview's).
const LEAST_CELLS: f32 = 10.0;
const MOST_CELLS: f32 = 44.0;
const ICON_CELLS: i32 = 6;
/// Most a folder lists (hidden files aren't).
const MOST_LISTED: usize = 5000;

/// A show_files result's files, as browsed.
#[derive(Clone, Debug, Default)]
pub struct Browse {
    /// The folder the path bar shows (None: files from several).
    pub dir: Option<Arc<Path>>,
    /// All of `dir` is listed, not only what Claude picked.
    pub whole: bool,
    /// Its folders, listed before the files (the block's pictures).
    pub folders: Vec<Arc<Path>>,
    /// How far along the strip is, in pixels.
    pub scroll: f32,
    /// Where each column of the strip ends, from its start (pixels), and what for: how many files
    /// down, a cell's width, the scale (measured once for those).
    pub ends: Vec<f32>,
    pub ends_for: (usize, u32, u32),
    /// Another computer's files (a tab running there): its host lists them.
    pub away: Option<Arc<crate::pics::Away>>,
}

impl Browse {
    /// Folders and `files`.
    pub fn len(&self, files: usize) -> usize {
        self.folders.len() + files
    }
}

/// What show_files was given (`input`), to browse, and the files' previews: a folder lists
/// what's in it; files (and folders) are shown as given, under the folder they share.
pub fn open(input: &Value) -> (Browse, Vec<Pic>) {
    let paths = crate::thumbs::shown(input);
    if let [one] = paths.as_slice()
        && one.is_dir()
    {
        let (folders, files) = list(one);
        return (Browse { dir: Some(Arc::from(one.as_path())), whole: true, folders, ..Browse::default() }, files);
    }
    let parent = paths.first().and_then(|p| p.parent()).filter(|d| paths.iter().all(|p| p.parent() == Some(*d)));
    let (folders, files): (Vec<&PathBuf>, Vec<&PathBuf>) = paths.iter().partition(|p| p.is_dir());
    let b = Browse { dir: parent.map(Arc::from), whole: false, folders: folders.into_iter().map(|p| Arc::from(p.as_path())).collect(), ..Browse::default() };
    (b, files.into_iter().map(|p| crate::thumbs::pic(p)).collect())
}

/// Block `b`'s files go to all of folder `dir`, from its start.
pub fn go(b: &mut Block, dir: &Path) {
    // Another computer's: asked there, shown when it comes.
    if let Some(a) = b.browse.as_ref().and_then(|x| x.away.clone()) {
        a.list(dir);
        return;
    }
    let (folders, files) = list(dir);
    b.pics = files;
    b.browse = Some(Box::new(Browse { dir: Some(Arc::from(dir)), whole: true, folders, ..Browse::default() }));
}

/// A path as it is on disk: `~` for home, and when the path as written isn't there, each name
/// matched whatever its case (/home/u/github/codename: ~/Github/CodeName). Not found: as
/// written. None: not absolute.
pub fn on_disk(p: &str) -> Option<PathBuf> {
    let p = p.trim();
    let home = crate::config::home();
    let path = match p.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if p == "~" => home,
        None => PathBuf::from(p),
    };
    if !path.is_absolute() {
        return None;
    }
    if path.exists() {
        return Some(path);
    }
    let mut at = PathBuf::from("/");
    for c in path.components().skip(1) {
        let exact = at.join(c);
        if exact.exists() {
            at = exact;
            continue;
        }
        let want = c.as_os_str().to_string_lossy().to_lowercase();
        let found = std::fs::read_dir(&at).ok().and_then(|rd| rd.flatten().map(|e| e.path()).find(|q| q.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase() == want)));
        match found {
            Some(q) => at = q,
            None => return Some(path),
        }
    }
    Some(at)
}

/// What `/files <arg>` names, found without asking Claude: a path (from this tab's folder `cwd`,
/// or home; ~ for home), or a name in this tab's folder or home in any case, or the start of
/// one ("dow": Downloads) if only one starts so. None: Claude's to find.
pub fn find(arg: &str, cwd: &Path) -> Option<PathBuf> {
    let home = crate::config::home();
    let path = match arg {
        "" => return Some(cwd.to_path_buf()),
        "~" => return Some(home),
        a => match a.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => PathBuf::from(a),
        },
    };
    if path.is_absolute() {
        return path.exists().then_some(path);
    }
    for base in [cwd, home.as_path()] {
        let p = base.join(&path);
        if p.exists() {
            return Some(p);
        }
    }
    if path.components().count() != 1 {
        return None;
    }
    let want = arg.to_lowercase();
    for base in [cwd, home.as_path()] {
        let Ok(rd) = std::fs::read_dir(base) else { continue };
        let names: Vec<PathBuf> = rd.flatten().filter(|e| !e.file_name().as_encoded_bytes().starts_with(b".")).map(|e| e.path()).collect();
        if let Some(p) = names.iter().find(|p| name(p).to_lowercase() == want) {
            return Some(p.clone());
        }
        if let [one] = names.iter().filter(|p| name(p).to_lowercase().starts_with(&want)).collect::<Vec<_>>().as_slice() {
            return Some((*one).clone());
        }
    }
    None
}

/// Files called `want` (any case; with a `/` in it, a path ending so) in `dir` and the folders
/// under it, a few levels down (hidden folders and build output passed by): the nearest, or all
/// those as near if there's more than one (none: an empty list).
pub fn find_below(want: &str, dir: &Path) -> Result<PathBuf, Vec<PathBuf>> {
    const DEEPEST: usize = 6;
    const MOST_LOOKED_AT: usize = 20_000;
    let want = Path::new(want.trim_start_matches("./"));
    let Some(last) = want.file_name().map(|n| n.to_string_lossy().to_lowercase()) else { return Err(Vec::new()) };
    let (mut level, mut seen) = (vec![dir.to_path_buf()], 0);
    for _ in 0..=DEEPEST {
        let (mut next, mut found) = (Vec::new(), Vec::new());
        for d in &level {
            let Ok(rd) = std::fs::read_dir(d) else { continue };
            for e in rd.flatten() {
                seen += 1;
                if seen > MOST_LOOKED_AT {
                    break;
                }
                let n = e.file_name().to_string_lossy().into_owned();
                let Ok(t) = e.file_type() else { continue };
                if t.is_dir() {
                    if !n.starts_with('.') && !matches!(n.as_str(), "target" | "node_modules" | "__pycache__") {
                        next.push(e.path());
                    }
                } else if n.to_lowercase() == last && e.path().strip_prefix(dir).is_ok_and(|rel| rel.to_string_lossy().to_lowercase().ends_with(&want.to_string_lossy().to_lowercase())) {
                    found.push(e.path());
                }
            }
        }
        if found.len() == 1 {
            return Ok(found.remove(0));
        }
        if !found.is_empty() {
            found.sort();
            return Err(found);
        }
        next.sort();
        level = next;
    }
    Err(Vec::new())
}

/// The `k`th of a browser's folders and files (`files`): its name, and what it is and its size.
fn label(pics: &mut Pics, br: &Browse, files: &[Pic], k: usize) -> (String, String) {
    match k.checked_sub(br.folders.len()) {
        None => (crate::markup::sanitize(&name(&br.folders[k])), "Folder".to_string()),
        Some(i) => match files.get(i).map(|p| (p.key, &p.src)) {
            Some((key, crate::pics::Src::Thumb(path))) => {
                let (what, size) = pics.cards.entry(key).or_insert_with(|| crate::thumbs::card(path)).clone();
                (crate::markup::sanitize(&name(path)), format!("{what} · {size}"))
            }
            Some((_, crate::pics::Src::Away(a))) => (crate::markup::sanitize(&name(&a.path)), format!("{} · {}", a.what, a.size)),
            _ => Default::default(),
        },
    }
}

/// Where each column ends, `down` files to one: as wide as its widest name or line under it (a
/// preview before them), between a narrow column and a wide one.
fn measure(d: &mut Desk, pics: &mut Pics, br: &Browse, files: &[Pic], down: usize, cw: f32) -> Vec<f32> {
    let n = br.len(files.len());
    let lead = (ICON_CELLS + 1) as f32 * cw;
    let (least, most) = (lead + LEAST_CELLS * cw, lead + MOST_CELLS * cw);
    let mut at = 0.0;
    (0..n.div_ceil(down))
        .map(|c| {
            let mut widest: f32 = 0.0;
            for k in c * down..((c + 1) * down).min(n) {
                let (name, sub) = label(pics, br, files, k);
                widest = widest.max(d.width(&name, desk::BODY, false)).max(d.width(&sub, desk::SMALL, false));
            }
            at += (lead + widest + d.u(26.0)).clamp(least, most).round();
            at
        })
        .collect()
}

/// A folder's folders and files (their previews), as a file manager lists them: hidden ones
/// left out, by name (numbers in order: 2 before 10), folders first.
pub fn list(dir: &Path) -> (Vec<Arc<Path>>, Vec<Pic>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return Default::default() };
    let (mut folders, mut files) = (Vec::new(), Vec::new());
    for e in rd.flatten().take(MOST_LISTED * 2) {
        if e.file_name().as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let path = e.path();
        let folder = match e.file_type() {
            Ok(t) if t.is_symlink() => path.is_dir(),
            Ok(t) => t.is_dir(),
            Err(_) => false,
        };
        if folder { folders.push(path) } else { files.push(path) }
    }
    let by_name = |a: &PathBuf, b: &PathBuf| natural(&name(a), &name(b));
    folders.sort_by(by_name);
    files.sort_by(by_name);
    folders.truncate(MOST_LISTED);
    files.truncate(MOST_LISTED - folders.len());
    (folders.into_iter().map(Arc::from).collect(), files.iter().map(|p| crate::thumbs::pic(p)).collect())
}

fn name(p: &Path) -> std::borrow::Cow<'_, str> {
    p.file_name().map_or_else(|| p.to_string_lossy(), |n| n.to_string_lossy())
}

/// Names in the order people expect: letters whatever their case, numbers by their value.
fn natural(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let digits = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut s = String::new();
                    while let Some(c) = it.next_if(char::is_ascii_digit) {
                        s.push(c);
                    }
                    s
                };
                let (n, m) = (digits(&mut x), digits(&mut y));
                let (n, m) = (n.trim_start_matches('0'), m.trim_start_matches('0'));
                match n.len().cmp(&m.len()).then_with(|| n.cmp(m)) {
                    Ordering::Equal => {}
                    o => return o,
                }
            }
            (Some(c), Some(d)) => {
                x.next();
                y.next();
                match c.to_lowercase().cmp(d.to_lowercase()) {
                    Ordering::Equal => {}
                    o => return o,
                }
            }
        }
    }
}

/// The rows a browser takes: the path bar's, then MOST_DOWN files down (more scroll sideways),
/// however many it has: the same size from the start, and from folder to folder.
pub const ROWS: u8 = BAR_ROWS + ENTRY_ROWS * MOST_DOWN as u8;

/// The path bar's folders, from the top: "Home" for the home folder, "Root" otherwise.
pub fn crumbs(dir: &Path) -> Vec<(String, PathBuf)> {
    let home = crate::config::home();
    let (first, rest, mut at) = match dir.strip_prefix(&home) {
        Ok(rest) => ("Home".to_string(), rest, home.clone()),
        Err(_) => ("Root".to_string(), dir.strip_prefix("/").unwrap_or(dir), PathBuf::from("/")),
    };
    let mut out = vec![(first, at.clone())];
    for c in rest.components() {
        at.push(c);
        out.push((c.as_os_str().to_string_lossy().into_owned(), at.clone()));
    }
    out
}

/// What a click on the browser does.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    /// Its `n`th folder or file.
    Open(usize),
    /// To this folder.
    Go(PathBuf),
    /// ‹ or ›: most of a view along.
    Page(i8),
}

/// Something in a browser to click: where, in which block.
#[derive(Clone, Debug)]
pub struct Hit {
    pub r: Rect,
    pub block: usize,
    pub act: Act,
}

/// A strip as drawn: where (for the wheel), and how far it scrolls.
#[derive(Clone, Copy, Debug)]
pub struct Strip {
    pub r: Rect,
    pub block: usize,
    pub max: f32,
}

/// Block `block`'s strip moved by `by` pixels (kept in its bounds).
pub fn scroll(blocks: &mut [Block], strips: &[Strip], block: usize, by: f32) {
    let Some(s) = strips.iter().find(|s| s.block == block) else { return };
    if let Some(br) = blocks.get_mut(block).and_then(|b| b.browse.as_mut()) {
        br.scroll = (br.scroll.clamp(0.0, s.max) + by).clamp(0.0, s.max);
    }
}

/// ‹ or ›: how far.
pub fn page(s: &Strip) -> f32 {
    (s.r.w * 0.8).max(1.0)
}

/// The tab's browsers over the rows kept for them (`at`: the grid's corner, `cell`: a cell's
/// size; `mouse`: where the pointer is, to light what's under it). Backgrounds and previews are
/// drawn now; text and icons go in `d`, to play after. What to click, and where the strips are.
#[allow(clippy::too_many_arguments)]
pub fn draw(r: &mut Renderer, d: &mut Desk, pics: &mut Pics, bands: &[Band], blocks: &mut [Block], at: (f32, f32), cell: (f32, f32), mouse: (f32, f32)) -> (Vec<Hit>, Vec<Strip>) {
    let (cw, ch) = cell;
    let l = d.look;
    let (mut hits, mut strips) = (Vec::new(), Vec::new());
    for band in bands.iter().filter(|b| b.browse) {
        // Another computer's folder that's come: shown from its start.
        if let Some(b) = blocks.get_mut(band.block)
            && let Some(away) = b.browse.as_ref().and_then(|x| x.away.clone())
            && let Some((dir, folders, files)) = away.take()
        {
            b.pics = files;
            b.browse = Some(Box::new(Browse { dir: Some(Arc::from(dir.as_path())), whole: true, folders, away: Some(away), ..Browse::default() }));
        }
        let down = ((band.rows - BAR_ROWS as i32) / ENTRY_ROWS as i32).max(1) as usize;
        // Its columns' widths: measured once for the folder, how many down, the cells and scale.
        if let Some(Block { pics: files, browse: Some(br), .. }) = blocks.get_mut(band.block) {
            let key = (down, cw.to_bits(), d.u(100.0).to_bits());
            if br.ends_for != key || br.ends.len() != br.len(files.len()).div_ceil(down) {
                br.ends = measure(d, pics, br, files, down, cw);
                br.ends_for = key;
            }
        }
        let Some(block) = blocks.get(band.block) else { continue };
        let Some(br) = block.browse.as_deref() else { continue };
        let (x, top, w) = (at.0 + band.col as f32 * cw, at.1 + band.row as f32 * ch, band.cols as f32 * cw);
        let n = br.len(block.pics.len());
        let max = (br.ends.last().copied().unwrap_or(0.0) - w).max(0.0);
        let scroll = br.scroll.clamp(0.0, max).round();
        let strip = Rect::new(x, top + BAR_ROWS as f32 * ch, w, (down * ENTRY_ROWS as usize) as f32 * ch);
        strips.push(Strip { r: strip, block: band.block, max });
        let pad = (ch * 0.2).round();
        let bar = Rect::new(x, top + pad, w, BAR_ROWS as f32 * ch - 2.0 * pad);
        for &(y0, y1) in &band.open {
            let clip = Rect::new(x - 1.0, at.1 + y0 as f32 * ch, w + 2.0, (y1 - y0) as f32 * ch);
            r.clip(Some([clip.x, clip.y, clip.r(), clip.b()]));
            d.clip(Some(clip));
            let under = |q: &Rect| q.contains(mouse.0, mouse.1) && clip.contains(mouse.0, mouse.1);
            let mut hit = |q: Rect, act: Act| {
                let q = q.and(&clip);
                if q.w > 0.0 && q.h > 0.0 {
                    hits.push(Hit { r: q, block: band.block, act });
                }
            };

            // The path bar: where these are, then how many, then ‹ ›.
            r.rounded(bar.x, bar.y, bar.r(), bar.b(), d.u(8.0), rgba(l.card, 1.0));
            let cy = bar.cy();
            let mut right = bar.r() - d.u(6.0);
            if max > 0.0 {
                let bw = d.u(28.0);
                for (way, can) in [(1i8, scroll < max), (-1, scroll > 0.0)] {
                    let q = Rect::new(right - bw, bar.y + d.u(4.0), bw, bar.h - d.u(8.0));
                    if can && under(&q) {
                        r.rounded(q.x, q.y, q.r(), q.b(), d.u(6.0), rgba(l.hover, 1.0));
                    }
                    chevron(d, q.x + q.w / 2.0, cy, way, if can { l.fg } else { l.faint });
                    if can {
                        hit(q, Act::Page(way));
                    }
                    right -= bw;
                }
                right -= d.u(4.0);
            }
            let count = count(br.folders.len(), block.pics.len());
            let left = d.text_right(right - d.u(6.0), cy, &count, desk::SMALL, false, l.dim);
            let mut cx = bar.x + d.u(12.0);
            let room = left - d.u(16.0);
            match &br.dir {
                Some(dir) => {
                    let mut cr = crumbs(dir);
                    let sep = "  /  ";
                    let sw = d.width(sep, desk::BODY, false);
                    // Too long for the bar: the first ones go, an ellipsis for them.
                    let mut cut = false;
                    while cr.len() > 1 && cr.iter().map(|c| d.width(&c.0, desk::BODY, true) + sw).sum::<f32>() + if cut { d.width("…", desk::BODY, false) + sw } else { 0.0 } > room - cx + bar.x {
                        cr.remove(0);
                        cut = true;
                    }
                    if cut {
                        cx += d.text(cx, cy, "…", desk::BODY, false, l.dim);
                        cx += d.text(cx, cy, sep, desk::BODY, false, l.faint);
                    }
                    let last = cr.len() - 1;
                    for (k, (label, path)) in cr.into_iter().enumerate() {
                        // The folder shown is where you are, unless only some of it is.
                        let here = k == last && br.whole;
                        let label = d.fit(&label, desk::BODY, here, (room - cx).max(d.u(24.0)));
                        let tw = d.width(&label, desk::BODY, here);
                        let q = Rect::new(cx - d.u(6.0), bar.y + d.u(4.0), tw + d.u(12.0), bar.h - d.u(8.0));
                        if !here && under(&q) {
                            r.rounded(q.x, q.y, q.r(), q.b(), d.u(6.0), rgba(l.hover, 1.0));
                        }
                        d.text(cx, cy, &label, desk::BODY, here, if here { l.fg } else { l.dim });
                        if !here {
                            hit(q, Act::Go(path));
                        }
                        cx += tw;
                        if k < last {
                            cx += d.text(cx, cy, sep, desk::BODY, false, l.faint);
                        }
                    }
                }
                None => {
                    let s = d.fit("Files from more than one folder", desk::BODY, false, room - cx);
                    d.text(cx, cy, &s, desk::BODY, false, l.dim);
                }
            }

            // The strip: only the columns in view.
            if n == 0 {
                d.text(strip.x + d.u(12.0), strip.y + ch * 1.5, "Nothing here", desk::BODY, false, l.dim);
            }
            let ipad = (ch * 0.15).round();
            let c0 = br.ends.partition_point(|&e| e <= scroll);
            let in_view = (c0..br.ends.len()).take_while(|&c| c == 0 || br.ends[c - 1] < scroll + w);
            for k in in_view.flat_map(|c| c * down..((c + 1) * down).min(n)) {
                let (col, row) = (k / down, k % down);
                let start = if col == 0 { 0.0 } else { br.ends[col - 1] };
                let ex = x + start - scroll;
                let ey = strip.y + (row * ENTRY_ROWS as usize) as f32 * ch;
                let q = Rect::new(ex, ey, br.ends[col] - start - d.u(8.0), ENTRY_ROWS as f32 * ch);
                if under(&q) {
                    r.rounded(q.x, q.y + 1.0, q.r(), q.b() - 1.0, d.u(8.0), rgba(l.hover, 1.0));
                }
                let icon = Rect::new(ex + d.u(4.0), ey + ipad, ICON_CELLS as f32 * cw, ENTRY_ROWS as f32 * ch - 2.0 * ipad);
                let rad = (icon.h * 0.12).round();
                match k.checked_sub(br.folders.len()) {
                    None => folder_icon(d, icon),
                    Some(i) => {
                        let p = &block.pics[i];
                        let path: &Path = match &p.src {
                            crate::pics::Src::Thumb(path) => path,
                            crate::pics::Src::Away(a) => &a.path,
                            _ => continue,
                        };
                        let max = (icon.w as u32, icon.h as u32);
                        match crate::pics::ready(r, pics, p, max) {
                            Ok((pw, ph)) => {
                                let (pw, ph) = (pw as f32, ph as f32);
                                let (px, py) = ((icon.x + (icon.w - pw) / 2.0).round(), (icon.y + (icon.h - ph) / 2.0).round());
                                // On a light tile, as file managers show them (a font's letters, an
                                // SVG's shapes are drawn on nothing).
                                r.rounded(px, py, px + pw, py + ph, rad, [0.94, 0.94, 0.94, 1.0]);
                                r.pic(tex_key(p.key, max), px, py, px + pw, py + ph, rad);
                            }
                            Err(_) => crate::pics::file_icon(d, icon, rad, path),
                        }
                    }
                }
                let (name, sub) = label(pics, br, &block.pics, k);
                let tx = ex + (ICON_CELLS + 1) as f32 * cw;
                let tw = q.r() - tx - d.u(6.0);
                let s = d.fit(&name, desk::BODY, false, tw);
                d.text(tx, ey + ch * 1.05, &s, desk::BODY, false, l.fg);
                let s = d.fit(&sub, desk::SMALL, false, tw);
                d.text(tx, ey + ch * 2.05, &s, desk::SMALL, false, l.dim);
                hit(q, Act::Open(k));
            }
        }
        d.clip(None);
    }
    r.clip(None);
    (hits, strips)
}

/// "2 folders · 17 files".
fn count(folders: usize, files: usize) -> String {
    let n = |k: usize, one: &str| format!("{k} {one}{}", if k == 1 { "" } else { "s" });
    match (folders, files) {
        (0, 0) => "Empty".to_string(),
        (0, f) => n(f, "file"),
        (d, 0) => n(d, "folder"),
        (d, f) => format!("{} · {}", n(d, "folder"), n(f, "file")),
    }
}

/// A folder, as file managers draw them: its tab behind, in the accent.
fn folder_icon(d: &mut Desk, q: Rect) {
    let l = d.look;
    let w = q.w.min(q.h * 1.25).round();
    let h = (w * 0.8).round();
    let (x, y) = ((q.x + (q.w - w) / 2.0).round(), (q.y + (q.h - h) / 2.0).round());
    let rad = (h * 0.1).round();
    d.fill(Rect::new(x, y, (w * 0.45).round(), (h * 0.3).round()), rad, desk::mix(l.accent, 0x000000, 0.3));
    d.fill(Rect::new(x, y + (h * 0.14).round(), w, h - (h * 0.14).round()), rad, l.accent);
}

/// ‹ (`way` -1) or › (1), centred on (cx, cy).
fn chevron(d: &mut Desk, cx: f32, cy: f32, way: i8, c: u32) {
    let arm = d.u(4.0);
    let t = d.u(1.6).max(1.0);
    let steps = (arm * 2.0).ceil() as i32;
    let dir = way as f32;
    for k in 0..=steps {
        let f = k as f32 / steps as f32;
        let px = cx + dir * arm / 2.0 - dir * arm * f;
        d.fill(Rect::new(px - t / 2.0, cy - arm * f - t / 2.0, t, t), 0.0, c);
        d.fill(Rect::new(px - t / 2.0, cy + arm * f - t / 2.0, t, t), 0.0, c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_claude_gives_are_found_on_disk_whatever_their_case() {
        let d = std::env::temp_dir().join(format!("crud-ondisk-{}", std::process::id()));
        std::fs::create_dir_all(d.join("Github/CodeName/src")).unwrap();
        let s = |p: &Path| p.to_string_lossy().into_owned();
        assert_eq!(on_disk(&s(&d.join("github/codename"))), Some(d.join("Github/CodeName")));
        assert_eq!(on_disk(&s(&d.join("GITHUB/codeName/SRC"))), Some(d.join("Github/CodeName/src")));
        assert_eq!(on_disk(&s(&d.join("Github/CodeName"))), Some(d.join("Github/CodeName")), "as written when it's there");
        assert_eq!(on_disk(&s(&d.join("github/nothing"))), Some(d.join("github/nothing")), "not there: as written");
        assert_eq!(on_disk("~"), Some(crate::config::home()));
        assert_eq!(on_disk("~/x"), Some(crate::config::home().join("x")));
        assert_eq!(on_disk("Github/CodeName"), None, "relative: not used");
        // show_files given it shows the folder as it is.
        let (b, _) = open(&serde_json::json!({ "paths": [s(&d.join("github/codename"))] }));
        assert_eq!(b.dir.as_deref(), Some(d.join("Github/CodeName").as_path()));
        assert!(b.whole);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_file_is_found_below_by_its_name_the_nearest_first() {
        let d = std::env::temp_dir().join(format!("crud-find-below-{}", std::process::id()));
        for sub in ["src/ui", "docs", "target/debug", ".git"] {
            std::fs::create_dir_all(d.join(sub)).unwrap();
        }
        for f in ["src/main.rs", "src/ui/main.rs", "target/debug/build.rs", ".git/config", "docs/a.md", "src/a.md"] {
            std::fs::write(d.join(f), "").unwrap();
        }
        assert_eq!(find_below("MAIN.rs", &d), Ok(d.join("src/main.rs")), "the nearest, any case");
        assert_eq!(find_below("ui/main.rs", &d), Ok(d.join("src/ui/main.rs")));
        assert_eq!(find_below("a.md", &d), Err(vec![d.join("docs/a.md"), d.join("src/a.md")]), "as near: both");
        assert_eq!(find_below("build.rs", &d), Err(vec![]), "build output passed by");
        assert_eq!(find_below("config", &d), Err(vec![]), "hidden folders too");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn names_are_in_the_order_people_expect() {
        let mut v = vec!["b10.txt", "B2.txt", "a.txt", "b1.txt", "A.txt", "b02.txt"];
        v.sort_by(|a, b| natural(a, b));
        assert_eq!(v, ["A.txt", "a.txt", "b1.txt", "B2.txt", "b02.txt", "b10.txt"]);
    }

    #[test]
    fn the_path_bar_starts_at_home_or_the_top() {
        let home = crate::config::home();
        let c = crumbs(&home.join("Downloads/old"));
        assert_eq!(c.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["Home", "Downloads", "old"]);
        assert_eq!(c[1].1, home.join("Downloads"));
        let c = crumbs(Path::new("/usr/share"));
        assert_eq!(c.iter().map(|c| (c.0.as_str(), c.1.to_str().unwrap())).collect::<Vec<_>>(), [("Root", "/"), ("usr", "/usr"), ("share", "/usr/share")]);
    }

    #[test]
    fn a_folder_lists_its_folders_then_its_files_and_hides_hidden_ones() {
        let dir = std::env::temp_dir().join(format!("crud-browse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for f in ["sub10", "sub9", ".hidden-dir"] {
            std::fs::create_dir_all(dir.join(f)).unwrap();
        }
        for f in ["z.txt", "a.png", ".hidden"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        let (b, files) = open(&serde_json::json!({ "paths": [dir.to_str().unwrap()] }));
        assert!(b.whole);
        assert_eq!(b.folders.iter().map(|p| name(p).into_owned()).collect::<Vec<_>>(), ["sub9", "sub10"]);
        let names: Vec<String> = files
            .iter()
            .map(|p| match &p.src {
                crate::pics::Src::Thumb(p) => name(p).into_owned(),
                _ => String::new(),
            })
            .collect();
        assert_eq!(names, ["a.png", "z.txt"]);
        // Files Claude picked: those, under the folder they share (not all of it).
        let (b, files) = open(&serde_json::json!({ "paths": [dir.join("z.txt"), dir.join("sub9")] }));
        assert_eq!((b.whole, b.dir.as_deref(), b.folders.len(), files.len()), (false, Some(dir.as_path()), 1, 1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_name_is_found_in_this_folder_or_home_in_any_case() {
        let dir = std::env::temp_dir().join(format!("crud-find-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Downloads/old")).unwrap();
        std::fs::create_dir_all(dir.join("Documents")).unwrap();
        std::fs::create_dir_all(dir.join("Zzcrud-one")).unwrap();
        std::fs::create_dir_all(dir.join("Zzcrud-two")).unwrap();
        assert_eq!(find("", &dir), Some(dir.clone()));
        assert_eq!(find("Downloads/old", &dir), Some(dir.join("Downloads/old")));
        assert_eq!(find("downloads", &dir), Some(dir.join("Downloads")), "any case");
        assert_eq!(find("dow", &dir), Some(dir.join("Downloads")), "the start of one");
        assert_eq!(find("zzcrud", &dir), None, "two start so: Claude's to find");
        assert_eq!(find("the invoices from march", &dir), None);
        assert_eq!(find(dir.join("Documents").to_str().unwrap(), Path::new("/")), Some(dir.join("Documents")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
