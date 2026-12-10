// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! Our own state icons (not the Nextcloud logo): a disk in the state's
//! colour with a white glyph, or a monochrome variant (the glyph cut out of
//! the disk) for dark or light trays and macOS template images. They are
//! drawn from signed distance functions at whatever size a tray asks for,
//! so there is no image file to ship.

use nc_daemon::tray_status::StateIcon;

/// An RGBA image, rows top to bottom, not premultiplied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rgba {
    pub size: u32,
    pub pixels: Vec<u8>,
}

/// How an icon is coloured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flavour {
    /// The state colours (upstream's `colored/`).
    Colored,
    /// White, for dark trays (upstream's `white/`).
    White,
    /// Black, for light trays and macOS template images.
    Black,
}

/// The colour of a state, as RGB.
pub fn state_color(icon: StateIcon) -> [u8; 3] {
    match icon {
        StateIcon::Ok => [0x2e, 0x9e, 0x5b],
        StateIcon::Sync => [0x1f, 0x7a, 0xe0],
        StateIcon::Pause => [0x7a, 0x85, 0x94],
        StateIcon::Warning => [0xe0, 0x9a, 0x10],
        StateIcon::Error => [0xd9, 0x3a, 0x3a],
        StateIcon::Offline => [0x7a, 0x85, 0x94],
    }
}

type P = (f32, f32);

fn len(x: f32, y: f32) -> f32 {
    (x * x + y * y).sqrt()
}

fn segment(p: P, a: P, b: P, half_width: f32) -> f32 {
    let (pax, pay) = (p.0 - a.0, p.1 - a.1);
    let (bax, bay) = (b.0 - a.0, b.1 - a.1);
    let h = ((pax * bax + pay * bay) / (bax * bax + bay * bay)).clamp(0.0, 1.0);
    len(pax - bax * h, pay - bay * h) - half_width
}

/// A ring of radius `r` around the centre, kept where the angle (radians,
/// 0 = right, counter-clockwise, y up) is within `[from, to]`.
fn arc(p: P, r: f32, half_width: f32, from: f32, to: f32) -> f32 {
    let (x, y) = (p.0 - 0.5, 0.5 - p.1);
    let mut a = y.atan2(x);
    if a < from {
        a += std::f32::consts::TAU;
    }
    if a <= to {
        (len(x, y) - r).abs() - half_width
    } else {
        // the distance to the nearer end point
        let end = |t: f32| (0.5 + r * t.cos(), 0.5 - r * t.sin());
        let (e1, e2) = (end(from), end(to));
        len(p.0 - e1.0, p.1 - e1.1).min(len(p.0 - e2.0, p.1 - e2.1)) - half_width
    }
}

/// A filled triangle, as the distance to it (negative inside).
fn triangle(p: P, a: P, b: P, c: P) -> f32 {
    let edge = |u: P, v: P| {
        let (ex, ey) = (v.0 - u.0, v.1 - u.1);
        let (wx, wy) = (p.0 - u.0, p.1 - u.1);
        let h = ((wx * ex + wy * ey) / (ex * ex + ey * ey)).clamp(0.0, 1.0);
        (len(wx - ex * h, wy - ey * h), ex * wy - ey * wx)
    };
    let (d1, s1) = edge(a, b);
    let (d2, s2) = edge(b, c);
    let (d3, s3) = edge(c, a);
    let d = d1.min(d2).min(d3);
    let inside = (s1 >= 0.0 && s2 >= 0.0 && s3 >= 0.0) || (s1 <= 0.0 && s2 <= 0.0 && s3 <= 0.0);
    if inside { -d } else { d }
}

/// The glyph of a state inside the unit square (negative inside).
fn glyph(icon: StateIcon, p: P) -> f32 {
    let w = 0.055;
    match icon {
        StateIcon::Ok => {
            segment(p, (0.30, 0.52), (0.44, 0.66), w).min(segment(p, (0.44, 0.66), (0.71, 0.36), w))
        }
        StateIcon::Sync => {
            use std::f32::consts::PI;
            let r = 0.22;
            let arcs = arc(p, r, w * 0.85, 0.35, PI - 0.25).min(arc(
                p,
                r,
                w * 0.85,
                PI + 0.35,
                2.0 * PI - 0.25,
            ));
            // arrow heads at the end of each arc (pointing clockwise... as
            // drawn, counter-clockwise ends)
            let head = |t: f32| {
                let (cx, cy) = (0.5 + r * t.cos(), 0.5 - r * t.sin());
                // tangent direction (counter-clockwise)
                let (tx, ty) = (-t.sin(), -t.cos());
                let (nx, ny) = (t.cos(), -t.sin());
                let s = 0.11;
                triangle(
                    p,
                    (cx + tx * s, cy + ty * s),
                    (cx + nx * s * 0.8, cy + ny * s * 0.8),
                    (cx - nx * s * 0.8, cy - ny * s * 0.8),
                )
            };
            arcs.min(head(PI - 0.25)).min(head(2.0 * PI - 0.25))
        }
        StateIcon::Pause => segment(p, (0.41, 0.33), (0.41, 0.67), w * 1.15).min(segment(
            p,
            (0.59, 0.33),
            (0.59, 0.67),
            w * 1.15,
        )),
        StateIcon::Warning => {
            segment(p, (0.5, 0.28), (0.5, 0.56), w * 1.1).min(len(p.0 - 0.5, p.1 - 0.71) - w * 1.25)
        }
        StateIcon::Error => {
            segment(p, (0.34, 0.34), (0.66, 0.66), w).min(segment(p, (0.66, 0.34), (0.34, 0.66), w))
        }
        StateIcon::Offline => segment(p, (0.30, 0.70), (0.70, 0.30), w),
    }
}

