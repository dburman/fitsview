//! The drawing layer.
//!
//! Everything here reads [`crate::app::Model`] and produces
//! [`crate::app::Action`]s. No rules live in this module tree, which is why it
//! carries few tests of its own: the behaviour worth testing lives in
//! [`crate::app`], [`crate::view`], [`crate::texture`] and [`input`].

mod calibration;
mod dialogs;
mod filelist;
mod header;
mod histogram;
pub mod input;
mod toolbar;
mod viewer;

use std::sync::Arc;

use egui::{TextureHandle, TextureOptions, Ui};

/// What the histogram strip needs, drawn once per image with its overview.
pub struct HistogramView {
    /// The distribution of the samples.
    pub histogram: fits_core::Histogram,
    /// The stretch in force, for marking the black point and midtone.
    pub stretch: Option<fits_core::Stretch>,
}
use fits_core::stars::DetectionParams;
use fits_core::stretch::StretchParams;

use crate::app::{Action, Model};
use crate::render::{Detail, Overview, Renderer};
use crate::texture::{self, DetailRegion, Mapping};

/// Storage keys for settings that outlive a session.
const KEY_STRETCH_ENABLED: &str = "stretch_enabled";
const KEY_EXTRACT_BACKGROUND: &str = "extract_background";
const KEY_STRETCH_SHADOWS: &str = "stretch_shadows_clip";
const KEY_STRETCH_TARGET: &str = "stretch_target_bg";
const KEY_STRETCH_LINKED: &str = "stretch_linked";
const KEY_CONFIRM_EVERY_DELETE: &str = "confirm_every_delete";
const KEY_LAST_FOLDER: &str = "last_folder";
const KEY_LIBRARY: &str = "calibration_library";
const KEY_SHOW_FILELIST: &str = "show_filelist";
const KEY_SHOW_HEADER: &str = "show_header";
const KEY_SHOW_HISTOGRAM: &str = "show_histogram";
const KEY_STARS: &str = "stars_enabled";
const KEY_STAR_THRESHOLD: &str = "star_threshold";
const KEY_STAR_MINIMUM_AREA: &str = "star_minimum_area";
const KEY_STAR_LIMIT: &str = "star_limit";

/// The picture on screen: the overview of a frame, uploaded.
struct Shown {
    /// The model generation it was drawn for. Older than the model's while
    /// the next frame is being drawn, which is when it stays on screen.
    generation: u64,
    /// The size of the frame it shows, in image pixels.
    size: (usize, usize),
    /// How it was drawn, which the detail must match.
    mapping: Mapping,
    /// The uploaded pixels.
    texture: TextureHandle,
}

/// The `eframe` application: a model, the picture drawn from it, and the glue
/// between them.
pub struct FitsViewApp {
    model: Model,
    /// Draws pictures of the frame on screen, off this thread.
    renderer: Renderer,
    /// The overview on screen, if one has been drawn.
    ///
    /// Replaced only when a newer one is ready, so stepping to the next frame
    /// leaves the last one showing for the few milliseconds the new one takes
    /// to draw rather than flashing an empty window.
    shown: Option<Shown>,
    /// The generation an overview was last asked for, so that each is asked
    /// for once.
    asked: Option<u64>,
    /// The distribution of the shown frame's samples, and where the stretch
    /// puts its black point and midtone. Drawn with the overview.
    histogram: Option<HistogramView>,
    /// A full-resolution picture of the visible part of the frame, used once
    /// the zoom passes the point where the overview is being magnified.
    ///
    /// Tagged with the generation and the region, so panning within a tile
    /// reuses it and only a real change draws it again.
    detail: Option<(u64, DetailRegion, TextureHandle)>,
    /// The detail last asked for, so that each is asked for once.
    asked_detail: Option<(u64, DetailRegion)>,
    /// Whether the renderer has been told how to wake the window, which needs
    /// the window's context and so waits for the first frame.
    waking: bool,
}

impl FitsViewApp {
    /// Creates the application, optionally opening a file at startup.
    #[must_use]
    pub fn new(initial: Option<std::path::PathBuf>) -> Self {
        let mut model = Model::new();
        if let Some(path) = initial {
            model.handle(Action::Open(path));
        }
        Self {
            model,
            renderer: Renderer::new(),
            shown: None,
            asked: None,
            histogram: None,
            detail: None,
            asked_detail: None,
            waking: false,
        }
    }

