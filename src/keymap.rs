//! Every key, on one sheet: F1 (or Ctrl+/) shows it as a page of its own from anywhere, with the
//! part for where you are first. Typing (into a search box in the title bar) narrows it to the rows
//! that have all the words.

use crate::desk::{BIG, BODY, Desk, Rect, SMALL, TITLE, hue};
use crate::keys::{Key, Mods};
use crate::scroll::BarId;
use crate::ui::Mouse;

/// Where the window is: its part of the sheet comes first.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Place {
    Tab,
    Sessions,
    Browse,
    Settings,
    File,
    /// The git page.
    Git,
    /// A picture shown whole.
    Picture,
    /// The sidebar, with the keyboard in it.
    Sidebar,
}

/// A row: the keys that do it (any of them), and what it does.
type Row = (&'static [&'static str], &'static str);

pub struct Section {
    /// Its colour (soft, one of the app's), so sections side by side are told apart.
    pub hue: u32,
    pub title: &'static str,
    pub rows: &'static [Row],
}

static WRITING: Section = Section {
    hue: hue::BLUE,
    title: "Writing a message",
    rows: &[
        (&["Enter"], "send it"),
        (&["Shift+Enter", "Alt+Enter", "Ctrl+J"], "a new line (or end the line with \\ and press Enter)"),
        (&["↑ ↓", "Ctrl+P", "Ctrl+N"], "earlier messages, from the first or last line"),
        (&["Ctrl+R"], "search the messages you sent"),
        (&["↓"], "on an empty prompt, with agents at work: to their rows (Enter shows one's chat, Esc there comes back)"),
        (&["Tab"], "complete a command or a file name from the list"),
        (&["/"], "commands, at the start (/help lists them)"),
        (&["@"], "a file, for Claude to read"),
        (&["!"], "at the start: run a shell command"),
        (&["#"], "at the start: a note for ./CLAUDE.md"),
        (&["Shift+Tab"], "permission mode: default, accept edits, plan"),
        (&["Alt+P"], "the model"),
        (&["Alt+O"], "fast mode on or off (where the engine has /fast)"),
        (&["Ctrl+G", "Ctrl+X Ctrl+E"], "write it in your own editor ($VISUAL or $EDITOR)"),
        (&["Ctrl+S"], "put it aside (stash); on an empty prompt, bring it back"),
        (&["Ctrl+V"], "paste an image, or text"),
        (&["Ctrl+Shift+V"], "paste as text"),
        (&["Ctrl+Z"], "undo"),
        (&["Home", "End", "Ctrl+A", "Ctrl+E"], "start or end of the line"),
        (&["Ctrl+← →", "Alt+B", "Alt+F"], "a word left or right"),
        (&["Ctrl+W", "Ctrl+Backspace"], "delete the word before the cursor"),
        (&["Ctrl+Del"], "delete the word after it"),
        (&["Ctrl+K", "Ctrl+U"], "delete to the end, or to the start, of the line"),
        (&["Ctrl+Y"], "put back what was deleted"),
        (&["Esc"], "clear what's typed (↑ brings it back)"),
        (&["Esc Esc"], "on an empty prompt: back to an earlier message (/rewind)"),
        (&["/vim"], "vim keys for the prompt (Esc for normal mode)"),
    ],
};

static WORKING: Section = Section {
    hue: hue::PINK,
    title: "While Claude works",
    rows: &[
        (&["Enter"], "tell Claude now: it reads it at its next step"),
        (&["Ctrl+Enter", "Ctrl+X Ctrl+S"], "send now: what Claude's writing stops, and what you sent goes right away"),
        (&["Ctrl+X Ctrl+K"], "stop the background agents (press it twice)"),
        (&["↑"], "on an empty prompt: take back what you sent, before Claude reads it"),
        (&["Esc", "Ctrl+C"], "stop the turn"),
        (&["Ctrl+B"], "move a running command to the background (/tasks lists them), or stop waiting on a handoff (its answer comes as a message)"),
        (&["Esc"], "waiting for the plan's limit to reset: don't carry on by itself"),
    ],
};

