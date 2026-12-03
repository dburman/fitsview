//! Drawing the frame on screen into a picture, away from the thread that
//! draws the window.
//!
//! Every new frame needs its tone mapping measured, its samples turned into
//! display pixels and its histogram counted. On a 24-megapixel frame that came
//! to about 16 ms for mono and 26 ms for colour — the whole of a frame's time
//! at sixty frames a second, and more — and it ran where the window is drawn,
//! so every step through a folder dropped a frame. Here it runs on threads of
//! its own, and the window only hands the finished pixels to the GPU.
//!
//! Two workers, each answering only its newest request: one for the overview
//! of the whole frame, one for the full-resolution part shown when zoomed in.
//! Kept apart so that panning, which asks for a new detail region with every
//! tile crossed, can never displace the overview of a frame just stepped to.

use std::sync::Arc;

use egui::ColorImage;
use fits_core::stretch::StretchParams;
use fits_core::{FitsImage, Histogram};

use crate::latest::Latest;
use crate::texture::{self, DetailRegion, Mapping};

/// The whole frame, drawn.
#[derive(Debug)]
pub struct Overview {
    /// The model generation it was drawn for.
    pub generation: u64,
    /// The size of the frame it was drawn from, in image pixels, which is not
    /// the size of the picture once a large frame has been shrunk.
    pub size: (usize, usize),
    /// How samples were turned into display pixels, kept so that the detail
    /// and the histogram's marks agree with the overview without measuring
    /// the frame again.
    pub mapping: Mapping,
    /// The pixels, flipped and shrunk for display.
    pub colour: ColorImage,
    /// The distribution of the frame's samples.
    pub histogram: Histogram,
}

/// Part of the frame at full resolution.
#[derive(Debug)]
pub struct Detail {
    /// The model generation it was drawn for.
    pub generation: u64,
    /// Which part.
    pub region: DetailRegion,
    /// The pixels, one per image pixel.
    pub colour: ColorImage,
}

/// Draws the whole of `image`: stretched by `stretch` where one is given, on
/// a straight line between its darkest and brightest samples otherwise.
#[must_use]
pub fn draw_overview(
    generation: u64,
    image: &FitsImage,
    stretch: Option<&StretchParams>,
) -> Overview {
    let mapping = match stretch {
        Some(params) => Mapping::stretched(image, params),
        None => Mapping::linear(image),
    };
    let factor = texture::downsample_factor(image.width, image.height, texture::MAX_TEXTURE_EDGE);
    // Independent of each other, so done side by side.
    let (colour, histogram) = rayon::join(
        || texture::to_color_image(image, &mapping, factor),
        || fits_core::histogram::compute(image),
    );
    Overview {
        generation,
        size: (image.width, image.height),
        mapping,
        colour,
        histogram,
    }
}

/// Draws `region` of `image` at full resolution, through `mapping`.
#[must_use]
pub fn draw_detail(
    generation: u64,
    image: &FitsImage,
    mapping: &Mapping,
    region: DetailRegion,
) -> Detail {
    Detail {
        generation,
        region,
        colour: texture::to_color_image_region(image, mapping, &region),
    }
}

/// An overview to draw.
struct OverviewRequest {
    generation: u64,
    image: Arc<FitsImage>,
    stretch: Option<StretchParams>,
}

/// A detail to draw.
struct DetailRequest {
    generation: u64,
    image: Arc<FitsImage>,
    mapping: Mapping,
    region: DetailRegion,
}

/// Draws overviews and details on threads of their own.
#[derive(Debug)]
pub struct Renderer {
    overviews: Latest<OverviewRequest, Overview>,
    details: Latest<DetailRequest, Detail>,
}

impl Default for Renderer {
    fn default() -> Self {
        Self::new()
    }
}

impl Renderer {
    /// A renderer with both workers waiting.
    #[must_use]
    pub fn new() -> Self {
        Self {
            overviews: Latest::new("fitsview-overview", |r: OverviewRequest| {
                let started = std::time::Instant::now();
                let drawn = draw_overview(r.generation, &r.image, r.stretch.as_ref());
                log::debug!(
                    "drew {}x{} overview in {:?}",
                    drawn.colour.size[0],
                    drawn.colour.size[1],
                    started.elapsed()
                );
                drawn
            }),
            details: Latest::new("fitsview-detail", |r: DetailRequest| {
                draw_detail(r.generation, &r.image, &r.mapping, r.region)
            }),
        }
    }

    /// Asks for the whole of `image` drawn, in place of any overview not yet
    /// started.
    pub fn request_overview(
        &mut self,
        generation: u64,
        image: Arc<FitsImage>,
        stretch: Option<StretchParams>,
    ) {
        self.overviews.request(OverviewRequest {
            generation,
            image,
            stretch,
        });
    }

    /// Asks for `region` of `image` drawn at full resolution, in place of any
    /// detail not yet started.
    pub fn request_detail(
        &mut self,
        generation: u64,
        image: Arc<FitsImage>,
        mapping: Mapping,
        region: DetailRegion,
    ) {
        self.details.request(DetailRequest {
            generation,
            image,
            mapping,
            region,
        });
    }

    /// Overviews drawn since the last call, oldest first.
    pub fn poll_overviews(&mut self) -> Vec<Overview> {
        self.overviews.poll()
    }

