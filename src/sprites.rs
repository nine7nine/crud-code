//! Box-drawing and block characters drawn by code at the exact cell size.
//!
//! Font glyphs for these rarely fill the cell exactly, so borders show gaps and the header sprite
//! (▐▛███▜▌) shows seams. Terminals draw them themselves; so does this. Each returns an alpha
//! bitmap of the cell(s); the renderer tints it with the cell's foreground.

/// Whether `ch` is drawn here rather than from a font.
pub fn is_sprite(ch: char) -> bool {
    matches!(ch as u32, 0x2500..=0x254B | 0x2574..=0x257B | 0x256D..=0x2570 | 0x2580..=0x259F | 0x23BF) || crate::robot::is_cell(ch)
}

/// Line weights for the four arms of a box-drawing character: (left, right, up, down);
/// 0 none, 1 light, 2 heavy.
fn arms(ch: char) -> Option<[u8; 4]> {
    Some(match ch {
        '─' => [1, 1, 0, 0],
        '━' => [2, 2, 0, 0],
        '│' => [0, 0, 1, 1],
        '┃' => [0, 0, 2, 2],
        '┌' => [0, 1, 0, 1],
        '┐' => [1, 0, 0, 1],
        '└' => [0, 1, 1, 0],
        // ⎿ (the official CLI's result lead): no font draws it at cell size.
        '⎿' => [0, 1, 1, 0],
        '┘' => [1, 0, 1, 0],
        '├' => [0, 1, 1, 1],
        '┤' => [1, 0, 1, 1],
        '┬' => [1, 1, 0, 1],
        '┴' => [1, 1, 1, 0],
        '┼' => [1, 1, 1, 1],
        '┏' => [0, 2, 0, 2],
        '┓' => [2, 0, 0, 2],
        '┗' => [0, 2, 2, 0],
        '┛' => [2, 0, 2, 0],
        '┣' => [0, 2, 2, 2],
        '┫' => [2, 0, 2, 2],
        '┳' => [2, 2, 0, 2],
        '┻' => [2, 2, 2, 0],
        '╋' => [2, 2, 2, 2],
        '╴' => [1, 0, 0, 0],
        '╵' => [0, 0, 1, 0],
        '╶' => [0, 1, 0, 0],
        '╷' => [0, 0, 0, 1],
        '╸' => [2, 0, 0, 0],
        '╹' => [0, 0, 2, 0],
        '╺' => [0, 2, 0, 0],
        '╻' => [0, 0, 0, 2],
        _ => return None,
    })
}

struct Bmp {
    w: usize,
    h: usize,
    a: Vec<u8>,
}

impl Bmp {
    fn new(w: usize, h: usize) -> Bmp {
        Bmp { w, h, a: vec![0; w * h] }
    }
    /// Fill [x0, x1) × [y0, y1) (clipped) with alpha `v`.
    fn rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, v: u8) {
        let (x0, x1) = (x0.max(0) as usize, (x1.max(0) as usize).min(self.w));
        let (y0, y1) = (y0.max(0) as usize, (y1.max(0) as usize).min(self.h));
        for y in y0..y1 {
            for x in x0..x1 {
                self.a[y * self.w + x] = self.a[y * self.w + x].max(v);
            }
        }
    }
}

/// The stroke thickness for a light line in a cell `h` pixels tall.
fn light(h: usize) -> i32 {
    ((h as f32 / 18.0).round() as i32).max(1)
}

