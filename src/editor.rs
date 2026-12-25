//! The input editor: crud-cli's (the C version, in the git history) on a Rust string. Readline-style keys, undo with coalescing, a kill buffer,
//! prompt history with the draft kept aside while browsing, Ctrl+R reverse search, and vim mode
//! (counts, d/c/y operators with motions, visual v/V, p/P, u, …).
//!
//! Input arrives the way SDL delivers it: plain typing as text (`insert`), chords and special
//! keys as `key`. So in vim normal mode each typed character is a command, and during a Ctrl+R
//! search typed text extends the query. Pastes (`paste`) are always literal.

use crate::keys::{Key, Mods};

/// What a key did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Edit {
    /// Not an editor key: the UI handles it (Esc to interrupt or clear, PgUp, …).
    Unhandled,
    /// The text changed (the UI refreshes autocomplete).
    Changed,
    /// Only the cursor, mode or search moved.
    Moved,
    /// Enter meaning "send" (plain Enter in insert mode, Enter in vim normal mode).
    Submit,
}

/// Undo keeps this many snapshots.
const UNDO_MAX: usize = 100;
/// History keeps this many prompts.
const HISTORY_MAX: usize = 1000;

struct Search {
    query: String,
    /// Index into the history of the current match.
    matched: Option<usize>,
}

pub struct Editor {
    text: String,
    /// Byte index, always on a char boundary.
    cursor: usize,
    /// Bumped on every change to `text` (tells Changed from Moved).
    rev: u64,

    history: Vec<String>,
    /// Where history browsing is; `history.len()` when not browsing.
    hist_pos: usize,
    /// The unsent text, kept while browsing history.
    draft: String,

    /// Snapshots (text, cursor) to undo back to.
    undo: Vec<(String, usize)>,
    /// The cursor where the next edit continues the current undo group.
    undo_at: Option<usize>,

    kill: String,
    /// The kill buffer holds whole lines (dd, yy, V…): p/P put it on its own line.
    kill_linewise: bool,

    /// Vim mode on (the /vim toggle).
    pub vim: bool,
    /// Vim: insert mode (else normal).
    vins: bool,
    /// Vim: the pending operator ('d', 'c', 'y', 'g').
    vop: Option<char>,
    /// Vim: the pending count (0: none).
    vcount: u32,
    /// Vim: visual mode, 'v' (characters) or 'V' (lines).
    visual: Option<char>,
    vanchor: usize,

    search: Option<Search>,
}

impl Default for Editor {
    fn default() -> Editor {
        Editor {
            text: String::new(),
            cursor: 0,
            rev: 0,
            history: Vec::new(),
            hist_pos: 0,
            draft: String::new(),
            undo: Vec::new(),
            undo_at: None,
            kill: String::new(),
            kill_linewise: false,
            vim: false,
            vins: true,
            vop: None,
            vcount: 0,
            visual: None,
            vanchor: 0,
            search: None,
        }
    }
}

impl Editor {
    pub fn new() -> Editor {
        Editor::default()
    }
    pub fn text(&self) -> &str {
        &self.text
    }
    /// Cursor as a byte index into `text()`, always on a char boundary.
    pub fn cursor(&self) -> usize {
        self.cursor
    }
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
    /// Replace the text; cursor to the end. Undoable.
    pub fn set(&mut self, s: &str) {
        if s == self.text {
            self.cursor = self.text.len();
            return;
        }
        self.undo_push();
        self.set_raw(s);
    }
    /// Empty the editor (Esc / Ctrl+C backing out of a draft). Undoable.
    pub fn clear(&mut self) {
        self.set("");
    }
    /// Turn vim mode on or off; it starts in insert mode either way.
    pub fn set_vim(&mut self, on: bool) {
        self.vim = on;
        self.vins = true;
        self.vop = None;
        self.vcount = 0;
        self.visual = None;
    }
    /// Seed the history (oldest first), e.g. from a previous run.
    pub fn load_history(&mut self, entries: Vec<String>) {
        self.history = entries;
        self.history.dedup();
        if self.history.len() > HISTORY_MAX {
            self.history.drain(..self.history.len() - HISTORY_MAX);
        }
        self.hist_pos = self.history.len();
    }

    /// Typed text. In vim normal mode each char is a command; during Ctrl+R it extends the query.
    pub fn insert(&mut self, s: &str) -> Edit {
        let rev = self.rev;
        if let Some(q) = self.search.as_mut() {
            q.query.push_str(s);
            self.search_from_newest();
            return Edit::Moved;
        }
        if self.vim && !self.vins {
            for c in s.chars() {
                // A command may switch to insert mode (i, a, o, cw …): the rest is typed.
                if self.vins {
                    self.ins(&normalize(&c.to_string()));
                } else {
                    self.vim_char(c);
                }
            }
        } else {
            self.ins(&normalize(s));
        }
        self.changed_since(rev)
    }
    /// Pasted text: always inserted literally, whatever the mode (a search accepts its match first).
    pub fn paste(&mut self, s: &str) -> Edit {
        let rev = self.rev;
        if self.search.is_some() {
            self.search_accept();
        }
        self.ins(&normalize(s));
        self.changed_since(rev)
    }
    /// Put the cursor at byte `at` (clamped, snapped to a char boundary): click-to-position.
    pub fn set_cursor(&mut self, at: usize) {
        self.cursor = self.snap(at);
    }
    /// Replace bytes [a, b) with `s`, cursor after it (autocomplete accepting a completion).
    pub fn replace_range(&mut self, a: usize, b: usize, s: &str) {
        let (a, b) = (self.snap(a), self.snap(b));
        let (a, b) = (a.min(b), a.max(b));
        self.undo_push();
        self.text.replace_range(a..b, s);
        self.cursor = a + s.len();
        self.undo_at = Some(self.cursor);
        self.rev += 1;
    }
    /// Take the text to send: recorded in history (not twice in a row), editor cleared.
    pub fn take_submit(&mut self) -> String {
        let t = std::mem::take(&mut self.text);
        self.cursor = 0;
        self.rev += 1;
        if !t.is_empty() && self.history.last() != Some(&t) {
            self.history.push(t.clone());
            if self.history.len() > HISTORY_MAX {
                self.history.remove(0);
            }
        }
        self.hist_pos = self.history.len();
        self.draft.clear();
        self.undo.clear();
        self.undo_at = None;
        self.search = None;
        self.vop = None;
        self.vcount = 0;
        self.visual = None;
        t
    }