    /// Creates the application, restoring settings saved by a previous session.
    ///
    /// A missing or unreadable setting falls back to its default rather than
    /// failing to start.
    #[must_use]
    pub fn with_storage(
        initial: Option<std::path::PathBuf>,
        storage: Option<&dyn eframe::Storage>,
    ) -> Self {
        let mut app = Self::new(initial);
        let Some(storage) = storage else {
            return app;
        };

        let defaults = StretchParams::default();
        app.model.stretch_enabled =
            eframe::get_value(storage, KEY_STRETCH_ENABLED).unwrap_or(false);
        app.model.extract_background =
            eframe::get_value(storage, KEY_EXTRACT_BACKGROUND).unwrap_or(false);
        app.model.stretch_params = StretchParams {
            shadows_clip: eframe::get_value(storage, KEY_STRETCH_SHADOWS)
                .unwrap_or(defaults.shadows_clip),
            target_bg: eframe::get_value(storage, KEY_STRETCH_TARGET).unwrap_or(defaults.target_bg),
            linked: eframe::get_value(storage, KEY_STRETCH_LINKED).unwrap_or(defaults.linked),
        };
        app.model.confirm_every_delete =
            eframe::get_value(storage, KEY_CONFIRM_EVERY_DELETE).unwrap_or(false);
        app.model.show_filelist = eframe::get_value(storage, KEY_SHOW_FILELIST).unwrap_or(true);
        app.model.show_header = eframe::get_value(storage, KEY_SHOW_HEADER).unwrap_or(true);
        app.model.show_histogram = eframe::get_value(storage, KEY_SHOW_HISTOGRAM).unwrap_or(false);
        app.model.stars_enabled = eframe::get_value(storage, KEY_STARS).unwrap_or(false);
        // A rich field and a sparse one want different settings, and finding
        // the ones that suit a camera and a sky takes several frames. Losing
        // them at every restart would make that work worthless.
        let star_defaults = DetectionParams::default();
        app.model.star_params = DetectionParams {
            threshold: eframe::get_value(storage, KEY_STAR_THRESHOLD)
                .unwrap_or(star_defaults.threshold),
            minimum_area: eframe::get_value(storage, KEY_STAR_MINIMUM_AREA)
                .unwrap_or(star_defaults.minimum_area),
            limit: eframe::get_value(storage, KEY_STAR_LIMIT).unwrap_or(star_defaults.limit),
            ..star_defaults
        };

        // The calibration library before the folder, so that the folder's plan
        // is worked out as soon as both are read.
        if let Some(root) = eframe::get_value::<String>(storage, KEY_LIBRARY) {
            if !root.is_empty() {
                app.model.handle(Action::SetLibrary(Some(root.into())));
            }
        }

        // Reopen the folder from last time, but only when the command line did
        // not name something, and only if it is still there.
        if app.model.folder.is_none() {
            if let Some(last) = eframe::get_value::<String>(storage, KEY_LAST_FOLDER) {
                let path = std::path::PathBuf::from(last);
                if path.is_dir() {
                    app.model.handle(Action::Open(path));
                    // Reopening is not news, and a folder that has since been
                    // emptied should not greet the user with an error.
                    app.model.error = None;
                    app.model.toast = None;
                }
            }
        }
        app
    }

    /// The current model. Useful to tests and to startup checks.
    #[must_use]
    pub fn model(&self) -> &Model {
        &self.model
    }

    /// Brings the picture on screen in step with the model: takes in whatever
    /// the renderer has finished, and asks it for whatever is now missing.
    ///
    /// Nothing here measures or converts a sample. That all happens on the
    /// renderer's threads; this only hands finished pixels to the GPU.
    fn sync_picture(&mut self, ctx: &egui::Context) {
        if !self.waking {
            let ctx = ctx.clone();
            self.renderer.set_waker(move || ctx.request_repaint());
            self.waking = true;
        }

        for overview in self.renderer.poll_overviews() {
            self.take_overview(ctx, overview);
        }
        for detail in self.renderer.poll_details() {
            self.take_detail(ctx, detail);
        }

        let Some(loaded) = &self.model.loaded else {
            self.shown = None;
            self.histogram = None;
            self.detail = None;
            return;
        };
        let generation = self.model.generation;
        let current = self
            .shown
            .as_ref()
            .is_some_and(|s| s.generation == generation);
        if !current && self.asked != Some(generation) {
            let stretch = self
                .model
                .stretch_enabled
                .then_some(self.model.stretch_params);
            self.renderer
                .request_overview(generation, Arc::clone(&loaded.image), stretch);
            self.asked = Some(generation);
        }
        self.sync_detail();
    }

