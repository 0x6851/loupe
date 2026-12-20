//! Tray state icons: shipped multi-size `.ico` files plus crisp dynamic count
//! badges for `running` and `needs you` states.
//!
//! Never falls back to Windows' generic application icon: every state loads its
//! installed `.ico` from `<exe_dir>/icons/` (falling back to the compiled-in
//! bytes when run standalone), and active states render the live count directly
//! at the taskbar's icon size as a 32-bit BGRA DIB icon resource.
use std::path::{Path, PathBuf};

/// Shipped multi-size `.ico` files (installed beside `loupe-tray.exe` in `icons/`).
pub const ICON_IDLE: &[u8] = include_bytes!("../icons/tray-idle.ico");
pub const ICON_RUNNING: &[u8] = include_bytes!("../icons/tray-running.ico");
pub const ICON_NEEDS_YOU: &[u8] = include_bytes!("../icons/tray-needs-you.ico");
pub const ICON_ERROR: &[u8] = include_bytes!("../icons/tray-error.ico");

/// Visual state shown in the Windows notification area, matching the Omarchy bar widget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayVisual {
    /// No agents running or waiting (or still waiting for the first report): dim mark.
    Idle,
    /// At least one agent running and none needing you: lit mark with count.
    Running(usize),
    /// At least one agent needs you: alert crimson with count.
    NeedsYou(usize),
    /// Cannot see or read T3's database: full-strength alert icon.
    Broken,
}

impl TrayVisual {
    /// Base `.ico` filename installed under `<exe_dir>/icons/`.
    pub fn file_name(self) -> &'static str {
        match self {
            Self::Idle => "tray-idle.ico",
            Self::Running(_) => "tray-running.ico",
            Self::NeedsYou(_) => "tray-needs-you.ico",
            Self::Broken => "tray-error.ico",
        }
    }

    /// Compiled-in fallback `.ico` bytes for this state.
    pub fn embedded_ico(self) -> &'static [u8] {
        match self {
            Self::Idle => ICON_IDLE,
            Self::Running(_) => ICON_RUNNING,
            Self::NeedsYou(_) => ICON_NEEDS_YOU,
            Self::Broken => ICON_ERROR,
        }
    }
}

/// Locate an installed icon file beside the running executable (or in a source checkout).
pub fn find_icon_file(exe_dir: Option<&Path>, file_name: &str) -> Option<PathBuf> {
    let dir = exe_dir?;
    let sibling = dir.join("icons").join(file_name);
    if sibling.is_file() {
        return Some(sibling);
    }
    None
}

/// Extract the best-matching icon entry payload (DIB or PNG) from an `.ico` buffer for `target_px`.
pub fn extract_ico_entry(ico: &[u8], target_px: u32) -> Option<&[u8]> {
    if ico.len() < 6 {
        return None;
    }
    let reserved = u16::from_le_bytes([ico[0], ico[1]]);
    let kind = u16::from_le_bytes([ico[2], ico[3]]);
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    if reserved != 0 || kind != 1 || count == 0 || ico.len() < 6 + count * 16 {
        return None;
    }
    let mut best: Option<(u32, &[u8])> = None;
    for i in 0..count {
        let base = 6 + i * 16;
        let width = match ico[base] {
            0 => 256u32,
            w => u32::from(w),
        };
        let size = u32::from_le_bytes([
            ico[base + 8],
            ico[base + 9],
            ico[base + 10],
            ico[base + 11],
        ]) as usize;
        let offset = u32::from_le_bytes([
            ico[base + 12],
            ico[base + 13],
            ico[base + 14],
            ico[base + 15],
        ]) as usize;
        let Some(end) = offset.checked_add(size) else {
            continue;
        };
        if end > ico.len() || size < 40 {
            continue;
        }
        // Prefer exact match, then smallest size >= target, then largest available.
        let score = if width == target_px {
            0
        } else if width > target_px {
            width - target_px
        } else {
            1000 + (target_px - width)
        };
        if best.is_none_or(|(best_score, _)| score < best_score) {
            best = Some((score, &ico[offset..end]));
        }
    }
    best.map(|(_, data)| data)
}

