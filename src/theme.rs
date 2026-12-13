//! Window theming: a glass window whose colours all derive from four choices — background,
//! title-bar colour, accent and opacity — with named presets. The approach is AzVPNlx's
//! (~/Github/AzVPNlx src/theme.rs), written fresh for an SDL window: text switches to dark on light
//! colours, and dividers and surfaces are shades of the background, so any choice stays coherent.
//!
//! The theme dresses the window (glass, title bar, tabs, buttons), and through a [`ColourMap`] the
//! conversation: Crud-Code's palette (ui.rs, markup.rs) is drawn as is for its own themes, as the
//! stock Claude Code CLI's colours for "Claude Code", and turned light for light backgrounds.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Appearance {
    pub background: u32,
    pub bars: u32,
    pub accent: u32,
    /// Opacity of the main surface in percent; the title bar is a little more opaque.
    pub opacity: u8,
}

pub const MIN_OPACITY: u8 = 40;

/// The theme (and the text colours) of one's own: config.json's `custom_theme` and
/// `text_colours_custom_dark`/`_light`, picked in Settings.
pub const CUSTOM: &str = "Custom";
/// The text colours that are the terminal's.
pub const TERMINAL: &str = "Terminal";

/// Named starting points; the first is the default (Crud-Code's own blue). Then the stock Claude
/// Code look, then AzVPNlx's presets, in its order.
pub const PRESETS: &[(&str, Appearance)] = &[
    // The background is Chiguiro's (the terminal's glass colour, solid).
    ("Crud-Code", Appearance { background: 0x111617, bars: 0x111617, accent: 0x7d9bff, opacity: 100 }),
    ("Claude Code", Appearance { background: 0x141414, bars: 0x0c0c0c, accent: 0xd77757, opacity: 100 }),
    ("Dark glass", Appearance { background: 0x1d1e25, bars: 0x141519, accent: 0x3584e4, opacity: 92 }),
    ("Midnight", Appearance { background: 0x1b2b4a, bars: 0x111a2c, accent: 0x62a0ea, opacity: 92 }),
    ("Thurston", Appearance { background: 0x1d3b2a, bars: 0x122219, accent: 0x57e389, opacity: 92 }),
    ("Graphite", Appearance { background: 0x2d2d33, bars: 0x1c1c20, accent: 0xc061cb, opacity: 94 }),
    ("Daylight", Appearance { background: 0xf2eef6, bars: 0xe3dbea, accent: 0x813d9c, opacity: 96 }),
];

/// How the conversation's colours follow the theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Content {
    /// Crud-Code's own palette.
    Own,
    /// The stock Claude Code CLI's dark theme.
    ClaudeCode,
    /// Crud-Code's palette made light (a light background).
    Light,
}

impl Content {
    pub fn of(name: &str, a: &Appearance) -> Content {
        if name.eq_ignore_ascii_case("Claude Code") || name.eq_ignore_ascii_case("claude-code") {
            Content::ClaudeCode
        } else if is_light(a.background) {
            Content::Light
        } else {
            Content::Own
        }
    }
}

/// Colours for the conversation's text and code (and a file opened to read, and the git page),
/// chosen apart from the window's theme: one set for dark themes, one for light. Well-known
/// editor palettes (each MIT-licensed), mapped onto Crud-Code's text colours by role.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextColours {
    pub name: &'static str,
    /// Made for a light background.
    pub light: bool,
    /// Drawn as they are: the contrast leaves them be (the terminal's, as programs ask for them).
    pub raw: bool,
    /// Claude's prose, code, a command's arguments.
    pub text: u32,
    /// Tool output.
    pub output: u32,
    /// Thinking, notes, hints, line numbers.
    pub dim: u32,
    pub comment: u32,
    pub keyword: u32,
    pub kind: u32,
    /// Functions and commands, and keys.
    pub func: u32,
    pub string: u32,
    /// Numbers and constants.
    pub number: u32,
    /// Variables and attributes.
    pub var: u32,
    /// A command's options.
    pub flag: u32,
    /// Headings and links.
    pub head: u32,
    /// `inline code` in prose.
    pub icode: u32,
    /// Added and removed lines: the rows' fills, and the + − gutters' text.
    pub add_bg: u32,
    pub del_bg: u32,
    pub add_fg: u32,
    pub del_fg: u32,
}

impl TextColours {
    /// Crud-Code's colour → this palette's.
    fn slot(&self, c: u32) -> Option<u32> {
        use crate::markup::*;
        Some(match c {
            FG_ASSISTANT | CODE_FG | FG_ARG => self.text,
            FG_OUTPUT => self.output,
            FG_THINKING | COL_DIM | NUM_FG => self.dim,
            HL_COMMENT => self.comment,
            HL_KW => self.keyword,
            HL_TYPE => self.kind,
            HL_FN => self.func,
            HL_STR => self.string,
            HL_NUM => self.number,
            HL_VAR => self.var,
            HL_FLAG => self.flag,
            HL_HEAD => self.head,
            HL_ICODE => self.icode,
            ADD_BG => self.add_bg,
            DEL_BG => self.del_bg,
            ADD_GUT => self.add_fg,
            DEL_GUT => self.del_fg,
            _ => return None,
        })
    }