/// Draw `ch` into a `w`×`h` alpha bitmap (None: not ours).
pub fn draw(ch: char, w: usize, h: usize) -> Option<Vec<u8>> {
    if crate::robot::is_cell(ch) {
        return crate::robot::draw_cell(ch, w, h);
    }
    let mut b = Bmp::new(w, h);
    let (wi, hi) = (w as i32, h as i32);
    let t1 = light(h);
    let thick = |weight: u8| if weight == 2 { t1 * 2 + (t1 == 1) as i32 } else { t1 };
    if let Some([l, r, u, d]) = arms(ch) {
        // The vertical stroke's x and the horizontal stroke's y, centred in the cell.
        let tv = thick(u.max(d));
        let th = thick(l.max(r));
        let vx = (wi - tv) / 2;
        let hy = (hi - th) / 2;
        // Horizontal arms reach the far side of the vertical stroke so junctions close.
        let (hx_mid0, hx_mid1) = (vx, vx + tv);
        let (vy_mid0, vy_mid1) = (hy, hy + th);
        if l > 0 {
            let t = thick(l);
            let y = (hi - t) / 2;
            b.rect(0, y, if u + d > 0 { hx_mid1 } else { wi / 2 + t / 2 + 1 }, y + t, 255);
        }
        if r > 0 {
            let t = thick(r);
            let y = (hi - t) / 2;
            b.rect(if u + d > 0 { hx_mid0 } else { wi / 2 - t / 2 }, y, wi, y + t, 255);
        }
        if u > 0 {
            let t = thick(u);
            let x = (wi - t) / 2;
            b.rect(x, 0, x + t, if l + r > 0 { vy_mid1 } else { hi / 2 + t / 2 + 1 }, 255);
        }
        if d > 0 {
            let t = thick(d);
            let x = (wi - t) / 2;
            b.rect(x, if l + r > 0 { vy_mid0 } else { hi / 2 - t / 2 }, x + t, hi, 255);
        }
        return Some(b.a);
    }
    match ch {
        // Rounded corners, each drawn towards its own arms (mirroring a bitmap would move the
        // strokes a pixel off the straight lines' when the cell's width is odd after the stroke).
        '╭' => arc(&mut b, t1, 1, 1),
        '╮' => arc(&mut b, t1, -1, 1),
        '╰' => arc(&mut b, t1, 1, -1),
        '╯' => arc(&mut b, t1, -1, -1),
        '▀' => b.rect(0, 0, wi, hi / 2, 255),
        '▁'..='▇' => {
            let n = ch as i32 - '▁' as i32 + 1;
            b.rect(0, hi - (hi * n + 4) / 8, wi, hi, 255)
        }
        '█' => b.rect(0, 0, wi, hi, 255),
        '▉'..='▏' => {
            let n = 8 - (ch as i32 - '▉' as i32 + 1);
            b.rect(0, 0, (wi * n + 4) / 8, hi, 255)
        }
        '▐' => b.rect(wi / 2, 0, wi, hi, 255),
        '░' => b.rect(0, 0, wi, hi, 64),
        '▒' => b.rect(0, 0, wi, hi, 128),
        '▓' => b.rect(0, 0, wi, hi, 192),
        '▔' => b.rect(0, 0, wi, (hi + 4) / 8, 255),
        '▕' => b.rect(wi - (wi + 4) / 8, 0, wi, hi, 255),
        '▖'..='▟' => {
            // Quadrants as bits: 1 upper-left, 2 upper-right, 4 lower-left, 8 lower-right.
            let q = match ch {
                '▖' => 4,
                '▗' => 8,
                '▘' => 1,
                '▙' => 1 | 4 | 8,
                '▚' => 1 | 8,
                '▛' => 1 | 2 | 4,
                '▜' => 1 | 2 | 8,
                '▝' => 2,
                '▞' => 2 | 4,
                _ => 2 | 4 | 8, // ▟
            };
            let (mx, my) = (wi / 2, hi / 2);
            if q & 1 != 0 {
                b.rect(0, 0, mx, my, 255);
            }
            if q & 2 != 0 {
                b.rect(mx, 0, wi, my, 255);
            }
            if q & 4 != 0 {
                b.rect(0, my, mx, hi, 255);
            }
            if q & 8 != 0 {
                b.rect(mx, my, wi, hi, 255);
            }
        }
        _ => {
            // Anything else in the ranges (dashes, doubles): leave it to the font.
            return None;
        }
    }
    Some(b.a)
}

