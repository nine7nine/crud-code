//! show_sanitizer's result: a log's problems, each with its count, what it is and where it
//! happened (and was freed, allocated, …), the places clickable; Ctrl+O shows their stacks.

use super::*;
use crate::sanitizer::{Frame, Issue, Log, label};

/// Problems shown before Ctrl+O.
const SHOWN: usize = 6;
/// A function's name takes this many columns at most in a stack's column of them.
const FUNC_W: i32 = 32;

pub(super) fn draw(o: &mut Out, log: &Log, expand: bool) {
    let dim = Sty::new(COL_DIM);
    // "7 reports, 3 problems · ASan, LSan" (the call's header names the log).
    let n = |k: usize, one: &str| format!("{k} {one}{}", if k == 1 { "" } else { "s" });
    let head = if log.issues.is_empty() {
        cells_of("No sanitizer or Valgrind reports in it.", dim)
    } else {
        let tools: Vec<&str> = log.tools().iter().map(|t| t.short()).collect();
        let mut h = cells_of(&format!("{}, {}", n(log.reports, "report"), n(log.issues.len(), "problem")), Sty::new(FG_OUTPUT));
        push(&mut h, &format!(" · {}", tools.join(", ")), dim);
        h
    };
    o.put(&[], &[], &head, None, None);
    if let Some(note) = &log.note {
        o.text(note, Sty::new(COL_WARN));
    }
    let shown = if expand { log.issues.len() } else { log.issues.len().min(SHOWN) };
    for i in &log.issues[..shown] {
        o.text("", dim);
        issue(o, i, expand);
    }
    if shown < log.issues.len() {
        o.text("", dim);
        let more = log.issues.len() - shown;
        o.text(&format!("… {}  (ctrl-o to expand, with their stacks)", n(more, "more problem")), dim.ital());
    } else if !expand && log.issues.iter().any(|i| i.stacks.iter().any(|s| !s.frames.is_empty())) {
        o.text("", dim);
        o.text("(ctrl-o for their stacks)", dim.ital());
    }
}

/// Its colour and mark: red ✗, or amber ! for a leak or undefined behaviour.
fn mark(i: &Issue) -> (&'static str, u32) {
    if i.milder() { ("!", COL_WARN) } else { ("✗", DEL_GUT) }
}