    /// A key (the UI has already taken its own: modals, Ctrl+C/D/L/O/V, PgUp/PgDn, Shift+Tab, Tab
    /// and the autocomplete menu's keys while it's open).
    pub fn key(&mut self, k: Key, m: Mods) -> Edit {
        let rev = self.rev;
        match self.key_inner(k, m) {
            Edit::Submit => Edit::Submit,
            Edit::Unhandled => Edit::Unhandled,
            _ => self.changed_since(rev),
        }
    }

    /// Going through earlier messages (↑ ↓).
    pub fn browsing(&self) -> bool {
        self.hist_pos < self.history.len()
    }

    /// Sent messages, oldest first (for /rewind and Ctrl+R).
    pub fn history(&self) -> &[String] {
        &self.history
    }
    /// The vim mode's label for the footer ("INSERT", "NORMAL", "VISUAL", "VISUAL LINE"); None
    /// when vim is off.
    pub fn vim_mode(&self) -> Option<&'static str> {
        if !self.vim {
            return None;
        }
        Some(match (self.vins, self.visual) {
            (true, _) => "INSERT",
            (false, Some('V')) => "VISUAL LINE",
            (false, Some(_)) => "VISUAL",
            (false, None) => "NORMAL",
        })
    }
    /// Vim visual mode's selection, as a byte range [a, b).
    pub fn visual_range(&self) -> Option<(usize, usize)> {
        (self.vim && !self.vins && self.visual.is_some()).then(|| self.vrange())
    }
    /// Ctrl+R search in progress: (query, the history entry it currently matches).
    pub fn rsearch(&self) -> Option<(&str, Option<&str>)> {
        self.search.as_ref().map(|s| (s.query.as_str(), s.matched.map(|i| self.history[i].as_str())))
    }

    // ------------------------------------------------------------------------- keys ---

    fn key_inner(&mut self, k: Key, m: Mods) -> Edit {
        // Ctrl+R search: its own keys; anything else takes the match and carries on.
        if self.search.is_some() {
            match k {
                Key::Char('r') if m.ctrl => {
                    let from = match self.search.as_ref().and_then(|s| s.matched) {
                        Some(0) => None,
                        Some(i) => Some(i - 1),
                        None => self.history.len().checked_sub(1),
                    };
                    self.search_find(from);
                    return Edit::Moved;
                }
                Key::Enter => {
                    self.search_accept();
                    return Edit::Moved;
                }
                Key::Esc => {
                    self.search = None;
                    return Edit::Moved;
                }
                Key::Backspace => {
                    if let Some(s) = self.search.as_mut() {
                        s.query.pop();
                    }
                    self.search_from_newest();
                    return Edit::Moved;
                }
                _ => self.search_accept(),
            }
        }

        if self.vim && !self.vins {
            return self.vim_key(k, m);
        }
        if self.vim && k == Key::Esc && !m.ctrl && !m.alt {
            // Insert → normal; the cursor steps back onto the last character typed.
            self.vins = false;
            self.vop = None;
            self.vcount = 0;
            if self.cursor > self.line_start(self.cursor) {
                self.cursor = self.prev(self.cursor);
            }
            return Edit::Moved;
        }

        if m.ctrl
            && let Key::Char(c) = k
        {
            match c {
                'z' | '-' | '_' => self.undo_apply(),
                'a' => self.cursor = self.line_start(self.cursor),
                'e' => self.cursor = self.line_end(self.cursor),
                'b' => self.cursor = self.prev(self.cursor),
                'f' => self.cursor = self.next(self.cursor),
                'k' => self.kill_range(self.cursor, self.line_end(self.cursor)),
                'u' => self.kill_range(self.line_start(self.cursor), self.cursor),
                'w' => self.kill_range(self.word_left(self.cursor), self.cursor),
                'y' => self.yank(),
                'j' => self.ins("\n"),
                'p' => self.cursor_up(),
                'n' => self.cursor_down(),
                'r' => {
                    if !self.history.is_empty() {
                        self.search = Some(Search { query: String::new(), matched: None });
                        self.search_from_newest();
                    }
                }
                _ => return Edit::Unhandled,
            }
            return Edit::Moved;
        }
        if m.alt
            && let Key::Char(c) = k
        {
            match c {
                'b' => self.cursor = self.word_left(self.cursor),
                'f' => self.cursor = self.word_right(self.cursor),
                _ => return Edit::Unhandled,
            }
            return Edit::Moved;
        }

        match k {
            Key::Enter => {
                if self.cursor > 0 && self.text.as_bytes()[self.cursor - 1] == b'\\' {
                    // A trailing backslash continues the line.
                    self.backspace();
                    self.ins("\n");
                } else if m.shift || m.alt {
                    self.ins("\n");
                } else {
                    return Edit::Submit;
                }
            }
            Key::Backspace if m.ctrl || m.alt => self.kill_range(self.word_left(self.cursor), self.cursor),
            Key::Backspace => self.backspace(),
            Key::Del if m.ctrl || m.alt => self.kill_range(self.cursor, self.word_right(self.cursor)),
            Key::Del => self.delete(),
            Key::Left if m.ctrl || m.alt => self.cursor = self.word_left(self.cursor),
            Key::Right if m.ctrl || m.alt => self.cursor = self.word_right(self.cursor),
            Key::Left => self.cursor = self.prev(self.cursor),
            Key::Right => self.cursor = self.next(self.cursor),
            Key::Home => self.cursor = self.line_start(self.cursor),
            Key::End => self.cursor = self.line_end(self.cursor),
            Key::Up => self.cursor_up(),
            Key::Down => self.cursor_down(),
            _ => return Edit::Unhandled,
        }
        Edit::Moved
    }

    // ------------------------------------------------------------------------- vim ---

    /// Vim normal mode: special keys (typed characters go through `vim_char`).
    fn vim_key(&mut self, k: Key, m: Mods) -> Edit {
        self.vop = None;
        let n = self.take_count();
        match k {
            Key::Enter => return Edit::Submit,
            Key::Esc => self.visual = None,
            Key::Left | Key::Backspace => self.repeat(n, |e| e.cursor = e.prev(e.cursor)),
            Key::Right => self.repeat(n, |e| e.cursor = e.next(e.cursor)),
            Key::Up => self.repeat(n, Editor::cursor_up),
            Key::Down => self.repeat(n, Editor::cursor_down),
            Key::Home => self.cursor = self.line_start(self.cursor),
            Key::End => self.cursor = self.line_end(self.cursor),
            Key::Del => self.repeat(n, Editor::delete),
            Key::Insert => {
                self.vins = true;
                self.visual = None;
            }
            Key::Char('z' | '-' | '_') if m.ctrl => self.repeat(n, Editor::undo_apply),
            _ => return Edit::Unhandled,
        }
        Edit::Moved
    }

    fn take_count(&mut self) -> u32 {
        let n = self.vcount.max(1);
        self.vcount = 0;
        n
    }

    fn repeat(&mut self, n: u32, mut f: impl FnMut(&mut Editor)) {
        for _ in 0..n {
            f(self);
        }
    }

    /// One normal-mode command character.
    fn vim_char(&mut self, c: char) {
        let op = self.vop.take();
        // The count ("0" alone is a motion); a pending operator survives its digits (d2w).
        if let Some(d) = c.to_digit(10)
            && (d != 0 || self.vcount > 0)
        {
            self.vcount = (self.vcount * 10 + d).min(99_999);
            self.vop = op;
            return;
        }
        // An operator on the visual selection, then out of visual mode.
        if self.visual.is_some() && matches!(c, 'd' | 'x' | 'c' | 's' | 'y') {
            let linewise = self.visual == Some('V');
            let (a, b) = self.vrange();
            if c == 'y' {
                if b > a {
                    self.kill = self.text[a..b].to_string();
                }
                self.cursor = a;
            } else {
                self.cursor = a;
                self.kill_range(a, b);
                if c == 'c' || c == 's' {
                    self.vins = true;
                }
            }
            self.kill_linewise = linewise;
            self.visual = None;
            self.vcount = 0;
            return;
        }
        match op {
            Some('g') => {
                self.vcount = 0;
                if c == 'g' {
                    self.cursor = 0;
                }
                return;
            }
            Some(o @ ('d' | 'c')) => {
                let n = self.take_count();
                let change = o == 'c';
                match c {
                    'd' if o == 'd' => self.repeat(n, Editor::del_line),
                    'c' if o == 'c' => {
                        self.kill_range(self.line_start(self.cursor), self.line_end(self.cursor));
                        self.vins = true;
                    }
                    'w' | 'e' => {
                        self.repeat(n, |e| e.kill_range(e.cursor, e.word_right(e.cursor)));
                        self.vins = change;
                    }
                    'b' => {
                        self.repeat(n, |e| e.kill_range(e.word_left(e.cursor), e.cursor));
                        self.vins = change;
                    }
                    '$' => {
                        self.kill_range(self.cursor, self.line_end(self.cursor));
                        self.vins = change;
                    }
                    '0' => {
                        self.kill_range(self.line_start(self.cursor), self.cursor);
                        self.vins = change;
                    }
                    _ => {}
                }
                if self.vins {
                    self.visual = None;
                }
                return;
            }
            Some('y') => {
                let n = self.take_count();
                let (mut a, mut b, mut linewise) = (self.cursor, self.cursor, false);
                match c {
                    'y' => {
                        a = self.line_start(self.cursor);
                        b = self.lines_end(self.cursor, n);
                        linewise = true;
                    }
                    'w' | 'e' => {
                        for _ in 0..n {
                            b = self.word_right(b);
                        }
                    }
                    'b' => {
                        for _ in 0..n {
                            a = self.word_left(a);
                        }
                    }
                    '$' => b = self.line_end(self.cursor),
                    '0' => a = self.line_start(self.cursor),
                    _ => return,
                }
                if b > a {
                    self.kill = self.text[a..b].to_string();
                    self.kill_linewise = linewise;
                }
                self.cursor = a;
                return;
            }
            _ => {}
        }
        if matches!(c, 'd' | 'c' | 'y' | 'g') {
            // An operator: waits for its motion (the count carries over).
            self.vop = Some(c);
            return;
        }
        let n = self.take_count();
        let (ls, le) = (self.line_start(self.cursor), self.line_end(self.cursor));
        match c {
            'h' => self.repeat(n, |e| e.cursor = e.prev(e.cursor)),
            'l' => self.repeat(n, |e| e.cursor = e.next(e.cursor)),
            'j' => self.repeat(n, Editor::cursor_down),
            'k' => self.repeat(n, Editor::cursor_up),
            '0' | '^' => self.cursor = ls,
            '$' => self.cursor = le,
            'w' | 'e' => self.repeat(n, |e| e.cursor = e.word_right(e.cursor)),
            'b' => self.repeat(n, |e| e.cursor = e.word_left(e.cursor)),
            'G' => self.cursor = self.text.len(),
            'v' | 'V' => {
                self.visual = if self.visual == Some(c) { None } else { Some(c) };
                self.vanchor = self.cursor;
            }
            'u' => self.repeat(n, Editor::undo_apply),
            'p' => self.repeat(n, |e| e.vim_paste(false)),
            'P' => self.repeat(n, |e| e.vim_paste(true)),
            'Y' => {
                let (a, b) = (ls, self.lines_end(self.cursor, n));
                if b > a {
                    self.kill = self.text[a..b].to_string();
                    self.kill_linewise = true;
                }
            }
            'i' => self.vins = true,
            'a' => {
                self.cursor = self.next(self.cursor);
                self.vins = true;
            }
            'I' => {
                self.cursor = ls;
                self.vins = true;
            }
            'A' => {
                self.cursor = le;
                self.vins = true;
            }
            'o' => {
                self.cursor = le;
                self.ins("\n");
                self.vins = true;
            }
            'O' => {
                self.cursor = ls;
                self.ins("\n");
                self.cursor = ls;
                // What's typed next is the same undo step as the new line (vim's `u` undoes both).
                self.undo_at = Some(ls);
                self.vins = true;
            }
            'x' => self.repeat(n, Editor::delete),
            'D' => self.kill_range(self.cursor, le),
            'C' => {
                self.kill_range(self.cursor, le);
                self.vins = true;
            }
            _ => {}
        }
        if self.vins {
            self.visual = None;
        }
    }

    /// The end of `n` lines from the one at `i`, past their final newline (yy, Y, 3yy).
    fn lines_end(&self, i: usize, n: u32) -> usize {
        let mut b = i;
        for _ in 0..n {
            b = self.line_end(b);
            if b < self.text.len() && self.text.as_bytes()[b] == b'\n' {
                b += 1;
            }
        }
        b
    }

    /// dd: delete the cursor's line into the kill buffer (as a whole line).
    fn del_line(&mut self) {
        let (mut s, mut e) = (self.line_start(self.cursor), self.line_end(self.cursor));
        self.kill = format!("{}\n", &self.text[s..e]);
        self.kill_linewise = true;
        if e < self.text.len() && self.text.as_bytes()[e] == b'\n' {
            e += 1;
        } else if s > 0 && self.text.as_bytes()[s - 1] == b'\n' {
            s -= 1;
        }
        self.undo_mark();
        self.text.replace_range(s..e, "");
        self.cursor = s.min(self.text.len());
        self.undo_at = Some(self.cursor);
        self.rev += 1;
    }

    /// The visual selection: characters including the one under the cursor, or whole lines.
    fn vrange(&self) -> (usize, usize) {
        let (mut lo, mut hi) = (self.vanchor.min(self.cursor), self.vanchor.max(self.cursor));
        if self.visual == Some('V') {
            lo = self.line_start(lo);
            hi = self.line_end(hi);
            if hi < self.text.len() && self.text.as_bytes()[hi] == b'\n' {
                hi += 1;
            }
        } else {
            hi = self.next(hi);
        }
        (self.snap(lo), self.snap(hi))
    }

    /// p / P: a line-wise kill goes on its own line below / above; otherwise after / at the cursor.
    fn vim_paste(&mut self, before: bool) {
        if self.kill.is_empty() {
            return;
        }
        let kill = self.kill.clone();
        if self.kill_linewise {
            let content = kill.strip_suffix('\n').unwrap_or(&kill);
            if before {
                self.cursor = self.line_start(self.cursor);
                let at = self.cursor;
                self.ins(content);
                self.ins("\n");
                self.cursor = at;
            } else {
                self.cursor = self.line_end(self.cursor);
                self.ins("\n");
                let at = self.cursor;
                self.ins(content);
                self.cursor = at;
            }
        } else {
            if !before && self.cursor < self.text.len() {
                self.cursor = self.next(self.cursor);
            }
            self.ins(&kill);
        }
    }

    // --------------------------------------------------------------------- search ---

    fn search_from_newest(&mut self) {
        let from = self.history.len().checked_sub(1);
        self.search_find(from);
    }

    /// The newest history entry at or before `from` containing the query.
    fn search_find(&mut self, from: Option<usize>) {
        let Some(s) = self.search.as_mut() else { return };
        s.matched = from.and_then(|f| (0..=f.min(self.history.len().saturating_sub(1))).rev().find(|&i| self.history[i].contains(&s.query)));
    }

    /// End the search, taking its match into the editor.
    fn search_accept(&mut self) {
        if let Some(Search { matched: Some(i), .. }) = self.search.take() {
            let t = self.history[i].clone();
            self.set(&t);
        }
    }

    // -------------------------------------------------------------------- editing ---

    fn changed_since(&self, rev: u64) -> Edit {
        if self.rev != rev { Edit::Changed } else { Edit::Moved }
    }

    /// Replace the text without an undo step (history browsing), cursor to the end.
    fn set_raw(&mut self, s: &str) {
        self.text = s.to_string();
        self.cursor = self.text.len();
        self.undo_at = None;
        self.rev += 1;
    }

    fn ins(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        self.undo_mark();
        self.text.insert_str(self.cursor, s);
        self.cursor += s.len();
        self.undo_at = Some(self.cursor);
        self.rev += 1;
    }

    fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        self.undo_mark();
        let p = self.prev(self.cursor);
        self.text.replace_range(p..self.cursor, "");
        self.cursor = p;
        self.undo_at = Some(p);
        self.rev += 1;
    }

    fn delete(&mut self) {
        if self.cursor >= self.text.len() {
            return;
        }
        self.undo_mark();
        let nx = self.next(self.cursor);
        self.text.replace_range(self.cursor..nx, "");
        self.undo_at = Some(self.cursor);
        self.rev += 1;
    }

    /// Delete [a, b) into the kill buffer.
    fn kill_range(&mut self, a: usize, b: usize) {
        let (a, b) = (self.snap(a), self.snap(b.min(self.text.len())));
        if a >= b {
            return;
        }
        self.undo_mark();
        self.kill = self.text[a..b].to_string();
        self.kill_linewise = false;
        self.text.replace_range(a..b, "");
        let n = b - a;
        if self.cursor >= b {
            self.cursor -= n;
        } else if self.cursor > a {
            self.cursor = a;
        }
        self.undo_at = Some(self.cursor);
        self.rev += 1;
    }

    fn yank(&mut self) {
        let k = self.kill.clone();
        self.ins(&k);
    }

    // ----------------------------------------------------------------------- undo ---

    /// Snapshot before an edit, unless it continues the edit just made at the same spot.
    fn undo_mark(&mut self) {
        if self.undo_at != Some(self.cursor) {
            self.undo_push();
        }
    }

    fn undo_push(&mut self) {
        if self.undo.last().is_some_and(|(t, _)| *t == self.text) {
            return;
        }
        if self.undo.len() == UNDO_MAX {
            self.undo.remove(0);
        }
        self.undo.push((self.text.clone(), self.cursor));
    }

    /// Back to the text before the most recent edit group.
    fn undo_apply(&mut self) {
        while self.undo.last().is_some_and(|(t, _)| *t == self.text) {
            self.undo.pop();
        }
        let Some((t, c)) = self.undo.pop() else { return };
        self.text = t;
        self.cursor = self.snap(c);
        self.undo_at = None;
        self.rev += 1;
    }

    // -------------------------------------------------------------------- history ---

    fn hist_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        if self.hist_pos >= self.history.len() {
            self.hist_pos = self.history.len();
            self.draft = self.text.clone();
        }
        if self.hist_pos > 0 {
            self.hist_pos -= 1;
            let t = self.history[self.hist_pos].clone();
            self.set_raw(&t);
        }
    }

    fn hist_next(&mut self) {
        if self.hist_pos >= self.history.len() {
            return;
        }
        self.hist_pos += 1;
        let t = if self.hist_pos == self.history.len() { std::mem::take(&mut self.draft) } else { self.history[self.hist_pos].clone() };
        self.set_raw(&t);
    }

    /// Up a line (same column, in characters), or back through history from the first line.
    fn cursor_up(&mut self) {
        let ls = self.line_start(self.cursor);
        if ls == 0 {
            self.hist_prev();
            return;
        }
        let col = self.text[ls..self.cursor].chars().count();
        let pe = ls - 1;
        let ps = self.line_start(pe);
        self.cursor = self.advance(ps, col, pe);
    }

    /// Down a line, or forward through history from the last line.
    fn cursor_down(&mut self) {
        let le = self.line_end(self.cursor);
        if le == self.text.len() {
            self.hist_next();
            return;
        }
        let col = self.text[self.line_start(self.cursor)..self.cursor].chars().count();
        let ns = le + 1;
        let ne = self.line_end(ns);
        self.cursor = self.advance(ns, col, ne);
    }

    // ------------------------------------------------------------------ positions ---

    /// `n` characters on from `from`, stopping at `limit`.
    fn advance(&self, from: usize, n: usize, limit: usize) -> usize {
        self.text[from..limit].char_indices().nth(n).map_or(limit, |(i, _)| from + i)
    }

    fn prev(&self, i: usize) -> usize {
        self.text[..i].char_indices().next_back().map_or(0, |(p, _)| p)
    }

    fn next(&self, i: usize) -> usize {
        self.text[i..].chars().next().map_or(i, |c| i + c.len_utf8())
    }

    fn line_start(&self, i: usize) -> usize {
        self.text[..i].rfind('\n').map_or(0, |p| p + 1)
    }

    fn line_end(&self, i: usize) -> usize {
        self.text[i..].find('\n').map_or(self.text.len(), |p| i + p)
    }

    /// Back over spaces and newlines, then over the word.
    fn word_left(&self, mut i: usize) -> usize {
        let b = self.text.as_bytes();
        while i > 0 && (b[i - 1] == b' ' || b[i - 1] == b'\n') {
            i -= 1;
        }
        while i > 0 && b[i - 1] != b' ' && b[i - 1] != b'\n' {
            i -= 1;
        }
        i
    }

    /// Over spaces and newlines, then to the end of the word.
    fn word_right(&self, mut i: usize) -> usize {
        let b = self.text.as_bytes();
        while i < b.len() && (b[i] == b' ' || b[i] == b'\n') {
            i += 1;
        }
        while i < b.len() && b[i] != b' ' && b[i] != b'\n' {
            i += 1;
        }
        i
    }

    /// Clamp to the text and back onto a char boundary.
    fn snap(&self, at: usize) -> usize {
        let mut at = at.min(self.text.len());
        while !self.text.is_char_boundary(at) {
            at -= 1;
        }
        at
    }
}