    /// Puts a finished overview on screen, unless a newer one is already
    /// there.
    ///
    /// One drawn for a generation the model has since left is still taken
    /// when it is newer than what is showing: while an arrow key is held, the
    /// model moves on before each frame is drawn, and waiting for one that
    /// matches would leave the first frame showing until the key was let go.
    fn take_overview(&mut self, ctx: &egui::Context, overview: Overview) {
        if self.model.loaded.is_none()
            || self
                .shown
                .as_ref()
                .is_some_and(|s| s.generation >= overview.generation)
        {
            return;
        }
        let Overview {
            generation,
            size,
            mapping,
            colour,
            histogram,
        } = overview;
        if size.0 > texture::MAX_TEXTURE_EDGE || size.1 > texture::MAX_TEXTURE_EDGE {
            log::debug!(
                "showing {}x{} shrunk to {}x{}",
                size.0,
                size.1,
                colour.size[0],
                colour.size[1]
            );
        }
        let handle = ctx.load_texture("fits-image", colour, TextureOptions::LINEAR);
        self.histogram = Some(HistogramView {
            histogram,
            stretch: mapping.stretch(),
        });
        self.shown = Some(Shown {
            generation,
            size,
            mapping,
            texture: handle,
        });
        // A detail drawn from the old overview's mapping belongs to it.
        self.detail = None;
        self.asked_detail = None;
    }

    /// Puts a finished detail on screen, if it belongs to the overview there.
    fn take_detail(&mut self, ctx: &egui::Context, detail: Detail) {
        if !self
            .shown
            .as_ref()
            .is_some_and(|s| s.generation == detail.generation)
        {
            return;
        }
        log::debug!(
            "detail {}x{} at ({}, {})",
            detail.colour.size[0],
            detail.colour.size[1],
            detail.region.x,
            detail.region.y
        );
        // Nearest, not linear: the point of this picture is to show the pixels
        // as they are, and smoothing them would undo that.
        let handle = ctx.load_texture("fits-detail", detail.colour, TextureOptions::NEAREST);
        self.detail = Some((detail.generation, detail.region, handle));
    }

    /// Asks for the visible part of the frame at full resolution, when the
    /// overview is being magnified.
    ///
    /// Without this, "100%" on a full-frame image shows a texture that was
    /// shrunk to fit the size limit and then stretched back out, which is a
    /// blur rather than the image, and defeats the purpose of looking closely
    /// at a frame at all.
    fn sync_detail(&mut self) {
        let Some(loaded) = &self.model.loaded else {
            return;
        };
        // A newly opened image has not been fitted yet, so the zoom still holds
        // whatever the previous view had. Asking now would draw a detail for a
        // view about to be replaced.
        if self.model.needs_fit {
            self.detail = None;
            return;
        }
        let image = &loaded.image;
        let factor =
            texture::downsample_factor(image.width, image.height, texture::MAX_TEXTURE_EDGE);
        let Some(region) = texture::detail_region_for(
            (image.width, image.height),
            factor,
            &self.model.view,
            self.model.viewport,
        ) else {
            self.detail = None;
            return;
        };

        // The detail must be drawn the way the overview under it was, so it
        // waits for the overview of this frame.
        let generation = self.model.generation;
        let Some(shown) = self.shown.as_ref().filter(|s| s.generation == generation) else {
            return;
        };
        let wanted = (generation, region);
        let have = self.detail.as_ref().map(|(g, r, _)| (*g, *r));
        if have == Some(wanted) || self.asked_detail == Some(wanted) {
            return;
        }
        self.renderer
            .request_detail(generation, Arc::clone(image), shown.mapping.clone(), region);
        self.asked_detail = Some(wanted);
    }