fn issue(o: &mut Out, i: &Issue, expand: bool) {
    let dim = Sty::new(COL_DIM);
    let (m, fg) = mark(i);
    // "✗ heap-use-after-free ×3 · ASan"
    let mut head = cells_of(&format!("{m} "), Sty::new(fg).bold());
    let body_at = head.len();
    push(&mut head, &sanitize(&i.kind), Sty::new(fg).bold());
    if i.count > 1 {
        push(&mut head, &format!(" ×{}", i.count), Sty::new(FG_ASSISTANT).bold());
    }
    if i.bytes > 0 {
        push(&mut head, &format!(" · {} bytes", i.bytes), Sty::new(FG_OUTPUT));
    }
    push(&mut head, &format!(" · {}", i.tool.short()), dim);
    let (first, body) = head.split_at(body_at);
    o.keep_first = true;
    o.put(first, &cells_of("  ", dim), body, None, None);
    o.keep_first = false;
    let sub = cells_of("  ", dim);
    // What more it said (a leak's is its bytes, said already).
    if !i.detail.is_empty() && !i.leak() && !(expand && i.stacks.first().is_some_and(|s| unaddressed_eq(&s.title, &i.detail))) {
        o.put(&sub, &cells_of("    ", dim), &cells_of(&sanitize(&i.detail), Sty::new(FG_OUTPUT)), None, None);
    }
    if !expand {
        // Where: its own code's first frame in each stack ("at", "freed", "allocated", …).
        let mut rows: Vec<(String, &Frame)> = Vec::new();
        if let Some(f) = i.at() {
            // (No place: only the program's function it was in is known.)
            rows.push((if f.file.is_none() && f.own { "in" } else { "at" }.into(), f));
        }
        // (Where threads were started can wait for Ctrl+O.)
        for s in i.stacks.iter().skip(1) {
            if let Some(f) = s.frames.iter().find(|f| f.own)
                && !label(&s.title).ends_with(" created")
            {
                rows.push((label(&s.title), f));
            }
        }
        // UBSan's place has no function: its stack's first frame of the program's names it.
        let ub_func = i.loc.as_ref().and_then(|_| i.stacks.first()).and_then(|s| s.frames.iter().find(|f| f.own)).map(|f| f.func.clone());
        let lw = rows.iter().map(|(l, _)| l.chars().count()).max().unwrap_or(0);
        let fw = rows.iter().map(|(_, f)| func_of(f, ub_func.as_deref()).chars().count() as i32).max().unwrap_or(0).min(FUNC_W) as usize;
        for (l, f) in rows {
            let mut pre = sub.clone();
            push(&mut pre, &format!("{l:<lw$}  "), dim);
            let func = func_of(f, ub_func.as_deref());
            let st = if f.own { Sty::new(HL_FN) } else { dim };
            push(&mut pre, &format!("{:<fw$}  ", sanitize(func)), st);
            let place = cells_of(&sanitize(&f.place().or_else(|| f.module.clone()).unwrap_or_default()), if f.own { Sty::new(FG_OUTPUT) } else { dim });
            row(o, &pre, &place);
        }
        return;
    }
    // Ctrl+O: UBSan's place, then every stack as it was, the runtime's frames dim.
    if let Some(l) = &i.loc {
        let mut row = sub.clone();
        push(&mut row, "at ", dim);
        push(&mut row, &sanitize(&l.place().unwrap_or_default()), Sty::new(FG_OUTPUT));
        o.put(&[], &[], &row, None, None);
    }
    for s in &i.stacks {
        if !s.title.is_empty() {
            o.put(&sub, &cells_of("    ", dim), &cells_of(&sanitize(&s.title), if s.frames.is_empty() { dim } else { Sty::new(FG_OUTPUT) }), None, None);
        }
        let fw = s.frames.iter().map(|f| f.func.chars().count() as i32).max().unwrap_or(0).min(FUNC_W) as usize;
        let nw = s.frames.len().to_string().len();
        for (k, f) in s.frames.iter().enumerate() {
            let mut pre = cells_of(&format!("    #{k:<nw$} "), dim);
            let st = if f.own { Sty::new(HL_FN) } else { dim };
            push(&mut pre, &format!("{:<fw$}  ", sanitize(&f.func)), st);
            let place = cells_of(&sanitize(&f.place().or_else(|| f.module.clone()).unwrap_or_default()), if f.own { Sty::new(FG_OUTPUT) } else { dim });
            row(o, &pre, &place);
        }
    }
}

/// A frame's row: what's before its place (label, function), then the place, wrapping (a long
/// path) under where it starts.
fn row(o: &mut Out, pre: &[Cell], place: &[Cell]) {
    let w = cells_width(pre).max(0);
    if o.avail(w) < 24 {
        // A name too long to leave its place a column: the two wrapped as one.
        let all: Vec<Cell> = pre.iter().chain(place).copied().collect();
        o.put(&[], &cells_of("      ", Sty::new(COL_DIM)), &all, None, None);
        return;
    }
    let cont = cells_of(&" ".repeat(w as usize), Sty::new(COL_DIM));
    o.keep_first = true;
    o.put(pre, &cont, place, None, None);
    o.keep_first = false;
}

/// A frame's function, or (UBSan's place) the one its stack names.
fn func_of<'a>(f: &'a Frame, or: Option<&'a str>) -> &'a str {
    if f.func.is_empty() { or.unwrap_or("") } else { &f.func }
}