    /// Details drawn since the last call, oldest first.
    pub fn poll_details(&mut self) -> Vec<Detail> {
        self.details.poll()
    }

    /// Whether anything asked for is still being drawn.
    #[must_use]
    pub fn is_busy(&self) -> bool {
        self.overviews.is_busy() || self.details.is_busy()
    }

    /// Calls `wake` whenever either worker has finished something.
    pub fn set_waker(&self, wake: impl Fn() + Send + Clone + 'static) {
        self.overviews.set_waker(wake.clone());
        self.details.set_waker(wake);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fits_core::read_fits_from_bytes;
    use fits_core::testutil::{synthetic_fits, SyntheticSpec};
    use std::time::{Duration, Instant};

    /// A frame with a gentle ramp across it, so that every pixel differs.
    fn frame(width: usize, height: usize) -> Arc<FitsImage> {
        let spec = SyntheticSpec::new(width, height, 16);
        #[allow(clippy::cast_precision_loss)]
        let pixels: Vec<f64> = (0..width * height).map(|i| (i % 4000) as f64).collect();
        let bytes = synthetic_fits(&spec, &pixels).unwrap();
        Arc::new(read_fits_from_bytes(&bytes).unwrap())
    }

    /// Waits for the renderer to finish, collecting what it drew.
    fn settle(renderer: &mut Renderer) -> (Vec<Overview>, Vec<Detail>) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let (mut overviews, mut details) = (Vec::new(), Vec::new());
        while Instant::now() < deadline {
            overviews.extend(renderer.poll_overviews());
            details.extend(renderer.poll_details());
            if !renderer.is_busy() {
                return (overviews, details);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("the renderer never finished");
    }

    #[test]
    fn an_overview_is_what_drawing_on_this_thread_would_have_made() {
        // Moving the work must not change the picture.
        let image = frame(64, 48);
        let params = StretchParams::default();
        let mapping = Mapping::stretched(&image, &params);
        let expected = texture::to_color_image(&image, &mapping, 1);

        let drawn = draw_overview(3, &image, Some(&params));
        assert_eq!(drawn.generation, 3);
        assert_eq!(drawn.size, (64, 48));
        assert_eq!(drawn.colour.size, expected.size);
        assert_eq!(drawn.colour.pixels, expected.pixels);
        assert_eq!(drawn.mapping.stretch(), mapping.stretch());
        assert_eq!(drawn.histogram, fits_core::histogram::compute(&image));
    }

    #[test]
    fn an_unstretched_overview_records_no_stretch_to_mark() {
        let drawn = draw_overview(0, &frame(16, 16), None);
        assert!(!drawn.mapping.is_stretched());
        assert_eq!(drawn.mapping.stretch(), None);
    }

    #[test]
    fn a_large_frame_is_shrunk_for_the_overview_but_keeps_its_own_size() {
        let image = frame(texture::MAX_TEXTURE_EDGE + 8, 4);
        let drawn = draw_overview(0, &image, None);
        assert_eq!(drawn.size, (texture::MAX_TEXTURE_EDGE + 8, 4));
        assert!(drawn.colour.size[0] <= texture::MAX_TEXTURE_EDGE);
    }

    #[test]
    fn a_detail_is_the_region_at_full_resolution() {
        let image = frame(64, 64);
        let mapping = Mapping::linear(&image);
        let region = DetailRegion {
            x: 16,
            y: 8,
            width: 32,
            height: 24,
        };
        let drawn = draw_detail(5, &image, &mapping, region);
        let expected = texture::to_color_image_region(&image, &mapping, &region);
        assert_eq!((drawn.generation, drawn.region), (5, region));
        assert_eq!(drawn.colour.pixels, expected.pixels);
    }

    #[test]
    fn what_is_asked_for_is_drawn_and_comes_back() {
        let mut renderer = Renderer::new();
        let image = frame(32, 32);
        renderer.request_overview(1, Arc::clone(&image), None);
        renderer.request_detail(
            1,
            image,
            Mapping::range(0.0, 1.0),
            DetailRegion {
                x: 0,
                y: 0,
                width: 8,
                height: 8,
            },
        );
        assert!(renderer.is_busy());
        let (overviews, details) = settle(&mut renderer);
        assert_eq!(overviews.len(), 1);
        assert_eq!(details.len(), 1);
        assert_eq!(overviews[0].generation, 1);
        assert_eq!(details[0].region.width, 8);
    }

    #[test]
    fn a_detail_asked_for_does_not_displace_an_overview_waiting() {
        // One worker for both would let a pan throw away the overview of the
        // frame just stepped to.
        let mut renderer = Renderer::new();
        let image = frame(32, 32);
        renderer.request_overview(7, Arc::clone(&image), None);
        for x in 0..10 {
            renderer.request_detail(
                7,
                Arc::clone(&image),
                Mapping::range(0.0, 1.0),
                DetailRegion {
                    x,
                    y: 0,
                    width: 4,
                    height: 4,
                },
            );
        }
        let (overviews, _) = settle(&mut renderer);
        assert_eq!(
            overviews.iter().map(|o| o.generation).collect::<Vec<_>>(),
            [7]
        );
    }
}
