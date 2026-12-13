// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! Writes the application icon for the packages:
//! - `cargo run -p nc-gui --example app_icon -- <dir> <size>...` writes
//!   `<dir>/<size>.png` for each size (the macOS iconset);
//! - `cargo run -p nc-gui --example app_icon -- --ico <file> <size>...` writes
//!   one Windows `.ico` holding every size as PNG (Vista and later), the
//!   resource embedded in `nc-client.exe` (`contrib/windows/nc-client.ico`);
//! - `cargo run -p nc-gui --example app_icon -- --wizard <file>` writes the
//!   installer's wizard picture (`MUI_WELCOMEFINISHPAGE_BITMAP`, 164 × 314,
//!   24-bit BMP): the icon in white on the sync blue
//!   (`contrib/windows/wizard.bmp`).

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;

fn png(size: u32) -> Vec<u8> {
    let icon = nc_gui::icons::app_icon(size);
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, size, size);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()
        .and_then(|mut w| w.write_image_data(&icon.pixels))
        .expect("png data");
    out
}

/// ICONDIR, one 16-byte ICONDIRENTRY per image, then the PNG data.
fn ico(sizes: &[u32]) -> Vec<u8> {
    let images: Vec<Vec<u8>> = sizes.iter().map(|&s| png(s)).collect();
    let count = u16::try_from(sizes.len()).expect("image count");
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type: icon
    out.extend_from_slice(&count.to_le_bytes());
    let mut offset = 6 + 16 * sizes.len();
    for (&size, data) in sizes.iter().zip(&images) {
        assert!((1..=256).contains(&size), "an .ico image is 1 to 256 px");
        // 256 is written as 0.
        let side = u8::try_from(size % 256).expect("size");
        out.extend_from_slice(&[side, side, 0, 0]); // width, height, palette, reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        out.extend_from_slice(&u32::try_from(data.len()).expect("len").to_le_bytes());
        out.extend_from_slice(&u32::try_from(offset).expect("offset").to_le_bytes());
        offset += data.len();
    }
    for data in &images {
        out.extend_from_slice(data);
    }
    out
}

/// The wizard picture: a vertical gradient of the sync blue, the icon in
/// white in its upper part, as a bottom-up 24-bit BMP.
fn wizard_bmp() -> Vec<u8> {
    const W: usize = 164;
    const H: usize = 314;
    const ICON: usize = 112;
    let top = nc_gui::icons::state_color(nc_daemon::tray_status::StateIcon::Sync).map(f32::from);
    let bottom = top.map(|c| c * 0.55);
    let icon = nc_gui::icons::render(
        nc_daemon::tray_status::StateIcon::Sync,
        nc_gui::icons::Flavour::White,
        ICON as u32,
    );
    let (ix, iy) = ((W - ICON) / 2, 64);
    let mut rows = vec![[0u8; 3]; W * H];
    for y in 0..H {
        let t = y as f32 / (H - 1) as f32;
        let bg: [f32; 3] = std::array::from_fn(|i| top[i] + (bottom[i] - top[i]) * t);
        for x in 0..W {
            let mut c = bg;
            if (ix..ix + ICON).contains(&x) && (iy..iy + ICON).contains(&y) {
                let p = 4 * ((y - iy) * ICON + (x - ix));
                let a = f32::from(icon.pixels[p + 3]) / 255.0;
                for (i, v) in c.iter_mut().enumerate() {
                    *v = *v * (1.0 - a) + f32::from(icon.pixels[p + i]) * a;
                }
            }
            rows[y * W + x] = c.map(|v| v.round().clamp(0.0, 255.0) as u8);
        }
    }
    // 164 × 3 = 492 bytes a row, already a multiple of 4: no padding
    let data_len = W * H * 3;
    let mut out = Vec::with_capacity(54 + data_len);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&u32::try_from(54 + data_len).expect("size").to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // reserved
    out.extend_from_slice(&54u32.to_le_bytes()); // pixel data offset
    out.extend_from_slice(&40u32.to_le_bytes()); // BITMAPINFOHEADER
    out.extend_from_slice(&(W as i32).to_le_bytes());
    out.extend_from_slice(&(H as i32).to_le_bytes()); // positive: bottom-up
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&24u16.to_le_bytes()); // bits per pixel
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&u32::try_from(data_len).expect("size").to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes()); // 72 dpi
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // palette
    out.extend_from_slice(&0u32.to_le_bytes());
    for y in (0..H).rev() {
        for [r, g, b] in &rows[y * W..(y + 1) * W] {
            out.extend_from_slice(&[*b, *g, *r]);
        }
    }
    out
}

fn main() {
    const USAGE: &str = "usage: app_icon <dir> <size>... | app_icon --ico <file> <size>... | app_icon --wizard <file>";
    let mut args = std::env::args().skip(1);
    let first = args.next().expect(USAGE);
    if first == "--wizard" {
        let target = PathBuf::from(args.next().expect(USAGE));
        std::fs::write(&target, wizard_bmp()).expect("bmp file");
        println!("{}", target.display());
        return;
    }
    let ico_mode = first == "--ico";
    let target = PathBuf::from(if ico_mode {
        args.next().expect(USAGE)
    } else {
        first
    });
    let sizes: Vec<u32> = args.map(|s| s.parse().expect("a size in pixels")).collect();
    if ico_mode {
        let mut file = BufWriter::new(File::create(&target).expect("ico file"));
        file.write_all(&ico(&sizes))
            .and_then(|()| file.flush())
            .expect("ico data");
        println!("{}", target.display());
        return;
    }
    std::fs::create_dir_all(&target).expect("output folder");
    for size in sizes {
        let path = target.join(format!("{size}.png"));
        std::fs::write(&path, png(size)).expect("png file");
        println!("{}", path.display());
    }
}