/// Whether a stack's title says what the detail does (the detail is it, addresses taken out).
fn unaddressed_eq(title: &str, detail: &str) -> bool {
    let words: Vec<&str> = title.split(' ').collect();
    let mut kept = Vec::new();
    let mut k = 0;
    while k < words.len() {
        if words[k] == "at" && words.get(k + 1).is_some_and(|w| w.starts_with("0x")) {
            k += 2;
            continue;
        }
        kept.push(words[k]);
        k += 1;
    }
    kept.join(" ").trim_end_matches(':') == detail
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(log: &Log, expand: bool) -> Vec<String> {
        let mut o = Out::new(100);
        draw(&mut o, log, expand);
        o.lines.iter().map(|l| l.text().trim_end().to_string()).collect()
    }

    const LOG: &str = "==1==ERROR: AddressSanitizer: heap-use-after-free on address 0x7082432e0010 at pc 0x5 bp 0x7 sp 0x7
READ of size 4 at 0x7082432e0010 thread T0
    #0 0x580d7a5a9301 in use_after_free /src/bugs.c:8
    #1 0x580d7a5a9458 in main /src/bugs.c:14
    #2 0x7462444448b8 in __libc_start_main (/usr/lib/libc.so.6+0x278b8) (BuildId: 122f)

freed by thread T0 here:
    #0 0x74624476ae91  (/usr/lib/libasan.so.8+0x12ae91) (BuildId: b8a4)
    #1 0x580d7a5a92d2 in use_after_free /src/bugs.c:8

previously allocated by thread T0 here:
    #0 0x74624476c0c1 in malloc (/usr/lib/libasan.so.8+0x12c0c1) (BuildId: b8a4)
    #1 0x580d7a5a923d in make_node /src/bugs.c:7

SUMMARY: AddressSanitizer: heap-use-after-free /src/bugs.c:8 in use_after_free
bugs.c:9:39: runtime error: signed integer overflow: 2147483647 + 1 cannot be represented in type 'int'
    #0 0x6135738a5304 in overflow /src/bugs.c:9
";

    #[test]
    fn each_problem_says_what_where_and_how_often_and_ctrl_o_shows_its_stacks() {
        let mut log = crate::sanitizer::parse(&LOG.repeat(2));
        log.path = "~/asan.log".into();
        log.shorten(std::path::Path::new("/src"));
        let r = rows(&log, false);
        let all = r.join("\n");
        assert_eq!(r[0], "4 reports, 2 problems · ASan, UBSan", "{all}");
        assert!(r.contains(&"✗ heap-use-after-free ×2 · ASan".to_string()), "{all}");
        assert!(r.contains(&"  READ of size 4 thread T0".to_string()), "{all}");
        assert!(r.contains(&"  at         use_after_free  bugs.c:8".to_string()), "{all}");
        assert!(r.contains(&"  freed      use_after_free  bugs.c:8".to_string()), "{all}");
        assert!(r.contains(&"  allocated  make_node       bugs.c:7".to_string()), "{all}");
        assert!(r.contains(&"! signed integer overflow ×2 · UBSan".to_string()), "{all}");
        assert!(r.contains(&"  at  overflow  bugs.c:9:39".to_string()), "UBSan's column, its stack's function: {all}");
        assert!(r.last().unwrap().contains("ctrl-o"), "{all}");
        let x = rows(&log, true);
        let all = x.join("\n");
        assert!(x.contains(&"  READ of size 4 at 0x7082432e0010 thread T0".to_string()), "the stack's own title, not the detail again: {all}");
        assert!(!x.contains(&"  READ of size 4 thread T0".to_string()), "{all}");
        assert!(x.contains(&"    #0 use_after_free     bugs.c:8".to_string()), "{all}");
        assert!(x.contains(&"    #2 __libc_start_main  libc.so.6".to_string()), "{all}");
        assert!(x.contains(&"  freed by thread T0 here:".to_string()), "{all}");
        assert!(x.contains(&format!("    #0 {}  libasan.so.8", " ".repeat("use_after_free".len()))), "no symbol: a blank in the column: {all}");
    }

    #[test]
    fn past_six_problems_the_rest_wait_for_ctrl_o() {
        let one = |k: usize| format!("f.c:{k}:1: runtime error: shift exponent {k} is too large\n");
        let log = crate::sanitizer::parse(&(1..=9).map(one).collect::<String>());
        let r = rows(&log, false);
        assert_eq!(r.iter().filter(|l| l.starts_with("! ")).count(), 6);
        assert!(r.last().unwrap().starts_with("… 3 more problems"), "{r:?}");
        assert_eq!(rows(&log, true).iter().filter(|l| l.starts_with("! ")).count(), 9);
    }

    /// Crud-Code's own leaks under LeakSanitizer (nightly Rust, trimmed): one report.
    const RUST_LEAKS: &str = "==7==ERROR: LeakSanitizer: detected memory leaks

Direct leak of 192 byte(s) in 2 object(s) allocated from:
    #0 0x5e3d4fdb14d2 in calloc (/t/crud-code+0x7624d2) (BuildId: cbad)
    #1 0x7a263c28a620 in wl_display_read_events (/usr/lib/libwayland-client.so.0+0x8620) (BuildId: 811f)
    #2 0x5e3d50e600a9 in Wayland_VideoInit /home/u/crud/third_party/SDL/src/video/wayland/SDL_waylandvideo.c:1512:5

Indirect leak of 128 byte(s) in 1 object(s) allocated from:
    #0 0x5e3d4fdb12f4 in malloc (/t/crud-code+0x7622f4) (BuildId: cbad)
    #1 0x5e3d50f160c7 in <alloc::raw_vec::RawVecInner>::try_allocate_in (/t/crud-code+0x18c70c7) (BuildId: cbad)
    #2 0x5e3d50a454ca in <alloc::raw_vec::RawVecInner>::with_capacity_in /home/u/.rustup/toolchains/nightly/lib/rustlib/src/rust/library/alloc/src/raw_vec/mod.rs:453:15
    #3 0x5e3d500e8d4b in with_capacity_in<crud_code::chrome::Rect, alloc::alloc::Global> /home/u/.rustup/toolchains/nightly/lib/rustlib/src/rust/library/alloc/src/raw_vec/mod.rs:187:20
    #4 0x5e3d500e8d4b in <alloc::vec::Vec<crud_code::chrome::Rect> as alloc::vec::spec_from_iter_nested::SpecFromIterNested<crud_code::chrome::Rect, core::iter::adapters::map::Map<core::slice::iter::Iter<(crud_code::chrome::Rect, crud_code::chrome::Hit)>, <crud_code::chrome::Chrome>::controls::{closure#0}>>>::from_iter /home/u/.rustup/toolchains/nightly/lib/rustlib/src/rust/library/alloc/src/vec/spec_from_iter_nested.rs:52:33
    #5 0x5e3d5024a3ca in <fn() as core::ops::function::FnOnce<()>>::call_once /home/u/.rustup/toolchains/nightly/lib/rustlib/src/rust/library/core/src/ops/function.rs:250:5

Direct leak of 16 byte(s) in 1 object(s) allocated from:
    #0 0x5e3d4fdb12f4 in malloc (/t/crud-code+0x7622f4) (BuildId: cbad)
    #1 0x5e3d505a5174 in alloc /home/u/.rustup/toolchains/nightly/lib/rustlib/src/rust/library/alloc/src/alloc.rs:158:9
    #2 0x5e3d50514efb in crud_code::main /home/u/crud/src/main.rs:376:24
    #3 0x7a263bec18b8 in __libc_start_main (/usr/lib/libc.so.6+0x278b8) (BuildId: 122f)

SUMMARY: AddressSanitizer: 336 byte(s) leaked in 4 allocation(s).
";

    #[test]
    fn rust_leaks_in_generic_code_name_the_programs_function_and_long_places_keep_their_column() {
        let mut log = crate::sanitizer::parse(RUST_LEAKS);
        log.path = "~/leaks".into();
        log.shorten(std::path::Path::new("/home/u/crud"));
        assert_eq!((log.reports, log.issues.len()), (1, 3), "one report of three leaks");
        let r = rows(&log, false);
        let all = r.join("\n");
        assert_eq!(r[0], "1 report, 3 problems · LSan", "{all}");
        // A place that fits beside its function stays on its line.
        assert!(r.contains(&"  at  Wayland_VideoInit  third_party/SDL/src/video/wayland/SDL_waylandvideo.c:1512:5".to_string()), "{all}");
        // Allocated in Vec's code, for crud_code's Chrome::controls: that, with no place.
        assert!(r.contains(&"  in  crud_code::chrome::Chrome::controls".to_string()), "{all}");
        assert!(r.contains(&"  at  crud_code::main  src/main.rs:376:24".to_string()), "{all}");
        assert!(log.reply().contains("Indirect leak, 128 bytes, at crud_code::chrome::Chrome::controls"), "{}", log.reply());
        // Too long a place for the line: wrapped under where it starts.
        let mut o = Out::new(60);
        draw(&mut o, &log, false);
        let narrow: Vec<String> = o.lines.iter().map(|l| l.text().trim_end().to_string()).collect();
        let k = narrow.iter().position(|l| l.contains("Wayland_VideoInit")).unwrap();
        let col = narrow[k].find("third_party").unwrap();
        assert!(narrow[k + 1].len() > col && narrow[k + 1][..col].trim().is_empty(), "{}", narrow.join("\n"));
    }
}