static READING: Section = Section {
    hue: hue::TEAL,
    title: "Reading the conversation",
    rows: &[
        (&["PgUp", "PgDn"], "scroll"),
        (&["Ctrl+Home", "Ctrl+End"], "the top of the conversation, back to the latest"),
        (&["Ctrl+O"], "show or fold all tool output"),
        (&["Ctrl+F"], "find in the conversation"),
        (&["Enter", "↑"], "finding: the match before"),
        (&["Shift+Enter", "↓"], "finding: the match after"),
        (&["Ctrl+C", "Ctrl+Shift+C"], "copy what's selected"),
        (&["Ctrl+C"], "with nothing to copy, stop or clear: quit (asks first)"),
        (&["Ctrl+D"], "on an empty prompt: close the tab"),
    ],
};

static LISTS: Section = Section {
    hue: hue::SAND,
    title: "Questions and lists",
    rows: &[
        (&["↑ ↓", "Tab"], "choose"),
        (&["Enter"], "answer, or open what's chosen"),
        (&["Esc"], "close, or answer no"),
        (&["1…9"], "in a list: pick that one"),
        (&["← →", "Shift+Tab"], "Claude's questions: between the questions"),
        (&["F"], "in /resume: open a copy, the original left as it was"),
        (&["Space", "Del"], "in /mcp: turn a server on or off"),
        (&["Del"], "in /tasks, or on an agent's row under the prompt: stop it"),
    ],
};

static TABS: Section = Section {
    hue: hue::VIOLET,
    title: "Tabs and the window",
    rows: &[
        (&["F1", "Ctrl+/"], "these keys, from anywhere"),
        (&["Ctrl+T"], "a new tab: pick its folder (Enter: this tab's again)"),
        (&["Ctrl+Shift+T"], "this folder on the other account"),
        (&["Ctrl+Shift+N"], "a scratch chat, not kept unless you /keep it"),
        (&["Ctrl+Tab", "Ctrl+PgDn"], "the next tab"),
        (&["Ctrl+Shift+Tab", "Ctrl+PgUp"], "the tab before"),
        (&["Alt+1…9"], "that tab"),
        (&["Ctrl+Shift+PgUp", "Ctrl+Shift+PgDn"], "move this tab left or right"),
        (&["Ctrl+Shift+W"], "close this tab (it asks first: Enter or Ctrl+Shift+W again closes it, Esc doesn't)"),
        (&["Ctrl+Shift+B", "☰"], "the sidebar: every tab, and what else is running here (the key goes to it; again: hides it)"),
        (&["Ctrl+Shift+R"], "restart this tab's engine"),
        (&["Ctrl+,"], "settings (again: back)"),
        (&["Ctrl+Q"], "quit"),
    ],
};

static TERMINALS: Section = Section {
    hue: hue::TEAL,
    title: "Terminals",
    rows: &[
        (&["Ctrl+`", "The title bar's >_"], "your own terminals, in your home folder (none: one starts); again: back"),
        (&["Ctrl+Shift+`", "A tab's >_"], "the tab's terminals (none: one starts in its folder, as its account, sandboxed as its engine is); lit while one is open; again: back"),
        (&["Ctrl+Shift+T", "+"], "another terminal for the tab"),
        (&["Ctrl+Shift+W"], "close it, once asked (its shell ending does too)"),
        (&["Ctrl+Tab", "Ctrl+Shift+Tab"], "the tab's next terminal, the one before"),
        (&["Ctrl+Shift+C", "Ctrl+Shift+V"], "copy what's selected, paste"),
        (&["Shift+PgUp", "Shift+PgDn"], "scroll back through what it printed"),
        (&["Ctrl+Shift+Q"], "quit (Ctrl+Q, F1 and the other keys are the shell's there)"),
    ],
};

static MOUSE: Section = Section {
    hue: hue::ORCHID,
    title: "The mouse",
    rows: &[
        (&["Drag a tab"], "move it along the bar (to an end: the others scroll), or up and down the sidebar"),
        (&["A tab's dot", "Middle-click a tab"], "close it, once asked (in the sidebar too): under the pointer the dot is its ×"),
        (&["Wheel over the tabs", "‹ ›"], "more tabs than fit: scroll them (‹ › count those out of sight)"),
        (&["Drag the sidebar's edge"], "wider or narrower"),
        (&["Drag", "Double-click"], "select text (it's also put in the middle-click paste)"),
        (&["Middle-click"], "paste what's selected anywhere"),
        (&["Click"], "a link: open it · \"+N lines\": all of it · a tool's name: fold it"),
        (&["Click copy"], "on a code block: copy it"),
        (&["Click >_"], "on a shell block: put the command at the prompt of the tab's terminal (not run: Enter is yours)"),
        (&["Click a picture"], "see it whole (a Read of an image, a screenshot, one you attached)"),
        (&["Click a file shown"], "a folder: go in · a picture: see it whole · any other: open it in its usual app"),
        (&["Click the path bar", "‹ ›", "Shift+wheel"], "files shown: another folder · along the files"),
        (&["Double-click"], "a row of a list: open it"),
        (&["Drop files"], "on a tab: into the message · a folder on Sessions: open it"),
    ],
};