/// Render a crisp 32-bit BGRA DIB icon resource (for `CreateIconFromResourceEx`) showing
/// the live count for `Running(n)` or `NeedsYou(n)` at `size` × `size` pixels.
///
/// Returns `None` for states without a count (`Idle`, `Broken`), which use the `.ico` files directly.
pub fn render_count_dib(visual: TrayVisual, size: u32) -> Option<Vec<u8>> {
    let (count, alert) = match visual {
        TrayVisual::Running(n) if n > 0 => (n, false),
        TrayVisual::NeedsYou(n) if n > 0 => (n, true),
        _ => return None,
    };
    let size = size.clamp(16, 64) as usize;
    let rgba = render_count_rgba(count, alert, size);
    Some(encode_dib(&rgba, size))
}

/// Render a `size` × `size` RGBA icon with a crisp pixel-aligned count badge.
pub fn render_count_rgba(count: usize, alert: bool, size: usize) -> Vec<u8> {
    // Design on a crisp 16×16 pixel grid and scale cleanly to any taskbar icon size (16/24/32/48).
    // At >= 24px we use a 24px or integer-scaled grid so every stroke stays sharp.
    let grid = 16usize;
    let mut base = vec![0u8; grid * grid * 4];

    let mut set = |x: usize, y: usize, rgba: [u8; 4]| {
        if x < grid && y < grid {
            let i = (y * grid + x) * 4;
            base[i..i + 4].copy_from_slice(&rgba);
        }
    };

    if alert {
        // Needs you: vivid crimson (#f04e5a) clipped-corner alert badge with dark rim and white count.
        let bg = [0xf0, 0x4e, 0x5a, 0xff];
        let rim = [0x18, 0x12, 0x18, 0xff];
        for y in 0..grid {
            for x in 0..grid {
                let dx = x.min(grid - 1 - x);
                let dy = y.min(grid - 1 - y);
                let corner = dx + dy;
                if corner < 2 {
                    continue;
                }
                if corner == 2 || x == 0 || y == 0 || x == grid - 1 || y == grid - 1 {
                    set(x, y, rim);
                } else {
                    set(x, y, bg);
                }
            }
        }
        draw_count_text(&mut set, count, [0xff, 0xff, 0xff, 0xff], false);
    } else {
        // Running: dark tile (#1c202e) with warm brass rim (#d4b06a), lit dot cue on the left,
        // and high-contrast warm cream count (#f6f1e0).
        let bg = [0x1c, 0x20, 0x2e, 0xff];
        let rim = [0xd4, 0xb0, 0x6a, 0xff];
        for y in 0..grid {
            for x in 0..grid {
                let corner = (x == 0 || x == grid - 1) && (y == 0 || y == grid - 1);
                if corner {
                    continue;
                }
                let on_edge = x == 0
                    || y == 0
                    || x == grid - 1
                    || y == grid - 1
                    || ((x == 1 || x == grid - 2) && (y == 1 || y == grid - 2));
                set(x, y, if on_edge { rim } else { bg });
            }
        }
        if count <= 9 {
            // Single digit: left column shows Loupe's lit dot-cell cue, right shows bold 5×7 count.
            let dot = [0xd4, 0xb0, 0x6a, 0xff];
            let dim = [0x5a, 0x60, 0x78, 0xff];
            for (dy, lit) in [(3usize, true), (6, true), (9, false), (12, false)] {
                let c = if lit { dot } else { dim };
                set(3, dy, c);
                set(4, dy, c);
                set(3, dy + 1, c);
                set(4, dy + 1, c);
            }
            draw_glyph_5x7(&mut set, count as u8, 7, 4, [0xf6, 0xf1, 0xe0, 0xff]);
        } else {
            draw_count_text(&mut set, count, [0xf6, 0xf1, 0xe0, 0xff], true);
        }
    }

    if size == grid {
        return base;
    }
    scale_nearest(&base, grid, size)
}