    /// Three colours that show it: keywords, strings, functions.
    pub fn swatch(&self) -> [u32; 3] {
        [self.keyword, self.string, self.func]
    }

    /// Its colours, in ROLES' order.
    pub fn roles(&self) -> [u32; 17] {
        [
            self.text,
            self.output,
            self.dim,
            self.comment,
            self.keyword,
            self.kind,
            self.func,
            self.string,
            self.number,
            self.var,
            self.flag,
            self.head,
            self.icode,
            self.add_bg,
            self.del_bg,
            self.add_fg,
            self.del_fg,
        ]
    }

    /// ROLES' `i`-th colour made `c`.
    pub fn set_role(&mut self, i: usize, c: u32) {
        let slot = match i {
            0 => &mut self.text,
            1 => &mut self.output,
            2 => &mut self.dim,
            3 => &mut self.comment,
            4 => &mut self.keyword,
            5 => &mut self.kind,
            6 => &mut self.func,
            7 => &mut self.string,
            8 => &mut self.number,
            9 => &mut self.var,
            10 => &mut self.flag,
            11 => &mut self.head,
            12 => &mut self.icode,
            13 => &mut self.add_bg,
            14 => &mut self.del_bg,
            15 => &mut self.add_fg,
            16 => &mut self.del_fg,
            _ => return,
        };
        *slot = c;
    }

    /// The theme's own colours (Crud-Code's, through the theme), as a set: where one's own
    /// starts from.
    pub fn own(content: Content, light: bool) -> TextColours {
        use crate::markup::*;
        let m = ColourMap::new(content);
        let f = |c| m.fg(c);
        TextColours {
            name: "own",
            light,
            raw: false,
            text: f(FG_ASSISTANT),
            output: f(FG_OUTPUT),
            dim: f(FG_THINKING),
            comment: f(HL_COMMENT),
            keyword: f(HL_KW),
            kind: f(HL_TYPE),
            func: f(HL_FN),
            string: f(HL_STR),
            number: f(HL_NUM),
            var: f(HL_VAR),
            flag: f(HL_FLAG),
            head: f(HL_HEAD),
            icode: f(HL_ICODE),
            add_bg: m.bg(ADD_BG),
            del_bg: m.bg(DEL_BG),
            add_fg: f(ADD_GUT),
            del_fg: f(DEL_GUT),
        }
    }

    /// The terminal's: the sixteen colours the terminals have (the desktop terminal's), by role,
    /// as a program in it would use them; its text white (black on a light theme), as the
    /// terminals' is. Drawn as they are.
    pub fn terminal(light: bool) -> TextColours {
        let p = crate::terminal::palette(true);
        TextColours {
            name: TERMINAL,
            light,
            raw: true,
            text: if light { 0x000000 } else { 0xffffff },
            output: if light { p[0] } else { p[7] },
            dim: p[8],
            comment: p[8],
            keyword: p[5],
            // (Yellow can't be read on a light background: red there.)
            kind: if light { p[1] } else { p[3] },
            func: p[4],
            string: p[2],
            number: p[6],
            var: p[1],
            flag: p[6],
            head: p[4],
            icode: p[6],
            // Rows' fills: its green and red, faint on the background.
            add_bg: if light { 0xdcf5e3 } else { 0x1d3326 },
            del_bg: if light { 0xfbdfe1 } else { 0x3b1d22 },
            add_fg: p[2],
            del_fg: p[1],
        }
    }

    /// One's own: `base`, with the colours `custom` gives (by ROLES' names).
    pub fn custom(base: TextColours, custom: &[(String, u32)]) -> TextColours {
        let mut t = TextColours { name: CUSTOM, raw: false, ..base };
        for (k, c) in custom {
            if let Some(i) = ROLES.iter().position(|r| *r == k.as_str()) {
                t.set_role(i, *c);
            }
        }
        t
    }
}

/// The text colours' roles, as config.json names them (`text_colours_custom_dark`/`_light`).
pub const ROLES: [&str; 17] =
    ["text", "output", "dim", "comment", "keyword", "type", "function", "string", "number", "variable", "option", "heading", "code", "added", "removed", "added_text", "removed_text"];

/// What each role colours, as Settings names it.
pub const ROLE_NAMES: [&str; 17] = [
    "Text",
    "Tool output",
    "Thinking, notes, hints",
    "Comments",
    "Keywords",
    "Types",
    "Functions, commands, keys",
    "Strings",
    "Numbers, constants",
    "Variables, attributes",
    "A command's options",
    "Headings, links",
    "Inline code",
    "Added rows",
    "Removed rows",
    "Added rows' + and text",
    "Removed rows' − and text",
];

/// The text colours chosen for a kind of theme (`light` or dark, its colours `content`):
/// `chosen` names a set, the terminal's or one's own (`custom`'s colours); None: the theme's own.
pub fn chosen_text(chosen: Option<&str>, light: bool, content: Content, custom: &[(String, u32)]) -> Option<TextColours> {
    match chosen? {
        n if n.eq_ignore_ascii_case(TERMINAL) => Some(TextColours::terminal(light)),
        n if n.eq_ignore_ascii_case(CUSTOM) => Some(TextColours::custom(TextColours::own(content, light), custom)),
        n => TextColours::named(n, light).copied(),
    }
}