static PICTURE: Section = Section {
    hue: hue::SKY,
    title: "A picture, whole",
    rows: &[(&["← →", "Wheel"], "the conversation's other pictures"), (&["Home", "End"], "its first or last"), (&["Esc", "Enter", "Q"], "back to the conversation")],
};

static SIDEBAR: Section = Section {
    hue: hue::GREEN,
    title: "The sidebar",
    rows: &[
        (&["↑ ↓", "Home End", "PgUp PgDn"], "choose a tab, or what's running here"),
        (&["Enter"], "go to it (a running session: open a copy in a new tab)"),
        (&["Del"], "close the tab chosen (it asks first: Del or Enter again closes it)"),
        (&["Alt+↑ ↓"], "move the tab chosen up or down"),
        (&["Esc"], "back to the conversation (the sidebar stays)"),
        (&["Ctrl+Shift+B"], "hide it"),
    ],
};

static SESSIONS: Section = Section {
    hue: hue::MINT,
    title: "Sessions page",
    rows: &[
        (&["Ctrl+Tab"], "the next view: Sessions (unless it's off: Settings › Behaviour), Folders, Running, Search"),
        (&["Type"], "find a folder (or a path: ~/…), a session by name or folder, or words said in one"),
        (&["Enter"], "open it"),
        (&["Tab", "Shift+Tab"], "Folders: which account"),
        (&["→"], "complete a typed path"),
        (&["Ctrl+O"], "browse for a folder"),
        (&["Ctrl+N"], "a scratch chat"),
        (&["↑ ↓", "PgUp", "PgDn"], "move"),
        (&["Ctrl+Home", "Ctrl+End"], "the first or last"),
        (&["Ctrl+W", "Ctrl+Backspace"], "delete a word of what's typed"),
        (&["Ctrl+U"], "clear what's typed"),
        (&["Ctrl+R", "F5"], "Sessions and Running: look again"),
        (&["Esc"], "clear what's typed, then back to the tab"),
    ],
};

static BROWSE: Section = Section {
    hue: hue::PINK,
    title: "Browsing for a folder",
    rows: &[
        (&["↑ ↓", "PgUp", "PgDn", "Home", "End"], "move"),
        (&["→"], "into the folder"),
        (&["←", "Backspace"], "up a folder"),
        (&["Enter"], "open a tab here"),
        (&["Type"], "narrow the list"),
        (&["Ctrl+H"], "show hidden folders"),
        (&["Tab"], "which account"),
        (&["Esc"], "clear what's typed, then close"),
    ],
};

static SETTINGS: Section = Section {
    hue: hue::BLUE,
    title: "Settings",
    rows: &[
        (&["Ctrl+Tab", "Ctrl+PgDn"], "the next section"),
        (&["Ctrl+Shift+Tab", "Ctrl+PgUp"], "the section before"),
        (&["Alt+1…9"], "that section"),
        (&["↑ ↓"], "a row up or down"),
        (&["Tab", "Shift+Tab"], "the next or last control"),
        (&["← →"], "choose, step or adjust (← at the first: the sections)"),
        (&["Enter"], "switch, press or open"),
        (&["Del"], "back to the default, or remove a listed folder"),
        (&["Esc"], "close"),
    ],
};

