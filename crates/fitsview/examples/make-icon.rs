//! Writes the application icon as PNG files, for the packages that carry it as
//! a file rather than having the running program draw it.
//!
//! ```text
//! cargo run --release -p fitsview --example make-icon -- iconset fitsview.iconset
//! cargo run --release -p fitsview --example make-icon -- png 256 fitsview.png
//! ```
//!
//! `iconset` writes the folder of sizes `iconutil` turns into a macOS `.icns`,
//! in the rounded shape macOS gives an application. `png` writes one square
//! icon, for a Linux desktop entry.

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use fitsview::icon;

/// The files an `.iconset` folder holds: each name and its edge in pixels.
const ICONSET: &[(&str, usize)] = &[
    ("icon_16x16.png", 16),
    ("icon_16x16@2x.png", 32),
    ("icon_32x32.png", 32),
    ("icon_32x32@2x.png", 64),
    ("icon_128x128.png", 128),
    ("icon_128x128@2x.png", 256),
    ("icon_256x256.png", 256),
    ("icon_256x256@2x.png", 512),
    ("icon_512x512.png", 512),
    ("icon_512x512@2x.png", 1024),
];

/// Writes `rgba`, `side` pixels square, to `path` as a PNG.
fn write_png(path: &Path, side: usize, rgba: &[u8]) -> Result<(), String> {
    let file = File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let edge = u32::try_from(side).map_err(|e| e.to_string())?;
    let mut encoder = png::Encoder::new(BufWriter::new(file), edge, edge);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(rgba).map_err(|e| e.to_string())
}

fn run(args: &[String]) -> Result<(), String> {
    match args {
        [kind, dir] if kind == "iconset" => {
            let dir = Path::new(dir);
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            for (name, side) in ICONSET {
                write_png(&dir.join(name), *side, &icon::app_icon_rgba(*side))?;
            }
            Ok(())
        }
        [kind, side, file] if kind == "png" => {
            let side: usize = side
                .parse()
                .map_err(|_| format!("not a size in pixels: {side}"))?;
            write_png(Path::new(file), side, &icon::rgba_at(side))
        }
        _ => Err("usage: make-icon iconset DIR | make-icon png SIZE FILE".to_string()),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(message) = run(&args) {
        eprintln!("make-icon: {message}");
        std::process::exit(1);
    }
}