/// Line endings as the editor keeps them.
fn normalize(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const NO: Mods = Mods { ctrl: false, shift: false, alt: false, sup: false };
    const CTRL: Mods = Mods { ctrl: true, shift: false, alt: false, sup: false };
    const ALT: Mods = Mods { ctrl: false, shift: false, alt: true, sup: false };
    const SHIFT: Mods = Mods { ctrl: false, shift: true, alt: false, sup: false };

    fn ed(text: &str) -> Editor {
        let mut e = Editor::new();
        e.insert(text);
        e
    }

    fn vim(text: &str, cursor: usize) -> Editor {
        let mut e = Editor::new();
        e.set_vim(true);
        e.paste(text);
        e.set_cursor(cursor);
        e.key(Key::Esc, NO);
        e.set_cursor(cursor);
        e
    }

    fn ctrl(e: &mut Editor, c: char) -> Edit {
        e.key(Key::Char(c), CTRL)
    }

    /// Cursor position as the text with a `|` in it.
    fn at(e: &Editor) -> String {
        format!("{}|{}", &e.text()[..e.cursor()], &e.text()[e.cursor()..])
    }

    #[test]
    fn moves_and_deletes_by_whole_characters() {
        let mut e = ed("aé😀b");
        e.key(Key::Left, NO);
        e.key(Key::Left, NO);
        assert_eq!(at(&e), "aé|😀b");
        e.key(Key::Del, NO);
        assert_eq!(at(&e), "aé|b");
        e.key(Key::Backspace, NO);
        assert_eq!(at(&e), "a|b");
        e.set_cursor(2); // inside nothing: "ab" has no multi-byte left, so clamp only
        e.set("😀x");
        e.set_cursor(2); // inside the emoji: snaps back to its start
        assert_eq!(e.cursor(), 0);
        e.replace_range(1, 3, "/"); // both ends inside the emoji
        assert_eq!(e.text(), "/😀x");
    }

    #[test]
    fn key_results_say_what_happened() {
        let mut e = Editor::new();
        assert_eq!(e.insert("hi"), Edit::Changed);
        assert_eq!(e.key(Key::Left, NO), Edit::Moved);
        assert_eq!(e.key(Key::Enter, NO), Edit::Submit);
        assert_eq!(e.key(Key::Enter, SHIFT), Edit::Changed);
        assert_eq!(e.key(Key::Esc, NO), Edit::Unhandled);
        assert_eq!(e.key(Key::PgUp, NO), Edit::Unhandled);
        assert_eq!(e.key(Key::Tab, NO), Edit::Unhandled);
        assert_eq!(ctrl(&mut e, 'c'), Edit::Unhandled);
        assert_eq!(ctrl(&mut e, 'o'), Edit::Unhandled);
        assert_eq!(e.key(Key::F(2), NO), Edit::Unhandled);
    }

    #[test]
    fn enter_variants() {
        let mut e = ed("one\\");
        assert_eq!(e.key(Key::Enter, NO), Edit::Changed);
        assert_eq!(e.text(), "one\n");
        e.insert("two");
        e.key(Key::Enter, ALT);
        assert_eq!(e.text(), "one\ntwo\n");
        ctrl(&mut e, 'j');
        assert_eq!(e.text(), "one\ntwo\n\n");
        assert_eq!(e.key(Key::Enter, NO), Edit::Submit);
    }

    #[test]
    fn typing_at_one_spot_undoes_as_one_step() {
        let mut e = Editor::new();
        for c in ["h", "e", "l", "l", "o"] {
            e.insert(c);
        }
        e.key(Key::Backspace, NO); // continues the group
        e.key(Key::Home, NO);
        e.insert(">"); // elsewhere: a new group
        assert_eq!(e.text(), ">hell");
        ctrl(&mut e, 'z');
        assert_eq!(e.text(), "hell");
        ctrl(&mut e, '-');
        assert_eq!(e.text(), "");
        assert_eq!(ctrl(&mut e, '_'), Edit::Moved, "nothing left to undo");
    }

    #[test]
    fn clearing_a_draft_can_be_undone() {
        let mut e = ed("keep me");
        e.clear();
        assert!(e.is_empty());
        ctrl(&mut e, 'z');
        assert_eq!(e.text(), "keep me");
    }

    #[test]
    fn kill_and_yank() {
        let mut e = ed("alpha beta gamma");
        ctrl(&mut e, 'w');
        assert_eq!(e.text(), "alpha beta ");
        ctrl(&mut e, 'y');
        ctrl(&mut e, 'y');
        assert_eq!(e.text(), "alpha beta gammagamma");
        ctrl(&mut e, 'a');
        e.key(Key::Char('f'), ALT);
        assert_eq!(at(&e), "alpha| beta gammagamma");
        ctrl(&mut e, 'k');
        assert_eq!(e.text(), "alpha");
        ctrl(&mut e, 'u');
        assert_eq!(e.text(), "");
        ctrl(&mut e, 'y');
        assert_eq!(e.text(), "alpha");
        e.key(Key::Backspace, CTRL);
        assert_eq!(e.text(), "");
    }

    #[test]
    fn up_and_down_keep_the_column_across_lines() {
        let mut e = ed("abcdef\nxy\nlonger line");
        e.key(Key::Up, NO);
        assert_eq!(at(&e), "abcdef\nxy|\nlonger line", "clamped to the shorter line");
        e.key(Key::Up, NO);
        assert_eq!(at(&e), "ab|cdef\nxy\nlonger line");
        e.key(Key::Down, NO);
        e.key(Key::Down, NO);
        assert_eq!(at(&e), "abcdef\nxy\nlo|nger line");
        let mut w = ed("日本語\nab");
        w.key(Key::Up, NO);
        assert_eq!(at(&w), "日本|語\nab", "columns count characters, never split one");
    }

    #[test]
    fn history_browses_and_brings_the_draft_back() {
        let mut e = Editor::new();
        for m in ["first", "second", "second"] {
            e.insert(m);
            assert_eq!(e.take_submit(), m);
        }
        assert_eq!(e.history(), ["first", "second"], "not twice in a row");
        e.insert("draft");
        e.key(Key::Up, NO);
        assert_eq!(e.text(), "second");
        ctrl(&mut e, 'p');
        assert_eq!(e.text(), "first");
        e.key(Key::Up, NO);
        assert_eq!(e.text(), "first", "stops at the oldest");
        e.key(Key::Down, NO);
        assert_eq!(e.text(), "second");
        ctrl(&mut e, 'n');
        assert_eq!(e.text(), "draft");
        e.key(Key::Down, NO);
        assert_eq!(e.text(), "draft");
        let mut l = Editor::new();
        l.load_history(vec!["a".into(), "b".into()]);
        l.key(Key::Up, NO);
        assert_eq!(l.text(), "b");
    }

    #[test]
    fn reverse_search_cycles_and_accepts() {
        let mut e = Editor::new();
        e.load_history(vec!["git status".into(), "cargo test".into(), "git push".into(), "ls".into()]);
        ctrl(&mut e, 'r');
        assert_eq!(e.rsearch(), Some(("", Some("ls"))));
        assert_eq!(e.insert("git"), Edit::Moved, "typing goes to the query");
        assert_eq!(e.rsearch(), Some(("git", Some("git push"))));
        assert!(e.is_empty());
        ctrl(&mut e, 'r');
        assert_eq!(e.rsearch(), Some(("git", Some("git status"))));
        ctrl(&mut e, 'r');
        assert_eq!(e.rsearch(), Some(("git", None)), "past the oldest");
        e.key(Key::Backspace, NO);
        assert_eq!(e.rsearch(), Some(("gi", Some("git push"))));
        assert_eq!(e.key(Key::Enter, NO), Edit::Changed, "Enter takes the match, doesn't send");
        assert_eq!(e.text(), "git push");
        assert!(e.rsearch().is_none());

        // Any other key takes the match and then does its own thing.
        e.clear();
        ctrl(&mut e, 'r');
        e.insert("cargo");
        e.key(Key::Left, NO);
        assert_eq!(at(&e), "cargo tes|t");
        // Esc cancels without touching the text.
        ctrl(&mut e, 'r');
        e.insert("ls");
        e.key(Key::Esc, NO);
        assert_eq!(e.text(), "cargo test");
        // A paste ends the search first.
        ctrl(&mut e, 'r');
        e.insert("status");
        e.paste("!");
        assert_eq!(e.text(), "git status!");
    }

    #[test]
    fn vim_insert_escape_and_submit_from_normal() {
        let mut e = Editor::new();
        e.set_vim(true);
        assert_eq!(e.vim_mode(), Some("INSERT"));
        e.insert("hello");
        e.key(Key::Esc, NO);
        assert_eq!(e.vim_mode(), Some("NORMAL"));
        assert_eq!(at(&e), "hell|o", "Esc steps back onto the last character");
        assert_eq!(e.insert("x"), Edit::Changed, "typed chars are commands");
        assert_eq!(e.text(), "hell");
        assert_eq!(e.key(Key::Enter, NO), Edit::Submit);
        assert_eq!(e.key(Key::Esc, NO), Edit::Moved, "normal mode keeps Esc");
        e.paste(" pasted");
        assert!(e.text().contains("pasted"), "pastes are literal in normal mode");
        assert_eq!(e.vim_mode(), Some("NORMAL"));
    }

    #[test]
    fn vim_counts_motions_and_operators() {
        let mut e = vim("a\nb\nc\nd\ne", 0);
        e.insert("3dd");
        assert_eq!(e.text(), "d\ne");
        let mut j = vim("1\n2\n3\n4\n5\n6\n7", 0);
        j.insert("5j");
        assert_eq!(at(&j), "1\n2\n3\n4\n5\n|6\n7");
        let mut w = vim("one two three four", 0);
        w.insert("d2w");
        assert_eq!(w.text(), " three four");
        let mut g = vim("x\ny\nz", 4);
        g.insert("gg");
        assert_eq!(g.cursor(), 0);
        g.insert("G");
        assert_eq!(g.cursor(), g.text().len());
        let mut d = vim("keep this", 5);
        d.insert("D");
        assert_eq!(d.text(), "keep ");
        let mut x = vim("abcdef", 1);
        x.insert("3x");
        assert_eq!(x.text(), "aef");
        let mut c = vim("abc def", 4);
        c.insert("C");
        assert_eq!((c.text(), c.vim_mode()), ("abc ", Some("INSERT")));
    }

    #[test]
    fn vim_dd_then_p_puts_the_line_below() {
        let mut e = vim("one\ntwo\nthree", 0);
        e.insert("dd");
        assert_eq!(e.text(), "two\nthree");
        e.insert("p");
        assert_eq!(e.text(), "two\none\nthree");
        assert_eq!(at(&e), "two\n|one\nthree");
        let mut last = vim("one\ntwo", 5);
        last.insert("dd");
        assert_eq!(last.text(), "one", "the last line takes its leading newline");
        last.insert("P");
        assert_eq!(last.text(), "two\none");
    }

    #[test]
    fn vim_yy_and_paste_above() {
        let mut e = vim("one\ntwo", 5);
        e.insert("yy");
        assert_eq!(e.text(), "one\ntwo", "yank leaves the text");
        e.insert("P");
        assert_eq!(e.text(), "one\ntwo\ntwo");
        let mut y = vim("a\nb", 0);
        y.insert("Yp");
        assert_eq!(y.text(), "a\na\nb");
        let mut w = vim("foo bar", 0);
        w.insert("ywP");
        assert_eq!(w.text(), "foofoo bar", "a charwise yank pastes at the cursor");
    }

    #[test]
    fn vim_visual_modes() {
        let mut v = vim("hello world", 0);
        v.insert("v");
        assert_eq!(v.vim_mode(), Some("VISUAL"));
        v.insert("4l");
        assert_eq!(v.visual_range(), Some((0, 5)));
        v.insert("d");
        assert_eq!(v.text(), " world");
        assert_eq!(v.vim_mode(), Some("NORMAL"));
        v.insert("$p");
        assert_eq!(v.text(), " worldhello");

        let mut l = vim("a\nb\nc", 2);
        l.insert("Vj");
        assert_eq!(l.vim_mode(), Some("VISUAL LINE"));
        l.insert("y");
        assert_eq!(l.text(), "a\nb\nc");
        l.insert("Gp");
        assert_eq!(l.text(), "a\nb\nc\nb\nc");

        let mut c = vim("abc", 0);
        c.insert("vlc");
        assert_eq!((c.text(), c.vim_mode()), ("c", Some("INSERT")));
        c.insert("X");
        assert_eq!(c.text(), "Xc");
    }

    #[test]
    fn vim_change_enters_insert() {
        let mut w = vim("old word", 0);
        w.insert("cw");
        assert_eq!(w.vim_mode(), Some("INSERT"));
        w.insert("new");
        assert_eq!(w.text(), "new word");
        let mut l = vim("x\nreplace me\ny", 3);
        l.insert("cc");
        assert_eq!(l.text(), "x\n\ny");
        l.insert("ok");
        assert_eq!(l.text(), "x\nok\ny");
        // A command that enters insert mode types the rest of the same text.
        let mut i = vim("", 0);
        i.insert("ihi");
        assert_eq!(i.text(), "hi");
    }

    #[test]
    fn vim_open_lines_and_undo() {
        let mut e = vim("one\ntwo", 0);
        e.insert("o");
        e.insert("mid");
        assert_eq!(e.text(), "one\nmid\ntwo");
        e.key(Key::Esc, NO);
        e.insert("gg");
        e.insert("O");
        e.insert("top");
        assert_eq!(e.text(), "top\none\nmid\ntwo");
        e.key(Key::Esc, NO);
        e.insert("u");
        assert_eq!(e.text(), "one\nmid\ntwo");
        e.insert("u");
        assert_eq!(e.text(), "one\ntwo");
    }

    #[test]
    fn vim_append_and_line_ends() {
        let mut e = vim("mid", 1);
        e.insert("A");
        e.insert("!");
        e.key(Key::Esc, NO);
        e.insert("I");
        e.insert("<");
        assert_eq!(e.text(), "<mid!");
        e.key(Key::Esc, NO);
        e.insert("$a");
        e.insert(">");
        assert_eq!(e.text(), "<mid!>");
    }

    #[test]
    fn vim_off_types_normally_and_turning_it_on_starts_in_insert() {
        let mut e = Editor::new();
        e.insert("dd");
        assert_eq!(e.text(), "dd");
        assert_eq!(e.vim_mode(), None);
        e.set_vim(true);
        e.key(Key::Esc, NO);
        e.set_vim(false);
        e.set_vim(true);
        assert_eq!(e.vim_mode(), Some("INSERT"));
    }

    #[test]
    fn submit_resets_the_prompt() {
        let mut e = ed("hello");
        e.key(Key::Up, NO);
        assert_eq!(e.take_submit(), "hello");
        assert!(e.is_empty());
        ctrl(&mut e, 'z');
        assert!(e.is_empty(), "a sent prompt isn't undone back");
        e.insert("a\r\nb");
        assert_eq!(e.text(), "a\nb", "CRLF normalized");
    }
}