static FILE: Section = Section {
    hue: hue::SAND,
    title: "Editing a file",
    rows: &[
        (&["Ctrl+E"], "edit a file opened to look at (/open, a path clicked)"),
        (&["Ctrl+S"], "save (checked first; Ctrl+S again saves anyway)"),
        (&["Ctrl+F"], "find (what's selected, if anything is)"),
        (&["Ctrl+H"], "find and replace"),
        (&["Enter", "Shift+Enter", "F3", "Shift+F3"], "the next or previous match"),
        (&["Alt+C"], "match case, or not"),
        (&["Ctrl+Alt+Enter"], "replace every match"),
        (&["Ctrl+G"], "go to a line (120, or 120:8 for a column)"),
        (&["F8"], "the next problem"),
        (&["Ctrl+Shift+F"], "tidy the layout"),
        (&["Ctrl+Z"], "undo"),
        (&["Ctrl+Shift+Z", "Ctrl+Y"], "redo"),
        (&["Ctrl+A"], "select all"),
        (&["Ctrl+L"], "select the line (again: the next one too)"),
        (&["Ctrl+C", "Ctrl+X", "Ctrl+V"], "copy, cut (the line, if nothing's selected), paste"),
        (&["Ctrl+Shift+K"], "delete the line"),
        (&["Ctrl+Shift+D", "Alt+Shift+↑ ↓"], "duplicate the line"),
        (&["Alt+↑", "Alt+↓"], "move the line up or down"),
        (&["Ctrl+Enter", "Ctrl+Shift+Enter"], "a new line below or above"),
        (&["Shift+arrows"], "select"),
        (&["Ctrl+←", "Ctrl+→"], "a word at a time"),
        (&["Ctrl+Backspace", "Ctrl+Del"], "delete a word"),
        (&["Tab", "Shift+Tab", "Ctrl+]", "Ctrl+["], "indent or outdent"),
        (&["Ctrl+Home", "Ctrl+End"], "the start or end"),
        (&["Ctrl+↑", "Ctrl+↓"], "scroll, the cursor staying put"),
        (&["Esc"], "close the find bar, then the file (asks if it isn't saved)"),
    ],
};

static GIT: Section = Section {
    hue: hue::GREEN,
    title: "A repository's history (/git, /diff)",
    rows: &[
        (&["↑ ↓", "j k"], "the commit before or after"),
        (&["n", "p"], "the next or previous file's changes"),
        (&["Space", "PgUp", "PgDn"], "a page of changes"),
        (&["Home", "End"], "the start or end of the changes"),
        (&["Click a file"], "its changes"),
        (&["Ctrl+C"], "copy the commit's hash"),
        (&["r", "F5"], "read it all again"),
        (&["Esc"], "close (back to the list, in a narrow window)"),
    ],
};

/// The default order: a tab's sections first, the pages after.
static ALL: [&Section; 14] = [&WRITING, &WORKING, &READING, &LISTS, &TABS, &TERMINALS, &SIDEBAR, &MOUSE, &PICTURE, &SESSIONS, &BROWSE, &SETTINGS, &FILE, &GIT];

/// The sections, those for `place` first.
pub fn sections(place: Place) -> Vec<&'static Section> {
    let front: &[&Section] = match place {
        Place::Tab => &[],
        Place::Sessions => &[&SESSIONS, &BROWSE, &TABS],
        Place::Browse => &[&BROWSE, &SESSIONS, &TABS],
        Place::Settings => &[&SETTINGS, &FILE, &TABS],
        Place::File => &[&FILE, &SETTINGS, &TABS],
        Place::Git => &[&GIT, &TABS],
        Place::Picture => &[&PICTURE, &MOUSE],
        Place::Sidebar => &[&SIDEBAR, &TABS],
    };
    let mut v: Vec<&'static Section> = front.to_vec();
    v.extend(ALL.iter().copied().filter(|s| !front.iter().any(|f| std::ptr::eq(*f, *s))));
    v
}

/// A row is shown if every word typed is in its section's title, its keys or what it does.
fn shows(sec: &Section, row: &Row, words: &[String]) -> bool {
    if words.is_empty() {
        return true;
    }
    let hay = format!("{} {} {}", sec.title, row.0.join(" "), row.1).to_lowercase();
    words.iter().all(|w| hay.contains(w.as_str()))
}

/// What a press or key did to the sheet.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Out {
    Stay,
    Close,
}

/// The sheet, while it's open: a page of its own, its search box in the title bar.
pub struct Keys {
    place: Place,
    query: String,
    /// How far down it's scrolled, and how far it can go (both in pixels, from the last draw).
    scroll: f32,
    max_scroll: f32,
    /// One step of ↑ ↓ and a page of PgUp PgDn (from the last draw).
    step: f32,
    page: f32,
    /// The search box (in the title bar when there's room), and the Close button.
    field: Rect,
    field_in_bar: bool,
    close: Rect,
    hot_close: bool,
}

impl Keys {
    pub fn new(place: Place) -> Keys {
        Keys { place, query: String::new(), scroll: 0.0, max_scroll: 0.0, step: 40.0, page: 400.0, field: Rect::default(), field_in_bar: false, close: Rect::default(), hot_close: false }
    }