/// Coverage of a shape at distance `d` (unit-square units) for a pixel of
/// `px` unit-square units.
fn coverage(d: f32, px: f32) -> f32 {
    (0.5 - d / px).clamp(0.0, 1.0)
}

/// The application icon (window, `.desktop`, `.app`, archives): the
/// synchronizing state in colour.
pub fn app_icon(size: u32) -> Rgba {
    render(StateIcon::Sync, Flavour::Colored, size)
}

/// Draws `icon` at `size` × `size` pixels.
pub fn render(icon: StateIcon, flavour: Flavour, size: u32) -> Rgba {
    let size = size.max(1);
    let px = 1.0 / size as f32;
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    let color = match flavour {
        Flavour::Colored => state_color(icon),
        Flavour::White => [255, 255, 255],
        Flavour::Black => [0, 0, 0],
    };
    let radius = 0.5 - px * 0.5;
    for y in 0..size {
        for x in 0..size {
            let p = ((x as f32 + 0.5) * px, (y as f32 + 0.5) * px);
            let to_centre = len(p.0 - 0.5, p.1 - 0.5);
            let g = coverage(glyph(icon, p), px);
            let (rgb, alpha) = if icon == StateIcon::Offline {
                // a ring with a slash, nothing filled
                let ring = coverage((to_centre - (radius - 0.06)).abs() - 0.06, px);
                (color, ring.max(g))
            } else {
                let disk = coverage(to_centre - radius, px);
                match flavour {
                    Flavour::Colored => {
                        let mix = |c: u8| (c as f32 * (1.0 - g) + 255.0 * g).round() as u8;
                        ([mix(color[0]), mix(color[1]), mix(color[2])], disk)
                    }
                    // the glyph is cut out of the disk
                    Flavour::White | Flavour::Black => (color, disk * (1.0 - g)),
                }
            };
            pixels.extend_from_slice(&[rgb[0], rgb[1], rgb[2], (alpha * 255.0).round() as u8]);
        }
    }
    Rgba { size, pixels }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [StateIcon; 6] = [
        StateIcon::Ok,
        StateIcon::Sync,
        StateIcon::Pause,
        StateIcon::Warning,
        StateIcon::Error,
        StateIcon::Offline,
    ];

    fn at(img: &Rgba, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * img.size + x) * 4) as usize;
        img.pixels[i..i + 4].try_into().unwrap()
    }

    #[test]
    fn every_icon_has_the_right_size_and_transparent_corners() {
        for icon in ALL {
            for size in [16, 22, 32, 64] {
                let img = render(icon, Flavour::Colored, size);
                assert_eq!(img.pixels.len(), (size * size * 4) as usize);
                assert_eq!(at(&img, 0, 0)[3], 0, "{icon:?} {size}");
                assert_eq!(at(&img, size - 1, size - 1)[3], 0, "{icon:?} {size}");
            }
        }
    }

    #[test]
    fn icons_differ_from_each_other() {
        let imgs: Vec<_> = ALL.iter().map(|i| render(*i, Flavour::White, 32)).collect();
        for i in 0..imgs.len() {
            for j in i + 1..imgs.len() {
                assert_ne!(imgs[i], imgs[j], "{:?} vs {:?}", ALL[i], ALL[j]);
            }
        }
    }

    #[test]
    fn colored_disks_carry_the_state_colour() {
        let img = render(StateIcon::Error, Flavour::Colored, 64);
        // inside the disk, away from the cross
        let p = at(&img, 32, 8);
        assert_eq!(&p[..3], &state_color(StateIcon::Error));
        assert_eq!(p[3], 255);
        // the centre of the cross is white
        assert_eq!(at(&img, 32, 32), [255, 255, 255, 255]);
    }

    #[test]
    fn mono_glyphs_are_cut_out() {
        let img = render(StateIcon::Error, Flavour::Black, 64);
        assert_eq!(at(&img, 32, 32)[3], 0);
        assert_eq!(at(&img, 32, 8), [0, 0, 0, 255]);
    }

    #[test]
    fn offline_is_a_hollow_ring() {
        let img = render(StateIcon::Offline, Flavour::Colored, 64);
        // the inside is empty off the slash
        assert_eq!(at(&img, 20, 20)[3], 0);
        assert_eq!(at(&img, 32, 1)[3], 255);
    }
}
