//! Keys and modifiers as the UI sees them (no SDL here, so the editor and its tests don't need it).

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    /// A printable key pressed with Ctrl or Alt (lower-case), e.g. Ctrl+C is `Char('c')`.
    Char(char),
    Enter,
    Esc,
    Tab,
    Backspace,
    Del,
    Insert,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PgUp,
    PgDown,
    F(u8),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub sup: bool,
}

