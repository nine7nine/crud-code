//! Crud-Code's robot: one pixel grid for the conversation header, the window's icon and the
//! packaged icons (scripts/icons.py reads `ART` from this file).
//!
//! In the header the robot spans `COLS`×`ROWS` cells. Each of those cells holds a private-use
//! character (`BASE`…) that the sprite code draws as its slice of the robot at the cell's exact
//! size, so it stays crisp at any font size, in the account's colour like any other text.

/// `#` is the robot; anything else is see-through (the screen, the eyes' surround, the chin's
/// dots).
pub const ART: [&str; 19] = [
    "......###......###......",
    "......###......###......",
    ".......#........#.......",
    "...##################...",
    "..####################..",
    "..##................##..",
    "..##...##......##...##..",
    "####...##......##...####",
    "####................####",
    "####.....#..........####",
    "####......#.........####",
    "..##.....#..###.....##..",
    "..##................##..",
    "..####################..",
    "..############.#.#.###..",
    "..####################..",
    "...##################...",
    ".....###........###.....",
    ".....###........###.....",
];
pub const W: usize = 24;
pub const H: usize = ART.len();

/// The header's robot: this many cells across and down.
pub const COLS: usize = 8;
pub const ROWS: usize = 3;
/// The first of its private-use characters (row by row).
pub const BASE: u32 = 0xF8C0;

/// The robot's pixel at (x, y).
pub fn on(x: usize, y: usize) -> bool {
    ART.get(y).is_some_and(|r| r.as_bytes().get(x) == Some(&b'#'))
}

/// The character for the header cell at (row, col).
pub fn cell(row: usize, col: usize) -> char {
    char::from_u32(BASE + (row * COLS + col) as u32).unwrap_or(' ')
}

/// The header's rows of robot characters.
pub fn header_rows() -> [String; ROWS] {
    std::array::from_fn(|r| (0..COLS).map(|c| cell(r, c)).collect())
}

/// Whether `ch` is one of the robot's cells.
pub fn is_cell(ch: char) -> bool {
    (BASE..BASE + (ROWS * COLS) as u32).contains(&(ch as u32))
}

/// The alpha bitmap of robot cell `ch` for a `w`×`h` cell: the robot fills the cells' height
/// (or width, whichever runs out first), from the left, centred up and down. Edges are rounded
/// to whole pixels in the robot's own frame, so neighbouring cells meet without seams.
pub fn draw_cell(ch: char, w: usize, h: usize) -> Option<Vec<u8>> {
    if !is_cell(ch) || w == 0 || h == 0 {
        return None;
    }
    let i = (ch as u32 - BASE) as usize;
    let (row, col) = (i / COLS, i % COLS);
    let (rw, rh) = ((COLS * w) as f32, (ROWS * h) as f32);
    let s = (rw / W as f32).min(rh / H as f32);
    let oy = ((rh - H as f32 * s) / 2.0).floor();
    let (cx, cy) = ((col * w) as i32, (row * h) as i32);
    let mut a = vec![0u8; w * h];
    for y in 0..H {
        let (y0, y1) = ((oy + y as f32 * s).round() as i32 - cy, (oy + (y + 1) as f32 * s).round() as i32 - cy);
        if y1 <= 0 || y0 >= h as i32 {
            continue;
        }
        for x in (0..W).filter(|&x| on(x, y)) {
            let (x0, x1) = ((x as f32 * s).round() as i32 - cx, ((x + 1) as f32 * s).round() as i32 - cx);
            for py in y0.max(0)..y1.min(h as i32) {
                for px in x0.max(0)..x1.min(w as i32) {
                    a[py as usize * w + px as usize] = 255;
                }
            }
        }
    }
    Some(a)
}

/// The app icon as RGBA, `n`×`n`: the robot in `fg` on a rounded dark tile (the same layout as
/// packaging/crud-code.svg: a 32-unit tile, the robot at (4, 6)).
pub fn icon_rgba(n: usize, fg: u32) -> Vec<u8> {
    const TILE: u32 = 0x10131a;
    let k = n as f32 / 32.0;
    let rad = 6.0 * k;
    let mut px = vec![0u8; n * n * 4];
    let rgb = |c: u32| [(c >> 16) as u8, (c >> 8) as u8, c as u8];
    for y in 0..n {
        for x in 0..n {
            // Inside the tile's rounded corners (sampled at the pixel's centre).
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let (dx, dy) = ((rad - fx).max(fx - (n as f32 - rad)).max(0.0), (rad - fy).max(fy - (n as f32 - rad)).max(0.0));
            if dx * dx + dy * dy > rad * rad {
                continue;
            }
            let (ux, uy) = (fx / k - 4.0, fy / k - 6.0);
            let lit = ux >= 0.0 && uy >= 0.0 && on(ux as usize, uy as usize);
            let [r, g, b] = rgb(if lit { fg } else { TILE });
            px[(y * n + x) * 4..][..4].copy_from_slice(&[r, g, b, 255]);
        }
    }
    px
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_art_is_a_rectangle_and_symmetric_but_for_the_face_and_chin() {
        assert!(ART.iter().all(|r| r.len() == W));
        // Antennas, ears, outline and feet mirror; the prompt (>_) and the chin's dots don't.
        for (y, r) in ART.iter().enumerate() {
            if (9..=11).contains(&y) || y == 14 {
                continue;
            }
            let b = r.as_bytes();
            assert!((0..W).all(|x| b[x] == b[W - 1 - x]), "row {y} isn't symmetric");
        }
    }

    #[test]
    fn the_header_cells_tile_the_whole_robot() {
        let (w, h) = (10, 19);
        // Stitch the cells back together: every robot pixel's centre is lit, nothing else is.
        let (rw, rh) = (COLS * w, ROWS * h);
        let mut full = vec![0u8; rw * rh];
        for r in 0..ROWS {
            for c in 0..COLS {
                let a = draw_cell(cell(r, c), w, h).unwrap();
                for y in 0..h {
                    full[(r * h + y) * rw + c * w..][..w].copy_from_slice(&a[y * w..][..w]);
                }
            }
        }
        let s = (rw as f32 / W as f32).min(rh as f32 / H as f32);
        let oy = ((rh as f32 - H as f32 * s) / 2.0).floor();
        for y in 0..H {
            for x in 0..W {
                let (px, py) = (((x as f32 + 0.5) * s) as usize, (oy + (y as f32 + 0.5) * s) as usize);
                assert_eq!(full[py * rw + px] == 255, on(x, y), "pixel ({x}, {y})");
            }
        }
        assert!(draw_cell('a', w, h).is_none());
        assert_eq!(header_rows()[0].chars().count(), COLS);
    }

    #[test]
    fn the_icon_has_the_robot_on_a_tile_with_clear_corners() {
        let n = 64;
        let px = icon_rgba(n, 0x7d9bff);
        let at = |x: usize, y: usize| &px[(y * n + x) * 4..][..4];
        assert_eq!(at(0, 0)[3], 0, "the corner is see-through");
        assert_eq!(at(n / 2, 1), &[0x10, 0x13, 0x1a, 255]);
        // The left antenna's knob: robot (6, 0) is at icon units (10, 6), pixel (20, 12) at 64.
        assert_eq!(at(21, 13), &[0x7d, 0x9b, 0xff, 255]);
    }
}