    /// F1 and Ctrl+/ (Ctrl+? with Shift): open or close the sheet.
    pub fn is_toggle(k: Key, m: Mods) -> bool {
        (k == Key::F(1) && !m.ctrl && !m.alt) || (m.ctrl && !m.alt && matches!(k, Key::Char('/' | '?')))
    }

    fn words(&self) -> Vec<String> {
        self.query.to_lowercase().split_whitespace().map(str::to_string).collect()
    }

    pub fn key(&mut self, k: Key, m: Mods) -> Out {
        if Keys::is_toggle(k, m) {
            return Out::Close;
        }
        match k {
            Key::Esc if !self.query.is_empty() => self.set_query(String::new()),
            Key::Esc => return Out::Close,
            Key::Up => self.scroll -= self.step,
            Key::Down => self.scroll += self.step,
            Key::PgUp => self.scroll -= self.page,
            Key::PgDown => self.scroll += self.page,
            Key::Home => self.scroll = 0.0,
            Key::End => self.scroll = self.max_scroll,
            Key::Backspace if m.ctrl || m.alt => self.cut_word(),
            Key::Backspace => {
                let mut q = self.query.clone();
                q.pop();
                self.set_query(q);
            }
            Key::Char('w') if m.ctrl => self.cut_word(),
            Key::Char('u') if m.ctrl => self.set_query(String::new()),
            _ => {}
        }
        self.scroll = self.scroll.clamp(0.0, self.max_scroll);
        Out::Stay
    }

    pub fn text(&mut self, t: &str) {
        let q = format!("{}{}", self.query, t.replace(['\n', '\r', '\t'], " "));
        self.set_query(q);
    }

    fn cut_word(&mut self) {
        let t = self.query.trim_end();
        let cut = t.rfind(' ').map_or(0, |i| i + 1);
        let q = t[..cut].to_string();
        self.set_query(q);
    }

    fn set_query(&mut self, q: String) {
        if q != self.query {
            self.query = q;
            self.scroll = 0.0;
        }
    }

    /// The scrollbar dragged: this far down.
    pub fn scroll_to(&mut self, px: f32) {
        self.scroll = px.clamp(0.0, self.max_scroll);
    }

    pub fn mouse(&mut self, ev: Mouse, x: f32, y: f32) -> Out {
        match ev {
            Mouse::Wheel(n) => {
                self.scroll = (self.scroll - n as f32 * self.step).clamp(0.0, self.max_scroll);
            }
            Mouse::Hover | Mouse::Drag => self.hot_close = self.close.contains(x, y),
            Mouse::Press { .. } if self.close.contains(x, y) => return Out::Close,
            _ => {}
        }
        Out::Stay
    }

    /// The pointer over (x, y): a hand on Close, an I-beam on the search box.
    pub fn pointer(&self, x: f32, y: f32) -> crate::ui::Pointer {
        if self.close.contains(x, y) {
            crate::ui::Pointer::Hand
        } else if self.field.contains(x, y) {
            crate::ui::Pointer::Text
        } else {
            crate::ui::Pointer::Arrow
        }
    }

    /// The search box, when it's in the title bar (it takes clicks there: the window doesn't move).
    pub fn bar_field(&self) -> Option<Rect> {
        self.field_in_bar.then_some(self.field)
    }

