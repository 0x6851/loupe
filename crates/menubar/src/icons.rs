//! Procedural @2x Retina menu bar icons for `loupe-menubar`.
//!
//! Each icon renders to a 36×36 premultiplied-alpha RGBA buffer representing an
//! 18×18pt `NSStatusBarButton` image:
//! - `Idle`: dim template dot-cell (adapts to light and dark menu bars).
//! - `Running`: full-strength lit template dot-cell (paired with the live count).
//! - `NeedsYou`: crisp crimson diamond (`#f04e5a`, non-template, paired with count).
//! - `Broken`: full-strength alert warning triangle with `!` (non-template, never quiet).

/// Logical point size in the macOS menu bar.
pub const POINT_SIZE: u32 = 18;
/// Pixel size at 2x Retina backing scale (`36×36`).
pub const PIXEL_SIZE: usize = 36;

/// Visual state shown in the macOS menu bar, matching Omarchy and Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenubarVisual {
    /// No agents running or waiting (or still waiting for the first report): dim mark.
    Idle,
    /// At least one agent running and none needing you: lit mark with count.
    Running(usize),
    /// At least one agent needs you: alert crimson diamond with count.
    NeedsYou(usize),
    /// Cannot see or read T3's database: full-strength alert warning triangle.
    Broken,
}

impl MenubarVisual {
    /// Count text shown beside the icon in the menu bar (`""` when idle or broken).
    pub fn title(self) -> String {
        match self {
            Self::Idle | Self::Broken => String::new(),
            Self::Running(n) | Self::NeedsYou(n) => {
                if n > 0 {
                    n.to_string()
                } else {
                    String::new()
                }
            }
        }
    }

    /// Whether the status bar button image should be treated as an AppKit template image
    /// (automatic light/dark menu bar ink).
    pub fn is_template(self) -> bool {
        matches!(self, Self::Idle | Self::Running(_))
    }

    /// Whether the count text beside the icon should use the needs-you alert color.
    pub fn uses_alert_color(self) -> bool {
        matches!(self, Self::NeedsYou(_))
    }
}

/// Premultiplied RGBA icon bitmap ready for `NSBitmapImageRep`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderedIcon {
    pub width: usize,
    pub height: usize,
    pub is_template: bool,
    /// Row-major top-down premultiplied RGBA bytes (`width * height * 4`).
    pub rgba: Vec<u8>,
}

/// Render the 36×36 (@2x Retina) menu bar icon for `visual`.
pub fn render_icon(visual: MenubarVisual) -> RenderedIcon {
    let rgba = match visual {
        MenubarVisual::Idle => render_dot_cell(false),
        MenubarVisual::Running(_) => render_dot_cell(true),
        MenubarVisual::NeedsYou(_) => render_needs_you_diamond(),
        MenubarVisual::Broken => render_broken_triangle(),
    };
    RenderedIcon {
        width: PIXEL_SIZE,
        height: PIXEL_SIZE,
        is_template: visual.is_template(),
        rgba,
    }
}

/// Blend a straight-alpha foreground color over an existing premultiplied RGBA pixel.
fn blend_over(buf: &mut [u8], x: usize, y: usize, rgb: [u8; 3], alpha: f32) {
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.0 || x >= PIXEL_SIZE || y >= PIXEL_SIZE {
        return;
    }
    let idx = (y * PIXEL_SIZE + x) * 4;
    let dst_r = buf[idx] as f32 / 255.0;
    let dst_g = buf[idx + 1] as f32 / 255.0;
    let dst_b = buf[idx + 2] as f32 / 255.0;
    let dst_a = buf[idx + 3] as f32 / 255.0;

    let src_r = (rgb[0] as f32 / 255.0) * a;
    let src_g = (rgb[1] as f32 / 255.0) * a;
    let src_b = (rgb[2] as f32 / 255.0) * a;

    let inv = 1.0 - a;
    let out_r = (src_r + dst_r * inv).clamp(0.0, 1.0);
    let out_g = (src_g + dst_g * inv).clamp(0.0, 1.0);
    let out_b = (src_b + dst_b * inv).clamp(0.0, 1.0);
    let out_a = (a + dst_a * inv).clamp(0.0, 1.0);

    buf[idx] = (out_r * 255.0).round() as u8;
    buf[idx + 1] = (out_g * 255.0).round() as u8;
    buf[idx + 2] = (out_b * 255.0).round() as u8;
    buf[idx + 3] = (out_a * 255.0).round() as u8;
}

