//! Window theming: a glass window whose colours all derive from four choices — background,
//! title-bar colour, accent and opacity — with named presets. The approach is AzVPNlx's
//! (~/Github/AzVPNlx src/theme.rs), written fresh for an SDL window: text switches to dark on light
//! colours, and dividers and surfaces are shades of the background, so any choice stays coherent.
//!
//! The theme dresses the window (glass, title bar, tabs, buttons). The conversation itself keeps
//! crud-cli's own palette (ui.rs), which is tuned for dark backgrounds.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Appearance {
    pub background: u32,
    pub bars: u32,
    pub accent: u32,
    /// Opacity of the main surface in percent; the title bar is a little more opaque.
    pub opacity: u8,
}

pub const MIN_OPACITY: u8 = 40;

/// Named starting points; the first is the default (crud-cli's own blue).
pub const PRESETS: &[(&str, Appearance)] = &[
    ("crud-cli", Appearance { background: 0x161b26, bars: 0x10141c, accent: 0x7d9bff, opacity: 94 }),
    ("Dark glass", Appearance { background: 0x1d1e25, bars: 0x141519, accent: 0x3584e4, opacity: 92 }),
    ("Midnight", Appearance { background: 0x1b2b4a, bars: 0x111a2c, accent: 0x62a0ea, opacity: 92 }),
    ("Thurston", Appearance { background: 0x1d3b2a, bars: 0x122219, accent: 0x57e389, opacity: 92 }),
    ("Graphite", Appearance { background: 0x2d2d33, bars: 0x1c1c20, accent: 0xc061cb, opacity: 94 }),
    ("Azure", Appearance { background: 0x68277f, bars: 0x18191f, accent: 0xb06ad0, opacity: 92 }),
];

impl Default for Appearance {
    fn default() -> Self {
        PRESETS[0].1
    }
}

impl Appearance {
    /// A preset by name (case-insensitive).
    pub fn named(name: &str) -> Option<Appearance> {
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

fn from_hsl(h: f64, s: f64, l: f64) -> u32 {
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
    fn dark_presets_get_white_text_and_light_ones_dark() {
        for (name, a) in PRESETS {
            assert_eq!(palette(a).fg, 0xffffff, "{name}");
        }
        let light = Appearance { background: 0xf2eef6, bars: 0xe3dbea, accent: 0x813d9c, opacity: 96 };
        assert_eq!(palette(&light).fg, 0x1c1b22);
    }

    #[test]
    fn opacity_is_clamped_and_bars_are_more_opaque() {
        let p = palette(&Appearance { opacity: 5, ..Appearance::default() });
        assert!((p.body_alpha - 0.40).abs() < 1e-6);
        assert!(p.bars_alpha > p.body_alpha);
    }
}
