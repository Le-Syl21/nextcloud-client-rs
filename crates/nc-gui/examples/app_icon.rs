// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! Writes the application icon as PNG files, for the packages:
//! `cargo run -p nc-gui --example app_icon -- <dir> <size>...` writes
//! `<dir>/<size>.png` for each size.

use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;

fn main() {
    let mut args = std::env::args().skip(1);
    let dir = PathBuf::from(args.next().expect("usage: app_icon <dir> <size>..."));
    std::fs::create_dir_all(&dir).expect("output folder");
    for size in args {
        let size: u32 = size.parse().expect("a size in pixels");
        let icon = nc_gui::icons::app_icon(size);
        let path = dir.join(format!("{size}.png"));
        let mut enc = png::Encoder::new(
            BufWriter::new(File::create(&path).expect("png file")),
            size,
            size,
        );
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header()
            .and_then(|mut w| w.write_image_data(&icon.pixels))
            .expect("png data");
        println!("{}", path.display());
    }
}