/// A rounded corner whose arms point `hx` (1 right, -1 left) and `vy` (1 down, -1 up): a quarter
/// circle, antialiased, meeting the straight strokes of ─ and │ exactly.
fn arc(b: &mut Bmp, t: i32, hx: i32, vy: i32) {
    let (wi, hi) = (b.w as i32, b.h as i32);
    // The straight lines' strokes: x in [sx, sx + t), y in [sy, sy + t); their centres.
    let (sx, sy) = ((wi - t) / 2, (hi - t) / 2);
    let tf = t as f32;
    let (cx, cy) = (sx as f32 + tf / 2.0, sy as f32 + tf / 2.0);
    let reach_x = if hx > 0 { wi as f32 - cx } else { cx };
    let reach_y = if vy > 0 { hi as f32 - cy } else { cy };
    let r = reach_x.min(reach_y).max(1.0);
    let (ox, oy) = (cx + hx as f32 * r, cy + vy as f32 * r);
    for y in 0..b.h {
        for x in 0..b.w {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            if (px - ox) * hx as f32 > 0.0 || (py - oy) * vy as f32 > 0.0 {
                continue;
            }
            let d = ((px - ox).powi(2) + (py - oy).powi(2)).sqrt();
            let v = ((tf / 2.0 + 0.5 - (d - r).abs()).clamp(0.0, 1.0) * 255.0) as u8;
            let i = y * b.w + x;
            b.a[i] = b.a[i].max(v);
        }
    }
    // Straight runs from the arc's ends to the cell's edges.
    if vy > 0 {
        b.rect(sx, oy.floor() as i32, sx + t, hi, 255);
    } else {
        b.rect(sx, 0, sx + t, oy.ceil() as i32, 255);
    }
    if hx > 0 {
        b.rect(ox.floor() as i32, sy, wi, sy + t, 255);
    } else {
        b.rect(0, sy, ox.ceil() as i32, sy + t, 255);
    }
}

/// A missing character's box: a hollow rectangle in its cells, so it shows rather than vanishing.
pub fn tofu(w: usize, h: usize) -> Vec<u8> {
    let mut b = Bmp::new(w, h);
    let (wi, hi) = (w as i32, h as i32);
    let t = light(h);
    let (x0, x1) = (wi / 6, wi - wi / 6);
    let (y0, y1) = (hi / 5, hi - hi / 6);
    b.rect(x0, y0, x1, y0 + t, 200);
    b.rect(x0, y1 - t, x1, y1, 200);
    b.rect(x0, y0, x0 + t, y1, 200);
    b.rect(x1 - t, y0, x1, y1, 200);
    b.a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn horizontal_and_vertical_lines_meet_the_cell_edges() {
        let (w, h) = (10, 19);
        let hl = draw('─', w, h).unwrap();
        let vl = draw('│', w, h).unwrap();
        let row = (h - light(h) as usize) / 2;
        assert!(hl[row * w] == 255 && hl[row * w + w - 1] == 255);
        let col = (w - light(h) as usize) / 2;
        assert!(vl[col] == 255 && vl[(h - 1) * w + col] == 255);
    }

    #[test]
    fn a_rounded_corner_joins_its_neighbours() {
        let (w, h) = (10, 19);
        let c = draw('╭', w, h).unwrap();
        let t = light(h) as usize;
        // Its right edge lines up with ─, its bottom edge with │.
        let row = (h - t) / 2;
        let col = (w - t) / 2;
        assert!(c[row * w + w - 1] > 128, "right arm");
        assert!(c[(h - 1) * w + col] > 128, "bottom arm");
        // ╯ is ╭ turned around.
        let d = draw('╯', w, h).unwrap();
        assert!(d[row * w] > 128 && d[col] > 128);
    }

    #[test]
    fn every_corner_meets_the_lines_on_the_same_pixels() {
        for (w, h) in [(10, 19), (9, 18), (11, 22), (8, 16)] {
            let v = draw('│', w, h).unwrap();
            let hl = draw('─', w, h).unwrap();
            for corner in ['╭', '╮', '╰', '╯'] {
                let c = draw(corner, w, h).unwrap();
                let (down, right) = (matches!(corner, '╭' | '╮'), matches!(corner, '╭' | '╰'));
                // The column it reaches the top or bottom edge on is │'s column.
                let edge_row = if down { h - 1 } else { 0 };
                for x in 0..w {
                    assert_eq!(c[edge_row * w + x] > 128, v[edge_row * w + x] > 128, "{corner} {w}x{h} column {x}");
                }
                // The row it reaches the side edge on is ─'s row.
                let edge_col = if right { w - 1 } else { 0 };
                for y in 0..h {
                    assert_eq!(c[y * w + edge_col] > 128, hl[y * w + edge_col] > 128, "{corner} {w}x{h} row {y}");
                }
            }
        }
    }

    #[test]
    fn quadrants_tile_the_full_block() {
        let (w, h) = (9, 19);
        let full = draw('█', w, h).unwrap();
        let a = draw('▛', w, h).unwrap();
        let b = draw('▗', w, h).unwrap();
        for i in 0..w * h {
            assert_eq!(a[i].max(b[i]), full[i]);
        }
    }
}