macro_rules! text_colours {
    ($name:expr, $light:expr, [$text:expr, $output:expr, $dim:expr, $comment:expr], [$kw:expr, $kind:expr, $func:expr, $str:expr, $num:expr, $var:expr, $flag:expr, $head:expr, $icode:expr], [$add_bg:expr, $del_bg:expr, $add_fg:expr, $del_fg:expr]) => {
        TextColours {
            name: $name,
            light: $light,
            raw: false,
            text: $text,
            output: $output,
            dim: $dim,
            comment: $comment,
            keyword: $kw,
            kind: $kind,
            func: $func,
            string: $str,
            number: $num,
            var: $var,
            flag: $flag,
            head: $head,
            icode: $icode,
            add_bg: $add_bg,
            del_bg: $del_bg,
            add_fg: $add_fg,
            del_fg: $del_fg,
        }
    };
}

/// The text colours to choose from (besides the theme's own): dark ones, then light ones.
//                      text      output    dim       comment     keyword   type      function  string    number    variable  option    heading   `code`      added bg  removed   + text    − text
pub const TEXT_COLOURS: &[TextColours] = &[
    text_colours!(
        "Tokyo Night",
        false,
        [0xc0caf5, 0xa9b1d6, 0x737aa2, 0x565f89],
        [0xbb9af7, 0x2ac3de, 0x7aa2f7, 0x9ece6a, 0xff9e64, 0x7dcfff, 0x89ddff, 0x7aa2f7, 0x73daca],
        [0x20303b, 0x37222c, 0x9ece6a, 0xf7768e]
    ),
    text_colours!(
        "Dracula",
        false,
        [0xf8f8f2, 0xe2e2dc, 0x9ea8c7, 0x6272a4],
        [0xff79c6, 0x8be9fd, 0x50fa7b, 0xf1fa8c, 0xbd93f9, 0xffb86c, 0xbd93f9, 0xbd93f9, 0x50fa7b],
        [0x1f3a2a, 0x4a2030, 0x50fa7b, 0xff5555]
    ),
    text_colours!(
        "Gruvbox",
        false,
        [0xebdbb2, 0xd5c4a1, 0xa89984, 0x928374],
        [0xfb4934, 0xfabd2f, 0x8ec07c, 0xb8bb26, 0xd3869b, 0x83a598, 0xfe8019, 0xfe8019, 0x8ec07c],
        [0x32361a, 0x3c1f1e, 0xb8bb26, 0xfb4934]
    ),
    text_colours!(
        "Nord",
        false,
        [0xd8dee9, 0xc5ccd8, 0x7b88a1, 0x616e88],
        [0x81a1c1, 0x8fbcbb, 0x88c0d0, 0xa3be8c, 0xb48ead, 0xd08770, 0xb48ead, 0x88c0d0, 0xa3be8c],
        [0x2f3b33, 0x3f2a2f, 0xa3be8c, 0xbf616a]
    ),
    text_colours!(
        "Solarized Dark",
        false,
        [0x93a1a1, 0x839496, 0x657b83, 0x586e75],
        [0x859900, 0xb58900, 0x268bd2, 0x2aa198, 0xd33682, 0xcb4b16, 0x6c71c4, 0x268bd2, 0x2aa198],
        [0x1e3a25, 0x42201f, 0x859900, 0xdc322f]
    ),
    text_colours!(
        "Solarized Light",
        true,
        [0x586e75, 0x657b83, 0x839496, 0x93a1a1],
        [0x859900, 0xb58900, 0x268bd2, 0x2aa198, 0xd33682, 0xcb4b16, 0x6c71c4, 0x268bd2, 0x2aa198],
        [0xdfe8c4, 0xf6d9d3, 0x859900, 0xdc322f]
    ),
    text_colours!(
        "GitHub Light",
        true,
        [0x1f2328, 0x3d444d, 0x59636e, 0x6e7781],
        [0xcf222e, 0x116329, 0x6639ba, 0x0a3069, 0x0550ae, 0x953800, 0x0550ae, 0x0550ae, 0x116329],
        [0xdafbe1, 0xffebe9, 0x116329, 0x82071e]
    ),
    text_colours!(
        "Catppuccin Latte",
        true,
        [0x4c4f69, 0x5c5f77, 0x6c6f85, 0x7c7f93],
        [0x8839ef, 0xdf8e1d, 0x1e66f5, 0x40a02b, 0xfe640b, 0xe64553, 0x179299, 0x7287fd, 0xea76cb],
        [0xdcefd8, 0xf6d4dc, 0x40a02b, 0xd20f39]
    ),
    text_colours!(
        "Gruvbox Light",
        true,
        [0x3c3836, 0x504945, 0x7c6f64, 0x928374],
        [0x9d0006, 0xb57614, 0x427b58, 0x79740e, 0x8f3f71, 0x076678, 0xaf3a03, 0xaf3a03, 0x427b58],
        [0xe9e8c4, 0xf5d7c9, 0x79740e, 0x9d0006]
    ),
];

