//! The tray icon (#48): the web UI's padlock tile, coloured by state, with a bar
//! along the bottom for the time left. Drawn in code (4×4 supersampled) so the
//! tray stays a dependency-free static binary. Shapes are laid out on a 44×44
//! grid and scaled to each size the panel may ask for.

/// What the icon shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum IconKind {
    /// Time left; `fraction` of today's limit (None = unknown, no bar).
    Normal { fraction: Option<f32> },
    /// 15 minutes or less left, or the agent warns.
    Low { fraction: Option<f32> },
    /// The last minutes: the number instead of the padlock (1–9).
    LastMinutes(u8),
    Locked,
    Unlimited,
    /// No word from the agent.
    Offline,
}

const BLUE: u32 = 0x2563eb;
const AMBER: u32 = 0xd97706;
const RED: u32 = 0xdc2626;
const GREEN: u32 = 0x16a34a;
const GREY: u32 = 0x52525b;
const WHITE: u32 = 0xffffff;
const PALE: u32 = 0xd4d4d8;

/// Sizes offered to the panel, which picks the closest.
pub const SIZES: [usize; 3] = [22, 32, 48];

/// SNI pixmaps: (width, height, ARGB32 in network byte order).
pub fn pixmaps(kind: IconKind) -> Vec<(i32, i32, Vec<u8>)> {
    SIZES.iter().map(|&s| (s as i32, s as i32, render(kind, s))).collect()
}

type Rgb = u32;

/// Colour at a point of the 44×44 design, `None` = transparent.
fn paint(kind: IconKind, x: f32, y: f32) -> Option<Rgb> {
    if !in_round_rect(x, y, 0.0, 0.0, 44.0, 44.0, 9.0) {
        return None;
    }
    let (tile, fraction, fg) = match kind {
        IconKind::Normal { fraction } => (BLUE, fraction, WHITE),
        IconKind::Low { fraction } => (AMBER, fraction, WHITE),
        IconKind::LastMinutes(_) => (RED, None, WHITE),
        IconKind::Locked => (RED, None, WHITE),
        IconKind::Unlimited => (GREEN, None, WHITE),
        IconKind::Offline => (GREY, None, PALE),
    };
    if let IconKind::LastMinutes(n) = kind {
        return Some(if in_digit(n, x, y) { fg } else { tile });
    }
    // without a bar the padlock sits a little lower, centred
    let dy = if fraction.is_some() { 0.0 } else { 2.0 };
    if in_round_rect(x, y, 13.0, 19.0 + dy, 18.0, 13.0, 2.5) || in_shackle(x, y - dy) {
        return Some(fg);
    }
    if let Some(f) = fraction
        && in_round_rect(x, y, 5.0, 36.0, 34.0, 4.0, 2.0)
    {
        let filled = 5.0 + 34.0 * f.clamp(0.0, 1.0);
        return Some(if x <= filled { fg } else { darken(tile) });
    }
    Some(tile)
}

fn darken(c: Rgb) -> Rgb {
    let ch = |s: u32| ((c >> s & 0xff) * 45 / 100) << s;
    ch(16) | ch(8) | ch(0)
}

fn in_round_rect(x: f32, y: f32, rx: f32, ry: f32, w: f32, h: f32, r: f32) -> bool {
    if x < rx || y < ry || x > rx + w || y > ry + h {
        return false;
    }
    let cx = x.clamp(rx + r, rx + w - r);
    let cy = y.clamp(ry + r, ry + h - r);
    (x - cx).powi(2) + (y - cy).powi(2) <= r * r
}

/// The padlock's shackle: an upside-down U, stroke 3, legs at x 17 and 27.
fn in_shackle(x: f32, y: f32) -> bool {
    const HALF: f32 = 1.5;
    let (cx, cy, r) = (22.0, 15.0, 5.0);
    if y <= cy {
        let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
        (d - r).abs() <= HALF
    } else {
        y <= 20.0 && ((x - (cx - r)).abs() <= HALF || (x - (cx + r)).abs() <= HALF)
    }
}

/// 3×5 digits for the last minutes, each cell 5 units.
const DIGITS: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b010, 0b010, 0b010],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
];

fn in_digit(n: u8, x: f32, y: f32) -> bool {
    const CELL: f32 = 5.0;
    let (x0, y0) = (22.0 - 1.5 * CELL, 22.0 - 2.5 * CELL);
    let (col, row) = (((x - x0) / CELL).floor(), ((y - y0) / CELL).floor());
    if !(0.0..3.0).contains(&col) || !(0.0..5.0).contains(&row) {
        return false;
    }
    DIGITS[(n.min(9)) as usize][row as usize] >> (2 - col as usize) & 1 == 1
}

pub fn render(kind: IconKind, size: usize) -> Vec<u8> {
    const SS: usize = 4;
    let scale = 44.0 / size as f32;
    let mut out = Vec::with_capacity(size * size * 4);
    for py in 0..size {
        for px in 0..size {
            let (mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32);
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = (px as f32 + (sx as f32 + 0.5) / SS as f32) * scale;
                    let y = (py as f32 + (sy as f32 + 0.5) / SS as f32) * scale;
                    if let Some(c) = paint(kind, x, y) {
                        r += c >> 16 & 0xff;
                        g += c >> 8 & 0xff;
                        b += c & 0xff;
                        n += 1;
                    }
                }
            }
            let argb = if n == 0 {
                0
            } else {
                let a = n * 255 / (SS * SS) as u32;
                a << 24 | (r / n) << 16 | (g / n) << 8 | (b / n)
            };
            out.extend_from_slice(&argb.to_be_bytes());
        }
    }
    out
}

