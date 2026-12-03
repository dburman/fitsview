//! The window icon.
//!
//! Drawn in code rather than committed as an image file, so there is no binary
//! asset in the repository. It is a simple mark: a dark sky with a bright star
//! and a fainter companion, which reads correctly at the sizes a dock or
//! taskbar uses.
//!
//! Drawn at any size, so the same mark serves the window and, through the
//! `make-icon` example, the icon files the macOS application and the Linux
//! desktop entry carry.

/// Edge length of the window icon in pixels.
///
/// Large enough for a Dock on a high-density display, which shows it at up to
/// 256 pixels; the system scales it down everywhere else.
pub const SIZE: usize = 256;

/// How much of a macOS application icon's canvas the rounded square fills.
///
/// Apple's grid draws the shape at 824 of 1024 pixels, leaving the margin a
/// shadow and the Dock's own spacing assume. An icon filling the canvas looks
/// a size too big beside every other application.
const APP_ICON_FILL: f32 = 824.0 / 1024.0;

/// The corner radius of that square, as a fraction of its side.
const APP_ICON_CORNER: f32 = 185.4 / 824.0;

/// A star to draw: centre, radius of the glow, and peak brightness.
struct Star {
    x: f32,
    y: f32,
    radius: f32,
    peak: f32,
}

/// The window icon as RGBA bytes, four per pixel, row by row from the top.
#[must_use]
pub fn rgba() -> Vec<u8> {
    rgba_at(SIZE)
}

/// The icon at `side` pixels square, filling the square, fully opaque.
#[must_use]
pub fn rgba_at(side: usize) -> Vec<u8> {
    #[allow(clippy::cast_precision_loss)]
    let size = side as f32;

    let stars = [
        Star {
            x: size * 0.38,
            y: size * 0.40,
            radius: size * 0.30,
            peak: 1.0,
        },
        Star {
            x: size * 0.68,
            y: size * 0.66,
            radius: size * 0.16,
            peak: 0.65,
        },
    ];

    let mut pixels = Vec::with_capacity(side * side * 4);
    for y in 0..side {
        for x in 0..side {
            #[allow(clippy::cast_precision_loss)]
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);

            let mut brightness = 0.0f32;
            for star in &stars {
                let distance = ((px - star.x).powi(2) + (py - star.y).powi(2)).sqrt();
                if distance < star.radius {
                    // A smooth falloff, squared so the core stays tight and the
                    // glow fades rather than ending in a hard circle.
                    let t = 1.0 - distance / star.radius;
                    brightness += star.peak * t * t;
                }
            }
            let brightness = brightness.clamp(0.0, 1.0);

            // Slightly blue-white stars on a very dark ground.
            let base = 18.0;
            let red = base + brightness * (250.0 - base);
            let green = base + brightness * (250.0 - base);
            let blue = base + brightness * (255.0 - base);

            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            {
                pixels.push(red.round() as u8);
                pixels.push(green.round() as u8);
                pixels.push(blue.round() as u8);
                pixels.push(255);
            }
        }
    }
    pixels
}

/// The icon at `side` pixels square in the shape macOS gives an application:
/// a rounded square with a clear margin round it, its edge smoothed.
#[must_use]
pub fn app_icon_rgba(side: usize) -> Vec<u8> {
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    let inner = ((side as f32 * APP_ICON_FILL).round() as usize).max(1);
    let margin = (side - inner) / 2;
    let tile = rgba_at(inner);

    #[allow(clippy::cast_precision_loss)]
    let half = inner as f32 / 2.0;
    #[allow(clippy::cast_precision_loss)]
    let radius = inner as f32 * APP_ICON_CORNER;

    let mut pixels = vec![0u8; side * side * 4];
    for y in 0..inner {
        for x in 0..inner {
            // Distance outside the rounded square, negative inside it.
            #[allow(clippy::cast_precision_loss)]
            let (px, py) = (x as f32 + 0.5 - half, y as f32 + 0.5 - half);
            let qx = px.abs() - (half - radius);
            let qy = py.abs() - (half - radius);
            let outside = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius;
            // A pixel's worth of blending across the edge.
            let coverage = (0.5 - outside).clamp(0.0, 1.0);
            if coverage <= 0.0 {
                continue;
            }
            let from = (y * inner + x) * 4;
            let to = ((y + margin) * side + x + margin) * 4;
            pixels[to..to + 3].copy_from_slice(&tile[from..from + 3]);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            {
                pixels[to + 3] = (coverage * 255.0).round() as u8;
            }
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icon_is_the_right_size_and_fully_opaque() {
        let pixels = rgba();
        assert_eq!(pixels.len(), SIZE * SIZE * 4);
        assert!(
            pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 255),
            "a transparent icon would show the desktop through it"
        );
    }

    #[test]
    fn the_icon_has_a_bright_star_on_a_dark_ground() {
        let pixels = rgba();
        let brightness = |x: usize, y: usize| u32::from(pixels[(y * SIZE + x) * 4]);

        // The corner is background, the main star's centre is bright.
        assert!(brightness(0, 0) < 40, "the ground should be dark");
        let star = brightness(SIZE * 38 / 100, SIZE * 40 / 100);
        assert!(star > 200, "the star should be bright, got {star}");
    }

    #[test]
    fn the_icon_can_be_drawn_at_any_size() {
        for side in [16, 32, 128, 1024] {
            let pixels = rgba_at(side);
            assert_eq!(pixels.len(), side * side * 4);
            // The star is in the same place whatever the size.
            let at = |x: usize, y: usize| pixels[(y * side + x) * 4];
            assert!(at(0, 0) < 40, "{side}: the ground should be dark");
            assert!(
                at(side * 38 / 100, side * 40 / 100) > 200,
                "{side}: the star should be bright"
            );
        }
    }

    #[test]
    fn the_application_icon_is_a_rounded_square_with_a_margin() {
        let side = 1024;
        let pixels = app_icon_rgba(side);
        assert_eq!(pixels.len(), side * side * 4);
        let alpha = |x: usize, y: usize| pixels[(y * side + x) * 4 + 3];
        assert_eq!(alpha(0, 0), 0, "the canvas corner is clear");
        assert_eq!(alpha(side / 2, 10), 0, "so is the margin above the square");
        assert_eq!(alpha(side / 2, side / 2), 255, "the middle is solid");
        // The square's own corner is rounded off: inside its bounding box,
        // but clear.
        let margin = (side - 824) / 2;
        assert_eq!(alpha(margin + 2, margin + 2), 0, "the corner is rounded");
        assert_eq!(alpha(margin + 2, side / 2), 255, "the straight edge is not");
    }

    #[test]
    fn the_rounded_edge_is_smoothed_rather_than_stepped() {
        let pixels = app_icon_rgba(512);
        let partial = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] > 0 && p[3] < 255)
            .count();
        assert!(partial > 100, "only {partial} edge pixels are blended");
    }

    #[test]
    fn the_icon_is_not_a_flat_block_of_colour() {
        let pixels = rgba();
        let distinct: std::collections::HashSet<u8> =
            pixels.as_chunks::<4>().0.iter().map(|p| p[0]).collect();
        assert!(
            distinct.len() > 20,
            "expected a gradient, got {} levels",
            distinct.len()
        );
    }
}