impl TextColours {
    /// A palette by name, if it's made for this kind of background (`light`).
    pub fn named(name: &str, light: bool) -> Option<&'static TextColours> {
        TEXT_COLOURS.iter().find(|t| t.light == light && t.name.eq_ignore_ascii_case(name))
    }
}

/// How far text is held from the background it's on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Contrast {
    /// The colours as they are.
    Normal,
    /// At least 4.5 : 1 (WCAG AA for text).
    High,
    /// At least 7 : 1 (WCAG AAA).
    Highest,
}

impl Contrast {
    pub const ALL: [(Contrast, &'static str, &'static str); 3] = [(Contrast::Normal, "normal", "Normal"), (Contrast::High, "high", "High"), (Contrast::Highest, "highest", "Highest")];

    pub fn named(name: Option<&str>) -> Contrast {
        Contrast::ALL.iter().find(|(_, n, _)| name.is_some_and(|x| x.eq_ignore_ascii_case(n))).map_or(Contrast::Normal, |(c, _, _)| *c)
    }

    fn ratio(self) -> f64 {
        match self {
            Contrast::Normal => 0.0,
            Contrast::High => 4.5,
            Contrast::Highest => 7.0,
        }
    }
}

/// WCAG contrast ratio of two colours, 1 to 21.
pub fn contrast_ratio(a: u32, b: u32) -> f64 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// `c`, lightened (on a dark `ground`) or darkened (on a light one) only as far as it takes to
/// reach `ratio` against it; its hue kept.
fn held_to(c: u32, ground: u32, ratio: f64) -> u32 {
    if contrast_ratio(c, ground) >= ratio {
        return c;
    }
    let (h, s, l) = to_hsl(c);
    let up = !is_light(ground);
    let far = if up { 1.0 } else { 0.0 };
    if contrast_ratio(from_hsl(h, s, far), ground) < ratio {
        return from_hsl(h, s, far);
    }
    let (mut near, mut far) = (l, far);
    for _ in 0..20 {
        let mid = (near + far) / 2.0;
        if contrast_ratio(from_hsl(h, s, mid), ground) >= ratio {
            far = mid;
        } else {
            near = mid;
        }
    }
    from_hsl(h, s, far)
}

/// Lines rather than text (separators, borders, quote bars): contrast leaves them be.
const LINES: [u32; 5] = [0x39435a, 0x59657e, 0x6f86b8, 0x6f5a9e, 0x2f5fb0];

/// Dark text on a light fill of its own (a pill, the character under a block cursor): it's held
/// off its fill, not the window's background, so contrast leaves it be too.
pub const ON_FILL: u32 = 0x10131a;

/// The input box's fill: drawn as the window's background a little raised (its hue, toned down to
/// a tinted grey), so it goes with any theme; the permission mode shows in its border.
pub const INPUT_FILL: u32 = 0x1b1f29;

/// [`INPUT_FILL`] on a window whose background is `ground`.
fn input_fill(ground: u32) -> u32 {
    let (h, s, l) = to_hsl(ground);
    let l = if !is_light(ground) {
        l + 0.05
    } else if l < 0.96 {
        l + 0.03
    } else {
        l - 0.035
    };
    from_hsl(h, s.min(0.2), l.clamp(0.0, 1.0))
}

/// The conversation's colours for a theme: Crud-Code's palette in, the theme's out — separately for
/// text (`fg`) and fills (`bg`), since one colour can be both (a diff gutter's text and an error).
/// Text colours chosen apart from the theme take their places, and text is held to the contrast
/// asked for against the window's background (`ground`).
pub struct ColourMap {
    content: Content,
    text: Option<TextColours>,
    contrast: Contrast,
    ground: u32,
    memo: std::cell::RefCell<std::collections::HashMap<(u32, bool), u32>>,
}

/// Claude Code's dark theme, slot by slot: Crud-Code's colour → the CLI's (its theme's claude,
/// success, error, warning, inactive, subtle, promptBorder, diffAdded/diffRemoved…).
const CLAUDE_CODE: &[(u32, u32)] = &[
    (0x7d9bff, 0xd77757), // brand → claude orange
    (0x9ab8ff, 0xd77757), // overlay titles
    (0x6f86b8, 0x888888), // overlay borders → promptBorder
    (0x59657e, 0x888888), // the input box's border, quote bars
    (0xc9d2e6, 0xe0e0e0), // list items
    (0x1d2231, 0x1e1e1e), // overlay fills
    (0x39435a, 0x505050), // separators → subtle
    (0x8a93a6, 0x999999), // dim → inactive
    (0x87d787, 0x4eba65), // ok → success
    (0xe6c25a, 0xffc107), // warn → warning
    (0xf38ba8, 0xff6b80), // error
    (0x6a6a72, 0x707070), // hints
    (0x2a2f3a, 0x373737), // your messages' background
    (0x7d9cff, 0xdddddd), // your messages (markup::COL_USER)
    (0xe0a35b, 0xdddddd), // yours in a work account's tab (COL_USER_WORK)
    (0x6b7a99, 0x888888), // queued
    (0x0f3314, 0x225c2b), // diff: added
    (0x3d1418, 0x7a2936), // diff: removed
    (0xc3a6ff, 0xffc107), // auto mode
    (0x6f5a9e, 0x888888), // auto mode's border
];