    /// The page in `area`; the search box goes in the title bar's free stretch `bar` (between the
    /// new-tab and settings buttons) when it fits there, else at the top of the page.
    pub fn draw(&mut self, d: &mut Desk, area: Rect, bar: Option<Rect>) {
        let l = d.look;
        let m = (if area.w < d.u(640.0) { d.u(16.0) } else { d.u(32.0) }).round();
        let (x0, x1) = (area.x + m, area.r() - m);

        // ---- the search box: centred in the title bar if it can be ----
        let fh = d.u(28.0);
        let want = d.u(440.0);
        let gap = d.u(12.0);
        let mid = area.x + area.w / 2.0;
        self.field_in_bar = false;
        if let Some(b) = bar {
            let (lo, hi) = (b.x + gap, b.r() - gap);
            let fy = (b.cy() - fh / 2.0).round();
            if mid - want / 2.0 >= lo && mid + want / 2.0 <= hi {
                self.field = Rect::new((mid - want / 2.0).round(), fy, want, fh);
                self.field_in_bar = true;
            } else if hi - lo >= d.u(200.0) {
                let w = want.min(hi - lo);
                self.field = Rect::new((lo + (hi - lo - w) / 2.0).round(), fy, w, fh);
                self.field_in_bar = true;
            }
        }

        // ---- the head, as the other pages have it: the title, a line, Close at the right ----
        let mut y = area.y + d.u(26.0);
        let th = d.line_h(TITLE);
        d.text(x0, y + th / 2.0, "Keys", TITLE, true, l.fg);
        let sub_y = y + th + d.u(12.0);
        let bh = d.u(36.0);
        let bw = d.button_w("Close");
        self.close = Rect::new(x1 - bw, y + (th - bh) / 2.0 + d.u(4.0), bw, bh);
        d.button(self.close, "Close", crate::desk::Btn::Normal, self.hot_close);
        let sub = if self.field_in_bar { "Crud-Code's own keys, from any page. Type to find one." } else { "Crud-Code's own keys, from any page." };
        let sub = d.fit(sub, BODY, false, x1 - x0 - bw - d.u(16.0));
        d.text(x0, sub_y, &sub, BODY, false, l.dim);
        y = sub_y + d.u(26.0);
        if !self.field_in_bar {
            self.field = Rect::new(x0, y, (x1 - x0).min(want), d.u(34.0));
            y = self.field.b() + d.u(14.0);
        }
        d.field(self.field, &self.query, "Find a key", true, Some(self.query.chars().count()));
        d.row_line(x0, x1, y);
        y += d.u(1.0);

        // ---- the footer: the keys here, and how many rows show ----
        let hint_h = d.u(40.0);
        let hy = area.b() - hint_h / 2.0 - d.u(4.0);

        // ---- the sheet: as many columns as fit (up to 3), sections to the shortest ----
        let view = Rect::new(area.x, y, area.w, (area.b() - hint_h - d.u(6.0) - y).max(0.0));
        let gap = d.u(48.0);
        let w = x1 - x0;
        let cols = (((w + gap) / (d.u(560.0) + gap)).floor() as usize).clamp(1, 3);
        let col_w = ((w - gap * (cols - 1) as f32) / cols as f32).min(d.u(720.0));
        let key_w = (col_w * 0.38).min(d.u(230.0));
        let desc_x = key_w + d.u(16.0);
        let desc_w = col_w - desc_x;
        let line = d.line_h(BODY).max(d.u(20.0));
        let cap_h = d.u(26.0);
        let head_h = d.u(44.0);
        let row_pad = d.u(6.0);

        // Lay out first: each section's rows (their cap lines and text lines), and its height.
        let words = self.words();
        // A row: its keys' lines of caps, its text's lines, its height.
        struct LaidRow {
            caps: Vec<Vec<&'static str>>,
            text: Vec<String>,
            h: f32,
        }
        struct Laid {
            hue: u32,
            title: &'static str,
            rows: Vec<LaidRow>,
            h: f32,
        }
        let mut laid: Vec<Laid> = Vec::new();
        let mut shown = 0;
        let mut all = 0;
        for sec in sections(self.place) {
            let mut rows = Vec::new();
            let mut h = head_h;
            all += sec.rows.len();
            for row in sec.rows.iter().filter(|r| shows(sec, r, &words)) {
                // The keys, wrapped onto lines within the key column.
                let mut caps: Vec<Vec<&'static str>> = vec![Vec::new()];
                let mut x = 0.0;
                for k in row.0 {
                    let cw = d.width(k, SMALL, true) + d.u(14.0);
                    if x > 0.0 && x + cw > key_w {
                        caps.push(Vec::new());
                        x = 0.0;
                    }
                    if let Some(ln) = caps.last_mut() {
                        ln.push(k);
                    }
                    x += cw + d.u(6.0);
                }
                let text = d.wrap(row.1, BODY, false, desc_w);
                let rh = (caps.len() as f32 * cap_h).max(text.len() as f32 * line) + row_pad;
                h += rh;
                rows.push(LaidRow { caps, text, h: rh });
            }
            shown += rows.len();
            if !rows.is_empty() {
                laid.push(Laid { hue: sec.hue, title: sec.title, rows, h: h + d.u(22.0) });
            }
        }
        let mut col_y = vec![d.u(8.0); cols];
        let mut placed: Vec<(usize, f32)> = Vec::new();
        for s in &laid {
            let c = (0..cols).min_by(|a, b| col_y[*a].total_cmp(&col_y[*b])).unwrap_or(0);
            placed.push((c, col_y[c]));
            col_y[c] += s.h;
        }
        let total = col_y.iter().copied().fold(0.0, f32::max);
        self.max_scroll = (total - view.h).max(0.0);
        self.scroll = self.scroll.clamp(0.0, self.max_scroll);
        self.step = line * 2.0;
        self.page = (view.h - line * 2.0).max(line);

        d.clip(Some(view));
        if laid.is_empty() {
            let msg = format!("No key does “{}”.", self.query.trim());
            let msg = d.fit(&msg, BODY, false, w);
            d.text(x0, view.y + d.u(30.0), &msg, BODY, false, l.dim);
        }
        for (s, (c, top)) in laid.iter().zip(placed) {
            let cx = x0 + c as f32 * (col_w + gap);
            let mut y = view.y + top - self.scroll;
            if y > view.b() || y + s.h < view.y {
                continue;
            }
            // Each section in its own colour, soft: its name, and its keys' caps (the colour washed
            // into the page, the key in it).
            let tone = l.soft(s.hue);
            let cap_fill = crate::desk::mix(l.bg, tone, if l.light { 0.10 } else { 0.15 });
            let cap_line = crate::desk::mix(l.bg, tone, if l.light { 0.30 } else { 0.36 });
            let cap_text = if l.light { tone } else { crate::desk::mix(tone, l.fg, 0.3) };
            d.text(cx, y + head_h / 2.0, s.title, BIG, true, tone);
            y += head_h;
            for LaidRow { caps, text, h: rh } in &s.rows {
                if y < view.b() && y + rh > view.y {
                    for (i, ln) in caps.iter().enumerate() {
                        let mut kx = cx;
                        let cy = y + cap_h / 2.0 + i as f32 * cap_h;
                        for k in ln {
                            let kw = d.width(k, SMALL, true) + d.u(14.0);
                            let r = Rect::new(kx, (cy - d.u(10.0)).round(), kw, d.u(20.0));
                            d.frame(r, d.u(5.0), cap_fill, cap_line);
                            d.text(kx + d.u(7.0), cy, k, SMALL, true, cap_text);
                            kx += kw + d.u(6.0);
                        }
                    }
                    for (i, t) in text.iter().enumerate() {
                        let cy = y + cap_h / 2.0 + i as f32 * line;
                        d.text(cx + desc_x, cy, t, BODY, false, l.fg);
                    }
                }
                y += rh;
            }
        }
        d.clip(None);
        d.scrollbar(BarId::Keys, Rect::new(area.x, view.y + d.u(4.0), area.w - d.u(4.0), view.h - d.u(8.0)), total, view.h, self.scroll);

        d.key_hints(x0, hy, &[("Type", "to find a key"), ("↑ ↓", "scroll"), ("PgUp PgDn", "a page"), ("Esc", "close")], x1 - d.u(120.0));
        let count = if shown == all { format!("{all} in all") } else { format!("{shown} of {all}") };
        d.text_right(x1, hy, &count, SMALL, false, l.faint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_section_has_a_colour_unlike_the_next() {
        let all = [hue::PINK, hue::VIOLET, hue::BLUE, hue::TEAL, hue::GREEN, hue::SAND, hue::SKY, hue::ORCHID, hue::MINT];
        for place in [Place::Tab, Place::Sessions, Place::Browse, Place::Settings, Place::File, Place::Git, Place::Picture, Place::Sidebar] {
            let v = sections(place);
            assert!(v.iter().all(|s| all.contains(&s.hue)), "{place:?}: one of the app's colours");
            for p in v.windows(2) {
                assert_ne!(p[0].hue, p[1].hue, "{place:?}: {} and {} alike", p[0].title, p[1].title);
            }
        }
    }

    const NO: Mods = Mods { ctrl: false, shift: false, alt: false, sup: false };
    const CTRL: Mods = Mods { ctrl: true, shift: false, alt: false, sup: false };

    #[test]
    fn where_you_are_comes_first_and_nothing_is_lost() {
        for place in [Place::Tab, Place::Sessions, Place::Browse, Place::Settings, Place::File, Place::Git] {
            let v = sections(place);
            assert_eq!(v.len(), ALL.len(), "{place:?}");
            for s in ALL {
                assert!(v.iter().any(|x| std::ptr::eq(*x, s)), "{place:?} lost {}", s.title);
            }
        }
        assert_eq!(sections(Place::Tab)[0].title, "Writing a message");
        assert_eq!(sections(Place::Sessions)[0].title, "Sessions page");
        assert_eq!(sections(Place::Browse)[0].title, "Browsing for a folder");
        assert_eq!(sections(Place::Settings)[0].title, "Settings");
        assert_eq!(sections(Place::File)[0].title, "Editing a file");
    }

    #[test]
    fn typing_narrows_it_to_rows_with_every_word() {
        let words = |q: &str| q.split_whitespace().map(str::to_lowercase).collect::<Vec<_>>();
        let found = |q: &str| -> Vec<(&str, &str)> {
            let w = words(q);
            let mut v = Vec::new();
            for s in ALL {
                v.extend(s.rows.iter().filter(|r| shows(s, r, &w)).map(|r| (s.title, r.1)));
            }
            v
        };
        // A section's name finds all of it.
        assert_eq!(found("settings").iter().filter(|(t, _)| *t == "Settings").count(), SETTINGS.rows.len());
        assert_eq!(found("settings section").len(), 4);
        // Keys are found by their names, in any case.
        assert!(found("ctrl+shift+t").iter().any(|(_, w)| w.contains("other account")));
        assert!(found("CTRL+O").iter().any(|(_, w)| w.contains("tool output")));
        assert!(found("zzz nothing").is_empty());
    }

    #[test]
    fn its_keys_filter_scroll_and_close() {
        let mut k = Keys::new(Place::Tab);
        k.max_scroll = 1000.0;
        assert_eq!(k.key(Key::PgDown, NO), Out::Stay);
        assert!(k.scroll > 0.0);
        k.text("tab");
        assert_eq!((k.query.as_str(), k.scroll), ("tab", 0.0), "typing starts from the top");
        k.text(" new");
        assert_eq!(k.key(Key::Backspace, CTRL), Out::Stay);
        assert_eq!(k.query, "tab ");
        // Esc clears first, then closes; F1 and Ctrl+/ close at once.
        assert_eq!(k.key(Key::Esc, NO), Out::Stay);
        assert_eq!(k.query, "");
        assert_eq!(k.key(Key::Esc, NO), Out::Close);
        assert_eq!(Keys::new(Place::Tab).key(Key::F(1), NO), Out::Close);
        assert_eq!(Keys::new(Place::Tab).key(Key::Char('/'), CTRL), Out::Close);
        assert!(Keys::is_toggle(Key::Char('?'), Mods { shift: true, ..CTRL }));
        assert!(!Keys::is_toggle(Key::Char('/'), NO));
    }

    #[test]
    fn it_draws_as_a_page_with_its_search_in_the_title_bar_when_there_is_room() {
        let mut fonts = crate::desk::test_fonts();
        let look = crate::desk::Look::new(&crate::theme::palette(&crate::theme::Appearance::default()));
        let area = |w: f32| Rect::new(0.0, 41.0, w, 860.0);
        // Room in the bar: the box is centred there.
        let mut k = Keys::new(Place::Tab);
        let mut d = Desk::new(&mut fonts, look, 1.0);
        k.draw(&mut d, area(1400.0), Some(Rect::new(200.0, 0.0, 1100.0, 40.0)));
        let f = k.bar_field().expect("in the bar");
        assert!((f.x + f.w / 2.0 - 700.0).abs() < 1.0 && f.b() <= 40.0, "{f:?}");
        assert!(k.max_scroll > 0.0);
        // Tabs reaching past the middle: it moves over, into what's left.
        let mut d = Desk::new(&mut fonts, look, 1.0);
        k.draw(&mut d, area(1400.0), Some(Rect::new(800.0, 0.0, 500.0, 40.0)));
        let f = k.bar_field().expect("still in the bar");
        assert!(f.x >= 812.0 && f.r() <= 1288.0, "{f:?}");
        // No room at all: at the top of the page.
        let mut d = Desk::new(&mut fonts, look, 1.0);
        k.draw(&mut d, area(700.0), Some(Rect::new(560.0, 0.0, 100.0, 40.0)));
        assert!(k.bar_field().is_none());
        assert!(k.field.y > 41.0);
        // Close closes; elsewhere on the page doesn't.
        assert_eq!(k.mouse(Mouse::Press { clicks: 1 }, 300.0, 500.0), Out::Stay);
        let (bx, by) = (k.close.x + 5.0, k.close.y + 5.0);
        assert_eq!(k.mouse(Mouse::Press { clicks: 1 }, bx, by), Out::Close);
    }
}