/// What the icon shows for a state. `remaining` and `limit` in seconds.
pub fn kind_for(enforce: &str, offline: bool, unlimited: bool, remaining: i64, limit: Option<u64>) -> IconKind {
    if offline {
        return IconKind::Offline;
    }
    if enforce == "lock" {
        return IconKind::Locked;
    }
    if unlimited {
        return IconKind::Unlimited;
    }
    // the server's minutes are rounded up: 540 s or less is "9m" and below
    if remaining > 0 && remaining <= 9 * 60 {
        return IconKind::LastMinutes(((remaining + 59) / 60).clamp(1, 9) as u8);
    }
    let fraction = limit.filter(|&l| l > 0).map(|l| remaining.max(0) as f32 / l as f32);
    if enforce == "warn" || remaining <= 15 * 60 {
        IconKind::Low { fraction }
    } else {
        IconKind::Normal { fraction }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(buf: &[u8], size: usize, x: usize, y: usize) -> u32 {
        let i = (y * size + x) * 4;
        u32::from_be_bytes([buf[i], buf[i + 1], buf[i + 2], buf[i + 3]])
    }

    #[test]
    fn every_size_has_the_right_length_and_transparent_corners() {
        for (w, h, data) in pixmaps(IconKind::Normal { fraction: Some(0.5) }) {
            assert_eq!(data.len(), (w * h * 4) as usize);
            assert_eq!(px(&data, w as usize, 0, 0) >> 24, 0, "corner is outside the rounded tile");
            assert_eq!(px(&data, w as usize, w as usize / 2, 3), 0xff00_0000 | BLUE, "top middle is tile blue");
        }
    }

    #[test]
    fn bar_fill_follows_the_fraction() {
        let s = 44; // 1:1 with the design grid
        let y = 38;
        let full = render(IconKind::Normal { fraction: Some(1.0) }, s);
        let empty = render(IconKind::Normal { fraction: Some(0.0) }, s);
        assert_eq!(px(&full, s, 30, y), 0xffff_ffff);
        assert_eq!(px(&empty, s, 30, y), 0xff00_0000 | darken(BLUE));
    }

    #[test]
    fn colours_per_state() {
        let mid = |k| px(&render(k, 44), 44, 4, 22) & 0xff_ffff;
        assert_eq!(mid(IconKind::Low { fraction: None }), AMBER);
        assert_eq!(mid(IconKind::Locked), RED);
        assert_eq!(mid(IconKind::Unlimited), GREEN);
        assert_eq!(mid(IconKind::Offline), GREY);
    }

    #[test]
    fn last_minutes_draw_the_digit() {
        // "1": the middle column is lit at the digit's mid height, the left one isn't
        let b = render(IconKind::LastMinutes(1), 44);
        assert_eq!(px(&b, 44, 22, 22) & 0xff_ffff, WHITE);
        assert_eq!(px(&b, 44, 16, 26) & 0xff_ffff, RED);
    }

    #[test]
    fn kind_for_maps_states() {
        assert_eq!(kind_for("allow", true, false, 3600, None), IconKind::Offline);
        assert_eq!(kind_for("lock", false, false, 0, None), IconKind::Locked);
        assert_eq!(kind_for("allow", false, true, 86400, None), IconKind::Unlimited);
        assert_eq!(kind_for("allow", false, false, 5100, Some(10800)), IconKind::Normal { fraction: Some(5100.0 / 10800.0) });
        assert_eq!(kind_for("allow", false, false, 600, Some(3600)), IconKind::Low { fraction: Some(600.0 / 3600.0) });
        assert_eq!(kind_for("warn", false, false, 1800, None), IconKind::Low { fraction: None });
        assert_eq!(kind_for("warn", false, false, 300, None), IconKind::LastMinutes(5));
        assert_eq!(kind_for("allow", false, false, 30, None), IconKind::LastMinutes(1));
        assert_eq!(kind_for("allow", false, false, 0, Some(3600)), IconKind::Low { fraction: Some(0.0) });
    }

    /// `ICON_DUMP=/dir cargo test -p tray dump_icons -- --ignored` writes every
    /// state at 48 px as PAM files, to look at the icons.
    #[test]
    #[ignore]
    fn dump_icons() {
        let dir = std::env::var("ICON_DUMP").expect("ICON_DUMP");
        let kinds = [
            ("normal", IconKind::Normal { fraction: Some(0.47) }),
            ("low", IconKind::Low { fraction: Some(0.12) }),
            ("last", IconKind::LastMinutes(5)),
            ("locked", IconKind::Locked),
            ("unlimited", IconKind::Unlimited),
            ("offline", IconKind::Offline),
        ];
        for (name, k) in kinds {
            for s in SIZES {
                let argb = render(k, s);
                let mut out = format!("P7\nWIDTH {s}\nHEIGHT {s}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n").into_bytes();
                for px in argb.chunks(4) {
                    out.extend_from_slice(&[px[1], px[2], px[3], px[0]]);
                }
                std::fs::write(format!("{dir}/{name}-{s}.pam"), out).unwrap();
            }
        }
    }
}