impl ColourMap {
    pub fn new(content: Content) -> ColourMap {
        ColourMap { content, text: None, contrast: Contrast::Normal, ground: 0, memo: Default::default() }
    }

    /// Text with no colour of its own (`fg`, the theme's): the text colours' own text, held to
    /// the contrast asked for.
    pub fn plain(&self, fg: u32) -> u32 {
        match self.text {
            Some(t) if t.raw => t.text,
            Some(t) => held_to(t.text, self.ground, self.contrast.ratio()),
            None => held_to(fg, self.ground, self.contrast.ratio()),
        }
    }

    /// With text colours of its own (None: the theme's), held to `contrast` against `ground`
    /// (unless they're to be drawn as they are).
    pub fn with_text(mut self, text: Option<TextColours>, contrast: Contrast, ground: u32) -> ColourMap {
        (self.text, self.contrast, self.ground) = (text, contrast, ground);
        self
    }

    pub fn fg(&self, c: u32) -> u32 {
        self.map(c, false)
    }

    pub fn bg(&self, c: u32) -> u32 {
        self.map(c, true)
    }

    fn map(&self, c: u32, bg: bool) -> u32 {
        if bg && c == INPUT_FILL {
            return input_fill(self.ground);
        }
        // Dark on its own fill: every theme's fills under it are light (a light theme's too).
        if self.content == Content::Own && self.text.is_none() && self.contrast == Contrast::Normal || c == ON_FILL && !bg {
            return c;
        }
        if let Some(v) = self.memo.borrow().get(&(c, bg)) {
            return *v;
        }
        let slotted = self.text.as_ref().and_then(|t| t.slot(c));
        let raw = slotted.is_some() && self.text.is_some_and(|t| t.raw);
        let v = match (slotted, self.content) {
            (Some(v), _) => v,
            (None, Content::Own) => c,
            (None, Content::ClaudeCode) => claude_code(c),
            (None, Content::Light) => light(c, bg),
        };
        let v = if bg || raw || LINES.contains(&c) { v } else { held_to(v, self.ground, self.contrast.ratio()) };
        let mut memo = self.memo.borrow_mut();
        // A terminal's program can draw in any of 16 million colours: kept to a few thousand.
        if memo.len() >= 4096 {
            memo.clear();
        }
        memo.insert((c, bg), v);
        v
    }
}

fn claude_code(c: u32) -> u32 {
    if let Some((_, v)) = CLAUDE_CODE.iter().find(|(k, _)| *k == c) {
        return *v;
    }
    // Crud-Code's blue-grey surfaces and lines: the same lightness in neutral grey.
    let (h, s, l) = to_hsl(c);
    if s > 0.06 && (0.52..0.80).contains(&h) && l < 0.42 {
        return from_hsl(0.0, 0.0, l);
    }
    c
}

/// A dark-theme colour for a light background: greys and dark fills flip lightness (fills stay
/// light enough for dark text, with a wash of their hue); coloured text darkens to stay readable.
pub(crate) fn light(c: u32, bg: bool) -> u32 {
    let (h, s, l) = to_hsl(c);
    if bg {
        let l2 = if l < 0.5 { 1.0 - l } else { l };
        return from_hsl(h, s.min(0.55), l2.max(0.74));
    }
    if s < 0.2 {
        return from_hsl(h, s, (1.0 - l).min(0.42));
    }
    from_hsl(h, (s * 1.1).min(1.0), l.min(0.40))
}

impl Default for Appearance {
    fn default() -> Self {
        PRESETS[0].1
    }
}

impl Appearance {
    /// A theme by name: a preset, or one's own (`custom`; unset: the default's colours).
    pub fn of(name: &str, custom: Option<Appearance>) -> Option<Appearance> {
        if name.eq_ignore_ascii_case(CUSTOM) { Some(custom.unwrap_or_default()) } else { Appearance::named(name) }
    }

    /// A preset by name (case-insensitive).
    pub fn named(name: &str) -> Option<Appearance> {
        // The default theme was "crud-cli" before the app was Crud-Code.
        let name = if name.eq_ignore_ascii_case("crud-cli") { PRESETS[0].0 } else { name };
        PRESETS.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, a)| *a)
    }
}

/// Every colour the window uses, derived from an [`Appearance`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub fg: u32,
    pub background: u32,
    pub bars: u32,
    pub bars_fg: u32,
    pub accent: u32,
    pub divider: u32,
    /// Raised surfaces (popovers, the selected tab's pill is fg at low alpha instead).
    pub surface: u32,
    pub body_alpha: f32,
    pub bars_alpha: f32,
}