    /// The overview to draw, if there is one that fits the frame on screen.
    ///
    /// One of another frame of the same size stands in while this one is
    /// drawn. One of a different size would be stretched across the wrong
    /// rectangle, so nothing is drawn instead.
    fn texture_to_draw(&self) -> Option<TextureHandle> {
        let loaded = self.model.loaded.as_ref()?;
        let shown = self.shown.as_ref()?;
        (shown.size == (loaded.image.width, loaded.image.height)).then(|| shown.texture.clone())
    }

    /// The detail to draw over the overview, if one belongs to it.
    fn detail_to_draw(&self) -> Option<(DetailRegion, TextureHandle)> {
        let shown = self.shown.as_ref()?;
        let (generation, region, handle) = self.detail.as_ref()?;
        (*generation == shown.generation).then(|| (*region, handle.clone()))
    }
}

impl eframe::App for FitsViewApp {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, KEY_STRETCH_ENABLED, &self.model.stretch_enabled);
        eframe::set_value(
            storage,
            KEY_EXTRACT_BACKGROUND,
            &self.model.extract_background,
        );
        let library = self
            .model
            .library_root
            .as_ref()
            .map_or_else(String::new, |root| root.display().to_string());
        eframe::set_value(storage, KEY_LIBRARY, &library);
        eframe::set_value(
            storage,
            KEY_STRETCH_SHADOWS,
            &self.model.stretch_params.shadows_clip,
        );
        eframe::set_value(
            storage,
            KEY_STRETCH_TARGET,
            &self.model.stretch_params.target_bg,
        );
        eframe::set_value(
            storage,
            KEY_STRETCH_LINKED,
            &self.model.stretch_params.linked,
        );
        eframe::set_value(
            storage,
            KEY_CONFIRM_EVERY_DELETE,
            &self.model.confirm_every_delete,
        );
        eframe::set_value(storage, KEY_SHOW_FILELIST, &self.model.show_filelist);
        eframe::set_value(storage, KEY_SHOW_HEADER, &self.model.show_header);
        eframe::set_value(storage, KEY_SHOW_HISTOGRAM, &self.model.show_histogram);
        eframe::set_value(storage, KEY_STARS, &self.model.stars_enabled);
        eframe::set_value(
            storage,
            KEY_STAR_THRESHOLD,
            &self.model.star_params.threshold,
        );
        eframe::set_value(
            storage,
            KEY_STAR_MINIMUM_AREA,
            &self.model.star_params.minimum_area,
        );
        eframe::set_value(storage, KEY_STAR_LIMIT, &self.model.star_params.limit);
        if let Some(folder) = self.model.folder.as_ref() {
            eframe::set_value(storage, KEY_LAST_FOLDER, &folder.dir.display().to_string());
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        // Collect anything the worker finished since the last frame. Painting
        // continues either way; this never blocks.
        if self.model.poll() {
            ui.ctx().request_repaint();
        }

        for action in toolbar::show(ui, &self.model) {
            self.model.handle(action);
        }
        for action in filelist::show(ui, &self.model) {
            self.model.handle(action);
        }
        for action in calibration::show(ui, &self.model) {
            self.model.handle(action);
        }

        self.sync_picture(ui.ctx());
        let histogram = self
            .histogram
            .as_ref()
            .filter(|_| self.model.show_histogram);
        for action in histogram::show(ui, &self.model, histogram) {
            self.model.handle(action);
        }

        let texture = self.texture_to_draw();
        let detail = self.detail_to_draw();
        let drawing = self.model.loaded.is_some() && texture.is_none();
        for action in viewer::show(
            ui,
            &mut self.model,
            texture.as_ref(),
            detail.as_ref(),
            drawing,
        ) {
            self.model.handle(action);
        }
        for action in dialogs::show(ui, &self.model) {
            self.model.handle(action);
        }

        // The scroll request is for the frame that has just been drawn.
        self.model.scroll_to_selection = false;

        // Toasts disappear on their own, so keep painting while one is up.
        self.model.expire_toast();
        if self.model.toast.is_some() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }

        // While any worker is outstanding, keep asking for frames so its result
        // appears as soon as it lands rather than on the next input event.
        //
        // **After the actions, not before them.** Asking at the top of the
        // frame only covers work that was already running when the frame
        // began; work started by this frame's own actions — ticking the star
        // box, stepping to the next file — would schedule nothing, and whether
        // the answer ever appeared came down to whether egui happened to paint
        // again for some other reason. On a machine that paints only when
        // something moves, that means waiting for the mouse.
        if self.model.busy() || self.renderer.is_busy() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(16));
        }
        if let Some(wait) = self.model.next_wake() {
            ui.ctx().request_repaint_after(wait);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A storage back end held in memory, standing in for the file eframe
    /// writes. Lets the save and restore round-trip be tested without a window
    /// or a clean shutdown.
    #[derive(Default)]
    struct MemoryStorage {
        values: HashMap<String, String>,
    }

    impl eframe::Storage for MemoryStorage {
        fn get_string(&self, key: &str) -> Option<String> {
            self.values.get(key).cloned()
        }
        fn set_string(&mut self, key: &str, value: String) {
            self.values.insert(key.to_string(), value);
        }
        fn remove_string(&mut self, key: &str) {
            self.values.remove(key);
        }
        fn flush(&mut self) {}
    }

    #[test]
    fn the_neutral_background_setting_survives_a_save_and_restore() {
        let mut app = FitsViewApp::new(None);
        app.model.handle(Action::SetStretchParams(StretchParams {
            linked: false,
            ..StretchParams::default()
        }));

        let mut storage = MemoryStorage::default();
        eframe::App::save(&mut app, &mut storage);

        let restored = FitsViewApp::with_storage(None, Some(&storage));
        assert!(
            !restored.model.stretch_params.linked,
            "an unlinked stretch must come back unlinked"
        );
    }

    #[test]
    fn the_star_settings_survive_a_save_and_restore() {
        // The toggle was written and never read back: it saved, and restored
        // to off every time. Nothing tested it, and the phase that added it
        // claimed it persisted.
        let mut app = FitsViewApp::new(None);
        app.model.handle(Action::ToggleStars);
        app.model.handle(Action::SetStarParams(DetectionParams {
            threshold: 10.0,
            minimum_area: 6,
            limit: 10_000,
            ..DetectionParams::default()
        }));

        let mut storage = MemoryStorage::default();
        eframe::App::save(&mut app, &mut storage);

        let restored = FitsViewApp::with_storage(None, Some(&storage));
        assert!(restored.model.stars_enabled, "the toggle must come back on");
        assert!(
            (restored.model.star_params.threshold - 10.0).abs() < f64::EPSILON,
            "threshold came back as {}",
            restored.model.star_params.threshold
        );
        assert_eq!(restored.model.star_params.minimum_area, 6);
        assert_eq!(restored.model.star_params.limit, 10_000);
    }

    #[test]
    fn star_settings_start_at_their_defaults_when_nothing_was_saved() {
        let app = FitsViewApp::with_storage(None, Some(&MemoryStorage::default()));
        assert!(!app.model.stars_enabled, "detection is off until asked for");
        assert_eq!(app.model.star_params, DetectionParams::default());
    }

    #[test]
    fn settings_survive_a_save_and_restore() {
        let mut app = FitsViewApp::new(None);
        app.model.handle(Action::ToggleStretch);
        app.model.handle(Action::SetStretchParams(StretchParams {
            shadows_clip: -1.5,
            target_bg: 0.4,
            ..StretchParams::default()
        }));
        app.model.handle(Action::ToggleConfirmEveryDelete);

        let mut storage = MemoryStorage::default();
        eframe::App::save(&mut app, &mut storage);

        let restored = FitsViewApp::with_storage(None, Some(&storage));
        assert!(
            restored.model.stretch_enabled,
            "the stretch should come back"
        );
        assert!(
            (restored.model.stretch_params.shadows_clip - (-1.5)).abs() < f32::EPSILON,
            "got {}",
            restored.model.stretch_params.shadows_clip
        );
        assert!(
            (restored.model.stretch_params.target_bg - 0.4).abs() < f32::EPSILON,
            "got {}",
            restored.model.stretch_params.target_bg
        );
        assert!(restored.model.confirm_every_delete);
    }

    /// An application showing one small frame, settled and ready to draw.
    fn app_showing_a_frame() -> (tempfile::TempDir, FitsViewApp) {
        use fits_core::testutil::{write_synthetic, SyntheticSpec};
        let dir = tempfile::tempdir().unwrap();
        write_synthetic(
            dir.path(),
            "light.fits",
            &SyntheticSpec::new(32, 32, 16),
            &(0..1024).map(f64::from).collect::<Vec<_>>(),
        )
        .unwrap();
        let mut app = FitsViewApp::new(None);
        app.model.handle(Action::Open(dir.path().to_path_buf()));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.model.loaded.is_none() && std::time::Instant::now() < deadline {
            app.model.poll();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        (dir, app)
    }

    /// A context that accepts textures as large as a real GPU does.
    ///
    /// One made with nothing told it allows 2048 pixels, smaller than the
    /// 4096 the overview of a large frame is shrunk to.
    fn context() -> egui::Context {
        let ctx = egui::Context::default();
        let _ = ctx.run_ui(
            egui::RawInput {
                max_texture_side: Some(16_384),
                ..egui::RawInput::default()
            },
            |_| {},
        );
        ctx
    }

    /// Lets the renderer finish whatever it was asked for, taking it in as the
    /// window would.
    fn settle(app: &mut FitsViewApp, ctx: &egui::Context) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            app.sync_picture(ctx);
            let current = app
                .shown
                .as_ref()
                .is_some_and(|s| s.generation == app.model.generation);
            if current && !app.renderer.is_busy() {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the picture was never drawn"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[test]
    fn nothing_is_drawn_on_the_interface_thread() {
        // Measuring the stretch and converting every sample took 16 ms on a
        // mono frame and 26 ms on colour, where the window is drawn. The frame
        // that asks for a picture must return without one.
        let (_dir, mut app) = app_showing_a_frame();
        let ctx = context();
        app.sync_picture(&ctx);
        assert!(
            app.shown.is_none(),
            "it was drawn here rather than handed off"
        );
        assert_eq!(app.asked, Some(app.model.generation));
        assert!(app.renderer.is_busy());
    }

    #[test]
    fn the_picture_arrives_and_is_asked_for_once() {
        let (_dir, mut app) = app_showing_a_frame();
        let ctx = context();
        settle(&mut app, &ctx);
        assert!(app.texture_to_draw().is_some());
        assert!(app.histogram.is_some(), "the histogram comes with it");

        // Frames that change nothing ask for nothing.
        for _ in 0..5 {
            app.sync_picture(&ctx);
            assert!(
                !app.renderer.is_busy(),
                "an unchanged frame was drawn again"
            );
        }
    }

    #[test]
    fn the_tone_mapping_follows_the_stretch() {
        let (_dir, mut app) = app_showing_a_frame();
        let ctx = context();
        settle(&mut app, &ctx);
        assert_eq!(app.shown.as_ref().unwrap().mapping.stretch(), None);
        assert!(app.histogram.as_ref().unwrap().stretch.is_none());

        app.model.handle(Action::ToggleStretch);
        settle(&mut app, &ctx);
        let stretch = app.shown.as_ref().unwrap().mapping.stretch();
        assert!(stretch.is_some(), "the stretch should be recorded");
        assert_eq!(
            app.histogram.as_ref().unwrap().stretch,
            stretch,
            "the histogram marks what the picture shows"
        );
    }

    #[test]
    fn the_histogram_is_not_rebuilt_while_the_image_is_unchanged() {
        let (_dir, mut app) = app_showing_a_frame();
        let ctx = context();
        app.model.handle(Action::ToggleHistogram);
        app.model.handle(Action::ToggleStretch);
        settle(&mut app, &ctx);

        // Mark the copy held. Drawing it again would discard the mark.
        app.histogram.as_mut().unwrap().histogram.counted = 12_345;
        settle(&mut app, &ctx);
        assert_eq!(
            app.histogram.as_ref().unwrap().histogram.counted,
            12_345,
            "an unchanged image must not be measured again"
        );

        app.model.generation += 1;
        settle(&mut app, &ctx);
        assert_ne!(
            app.histogram.as_ref().unwrap().histogram.counted,
            12_345,
            "a changed image should be measured afresh"
        );
    }

    #[test]
    fn the_last_picture_stays_until_the_next_is_drawn() {
        // Stepping to the next frame must not flash an empty window while it
        // is drawn.
        let (_dir, mut app) = app_showing_a_frame();
        let ctx = context();
        settle(&mut app, &ctx);
        let before = app.shown.as_ref().unwrap().generation;

        app.model.generation += 1;
        app.sync_picture(&ctx);
        assert_eq!(app.shown.as_ref().unwrap().generation, before);
        assert!(app.texture_to_draw().is_some(), "the old picture stays up");

        settle(&mut app, &ctx);
        assert_eq!(app.shown.as_ref().unwrap().generation, app.model.generation);
    }

    #[test]
    fn a_picture_of_another_size_is_not_drawn_over_a_frame() {
        let (_dir, mut app) = app_showing_a_frame();
        let ctx = context();
        settle(&mut app, &ctx);
        app.shown.as_mut().unwrap().size = (16, 16);
        assert!(
            app.texture_to_draw().is_none(),
            "it would be stretched across the wrong rectangle"
        );
    }

    #[test]
    fn an_older_picture_never_replaces_a_newer_one() {
        // Answers can come back after a newer one has been taken: the overview
        // worker finishes what it started even when it is no longer wanted.
        let (_dir, mut app) = app_showing_a_frame();
        let ctx = context();
        app.model.generation += 5;
        settle(&mut app, &ctx);
        let newest = app.shown.as_ref().unwrap().generation;

        let image = Arc::clone(&app.model.loaded.as_ref().unwrap().image);
        let older = crate::render::draw_overview(newest - 1, &image, None);
        app.take_overview(&ctx, older);
        assert_eq!(app.shown.as_ref().unwrap().generation, newest);
    }

    #[test]
    fn zooming_in_on_a_large_frame_draws_its_detail_off_the_interface_thread() {
        use fits_core::testutil::{write_synthetic, SyntheticSpec};
        // Wider than the largest texture, so the overview is shrunk and "100%"
        // needs a detail to show the real pixels.
        let width = texture::MAX_TEXTURE_EDGE + 8;
        let dir = tempfile::tempdir().unwrap();
        #[allow(clippy::cast_precision_loss)]
        let pixels: Vec<f64> = (0..width * 16).map(|i| (i % 1000) as f64).collect();
        write_synthetic(
            dir.path(),
            "wide.fits",
            &SyntheticSpec::new(width, 16, 16),
            &pixels,
        )
        .unwrap();
        let mut app = FitsViewApp::new(None);
        app.model.handle(Action::Open(dir.path().to_path_buf()));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.model.loaded.is_none() && std::time::Instant::now() < deadline {
            app.model.poll();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
        app.model.set_viewport(viewport);
        app.model.handle(Action::ActualSize);

        let ctx = context();
        app.sync_picture(&ctx);
        assert!(
            app.asked_detail.is_none(),
            "the detail waits for its overview, whose mapping it must share"
        );
        // Settling takes in the overview, which asks for the detail, and then
        // waits for that too.
        settle(&mut app, &ctx);
        assert!(app.asked_detail.is_some());
        let (region, _) = app.detail_to_draw().expect("the detail should be drawn");
        assert!(region.width <= width && region.height <= 16);

        // A new frame's overview takes the old detail with it, and the new
        // frame's own detail follows.
        app.model.generation += 1;
        let image = Arc::clone(&app.model.loaded.as_ref().unwrap().image);
        let next = crate::render::draw_overview(app.model.generation, &image, None);
        app.take_overview(&ctx, next);
        assert!(
            app.detail_to_draw().is_none(),
            "a detail drawn for another frame must not be shown over this one"
        );
        settle(&mut app, &ctx);
        assert_eq!(
            app.detail.as_ref().map(|(g, _, _)| *g),
            Some(app.model.generation)
        );
    }

    #[test]
    fn the_collapsed_file_list_stays_collapsed_next_time() {
        let mut app = FitsViewApp::new(None);
        app.model.handle(Action::ToggleFileList);
        assert!(!app.model.show_filelist);

        let mut storage = MemoryStorage::default();
        eframe::App::save(&mut app, &mut storage);

        let restored = FitsViewApp::with_storage(None, Some(&storage));
        assert!(!restored.model.show_filelist);
    }

    #[test]
    fn the_metadata_section_state_is_remembered() {
        let mut app = FitsViewApp::new(None);
        app.model.handle(Action::ToggleHeader);
        assert!(!app.model.show_header);

        let mut storage = MemoryStorage::default();
        eframe::App::save(&mut app, &mut storage);

        let restored = FitsViewApp::with_storage(None, Some(&storage));
        assert!(!restored.model.show_header);
    }

    #[test]
    fn the_file_list_is_visible_on_a_first_run() {
        let app = FitsViewApp::with_storage(None, Some(&MemoryStorage::default()));
        assert!(app.model.show_filelist, "it should not start hidden");
    }

    #[test]
    fn the_last_folder_is_reopened_on_a_later_run() {
        use fits_core::testutil::{write_synthetic, SyntheticSpec};

        let dir = tempfile::tempdir().unwrap();
        write_synthetic(
            dir.path(),
            "light.fits",
            &SyntheticSpec::new(4, 4, 16),
            &[1.0; 16],
        )
        .unwrap();

        let mut app = FitsViewApp::new(None);
        app.model.handle(Action::Open(dir.path().to_path_buf()));

        let mut storage = MemoryStorage::default();
        eframe::App::save(&mut app, &mut storage);

        let restored = FitsViewApp::with_storage(None, Some(&storage));
        assert_eq!(
            restored.model.folder.as_ref().map(|f| f.dir.clone()),
            Some(dir.path().to_path_buf())
        );
    }

    #[test]
    fn a_folder_named_on_the_command_line_wins_over_the_saved_one() {
        use fits_core::testutil::{write_synthetic, SyntheticSpec};

        let saved_dir = tempfile::tempdir().unwrap();
        let asked_dir = tempfile::tempdir().unwrap();
        for dir in [saved_dir.path(), asked_dir.path()] {
            write_synthetic(dir, "light.fits", &SyntheticSpec::new(4, 4, 16), &[1.0; 16]).unwrap();
        }

        let mut storage = MemoryStorage::default();
        eframe::set_value(
            &mut storage,
            KEY_LAST_FOLDER,
            &saved_dir.path().display().to_string(),
        );

        let app = FitsViewApp::with_storage(Some(asked_dir.path().to_path_buf()), Some(&storage));
        assert_eq!(
            app.model.folder.as_ref().map(|f| f.dir.clone()),
            Some(asked_dir.path().to_path_buf()),
            "the command line should take precedence"
        );
    }

    #[test]
    fn a_saved_folder_that_no_longer_exists_is_skipped_quietly() {
        let mut storage = MemoryStorage::default();
        eframe::set_value(
            &mut storage,
            KEY_LAST_FOLDER,
            &"/definitely/not/here".to_string(),
        );

        let app = FitsViewApp::with_storage(None, Some(&storage));
        assert!(app.model.folder.is_none());
        assert!(
            app.model.error.is_none(),
            "a missing folder is not an error"
        );
    }

    #[test]
    fn background_extraction_is_remembered() {
        let mut storage = MemoryStorage::default();
        let mut app = FitsViewApp::with_storage(None, Some(&storage));
        assert!(!app.model.extract_background, "off until asked for");
        app.model.extract_background = true;
        eframe::App::save(&mut app, &mut storage);
        let restored = FitsViewApp::with_storage(None, Some(&storage));
        assert!(restored.model.extract_background);
    }

    #[test]
    fn a_first_run_with_no_saved_settings_uses_the_defaults() {
        let storage = MemoryStorage::default();
        let app = FitsViewApp::with_storage(None, Some(&storage));
        assert!(!app.model.stretch_enabled);
        assert_eq!(app.model.stretch_params, StretchParams::default());
        assert!(!app.model.confirm_every_delete);
    }

    #[test]
    fn damaged_settings_fall_back_to_the_defaults_rather_than_failing_to_start() {
        let mut storage = MemoryStorage::default();
        eframe::Storage::set_string(
            &mut storage,
            KEY_STRETCH_ENABLED,
            "not a boolean".to_string(),
        );
        eframe::Storage::set_string(&mut storage, KEY_STRETCH_TARGET, "{{{".to_string());

        let app = FitsViewApp::with_storage(None, Some(&storage));
        assert!(!app.model.stretch_enabled);
        assert_eq!(app.model.stretch_params, StretchParams::default());
    }

    #[test]
    fn starting_without_any_storage_is_fine() {
        let app = FitsViewApp::with_storage(None, None);
        assert_eq!(app.model.stretch_params, StretchParams::default());
    }
}