fn draw_count_text<F: FnMut(usize, usize, [u8; 4])>(
    set: &mut F,
    count: usize,
    color: [u8; 4],
    _compact: bool,
) {
    if count <= 9 {
        // Centered 5×7 bold digit inside 16×16 (x = 5..10, y = 4..11).
        draw_glyph_5x7(set, count as u8, 5, 4, color);
    } else if count <= 99 {
        // Two 4×7 digits with 1px gap: 9px wide, centered at x = 3..12 (left=3..7, right=8..12).
        let tens = (count / 10) as u8;
        let ones = (count % 10) as u8;
        draw_glyph_4x7(set, tens, 3, 4, color);
        draw_glyph_4x7(set, ones, 8, 4, color);
    } else {
        // 100+: crisp "9+" using 4×7 '9' and 5×5 '+' (total 10px wide, x = 3..13).
        draw_glyph_4x7(set, 9, 3, 4, color);
        draw_plus_5x5(set, 8, 5, color);
    }
}

/// Crisp 5×7 bitmap digits 0–9 for single-digit tray counts.
const DIGITS_5X7: [[u8; 7]; 10] = [
    [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110], // 0
    [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110], // 1
    [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111], // 2
    [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110], // 3
    [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010], // 4
    [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110], // 5
    [0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110], // 6
    [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000], // 7
    [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110], // 8
    [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110], // 9
];

/// Compact 4×7 bitmap digits 0–9 for two-digit tray counts (10–99).
const DIGITS_4X7: [[u8; 7]; 10] = [
    [0b0110, 0b1001, 0b1001, 0b1001, 0b1001, 0b1001, 0b0110], // 0
    [0b0010, 0b0110, 0b0010, 0b0010, 0b0010, 0b0010, 0b0111], // 1
    [0b0110, 0b1001, 0b0001, 0b0010, 0b0100, 0b1000, 0b1111], // 2
    [0b1110, 0b0001, 0b0001, 0b0110, 0b0001, 0b0001, 0b1110], // 3
    [0b1001, 0b1001, 0b1001, 0b1111, 0b0001, 0b0001, 0b0001], // 4
    [0b1111, 0b1000, 0b1110, 0b0001, 0b0001, 0b1001, 0b0110], // 5
    [0b0110, 0b1000, 0b1110, 0b1001, 0b1001, 0b1001, 0b0110], // 6
    [0b1111, 0b0001, 0b0010, 0b0010, 0b0100, 0b0100, 0b0100], // 7
    [0b0110, 0b1001, 0b1001, 0b0110, 0b1001, 0b1001, 0b0110], // 8
    [0b0110, 0b1001, 0b1001, 0b0111, 0b0001, 0b0001, 0b0110], // 9
];

fn draw_glyph_5x7<F: FnMut(usize, usize, [u8; 4])>(
    set: &mut F,
    digit: u8,
    ox: usize,
    oy: usize,
    color: [u8; 4],
) {
    let rows = DIGITS_5X7[(digit as usize).min(9)];
    for (y, bits) in rows.iter().enumerate() {
        for x in 0..5 {
            if (bits & (1 << (4 - x))) != 0 {
                set(ox + x, oy + y, color);
            }
        }
    }
}

fn draw_glyph_4x7<F: FnMut(usize, usize, [u8; 4])>(
    set: &mut F,
    digit: u8,
    ox: usize,
    oy: usize,
    color: [u8; 4],
) {
    let rows = DIGITS_4X7[(digit as usize).min(9)];
    for (y, bits) in rows.iter().enumerate() {
        for x in 0..4 {
            if (bits & (1 << (3 - x))) != 0 {
                set(ox + x, oy + y, color);
            }
        }
    }
}

fn draw_plus_5x5<F: FnMut(usize, usize, [u8; 4])>(
    set: &mut F,
    ox: usize,
    oy: usize,
    color: [u8; 4],
) {
    for i in 0..5 {
        set(ox + 2, oy + i, color);
        set(ox + i, oy + 2, color);
    }
}

