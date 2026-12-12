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
            rows.push(("at".into(), f));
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
            let mut row = sub.clone();
            push(&mut row, &format!("{l:<lw$}  "), dim);
            let func = func_of(f, ub_func.as_deref());
            let st = if f.own { Sty::new(HL_FN) } else { dim };
            push(&mut row, &format!("{func:<fw$}  "), st);
            push(&mut row, &sanitize(&f.place().or_else(|| f.module.clone()).unwrap_or_default()), if f.own { Sty::new(FG_OUTPUT) } else { dim });
            o.put(&[], &cells_of(&" ".repeat(lw + fw + 6), dim), &row, None, None);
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
            let mut row = cells_of(&format!("    #{k:<nw$} "), dim);
            let st = if f.own { Sty::new(HL_FN) } else { dim };
            push(&mut row, &format!("{:<fw$}  ", sanitize(&f.func)), st);
            push(&mut row, &sanitize(&f.place().or_else(|| f.module.clone()).unwrap_or_default()), if f.own { Sty::new(FG_OUTPUT) } else { dim });
            o.put(&[], &cells_of(&" ".repeat(nw + 6 + fw + 2), dim), &row, None, None);
        }
    }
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
}
