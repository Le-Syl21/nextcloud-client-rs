// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! Writes the application icon for the packages:
//! - `cargo run -p nc-gui --example app_icon -- <dir> <size>...` writes
//!   `<dir>/<size>.png` for each size (the macOS iconset);
//! - `cargo run -p nc-gui --example app_icon -- --ico <file> <size>...` writes
//!   one Windows `.ico` holding every size as PNG (Vista and later), the
//!   resource embedded in `nc-client.exe` (`contrib/windows/nc-client.ico`).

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

fn main() {
    const USAGE: &str = "usage: app_icon <dir> <size>... | app_icon --ico <file> <size>...";
    let mut args = std::env::args().skip(1);
    let first = args.next().expect(USAGE);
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