fn scale_nearest(src: &[u8], src_size: usize, dst_size: usize) -> Vec<u8> {
    let mut dst = vec![0u8; dst_size * dst_size * 4];
    for y in 0..dst_size {
        let sy = (y * src_size) / dst_size;
        for x in 0..dst_size {
            let sx = (x * src_size) / dst_size;
            let si = (sy * src_size + sx) * 4;
            let di = (y * dst_size + x) * 4;
            dst[di..di + 4].copy_from_slice(&src[si..si + 4]);
        }
    }
    dst
}

/// Encode `size` × `size` RGBA pixels as a Win32 32-bit BGRA icon DIB resource
/// (`BITMAPINFOHEADER` + bottom-up BGRA XOR bitmap + 1-bpp AND mask).
fn encode_dib(rgba: &[u8], size: usize) -> Vec<u8> {
    let and_stride = (size.div_ceil(32)) * 4;
    let mut out = Vec::with_capacity(40 + size * size * 4 + and_stride * size);
    // BITMAPINFOHEADER (40 bytes)
    out.extend_from_slice(&40u32.to_le_bytes()); // biSize
    out.extend_from_slice(&(size as i32).to_le_bytes()); // biWidth
    out.extend_from_slice(&((size * 2) as i32).to_le_bytes()); // biHeight (XOR + AND)
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    out.extend_from_slice(&0u32.to_le_bytes()); // biSizeImage
    out.extend_from_slice(&[0u8; 16]); // XPelsPerMeter, YPelsPerMeter, ClrUsed, ClrImportant

    // Bottom-up BGRA XOR pixels
    for y in (0..size).rev() {
        for x in 0..size {
            let i = (y * size + x) * 4;
            out.push(rgba[i + 2]); // B
            out.push(rgba[i + 1]); // G
            out.push(rgba[i]); // R
            out.push(rgba[i + 3]); // A
        }
    }

    // Bottom-up 1-bpp AND mask (1 = transparent, 0 = opaque)
    for y in (0..size).rev() {
        let mut row = vec![0u8; and_stride];
        for x in 0..size {
            let alpha = rgba[(y * size + x) * 4 + 3];
            if alpha == 0 {
                row[x / 8] |= 0x80 >> (x % 8);
            }
        }
        out.extend_from_slice(&row);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_ico_files_are_valid_multi_size_icons() {
        for visual in [
            TrayVisual::Idle,
            TrayVisual::Running(1),
            TrayVisual::NeedsYou(1),
            TrayVisual::Broken,
        ] {
            let bytes = visual.embedded_ico();
            for px in [16, 24, 32, 48] {
                let entry = extract_ico_entry(bytes, px)
                    .unwrap_or_else(|| panic!("{visual:?} missing {px}px entry"));
                assert_eq!(u32::from_le_bytes([entry[0], entry[1], entry[2], entry[3]]), 40);
                let w = i32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]);
                let h = i32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]);
                assert_eq!(w, px as i32);
                assert_eq!(h, (px * 2) as i32);
            }
        }
    }

    #[test]
    fn count_dib_renders_distinct_icons_for_running_and_needs_you_counts() {
        assert!(render_count_dib(TrayVisual::Idle, 16).is_none());
        assert!(render_count_dib(TrayVisual::Broken, 16).is_none());

        let run1 = render_count_dib(TrayVisual::Running(1), 16).unwrap();
        let run2 = render_count_dib(TrayVisual::Running(2), 16).unwrap();
        let run12 = render_count_dib(TrayVisual::Running(12), 16).unwrap();
        let run120 = render_count_dib(TrayVisual::Running(120), 32).unwrap();
        let need1 = render_count_dib(TrayVisual::NeedsYou(1), 16).unwrap();

        assert_ne!(run1, run2);
        assert_ne!(run1, run12);
        assert_ne!(run1, need1);
        // 32×32 DIB: 40 header + 32*32*4 XOR + 32*4 AND = 4264 bytes
        assert_eq!(run120.len(), 40 + 32 * 32 * 4 + 32 * 4);
    }
}