/// Anti-aliased coverage from signed distance `d` (negative inside, positive outside).
fn coverage(d: f32) -> f32 {
    (0.5 - d).clamp(0.0, 1.0)
}

/// 2×4 Loupe braille dot cell matching the Omarchy bar widget's idle/running mark.
/// Rendered as an AppKit template image (pure black + alpha channel).
fn render_dot_cell(running: bool) -> Vec<u8> {
    let mut buf = vec![0u8; PIXEL_SIZE * PIXEL_SIZE * 4];
    let cols = [12.5_f32, 23.5_f32];
    let rows = [6.5_f32, 14.0_f32, 21.5_f32, 29.0_f32];
    let radius = 2.65_f32;

    // Lit dots mirror Loupe's calm active spinner frame (⠿ / ⠋ family); idle keeps all
    // eight dots evenly dimmed so idle reads clearly quiet without disappearing.
    let lit = |col: usize, row: usize| -> f32 {
        if !running {
            return 0.44;
        }
        match (col, row) {
            (0, 0) | (0, 1) | (0, 2) | (1, 0) | (1, 1) | (1, 2) => 1.0,
            _ => 0.35,
        }
    };

    for y in 0..PIXEL_SIZE {
        for x in 0..PIXEL_SIZE {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let mut max_a = 0.0_f32;
            for (ci, &cx) in cols.iter().enumerate() {
                for (ri, &cy) in rows.iter().enumerate() {
                    let dist = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt() - radius;
                    let a = coverage(dist) * lit(ci, ri);
                    if a > max_a {
                        max_a = a;
                    }
                }
            }
            if max_a > 0.0 {
                // AppKit template images ignore RGB and use only alpha; black premultiplied
                // keeps RGB at 0.
                blend_over(&mut buf, x, y, [0, 0, 0], max_a);
            }
        }
    }
    buf
}

/// Crisp crimson diamond (`◆`, `#f04e5a`) with subtle darker rim (`#be2b38`) for contrast
/// on both light and dark macOS menu bars.
fn render_needs_you_diamond() -> Vec<u8> {
    let mut buf = vec![0u8; PIXEL_SIZE * PIXEL_SIZE * 4];
    let cx = 18.0_f32;
    let cy = 18.0_f32;
    let outer = 12.2_f32;
    let inner = 10.6_f32;
    let rim_color = [0xbe, 0x2b, 0x38];
    let fill_color = [0xf0, 0x4e, 0x5a];

    for y in 0..PIXEL_SIZE {
        for x in 0..PIXEL_SIZE {
            let px = (x as f32 + 0.5 - cx).abs();
            let py = (y as f32 + 0.5 - cy).abs();
            // L1 distance scaled by 1/sqrt(2) gives true Euclidean distance to the 45° edges.
            let l1 = (px + py) * std::f32::consts::FRAC_1_SQRT_2;
            let outer_d = l1 - outer * std::f32::consts::FRAC_1_SQRT_2;
            let inner_d = l1 - inner * std::f32::consts::FRAC_1_SQRT_2;
            let outer_cov = coverage(outer_d);
            if outer_cov > 0.0 {
                blend_over(&mut buf, x, y, rim_color, outer_cov);
                let inner_cov = coverage(inner_d);
                if inner_cov > 0.0 {
                    blend_over(&mut buf, x, y, fill_color, inner_cov);
                }
            }
        }
    }
    buf
}