fn channels(c: u32) -> [f64; 3] {
    [((c >> 16) & 0xff) as f64 / 255.0, ((c >> 8) & 0xff) as f64 / 255.0, (c & 0xff) as f64 / 255.0]
}

fn pack(r: f64, g: f64, b: f64) -> u32 {
    let byte = |v: f64| (v * 255.0).round().clamp(0.0, 255.0) as u32;
    (byte(r) << 16) | (byte(g) << 8) | byte(b)
}

/// WCAG relative luminance, 0 (black) to 1 (white).
fn luminance(c: u32) -> f64 {
    let lin = |v: f64| if v <= 0.039_28 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
    let [r, g, b] = channels(c);
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

pub fn is_light(c: u32) -> bool {
    luminance(c) > 0.4
}

fn to_hsl(c: u32) -> (f64, f64, f64) {
    let [r, g, b] = channels(c);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let l = (max + min) / 2.0;
    let d = max - min;
    if d < 1e-9 {
        return (0.0, 0.0, l);
    }
    let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h / 6.0, s, l)
}

pub(crate) fn from_hsl(h: f64, s: f64, l: f64) -> u32 {
    if s < 1e-9 {
        return pack(l, l, l);
    }
    let hue = |p: f64, q: f64, t: f64| {
        let t = t.rem_euclid(1.0);
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    pack(hue(p, q, h + 1.0 / 3.0), hue(p, q, h), hue(p, q, h - 1.0 / 3.0))
}

/// `c` as #rrggbb.
pub fn hex(c: u32) -> String {
    format!("#{:06x}", c & 0xff_ffff)
}

/// #rrggbb (or rrggbb, or #rgb) → the colour.
pub fn parse_hex(s: &str) -> Option<u32> {
    let h = s.trim().trim_start_matches('#');
    let full = match h.len() {
        3 => h.chars().flat_map(|c| [c, c]).collect(),
        6 => h.to_string(),
        _ => return None,
    };
    if !full.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(&full, 16).ok()
}

/// Hue, saturation and value, each 0..1.
pub fn to_hsv(c: u32) -> (f64, f64, f64) {
    let [r, g, b] = channels(c);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let d = max - min;
    let h = if d < 1e-9 {
        0.0
    } else if max == r {
        ((g - b) / d).rem_euclid(6.0) / 6.0
    } else if max == g {
        ((b - r) / d + 2.0) / 6.0
    } else {
        ((r - g) / d + 4.0) / 6.0
    };
    (h, if max < 1e-9 { 0.0 } else { d / max }, max)
}

pub fn from_hsv(h: f64, s: f64, v: f64) -> u32 {
    let h = h.rem_euclid(1.0) * 6.0;
    let c = v * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    pack(r + m, g + m, b + m)
}

/// Shift lightness and saturation (each -1..1), clamped.
fn shade(c: u32, lightness: f64, saturation: f64) -> u32 {
    let (h, s, l) = to_hsl(c);
    from_hsl(h, (s + saturation).clamp(0.0, 1.0), (l + lightness).clamp(0.0, 1.0))
}

/// Lighter on dark colours, darker on light ones: a shade that stands out from `c`.
fn raised(c: u32, amount: f64) -> u32 {
    shade(c, if is_light(c) { -amount } else { amount }, 0.0)
}

fn text_on(c: u32) -> u32 {
    if is_light(c) { 0x1c1b22 } else { 0xffffff }
}

pub fn palette(a: &Appearance) -> Palette {
    let body_alpha = f32::from(a.opacity.clamp(MIN_OPACITY, 100)) / 100.0;
    Palette {
        fg: text_on(a.background),
        background: a.background,
        bars: a.bars,
        bars_fg: text_on(a.bars),
        accent: a.accent,
        divider: shade(raised(a.background, 0.14), 0.0, -0.15),
        surface: raised(a.background, -0.06),
        body_alpha,
        bars_alpha: (body_alpha + 0.06).min(1.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_input_box_is_the_themes_own_background_a_little_raised() {
        for (name, a) in PRESETS {
            let m = ColourMap::new(Content::of(name, a)).with_text(None, Contrast::Normal, a.background);
            let fill = m.bg(INPUT_FILL);
            let (h, s, l) = to_hsl(fill);
            let (gh, _, gl) = to_hsl(a.background);
            assert!(s <= 0.21, "{name}: a tinted grey ({fill:06x})");
            assert!((0.02..0.06).contains(&(l - gl).abs()), "{name}: a little off its background ({fill:06x} on {:06x})", a.background);
            if to_hsl(a.background).1 > 0.05 {
                assert!((h - gh).abs() < 0.02 || (h - gh).abs() > 0.98, "{name}: its background's hue");
            }
        }
        // Not a colour of its own: a purple theme's box is a purple-grey, a green one's green-grey.
        let on = |bg: u32| ColourMap::new(Content::Own).with_text(None, Contrast::Normal, bg).bg(INPUT_FILL);
        assert_ne!(on(0x2a1d3b), on(0x1d3b2a));
        assert_eq!(ColourMap::new(Content::Own).bg(0x1b1f2a), 0x1b1f2a, "other fills as they were");
    }

    #[test]
    fn claude_code_and_light_maps() {
        let cc = ColourMap::new(Content::ClaudeCode);
        assert_eq!(cc.bg(0x0f3314), 0x225c2b);
        assert_eq!(cc.fg(0x7d9bff), 0xd77757);
        // A blue-grey surface turns neutral; syntax colours stay.
        let g = cc.bg(0x1b2030);
        assert_eq!((g >> 16) & 0xff, g & 0xff);
        assert_eq!(cc.fg(0xe48fd0), 0xe48fd0);
        let lt = ColourMap::new(Content::Light);
        assert!(is_light(lt.bg(0x1c1c1c)) && !is_light(lt.fg(0xd0d0d0)));
        assert!(!is_light(lt.fg(0x87d787)));
        assert_eq!(Content::of("Daylight", &Appearance::named("Daylight").unwrap()), Content::Light);
        assert_eq!(Content::of("Claude Code", &Appearance::named("Claude Code").unwrap()), Content::ClaudeCode);
    }

    #[test]
    fn text_colours_take_the_texts_places_and_contrast_holds_text_off_the_background() {
        use crate::markup::{ADD_BG, FG_ASSISTANT, HL_FLAG, HL_KW, HL_STR};
        let ground = 0x111617;
        let tokyo = TextColours::named("tokyo night", false).unwrap();
        assert!(TextColours::named("Tokyo Night", true).is_none(), "a dark palette isn't offered for light themes");
        let m = ColourMap::new(Content::Own).with_text(Some(*tokyo), Contrast::Normal, ground);
        assert_eq!((m.fg(HL_KW), m.fg(HL_STR), m.fg(FG_ASSISTANT), m.bg(ADD_BG)), (0xbb9af7, 0x9ece6a, 0xc0caf5, 0x20303b));
        // What isn't text keeps the theme's colours: the brand, overlay titles (not the flags).
        assert_eq!(m.fg(0x7d9bff), 0x7d9bff);
        assert_eq!(m.fg(0x9ab8ff), 0x9ab8ff);
        assert_eq!(m.fg(HL_FLAG), tokyo.flag);
        // Contrast: Tokyo Night's comments (about 2.9 : 1 here) brought up to 4.5 and 7, its hue
        // kept; text that has it already, untouched; lines and fills left alone.
        let comment = tokyo.comment;
        assert!(contrast_ratio(comment, ground) < 4.5);
        for (c, want) in [(Contrast::High, 4.5), (Contrast::Highest, 7.0)] {
            let m = ColourMap::new(Content::Own).with_text(Some(*tokyo), c, ground);
            let got = m.fg(crate::markup::HL_COMMENT);
            assert!(contrast_ratio(got, ground) >= want - 0.05, "{got:06x}");
            assert!(contrast_ratio(got, ground) < want + 0.5, "only as far as it takes: {got:06x}");
            assert!((to_hsl(got).0 - to_hsl(comment).0).abs() < 0.02, "same hue");
            assert_eq!(m.fg(FG_ASSISTANT), tokyo.text);
            assert_eq!(m.fg(0x39435a), 0x39435a);
            assert_eq!(m.fg(ON_FILL), ON_FILL, "dark on its own fill stays dark");
            assert_eq!(m.bg(ADD_BG), tokyo.add_bg);
        }
        // On a light background, darkened instead.
        let day = Appearance::named("Daylight").unwrap().background;
        let m = ColourMap::new(Content::Light).with_text(None, Contrast::Highest, day);
        assert!(contrast_ratio(m.fg(crate::markup::HL_COMMENT), day) >= 6.95);
        assert_eq!(Contrast::named(Some("High")), Contrast::High);
        assert_eq!(Contrast::named(None), Contrast::Normal);
    }

    #[test]
    fn every_text_colour_reads_on_its_kind_of_background() {
        // Some palettes are soft by design (Solarized); High contrast makes any of them readable.
        for t in TEXT_COLOURS {
            let ground = if t.light { 0xf2eef6 } else { 0x111617 };
            assert!(contrast_ratio(t.text, ground) >= 4.5, "{}: text", t.name);
            let high = ColourMap::new(if t.light { Content::Light } else { Content::Own }).with_text(Some(*t), Contrast::High, ground);
            for c in [crate::markup::HL_KW, crate::markup::HL_STR, crate::markup::HL_FN, crate::markup::HL_COMMENT, crate::markup::COL_DIM] {
                assert!(contrast_ratio(high.fg(c), ground) >= 4.45, "{}: {c:06x}", t.name);
            }
        }
    }

    #[test]
    fn hsl_round_trips() {
        for c in [0x68277f, 0x000000, 0xffffff, 0x3584e4, 0x161b26] {
            let (h, s, l) = to_hsl(c);
            let back = from_hsl(h, s, l);
            for sh in [0, 8, 16] {
                let (a, b) = ((c >> sh) & 0xff, (back >> sh) & 0xff);
                assert!((a as i32 - b as i32).abs() <= 1, "{c:06x} -> {back:06x}");
            }
        }
    }

    #[test]
    fn your_messages_are_plain_text_in_claude_codes_colours() {
        // (The table spells the values out; these are the ones the conversation uses.)
        for c in [crate::markup::COL_USER, crate::markup::COL_USER_WORK] {
            assert_eq!(claude_code(c), 0xdddddd, "{c:06x}");
        }
    }

    #[test]
    fn dark_presets_get_white_text_and_light_ones_dark() {
        for (name, a) in PRESETS {
            let want = if is_light(a.background) { 0x1c1b22 } else { 0xffffff };
            assert_eq!(palette(a).fg, want, "{name}");
        }
        assert!(PRESETS.iter().any(|(_, a)| is_light(a.background)), "Daylight is light");
        let light = Appearance { background: 0xf2eef6, bars: 0xe3dbea, accent: 0x813d9c, opacity: 96 };
        assert_eq!(palette(&light).fg, 0x1c1b22);
    }

    #[test]
    fn opacity_is_clamped_and_bars_are_more_opaque() {
        let p = palette(&Appearance { opacity: 5, ..Appearance::default() });
        assert!((p.body_alpha - 0.40).abs() < 1e-6);
        assert!(p.bars_alpha > p.body_alpha);
    }

    #[test]
    fn the_terminals_text_colours_are_drawn_as_they_are() {
        use crate::markup::{ADD_BG, FG_ASSISTANT, HL_KW, HL_STR};
        let p = crate::terminal::palette(true);
        for (light, ground, content) in [(false, 0x111617, Content::Own), (true, 0xf2eef6, Content::Light)] {
            let t = chosen_text(Some("terminal"), light, content, &[]).unwrap();
            assert!(t.raw && t.name == TERMINAL);
            // Highest contrast asked for, and still the terminal's own.
            let m = ColourMap::new(content).with_text(Some(t), Contrast::Highest, ground);
            assert_eq!((m.fg(HL_KW), m.fg(HL_STR)), (p[5], p[2]));
            assert_eq!(m.plain(0xd0d0d0), if light { 0x000000 } else { 0xffffff });
            assert_eq!(m.fg(FG_ASSISTANT), t.text);
            assert_eq!(m.bg(ADD_BG), t.add_bg);
        }
    }

    #[test]
    fn ones_own_text_colours_start_from_a_set_and_take_their_roles() {
        use crate::markup::{HL_KW, HL_STR};
        let own = TextColours::own(Content::Own, false);
        let mine = vec![("keyword".to_string(), 0x123456), ("removed_text".to_string(), 0xabcdef), ("nonsense".to_string(), 0x111111)];
        let t = chosen_text(Some("Custom"), false, Content::Own, &mine).unwrap();
        assert_eq!((t.keyword, t.del_fg, t.string, t.name, t.raw), (0x123456, 0xabcdef, own.string, CUSTOM, false));
        // Every role in ROLES' order, and back.
        let mut u = t;
        for (i, c) in (0..17u32).map(|i| 0x010101 * (i + 1)).enumerate() {
            u.set_role(i, c);
        }
        assert_eq!(u.roles().to_vec(), (0..17u32).map(|i| 0x010101 * (i + 1)).collect::<Vec<_>>());
        // The theme's own, as a set, is what the theme draws.
        let m = ColourMap::new(Content::Own);
        assert_eq!((own.keyword, own.string), (m.fg(HL_KW), m.fg(HL_STR)));
        assert!(chosen_text(None, false, Content::Own, &mine).is_none());
        assert_eq!(chosen_text(Some(TEXT_COLOURS[0].name), TEXT_COLOURS[0].light, Content::Own, &[]), Some(TEXT_COLOURS[0]));
    }

    #[test]
    fn hex_and_hsv_round_trips() {
        assert_eq!(parse_hex("#1b2b4a"), Some(0x1b2b4a));
        assert_eq!(parse_hex(" 1B2B4A "), Some(0x1b2b4a));
        assert_eq!(parse_hex("#abc"), Some(0xaabbcc));
        for bad in ["", "#12345", "#+12345", "#1234567", "#ggg", "blue"] {
            assert_eq!(parse_hex(bad), None, "{bad}");
        }
        assert_eq!(hex(0x01ab0f), "#01ab0f");
        for c in [0x68277f, 0x000000, 0xffffff, 0x3584e4, 0x161b26, 0x7f7f7f, 0xff0000, 0xff00ff] {
            let (h, s, v) = to_hsv(c);
            assert!((0.0..1.0).contains(&h) && (0.0..=1.0).contains(&s) && (0.0..=1.0).contains(&v));
            assert_eq!(from_hsv(h, s, v), c, "{c:06x}");
        }
    }

    #[test]
    fn ones_own_theme_is_custom_and_defaults_to_crud_codes() {
        let mine = Appearance { background: 0x202020, bars: 0x101010, accent: 0xff8800, opacity: 100 };
        assert_eq!(Appearance::of("custom", Some(mine)), Some(mine));
        assert_eq!(Appearance::of("Custom", None), Some(Appearance::default()));
        assert_eq!(Appearance::of("Midnight", Some(mine)), Appearance::named("Midnight"));
        assert_eq!(Appearance::of("nothing", Some(mine)), None);
    }
}