/// Signed distance to an upward-pointing rounded triangle centered in the 36×36 canvas.
fn sd_triangle(px: f32, py: f32, a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> f32 {
    let edge = |p0: (f32, f32), p1: (f32, f32)| -> (f32, f32) {
        let ex = p1.0 - p0.0;
        let ey = p1.1 - p0.1;
        let wx = px - p0.0;
        let wy = py - p0.1;
        let denom = ex * ex + ey * ey;
        let t = ((wx * ex + wy * ey) / denom).clamp(0.0, 1.0);
        let dx = wx - ex * t;
        let dy = wy - ey * t;
        let d2 = dx * dx + dy * dy;
        // Cross product for inside/outside test (clockwise in screen-down Y).
        let cross = ex * wy - ey * wx;
        (d2, cross)
    };
    let (d0, c0) = edge(a, b);
    let (d1, c1) = edge(b, c);
    let (d2, c2) = edge(c, a);
    let dist = d0.min(d1).min(d2).sqrt();
    let inside = (c0 >= 0.0 && c1 >= 0.0 && c2 >= 0.0) || (c0 <= 0.0 && c1 <= 0.0 && c2 <= 0.0);
    if inside { -dist } else { dist }
}

/// Full-strength warning triangle with crisp white `!` when Loupe cannot see T3.
fn render_broken_triangle() -> Vec<u8> {
    let mut buf = vec![0u8; PIXEL_SIZE * PIXEL_SIZE * 4];
    // Slightly inset vertices + 2.2px rounding radius produces a clean macOS warning badge.
    let top = (18.0_f32, 7.5_f32);
    let right = (29.5_f32, 27.5_f32);
    let left = (6.5_f32, 27.5_f32);
    let round = 2.2_f32;
    let rim_color = [0xbe, 0x2b, 0x38];
    let fill_color = [0xf0, 0x4e, 0x5a];
    let glyph_color = [0xff, 0xff, 0xff];

    for y in 0..PIXEL_SIZE {
        for x in 0..PIXEL_SIZE {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let d = sd_triangle(px, py, top, right, left) - round;
            let outer_cov = coverage(d);
            if outer_cov <= 0.0 {
                continue;
            }
            blend_over(&mut buf, x, y, rim_color, outer_cov);
            let inner_cov = coverage(d + 1.4);
            if inner_cov > 0.0 {
                blend_over(&mut buf, x, y, fill_color, inner_cov);
            }

            // Crisp `!` stem (rounded vertical capsule x=18, y=13..20.5) and dot (x=18, y=24.2).
            let stem_y = py.clamp(13.2, 20.4);
            let stem_d = ((px - 18.0).powi(2) + (py - stem_y).powi(2)).sqrt() - 1.55;
            let dot_d = ((px - 18.0).powi(2) + (py - 24.4).powi(2)).sqrt() - 1.65;
            let mark_cov = coverage(stem_d.min(dot_d));
            if mark_cov > 0.0 {
                blend_over(&mut buf, x, y, glyph_color, mark_cov);
            }
        }
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_distinct_valid_premultiplied_icons_for_all_states() {
        let idle = render_icon(MenubarVisual::Idle);
        let running = render_icon(MenubarVisual::Running(2));
        let needs = render_icon(MenubarVisual::NeedsYou(1));
        let broken = render_icon(MenubarVisual::Broken);

        for icon in [&idle, &running, &needs, &broken] {
            assert_eq!(icon.width, PIXEL_SIZE);
            assert_eq!(icon.height, PIXEL_SIZE);
            assert_eq!(icon.rgba.len(), PIXEL_SIZE * PIXEL_SIZE * 4);
            assert!(
                icon.rgba.chunks_exact(4).any(|px| px[3] > 0),
                "icon must not be blank"
            );
            // Every pixel must obey premultiplied-alpha bounds (channel <= alpha).
            for px in icon.rgba.chunks_exact(4) {
                assert!(px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3]);
            }
        }

        assert!(idle.is_template);
        assert!(running.is_template);
        assert!(!needs.is_template);
        assert!(!broken.is_template);

        // Idle must have lower peak alpha than Running so it clearly reads dimmed.
        let peak_alpha = |ic: &RenderedIcon| ic.rgba.chunks_exact(4).map(|p| p[3]).max().unwrap();
        assert!(peak_alpha(&idle) < peak_alpha(&running));
        assert_eq!(peak_alpha(&running), 255);
        assert_eq!(peak_alpha(&needs), 255);
        assert_eq!(peak_alpha(&broken), 255);

        assert_ne!(idle.rgba, running.rgba);
        assert_ne!(needs.rgba, broken.rgba);
    }

    #[test]
    fn visual_titles_and_alert_flags_match_states() {
        assert_eq!(MenubarVisual::Idle.title(), "");
        assert!(!MenubarVisual::Idle.uses_alert_color());
        assert_eq!(MenubarVisual::Running(3).title(), "3");
        assert!(!MenubarVisual::Running(3).uses_alert_color());
        assert_eq!(MenubarVisual::NeedsYou(2).title(), "2");
        assert!(MenubarVisual::NeedsYou(2).uses_alert_color());
        assert_eq!(MenubarVisual::Broken.title(), "");
        assert!(!MenubarVisual::Broken.uses_alert_color());
    }
}
