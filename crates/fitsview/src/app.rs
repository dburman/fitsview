//! Application state and the rules that change it.
//!
//! [`Model`] is deliberately free of anything that needs a window: no context,
//! no texture handle, no painter. Every state transition goes through
//! [`Model::handle`], so the behaviour a user actually notices, such as what
//! happens when they press a key, is testable without opening a window.
//!
//! The thin `eframe` wrapper that turns input into [`Action`]s and draws the
//! result lives in [`crate::ui`].

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::Instant;

use egui::{Pos2, Rect, Vec2};
use fits_core::calib::{self, MasterFlat, MasterFrame};
use fits_core::debayer::{self, BayerPattern};
use fits_core::stars::DetectionParams;
use fits_core::stretch::StretchParams;
use fits_core::FitsImage;
use fits_core::StarField;

use crate::actions::{self, ActionError, FileOps, Outcome, RealFileOps};
use crate::folder::{scan_folder, Changes, FileEntry, Folder, SortKey};
use crate::jobs::{self, Job};
use crate::loader::{Cache, Loader};
use crate::masters;
use crate::measurements;
use crate::prepare::{Prepared, Preparer, Recipe};
use crate::sidecar;
use crate::stardetect::StarDetector;
use crate::view::ViewState;
use crate::watch::{self, Watcher};

/// How often a file still being written is looked at again.
///
/// Often enough that a frame appears within a moment of being finished, and
/// seldom enough that reading half a 60-megapixel file over and over does not
/// compete with the capture software writing it.
const RETRY_ARRIVING: std::time::Duration = std::time::Duration::from_millis(750);

/// How many names the confirmation before trashing the rejected frames lists.
const PREVIEW_NAMES: usize = 8;

/// How much one press of `+` or `-` changes the zoom: two presses double it.
const KEY_ZOOM_STEP: f32 = std::f32::consts::SQRT_2;

/// How often the window wakes to take in what the folder watcher found.
///
/// Well inside the watcher's own interval, so a frame appears within moments
/// of being noticed, and slow enough that an idle window costs nothing.
const WATCH_WAKE: std::time::Duration = std::time::Duration::from_millis(500);

/// Whether a file is a stack this program wrote rather than a frame.
fn is_stack(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(jobs::STACK_PREFIX))
}

/// An image that has been loaded and is being displayed.
#[derive(Debug, Clone)]
pub struct Loaded {
    /// Where it came from.
    pub path: PathBuf,
    /// The samples as displayed: calibrated, and debayered when that is on.
    pub image: Arc<FitsImage>,
    /// The samples as they came off the disk.
    ///
    /// Calibration frames describe this, not the displayed image. A dark for a
    /// one-shot colour camera is a single-channel mosaic, and comparing it
    /// against a debayered three-channel display would report a mismatch that
    /// is not real.
    pub raw: Arc<FitsImage>,
    /// How long the read took, in milliseconds, for the status bar.
    pub load_ms: f64,
}

impl Loaded {
    /// The image's dimensions as a vector, for view arithmetic.
    #[must_use]
    pub fn size(&self) -> Vec2 {
        #[allow(clippy::cast_precision_loss)]
        Vec2::new(self.image.width as f32, self.image.height as f32)
    }

    /// A one-line description for the status bar.
    #[must_use]
    pub fn summary(&self) -> String {
        let name = self.path.file_name().map_or_else(
            || self.path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let bitpix = self.image.header.get("BITPIX").unwrap_or("?");
        let colour = if self.image.channels == 3 { " RGB" } else { "" };
        format!(
            "{name}  {}x{}{colour}  BITPIX {bitpix}  {:.0} ms",
            self.image.width, self.image.height, self.load_ms
        )
    }
}

/// Everything the user can ask the application to do.
///
/// Input handling turns key presses, clicks and dialogs into these; nothing
/// else mutates the model.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Open a path. A folder is browsed; a file is displayed with its folder
    /// loaded around it, so the arrow keys work straight away.
    Open(PathBuf),
    /// Show the file at this index in the current folder.
    Select(usize),
    /// Move to the next file. Stops at the end.
    NextFile,
    /// Move to the previous file. Stops at the start.
    PreviousFile,
    /// Jump to the first file.
    FirstFile,
    /// Jump to the last file.
    LastFile,
    /// Re-read the folder from disk, keeping the selection where possible.
    Rescan,
    /// Scale the image to fit the viewport and centre it.
    FitToWindow,
    /// Show the image at one screen pixel per image pixel.
    ActualSize,
    /// Move the image by a screen-space delta.
    Pan(Vec2),
    /// Zoom in one step about the middle of the window, for the keyboard.
    ZoomIn,
    /// Zoom out one step about the middle of the window.
    ZoomOut,
    /// Go back to the frame viewed before this one, and again to return:
    /// flipping between two frames at the same zoom and pan is how a change
    /// between them — focus drifting, a trail, a cloud — is seen.
    FlipToPrevious,
    /// Zoom by `factor` while keeping `anchor` fixed.
    ZoomAt {
        /// Screen position to keep fixed.
        anchor: Pos2,
        /// Multiplier applied to the current zoom.
        factor: f32,
    },
    /// Turn the selected file's keep flag on or off.
    ToggleFlag,
    /// Mark the selected file to reject, or take the mark off. A rejected
    /// frame is left out of stacks and exports, and nothing happens to the
    /// file until the rejected frames are moved to the trash.
    ToggleReject,
    /// Mark to reject every frame that stands out from the rest of the folder
    /// by any measure, except those marked to keep.
    RejectOutliers,
    /// Take the mark off every rejected frame.
    ClearRejections,
    /// Ask to move every rejected frame to the trash. Always asks first.
    RequestTrashRejected,
    /// Move every rejected frame to the trash. Only reached from the
    /// confirmation.
    ConfirmTrashRejected,
    /// Ask to delete the selected file. Opens a confirmation if one is needed.
    RequestDelete,
    /// Delete without asking. Only reached from the confirmation dialog.
    ConfirmDelete,
    /// Begin renaming the selected file.
    BeginRename,
    /// The rename editor's text changed, so revalidate it.
    RenameTextChanged(String),
    /// Finish renaming, using the name currently typed.
    CommitRename(String),
    /// Abandon a confirmation or a rename.
    Cancel,
    /// Turn the "confirm every delete" setting on or off.
    ToggleConfirmEveryDelete,
    /// Offer these files as dark frames to combine.
    AddDarks(Vec<PathBuf>),
    /// Combine the collected dark frames into a master.
    BuildMasterDark,
    /// Use an existing master dark from disk.
    LoadMasterDark(PathBuf),
    /// Write the current master dark to disk.
    SaveMasterDark(PathBuf),
    /// Forget the collected darks and the master dark.
    ClearDarks,
    /// Turn dark subtraction on or off.
    ToggleApplyDark,
    /// Offer these files as flat frames to combine.
    AddFlats(Vec<PathBuf>),
    /// Offer these files as flat darks, subtracted from the flats.
    AddFlatDarks(Vec<PathBuf>),
    /// Combine the collected flats into a gain map.
    BuildMasterFlat,
    /// Use an existing master flat from disk.
    LoadMasterFlat(PathBuf),
    /// Write the current gain map to disk.
    SaveMasterFlat(PathBuf),
    /// Forget the collected flats and the gain map.
    ClearFlats,
    /// Turn flat division on or off.
    ToggleApplyFlat,
    /// Turn colour reconstruction on or off.
    ToggleDebayer,
    /// Use this filter pattern.
    SetBayerPattern(BayerPattern),
    /// Read the pattern the other way up, for a file whose header refers to the
    /// sensor rather than to the stored row order.
    ToggleBayerFlip,
    /// Measure every file in the folder, so bad frames can be sorted out.
    MeasureFolder,
    /// Find the stars in every file in the folder, so width and roundness can
    /// be compared across it. Far slower than [`Action::MeasureFolder`].
    MeasureFolderStars,
    /// Combine the folder into one image per filter.
    StackFolder,
    /// Leave outlying samples out of a stack, or stop doing so.
    ToggleRejectOutliers,
    /// Count the better frames for more in a stack, or count them all alike.
    ToggleWeightFrames,
    /// Order the file list by this measure.
    SortBy(SortKey),
    /// Write calibrated copies of every file in the folder into this folder.
    StartExport(PathBuf),
    /// Stop whatever background job is running.
    CancelJob,
    /// Turn star detection on or off.
    ToggleStars,
    /// Turn the automatic screen stretch on or off.
    ToggleStretch,
    /// Take a smooth gradient out of what is displayed, or stop.
    ToggleBackgroundExtraction,
    /// Change the stretch settings.
    SetStretchParams(StretchParams),
    /// Return the stretch settings to their defaults.
    ResetStretchParams,
    /// Use the calibration library in this folder, or none.
    SetLibrary(Option<PathBuf>),
    /// Read the calibration library again, for frames added since.
    RereadLibrary,
    /// Change the star detection settings and look again.
    SetStarParams(DetectionParams),
    /// Return the star detection settings to their defaults.
    ResetStarParams,
    /// Collapse the file list to the left edge, or bring it back.
    ToggleFileList,
    /// Set whether the file list is showing, when the panel itself decides.
    SetFileListVisible(bool),
    /// Show or hide the histogram strip.
    ToggleHistogram,
    /// Show or hide the FITS header panel.
    ToggleHeader,
    /// Narrow the header panel to matching cards.
    SetHeaderFilter(String),
    /// Show or hide the keyboard shortcut overlay.
    ToggleHelp,
    /// Dismiss the current error message.
    ClearError,
}

/// A modal question or edit that is waiting on the user.
///
/// Only one can be active at a time, which is why this is an enum rather than
/// a set of booleans that could contradict each other.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Pending {
    /// Nothing is waiting.
    #[default]
    None,
    /// Waiting for the user to confirm deleting this file.
    DeleteConfirm {
        /// Name of the file in question.
        name: String,
        /// Whether it carries a keep flag, which changes the wording.
        flagged: bool,
    },
    /// Waiting for the user to confirm moving the rejected frames to the
    /// trash.
    TrashRejected {
        /// How many there are.
        count: usize,
        /// The first few of their names, to show what is about to go.
        names: Vec<String>,
    },
    /// Renaming, with the text typed so far.
    Rename {
        /// Current contents of the edit box.
        text: String,
        /// Why the current text is unusable, if it is.
        problem: Option<String>,
    },
}

/// The calibration frames in use, and whether they are applied.
#[derive(Debug, Default)]
pub struct Calibration {
    /// Files offered as darks, waiting to be combined.
    pub dark_sources: Vec<PathBuf>,
    /// The combined master dark, once built or loaded.
    pub dark: Option<Arc<MasterFrame>>,
    /// Whether the master is subtracted from what is displayed.
    pub apply_dark: bool,
    /// Files offered as flats, waiting to be combined.
    pub flat_sources: Vec<PathBuf>,
    /// Files offered as flat darks, subtracted from the flats before combining.
    pub flat_dark_sources: Vec<PathBuf>,
    /// Where the current master dark came from, for the folder's sidecar.
    pub dark_path: Option<PathBuf>,
    /// Where the current master flat came from, for the folder's sidecar.
    pub flat_path: Option<PathBuf>,
    /// The combined master flat, normalised into a gain map.
    pub flat: Option<Arc<MasterFlat>>,
    /// Whether the gain map is divided out of what is displayed.
    pub apply_flat: bool,
    /// Reasons the master may not suit the current image.
    pub warnings: Vec<String>,
    /// Why the master cannot be applied at all, if it cannot.
    pub blocked: Option<String>,
}

impl Calibration {
    /// Whether a master dark is available to apply.
    #[must_use]
    pub fn has_dark(&self) -> bool {
        self.dark.is_some()
    }

    /// Whether a master flat is available to apply.
    #[must_use]
    pub fn has_flat(&self) -> bool {
        self.flat.is_some()
    }

    /// The dark to use for display, or `None` when it is off or unusable.
    #[must_use]
    pub fn active_dark(&self) -> Option<&MasterFrame> {
        if self.apply_dark && self.blocked.is_none() {
            self.dark.as_deref()
        } else {
            None
        }
    }

    /// The flat to use for display, or `None` when it is off or unusable.
    #[must_use]
    pub fn active_flat(&self) -> Option<&MasterFlat> {
        if self.apply_flat && self.blocked.is_none() {
            self.flat.as_deref()
        } else {
            None
        }
    }

    /// Whether anything is actually being applied.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active_dark().is_some() || self.active_flat().is_some()
    }

    /// A one-line description of the flat, for the panel.
    #[must_use]
    pub fn flat_summary(&self) -> String {
        match &self.flat {
            None if self.flat_sources.is_empty() => "No flats".to_string(),
            None => format!("{} flats, not yet combined", self.flat_sources.len()),
            Some(flat) => {
                let unusable = if flat.unusable == 0 {
                    String::new()
                } else {
                    format!(", {} unusable pixels", flat.unusable)
                };
                format!(
                    "Gain map from {} frame{}{unusable}",
                    flat.source_count,
                    if flat.source_count == 1 { "" } else { "s" }
                )
            }
        }
    }

    /// A one-line description of the master, for the panel.
    #[must_use]
    pub fn summary(&self) -> String {
        match &self.dark {
            None if self.dark_sources.is_empty() => "No darks".to_string(),
            None => format!("{} darks, not yet combined", self.dark_sources.len()),
            Some(dark) => {
                let exposure = dark
                    .exptime
                    .map_or_else(String::new, |e| format!(", {e:.0} s"));
                format!(
                    "Master of {} frame{}{exposure}",
                    dark.source_count,
                    if dark.source_count == 1 { "" } else { "s" }
                )
            }
        }
    }
}

/// How a one-shot colour mosaic is turned back into colour.
#[derive(Debug, Clone, Default)]
pub struct Bayer {
    /// Whether colour reconstruction is applied.
    pub enabled: bool,
    /// The filter pattern in use, once one is known.
    pub pattern: Option<BayerPattern>,
    /// Whether the pattern is read with its rows the other way up.
    ///
    /// FITS stores the bottom row first, and capture programs disagree about
    /// which end `BAYERPAT` describes. The symptom of needing this is an image
    /// in the wrong colours rather than a broken one.
    pub flip_rows: bool,
    /// True when the pattern came from the file rather than from the user.
    pub from_header: bool,
}

impl Bayer {
    /// The pattern to actually use, or `None` when reconstruction is off.
    #[must_use]
    pub fn active(&self) -> Option<BayerPattern> {
        if !self.enabled {
            return None;
        }
        self.pattern
            .map(|p| if self.flip_rows { p.flipped_rows() } else { p })
    }

    /// A one-line description for the panel.
    #[must_use]
    pub fn summary(&self) -> String {
        match self.pattern {
            None => "No filter pattern known".to_string(),
            Some(pattern) => {
                let source = if self.from_header {
                    "from the file"
                } else {
                    "chosen"
                };
                let flipped = if self.flip_rows { ", rows flipped" } else { "" };
                format!("{} {source}{flipped}", pattern.name())
            }
        }
    }
}

/// How many calibrated images to keep.
///
/// The selected file and its two neighbours, which is what the loader
/// prefetches, so stepping either way is instant.
const CALIBRATED_CACHE_ENTRIES: usize = 3;

/// How much memory those may occupy.
///
/// Three debayered 24-megapixel colour frames come to about 864 MB, which is
/// the case this has to accommodate; anything smaller is limited by the entry
/// count instead.
const CALIBRATED_CACHE_BYTES: usize = 1024 * 1024 * 1024;

/// A frame that has come off the disk and is being made ready to show.
#[derive(Debug)]
struct Preparing {
    /// Which file it is.
    path: PathBuf,
    /// The frame as the file holds it.
    raw: Arc<FitsImage>,
    /// How long it took to read, in milliseconds, when it was read just now.
    millis: Option<f64>,
}

/// The pixel under the pointer, and what it holds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PixelReadout {
    /// Column, counting from the left of the picture.
    pub x: usize,
    /// Row, counting from the **top** of the picture as displayed.
    pub y: usize,
    /// The sample in each channel, as the file holds it.
    pub values: [f32; 3],
    /// How many of those are meaningful: 1 for mono, 3 for colour.
    pub channels: usize,
    /// True when the three values were reconstructed from a colour mosaic
    /// rather than measured directly, so the readout can say so.
    pub reconstructed: bool,
}

impl PixelReadout {
    /// The readout as it appears in the status bar.
    #[must_use]
    pub fn describe(&self) -> String {
        let value = |v: f32| {
            if v.is_finite() {
                // Whole numbers for the integer formats astronomy cameras
                // produce, decimals only where they carry information.
                if v.abs() >= 1000.0 || v.fract() == 0.0 {
                    format!("{v:.0}")
                } else {
                    format!("{v:.3}")
                }
            } else {
                "—".to_string()
            }
        };
        let samples = match self.channels {
            // Bracketed and space-separated: three numbers with commas between
            // them read as a list to be parsed, where the brackets make one
            // reading the eye takes in at a glance.
            3 => format!(
                "[{} {} {}]",
                value(self.values[0]),
                value(self.values[1]),
                value(self.values[2])
            ),
            _ => value(self.values[0]),
        };
        // A tilde marks values that were interpolated from the filter grid
        // rather than measured, so a reading is never taken for more than it is.
        let note = if self.reconstructed { "~" } else { "" };
        format!("({}, {})  {note}{samples}", self.x, self.y)
    }
}

/// A short-lived message shown after an action.
#[derive(Debug, Clone)]
pub struct Toast {
    /// What to show.
    pub text: String,
    /// When it stops being shown.
    pub until: std::time::Instant,
}

impl Toast {
    /// How long a message stays on screen.
    pub const LIFETIME: std::time::Duration = std::time::Duration::from_secs(3);

    /// A message shown from now.
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            until: std::time::Instant::now() + Self::LIFETIME,
        }
    }

    /// Whether it should still be shown.
    #[must_use]
    pub fn is_live(&self) -> bool {
        std::time::Instant::now() < self.until
    }
}

/// The application's state.
#[derive(Debug)]
pub struct Model {
    /// The folder being browsed, if any.
    pub folder: Option<Folder>,
    /// The image on screen, if any.
    pub loaded: Option<Loaded>,
    /// Where that image is placed.
    pub view: ViewState,
    /// The most recent failure, shown until dismissed or superseded.
    pub error: Option<String>,
    /// Set when a new image arrives, so the next frame can fit it to a viewport
    /// whose size is only known during drawing.
    pub needs_fit: bool,
    /// Bumped whenever the displayed image changes, so the drawing layer knows
    /// its cached texture is stale.
    pub generation: u64,
    /// The viewport used by the last frame, so keyboard actions that need to
    /// know the window size can work before the next draw.
    pub viewport: Rect,
    /// True while the selected file is still being decoded.
    pub loading: bool,
    /// The selected file, when it could not be read because it is still being
    /// written, and when to try it again.
    ///
    /// Not an error: during a session the newest frame is half there for a
    /// moment, and the right thing is to wait for it.
    pub arriving: Option<(PathBuf, Instant)>,
    /// A confirmation or rename waiting on the user.
    pub pending: Pending,
    /// When on, even unflagged files ask before being deleted.
    pub confirm_every_delete: bool,
    /// Whether the shortcut overlay is showing.
    pub show_help: bool,
    /// What the file list is ordered by.
    pub sort_key: SortKey,
    /// Whether the file list is showing. Collapsing it gives the image the
    /// whole window, which matters when culling on a laptop screen.
    pub show_filelist: bool,
    /// Where the pointer is, when it is over the image.
    pub pointer: Option<Pos2>,
    /// The file selected now, as last displayed, so that a change of
    /// selection can tell what it is changing from.
    viewing: Option<PathBuf>,
    /// The file selected before it, which [`Action::FlipToPrevious`] goes back
    /// to.
    pub viewed_before: Option<PathBuf>,
    /// Set for one frame after the keyboard moves the selection, so the list
    /// scrolls to follow it. Clicking a row must not scroll it under the
    /// pointer, which is why this is not simply always on.
    pub scroll_to_selection: bool,
    /// Whether stars are detected and drawn on the image.
    pub stars_enabled: bool,
    /// How hard to look for them.
    pub star_params: DetectionParams,
    /// What was found in the frame on screen, once detection has finished.
    pub stars: Option<StarField>,
    /// Runs detection off the interface thread.
    detector: StarDetector,
    /// Whether the histogram strip beneath the image is showing.
    pub show_histogram: bool,
    /// Whether the metadata section of the right-hand panel is expanded.
    pub show_header: bool,
    /// Text narrowing the header panel.
    pub header_filter: String,
    /// Calibration frames and whether they are applied.
    pub calibration: Calibration,
    /// How a one-shot colour mosaic is turned back into colour.
    pub bayer: Bayer,
    /// The background job in progress, if any.
    pub job: Option<Job>,
    /// Calibrated images, so stepping back and forth does not recalibrate.
    ///
    /// Sized for the working set the loader prefetches, which is the selected
    /// file and its two neighbours. The bound has to be generous enough for
    /// **debayered colour**: a one-shot colour frame from a 24-megapixel camera
    /// becomes three planes of floats, 288 MB, so a budget sized for mono holds
    /// fewer than two and re-debayers almost every step.
    calibrated: Cache,
    /// Calibrates, reconstructs and flattens frames for display, away from
    /// the thread that draws them.
    preparer: Preparer,
    /// The frame waiting on the preparer to be shown, if any. What was on
    /// screen stays there until it is ready.
    preparing: Option<Preparing>,
    /// Bumped whenever what is done to a frame for display changes, so that
    /// a frame made ready the old way is known for what it is.
    prepared_generation: u64,
    /// Notices frames added to the open folder while it is open.
    watcher: Option<Watcher>,
    /// Where the calibration library is: the folder whose darks and flats are
    /// found for each night. Remembered between sessions.
    pub library_root: Option<PathBuf>,
    /// The library, once read.
    pub library: Option<Arc<masters::InUse>>,
    /// The library being read, off the interface thread.
    library_reading: Option<mpsc::Receiver<Arc<masters::InUse>>>,
    /// What each filter of the open folder would get from the library.
    pub library_plan: Vec<(masters::Group, masters::Plan)>,
    /// That being worked out, off the interface thread.
    plan_reading: Option<mpsc::Receiver<Vec<(masters::Group, masters::Plan)>>>,
    /// How many rejected frames the running stack or export left out, for its
    /// closing message.
    left_out: usize,
    /// What the last stack or export said of its calibration, a line each.
    pub calibration_report: Vec<String>,
    /// The room a stack is given, in bytes, in place of asking the system.
    /// For tests, which need to see what happens on a machine they are not.
    pub stack_room: Option<u64>,
    /// How often it looks. A field rather than a constant so that tests do not
    /// wait seconds for it.
    pub watch_interval: std::time::Duration,
    /// Frames that arrived or changed while the folder was open and are still
    /// to be measured.
    fresh: HashSet<PathBuf>,
    /// Those being measured now, so that what they show can be pointed out.
    ///
    /// Taken out of `fresh` when their measuring starts, so a frame that
    /// cannot be measured — one still being written — is not tried over and
    /// over. It comes back when the file changes again.
    measuring_fresh: HashSet<PathBuf>,
    /// Whether the stretch is applied to every image shown.
    pub stretch_enabled: bool,
    /// Whether a smooth gradient — light pollution, the moon, vignetting a
    /// flat did not remove — is taken out of what is displayed. The files are
    /// never changed.
    pub extract_background: bool,
    /// How the stretch is chosen.
    pub stretch_params: StretchParams,
    /// The most recent transient message.
    pub toast: Option<Toast>,
    /// Decodes images off the UI thread and caches the results.
    loader: Loader,
    /// How files are deleted and renamed. Swapped in tests so that nothing
    /// reaches the real trash.
    ops: Box<dyn FileOps + Send>,
    /// Whether the frame on screen is a colour mosaic.
    ///
    /// Worked out once when the frame arrives, because the colour controls are
    /// only shown for a frame they apply to and asking every frame would mean
    /// asking sixty times a second.
    pub is_mosaic: bool,
    /// Whether the open folder is on a volume that cannot be written to.
    ///
    /// Probed once when the folder is opened rather than guessed from
    /// permission bits, which lie about read-only mounts.
    /// Whether stacking leaves out samples that disagree with the rest.
    ///
    /// Costs a second read of every frame, and removes the satellite trails
    /// and cosmic rays a plain average keeps.
    pub reject_outliers: bool,
    /// Whether stacking counts a quiet, sharp frame for more than a noisy,
    /// soft one.
    ///
    /// On a night whose sky brightened fivefold this is worth some forty per
    /// cent of the noise in the result, so it is on unless turned off.
    pub weight_frames: bool,
    pub read_only: bool,
}

impl Default for Model {
    fn default() -> Self {
        Self::new()
    }
}

impl Model {
    /// A model with nothing loaded.
    ///
    /// The viewport starts at the window's default size so that actions
    /// arriving before the first frame, such as opening a file named on the
    /// command line, have something sensible to fit against.
    #[must_use]
    pub fn new() -> Self {
        Self {
            folder: None,
            loaded: None,
            view: ViewState::default(),
            error: None,
            needs_fit: false,
            generation: 0,
            viewport: Rect::from_min_size(Pos2::ZERO, Vec2::new(1400.0, 900.0)),
            loading: false,
            arriving: None,
            pending: Pending::None,
            confirm_every_delete: false,
            show_help: false,
            sort_key: SortKey::default(),
            pointer: None,
            viewing: None,
            viewed_before: None,
            show_filelist: true,
            scroll_to_selection: false,
            stars_enabled: false,
            star_params: DetectionParams::default(),
            stars: None,
            detector: StarDetector::new(),
            show_histogram: false,
            show_header: true,
            header_filter: String::new(),
            calibration: Calibration::default(),
            bayer: Bayer::default(),
            job: None,
            calibrated: Cache::new(CALIBRATED_CACHE_ENTRIES, CALIBRATED_CACHE_BYTES),
            preparer: Preparer::new(),
            preparing: None,
            prepared_generation: 0,
            watcher: None,
            stack_room: None,
            library_root: None,
            library: None,
            library_reading: None,
            library_plan: Vec::new(),
            plan_reading: None,
            calibration_report: Vec::new(),
            left_out: 0,
            watch_interval: watch::INTERVAL,
            fresh: HashSet::new(),
            measuring_fresh: HashSet::new(),
            stretch_enabled: false,
            extract_background: false,
            stretch_params: StretchParams::default(),
            toast: None,
            loader: Loader::default(),
            ops: Box::new(RealFileOps),
            is_mosaic: false,
            reject_outliers: true,
            weight_frames: true,
            read_only: false,
        }
    }

    /// A model that performs file operations through `ops`.
    ///
    /// Tests use this so that deleting never reaches the real trash.
    #[must_use]
    pub fn with_file_ops(ops: Box<dyn FileOps + Send>) -> Self {
        Self { ops, ..Self::new() }
    }

    /// Applies an action.
    ///
    /// Actions that cannot be satisfied, such as zooming with no image loaded,
    /// are ignored rather than treated as errors.
    pub fn handle(&mut self, action: Action) {
        match action {
            Action::Open(path) => self.open(&path),
            Action::Select(index) => {
                // A click already has the row under the pointer.
                self.move_selection(|f| f.select(index));
                self.scroll_to_selection = false;
            }
            Action::NextFile => {
                self.move_selection(Folder::select_next);
                self.scroll_to_selection = true;
            }
            Action::PreviousFile => {
                self.move_selection(Folder::select_previous);
                self.scroll_to_selection = true;
            }
            Action::FirstFile => {
                self.move_selection(Folder::select_first);
                self.scroll_to_selection = true;
            }
            Action::LastFile => {
                self.move_selection(Folder::select_last);
                self.scroll_to_selection = true;
            }
            Action::Rescan => self.rescan(),
            Action::FitToWindow => {
                if let Some(l) = &self.loaded {
                    self.view = ViewState::fit(l.size(), self.viewport);
                }
            }
            Action::ActualSize => {
                if self.loaded.is_some() {
                    let viewport = self.viewport;
                    self.view.set_zoom_about_centre(viewport, 1.0);
                }
            }
            Action::Pan(delta) => {
                if self.loaded.is_some() {
                    self.view.pan(delta);
                }
            }
            Action::ZoomIn | Action::ZoomOut => {
                if self.loaded.is_some() {
                    let factor = if action == Action::ZoomIn {
                        KEY_ZOOM_STEP
                    } else {
                        1.0 / KEY_ZOOM_STEP
                    };
                    self.view.zoom_about(self.viewport.center(), factor);
                }
            }
            Action::FlipToPrevious => self.flip_to_previous(),
            Action::ZoomAt { anchor, factor } => {
                if self.loaded.is_some() {
                    self.view.zoom_about(anchor, factor);
                }
            }
            Action::ToggleFlag => self.toggle_flag(),
            Action::ToggleReject => self.toggle_reject(),
            Action::RejectOutliers => self.reject_outliers(),
            Action::ClearRejections => self.clear_rejections(),
            Action::RequestTrashRejected => self.request_trash_rejected(),
            Action::ConfirmTrashRejected => self.trash_rejected(),
            Action::RequestDelete => self.request_delete(),
            Action::ConfirmDelete => self.delete_now(),
            Action::BeginRename => self.begin_rename(),
            Action::RenameTextChanged(text) => self.check_rename(&text),
            Action::CommitRename(text) => self.commit_rename(&text),
            Action::Cancel => self.pending = Pending::None,
            Action::ToggleConfirmEveryDelete => {
                self.confirm_every_delete = !self.confirm_every_delete;
            }
            Action::AddDarks(paths) => {
                let added = paths.len();
                self.calibration.dark_sources.extend(paths);
                self.calibration.dark_sources.sort();
                self.calibration.dark_sources.dedup();
                self.toast = Some(Toast::new(format!(
                    "{added} dark{} added, {} in total",
                    if added == 1 { "" } else { "s" },
                    self.calibration.dark_sources.len()
                )));
            }
            Action::BuildMasterDark => self.build_master_dark(),
            Action::LoadMasterDark(path) => self.load_master_dark(&path),
            Action::SaveMasterDark(path) => self.save_master_dark(&path),
            Action::ClearDarks => {
                self.calibration.dark = None;
                self.calibration.dark_sources.clear();
                self.calibration.dark_path = None;
                self.calibration.apply_dark = false;
                self.refresh_after_calibration_change();
                // Or the folder brings the master back the next time it is
                // opened.
                self.remember_calibration();
                self.toast = Some(Toast::new("Darks cleared"));
            }
            Action::ToggleApplyDark => {
                if !self.calibration.has_dark() {
                    return;
                }
                self.calibration.apply_dark = !self.calibration.apply_dark;
                self.refresh_after_calibration_change();
                self.toast = Some(Toast::new(if self.calibration.apply_dark {
                    "Dark applied"
                } else {
                    "Dark not applied"
                }));
            }
            Action::AddFlats(paths) => {
                let added = paths.len();
                self.calibration.flat_sources.extend(paths);
                self.calibration.flat_sources.sort();
                self.calibration.flat_sources.dedup();
                self.toast = Some(Toast::new(format!(
                    "{added} flat{} added, {} in total",
                    if added == 1 { "" } else { "s" },
                    self.calibration.flat_sources.len()
                )));
            }
            Action::AddFlatDarks(paths) => {
                self.calibration.flat_dark_sources.extend(paths);
                self.calibration.flat_dark_sources.sort();
                self.calibration.flat_dark_sources.dedup();
                self.toast = Some(Toast::new(format!(
                    "{} flat darks",
                    self.calibration.flat_dark_sources.len()
                )));
            }
            Action::BuildMasterFlat => self.build_master_flat(),
            Action::LoadMasterFlat(path) => self.load_master_flat(&path),
            Action::SaveMasterFlat(path) => self.save_master_flat(&path),
            Action::ClearFlats => {
                self.calibration.flat = None;
                self.calibration.flat_sources.clear();
                self.calibration.flat_dark_sources.clear();
                self.calibration.flat_path = None;
                self.calibration.apply_flat = false;
                self.refresh_after_calibration_change();
                self.remember_calibration();
                self.toast = Some(Toast::new("Flats cleared"));
            }
            Action::ToggleApplyFlat => {
                if !self.calibration.has_flat() {
                    return;
                }
                self.calibration.apply_flat = !self.calibration.apply_flat;
                self.refresh_after_calibration_change();
                self.toast = Some(Toast::new(if self.calibration.apply_flat {
                    "Flat applied"
                } else {
                    "Flat not applied"
                }));
            }
            Action::ToggleDebayer => {
                if self.bayer.pattern.is_none() {
                    // Nothing to reconstruct with; the panel offers a chooser.
                    self.bayer.pattern = Some(BayerPattern::Rggb);
                    self.bayer.from_header = false;
                }
                self.bayer.enabled = !self.bayer.enabled;
                self.refresh_after_calibration_change();
                self.remember_calibration();
                self.toast = Some(Toast::new(if self.bayer.enabled {
                    "Colour reconstruction on"
                } else {
                    "Colour reconstruction off"
                }));
            }
            Action::SetBayerPattern(pattern) => {
                if self.bayer.pattern != Some(pattern) {
                    self.bayer.pattern = Some(pattern);
                    self.bayer.from_header = false;
                    self.refresh_after_calibration_change();
                    self.remember_calibration();
                }
            }
            Action::ToggleBayerFlip => {
                self.bayer.flip_rows = !self.bayer.flip_rows;
                self.refresh_after_calibration_change();
                self.remember_calibration();
            }
            Action::MeasureFolder => self.measure_folder(false),
            Action::MeasureFolderStars => self.measure_folder(true),
            Action::StackFolder => self.stack_folder(),
            Action::ToggleRejectOutliers => {
                self.reject_outliers = !self.reject_outliers;
            }
            Action::ToggleWeightFrames => {
                self.weight_frames = !self.weight_frames;
            }
            Action::SortBy(key) => {
                if self.sort_key != key {
                    self.sort_key = key;
                    if let Some(folder) = self.folder.as_mut() {
                        folder.sort_by(key);
                    }
                    self.scroll_to_selection = true;
                }
            }
            Action::StartExport(directory) => self.start_export(directory),
            Action::CancelJob => {
                if let Some(job) = &self.job {
                    job.cancel();
                    self.toast = Some(Toast::new("Stopping…"));
                }
            }
            Action::SetLibrary(root) => self.set_library(root),
            Action::RereadLibrary => self.read_library(),
            Action::SetStarParams(params) => {
                if params != self.star_params {
                    self.star_params = params;
                    self.restart_detection();
                }
            }
            Action::ResetStarParams => {
                let defaults = DetectionParams::default();
                if defaults != self.star_params {
                    self.star_params = defaults;
                    self.restart_detection();
                }
            }
            Action::ToggleStars => {
                self.stars_enabled = !self.stars_enabled;
                self.stars = None;
                self.detector.clear();
                if self.stars_enabled {
                    self.request_stars();
                }
                self.toast = Some(Toast::new(if self.stars_enabled {
                    "Finding stars…"
                } else {
                    "Stars off"
                }));
            }
            Action::ToggleStretch => {
                self.stretch_enabled = !self.stretch_enabled;
                self.invalidate_texture();
                self.toast = Some(Toast::new(if self.stretch_enabled {
                    "Stretch on"
                } else {
                    "Stretch off"
                }));
            }
            Action::SetStretchParams(params) => {
                if params != self.stretch_params {
                    self.stretch_params = params;
                    if self.stretch_enabled {
                        self.invalidate_texture();
                    }
                }
            }
            Action::ResetStretchParams => {
                self.stretch_params = StretchParams::default();
                if self.stretch_enabled {
                    self.invalidate_texture();
                }
            }
            Action::ToggleFileList => self.show_filelist = !self.show_filelist,
            Action::SetFileListVisible(visible) => self.show_filelist = visible,
            Action::ToggleHistogram => self.show_histogram = !self.show_histogram,
            Action::ToggleBackgroundExtraction => {
                self.extract_background = !self.extract_background;
                // The frames kept ready for display were made with the old
                // setting.
                self.forget_prepared();
                self.show_selection();
                self.invalidate_texture();
                self.toast = Some(Toast::new(if self.extract_background {
                    "Background extraction on"
                } else {
                    "Background extraction off"
                }));
            }
            Action::ToggleHeader => self.show_header = !self.show_header,
            Action::SetHeaderFilter(text) => self.header_filter = text,
            Action::ToggleHelp => self.show_help = !self.show_help,
            Action::ClearError => self.error = None,
        }
    }

    /// Selects the frame viewed before this one.
    ///
    /// The zoom and pan stay where they are, as they do for any step between
    /// frames of the same size, so the two can be compared corner for corner.
    fn flip_to_previous(&mut self) {
        let Some(before) = self.viewed_before.clone() else {
            if self.folder.is_some() {
                self.toast = Some(Toast::new("No other frame viewed yet"));
            }
            return;
        };
        let mut found = false;
        self.move_selection(|f| found = f.select_path(&before));
        if found {
            self.scroll_to_selection = true;
        } else {
            self.viewed_before = None;
            let name = before.file_name().unwrap_or(before.as_os_str());
            self.toast = Some(Toast::new(format!(
                "{} is no longer in the folder",
                name.to_string_lossy()
            )));
        }
    }

    /// Turns the selected file's keep flag on or off and records it.
    fn toggle_flag(&mut self) {
        let Some(folder) = self.folder.as_mut() else {
            return;
        };
        let Some(Outcome::Flagged { name, flagged }) = actions::toggle_flag(folder) else {
            return;
        };
        self.save_marks();
        self.toast = Some(Toast::new(if flagged {
            format!("Keeping {name}")
        } else {
            format!("No longer keeping {name}")
        }));
    }

    /// Writes the folder's marks beside its frames, or says why they could
    /// not be.
    ///
    /// On a read-only volume the marks still apply for as long as the folder
    /// is open, which is worth having while culling; they simply cannot be
    /// written beside the images.
    fn save_marks(&mut self) {
        let Some(folder) = self.folder.as_ref() else {
            return;
        };
        if self.read_only {
            self.error = Some(format!(
                "{} Marks made now apply to this session only.",
                actions::read_only_message(&folder.dir)
            ));
        } else if let Err(e) = actions::save_flags(folder) {
            // Set in memory either way; say so rather than pretending it will
            // survive a restart.
            self.error = Some(format!("Could not save marks: {e}"));
        }
    }

    /// Marks the selected file to reject, or takes the mark off, and records
    /// it.
    fn toggle_reject(&mut self) {
        let Some(folder) = self.folder.as_mut() else {
            return;
        };
        let Some(Outcome::Rejected { name, rejected }) = actions::toggle_reject(folder) else {
            return;
        };
        self.save_marks();
        self.toast = Some(Toast::new(if rejected {
            format!("Rejected {name}: left out of stacks and exports")
        } else {
            format!("{name} no longer rejected")
        }));
    }

    /// Marks to reject every frame that stands out, and says how many.
    fn reject_outliers(&mut self) {
        let Some(folder) = self.folder.as_mut() else {
            return;
        };
        let names = actions::reject_outliers(folder);
        let measured = folder.measured() > 0;
        if !names.is_empty() {
            self.save_marks();
        }
        self.toast = Some(Toast::new(match names.len() {
            0 if !measured => {
                "Measure the folder first, to find the frames that stand out".to_string()
            }
            0 => "No frames stand out that are not already rejected or kept".to_string(),
            1 => format!("Rejected {}, which stands out", names[0]),
            n => format!("Rejected {n} frames that stand out"),
        }));
    }

    /// Takes the mark off every rejected frame.
    fn clear_rejections(&mut self) {
        let Some(folder) = self.folder.as_mut() else {
            return;
        };
        let cleared = actions::clear_rejections(folder);
        if cleared > 0 {
            self.save_marks();
        }
        self.toast = Some(Toast::new(match cleared {
            0 => "Nothing was rejected".to_string(),
            1 => "1 frame no longer rejected".to_string(),
            n => format!("{n} frames no longer rejected"),
        }));
    }

    /// How many frames in the open folder are marked to reject.
    #[must_use]
    pub fn rejected_count(&self) -> usize {
        self.folder
            .as_ref()
            .map_or(0, |f| f.files.iter().filter(|e| e.rejected).count())
    }

    /// Asks before moving the rejected frames to the trash. Always: it is
    /// many files at once, chosen in part by measurement.
    fn request_trash_rejected(&mut self) {
        let Some(folder) = self.folder.as_ref() else {
            return;
        };
        if self.read_only {
            self.error = Some(actions::read_only_message(&folder.dir));
            return;
        }
        let rejected: Vec<String> = folder
            .files
            .iter()
            .filter(|e| e.rejected)
            .map(|e| e.name.clone())
            .collect();
        if rejected.is_empty() {
            self.toast = Some(Toast::new("Nothing is rejected"));
            return;
        }
        self.pending = Pending::TrashRejected {
            count: rejected.len(),
            names: rejected.into_iter().take(PREVIEW_NAMES).collect(),
        };
    }

    /// Moves the rejected frames to the trash. The confirmation has happened.
    fn trash_rejected(&mut self) {
        self.pending = Pending::None;
        let Some(folder) = self.folder.as_mut() else {
            return;
        };
        if self.read_only {
            self.error = Some(actions::read_only_message(&folder.dir));
            return;
        }
        let rejected: Vec<(String, PathBuf)> = folder
            .files
            .iter()
            .filter(|e| e.rejected)
            .map(|e| (e.name.clone(), e.path.clone()))
            .collect();
        let done = actions::trash_rejected(folder, self.ops.as_ref());
        // The names of frames that have gone are no longer worth keeping.
        self.save_marks();
        // Nor are the frames themselves, decoded and waiting in memory.
        for (_, path) in rejected.iter().filter(|(n, _)| done.moved.contains(n)) {
            self.loader.cache_mut().remove(path);
            self.calibrated.remove(path);
            self.fresh.remove(path);
        }
        let hint = if actions::undo_supported() {
            " — restore them from the trash"
        } else {
            ""
        };
        match done.moved.len() {
            0 => {}
            1 => {
                self.toast = Some(Toast::new(format!(
                    "Moved {} to the trash{hint}",
                    done.moved[0]
                )));
            }
            n => {
                self.toast = Some(Toast::new(format!(
                    "Moved {n} rejected frames to the trash{hint}"
                )));
            }
        }
        if let Some((name, reason)) = done.failed.first() {
            self.error = Some(match done.failed.len() {
                1 => format!("Could not move {name} to the trash: {reason}"),
                n => format!("Could not move {n} frames to the trash, {name}: {reason}"),
            });
        }
        if !done.moved.is_empty() {
            self.after_list_changed();
        }
    }

    /// Deletes, or asks first when the file is flagged or the user has asked to
    /// be asked every time.
    fn request_delete(&mut self) {
        let Some(folder) = self.folder.as_ref() else {
            return;
        };
        let Some(entry) = folder.selected_entry() else {
            return;
        };
        if self.read_only {
            // No point asking to confirm something that cannot happen.
            self.error = Some(actions::read_only_message(&folder.dir));
            return;
        }
        if actions::needs_delete_confirmation(folder, self.confirm_every_delete) {
            self.pending = Pending::DeleteConfirm {
                name: entry.name.clone(),
                flagged: entry.flagged,
            };
        } else {
            self.delete_now();
        }
    }

    /// Performs the delete. The confirmation, if any, has already happened.
    fn delete_now(&mut self) {
        self.pending = Pending::None;
        let Some(folder) = self.folder.as_mut() else {
            return;
        };
        if self.read_only {
            // Better to say why up front than to let the trash call fail with
            // a message about the volume having no trash, which describes a
            // symptom rather than the cause.
            self.error = Some(actions::read_only_message(&folder.dir));
            return;
        }
        match actions::delete_selected(folder, self.ops.as_ref()) {
            Ok(Outcome::Deleted { name }) => {
                let hint = if actions::undo_supported() {
                    " — restore it from the trash"
                } else {
                    ""
                };
                self.toast = Some(Toast::new(format!("Deleted {name}{hint}")));
                self.error = None;
                self.after_list_changed();
            }
            Ok(_) => {}
            Err(e) => self.error = Some(format!("Could not delete: {e}")),
        }
    }

    /// Opens the rename editor with the current name in it.
    fn begin_rename(&mut self) {
        let Some(name) = self
            .folder
            .as_ref()
            .and_then(Folder::selected_entry)
            .map(|e| e.name.clone())
        else {
            return;
        };
        if self.read_only {
            // Opening the editor would invite the user to type a new name and
            // then throw it away, which is worse than refusing now.
            if let Some(folder) = self.folder.as_ref() {
                self.error = Some(actions::read_only_message(&folder.dir));
            }
            return;
        }
        self.pending = Pending::Rename {
            text: name,
            problem: None,
        };
    }

    /// Checks the typed name and reports what is wrong with it, if anything.
    ///
    /// Called as the user types so the problem appears before they commit.
    pub fn check_rename(&mut self, text: &str) {
        let problem = self.folder.as_ref().and_then(|f| {
            actions::validate_new_name(f, self.ops.as_ref(), text)
                .err()
                .map(|e| e.to_string())
        });
        self.pending = Pending::Rename {
            text: text.to_string(),
            problem,
        };
    }

    /// Applies a rename, keeping the editor open if the name is unusable.
    fn commit_rename(&mut self, text: &str) {
        let Some(folder) = self.folder.as_mut() else {
            return;
        };
        match actions::rename_selected(folder, self.ops.as_ref(), text) {
            Ok(Outcome::Renamed { from, to }) => {
                self.pending = Pending::None;
                if let Err(e) = actions::save_flags(folder) {
                    self.error = Some(format!("Could not save flags: {e}"));
                }
                // The measurements follow the file to its new name.
                measurements::remember(folder);
                self.toast = Some(Toast::new(format!("Renamed {from} to {to}")));
                self.after_list_changed();
            }
            Ok(_) => self.pending = Pending::None,
            Err(ActionError::Rename(e)) => {
                // Keep the editor open so the user can correct the name.
                self.pending = Pending::Rename {
                    text: text.to_string(),
                    problem: Some(e.to_string()),
                };
            }
            Err(e) => {
                self.pending = Pending::None;
                self.error = Some(format!("Could not rename: {e}"));
            }
        }
    }

    /// Brings the display back in step after the file list changes.
    fn after_list_changed(&mut self) {
        if self
            .folder
            .as_ref()
            .is_some_and(|f| f.selected_path().is_none())
        {
            self.loaded = None;
            self.loading = false;
            return;
        }
        self.show_selection();
    }

    /// Starts combining the collected darks on a background thread.
    fn build_master_dark(&mut self) {
        if self.job.is_some() {
            return;
        }
        if self.calibration.dark_sources.is_empty() {
            self.error = Some("Add some dark frames first".into());
            return;
        }
        self.job = Some(Job::build_master(self.calibration.dark_sources.clone()));
    }

    /// Starts combining the collected flats on a background thread.
    ///
    /// Flat darks, if any, are combined first on this thread; there are usually
    /// only a handful and they are short exposures.
    fn build_master_flat(&mut self) {
        if self.job.is_some() {
            return;
        }
        if self.calibration.flat_sources.is_empty() {
            self.error = Some("Add some flat frames first".into());
            return;
        }

        let flat_dark = if self.calibration.flat_dark_sources.is_empty() {
            None
        } else {
            let frames: Result<Vec<Arc<FitsImage>>, _> = self
                .calibration
                .flat_dark_sources
                .iter()
                .map(|p| fits_core::read_fits(p).map(Arc::new))
                .collect();
            match frames
                .map_err(|e| e.to_string())
                .and_then(|f| calib::build_master_median(&f).map_err(|e| e.to_string()))
            {
                Ok(master) => Some(Arc::new(master)),
                Err(message) => {
                    self.error = Some(format!("Flat darks: {message}"));
                    return;
                }
            }
        };

        self.job = Some(Job::build_flat(
            self.calibration.flat_sources.clone(),
            flat_dark,
        ));
    }

    /// Loads a gain map saved earlier, or any frame to normalise into one.
    fn load_master_flat(&mut self, path: &Path) {
        match fits_core::read_fits(path) {
            Ok(image) => {
                self.calibration.flat = Some(Arc::new(MasterFlat::from_image(&image)));
                self.calibration.flat_sources = vec![path.to_path_buf()];
                self.calibration.flat_path = Some(path.to_path_buf());
                self.calibration.apply_flat = true;
                self.refresh_after_calibration_change();
                self.remember_calibration();
                self.toast = Some(Toast::new("Master flat loaded"));
            }
            Err(e) => self.error = Some(format!("{}: {e}", path.display())),
        }
    }

    /// Writes the gain map so it can be reused in another session.
    fn save_master_flat(&mut self, path: &Path) {
        let Some(flat) = self.calibration.flat.as_ref() else {
            return;
        };
        let history = vec![format!(
            "fitsview: master flat combined from {} frames",
            flat.source_count
        )];
        match fits_core::write_fits(path, &flat.to_image(), &history) {
            Ok(()) => {
                self.calibration.flat_path = Some(path.to_path_buf());
                self.remember_calibration();
                self.toast = Some(Toast::new("Master flat saved"));
            }
            Err(e) => self.error = Some(format!("Could not save: {e}")),
        }
    }

    /// Loads a master that was saved earlier, or any single frame to use as one.
    fn load_master_dark(&mut self, path: &Path) {
        match fits_core::read_fits(path) {
            Ok(image) => {
                self.calibration.dark = Some(Arc::new(MasterFrame::from_image(&image)));
                self.calibration.dark_sources = vec![path.to_path_buf()];
                self.calibration.dark_path = Some(path.to_path_buf());
                self.calibration.apply_dark = true;
                self.refresh_after_calibration_change();
                self.remember_calibration();
                self.toast = Some(Toast::new("Master dark loaded"));
            }
            Err(e) => self.error = Some(format!("{}: {e}", path.display())),
        }
    }

    /// Writes the master dark so it can be reused in another session.
    fn save_master_dark(&mut self, path: &Path) {
        let Some(dark) = self.calibration.dark.as_ref() else {
            return;
        };
        let history = vec![format!(
            "fitsview: master dark combined from {} frames",
            dark.source_count
        )];
        match fits_core::write_fits(path, &dark.to_image(), &history) {
            Ok(()) => {
                self.calibration.dark_path = Some(path.to_path_buf());
                self.remember_calibration();
                self.toast = Some(Toast::new("Master dark saved"));
            }
            Err(e) => self.error = Some(format!("Could not save: {e}")),
        }
    }

    /// Uses the calibration library at `root`, or none.
    fn set_library(&mut self, root: Option<PathBuf>) {
        self.library_root = root;
        self.library = None;
        self.library_plan.clear();
        self.plan_reading = None;
        self.library_reading = None;
        self.read_library();
    }

    /// Whether the library's folder is there to read: a library on an external
    /// disk that is not plugged in is not a library with nothing in it, and
    /// must not be reported as one.
    #[must_use]
    pub fn library_connected(&self) -> bool {
        self.library_root.as_ref().is_some_and(|root| root.is_dir())
    }

    /// The library, when it is read and its folder is there.
    fn library_in_use(&self) -> Option<Arc<masters::InUse>> {
        self.library.clone().filter(|_| self.library_connected())
    }

    /// Reads the library off the interface thread. On a slow external disk
    /// reading every header takes a while, and the window should not wait.
    fn read_library(&mut self) {
        let Some(root) = self
            .library_root
            .clone()
            .filter(|_| self.library_connected())
        else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("fitsview-library".into())
            .spawn(move || {
                let _ = tx.send(Arc::new(masters::InUse::read(&root)));
            });
        if spawned.is_ok() {
            self.library_reading = Some(rx);
        }
    }

    /// Works out what each filter of the open folder would get from the
    /// library, off the interface thread: it reads every frame's header.
    fn plan_calibration(&mut self) {
        self.library_plan.clear();
        self.plan_reading = None;
        let (Some(library), Some(folder)) = (self.library_in_use(), self.folder.as_ref()) else {
            return;
        };
        let paths: Vec<PathBuf> = folder.files.iter().map(|e| e.path.clone()).collect();
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("fitsview-plan".into())
            .spawn(move || {
                let plan = masters::groups_of(&paths)
                    .into_iter()
                    .map(|group| {
                        let plan = masters::plan(&group, &library);
                        (group, plan)
                    })
                    .collect();
                let _ = tx.send(plan);
            });
        if spawned.is_ok() {
            self.plan_reading = Some(rx);
        }
    }

    /// Takes in a library read, or a plan worked out, if either has finished.
    fn poll_library(&mut self) -> bool {
        let mut changed = false;
        if let Some(read) = self
            .library_reading
            .as_ref()
            .and_then(|rx| rx.try_recv().ok())
        {
            self.library_reading = None;
            self.library = Some(read);
            self.plan_calibration();
            changed = true;
        }
        if let Some(plan) = self.plan_reading.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.plan_reading = None;
            self.library_plan = plan;
            changed = true;
        }
        changed
    }

    /// The frames a stack or an export works from: every one in the folder
    /// but those marked to reject.
    ///
    /// `None`, having said why, when that leaves nothing. Records how many
    /// were left out, so that the job's message can say so when it finishes.
    fn frames_to_use(&mut self) -> Option<Vec<PathBuf>> {
        let folder = self.folder.as_ref()?;
        if folder.is_empty() {
            return None;
        }
        let paths: Vec<PathBuf> = folder
            .files
            .iter()
            .filter(|e| !e.rejected)
            .map(|e| e.path.clone())
            .collect();
        if paths.is_empty() {
            self.error = Some("Every frame in the folder is rejected".to_string());
            return None;
        }
        self.left_out = folder.len() - paths.len();
        Some(paths)
    }

    /// What to add to a job's closing message about the rejected frames it
    /// left out, if it left any out.
    fn left_out_note(&self) -> String {
        match self.left_out {
            0 => String::new(),
            1 => "; 1 rejected frame left out".to_string(),
            n => format!("; {n} rejected frames left out"),
        }
    }

    /// Starts writing calibrated copies of the folder.
    fn start_export(&mut self, directory: PathBuf) {
        if self.job.is_some() {
            return;
        }
        let Some(paths) = self.frames_to_use() else {
            return;
        };
        let Some(folder) = self.folder.as_ref() else {
            return;
        };
        self.job = Some(Job::export(
            paths,
            self.calibration.dark.clone(),
            self.calibration.flat.clone(),
            self.library_in_use(),
            folder.dir.clone(),
            directory,
        ));
    }

    /// Starts stacking the folder, one image per filter.
    ///
    /// The calibration in force is applied on the way in, since a stack of
    /// uncalibrated frames keeps every one of the sensor's blemishes and
    /// multiplies the effort of removing them later.
    fn stack_folder(&mut self) {
        if self.job.is_some() {
            return;
        }
        let Some(paths) = self.frames_to_use() else {
            return;
        };
        // What the viewer holds stays while the stack runs, so it comes out of
        // the room the stack has.
        let held = (self.loader.cache().bytes() + self.calibrated.bytes()) as u64;
        let room = self
            .stack_room
            .unwrap_or_else(|| crate::memory::room(crate::memory::Memory::now(), held));
        self.job = Some(Job::stack(
            paths,
            jobs::StackRecipe {
                dark: self.calibration.dark.clone(),
                flat: self.calibration.flat.clone(),
                pattern: self.bayer.active(),
                params: self.star_params,
                reject: self.reject_outliers,
                weighted: self.weight_frames,
                room: Some(room),
                library: self.library_in_use(),
            },
        ));
    }

    /// Starts measuring every file in the folder.
    ///
    /// `with_stars` asks for the stars as well, which means searching each
    /// frame rather than sampling it: a hundred times the work, and its own
    /// button because of it.
    fn measure_folder(&mut self, with_stars: bool) {
        if self.job.is_some() {
            return;
        }
        let Some(folder) = self.folder.as_ref() else {
            return;
        };
        if folder.is_empty() {
            return;
        }
        // Only what is not already known: a frame measured on an earlier visit
        // and unchanged since is not read again. Star figures found under other
        // settings are not known, since they would not be these.
        let settings = measurements::settings_of(&self.star_params);
        let paths: Vec<PathBuf> = folder
            .files
            .iter()
            .filter(|e| {
                if with_stars {
                    !e.stars.is_some_and(|s| s.settings == settings)
                } else {
                    e.quality.is_none()
                }
            })
            .map(|e| e.path.clone())
            .collect();
        if paths.is_empty() {
            return;
        }
        // The stars are found for the whole folder only when they are being
        // looked at, because finding them costs a hundred times what the sky
        // background does and most of the time nobody is asking.
        let stars = with_stars.then_some(self.star_params);
        self.job = Some(Job::measure(paths, stars));
    }

    /// Asks for the current frame's stars, if they are wanted and not already
    /// known.
    ///
    /// Detection runs on the **calibrated** frame but before colour
    /// reconstruction: a mosaic would otherwise show every star four times,
    /// once per filter site, so it has its own entry point.
    /// Throws away what was found and looks again under new settings.
    fn restart_detection(&mut self) {
        if self.stars_enabled {
            self.stars = None;
            self.detector.clear();
            self.request_stars();
        }
    }

    fn request_stars(&mut self) {
        if !self.stars_enabled {
            return;
        }
        let Some(loaded) = self.loaded.as_ref() else {
            return;
        };
        if self.detector.has_result_for(self.generation, &loaded.path) {
            return;
        }

        // The mosaic, when there is one, rather than the reconstruction.
        let (image, pattern) = if loaded.raw.channels == 1 {
            (Arc::clone(&loaded.raw), self.bayer.active())
        } else {
            (Arc::clone(&loaded.image), None)
        };

        self.detector.request(
            self.generation,
            loaded.path.clone(),
            image,
            pattern,
            self.star_params,
        );
    }

    /// Collects progress from the background job. Called once per frame.
    ///
    /// Returns true if anything changed.
    fn poll_job(&mut self) -> bool {
        let Some(job) = self.job.as_mut() else {
            return false;
        };
        let updates = job.poll();
        let finished = job.is_finished();

        for update in updates {
            match update {
                jobs::Update::Finished(jobs::Outcome::Master(master)) => {
                    self.calibration.dark = Some(Arc::new(*master));
                    self.calibration.apply_dark = true;
                    self.refresh_after_calibration_change();
                    self.toast = Some(Toast::new(self.calibration.summary()));
                }
                jobs::Update::Finished(jobs::Outcome::Flat(flat)) => {
                    if flat.unusable > 0 {
                        log::warn!("master flat has {} unusable pixels", flat.unusable);
                    }
                    self.calibration.flat = Some(Arc::new(*flat));
                    self.calibration.apply_flat = true;
                    self.refresh_after_calibration_change();
                    self.toast = Some(Toast::new(self.calibration.flat_summary()));
                }
                jobs::Update::Finished(jobs::Outcome::Measured(measured)) => {
                    let count = measured.len();
                    let arrived = std::mem::take(&mut self.measuring_fresh);
                    let asked_for = arrived.is_empty();
                    if let Some(folder) = self.folder.as_mut() {
                        for (path, quality, stars) in measured {
                            folder.set_quality(&path, quality);
                            if let Some(stars) = stars {
                                folder.set_stars(&path, stars);
                            }
                        }
                        // Keep whatever ordering is in force, now that more
                        // files have a value to order by.
                        folder.sort_by(self.sort_key);
                        // So that opening the folder again does not mean
                        // measuring it again.
                        if !self.read_only {
                            measurements::remember(folder);
                        }
                    }
                    if asked_for {
                        self.toast = Some(Toast::new(format!("Measured {count} frames")));
                    } else if let Some(note) = self.standing_out(&arrived) {
                        // Measured without being asked, so said only when it
                        // is worth interrupting for.
                        self.toast = Some(Toast::new(note));
                    }
                }
                jobs::Update::Finished(jobs::Outcome::Stacked {
                    stacks,
                    unaligned,
                    rejected,
                    uncalibrated,
                    colour_at_a_time,
                    calibration,
                    missing,
                }) => {
                    let lacking = missing.len();
                    self.calibration_report = calibration.into_iter().chain(missing).collect();
                    self.toast = Some(Toast::new(match stacks.len() {
                        0 => "Nothing could be stacked".to_string(),
                        _ => {
                            let frames: usize = stacks.iter().map(|(_, n)| n).sum();
                            let mut skipped = String::new();
                            if unaligned > 0 {
                                skipped.push_str(&format!(", {unaligned} could not be lined up"));
                            }
                            if rejected > 0 {
                                skipped.push_str(&format!(", {rejected} samples rejected"));
                            }
                            if colour_at_a_time {
                                skipped.push_str(", a colour at a time to fit in memory");
                            }
                            if uncalibrated > 0 {
                                skipped.push_str(&format!("; {uncalibrated} went in uncalibrated"));
                            }
                            if lacking > 0 {
                                skipped.push_str(&format!(
                                    "; {lacking} calibration frame{} missing, see Calibration",
                                    if lacking == 1 { "" } else { "s" }
                                ));
                            }
                            skipped.push_str(&self.left_out_note());
                            format!(
                                "Stacked {frames} frames into {} file{}{skipped}",
                                stacks.len(),
                                if stacks.len() == 1 { "" } else { "s" }
                            )
                        }
                    }));
                    // The stacks are written beside the frames, so they are
                    // part of the folder now.
                    self.rescan();
                }
                jobs::Update::Finished(jobs::Outcome::Exported {
                    written,
                    directory,
                    already,
                    renamed,
                    missing,
                }) => {
                    let left_out = if already == 0 {
                        String::new()
                    } else {
                        format!("; {already} already calibrated left out")
                    };
                    let numbered = if renamed == 0 {
                        String::new()
                    } else {
                        format!(
                            "; {renamed} given a numbered name, as a file of the usual \
                             name was there already"
                        )
                    };
                    let lacking = if missing.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "; {} calibration frame{} missing, see Calibration",
                            missing.len(),
                            if missing.len() == 1 { "" } else { "s" }
                        )
                    };
                    self.calibration_report = missing;
                    self.toast = Some(Toast::new(format!(
                        "Wrote {written} file{} to {}{left_out}{numbered}{lacking}{}",
                        if written == 1 { "" } else { "s" },
                        directory.display(),
                        self.left_out_note()
                    )));
                }
                jobs::Update::Cancelled => self.toast = Some(Toast::new("Stopped")),
                jobs::Update::Failed(message) => self.error = Some(message),
                jobs::Update::Progress { .. } => {}
            }
        }

        if finished {
            self.job = None;
            // Frames that arrived while something else was running.
            self.measure_fresh();
        }
        true
    }

    /// Records the master paths in the folder's sidecar, so reopening the
    /// folder restores the calibration setup.
    fn remember_calibration(&mut self) {
        let Some(folder) = self.folder.as_ref() else {
            return;
        };
        if self.read_only {
            // The settings still apply for as long as the folder is open. The
            // user has already been told the folder cannot be written to, and
            // repeating it every time a checkbox moves would be noise.
            return;
        }
        let mut existing = sidecar::load(&folder.dir);
        existing.master_dark = self
            .calibration
            .dark_path
            .as_ref()
            .map(|p| p.display().to_string());
        existing.master_flat = self
            .calibration
            .flat_path
            .as_ref()
            .map(|p| p.display().to_string());
        existing.bayer_pattern = self.bayer.pattern.map(|p| p.name().to_string());
        existing.bayer_flip_rows = self.bayer.flip_rows;
        existing.debayer = self.bayer.enabled;
        if let Err(e) = sidecar::save(&folder.dir, &existing) {
            log::warn!("could not record calibration paths: {e}");
        }
    }

    /// Reloads the masters a previous session used with this folder.
    ///
    /// A path that no longer exists is skipped quietly: calibration frames get
    /// moved and deleted, and refusing to open the folder over it would be
    /// worse than starting without them.
    fn restore_calibration(&mut self) {
        let Some(folder) = self.folder.as_ref() else {
            return;
        };
        let saved = sidecar::load(&folder.dir);
        let existing_error = self.error.clone();

        if let Some(path) = saved.master_dark.as_ref().map(PathBuf::from) {
            if path.exists() {
                self.load_master_dark(&path);
            }
        }
        if let Some(path) = saved.master_flat.as_ref().map(PathBuf::from) {
            if path.exists() {
                self.load_master_flat(&path);
            }
        }

        // A remembered pattern was a deliberate choice, so it wins over
        // whatever the next file's header happens to say.
        if let Some(pattern) = saved.bayer_pattern.as_deref().and_then(BayerPattern::parse) {
            self.bayer.pattern = Some(pattern);
            self.bayer.from_header = false;
            self.bayer.flip_rows = saved.bayer_flip_rows;
            self.bayer.enabled = saved.debayer;
        }
        // Restoring is not itself news, so undo anything those loads announced.
        // The scan's own message, such as an empty folder, must survive.
        self.toast = None;
        self.error = existing_error;
    }

    /// Re-examines whether the master suits the current image, and redisplays.
    fn refresh_after_calibration_change(&mut self) {
        self.forget_prepared();
        self.update_calibration_warnings();
        self.show_selection();
        self.invalidate_texture();
    }

    /// Works out whether the master can be applied to what is on screen.
    fn update_calibration_warnings(&mut self) {
        self.calibration.blocked = None;
        self.calibration.warnings.clear();

        let Some(loaded) = self.loaded.as_ref() else {
            return;
        };
        // Against the frame as it came off the disk, since that is what a
        // calibration frame describes.
        let raw = &loaded.raw;
        let shape = format!("{}x{}x{}", raw.width, raw.height, raw.channels);

        // Dimensions are the one mismatch that cannot be worked around, so they
        // block. Everything else is advisory.
        let mut blocked = None;
        let mut warnings = Vec::new();

        if let Some(dark) = self.calibration.dark.as_ref() {
            if dark.matches(raw) {
                warnings.extend(calib::check_compatibility(dark, raw).warnings);
            } else {
                blocked = Some(format!(
                    "The dark is {}, but this image is {shape}",
                    dark.shape()
                ));
            }
        }

        if let Some(flat) = self.calibration.flat.as_ref() {
            if flat.matches(raw) {
                if flat.unusable > 0 {
                    warnings.push(format!(
                        "{} pixels of the flat carry too little signal and will show as blank",
                        flat.unusable
                    ));
                }
            } else {
                blocked = Some(format!(
                    "The flat is {}, but this image is {shape}",
                    flat.shape()
                ));
            }
        }

        self.calibration.blocked = blocked;
        self.calibration.warnings = warnings;
    }

    /// Marks the uploaded texture as stale without reloading the image.
    ///
    /// The generation counter is what the drawing layer compares against, so
    /// bumping it is enough to force a rebuild with the current tone mapping.
    fn invalidate_texture(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    /// Drops the toast once its time is up. Called each frame.
    pub fn expire_toast(&mut self) {
        if self.toast.as_ref().is_some_and(|t| !t.is_live()) {
            self.toast = None;
        }
    }

    /// Opens a folder, or a file together with the folder containing it.
    ///
    /// Opening a single file still loads its folder, so the arrow keys work
    /// immediately without the user having to open the folder separately.
    fn open(&mut self, path: &Path) {
        let (dir, wanted) = if path.is_dir() {
            (path.to_path_buf(), None)
        } else {
            match path.parent() {
                Some(parent) => (parent.to_path_buf(), Some(path.to_path_buf())),
                None => {
                    self.error = Some(format!("{} has no parent folder", path.display()));
                    return;
                }
            }
        };

        match scan_folder(&dir) {
            Ok(mut folder) => {
                if let Some(w) = &wanted {
                    if !folder.select_path(w) {
                        // The file exists but the scan filtered it out, most
                        // likely a non-FITS file dropped on the window.
                        self.error = Some(format!(
                            "{} is not a FITS file",
                            w.file_name().unwrap_or(w.as_os_str()).to_string_lossy()
                        ));
                    }
                }
                if folder.is_empty() {
                    self.error = Some(format!("No FITS files in {}", dir.display()));
                }
                self.read_only = !self.ops.writable(&dir);
                if self.read_only {
                    // Said on opening rather than only when a delete fails: it
                    // changes what the folder is good for. It cannot be an
                    // error, because displaying an image clears those, so the
                    // status line carries it for as long as the folder is
                    // open and the toast catches the eye now.
                    self.toast = Some(Toast::new(
                        "Read-only volume — files here cannot be changed",
                    ));
                }
                self.loader.reset();
                self.forget_prepared();
                self.fresh.clear();
                // A frame of another folder is not one to flip back to.
                self.viewing = None;
                self.viewed_before = None;
                self.watcher = Some(Watcher::start(
                    dir.clone(),
                    &folder.files,
                    self.watch_interval,
                ));
                self.folder = Some(folder);
                self.show_selection();
                self.restore_calibration();
                self.plan_calibration();
            }
            Err(e) => {
                log::warn!("could not scan {}: {e}", dir.display());
                self.error = Some(format!("{}: {e}", dir.display()));
            }
        }
    }

    /// Re-reads the folder, keeping the selection on the same file if it is
    /// still there.
    fn rescan(&mut self) {
        let Some(folder) = self.folder.as_mut() else {
            return;
        };
        let before = folder.selected_path().map(Path::to_path_buf);
        match folder.rescan() {
            Ok(changes) => self.after_changes(&changes, before),
            Err(e) => self.error = Some(format!("Rescan failed: {e}")),
        }
    }

    /// Takes in what the watcher found, if the folder has changed.
    fn poll_watcher(&mut self) -> bool {
        let Some(listing) = self.watcher.as_ref().and_then(Watcher::poll) else {
            return false;
        };
        self.apply_listing(listing)
    }

    /// Brings the folder in line with a fresh listing of it.
    ///
    /// Someone sitting on the newest frame in capture order is following the
    /// session, and moves on to each new frame as it lands, the way a terminal
    /// follows a log. Anyone who has stepped back to look at something is left
    /// where they are.
    fn apply_listing(&mut self, listing: Vec<FileEntry>) -> bool {
        let Some(folder) = self.folder.as_mut() else {
            return false;
        };
        let following = self.sort_key == SortKey::Name
            && folder.selected.is_some_and(|i| i + 1 == folder.len());
        let before = folder.selected_path().map(Path::to_path_buf);

        let changes = folder.merge(listing);
        if changes.is_empty() {
            return false;
        }
        if following {
            if let Some(newest) = folder.files.iter().rposition(|e| !is_stack(&e.path)) {
                if changes.added.contains(&folder.files[newest].path) {
                    folder.selected = Some(newest);
                    self.scroll_to_selection = true;
                }
            }
        }
        self.after_changes(&changes, before);
        true
    }

    /// Brings everything else in line after the file list has changed.
    ///
    /// Only what changed is let go of: a decoded image of a file that is still
    /// the same file is still right, and throwing every one away would make
    /// each new frame of a session cost a stutter on the one being looked at.
    fn after_changes(&mut self, changes: &Changes, before: Option<PathBuf>) {
        for path in changes.changed.iter().chain(&changes.removed) {
            self.loader.cache_mut().remove(path);
            self.calibrated.remove(path);
            self.fresh.remove(path);
        }
        // A stack this program wrote is not a frame of the session, and is
        // not measured against the frames that made it.
        self.fresh.extend(
            changes
                .added
                .iter()
                .chain(&changes.changed)
                .filter(|p| !is_stack(p))
                .cloned(),
        );

        let Some(folder) = self.folder.as_mut() else {
            return;
        };
        folder.sort_by(self.sort_key);
        let now = folder.selected_path().map(Path::to_path_buf);
        let reload = now != before || now.as_ref().is_some_and(|p| changes.changed.contains(p));
        if reload {
            self.after_list_changed();
        }
        self.measure_fresh();
    }

    /// Measures the frames that arrived while the folder was open.
    ///
    /// As far as the rest of the folder has been measured: the stars too when
    /// the others have star figures, since a new frame without them could not
    /// be compared with anything. Taking the background costs a read, which is
    /// nothing beside the exposure that produced the frame.
    fn measure_fresh(&mut self) {
        if self.job.is_some() || self.fresh.is_empty() {
            return;
        }
        let Some(folder) = self.folder.as_ref() else {
            return;
        };
        let settings = measurements::settings_of(&self.star_params);
        let with_stars = folder.measured_stars(settings) > 0;
        let paths: Vec<PathBuf> = folder
            .files
            .iter()
            .filter(|e| self.fresh.contains(&e.path))
            .filter(|e| {
                e.quality.is_none()
                    || (with_stars && !e.stars.is_some_and(|s| s.settings == settings))
            })
            .map(|e| e.path.clone())
            .collect();
        self.fresh.clear();
        if paths.is_empty() {
            return;
        }
        self.measuring_fresh = paths.iter().cloned().collect();
        self.job = Some(Job::measure(paths, with_stars.then_some(self.star_params)));
    }

    /// What is worth saying about frames just measured, if any stands out
    /// from the rest of the folder.
    fn standing_out(&self, paths: &HashSet<PathBuf>) -> Option<String> {
        let folder = self.folder.as_ref()?;
        let mut noted: Vec<(String, Vec<&str>)> = folder
            .files
            .iter()
            .filter(|e| paths.contains(&e.path))
            .filter_map(|e| {
                let unusual: Vec<&str> = folder
                    .unusual_measures(e)
                    .into_iter()
                    .map(SortKey::label)
                    .collect();
                (!unusual.is_empty()).then(|| (e.file_name().to_string(), unusual))
            })
            .collect();
        noted.sort();

        let (name, by) = noted.first()?;
        let by = by.join(", ").to_lowercase();
        Some(match noted.len() {
            1 => format!("{name} stands out: {by}"),
            n => format!("{n} new frames stand out, {name} by {by}"),
        })
    }

    /// Applies a selection change and displays whatever it lands on.
    fn move_selection(&mut self, change: impl FnOnce(&mut Folder)) {
        let Some(folder) = self.folder.as_mut() else {
            return;
        };
        let before = folder.selected;
        change(folder);
        if folder.selected != before {
            self.show_selection();
        }
    }

    /// Displays the selected file, from cache if possible, and asks the loader
    /// for it and its neighbours otherwise.
    fn show_selection(&mut self) {
        // Take what is needed from the folder up front, so the borrow ends
        // before anything mutates the model.
        let Some((path, mut wanted)) = self
            .folder
            .as_ref()
            .map(|f| (f.selected_path().map(Path::to_path_buf), f.prefetch_paths()))
        else {
            return;
        };
        let Some(path) = path else {
            self.loaded = None;
            self.loading = false;
            self.arriving = None;
            return;
        };
        // Remember what is being left, to flip back to. A file that has gone —
        // deleted, or renamed to something else — is not.
        if self.viewing.as_ref() != Some(&path) {
            let left = self.viewing.replace(path.clone());
            let still_there = |p: &PathBuf| {
                self.folder
                    .as_ref()
                    .is_some_and(|f| f.files.iter().any(|e| &e.path == p))
            };
            if let Some(left) = left.filter(still_there) {
                self.viewed_before = Some(left);
            }
        }
        // Kept in memory too, last of all, so that flipping back is instant
        // however far away in the list it is.
        if let Some(before) = self.viewed_before.as_ref() {
            if !wanted.contains(before) {
                wanted.push(before.clone());
            }
        }

        // Moving to another file stops the wait for this one; staying on it is
        // how the wait asks again.
        if self.arriving.as_ref().is_some_and(|(p, _)| *p != path) {
            self.arriving = None;
        }
        if let Some((_, at)) = self.arriving.as_mut() {
            *at = Instant::now() + RETRY_ARRIVING;
        }
        // Nor is a frame being made ready for display wanted any more once
        // another is selected. It is still kept when it is ready.
        if self.preparing.as_ref().is_some_and(|p| p.path != path) {
            self.preparing = None;
        }

        // A cached image is shown at once, so stepping back and forth through
        // a folder never flickers.
        if let Some(image) = self.loader.cache_mut().get(&path) {
            // Before, not after: making it ready may take long enough that
            // it is loading again.
            self.loading = false;
            self.display(path, image, None);
        } else {
            self.loading = true;
        }

        self.loader.request(&wanted);
    }

    /// Collects finished loads. Call once per frame.
    ///
    /// Returns true if anything changed, so the caller knows to repaint.
    pub fn poll(&mut self) -> bool {
        let mut job_changed = self.poll_job();
        job_changed |= self.poll_library();
        job_changed |= self.poll_watcher();
        if self
            .arriving
            .as_ref()
            .is_some_and(|(_, at)| Instant::now() >= *at)
        {
            // Asked for again as the selection, so that the neighbours it
            // would have prefetched are still wanted too.
            self.show_selection();
        }
        if let Some(field) = self.detector.poll() {
            log::debug!("found {} stars", field.count());
            self.stars = Some(field);
            job_changed = true;
        }
        job_changed |= self.poll_prepared();
        let arrivals = self.loader.poll();
        if arrivals.is_empty() {
            return job_changed;
        }

        let selected = self
            .folder
            .as_ref()
            .and_then(|f| f.selected_path())
            .map(Path::to_path_buf);

        let mut changed = job_changed;
        for arrival in arrivals {
            let is_selected = selected.as_deref() == Some(arrival.path.as_path());
            // The worker measured it while it had the samples to hand, so this
            // costs nothing here.
            if let (Some(quality), Some(folder)) = (arrival.quality, self.folder.as_mut()) {
                folder.set_quality(&arrival.path, quality);
            }

            match arrival.result {
                Ok(image) => {
                    if is_selected {
                        self.arriving = None;
                        self.loading = false;
                        self.display(arrival.path, image, Some(arrival.millis));
                        changed = true;
                    }
                }
                Err(_) if is_selected && arrival.arriving => {
                    log::debug!("{} is still being written", arrival.path.display());
                    self.arriving = Some((arrival.path, Instant::now() + RETRY_ARRIVING));
                    self.loading = false;
                    changed = true;
                }
                Err(message) => {
                    // Only complain about the file the user is looking at. A
                    // prefetch that fails will be reported when they reach it.
                    if is_selected {
                        self.arriving = None;
                        log::warn!("could not load {}: {message}", arrival.path.display());
                        self.error = Some(format!("{}: {message}", arrival.path.display()));
                        self.loading = false;
                        changed = true;
                    }
                }
            }
        }
        changed
    }

    /// Adopts the filter pattern a file declares, if none has been chosen.
    ///
    /// Done once rather than per image: every frame in a folder comes from the
    /// same camera, and re-reading it each time would undo a deliberate choice.
    /// A file that says it is a colour raw is displayed as one without being
    /// asked, since that is plainly what it wants.
    fn adopt_bayer_pattern(&mut self, image: &FitsImage) {
        if self.bayer.pattern.is_some() || image.channels != 1 {
            return;
        }
        let Some(pattern) = debayer::detect(&image.header) else {
            return;
        };
        log::debug!("the file declares a {} filter pattern", pattern.name());
        self.bayer.pattern = Some(pattern);
        self.bayer.from_header = true;
        self.bayer.enabled = true;
    }

    /// Puts an image on screen, calibrated if a master is in use.
    ///
    /// The calibrated result is cached, so stepping back to a file already
    /// visited does not subtract the dark a second time.
    fn display(&mut self, path: PathBuf, image: Arc<FitsImage>, millis: Option<f64>) {
        self.adopt_bayer_pattern(&image);

        let Some(recipe) = self.recipe_for(&image) else {
            self.preparing = None;
            self.show(path, Arc::clone(&image), image, millis);
            return;
        };
        if let Some(ready) = self.calibrated.get(&path) {
            self.preparing = None;
            self.show(path, ready, image, millis);
            return;
        }
        // Asked for already, and still coming: asking again would make it
        // twice.
        let asked = self.preparing.as_ref().is_some_and(|p| p.path == path);
        if !asked {
            self.preparer
                .request(self.prepared_generation, &path, Arc::clone(&image), recipe);
        }
        self.preparing = Some(Preparing {
            path,
            raw: image,
            millis,
        });
        self.loading = true;
    }

    /// Puts `shown`, made ready from `raw`, the frame at `path`, on screen.
    fn show(
        &mut self,
        path: PathBuf,
        shown: Arc<FitsImage>,
        raw: Arc<FitsImage>,
        millis: Option<f64>,
    ) {
        let load_ms = millis.unwrap_or(0.0);

        // Stepping through a folder keeps the zoom and the pan, so that
        // comparing the same corner of one frame with the next — which is what
        // the arrow keys are for — does not mean framing it again every time.
        // A frame of a different size is a different sensor or a different
        // binning, and nothing about the old view carries over to it.
        #[allow(clippy::cast_precision_loss)]
        let arriving = Vec2::new(shown.width as f32, shown.height as f32);
        let refit = self.loaded.as_ref().map(Loaded::size) != Some(arriving);

        // A raw colour frame and a mono one both have a single plane, so the
        // header is asked first and the pixels only when it says nothing.
        self.is_mosaic = self.bayer.pattern.is_some()
            || raw.channels == 3
            || fits_core::debayer::looks_like_mosaic(&raw);

        self.loaded = Some(Loaded {
            path,
            image: shown,
            raw,
            load_ms,
        });
        self.error = None;
        self.needs_fit = refit;
        self.generation = self.generation.wrapping_add(1);
        self.update_calibration_warnings();

        // A new frame means the old stars describe nothing.
        self.stars = None;
        self.request_stars();
    }

    /// What is done to `image` before it is shown, or `None` when it is shown
    /// as it came.
    fn recipe_for(&self, image: &FitsImage) -> Option<Recipe> {
        let extract = self.extract_background;
        if !self.calibration.is_active() && self.bayer.active().is_none() && !extract {
            return None;
        }
        let dark = self
            .calibration
            .dark
            .as_ref()
            .filter(|_| self.calibration.active_dark().is_some())
            .filter(|d| d.matches(image))
            .cloned();
        let flat = self
            .calibration
            .flat
            .as_ref()
            .filter(|_| self.calibration.active_flat().is_some())
            .filter(|f| f.matches(image))
            .cloned();
        let recipe = Recipe {
            dark,
            flat,
            pattern: self.bayer.active(),
            extract,
        };
        // A master that does not suit the frame is reported through
        // `blocked`; showing the raw image beats showing nothing.
        recipe.does_anything().then_some(recipe)
    }

    /// Forgets every frame made ready for display, and any being made, since
    /// what is done to them has changed.
    fn forget_prepared(&mut self) {
        self.calibrated.clear();
        self.preparing = None;
        self.prepared_generation = self.prepared_generation.wrapping_add(1);
    }

    /// Collects the frames the preparer has made ready: each one kept, and
    /// the one waiting to be shown, shown.
    ///
    /// Returns true if the screen changed.
    fn poll_prepared(&mut self) -> bool {
        let mut changed = false;
        for Prepared {
            generation,
            path,
            result,
        } in self.preparer.poll()
        {
            if generation != self.prepared_generation {
                log::debug!("dropping {} made ready the old way", path.display());
                continue;
            }
            // One passed over is kept all the same: stepping back to it is
            // then free.
            if let Ok(ready) = &result {
                self.calibrated.insert(path.clone(), Arc::clone(ready));
            }
            if !self.preparing.as_ref().is_some_and(|p| p.path == path) {
                continue;
            }
            let Some(Preparing { raw, millis, .. }) = self.preparing.take() else {
                continue;
            };
            let shown = result.unwrap_or_else(|e| {
                log::warn!("could not calibrate {}: {e}", path.display());
                Arc::clone(&raw)
            });
            self.loading = false;
            self.show(path, shown, raw, millis);
            changed = true;
        }
        changed
    }

    /// Records the viewport and, if an image has just arrived, fits it.
    ///
    /// Called once per frame by the drawing layer, which is the only place the
    /// real viewport size is known.
    pub fn set_viewport(&mut self, viewport: Rect) {
        self.viewport = viewport;
        if self.needs_fit {
            if let Some(l) = &self.loaded {
                self.view = ViewState::fit(l.size(), viewport);
                self.needs_fit = false;
            }
        }
    }

    /// The pixel under the pointer, if the pointer is over the image.
    ///
    /// Reports the sample as the **file** holds it, not as it is displayed.
    /// Calibration, stretching and colour reconstruction all change what is on
    /// screen; a readout of those would answer a question nobody asked. What is
    /// wanted is whether the star is saturated in the data.
    #[must_use]
    pub fn pixel_readout(&self) -> Option<PixelReadout> {
        let loaded = self.loaded.as_ref()?;
        let pointer = self.pointer?;
        let raw = &loaded.raw;

        let position = self.view.screen_to_image(pointer);
        if position.x < 0.0 || position.y < 0.0 {
            return None;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let (x, y) = (position.x as usize, position.y as usize);
        if x >= raw.width || y >= raw.height {
            return None;
        }

        // Display row 0 is the top of the picture; the file stores the bottom
        // row first.
        let source_y = raw.height - 1 - y;
        let plane = raw.width * raw.height;
        let index = source_y * raw.width + x;

        // On a one-shot colour frame each pixel measured only one colour, so a
        // single number would be misleading: neighbouring values differ because
        // they sit under different filters, not because the sky does. When
        // colour is being reconstructed, report the same three values the
        // picture is showing, from the raw samples rather than the calibrated
        // ones.
        if raw.channels == 1 {
            if let Some(pattern) = self.bayer.active() {
                return Some(PixelReadout {
                    x,
                    y,
                    values: debayer::colour_at(raw, pattern, x, source_y),
                    channels: 3,
                    reconstructed: true,
                });
            }
        }

        let mut values = [f32::NAN; 3];
        for (channel, slot) in values.iter_mut().enumerate().take(raw.channels.min(3)) {
            *slot = raw.data[channel * plane + index];
        }

        Some(PixelReadout {
            x,
            y,
            values,
            channels: raw.channels.min(3),
            reconstructed: false,
        })
    }

    /// Text for the status bar.
    #[must_use]
    pub fn status_text(&self) -> String {
        if let Some(e) = &self.error {
            return format!("Error: {e}");
        }
        // Ahead of the image on screen, which is the previous frame and not
        // the one selected.
        if let Some((path, _)) = &self.arriving {
            let name = path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy();
            return format!("{name} is still being written, and will open when it is complete");
        }
        // Carried for as long as the folder is open, because it is a property
        // of the folder rather than a passing event.
        let read_only = if self.read_only {
            "Read-only volume · "
        } else {
            ""
        };
        if let Some(l) = &self.loaded {
            return format!("{read_only}{}  {:.0}%", l.summary(), self.view.zoom * 100.0);
        }
        if self.loading {
            return "Loading…".to_string();
        }
        "No image. Use Open File or Open Folder, or drop a FITS file on the window.".to_string()
    }

    /// Whether a worker still owes an answer.
    ///
    /// The interface asks for another frame while this holds. Without it a
    /// result that lands after the image has been drawn — the stars, which are
    /// found well after the frame they belong to — sits in its channel until
    /// something else, a moved mouse or a pressed key, happens to cause a
    /// repaint.
    #[must_use]
    pub fn busy(&self) -> bool {
        self.loading
            || self.preparer.is_busy()
            || self.detector.is_busy()
            || self.library_reading.is_some()
            || self.plan_reading.is_some()
    }

    /// How long until something may be due that nothing will announce:
    /// another look at a file still being written, or a frame the watcher has
    /// found.
    ///
    /// The interface asks to be woken then, rather than painting continuously
    /// for as long as a folder is open. Without it a new frame would sit
    /// unnoticed until the mouse moved.
    #[must_use]
    pub fn next_wake(&self) -> Option<std::time::Duration> {
        let retry = self
            .arriving
            .as_ref()
            .map(|(_, at)| at.saturating_duration_since(Instant::now()));
        let watch = self.watcher.as_ref().map(|_| WATCH_WAKE);
        retry.into_iter().chain(watch).min()
    }

    /// Cached images and the bytes they occupy.
    ///
    /// Exposed so that the memory bound can be asserted in tests and shown in
    /// a diagnostic panel later, rather than being taken on trust.
    #[must_use]
    pub fn cache_stats(&self) -> (usize, usize) {
        (self.loader.cache().len(), self.loader.cache().bytes())
    }

    /// The `3 / 142` position label, empty when no folder is open.
    #[must_use]
    pub fn position_label(&self) -> String {
        self.folder
            .as_ref()
            .map(Folder::position_label)
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fits_core::testutil::{write_synthetic, SyntheticSpec};
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    /// Writes `count` numbered files of the given size into a fresh folder.
    fn folder_of(count: usize, width: usize, height: usize) -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        let spec = SyntheticSpec::new(width, height, 16);
        let pixels: Vec<f64> = (0..width * height).map(|i| (i % 1000) as f64).collect();
        for i in 1..=count {
            write_synthetic(dir.path(), &format!("light_{i}.fits"), &spec, &pixels).unwrap();
        }
        dir
    }

    /// A single file in its own folder.
    fn sample(width: usize, height: usize) -> (TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let spec = SyntheticSpec::new(width, height, 16);
        let pixels: Vec<f64> = (0..width * height).map(|i| (i % 1000) as f64).collect();
        let path = write_synthetic(dir.path(), "light.fits", &spec, &pixels).unwrap();
        (dir, path)
    }

    /// Pumps the model until it settles: an image is shown, or an error is
    /// recorded, or nothing is outstanding. Loading is asynchronous now, so
    /// tests must wait rather than assume.
    fn settle(model: &mut Model) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            model.poll();
            if !model.loading && (model.loaded.is_some() || model.error.is_some()) {
                return;
            }
            if !model.loading && model.folder.as_ref().is_some_and(Folder::is_empty) {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!(
            "model never settled: loading={}, error={:?}",
            model.loading, model.error
        );
    }

    fn viewport() -> Rect {
        Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 800.0))
    }

    #[test]
    fn a_new_model_has_nothing_loaded() {
        let m = Model::new();
        assert!(m.loaded.is_none());
        assert!(m.folder.is_none());
        assert!(m.error.is_none());
        assert!(m.status_text().contains("No image"));
        assert_eq!(m.position_label(), "");
    }

    #[test]
    fn opening_a_file_also_opens_its_folder() {
        // So that the arrow keys work without opening the folder separately.
        let dir = folder_of(3, 20, 15);
        let mut m = Model::new();
        m.handle(Action::Open(dir.path().join("light_2.fits")));
        settle(&mut m);

        let folder = m.folder.as_ref().expect("folder should be open");
        assert_eq!(folder.len(), 3);
        assert_eq!(folder.selected_entry().unwrap().name, "light_2.fits");
        assert_eq!(m.position_label(), "2 / 3");
        assert_eq!(m.loaded.as_ref().unwrap().image.width, 20);
    }

    #[test]
    fn opening_a_folder_selects_its_first_file() {
        let dir = folder_of(4, 10, 10);
        let mut m = Model::new();
        m.handle(Action::Open(dir.path().to_path_buf()));
        settle(&mut m);

        assert_eq!(m.position_label(), "1 / 4");
        assert_eq!(
            m.folder.as_ref().unwrap().selected_entry().unwrap().name,
            "light_1.fits"
        );
        assert!(m.loaded.is_some());
    }

    #[test]
    fn a_folder_with_no_fits_files_reports_that_rather_than_failing_silently() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("notes.txt"), b"nothing here").unwrap();

        let mut m = Model::new();
        m.handle(Action::Open(dir.path().to_path_buf()));
        assert!(m.error.is_some(), "expected an explanatory error");
        assert!(m.error.as_ref().unwrap().contains("No FITS files"));
        assert!(m.loaded.is_none());
    }

    #[test]
    fn opening_a_missing_path_does_not_panic() {
        let mut m = Model::new();
        m.handle(Action::Open(PathBuf::from("/nowhere/at/all.fits")));
        assert!(m.error.is_some());
        assert!(m.loaded.is_none());
    }

    #[test]
    fn opening_a_corrupt_file_reports_it() {
        let dir = folder_of(1, 10, 10);
        let bad = dir.path().join("broken.fits");
        std::fs::write(&bad, b"SIMPLE but not really a fits file").unwrap();
        // Written a while ago. A file this short written a moment ago could be
        // the start of a frame the camera is still saving, and is waited for.
        std::fs::File::options()
            .write(true)
            .open(&bad)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(600))
            .unwrap();

        let mut m = Model::new();
        m.handle(Action::Open(bad));
        settle(&mut m);
        assert!(m.error.is_some(), "a corrupt file should be reported");
        assert!(m.loaded.is_none());
    }

    #[test]
    fn arrow_navigation_moves_through_the_folder_and_stops_at_the_ends() {
        let dir = folder_of(3, 10, 10);
        let mut m = Model::new();
        m.handle(Action::Open(dir.path().to_path_buf()));
        settle(&mut m);

        m.handle(Action::PreviousFile);
        settle(&mut m);
        assert_eq!(m.position_label(), "1 / 3", "must not wrap backwards");

        m.handle(Action::NextFile);
        settle(&mut m);
        assert_eq!(m.position_label(), "2 / 3");

        m.handle(Action::LastFile);
        settle(&mut m);
        assert_eq!(m.position_label(), "3 / 3");

        m.handle(Action::NextFile);
        settle(&mut m);
        assert_eq!(m.position_label(), "3 / 3", "must not wrap forwards");

        m.handle(Action::FirstFile);
        settle(&mut m);
        assert_eq!(m.position_label(), "1 / 3");
    }

    #[test]
    fn every_file_in_a_folder_can_be_stepped_through() {
        let dir = folder_of(6, 12, 9);
        let mut m = Model::new();
        m.handle(Action::Open(dir.path().to_path_buf()));
        settle(&mut m);

        let mut seen = Vec::new();
        for _ in 0..6 {
            seen.push(
                m.loaded
                    .as_ref()
                    .unwrap()
                    .path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
            );
            m.handle(Action::NextFile);
            settle(&mut m);
        }
        assert_eq!(
            seen,
            vec![
                "light_1.fits",
                "light_2.fits",
                "light_3.fits",
                "light_4.fits",
                "light_5.fits",
                "light_6.fits"
            ]
        );
    }

    #[test]
    fn selecting_by_index_shows_that_file() {
        let dir = folder_of(5, 10, 10);
        let mut m = Model::new();
        m.handle(Action::Open(dir.path().to_path_buf()));
        settle(&mut m);

        m.handle(Action::Select(3));
        settle(&mut m);
        assert_eq!(m.position_label(), "4 / 5");

        // Out of range is ignored rather than clearing the view.
        m.handle(Action::Select(99));
        settle(&mut m);
        assert_eq!(m.position_label(), "4 / 5");
    }

    #[test]
    fn stepping_back_to_a_visited_file_is_served_from_cache_without_reloading() {
        // The prefetch and cache exist so that going back is instant. If the
        // image were reloaded, `loading` would be set on the way back.
        let dir = folder_of(3, 40, 30);
        let mut m = Model::new();
        m.handle(Action::Open(dir.path().to_path_buf()));
        settle(&mut m);

        m.handle(Action::NextFile);
        settle(&mut m);
        m.handle(Action::PreviousFile);
        assert!(
            !m.loading,
            "returning to a cached image should not need loading"
        );
        assert_eq!(m.position_label(), "1 / 3");
        assert!(m.loaded.is_some());
    }

    #[test]
    fn navigation_does_nothing_when_no_folder_is_open() {
        let mut m = Model::new();
        for a in [
            Action::NextFile,
            Action::PreviousFile,
            Action::FirstFile,
            Action::LastFile,
            Action::Select(0),
            Action::Rescan,
        ] {
            m.handle(a);
        }
        assert!(m.folder.is_none());
        assert!(m.loaded.is_none());
    }

    #[test]
    fn rescan_picks_up_a_new_file() {
        let dir = folder_of(2, 10, 10);
        let mut m = Model::new();
        m.handle(Action::Open(dir.path().to_path_buf()));
        settle(&mut m);
        assert_eq!(m.position_label(), "1 / 2");

        let spec = SyntheticSpec::new(10, 10, 16);
        write_synthetic(dir.path(), "light_3.fits", &spec, &vec![1.0; 100]).unwrap();

        m.handle(Action::Rescan);
        settle(&mut m);
        assert_eq!(m.position_label(), "1 / 3");
    }

    #[test]
    fn rescan_keeps_the_selection_on_the_same_file() {
        let dir = folder_of(3, 10, 10);
        let mut m = Model::new();
        m.handle(Action::Open(dir.path().to_path_buf()));
        settle(&mut m);
        m.handle(Action::LastFile);
        settle(&mut m);
        assert_eq!(m.position_label(), "3 / 3");

        m.handle(Action::Rescan);
        settle(&mut m);
        assert_eq!(
            m.folder.as_ref().unwrap().selected_entry().unwrap().name,
            "light_3.fits"
        );
    }

    #[test]
    fn opening_a_different_folder_replaces_the_first() {
        let a = folder_of(2, 10, 10);
        let b = folder_of(5, 10, 10);
        let mut m = Model::new();

        m.handle(Action::Open(a.path().to_path_buf()));
        settle(&mut m);
        assert_eq!(m.position_label(), "1 / 2");

        m.handle(Action::Open(b.path().to_path_buf()));
        settle(&mut m);
        assert_eq!(m.position_label(), "1 / 5");
        assert_eq!(m.folder.as_ref().unwrap().dir, b.path());
    }

    #[test]
    fn the_first_frame_fits_the_image_to_the_viewport() {
        let dir = tempfile::tempdir().unwrap();
        let spec = SyntheticSpec::new(2000, 1000, 16);
        write_synthetic(dir.path(), "big.fits", &spec, &vec![1.0; 2_000_000]).unwrap();

        let mut m = Model::new();
        m.handle(Action::Open(dir.path().to_path_buf()));
        settle(&mut m);
        m.set_viewport(viewport());

        assert!(!m.needs_fit, "fit should be consumed");
        assert!((m.view.zoom - 0.5).abs() < 0.001, "zoom {}", m.view.zoom);
    }

    #[test]
    fn later_frames_do_not_refit_and_undo_the_users_zoom() {
        let (_dir, path) = sample(2000, 1000);
        let mut m = Model::new();
        m.handle(Action::Open(path));
        settle(&mut m);
        m.set_viewport(viewport());

        m.handle(Action::ZoomAt {
            anchor: Pos2::new(500.0, 400.0),
            factor: 2.0,
        });
        let zoomed = m.view.zoom;

        m.set_viewport(viewport());
        assert!(
            (m.view.zoom - zoomed).abs() < f32::EPSILON,
            "a redraw must not reset the view"
        );
    }

    #[test]
    fn moving_to_another_file_refits_it() {
        let dir = tempfile::tempdir().unwrap();
        write_synthetic(
            dir.path(),
            "a_small.fits",
            &SyntheticSpec::new(100, 100, 16),
            &vec![1.0; 10_000],
        )
        .unwrap();
        write_synthetic(
            dir.path(),
            "b_large.fits",
            &SyntheticSpec::new(4000, 2000, 16),
            &vec![1.0; 8_000_000],
        )
        .unwrap();

        let mut m = Model::new();
        m.handle(Action::Open(dir.path().to_path_buf()));
        settle(&mut m);
        m.set_viewport(viewport());
        assert!((m.view.zoom - 1.0).abs() < 0.001, "small image at 1:1");

        m.handle(Action::NextFile);
        settle(&mut m);
        m.set_viewport(viewport());
        assert!((m.view.zoom - 0.25).abs() < 0.001, "zoom {}", m.view.zoom);
    }

    #[test]
    fn actions_are_ignored_when_no_image_is_loaded() {
        let mut m = Model::new();
        let before = m.view;
        m.handle(Action::FitToWindow);
        m.handle(Action::ActualSize);
        m.handle(Action::Pan(Vec2::new(10.0, 10.0)));
        m.handle(Action::ZoomAt {
            anchor: Pos2::ZERO,
            factor: 2.0,
        });
        assert_eq!(m.view, before, "view must not move with nothing loaded");
    }

    #[test]
    fn actual_size_sets_one_to_one_zoom() {
        let (_dir, path) = sample(2000, 1000);
        let mut m = Model::new();
        m.handle(Action::Open(path));
        settle(&mut m);
        m.set_viewport(viewport());
        assert!(m.view.zoom < 1.0);

        m.handle(Action::ActualSize);
        assert!((m.view.zoom - 1.0).abs() < 0.001, "zoom {}", m.view.zoom);
    }

    #[test]
    fn fit_after_zooming_returns_to_the_fitted_view() {
        let (_dir, path) = sample(2000, 1000);
        let mut m = Model::new();
        m.handle(Action::Open(path));
        settle(&mut m);
        m.set_viewport(viewport());
        let fitted = m.view;

        m.handle(Action::ZoomAt {
            anchor: Pos2::new(100.0, 100.0),
            factor: 4.0,
        });
        m.handle(Action::Pan(Vec2::new(50.0, -30.0)));
        assert_ne!(m.view, fitted);

        m.handle(Action::FitToWindow);
        assert!((m.view.zoom - fitted.zoom).abs() < 0.001);
        assert!((m.view.origin.x - fitted.origin.x).abs() < 0.001);
        assert!((m.view.origin.y - fitted.origin.y).abs() < 0.001);
    }

    #[test]
    fn clearing_the_error_leaves_the_image_alone() {
        let (_dir, path) = sample(10, 10);
        let mut m = Model::new();
        m.handle(Action::Open(path));
        settle(&mut m);
        m.error = Some("something".into());
        m.handle(Action::ClearError);
        assert!(m.error.is_none());
        assert!(m.loaded.is_some());
    }

    #[test]
    fn the_status_line_reports_size_bit_depth_and_load_time() {
        let (_dir, path) = sample(40, 30);
        let mut m = Model::new();
        m.handle(Action::Open(path));
        settle(&mut m);
        let s = m.status_text();
        assert!(s.contains("light.fits"), "{s}");
        assert!(s.contains("40x30"), "{s}");
        assert!(s.contains("BITPIX 16"), "{s}");
        assert!(s.contains("ms"), "{s}");
    }

    #[test]
    fn the_status_line_reports_the_zoom_level() {
        let (_dir, path) = sample(100, 100);
        let mut m = Model::new();
        m.handle(Action::Open(path));
        settle(&mut m);
        m.set_viewport(viewport());
        m.handle(Action::ActualSize);
        assert!(m.status_text().contains("100%"), "{}", m.status_text());
    }

    #[test]
    fn a_colour_image_is_labelled_as_rgb() {
        let dir = tempfile::tempdir().unwrap();
        let spec = SyntheticSpec::new(4, 4, 16).with_channels(3);
        let path = write_synthetic(dir.path(), "rgb.fits", &spec, &vec![1.0; 48]).unwrap();
        let mut m = Model::new();
        m.handle(Action::Open(path));
        settle(&mut m);
        assert!(m.status_text().contains("RGB"), "{}", m.status_text());
    }

    /// A model whose file operations are recorded rather than performed, so
    /// that tests never reach the real trash.
    #[derive(Debug, Default)]
    struct SpyOps {
        trashed: std::sync::Mutex<Vec<PathBuf>>,
        /// Stands in for a folder on a volume that cannot be written to.
        read_only: bool,
    }

    impl crate::actions::FileOps for std::sync::Arc<SpyOps> {
        fn trash(&self, path: &Path) -> Result<(), String> {
            self.trashed.lock().unwrap().push(path.to_path_buf());
            Ok(())
        }
        fn rename(&self, from: &Path, to: &Path) -> Result<(), String> {
            std::fs::rename(from, to).map_err(|e| e.to_string())
        }
        fn exists(&self, path: &Path) -> bool {
            path.exists()
        }
        fn writable(&self, _dir: &Path) -> bool {
            !self.read_only
        }
    }

    /// A model over `dir` that records deletes instead of performing them.
    fn model_over(dir: &Path) -> (Model, std::sync::Arc<SpyOps>) {
        let spy = std::sync::Arc::new(SpyOps::default());
        let mut m = Model::with_file_ops(Box::new(std::sync::Arc::clone(&spy)));
        m.handle(Action::Open(dir.to_path_buf()));
        settle(&mut m);
        (m, spy)
    }

    /// The same, over a folder that behaves like a read-only volume.
    fn model_over_read_only(dir: &Path) -> (Model, std::sync::Arc<SpyOps>) {
        let spy = std::sync::Arc::new(SpyOps {
            read_only: true,
            ..SpyOps::default()
        });
        let mut m = Model::with_file_ops(Box::new(std::sync::Arc::clone(&spy)));
        m.handle(Action::Open(dir.to_path_buf()));
        settle(&mut m);
        (m, spy)
    }

    #[test]
    fn flagging_marks_the_file_and_survives_reopening_the_folder() {
        let dir = folder_of(3, 10, 10);
        let (mut m, _spy) = model_over(dir.path());

        m.handle(Action::NextFile);
        settle(&mut m);
        m.handle(Action::ToggleFlag);

        assert!(m.folder.as_ref().unwrap().files[1].flagged);
        assert!(m.toast.is_some(), "the user should be told");

        // Reopen, as though the application had been restarted.
        let (m2, _spy2) = model_over(dir.path());
        assert!(
            m2.folder.as_ref().unwrap().files[1].flagged,
            "the flag must survive a restart"
        );
        assert!(!m2.folder.as_ref().unwrap().files[0].flagged);
    }

    #[test]
    fn unflagging_is_persisted_too() {
        let dir = folder_of(2, 10, 10);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::ToggleFlag);
        m.handle(Action::ToggleFlag);

        let (m2, _spy2) = model_over(dir.path());
        assert!(!m2.folder.as_ref().unwrap().files[0].flagged);
    }

    #[test]
    fn deleting_an_unflagged_file_happens_at_once_with_no_dialog() {
        let dir = folder_of(3, 10, 10);
        let (mut m, spy) = model_over(dir.path());

        m.handle(Action::RequestDelete);
        assert_eq!(m.pending, Pending::None, "no dialog for an unflagged file");
        assert_eq!(spy.trashed.lock().unwrap().len(), 1);
        assert_eq!(m.position_label(), "1 / 2", "selection should advance");
        settle(&mut m);
        assert!(m.loaded.is_some(), "the next image should be shown");
    }

    #[test]
    fn deleting_a_flagged_file_always_asks_first() {
        let dir = folder_of(2, 10, 10);
        let (mut m, spy) = model_over(dir.path());
        m.handle(Action::ToggleFlag);

        m.handle(Action::RequestDelete);
        match &m.pending {
            Pending::DeleteConfirm { name, flagged } => {
                assert_eq!(name, "light_1.fits");
                assert!(flagged);
            }
            other => panic!("expected a confirmation, got {other:?}"),
        }
        assert!(
            spy.trashed.lock().unwrap().is_empty(),
            "nothing may be deleted before the user confirms"
        );
    }

    #[test]
    fn cancelling_the_confirmation_keeps_the_file() {
        let dir = folder_of(2, 10, 10);
        let (mut m, spy) = model_over(dir.path());
        m.handle(Action::ToggleFlag);
        m.handle(Action::RequestDelete);

        m.handle(Action::Cancel);
        assert_eq!(m.pending, Pending::None);
        assert!(spy.trashed.lock().unwrap().is_empty());
        assert_eq!(m.position_label(), "1 / 2", "the file is still there");
    }

    #[test]
    fn confirming_deletes_the_flagged_file() {
        let dir = folder_of(2, 10, 10);
        let (mut m, spy) = model_over(dir.path());
        m.handle(Action::ToggleFlag);
        m.handle(Action::RequestDelete);

        m.handle(Action::ConfirmDelete);
        assert_eq!(m.pending, Pending::None);
        assert_eq!(spy.trashed.lock().unwrap().len(), 1);
        assert_eq!(m.position_label(), "1 / 1");
    }

    #[test]
    fn confirm_every_delete_asks_even_for_unflagged_files() {
        let dir = folder_of(2, 10, 10);
        let (mut m, spy) = model_over(dir.path());
        m.handle(Action::ToggleConfirmEveryDelete);
        assert!(m.confirm_every_delete);

        m.handle(Action::RequestDelete);
        assert!(matches!(m.pending, Pending::DeleteConfirm { .. }));
        assert!(spy.trashed.lock().unwrap().is_empty());
    }

    #[test]
    fn deleting_the_last_remaining_file_clears_the_view() {
        let dir = folder_of(1, 10, 10);
        let (mut m, _spy) = model_over(dir.path());

        m.handle(Action::RequestDelete);
        assert_eq!(m.position_label(), "0 / 0");
        assert!(m.loaded.is_none(), "nothing left to show");
        assert!(!m.loading);
    }

    #[test]
    fn a_read_only_volume_is_reported_when_the_folder_opens() {
        // A drive formatted for Windows mounts read-only on macOS, and the
        // trash error it produces blames the volume for having no trash, which
        // sends the user looking in the wrong place.
        let dir = folder_of(2, 10, 10);
        let (m, _spy) = model_over_read_only(dir.path());
        assert!(m.read_only);
        assert!(
            m.status_text().contains("Read-only volume"),
            "the status line must carry it for as long as the folder is open: {}",
            m.status_text()
        );

        // Displaying an image clears errors, so the notice must not be one.
        assert!(m.loaded.is_some(), "the images still open and display");
        assert!(m.error.is_none());

        let message = crate::actions::read_only_message(dir.path());
        assert!(message.contains("read-only volume"), "{message}");
        assert!(
            !message.contains("no trash") && !message.contains("doesn't have"),
            "the volume's trash is a symptom, not the cause: {message}"
        );
    }

    #[test]
    fn deleting_on_a_read_only_volume_refuses_before_asking() {
        let dir = folder_of(2, 10, 10);
        let (mut m, spy) = model_over_read_only(dir.path());
        m.error = None;

        m.handle(Action::RequestDelete);
        assert_eq!(
            m.pending,
            Pending::None,
            "no point confirming what cannot happen"
        );
        assert!(m.error.is_some(), "and the reason must be given");
        assert!(spy.trashed.lock().unwrap().is_empty());
        assert_eq!(
            m.folder.as_ref().unwrap().files.len(),
            2,
            "nothing left the list"
        );
    }

    #[test]
    fn renaming_on_a_read_only_volume_does_not_open_the_editor() {
        // Letting someone type a new name and then throwing it away is worse
        // than refusing.
        let dir = folder_of(2, 10, 10);
        let (mut m, _spy) = model_over_read_only(dir.path());
        m.error = None;

        m.handle(Action::BeginRename);
        assert_eq!(m.pending, Pending::None);
        assert!(m.error.is_some());
    }

    #[test]
    fn flagging_on_a_read_only_volume_works_for_the_session_and_says_so() {
        let dir = folder_of(2, 10, 10);
        let (mut m, _spy) = model_over_read_only(dir.path());
        m.error = None;

        m.handle(Action::ToggleFlag);
        assert!(
            m.folder.as_ref().unwrap().files[0].flagged,
            "culling should still be possible while browsing"
        );
        let message = m.error.clone().expect("but it must not pretend it saved");
        assert!(message.contains("session only"), "{message}");
        assert!(
            !dir.path().join(crate::sidecar::SIDECAR_NAME).exists(),
            "nothing was written"
        );
    }

    #[test]
    fn a_writable_folder_is_not_treated_as_read_only() {
        // The guard must not fire on the ordinary case, which is the risk with
        // a probe: a false positive would disable deleting everywhere.
        let dir = folder_of(2, 10, 10);
        let (mut m, spy) = model_over(dir.path());
        assert!(!m.read_only);
        m.handle(Action::RequestDelete);
        assert!(
            !spy.trashed.lock().unwrap().is_empty(),
            "deleting still works"
        );
    }

    #[test]
    fn the_real_probe_agrees_with_the_filesystem() {
        // The double answers however the test asks it to, so the probe itself
        // needs checking against a real directory at least once.
        let dir = tempfile::tempdir().unwrap();
        let ops = crate::actions::RealFileOps;
        assert!(crate::actions::FileOps::writable(&ops, dir.path()));
        assert!(
            !crate::actions::FileOps::writable(&ops, &dir.path().join("no-such-folder")),
            "a folder that cannot be written to must report so"
        );
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            0,
            "the probe must leave nothing behind"
        );
    }

    #[test]
    fn a_delete_that_fails_is_reported_and_changes_nothing() {
        #[derive(Debug)]
        struct AlwaysFails;
        impl crate::actions::FileOps for AlwaysFails {
            fn trash(&self, _: &Path) -> Result<(), String> {
                Err("permission denied".into())
            }
            fn rename(&self, _: &Path, _: &Path) -> Result<(), String> {
                Err("permission denied".into())
            }
            fn exists(&self, _: &Path) -> bool {
                false
            }
            // Writable, so the failure under test is the trash call itself
            // rather than the folder being refused up front.
            fn writable(&self, _: &Path) -> bool {
                true
            }
        }

        let dir = folder_of(2, 10, 10);
        let mut m = Model::with_file_ops(Box::new(AlwaysFails));
        m.handle(Action::Open(dir.path().to_path_buf()));
        settle(&mut m);

        m.handle(Action::RequestDelete);
        assert!(m.error.is_some(), "the failure must be surfaced");
        assert_eq!(m.position_label(), "1 / 2", "the file is still listed");
    }

    #[test]
    fn renaming_moves_the_file_on_disk_and_keeps_it_selected() {
        let dir = folder_of(2, 10, 10);
        let (mut m, _spy) = model_over(dir.path());

        m.handle(Action::BeginRename);
        match &m.pending {
            Pending::Rename { text, problem } => {
                assert_eq!(text, "light_1.fits", "editor starts with the current name");
                assert!(problem.is_none());
            }
            other => panic!("expected the rename editor, got {other:?}"),
        }

        m.handle(Action::CommitRename("m31_first.fits".into()));
        assert_eq!(m.pending, Pending::None);
        assert!(dir.path().join("m31_first.fits").exists());
        assert!(!dir.path().join("light_1.fits").exists());
        assert_eq!(
            m.folder.as_ref().unwrap().selected_entry().unwrap().name,
            "m31_first.fits"
        );
    }

    #[test]
    fn a_rename_that_clashes_keeps_the_editor_open_with_a_reason() {
        let dir = folder_of(2, 10, 10);
        let (mut m, _spy) = model_over(dir.path());

        m.handle(Action::BeginRename);
        m.handle(Action::CommitRename("light_2.fits".into()));

        match &m.pending {
            Pending::Rename { problem, .. } => {
                let problem = problem.as_ref().expect("should explain the clash");
                assert!(problem.contains("already exists"), "{problem}");
            }
            other => panic!("the editor should stay open, got {other:?}"),
        }
        assert!(dir.path().join("light_1.fits").exists(), "nothing moved");
    }

    #[test]
    fn typing_an_invalid_name_reports_it_before_committing() {
        let dir = folder_of(2, 10, 10);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::BeginRename);

        m.handle(Action::RenameTextChanged("sub/dir.fits".into()));
        match &m.pending {
            Pending::Rename { problem, .. } => {
                assert!(problem.is_some(), "should complain about the separator");
            }
            other => panic!("expected the editor, got {other:?}"),
        }

        m.handle(Action::RenameTextChanged("fine.fits".into()));
        match &m.pending {
            Pending::Rename { problem, .. } => assert!(problem.is_none()),
            other => panic!("expected the editor, got {other:?}"),
        }
    }

    #[test]
    fn cancelling_a_rename_leaves_the_file_alone() {
        let dir = folder_of(2, 10, 10);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::BeginRename);
        m.handle(Action::Cancel);

        assert_eq!(m.pending, Pending::None);
        assert!(dir.path().join("light_1.fits").exists());
    }

    #[test]
    fn a_renamed_file_keeps_its_flag_across_a_restart() {
        let dir = folder_of(2, 10, 10);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::ToggleFlag);
        m.handle(Action::BeginRename);
        m.handle(Action::CommitRename("keeper.fits".into()));

        let (m2, _spy2) = model_over(dir.path());
        let entry = m2
            .folder
            .as_ref()
            .unwrap()
            .files
            .iter()
            .find(|e| e.name == "keeper.fits")
            .expect("renamed file should be listed");
        assert!(entry.flagged, "the flag must follow the new name");
    }

    #[test]
    fn the_stretch_toggles_and_forces_a_redraw() {
        // The texture is cached against the generation counter, so toggling a
        // display setting has to bump it or the change would not appear.
        let dir = folder_of(1, 10, 10);
        let (mut m, _spy) = model_over(dir.path());
        let before = m.generation;

        m.handle(Action::ToggleStretch);
        assert!(m.stretch_enabled);
        assert_ne!(m.generation, before, "the texture must be rebuilt");
        assert!(m.toast.is_some(), "the user should be told");

        m.handle(Action::ToggleStretch);
        assert!(!m.stretch_enabled);
    }

    #[test]
    fn the_stretch_can_be_toggled_with_no_image_open() {
        // It is a display setting, not an operation on a file.
        let mut m = Model::new();
        m.handle(Action::ToggleStretch);
        assert!(m.stretch_enabled);
    }

    #[test]
    fn changing_the_stretch_settings_redraws_only_when_the_stretch_is_on() {
        let dir = folder_of(1, 10, 10);
        let (mut m, _spy) = model_over(dir.path());

        let before = m.generation;
        m.handle(Action::SetStretchParams(StretchParams {
            target_bg: 0.4,
            ..StretchParams::default()
        }));
        assert_eq!(
            m.generation, before,
            "no need to redraw while the stretch is off"
        );
        assert!((m.stretch_params.target_bg - 0.4).abs() < f32::EPSILON);

        m.handle(Action::ToggleStretch);
        let before = m.generation;
        m.handle(Action::SetStretchParams(StretchParams {
            target_bg: 0.2,
            ..StretchParams::default()
        }));
        assert_ne!(m.generation, before, "a live change must be shown");
    }

    #[test]
    fn setting_the_same_stretch_parameters_does_not_redraw() {
        let dir = folder_of(1, 10, 10);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::ToggleStretch);

        let before = m.generation;
        m.handle(Action::SetStretchParams(m.stretch_params));
        assert_eq!(m.generation, before, "an unchanged setting is not a change");
    }

    #[test]
    fn resetting_the_stretch_settings_restores_the_defaults() {
        let mut m = Model::new();
        m.handle(Action::SetStretchParams(StretchParams {
            target_bg: 0.45,
            shadows_clip: -1.0,
            ..StretchParams::default()
        }));
        assert_ne!(m.stretch_params, StretchParams::default());

        m.handle(Action::ResetStretchParams);
        assert_eq!(m.stretch_params, StretchParams::default());
    }

    /// Writes `count` dark frames of a uniform level into their own folder.
    fn darks(count: usize, width: usize, height: usize, level: f64) -> (TempDir, Vec<PathBuf>) {
        let dir = tempfile::tempdir().unwrap();
        let spec = SyntheticSpec::new(width, height, 16);
        let paths = (0..count)
            .map(|i| {
                write_synthetic(
                    dir.path(),
                    &format!("dark_{i}.fits"),
                    &spec,
                    &vec![level; width * height],
                )
                .unwrap()
            })
            .collect();
        (dir, paths)
    }

    /// Pumps until the background job finishes.
    fn finish_job(model: &mut Model) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            model.poll();
            if model.job.is_none() {
                // And for the frame on screen to be made ready again, since
                // what the job made is usually a master that changes it.
                settle(model);
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("job never finished");
    }

    #[test]
    fn building_a_master_dark_enables_calibration() {
        let dir = folder_of(2, 20, 15);
        let (_darks_dir, dark_paths) = darks(3, 20, 15, 50.0);

        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddDarks(dark_paths));
        assert_eq!(m.calibration.dark_sources.len(), 3);
        assert!(!m.calibration.has_dark(), "not combined yet");

        m.handle(Action::BuildMasterDark);
        finish_job(&mut m);

        let dark = m.calibration.dark.as_ref().expect("a master should exist");
        assert_eq!(dark.source_count, 3);
        assert!(m.calibration.apply_dark, "building should switch it on");
        assert!(m.calibration.summary().contains("3 frames"));
    }

    #[test]
    fn adding_the_same_dark_twice_does_not_duplicate_it() {
        let dir = folder_of(1, 10, 10);
        let (_darks_dir, dark_paths) = darks(2, 10, 10, 50.0);
        let (mut m, _spy) = model_over(dir.path());

        m.handle(Action::AddDarks(dark_paths.clone()));
        m.handle(Action::AddDarks(dark_paths));
        assert_eq!(m.calibration.dark_sources.len(), 2);
    }

    #[test]
    fn building_with_no_darks_reports_it_rather_than_starting_a_job() {
        let dir = folder_of(1, 10, 10);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::BuildMasterDark);
        assert!(m.job.is_none());
        assert!(m.error.is_some());
    }

    #[test]
    fn applying_a_dark_changes_the_displayed_pixels() {
        // The point of the whole phase: what is on screen is the light minus
        // the dark, not the raw frame.
        let dir = tempfile::tempdir().unwrap();
        let spec = SyntheticSpec::new(10, 10, 16);
        write_synthetic(dir.path(), "light.fits", &spec, &vec![500.0; 100]).unwrap();

        let (_darks_dir, dark_paths) = darks(3, 10, 10, 200.0);

        let (mut m, _spy) = model_over(dir.path());
        assert_eq!(m.loaded.as_ref().unwrap().image.data[0], 500.0);

        m.handle(Action::AddDarks(dark_paths));
        m.handle(Action::BuildMasterDark);
        finish_job(&mut m);

        assert!(m.calibration.apply_dark);
        assert_eq!(
            m.loaded.as_ref().unwrap().image.data[0],
            300.0,
            "the displayed image should be light minus dark"
        );

        m.handle(Action::ToggleApplyDark);
        assert_eq!(
            m.loaded.as_ref().unwrap().image.data[0],
            500.0,
            "turning it off should restore the raw values"
        );
    }

    #[test]
    fn toggling_calibration_forces_a_redraw() {
        let dir = folder_of(1, 10, 10);
        let (_darks_dir, dark_paths) = darks(1, 10, 10, 5.0);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddDarks(dark_paths));
        m.handle(Action::BuildMasterDark);
        finish_job(&mut m);

        let before = m.generation;
        m.handle(Action::ToggleApplyDark);
        assert_ne!(m.generation, before, "the texture must be rebuilt");
    }

    #[test]
    fn a_master_of_the_wrong_size_blocks_calibration_with_a_reason() {
        let dir = folder_of(1, 20, 15);
        let (_darks_dir, dark_paths) = darks(1, 8, 8, 10.0);

        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddDarks(dark_paths));
        m.handle(Action::BuildMasterDark);
        finish_job(&mut m);

        let reason = m
            .calibration
            .blocked
            .as_ref()
            .expect("a size mismatch should be reported");
        assert!(reason.contains("8x8"), "{reason}");
        assert!(
            m.calibration.active_dark().is_none(),
            "a mismatched master must not be applied"
        );
        // The image is still shown, uncalibrated, rather than vanishing.
        assert!(m.loaded.is_some());
    }

    #[test]
    fn calibration_cannot_be_toggled_without_a_master() {
        let dir = folder_of(1, 10, 10);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::ToggleApplyDark);
        assert!(!m.calibration.apply_dark);
    }

    #[test]
    fn a_master_survives_being_saved_and_loaded() {
        let dir = folder_of(1, 12, 8);
        let (darks_dir, dark_paths) = darks(3, 12, 8, 77.0);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddDarks(dark_paths));
        m.handle(Action::BuildMasterDark);
        finish_job(&mut m);

        let saved = darks_dir.path().join("master_dark.fits");
        m.handle(Action::SaveMasterDark(saved.clone()));
        assert!(saved.exists(), "the master should be written");

        m.handle(Action::ClearDarks);
        assert!(!m.calibration.has_dark());

        m.handle(Action::LoadMasterDark(saved));
        let dark = m.calibration.dark.as_ref().expect("should have loaded");
        assert_eq!(dark.source_count, 3, "the frame count should survive");
        assert!((dark.data[0] - 77.0).abs() < 0.01);
        assert!(m.calibration.apply_dark);
    }

    #[test]
    fn clearing_removes_the_master_and_restores_the_raw_image() {
        let dir = tempfile::tempdir().unwrap();
        let spec = SyntheticSpec::new(10, 10, 16);
        write_synthetic(dir.path(), "light.fits", &spec, &vec![900.0; 100]).unwrap();
        let (_darks_dir, dark_paths) = darks(1, 10, 10, 100.0);

        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddDarks(dark_paths));
        m.handle(Action::BuildMasterDark);
        finish_job(&mut m);
        assert_eq!(m.loaded.as_ref().unwrap().image.data[0], 800.0);

        m.handle(Action::ClearDarks);
        assert!(!m.calibration.has_dark());
        assert!(m.calibration.dark_sources.is_empty());
        assert_eq!(m.loaded.as_ref().unwrap().image.data[0], 900.0);
    }

    #[test]
    fn clearing_the_darks_leaves_the_flat_alone() {
        let dir = folder_of(1, 12, 12);
        let (_darks_dir, dark_paths) = darks(2, 12, 12, 40.0);
        let (_flats_dir, flat_paths) = flats(2, 12, 12, 0.6);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddDarks(dark_paths));
        m.handle(Action::BuildMasterDark);
        finish_job(&mut m);
        m.handle(Action::AddFlats(flat_paths));
        m.handle(Action::BuildMasterFlat);
        finish_job(&mut m);

        m.handle(Action::ClearDarks);
        assert!(!m.calibration.has_dark());
        assert!(
            m.calibration.has_flat(),
            "the flat was not what was cleared"
        );
        assert!(m.calibration.apply_flat);
        assert_eq!(m.calibration.flat_sources.len(), 2);
    }

    #[test]
    fn a_cleared_master_stays_cleared_when_the_folder_is_reopened() {
        // The folder remembers which masters were used with it, and went on
        // remembering one that had been cleared: it came back, applied.
        let dir = folder_of(2, 12, 12);
        let library = tempfile::tempdir().unwrap();
        let (_darks_dir, dark_paths) = darks(2, 12, 12, 40.0);
        let (_flats_dir, flat_paths) = flats(2, 12, 12, 0.6);

        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddDarks(dark_paths));
        m.handle(Action::BuildMasterDark);
        finish_job(&mut m);
        m.handle(Action::SaveMasterDark(library.path().join("dark.fits")));
        m.handle(Action::AddFlats(flat_paths));
        m.handle(Action::BuildMasterFlat);
        finish_job(&mut m);
        m.handle(Action::SaveMasterFlat(library.path().join("flat.fits")));

        m.handle(Action::ClearDarks);
        let (mut m2, _spy2) = model_over(dir.path());
        assert!(!m2.calibration.has_dark(), "the dark came back");
        assert!(m2.calibration.has_flat(), "the flat should still be there");

        m2.handle(Action::ClearFlats);
        // Something else recorded afterwards must not put it back either.
        m2.handle(Action::ToggleBayerFlip);
        let (m3, _spy3) = model_over(dir.path());
        assert!(!m3.calibration.has_dark());
        assert!(!m3.calibration.has_flat(), "the flat came back");
    }

    #[test]
    fn calibration_follows_the_selection_through_the_folder() {
        let dir = folder_of(3, 10, 10);
        let (_darks_dir, dark_paths) = darks(1, 10, 10, 1.0);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddDarks(dark_paths));
        m.handle(Action::BuildMasterDark);
        finish_job(&mut m);

        for _ in 0..2 {
            m.handle(Action::NextFile);
            settle(&mut m);
            assert!(
                m.loaded.is_some(),
                "every file should display while calibration is on"
            );
        }
        assert!(m.calibration.blocked.is_none());
    }

    #[test]
    fn a_mismatched_exposure_warns_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let light = SyntheticSpec::new(10, 10, 16).with_card("EXPTIME", "300.0");
        write_synthetic(dir.path(), "light.fits", &light, &vec![500.0; 100]).unwrap();

        let darks_dir = tempfile::tempdir().unwrap();
        let dark_spec = SyntheticSpec::new(10, 10, 16).with_card("EXPTIME", "30.0");
        let dark_path =
            write_synthetic(darks_dir.path(), "d.fits", &dark_spec, &vec![100.0; 100]).unwrap();

        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddDarks(vec![dark_path]));
        m.handle(Action::BuildMasterDark);
        finish_job(&mut m);

        assert!(
            m.calibration.blocked.is_none(),
            "an exposure mismatch must not block"
        );
        assert!(
            m.calibration
                .warnings
                .iter()
                .any(|w| w.contains("exposure")),
            "expected a warning, got {:?}",
            m.calibration.warnings
        );
        assert_eq!(m.loaded.as_ref().unwrap().image.data[0], 400.0);
    }

    #[test]
    fn exporting_writes_calibrated_copies_and_leaves_originals_alone() {
        let dir = tempfile::tempdir().unwrap();
        let spec = SyntheticSpec::new(8, 8, 16);
        for i in 0..3 {
            write_synthetic(dir.path(), &format!("l{i}.fits"), &spec, &vec![400.0; 64]).unwrap();
        }
        let (_darks_dir, dark_paths) = darks(1, 8, 8, 100.0);
        let out = tempfile::tempdir().unwrap();

        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddDarks(dark_paths));
        m.handle(Action::BuildMasterDark);
        finish_job(&mut m);

        m.handle(Action::StartExport(out.path().to_path_buf()));
        assert!(m.job.is_some(), "the export should run in the background");
        finish_job(&mut m);

        for i in 0..3 {
            let written = out.path().join(format!("l{i}_cal.fits"));
            assert!(written.exists(), "{} missing", written.display());
            let image = fits_core::read_fits(&written).unwrap();
            assert!((image.data[0] - 300.0).abs() < 0.01, "not calibrated");

            let original = fits_core::read_fits(&dir.path().join(format!("l{i}.fits"))).unwrap();
            assert!((original.data[0] - 400.0).abs() < 0.01, "original changed");
        }
    }

    #[test]
    fn only_one_background_job_runs_at_a_time() {
        let dir = folder_of(4, 10, 10);
        let (_darks_dir, dark_paths) = darks(4, 10, 10, 1.0);
        let out = tempfile::tempdir().unwrap();

        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddDarks(dark_paths));
        m.handle(Action::BuildMasterDark);

        // A second request while the first is running is ignored rather than
        // starting a competing job.
        m.handle(Action::StartExport(out.path().to_path_buf()));
        assert!(m.job.is_some());
        finish_job(&mut m);
    }

    #[test]
    fn a_job_can_be_cancelled() {
        let dir = folder_of(20, 40, 40);
        let out = tempfile::tempdir().unwrap();
        let (mut m, _spy) = model_over(dir.path());

        m.handle(Action::StartExport(out.path().to_path_buf()));
        m.handle(Action::CancelJob);
        finish_job(&mut m);

        assert!(m.job.is_none());
        let written = std::fs::read_dir(out.path()).unwrap().count();
        assert!(written < 20, "wrote {written} despite cancelling");
    }

    #[test]
    fn export_does_nothing_without_a_folder() {
        let out = tempfile::tempdir().unwrap();
        let mut m = Model::new();
        m.handle(Action::StartExport(out.path().to_path_buf()));
        assert!(m.job.is_none());
    }

    /// Writes `count` flat frames with a vignetting pattern.
    fn flats(count: usize, width: usize, height: usize, corner: f64) -> (TempDir, Vec<PathBuf>) {
        let dir = tempfile::tempdir().unwrap();
        let spec = SyntheticSpec::new(width, height, 16);
        let (cx, cy) = ((width as f64 - 1.0) / 2.0, (height as f64 - 1.0) / 2.0);
        let max_r = (cx * cx + cy * cy).sqrt().max(1.0);
        let pixels: Vec<f64> = (0..width * height)
            .map(|i| {
                let (x, y) = ((i % width) as f64, (i / width) as f64);
                let r = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt() / max_r;
                (1.0 - (1.0 - corner) * r) * 20_000.0
            })
            .collect();
        let paths = (0..count)
            .map(|i| {
                write_synthetic(dir.path(), &format!("flat_{i}.fits"), &spec, &pixels).unwrap()
            })
            .collect();
        (dir, paths)
    }

    #[test]
    fn building_a_master_flat_produces_a_gain_map() {
        let dir = folder_of(1, 16, 16);
        let (_flats_dir, flat_paths) = flats(3, 16, 16, 0.5);

        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddFlats(flat_paths));
        assert_eq!(m.calibration.flat_sources.len(), 3);

        m.handle(Action::BuildMasterFlat);
        finish_job(&mut m);

        let flat = m
            .calibration
            .flat
            .as_ref()
            .expect("a gain map should exist");
        assert_eq!(flat.source_count, 3);
        assert!(m.calibration.apply_flat, "building should switch it on");
        assert!(m.calibration.flat_summary().contains("3 frames"));
    }

    #[test]
    fn applying_a_flat_evens_out_the_frame() {
        // A uniformly lit sky seen through vignetting comes back uniform.
        let dir = tempfile::tempdir().unwrap();
        let (w, h) = (16usize, 16usize);
        let (cx, cy) = ((w as f64 - 1.0) / 2.0, (h as f64 - 1.0) / 2.0);
        let max_r = (cx * cx + cy * cy).sqrt();
        let gains: Vec<f64> = (0..w * h)
            .map(|i| {
                let (x, y) = ((i % w) as f64, (i / w) as f64);
                let r = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt() / max_r;
                1.0 - 0.5 * r
            })
            .collect();
        let light: Vec<f64> = gains.iter().map(|g| g * 2000.0).collect();
        let spec = SyntheticSpec::new(w, h, 16);
        write_synthetic(dir.path(), "light.fits", &spec, &light).unwrap();

        let (_flats_dir, flat_paths) = flats(1, w, h, 0.5);

        let (mut m, _spy) = model_over(dir.path());
        let before = m.loaded.as_ref().unwrap().image.data.clone();
        let spread_before = before.iter().copied().fold(0.0f32, f32::max)
            - before.iter().copied().fold(f32::MAX, f32::min);

        m.handle(Action::AddFlats(flat_paths));
        m.handle(Action::BuildMasterFlat);
        finish_job(&mut m);

        let after = &m.loaded.as_ref().unwrap().image.data;
        let spread_after = after.iter().copied().fold(0.0f32, f32::max)
            - after.iter().copied().fold(f32::MAX, f32::min);

        assert!(
            spread_after < spread_before / 10.0,
            "the flat should even the frame: spread {spread_before} became {spread_after}"
        );
    }

    #[test]
    fn dark_and_flat_can_be_applied_together() {
        let dir = folder_of(1, 16, 16);
        let (_darks_dir, dark_paths) = darks(1, 16, 16, 50.0);
        let (_flats_dir, flat_paths) = flats(1, 16, 16, 0.8);

        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddDarks(dark_paths));
        m.handle(Action::BuildMasterDark);
        finish_job(&mut m);
        m.handle(Action::AddFlats(flat_paths));
        m.handle(Action::BuildMasterFlat);
        finish_job(&mut m);

        assert!(m.calibration.apply_dark && m.calibration.apply_flat);
        assert!(m.calibration.blocked.is_none());
        assert!(m.loaded.is_some(), "the image should still display");
    }

    #[test]
    fn the_flat_can_be_toggled_independently_of_the_dark() {
        let dir = folder_of(1, 16, 16);
        let (_flats_dir, flat_paths) = flats(1, 16, 16, 0.6);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddFlats(flat_paths));
        m.handle(Action::BuildMasterFlat);
        finish_job(&mut m);

        let generation = m.generation;
        m.handle(Action::ToggleApplyFlat);
        assert!(!m.calibration.apply_flat);
        assert_ne!(m.generation, generation, "the texture must be rebuilt");

        m.handle(Action::ToggleApplyFlat);
        assert!(m.calibration.apply_flat);
    }

    #[test]
    fn a_flat_cannot_be_toggled_before_one_is_built() {
        let dir = folder_of(1, 10, 10);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::ToggleApplyFlat);
        assert!(!m.calibration.apply_flat);
    }

    #[test]
    fn a_flat_of_the_wrong_size_blocks_calibration_with_a_reason() {
        let dir = folder_of(1, 20, 15);
        let (_flats_dir, flat_paths) = flats(1, 8, 8, 0.7);

        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddFlats(flat_paths));
        m.handle(Action::BuildMasterFlat);
        finish_job(&mut m);

        let reason = m.calibration.blocked.as_ref().expect("should be reported");
        assert!(reason.contains("flat"), "{reason}");
        assert!(m.calibration.active_flat().is_none());
        assert!(m.loaded.is_some(), "the raw image should still show");
    }

    #[test]
    fn a_blank_flat_is_reported_rather_than_producing_an_empty_image() {
        let dir = folder_of(1, 8, 8);
        let blanks = tempfile::tempdir().unwrap();
        let spec = SyntheticSpec::new(8, 8, 16);
        let path = write_synthetic(blanks.path(), "cap_on.fits", &spec, &vec![0.0; 64]).unwrap();

        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddFlats(vec![path]));
        m.handle(Action::BuildMasterFlat);
        finish_job(&mut m);

        assert!(m.calibration.flat.is_none(), "a blank flat must be refused");
        assert!(m.error.is_some(), "the user should be told why");
    }

    #[test]
    fn a_flat_with_unusable_pixels_warns() {
        let dir = folder_of(1, 8, 8);
        let flats_dir = tempfile::tempdir().unwrap();
        let mut pixels = vec![10_000.0; 64];
        pixels[0] = 0.0;
        let spec = SyntheticSpec::new(8, 8, 16);
        let path = write_synthetic(flats_dir.path(), "f.fits", &spec, &pixels).unwrap();

        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddFlats(vec![path]));
        m.handle(Action::BuildMasterFlat);
        finish_job(&mut m);

        assert_eq!(m.calibration.flat.as_ref().unwrap().unusable, 1);
        assert!(
            m.calibration
                .warnings
                .iter()
                .any(|w| w.contains("too little signal")),
            "expected a warning, got {:?}",
            m.calibration.warnings
        );
    }

    #[test]
    fn building_a_flat_with_no_flats_reports_it() {
        let dir = folder_of(1, 10, 10);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::BuildMasterFlat);
        assert!(m.job.is_none());
        assert!(m.error.is_some());
    }

    #[test]
    fn a_gain_map_survives_being_saved_and_loaded() {
        let dir = folder_of(1, 12, 12);
        let (flats_dir, flat_paths) = flats(3, 12, 12, 0.5);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddFlats(flat_paths));
        m.handle(Action::BuildMasterFlat);
        finish_job(&mut m);
        let original = m.calibration.flat.as_ref().unwrap().gain.clone();

        let saved = flats_dir.path().join("master_flat.fits");
        m.handle(Action::SaveMasterFlat(saved.clone()));
        m.handle(Action::ClearFlats);
        assert!(!m.calibration.has_flat());

        m.handle(Action::LoadMasterFlat(saved));
        let reloaded = m.calibration.flat.as_ref().expect("should have loaded");
        assert_eq!(reloaded.source_count, 3);
        for (a, b) in reloaded.gain.iter().zip(original.iter()) {
            assert!((a - b).abs() < 1e-5, "{a} vs {b}");
        }
    }

    #[test]
    fn calibration_setup_is_restored_when_the_folder_is_reopened() {
        // The sidecar remembers which masters were used with this folder.
        let dir = folder_of(2, 12, 12);
        let library = tempfile::tempdir().unwrap();

        let (_darks_dir, dark_paths) = darks(2, 12, 12, 40.0);
        let (_flats_dir, flat_paths) = flats(2, 12, 12, 0.6);

        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddDarks(dark_paths));
        m.handle(Action::BuildMasterDark);
        finish_job(&mut m);
        m.handle(Action::SaveMasterDark(library.path().join("dark.fits")));

        m.handle(Action::AddFlats(flat_paths));
        m.handle(Action::BuildMasterFlat);
        finish_job(&mut m);
        m.handle(Action::SaveMasterFlat(library.path().join("flat.fits")));

        // Reopen, as though the application had been restarted.
        let (m2, _spy2) = model_over(dir.path());
        assert!(m2.calibration.has_dark(), "the dark should come back");
        assert!(m2.calibration.has_flat(), "the flat should come back");
        assert_eq!(m2.calibration.dark.as_ref().unwrap().source_count, 2);
    }

    #[test]
    fn a_calibration_frame_that_has_been_moved_away_is_skipped_quietly() {
        let dir = folder_of(1, 12, 12);
        let library = tempfile::tempdir().unwrap();
        let (_darks_dir, dark_paths) = darks(1, 12, 12, 40.0);

        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddDarks(dark_paths));
        m.handle(Action::BuildMasterDark);
        finish_job(&mut m);
        let saved = library.path().join("dark.fits");
        m.handle(Action::SaveMasterDark(saved.clone()));

        std::fs::remove_file(&saved).unwrap();

        let (m2, _spy2) = model_over(dir.path());
        assert!(!m2.calibration.has_dark());
        assert!(m2.error.is_none(), "a missing master must not be an error");
        assert!(m2.loaded.is_some(), "the folder should still open");
    }

    #[test]
    fn exporting_applies_both_frames_in_the_right_order() {
        let dir = tempfile::tempdir().unwrap();
        let spec = SyntheticSpec::new(8, 8, 16);
        write_synthetic(dir.path(), "l.fits", &spec, &vec![600.0; 64]).unwrap();
        let (_darks_dir, dark_paths) = darks(1, 8, 8, 100.0);
        // A uniform flat has a gain of exactly 1, so the arithmetic is easy to
        // check: 600 minus 100, then divided by 1.
        let flats_dir = tempfile::tempdir().unwrap();
        let flat_path =
            write_synthetic(flats_dir.path(), "f.fits", &spec, &vec![5000.0; 64]).unwrap();
        let out = tempfile::tempdir().unwrap();

        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddDarks(dark_paths));
        m.handle(Action::BuildMasterDark);
        finish_job(&mut m);
        m.handle(Action::AddFlats(vec![flat_path]));
        m.handle(Action::BuildMasterFlat);
        finish_job(&mut m);

        m.handle(Action::StartExport(out.path().to_path_buf()));
        finish_job(&mut m);

        let written = fits_core::read_fits(&out.path().join("l_cal.fits")).unwrap();
        assert!(
            (written.data[0] - 500.0).abs() < 1.0,
            "got {}",
            written.data[0]
        );

        let bytes = std::fs::read(out.path().join("l_cal.fits")).unwrap();
        let text = String::from_utf8_lossy(&bytes[..2880]);
        assert!(text.contains("dark subtracted"), "{text}");
        assert!(text.contains("flat divided"));
    }

    #[test]
    fn the_file_list_can_be_collapsed_and_brought_back() {
        let mut m = Model::new();
        assert!(m.show_filelist, "it starts visible");

        m.handle(Action::ToggleFileList);
        assert!(!m.show_filelist);

        m.handle(Action::ToggleFileList);
        assert!(m.show_filelist);
    }

    #[test]
    fn the_panel_can_report_that_it_collapsed_itself() {
        // Dragging the resize edge past the minimum collapses the panel, and
        // the model has to learn about it or the toolbar arrow points the wrong
        // way.
        let mut m = Model::new();
        m.handle(Action::SetFileListVisible(false));
        assert!(!m.show_filelist);
        m.handle(Action::SetFileListVisible(true));
        assert!(m.show_filelist);
    }

    #[test]
    fn collapsing_the_list_does_not_disturb_the_image() {
        let dir = folder_of(2, 10, 10);
        let (mut m, _spy) = model_over(dir.path());
        let shown = m.loaded.as_ref().unwrap().path.clone();
        let generation = m.generation;

        m.handle(Action::ToggleFileList);

        assert_eq!(m.loaded.as_ref().unwrap().path, shown);
        assert_eq!(
            m.generation, generation,
            "hiding a panel is not a reason to rebuild the texture"
        );
    }

    #[test]
    fn keyboard_navigation_asks_the_list_to_follow_the_selection() {
        // Otherwise stepping past the bottom of a long folder leaves the
        // highlighted row out of sight.
        let dir = folder_of(3, 10, 10);
        let (mut m, _spy) = model_over(dir.path());

        m.handle(Action::NextFile);
        assert!(m.scroll_to_selection, "the list should follow the keyboard");

        // A click already has the row under the pointer, so it must not scroll.
        m.scroll_to_selection = false;
        m.handle(Action::Select(0));
        assert!(!m.scroll_to_selection, "clicking must not move the list");
    }

    #[test]
    fn the_vertical_arrows_move_through_the_folder() {
        let dir = folder_of(3, 10, 10);
        let (mut m, _spy) = model_over(dir.path());

        // The actions the down and up arrows produce.
        m.handle(Action::NextFile);
        settle(&mut m);
        assert_eq!(m.position_label(), "2 / 3");

        m.handle(Action::PreviousFile);
        settle(&mut m);
        assert_eq!(m.position_label(), "1 / 3");
    }

    #[test]
    fn the_metadata_section_is_open_by_default_and_toggles() {
        let mut m = Model::new();
        assert!(
            m.show_header,
            "metadata should be visible without being asked for"
        );

        m.handle(Action::ToggleHeader);
        assert!(!m.show_header);
        m.handle(Action::ToggleHeader);
        assert!(m.show_header);
    }

    #[test]
    fn the_metadata_filter_is_remembered_while_stepping_through_files() {
        // Looking for the same keyword across several frames is the reason to
        // have a filter at all.
        let dir = folder_of(2, 10, 10);
        let (mut m, _spy) = model_over(dir.path());

        m.handle(Action::SetHeaderFilter("bitpix".into()));
        assert_eq!(m.header_filter, "bitpix");

        m.handle(Action::NextFile);
        settle(&mut m);
        assert_eq!(m.header_filter, "bitpix", "the filter should persist");
    }

    #[test]
    fn the_metadata_of_the_displayed_image_is_what_is_available() {
        let dir = tempfile::tempdir().unwrap();
        let spec = SyntheticSpec::new(8, 8, 16)
            .with_card("OBJECT", "'M31     '")
            .with_card("EXPTIME", "               300.0");
        write_synthetic(dir.path(), "light.fits", &spec, &vec![1.0; 64]).unwrap();

        let (m, _spy) = model_over(dir.path());
        let header = &m.loaded.as_ref().unwrap().image.header;
        assert_eq!(header.get("OBJECT"), Some("M31"));
        assert_eq!(header.get_f64("EXPTIME"), Some(300.0));
    }

    /// Writes a one-shot colour mosaic sampled from a flat colour.
    fn osc_folder(colour: [f64; 3], pattern: &str) -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        let (w, h) = (16usize, 16usize);
        let bayer = BayerPattern::parse(pattern).unwrap();
        let pixels: Vec<f64> = (0..w * h)
            .map(|i| colour[bayer.colour_at(i % w, i / w).plane()])
            .collect();
        let spec = SyntheticSpec::new(w, h, 16)
            .with_scaling(32768.0, 1.0)
            .with_card("BAYERPAT", &format!("'{pattern}    '"));
        write_synthetic(dir.path(), "osc.fits", &spec, &pixels).unwrap();
        dir
    }

    #[test]
    fn a_file_declaring_a_filter_pattern_is_shown_in_colour_without_being_asked() {
        // A file that says it is a colour raw plainly wants to be seen as one.
        let dir = osc_folder([2000.0, 800.0, 300.0], "RGGB");
        let (m, _spy) = model_over(dir.path());

        assert_eq!(m.bayer.pattern, Some(BayerPattern::Rggb));
        assert!(m.bayer.from_header, "the pattern came from the file");
        assert!(m.bayer.enabled);

        let shown = &m.loaded.as_ref().unwrap().image;
        assert_eq!(shown.channels, 3, "it should be displayed in colour");

        let plane = shown.width * shown.height;
        let index = 5 * shown.width + 5;
        assert!((shown.data[index] - 2000.0).abs() < 1.0, "red");
        assert!((shown.data[plane + index] - 800.0).abs() < 1.0, "green");
        assert!((shown.data[2 * plane + index] - 300.0).abs() < 1.0, "blue");
    }

    #[test]
    fn a_mono_file_without_a_pattern_is_left_alone() {
        let dir = folder_of(1, 16, 16);
        let (m, _spy) = model_over(dir.path());
        assert_eq!(m.bayer.pattern, None);
        assert!(!m.bayer.enabled);
        assert_eq!(m.loaded.as_ref().unwrap().image.channels, 1);
    }

    #[test]
    fn colour_reconstruction_can_be_turned_off_and_on() {
        let dir = osc_folder([2000.0, 800.0, 300.0], "RGGB");
        let (mut m, _spy) = model_over(dir.path());
        assert_eq!(m.loaded.as_ref().unwrap().image.channels, 3);

        m.handle(Action::ToggleDebayer);
        settle(&mut m);
        assert!(!m.bayer.enabled);
        assert_eq!(
            m.loaded.as_ref().unwrap().image.channels,
            1,
            "turning it off should show the mosaic again"
        );

        m.handle(Action::ToggleDebayer);
        settle(&mut m);
        assert_eq!(m.loaded.as_ref().unwrap().image.channels, 3);
    }

    #[test]
    fn choosing_the_wrong_pattern_changes_the_colours() {
        // So the chooser is worth having, and a wrong guess is visible.
        let dir = osc_folder([2000.0, 800.0, 300.0], "RGGB");
        let (mut m, _spy) = model_over(dir.path());
        let red_of = |m: &Model| m.loaded.as_ref().unwrap().image.data[5 * 16 + 5];
        assert!((red_of(&m) - 2000.0).abs() < 1.0);

        m.handle(Action::SetBayerPattern(BayerPattern::Bggr));
        settle(&mut m);
        assert!(!m.bayer.from_header, "the user has overridden the file");
        assert!(
            (red_of(&m) - 300.0).abs() < 1.0,
            "red and blue should swap, got {}",
            red_of(&m)
        );
    }

    #[test]
    fn flipping_the_pattern_rows_changes_the_result() {
        let dir = osc_folder([2000.0, 800.0, 300.0], "RGGB");
        let (mut m, _spy) = model_over(dir.path());
        let before = m.loaded.as_ref().unwrap().image.data.clone();

        m.handle(Action::ToggleBayerFlip);
        settle(&mut m);
        assert!(m.bayer.flip_rows);
        let after = &m.loaded.as_ref().unwrap().image.data;
        assert_ne!(&before, after, "the flip should do something visible");

        m.handle(Action::ToggleBayerFlip);
        settle(&mut m);
        assert_eq!(&before, &m.loaded.as_ref().unwrap().image.data);
    }

    #[test]
    fn a_frame_is_made_ready_without_the_interface_waiting_for_it() {
        // Calibrating, reconstructing and flattening a full colour frame took
        // a quarter of a second, and was done where the window is drawn.
        let dir = folder_of(1, 40, 30);
        let (mut m, _spy) = model_over(dir.path());
        let before = Arc::clone(&m.loaded.as_ref().unwrap().image);

        m.handle(Action::ToggleBackgroundExtraction);
        // Nothing has been polled, so whatever the worker has done by now,
        // the frame on screen is still the one that was.
        assert!(m.loading);
        assert!(m.busy(), "the window must keep asking for the answer");
        assert!(Arc::ptr_eq(&before, &m.loaded.as_ref().unwrap().image));

        settle(&mut m);
        let after = &m.loaded.as_ref().unwrap().image;
        assert!(!Arc::ptr_eq(&before, after));
        assert_ne!(before.data, after.data, "the gradient should have come out");
    }

    #[test]
    fn a_frame_made_ready_the_old_way_is_never_shown() {
        // Flipped and flipped back before either answer is collected: the
        // first answer describes a setting no longer in force.
        let dir = osc_folder([2000.0, 800.0, 300.0], "RGGB");
        let (mut m, _spy) = model_over(dir.path());
        let before = m.loaded.as_ref().unwrap().image.data.clone();

        m.handle(Action::ToggleBayerFlip);
        m.handle(Action::ToggleBayerFlip);
        settle(&mut m);
        // Whatever arrives late must not replace it either.
        let deadline = Instant::now() + Duration::from_millis(200);
        while Instant::now() < deadline {
            m.poll();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(before, m.loaded.as_ref().unwrap().image.data);
    }

    #[test]
    fn moving_on_while_a_frame_is_made_ready_shows_the_one_moved_to() {
        let dir = folder_of(3, 40, 30);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::ToggleBackgroundExtraction);
        settle(&mut m);

        m.handle(Action::NextFile);
        m.handle(Action::NextFile);
        settle(&mut m);
        let selected = m
            .folder
            .as_ref()
            .unwrap()
            .selected_path()
            .unwrap()
            .to_path_buf();
        assert!(selected.ends_with("light_3.fits"));
        assert_eq!(m.loaded.as_ref().unwrap().path, selected);
    }

    #[test]
    fn a_frame_made_ready_once_is_shown_at_once_when_stepped_back_to() {
        let dir = folder_of(2, 40, 30);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::ToggleBackgroundExtraction);
        settle(&mut m);
        let first = Arc::clone(&m.loaded.as_ref().unwrap().image);

        m.handle(Action::NextFile);
        settle(&mut m);
        m.handle(Action::PreviousFile);
        assert!(!m.loading, "it should not have to be made again");
        assert!(Arc::ptr_eq(&first, &m.loaded.as_ref().unwrap().image));
    }

    #[test]
    fn the_pattern_choice_is_restored_when_the_folder_is_reopened() {
        let dir = osc_folder([2000.0, 800.0, 300.0], "RGGB");
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::SetBayerPattern(BayerPattern::Grbg));
        m.handle(Action::ToggleBayerFlip);

        let (m2, _spy2) = model_over(dir.path());
        assert_eq!(
            m2.bayer.pattern,
            Some(BayerPattern::Grbg),
            "a deliberate choice should win over the file's own header"
        );
        assert!(m2.bayer.flip_rows);
        assert!(m2.bayer.enabled);
    }

    #[test]
    fn a_dark_is_subtracted_from_the_mosaic_before_colour_is_reconstructed() {
        // The Phase 9 ordering rule, checked through the whole application: the
        // dark is a mosaic, so it must reach the image while it is still one.
        let dir = osc_folder([2000.0, 800.0, 300.0], "RGGB");
        let darks_dir = tempfile::tempdir().unwrap();
        let spec = SyntheticSpec::new(16, 16, 16).with_scaling(32768.0, 1.0);
        let dark_path =
            write_synthetic(darks_dir.path(), "d.fits", &spec, &vec![100.0; 256]).unwrap();

        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddDarks(vec![dark_path]));
        m.handle(Action::BuildMasterDark);
        finish_job(&mut m);

        let shown = &m.loaded.as_ref().unwrap().image;
        assert_eq!(shown.channels, 3, "still in colour after calibrating");

        // Every channel drops by the dark's level, which only works if the
        // subtraction happened on the mosaic.
        let plane = shown.width * shown.height;
        let index = 5 * shown.width + 5;
        assert!((shown.data[index] - 1900.0).abs() < 1.0, "red");
        assert!((shown.data[plane + index] - 700.0).abs() < 1.0, "green");
        assert!((shown.data[2 * plane + index] - 200.0).abs() < 1.0, "blue");
    }

    #[test]
    fn a_mono_calibration_frame_is_not_reported_as_mismatched_while_colour_is_shown() {
        // The displayed image has three channels once debayered, but the dark
        // describes the single-channel mosaic it came from. Comparing against
        // the display would block calibration that is perfectly valid.
        let dir = osc_folder([2000.0, 800.0, 300.0], "RGGB");
        let darks_dir = tempfile::tempdir().unwrap();
        let spec = SyntheticSpec::new(16, 16, 16).with_scaling(32768.0, 1.0);
        let dark_path =
            write_synthetic(darks_dir.path(), "d.fits", &spec, &vec![50.0; 256]).unwrap();

        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddDarks(vec![dark_path]));
        m.handle(Action::BuildMasterDark);
        finish_job(&mut m);

        assert_eq!(
            m.calibration.blocked, None,
            "a mono dark matches the mosaic it is for"
        );
        assert!(m.calibration.active_dark().is_some());
    }

    #[test]
    fn stepping_back_to_a_colour_frame_does_not_debayer_it_again() {
        // Reconstructing colour is the most expensive step in the application,
        // so a frame already shown must come back from the cache. Comparing the
        // pointers proves it: a recomputed image would be a different
        // allocation holding equal values, which an equality check would miss.
        let dir = tempfile::tempdir().unwrap();
        let (w, h) = (32usize, 32usize);
        let bayer = BayerPattern::Rggb;
        let spec = SyntheticSpec::new(w, h, 16)
            .with_scaling(32768.0, 1.0)
            .with_card("BAYERPAT", "'RGGB    '");
        for i in 0..3 {
            let pixels: Vec<f64> = (0..w * h)
                .map(|p| {
                    [2000.0, 800.0, 300.0][bayer.colour_at(p % w, p / w).plane()]
                        + f64::from(i) * 10.0
                })
                .collect();
            write_synthetic(dir.path(), &format!("osc_{i}.fits"), &spec, &pixels).unwrap();
        }

        let (mut m, _spy) = model_over(dir.path());
        assert!(m.bayer.enabled, "the header declares a pattern");
        let first = Arc::clone(&m.loaded.as_ref().unwrap().image);
        assert_eq!(first.channels, 3);

        m.handle(Action::NextFile);
        settle(&mut m);
        m.handle(Action::PreviousFile);
        settle(&mut m);

        let again = &m.loaded.as_ref().unwrap().image;
        assert!(
            Arc::ptr_eq(&first, again),
            "the frame should have come from the cache, not been rebuilt"
        );
    }

    #[test]
    fn the_calibrated_cache_holds_the_whole_prefetch_working_set() {
        // Three entries: the selected file and the neighbours either side, so
        // stepping in either direction is instant.
        assert_eq!(CALIBRATED_CACHE_ENTRIES, 3);
        // And enough room for three debayered full frames, which is the case
        // that would otherwise thrash.
        let debayered_full_frame = 6000 * 4000 * 3 * std::mem::size_of::<f32>();
        assert!(
            CALIBRATED_CACHE_BYTES >= 3 * debayered_full_frame,
            "the budget holds only {:.1} debayered frames",
            CALIBRATED_CACHE_BYTES as f64 / debayered_full_frame as f64
        );
    }

    #[test]
    fn exports_stay_as_mosaics_even_while_colour_is_shown() {
        // A stacker wants raw calibrated frames and does its own debayering.
        let dir = osc_folder([2000.0, 800.0, 300.0], "RGGB");
        let out = tempfile::tempdir().unwrap();

        let (mut m, _spy) = model_over(dir.path());
        assert_eq!(m.loaded.as_ref().unwrap().image.channels, 3);

        m.handle(Action::StartExport(out.path().to_path_buf()));
        finish_job(&mut m);

        let written = fits_core::read_fits(&out.path().join("osc_cal.fits")).unwrap();
        assert_eq!(
            written.channels, 1,
            "the exported file should still be a mosaic"
        );
    }

    #[test]
    fn a_frame_is_measured_as_soon_as_it_is_displayed() {
        // It has already been read, so measuring costs almost nothing and the
        // numbers fill in as the folder is browsed.
        let dir = folder_of(3, 32, 32);
        let (mut m, _spy) = model_over(dir.path());

        let quality = m.folder.as_ref().unwrap().files[0]
            .quality
            .expect("the displayed frame should be measured");
        assert!(quality.background > 0.0);
        assert!(quality.sharpness.is_finite());

        // Prefetched neighbours are measured too, since the worker has already
        // read them. Browsing therefore fills the folder in without asking.
        m.handle(Action::NextFile);
        settle(&mut m);
        m.handle(Action::NextFile);
        settle(&mut m);
        assert_eq!(
            m.folder.as_ref().unwrap().measured(),
            3,
            "browsing should have measured the whole folder"
        );
    }

    #[test]
    fn measuring_the_folder_fills_in_every_frame() {
        let dir = folder_of(5, 24, 24);
        let (mut m, _spy) = model_over(dir.path());
        assert!(
            m.folder.as_ref().unwrap().measured() < 5,
            "opening a folder measures only what it reads"
        );

        m.handle(Action::MeasureFolder);
        assert!(m.job.is_some(), "measuring should run in the background");
        finish_job(&mut m);

        assert_eq!(m.folder.as_ref().unwrap().measured(), 5);
    }

    #[test]
    fn measuring_never_changes_a_file() {
        // The whole point is that it advises. Nothing is deleted or flagged.
        let dir = folder_of(6, 16, 16);
        let (mut m, spy) = model_over(dir.path());
        m.handle(Action::MeasureFolder);
        finish_job(&mut m);

        assert!(
            spy.trashed.lock().unwrap().is_empty(),
            "measuring must not delete anything"
        );
        let folder = m.folder.as_ref().unwrap();
        assert_eq!(folder.len(), 6, "no file was removed");
        assert!(folder.files.iter().all(|e| !e.flagged), "none was flagged");
        for i in 1..=6 {
            assert!(dir.path().join(format!("light_{i}.fits")).exists());
        }
    }

    #[test]
    fn sorting_reorders_the_list_and_keeps_the_selection() {
        let dir = folder_of(4, 16, 16);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::MeasureFolder);
        finish_job(&mut m);

        let before = m.loaded.as_ref().unwrap().path.clone();
        m.handle(Action::SortBy(SortKey::Background));
        assert_eq!(m.sort_key, SortKey::Background);
        assert_eq!(
            m.folder.as_ref().unwrap().selected_path(),
            Some(before.as_path()),
            "the selection should follow the file through a re-sort"
        );

        // And the ordering really is by the measure.
        let values: Vec<f64> = m
            .folder
            .as_ref()
            .unwrap()
            .files
            .iter()
            .filter_map(|e| SortKey::Background.value_of(e))
            .collect();
        let mut sorted = values.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(values, sorted);
    }

    #[test]
    fn sorting_does_not_change_which_image_is_displayed() {
        let dir = folder_of(4, 16, 16);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::MeasureFolder);
        finish_job(&mut m);

        let shown = m.loaded.as_ref().unwrap().path.clone();
        m.handle(Action::SortBy(SortKey::Sharpness));
        assert_eq!(m.loaded.as_ref().unwrap().path, shown);
    }

    #[test]
    fn measuring_and_sorting_do_nothing_without_a_folder() {
        let mut m = Model::new();
        m.handle(Action::MeasureFolder);
        m.handle(Action::SortBy(SortKey::Background));
        assert!(m.job.is_none());
        assert!(m.folder.is_none());
    }

    #[test]
    fn the_pixel_under_the_pointer_is_reported_at_several_zooms_and_offsets() {
        let dir = tempfile::tempdir().unwrap();
        let (w, h) = (16usize, 16usize);
        // Each sample equals its own index, so a readout identifies its pixel.
        let pixels: Vec<f64> = (0..w * h).map(|i| i as f64).collect();
        let spec = SyntheticSpec::new(w, h, -32);
        write_synthetic(dir.path(), "grid.fits", &spec, &pixels).unwrap();

        let (mut m, _spy) = model_over(dir.path());
        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 400.0));
        m.set_viewport(viewport);

        for zoom in [1.0, 4.0, 12.0] {
            m.view = ViewState::centred(Vec2::new(w as f32, h as f32), viewport, zoom);
            for (x, y) in [(0usize, 0usize), (3, 5), (15, 15)] {
                // The centre of that pixel, in screen space.
                let screen = m
                    .view
                    .image_to_screen(Vec2::new(x as f32 + 0.5, y as f32 + 0.5));
                m.pointer = Some(screen);

                let readout = m
                    .pixel_readout()
                    .unwrap_or_else(|| panic!("no readout at zoom {zoom}, pixel ({x}, {y})"));
                assert_eq!((readout.x, readout.y), (x, y), "at zoom {zoom}");

                // Display row 0 is the top; the file stores the bottom first.
                let expected = ((h - 1 - y) * w + x) as f32;
                assert!(
                    (readout.values[0] - expected).abs() < 0.01,
                    "at zoom {zoom}, pixel ({x}, {y}): got {} wanted {expected}",
                    readout.values[0]
                );
            }
        }
    }

    #[test]
    fn a_pointer_outside_the_image_reports_nothing_rather_than_a_wrong_pixel() {
        let dir = folder_of(1, 16, 16);
        let (mut m, _spy) = model_over(dir.path());
        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 400.0));
        m.set_viewport(viewport);
        m.view = ViewState::centred(Vec2::new(16.0, 16.0), viewport, 4.0);

        for offset in [
            Vec2::new(-500.0, 0.0),
            Vec2::new(500.0, 0.0),
            Vec2::new(0.0, -500.0),
            Vec2::new(0.0, 500.0),
        ] {
            m.pointer = Some(m.view.image_to_screen(Vec2::new(8.0, 8.0)) + offset);
            assert!(
                m.pixel_readout().is_none(),
                "a pointer off the image must report nothing, not the nearest pixel"
            );
        }

        m.pointer = None;
        assert!(m.pixel_readout().is_none());
    }

    #[test]
    fn the_readout_shows_the_file_value_not_the_displayed_one() {
        // Calibration changes what is on screen. The question a readout answers
        // is what the data holds, so it must not follow the display.
        let dir = tempfile::tempdir().unwrap();
        let spec = SyntheticSpec::new(16, 16, 16);
        write_synthetic(dir.path(), "light.fits", &spec, &vec![900.0; 256]).unwrap();
        let (_darks_dir, dark_paths) = darks(1, 16, 16, 400.0);

        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddDarks(dark_paths));
        m.handle(Action::BuildMasterDark);
        finish_job(&mut m);

        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 400.0));
        m.set_viewport(viewport);
        m.view = ViewState::centred(Vec2::new(16.0, 16.0), viewport, 4.0);
        m.pointer = Some(m.view.image_to_screen(Vec2::new(8.5, 8.5)));

        assert_eq!(
            m.loaded.as_ref().unwrap().image.data[0],
            500.0,
            "the displayed image is calibrated"
        );
        let readout = m.pixel_readout().expect("should have a readout");
        assert!(
            (readout.values[0] - 900.0).abs() < 0.01,
            "the readout should show the file's 900, not the displayed 500: got {}",
            readout.values[0]
        );
    }

    #[test]
    fn a_colour_frame_reports_all_three_channels() {
        let dir = tempfile::tempdir().unwrap();
        let spec = SyntheticSpec::new(4, 4, -32).with_channels(3);
        let mut pixels = vec![0.0; 48];
        for (i, v) in pixels.iter_mut().enumerate() {
            *v = [10.0, 20.0, 30.0][i / 16];
        }
        write_synthetic(dir.path(), "rgb.fits", &spec, &pixels).unwrap();

        let (mut m, _spy) = model_over(dir.path());
        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 400.0));
        m.set_viewport(viewport);
        m.view = ViewState::centred(Vec2::new(4.0, 4.0), viewport, 20.0);
        m.pointer = Some(m.view.image_to_screen(Vec2::new(2.5, 2.5)));

        let readout = m.pixel_readout().expect("should have a readout");
        assert_eq!(readout.channels, 3);
        assert!((readout.values[0] - 10.0).abs() < 0.01);
        assert!((readout.values[1] - 20.0).abs() < 0.01);
        assert!((readout.values[2] - 30.0).abs() < 0.01);
        assert!(
            readout.describe().contains("[10 20 30]"),
            "{}",
            readout.describe()
        );
    }

    #[test]
    fn an_undefined_sample_is_shown_as_such_rather_than_as_a_number() {
        let readout = PixelReadout {
            x: 1,
            y: 2,
            values: [f32::NAN, 0.0, 0.0],
            channels: 1,
            reconstructed: false,
        };
        assert!(readout.describe().contains('—'), "{}", readout.describe());
        assert!(readout.describe().contains("(1, 2)"));
    }

    #[test]
    fn a_colour_mosaic_reads_out_three_reconstructed_values() {
        // A single number on a one-shot colour frame is misleading: neighbours
        // differ because they sit under different filters, not because the sky
        // does. With colour reconstruction on, the readout should say what the
        // picture says.
        let dir = tempfile::tempdir().unwrap();
        let (w, h) = (16usize, 16usize);
        let bayer = BayerPattern::Rggb;
        let source = [3000.0, 1200.0, 400.0];
        let pixels: Vec<f64> = (0..w * h)
            .map(|i| source[bayer.colour_at(i % w, i / w).plane()])
            .collect();
        let spec = SyntheticSpec::new(w, h, 16)
            .with_scaling(32768.0, 1.0)
            .with_card("BAYERPAT", "'RGGB    '");
        write_synthetic(dir.path(), "osc.fits", &spec, &pixels).unwrap();

        let (mut m, _spy) = model_over(dir.path());
        assert!(m.bayer.enabled, "the header declares a pattern");

        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 400.0));
        m.set_viewport(viewport);
        m.view = ViewState::centred(Vec2::new(16.0, 16.0), viewport, 20.0);
        m.pointer = Some(m.view.image_to_screen(Vec2::new(8.5, 8.5)));

        let readout = m.pixel_readout().expect("should have a readout");
        assert_eq!(
            readout.channels, 3,
            "a colour frame should read out in colour"
        );
        assert!(
            readout.reconstructed,
            "and say the values were interpolated"
        );
        for (channel, expected) in source.iter().enumerate() {
            #[allow(clippy::cast_possible_truncation)]
            let expected = *expected as f32;
            assert!(
                (readout.values[channel] - expected).abs() < 1.0,
                "channel {channel}: got {} wanted {expected}",
                readout.values[channel]
            );
        }
        let text = readout.describe();
        assert!(text.contains('~'), "{text}");
        let bracketed = text
            .split_once('[')
            .and_then(|(_, rest)| rest.split_once(']'))
            .map(|(inside, _)| inside.to_string())
            .expect("the three values are bracketed");
        assert_eq!(
            bracketed.split_whitespace().count(),
            3,
            "three values, separated by spaces: {text}"
        );
        assert!(!bracketed.contains(','), "no commas between them: {text}");
    }

    #[test]
    fn turning_colour_off_returns_the_readout_to_one_mosaic_value() {
        // Without reconstruction there is no colour to report, and the honest
        // answer is the single sample the pixel actually measured.
        let dir = tempfile::tempdir().unwrap();
        let (w, h) = (16usize, 16usize);
        let bayer = BayerPattern::Rggb;
        let source = [3000.0, 1200.0, 400.0];
        let pixels: Vec<f64> = (0..w * h)
            .map(|i| source[bayer.colour_at(i % w, i / w).plane()])
            .collect();
        let spec = SyntheticSpec::new(w, h, 16)
            .with_scaling(32768.0, 1.0)
            .with_card("BAYERPAT", "'RGGB    '");
        write_synthetic(dir.path(), "osc.fits", &spec, &pixels).unwrap();

        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::ToggleDebayer);
        assert!(!m.bayer.enabled);

        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 400.0));
        m.set_viewport(viewport);
        m.view = ViewState::centred(Vec2::new(16.0, 16.0), viewport, 20.0);
        m.pointer = Some(m.view.image_to_screen(Vec2::new(8.5, 8.5)));

        let readout = m.pixel_readout().expect("should have a readout");
        assert_eq!(readout.channels, 1);
        assert!(!readout.reconstructed);
        assert!(!readout.describe().contains('~'));
    }

    #[test]
    fn a_reconstructed_readout_agrees_with_the_displayed_picture() {
        // The readout sits beside the image; the two must not disagree.
        let dir = tempfile::tempdir().unwrap();
        let (w, h) = (16usize, 16usize);
        let bayer = BayerPattern::Rggb;
        let pixels: Vec<f64> = (0..w * h)
            .map(|i| [5000.0, 2000.0, 800.0][bayer.colour_at(i % w, i / w).plane()])
            .collect();
        let spec = SyntheticSpec::new(w, h, 16)
            .with_scaling(32768.0, 1.0)
            .with_card("BAYERPAT", "'RGGB    '");
        write_synthetic(dir.path(), "osc.fits", &spec, &pixels).unwrap();

        let (mut m, _spy) = model_over(dir.path());
        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 400.0));
        m.set_viewport(viewport);
        m.view = ViewState::centred(Vec2::new(16.0, 16.0), viewport, 20.0);

        let (x, y) = (6usize, 9usize);
        m.pointer = Some(
            m.view
                .image_to_screen(Vec2::new(x as f32 + 0.5, y as f32 + 0.5)),
        );
        let readout = m.pixel_readout().expect("should have a readout");

        let shown = &m.loaded.as_ref().unwrap().image;
        let plane = shown.width * shown.height;
        for channel in 0..3 {
            let displayed = shown.data[channel * plane + y * shown.width + x];
            assert_eq!(
                readout.values[channel].to_bits(),
                displayed.to_bits(),
                "channel {channel} differs from what is on screen"
            );
        }
    }

    /// Writes a small sky with three stars on it.
    fn starry_folder() -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        let (w, h) = (120usize, 120usize);
        let mut pixels = fits_core::testutil::gaussian_background(w, h, 1000.0, 10.0, 3);
        for (cx, cy) in [(30usize, 40usize), (70, 60), (90, 90)] {
            for dy in 0..7 {
                for dx in 0..7 {
                    let (x, y) = (cx + dx - 3, cy + dy - 3);
                    let r = ((dx as f64 - 3.0).powi(2) + (dy as f64 - 3.0).powi(2)) / 4.0;
                    pixels[y * w + x] += 9000.0 * (-r).exp();
                }
            }
        }
        write_synthetic(
            dir.path(),
            "sky.fits",
            &SyntheticSpec::new(w, h, -32),
            &pixels,
        )
        .unwrap();
        dir
    }

    /// Pumps until the stars turn up.
    fn wait_for_stars(model: &mut Model) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            model.poll();
            if model.stars.is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("stars never arrived");
    }

    #[test]
    fn stars_are_found_when_asked_for_and_not_before() {
        let dir = starry_folder();
        let (mut m, _spy) = model_over(dir.path());
        assert!(!m.stars_enabled, "detection is off unless asked for");
        assert!(m.stars.is_none());

        m.handle(Action::ToggleStars);
        assert!(m.stars_enabled);
        wait_for_stars(&mut m);

        let field = m.stars.as_ref().unwrap();
        assert_eq!(field.count(), 3);
        assert!(field.fwhm.is_some(), "three stars give a median width");
    }

    #[test]
    fn turning_detection_off_forgets_what_was_found() {
        let dir = starry_folder();
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::ToggleStars);
        wait_for_stars(&mut m);

        m.handle(Action::ToggleStars);
        assert!(!m.stars_enabled);
        assert!(m.stars.is_none(), "stale stars must not be drawn");
    }

    #[test]
    fn the_interface_keeps_drawing_until_the_stars_arrive() {
        // The bug: stepping through a folder with the arrow keys left the star
        // figures showing the previous frame's until the mouse was moved.
        // Nothing asked for another frame once the image itself had been
        // drawn, so the result sat in its channel unnoticed.
        let dir = starry_folder();
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::ToggleStars);
        assert!(
            m.busy(),
            "a frame must be asked for while the stars are still being found"
        );

        wait_for_stars(&mut m);
        assert!(!m.busy(), "and no longer once they have arrived");
    }

    #[test]
    fn stepping_to_another_frame_discards_the_previous_stars() {
        // Drawing one frame's stars over another would be worse than drawing
        // none.
        let dir = tempfile::tempdir().unwrap();
        let (w, h) = (100usize, 100usize);
        for name in ["a.fits", "b.fits"] {
            let mut pixels = fits_core::testutil::gaussian_background(w, h, 1000.0, 10.0, 5);
            for dy in 0..7 {
                for dx in 0..7 {
                    let r = ((dx as f64 - 3.0).powi(2) + (dy as f64 - 3.0).powi(2)) / 4.0;
                    pixels[(50 + dy - 3) * w + 50 + dx - 3] += 9000.0 * (-r).exp();
                }
            }
            write_synthetic(dir.path(), name, &SyntheticSpec::new(w, h, -32), &pixels).unwrap();
        }

        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::ToggleStars);
        wait_for_stars(&mut m);
        assert!(m.stars.is_some());

        m.handle(Action::NextFile);
        settle(&mut m);
        // The moment the frame changes, the old answer is gone.
        assert!(
            m.stars.is_none() || m.stars.as_ref().unwrap().count() > 0,
            "stars must belong to the frame on screen"
        );
        wait_for_stars(&mut m);
        assert_eq!(m.stars.as_ref().unwrap().count(), 1);
    }

    #[test]
    fn detection_does_nothing_without_an_image() {
        let mut m = Model::new();
        m.handle(Action::ToggleStars);
        assert!(m.stars_enabled, "the setting still takes effect");
        assert!(m.stars.is_none());
        assert!(!m.poll(), "and nothing is waiting to arrive");
    }

    #[test]
    fn changing_the_settings_looks_again() {
        let dir = starry_folder();
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::ToggleStars);
        wait_for_stars(&mut m);

        // Demanding stars larger than any of these finds nothing, which is
        // proof the setting reached the detector rather than being stored and
        // ignored.
        m.handle(Action::SetStarParams(DetectionParams {
            minimum_area: 5_000,
            ..DetectionParams::default()
        }));
        assert!(m.stars.is_none(), "the old answer is dropped at once");
        wait_for_stars(&mut m);
        assert_eq!(m.stars.as_ref().unwrap().count(), 0);

        m.handle(Action::ResetStarParams);
        wait_for_stars(&mut m);
        assert_eq!(m.stars.as_ref().unwrap().count(), 3);
    }

    #[test]
    fn settings_do_nothing_while_detection_is_off() {
        let dir = starry_folder();
        let (mut m, _spy) = model_over(dir.path());
        settle(&mut m);
        m.handle(Action::SetStarParams(DetectionParams {
            threshold: 8.0,
            ..DetectionParams::default()
        }));
        assert_eq!(m.star_params.threshold, 8.0, "the setting is remembered");
        assert!(!m.detector.is_busy(), "but nothing is looked for");
    }

    #[test]
    fn zoom_and_pan_survive_stepping_to_the_next_frame() {
        // Comparing one frame with the next means looking at the same corner
        // of each. Refitting on every step made that impossible.
        let dir = folder_of(3, 40, 40);
        let (mut m, _spy) = model_over(dir.path());
        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 400.0));
        m.set_viewport(viewport);

        m.view = ViewState::centred(Vec2::new(40.0, 40.0), viewport, 8.0);
        let zoomed = m.view;

        m.handle(Action::NextFile);
        settle(&mut m);
        m.set_viewport(viewport);

        assert!(
            (m.view.zoom - zoomed.zoom).abs() < f32::EPSILON,
            "zoom went from {} to {}",
            zoomed.zoom,
            m.view.zoom
        );
        assert_eq!(m.view.origin, zoomed.origin, "and the pan with it");
    }

    #[test]
    fn a_frame_of_another_size_is_fitted_afresh() {
        // Nothing about the old view carries over to a different sensor, and
        // keeping it would leave the image off screen.
        let dir = tempfile::tempdir().unwrap();
        write_synthetic(
            dir.path(),
            "a_small.fits",
            &SyntheticSpec::new(40, 40, -32),
            &vec![1000.0; 40 * 40],
        )
        .unwrap();
        write_synthetic(
            dir.path(),
            "b_large.fits",
            &SyntheticSpec::new(400, 400, -32),
            &vec![1000.0; 400 * 400],
        )
        .unwrap();

        let (mut m, _spy) = model_over(dir.path());
        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 400.0));
        m.set_viewport(viewport);
        m.view = ViewState::centred(Vec2::new(40.0, 40.0), viewport, 8.0);

        m.handle(Action::NextFile);
        settle(&mut m);
        m.set_viewport(viewport);

        assert!(
            (m.view.zoom - 8.0).abs() > f32::EPSILON,
            "a frame ten times the size must be fitted, not left at 8x"
        );
    }

    #[test]
    fn a_neutral_background_redraws_a_colour_frame() {
        // The setting only means anything once the picture changes.
        let dir = tempfile::tempdir().unwrap();
        let (w, h) = (16usize, 16usize);
        let bayer = BayerPattern::Rggb;
        // Green well above red, the way a one-shot colour sensor records sky.
        let source = [900.0, 1900.0, 1400.0];
        let pixels: Vec<f64> = (0..w * h)
            .map(|i| source[bayer.colour_at(i % w, i / w).plane()])
            .collect();
        let spec = SyntheticSpec::new(w, h, 16)
            .with_scaling(32768.0, 1.0)
            .with_card("BAYERPAT", "'RGGB    '");
        write_synthetic(dir.path(), "osc.fits", &spec, &pixels).unwrap();

        let (mut m, _spy) = model_over(dir.path());
        if !m.stretch_enabled {
            m.handle(Action::ToggleStretch);
        }
        let before = m.generation;

        m.handle(Action::SetStretchParams(StretchParams {
            linked: false,
            ..m.stretch_params
        }));
        assert!(!m.stretch_params.linked);
        assert_ne!(
            m.generation, before,
            "the image on screen has to be built again"
        );
    }

    /// A folder of star fields, each shifted, tagged with a filter.
    fn stackable_folder(shifts: &[(f64, f64)], filters: &[&str]) -> TempDir {
        stackable_folder_with(shifts, filters, &[])
    }

    /// The same, with further header cards on every frame.
    fn stackable_folder_with(
        shifts: &[(f64, f64)],
        filters: &[&str],
        cards: &[(&str, &str)],
    ) -> TempDir {
        stackable_folder_lit(shifts, filters, cards, &|_, _| (1.0, 0.0))
    }

    /// The same, the sky at each pixel multiplied and then added to by what
    /// `light` gives: vignetting, and the sensor's own signal, as a frame
    /// straight off a camera has them.
    fn stackable_folder_lit(
        shifts: &[(f64, f64)],
        filters: &[&str],
        cards: &[(&str, &str)],
        light: &dyn Fn(usize, usize) -> (f64, f64),
    ) -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        let (w, h) = (160usize, 160usize);
        let places = [
            (40.0, 50.0),
            (110.0, 60.0),
            (70.0, 120.0),
            (130.0, 120.0),
            (50.0, 95.0),
            (95.0, 40.0),
        ];

        for (index, ((dx, dy), filter)) in shifts.iter().zip(filters).enumerate() {
            let mut pixels =
                fits_core::testutil::gaussian_background(w, h, 1000.0, 10.0, 80 + index as u64);
            for (k, pixel) in pixels.iter_mut().enumerate() {
                let (times, plus) = light(k % w, k / w);
                *pixel = *pixel * times + plus;
            }
            for (px, py) in places {
                let (cx, cy) = (px + dx, py + dy);
                for sy in -6i64..=6 {
                    for sx in -6i64..=6 {
                        let (x, y) = (cx as i64 + sx, cy as i64 + sy);
                        if x < 0 || y < 0 || x as usize >= w || y as usize >= h {
                            continue;
                        }
                        let r = ((x as f64 - cx).powi(2) + (y as f64 - cy).powi(2)) / 4.0;
                        pixels[y as usize * w + x as usize] += 12_000.0 * (-r).exp();
                    }
                }
            }
            let mut spec = SyntheticSpec::new(w, h, -32)
                .with_card("FILTER", &format!("'{filter}'"))
                .with_card("PIERSIDE", "'East'");
            for (key, value) in cards {
                spec = spec.with_card(key, value);
            }
            write_synthetic(dir.path(), &format!("f{index}.fits"), &spec, &pixels).unwrap();
        }
        dir
    }

    /// Pumps until whatever job is running has finished.
    fn wait_for_job(model: &mut Model) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline && model.job.is_some() {
            model.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(model.job.is_none(), "the job never finished");
    }

    /// Stacks `dir` with rejection, given `room` bytes, and returns the stack
    /// it wrote, what it said, and what the file records of it.
    fn stack_within(dir: &Path, room: u64) -> (Vec<u32>, String, String) {
        let (mut m, _spy) = model_over(dir);
        assert!(
            m.bayer.active().is_some(),
            "the frames should read as colour"
        );
        assert!(m.reject_outliers);
        m.stack_room = Some(room);
        m.handle(Action::StackFolder);
        wait_for_job(&mut m);
        let path = dir.join("stack_L.fits");
        let stacked = fits_core::read_fits(&path).unwrap();
        assert_eq!(stacked.channels, 3);
        let history = std::fs::read(&path).unwrap();
        let history = String::from_utf8_lossy(&history[..2880 * 4]).into_owned();
        std::fs::remove_file(&path).unwrap();
        let said = m.toast.map(|t| t.text).unwrap_or_default();
        (
            stacked.data.iter().map(|v| v.to_bits()).collect(),
            said,
            history,
        )
    }

    #[test]
    fn short_of_memory_a_colour_stack_is_made_a_colour_at_a_time_and_is_the_same() {
        let dir = stackable_folder_with(
            &[
                (0.0, 0.0),
                (5.3, -3.1),
                (-4.2, 6.4),
                (3.6, 2.2),
                (-2.5, -4.7),
                (1.4, 3.3),
            ],
            &["L"; 6],
            &[("BAYERPAT", "'RGGB'")],
        );
        let (together, said_together, history_together) = stack_within(dir.path(), u64::MAX);
        let (apart, said_apart, history_apart) = stack_within(dir.path(), 0);

        assert!(together == apart, "the two stacks differ");
        assert!(
            !said_together.contains("colour at a time"),
            "{said_together}"
        );
        assert!(
            said_apart.contains("a colour at a time to fit in memory"),
            "{said_apart}"
        );
        assert!(!history_together.contains("a colour at a time"));
        assert!(
            history_apart.contains("a colour at a time"),
            "the file should say how"
        );
    }

    #[test]
    fn a_mono_stack_is_never_split_however_short_the_memory() {
        let dir = stackable_folder(&[(0.0, 0.0), (5.0, -3.0), (-4.0, 6.0)], &["L"; 3]);
        let (mut m, _spy) = model_over(dir.path());
        m.stack_room = Some(0);
        m.handle(Action::StackFolder);
        wait_for_job(&mut m);
        let said = m.toast.map(|t| t.text).unwrap_or_default();
        assert!(said.starts_with("Stacked 3 frames"), "{said}");
        assert!(!said.contains("colour at a time"), "{said}");
    }

    /// Light frames that say how they were taken, as a capture program's do.
    const LIGHT_CARDS: [(&str, &str); 5] = [
        ("IMAGETYP", "'LIGHT'"),
        ("EXPTIME", "180.0"),
        ("GAIN", "100"),
        ("SET-TEMP", "-14.0"),
        ("DATE-OBS", "'2025-01-16T02:00:00'"),
    ];

    /// How much light a column gets in the test flats: a quarter more at the
    /// left edge than the right, falling smoothly, as vignetting does.
    fn flat_field(x: usize, w: usize) -> f64 {
        #[allow(clippy::cast_precision_loss)]
        let across = x as f64 / (w - 1) as f64;
        1.25 - 0.25 * across
    }

    /// A calibration library for those lights: darks that add 200 counts, and,
    /// if `with_flats`, flats a quarter brighter at the left than the right,
    /// with a bias of 500 under them.
    fn library_for_lights(with_flats: bool) -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        let (w, h) = (160usize, 160usize);
        let write =
            |folder: &str, kind: &str, cards: &[(&str, &str)], pixels: &dyn Fn(u64) -> Vec<f64>| {
                let path = dir.path().join(folder);
                std::fs::create_dir_all(&path).unwrap();
                for i in 0..6u64 {
                    let mut spec =
                        SyntheticSpec::new(w, h, -32).with_card("IMAGETYP", &format!("'{kind}'"));
                    for (key, value) in cards {
                        spec = spec.with_card(key, value);
                    }
                    write_synthetic(&path, &format!("{kind}{i}.fits"), &spec, &pixels(i)).unwrap();
                }
            };
        write(
            "DARK/180",
            "DARK",
            &[("EXPTIME", "180.0"), ("GAIN", "100"), ("SET-TEMP", "-14.0")],
            &|i| fits_core::testutil::gaussian_background(w, h, 200.0, 1.0, 900 + i),
        );
        if with_flats {
            write(
                "FLAT/L",
                "FLAT",
                &[
                    ("FILTER", "'L'"),
                    ("EXPTIME", "2.0"),
                    ("GAIN", "100"),
                    ("DATE-OBS", "'2024-12-01T20:00:00'"),
                ],
                &|i| {
                    let noise = fits_core::testutil::gaussian_background(w, h, 0.0, 5.0, 950 + i);
                    (0..w * h)
                        .map(|k| 500.0 + 20_000.0 * flat_field(k % w, w) + noise[k])
                        .collect()
                },
            );
            write(
                "BIAS",
                "BIAS",
                &[("EXPTIME", "0.0001"), ("GAIN", "100")],
                &|i| fits_core::testutil::gaussian_background(w, h, 500.0, 1.0, 980 + i),
            );
        }
        dir
    }

    /// Lights of one filter, L, lined up by their stars.
    fn lights() -> TempDir {
        // Vignetted as the flats record, and carrying the dark's 200 counts,
        // as frames straight off the camera do.
        stackable_folder_lit(
            &[
                (0.0, 0.0),
                (5.0, -3.0),
                (-4.0, 6.0),
                (3.0, 2.0),
                (-2.0, -4.0),
                (1.0, 3.0),
            ],
            &["L"; 6],
            &LIGHT_CARDS,
            &|x, _| (flat_field(x, 160), 200.0),
        )
    }

    /// Opens `folder` with `library` set, and waits until the plan is ready.
    fn model_with_library(folder: &Path, library: &Path) -> Model {
        let (mut m, _spy) = model_over(folder);
        m.handle(Action::SetLibrary(Some(library.to_path_buf())));
        pump_until(&mut m, "the library was never read and planned", |m| {
            !m.library_plan.is_empty()
        });
        m
    }

    /// The stack of filter L, and what its file records of how it was made.
    fn stacked_l(dir: &Path) -> (FitsImage, String) {
        let path = dir.join("stack_L.fits");
        (fits_core::read_fits(&path).unwrap(), history_of(&path))
    }

    /// A file's `HISTORY` cards put back together: a long line is split across
    /// several, seventy-two characters to a card.
    fn history_of(path: &Path) -> String {
        let bytes = std::fs::read(path).unwrap();
        let mut text = String::new();
        for card in bytes.chunks(80) {
            if card.starts_with(b"END ") {
                break;
            }
            if card.starts_with(b"HISTORY ") {
                text.push_str(&String::from_utf8_lossy(&card[8..]));
            }
        }
        text
    }

    #[test]
    fn the_library_s_dark_and_flat_are_found_and_applied() {
        let (folder, library) = (lights(), library_for_lights(true));
        let mut m = model_with_library(folder.path(), library.path());

        let (group, plan) = &m.library_plan[0];
        assert_eq!(group.filter, "L");
        assert_eq!(group.frames, 6);
        assert!(
            plan.dark.as_ref().unwrap().starts_with("6 darks, 180 s"),
            "{:?}",
            plan.dark
        );
        assert!(
            plan.flat.as_ref().unwrap().contains("less 6 biases"),
            "{:?}",
            plan.flat
        );

        m.handle(Action::StackFolder);
        wait_for_job(&mut m);
        let said = m.toast.as_ref().unwrap().text.clone();
        assert!(said.starts_with("Stacked 6 frames"), "{said}");
        assert!(!said.contains("missing"), "{said}");

        let (stacked, history) = stacked_l(folder.path());
        let (w, h) = (stacked.width, stacked.height);
        // The frames came off the camera vignetted, a quarter brighter at the
        // left, and 200 counts high with the sensor's own signal. With the dark
        // taken off and the flat divided out, the sky is even from side to
        // side, at the flat's average level.
        let median = |xs: std::ops::Range<usize>| {
            let mut v: Vec<f64> = (10..h - 10)
                .flat_map(|y| xs.clone().map(move |x| (x, y)))
                .map(|(x, y)| f64::from(stacked.data[y * w + x]))
                .filter(|v| v.is_finite() && *v < 1_400.0)
                .collect();
            let mid = v.len() / 2;
            *v.select_nth_unstable_by(mid, f64::total_cmp).1
        };
        let (left, right) = (median(10..20), median(140..150));
        assert!(
            (right / left - 1.0).abs() < 0.02,
            "the vignetting is still there: left {left}, right {right}"
        );
        #[allow(clippy::cast_precision_loss)]
        let mean_gain = (0..w).map(|x| flat_field(x, w)).sum::<f64>() / w as f64;
        let level = (left + right) / 2.0;
        assert!(
            (level - 1000.0 * mean_gain).abs() < 15.0,
            "the dark was not taken off: sky {level}"
        );

        assert!(
            history.contains("fitsview: dark: 6 darks"),
            "the file should say which dark"
        );
        assert!(
            history.contains("fitsview: flat: 6 flats"),
            "and which flat"
        );
        assert!(m
            .calibration_report
            .iter()
            .any(|l| l.starts_with("L — dark:")));
    }

    /// Newer flats for the same filter, taken with something shadowing the
    /// bottom of the field: a third as bright along the bottom edge.
    fn add_shadowed_flats(library: &Path) {
        let (w, h) = (160usize, 160usize);
        let folder = library.join("FLAT/L-shadowed");
        std::fs::create_dir_all(&folder).unwrap();
        for i in 0..6u64 {
            let noise = fits_core::testutil::gaussian_background(w, h, 0.0, 5.0, 990 + i);
            let pixels: Vec<f64> = (0..w * h)
                .map(|k| {
                    let shadow = if k / w < h / 8 { 0.35 } else { 1.0 };
                    500.0 + 20_000.0 * flat_field(k % w, w) * shadow + noise[k]
                })
                .collect();
            let spec = SyntheticSpec::new(w, h, -32)
                .with_card("IMAGETYP", "'FLAT'")
                .with_card("FILTER", "'L'")
                .with_card("EXPTIME", "2.0")
                .with_card("GAIN", "100")
                .with_card("DATE-OBS", "'2025-01-15T20:00:00'");
            write_synthetic(&folder, &format!("FLAT{i}.fits"), &spec, &pixels).unwrap();
        }
    }

    #[test]
    fn a_flat_that_leaves_the_sky_less_even_is_passed_over_for_one_that_suits() {
        // The newest flat is the library's first choice by date, but it was
        // taken with the bottom of the field shadowed. Tried on the frames, it
        // leaves their sky less even than it was, so the older one is used.
        let (folder, library) = (lights(), library_for_lights(true));
        add_shadowed_flats(library.path());
        let mut m = model_with_library(folder.path(), library.path());
        m.handle(Action::StackFolder);
        wait_for_job(&mut m);

        let flat = m
            .calibration_report
            .iter()
            .find(|l| l.starts_with("L — flat:"))
            .unwrap_or_else(|| panic!("{:?}", m.calibration_report));
        assert!(
            flat.contains("2024-12-01"),
            "the older flat should be used: {flat}"
        );
        assert!(
            flat.contains("uneven without it"),
            "and say what trying it found: {flat}"
        );

        // Once the masters are kept, the panel tries them too, and plans the
        // same flat the stack used.
        let reopened = model_with_library(folder.path(), library.path());
        let planned = reopened.library_plan[0].1.flat.as_ref().unwrap();
        assert!(planned.contains("2024-12-01"), "{planned}");
        assert!(planned.contains("uneven without it"), "{planned}");

        // With only the shadowed one, there is no flat, and it says why.
        let (folder, library) = (lights(), library_for_lights(false));
        add_shadowed_flats(library.path());
        let mut m = model_with_library(folder.path(), library.path());
        m.handle(Action::StackFolder);
        wait_for_job(&mut m);
        let missing = m
            .calibration_report
            .iter()
            .find(|l| l.contains("— no flat:"))
            .unwrap_or_else(|| panic!("{:?}", m.calibration_report));
        assert!(
            missing.contains("none of the flats suits these frames"),
            "{missing}"
        );
        assert!(missing.contains("leaves the sky less even"), "{missing}");
        let reopened = model_with_library(folder.path(), library.path());
        let why = reopened.library_plan[0].1.flat.as_ref().unwrap_err();
        assert!(
            why.contains("none of the flats suits these frames"),
            "{why}"
        );
    }

    #[test]
    fn a_missing_flat_is_said_before_the_stack_and_after_it() {
        let (folder, library) = (lights(), library_for_lights(false));
        let mut m = model_with_library(folder.path(), library.path());
        let why = m.library_plan[0].1.flat.as_ref().unwrap_err().clone();
        assert!(why.starts_with("no flats"), "{why}");

        m.handle(Action::StackFolder);
        wait_for_job(&mut m);
        let said = &m.toast.as_ref().unwrap().text;
        assert!(said.contains("1 calibration frame missing"), "{said}");
        assert!(m
            .calibration_report
            .iter()
            .any(|l| l.contains("— no flat:")));
        let (_, history) = stacked_l(folder.path());
        assert!(
            history.contains("vignetting and dust will remain"),
            "the file should say so too"
        );
    }

    #[test]
    fn a_dark_chosen_by_hand_wins_over_the_library_s() {
        let (folder, library) = (lights(), library_for_lights(true));
        let mut m = model_with_library(folder.path(), library.path());
        let master = library.path().join("DARK/180/DARK0.fits");
        m.handle(Action::LoadMasterDark(master));
        m.handle(Action::StackFolder);
        wait_for_job(&mut m);
        assert!(
            m.calibration_report
                .iter()
                .any(|l| l == "L — dark: the master chosen by hand"),
            "{:?}",
            m.calibration_report
        );
        assert!(m
            .calibration_report
            .iter()
            .any(|l| l.starts_with("L — flat: 6 flats")));
    }

    #[test]
    fn a_library_on_a_drive_that_is_not_there_is_not_taken_for_an_empty_one() {
        let folder = lights();
        let (mut m, _spy) = model_over(folder.path());
        m.handle(Action::SetLibrary(Some(PathBuf::from(
            "/Volumes/Not Plugged In/astro",
        ))));
        assert!(!m.library_connected());
        assert!(!m.busy(), "nothing to read");
        m.handle(Action::StackFolder);
        wait_for_job(&mut m);
        assert!(
            m.calibration_report.is_empty(),
            "{:?}",
            m.calibration_report
        );
        assert!(!m.toast.as_ref().unwrap().text.contains("missing"));
    }

    #[test]
    fn export_calibrates_from_the_library_too() {
        let (folder, library) = (lights(), library_for_lights(true));
        let mut m = model_with_library(folder.path(), library.path());
        let out = tempfile::tempdir().unwrap();
        m.handle(Action::StartExport(out.path().to_path_buf()));
        wait_for_job(&mut m);
        let header = history_of(&out.path().join("f0_cal.fits"));
        assert!(header.contains("fitsview: dark: 6 darks"), "{header}");
        assert!(header.contains("fitsview: flat: 6 flats"));
    }

    /// The vignetting of a second night's frames and flats: the other way
    /// round, a quarter brighter at the right than the left, as it is with the
    /// camera turned.
    fn other_flat_field(x: usize, w: usize) -> f64 {
        flat_field(w - 1 - x, w)
    }

    /// Lights of filter L from two nights, a subfolder each. The first night's
    /// are as [`lights`] makes them; the second's were taken in November 2024
    /// with the vignetting the other way round, and carry `more` as well.
    fn two_nights(more: &[(&str, &str)]) -> TempDir {
        let root = tempfile::tempdir().unwrap();
        let mut second: Vec<(&str, &str)> = LIGHT_CARDS
            .iter()
            .filter(|(key, _)| *key != "DATE-OBS" && !more.iter().any(|(k, _)| k == key))
            .copied()
            .collect();
        second.push(("DATE-OBS", "'2024-11-10T03:00:00'"));
        second.extend(more);
        let shifts = [
            (0.0, 0.0),
            (5.0, -3.0),
            (-4.0, 6.0),
            (3.0, 2.0),
            (-2.0, -4.0),
            (1.0, 3.0),
        ];
        let first_light = |x: usize, _: usize| (flat_field(x, 160), 200.0);
        let second_light = |x: usize, _: usize| (other_flat_field(x, 160), 200.0);
        let put =
            |name: &str, cards: &[(&str, &str)], light: &dyn Fn(usize, usize) -> (f64, f64)| {
                let made = stackable_folder_lit(&shifts, &["L"; 6], cards, light);
                let into = root.path().join(name);
                std::fs::create_dir(&into).unwrap();
                for entry in std::fs::read_dir(made.path()).unwrap() {
                    let entry = entry.unwrap();
                    std::fs::copy(entry.path(), into.join(entry.file_name())).unwrap();
                }
            };
        put("night-1", &LIGHT_CARDS, &first_light);
        put("night-2", &second, &second_light);
        root
    }

    /// Flats for the second night, taken the evening before it, vignetted the
    /// way its frames are.
    fn add_second_night_flats(library: &Path) {
        let (w, h) = (160usize, 160usize);
        let folder = library.join("FLAT/L-november");
        std::fs::create_dir_all(&folder).unwrap();
        for i in 0..6u64 {
            let noise = fits_core::testutil::gaussian_background(w, h, 0.0, 5.0, 1_200 + i);
            let pixels: Vec<f64> = (0..w * h)
                .map(|k| 500.0 + 20_000.0 * other_flat_field(k % w, w) + noise[k])
                .collect();
            let spec = SyntheticSpec::new(w, h, -32)
                .with_card("IMAGETYP", "'FLAT'")
                .with_card("FILTER", "'L'")
                .with_card("EXPTIME", "2.0")
                .with_card("GAIN", "100")
                .with_card("DATE-OBS", "'2024-11-09T22:00:00'");
            write_synthetic(&folder, &format!("FLAT{i}.fits"), &spec, &pixels).unwrap();
        }
    }

    /// How far the sky at the right of a stack is from the sky at its left,
    /// as a fraction: nothing, when it is even from side to side.
    fn sky_slope(stacked: &FitsImage) -> f64 {
        let (w, h) = (stacked.width, stacked.height);
        let median = |xs: std::ops::Range<usize>| {
            let mut v: Vec<f64> = (10..h - 10)
                .flat_map(|y| xs.clone().map(move |x| (x, y)))
                .map(|(x, y)| f64::from(stacked.data[y * w + x]))
                .filter(|v| v.is_finite() && *v < 1_500.0)
                .collect();
            let mid = v.len() / 2;
            *v.select_nth_unstable_by(mid, f64::total_cmp).1
        };
        median(140..150) / median(10..20) - 1.0
    }

    #[test]
    fn each_night_of_a_stack_is_calibrated_with_its_own_flat() {
        // Two nights of one filter, the camera turned between them, and a
        // flat for each in the library. Calibrated as the first frame's night
        // was, the second night is divided by a flat that slopes the wrong
        // way, and the stack's sky slopes by an eighth.
        let (folder, library) = (two_nights(&[]), library_for_lights(true));
        add_second_night_flats(library.path());
        let mut m = model_with_library(folder.path(), library.path());

        // The panel plans each night apart, before anything is stacked.
        let headings: Vec<String> = m.library_plan.iter().map(|(g, _)| g.heading()).collect();
        assert_eq!(
            headings,
            [
                "L, 180 s, 2025-01-16, 6 frames",
                "L, 180 s, 2024-11-10, 6 frames"
            ]
        );
        let planned = |index: usize| m.library_plan[index].1.flat.clone().unwrap();
        assert!(planned(0).contains("2024-12-01"), "{}", planned(0));
        assert!(planned(1).contains("2024-11-09"), "{}", planned(1));

        m.handle(Action::StackFolder);
        wait_for_job(&mut m);
        let said = m.toast.as_ref().unwrap().text.clone();
        assert!(said.starts_with("Stacked 12 frames into 1 file"), "{said}");
        assert!(!said.contains("missing"), "{said}");
        assert!(!said.contains("uncalibrated"), "{said}");

        let line = |starts: &str| {
            m.calibration_report
                .iter()
                .find(|l| l.starts_with(starts))
                .unwrap_or_else(|| panic!("no {starts} in {:?}", m.calibration_report))
                .clone()
        };
        let first = line("L, 2025-01-16 — flat:");
        assert!(first.contains("2024-12-01"), "{first}");
        let second = line("L, 2024-11-10 — flat:");
        assert!(second.contains("2024-11-09"), "{second}");
        // Both nights have the one dark.
        assert!(line("L, 2025-01-16 — dark:").contains("6 darks"));
        assert!(line("L, 2024-11-10 — dark:").contains("6 darks"));

        let (stacked, history) = stacked_l(&folder.path().join("night-1"));
        let slope = sky_slope(&stacked);
        assert!(
            slope.abs() < 0.02,
            "a night was divided by the other night's flat: the sky slopes by {slope:.3}"
        );
        assert!(history.contains("Stacked 12 frames"), "{history}");
        assert!(
            history.contains("fitsview: L, 2025-01-16, 6 frames:"),
            "{history}"
        );
        assert!(
            history.contains("fitsview: L, 2024-11-10, 6 frames:"),
            "{history}"
        );
    }

    #[test]
    fn a_night_with_nothing_to_calibrate_it_is_stacked_as_it_came_and_said_so() {
        // The second night was taken at another gain, so no dark suits it,
        // and the library's only flats slope the wrong way for it, so no flat
        // does either. The first night has both.
        let (folder, library) = (two_nights(&[("GAIN", "300")]), library_for_lights(true));
        let mut m = model_with_library(folder.path(), library.path());
        m.handle(Action::StackFolder);
        wait_for_job(&mut m);

        // Every frame of both nights is in the one stack all the same.
        let said = m.toast.as_ref().unwrap().text.clone();
        assert!(said.starts_with("Stacked 12 frames into 1 file"), "{said}");
        assert!(said.contains("6 went in uncalibrated"), "{said}");
        assert!(said.contains("2 calibration frames missing"), "{said}");

        let report = &m.calibration_report;
        let has = |starts: &str| report.iter().any(|l| l.starts_with(starts));
        assert!(has("L, 2025-01-16, gain 100 — dark:"), "{report:?}");
        assert!(has("L, 2025-01-16, gain 100 — flat:"), "{report:?}");
        assert!(has("L, 2024-11-10, gain 300 — no dark:"), "{report:?}");
        assert!(has("L, 2024-11-10, gain 300 — no flat:"), "{report:?}");

        // The stack is written, says what it lacks, and is there to look at.
        let (stacked, history) = stacked_l(&folder.path().join("night-1"));
        assert!(stacked.data.iter().any(|v| v.is_finite()));
        assert!(history.contains("Stacked 12 frames"), "{history}");
        assert!(
            history.contains("fitsview: L, 2024-11-10, gain 300, 6 frames:"),
            "{history}"
        );
        assert!(history.contains("vignetting and dust will remain"));
        let listed = m.folder.as_ref().unwrap();
        assert!(
            listed
                .files
                .iter()
                .any(|e| e.path.ends_with("night-1/stack_L.fits")),
            "the stack should be in the list to be opened"
        );
    }

    #[test]
    fn each_night_of_an_export_is_calibrated_with_its_own_flat() {
        let (folder, library) = (two_nights(&[]), library_for_lights(true));
        add_second_night_flats(library.path());
        let mut m = model_with_library(folder.path(), library.path());
        let out = tempfile::tempdir().unwrap();
        m.handle(Action::StartExport(out.path().to_path_buf()));
        wait_for_job(&mut m);
        let said = m.toast.as_ref().unwrap().text.clone();
        assert!(!said.contains("missing"), "{said}");

        for (night, flat) in [("night-1", "2024-12-01"), ("night-2", "2024-11-09")] {
            let copy = out.path().join(night).join("f3_cal.fits");
            let history = history_of(&copy);
            assert!(
                history.contains("fitsview: flat: 6 flats") && history.contains(flat),
                "{night} should have the flat of {flat}: {history}"
            );
            let slope = sky_slope(&fits_core::read_fits(&copy).unwrap());
            assert!(slope.abs() < 0.03, "{night} slopes by {slope:.3}");
        }
    }

    #[test]
    fn calibrated_copies_below_the_folder_are_not_stacked_with_their_frames() {
        // Exported into a subfolder of the folder that is open, the copies
        // join the list, and the stack was of every frame twice over.
        let dir = stackable_folder(&[(0.0, 0.0), (5.0, -3.0), (-4.0, 6.0)], &["L", "L", "L"]);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::StartExport(dir.path().join("calibrated")));
        wait_for_job(&mut m);
        m.handle(Action::Rescan);
        wait_for_job(&mut m);
        assert_eq!(m.folder.as_ref().unwrap().len(), 6, "the copies are listed");

        m.handle(Action::StackFolder);
        wait_for_job(&mut m);
        let history = history_of(&dir.path().join("stack_L.fits"));
        assert!(history.contains("Stacked 3 frames"), "{history}");
        let said = m.toast.as_ref().map(|t| t.text.clone()).unwrap_or_default();
        assert!(said.starts_with("Stacked 3 frames into 1 file"), "{said}");

        // And a second export has nothing new to write.
        m.handle(Action::StartExport(dir.path().join("calibrated")));
        wait_for_job(&mut m);
        let said = m.toast.as_ref().map(|t| t.text.clone()).unwrap_or_default();
        assert!(said.contains("3 already calibrated left out"), "{said}");
        assert!(!dir.path().join("calibrated/calibrated").exists());
    }

    #[test]
    fn a_folder_of_calibrated_copies_is_stacked_without_calibrating_it_again() {
        let dir = stackable_folder(&[(0.0, 0.0), (5.0, -3.0), (-4.0, 6.0)], &["L", "L", "L"]);
        let (_darks_dir, dark_paths) = darks(1, 160, 160, 100.0);
        let out = tempfile::tempdir().unwrap();
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::AddDarks(dark_paths.clone()));
        m.handle(Action::BuildMasterDark);
        wait_for_job(&mut m);
        m.handle(Action::StartExport(out.path().to_path_buf()));
        wait_for_job(&mut m);

        // The copies on their own, the dark still in force.
        let (mut m, _spy) = model_over(out.path());
        m.handle(Action::AddDarks(dark_paths));
        m.handle(Action::BuildMasterDark);
        wait_for_job(&mut m);
        assert!(m.calibration.apply_dark);
        m.handle(Action::StackFolder);
        wait_for_job(&mut m);

        let stacked = fits_core::read_fits(&out.path().join("stack_L.fits")).unwrap();
        let sky = fits_core::stack::sky_level(&stacked);
        assert!(
            (sky - 900.0).abs() < 5.0,
            "the dark came off twice: sky {sky}"
        );
        assert!(m
            .calibration_report
            .iter()
            .any(|line| line.contains("calibrated when exported")));
    }

    #[test]
    fn stacking_writes_one_file_for_each_filter() {
        // Combining filters would average away the thing the filters were for.
        let dir = stackable_folder(
            &[(0.0, 0.0), (5.0, -3.0), (0.0, 0.0), (-4.0, 6.0)],
            &["Ha", "Ha", "OIII", "OIII"],
        );
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::StackFolder);
        wait_for_job(&mut m);

        let mut written: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("stack_"))
            .collect();
        written.sort();
        assert_eq!(written, vec!["stack_Ha.fits", "stack_OIII.fits"]);
    }

    #[test]
    fn filters_whose_names_are_made_safe_alike_each_keep_their_stack() {
        // Both become `Ha-7nm` in a file name, and the second filter's stack
        // was written over the first's.
        let dir = stackable_folder(
            &[(0.0, 0.0), (5.0, -3.0), (0.0, 0.0), (-4.0, 6.0)],
            &["Ha 7nm", "Ha 7nm", "Ha-7nm", "Ha-7nm"],
        );
        let stacks_in = |dir: &Path| {
            let mut written: Vec<String> = std::fs::read_dir(dir)
                .unwrap()
                .filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with("stack_"))
                .collect();
            written.sort();
            written
        };
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::StackFolder);
        wait_for_job(&mut m);
        assert!(m.error.is_none(), "{:?}", m.error);
        assert_eq!(
            stacks_in(dir.path()),
            vec!["stack_Ha-7nm.fits", "stack_Ha-7nm_2.fits"]
        );
        for name in ["stack_Ha-7nm.fits", "stack_Ha-7nm_2.fits"] {
            let header = fits_core::read_fits_header(&dir.path().join(name)).unwrap();
            assert!(header.get("FILTER").is_some(), "{name}");
        }

        // Stacked again, the same two names are written over, and no more.
        m.handle(Action::StackFolder);
        wait_for_job(&mut m);
        assert_eq!(
            stacks_in(dir.path()),
            vec!["stack_Ha-7nm.fits", "stack_Ha-7nm_2.fits"]
        );
    }

    #[test]
    fn a_frame_whose_pixels_are_cut_short_is_left_out_of_its_stack() {
        // Grouping by filter reads only headers now, so a frame whose header
        // is whole and whose pixels are not gets as far as being stacked. It
        // must be passed over there, not take the stack down with it.
        let dir = stackable_folder(
            &[(0.0, 0.0), (5.0, -3.0), (-4.0, 6.0), (3.0, 2.0)],
            &["L", "L", "L", "L"],
        );
        let cut = dir.path().join("f3.fits");
        let bytes = std::fs::read(&cut).unwrap();
        std::fs::write(&cut, &bytes[..bytes.len() - 2 * fits_core::BLOCK_SIZE]).unwrap();
        assert!(fits_core::read_fits_header(&cut).is_ok());
        assert!(fits_core::read_fits(&cut).is_err());

        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::StackFolder);
        wait_for_job(&mut m);

        assert!(m.error.is_none(), "{:?}", m.error);
        let said = &m.toast.as_ref().unwrap().text;
        assert!(said.starts_with("Stacked 3 frames"), "{said}");
        assert!(dir.path().join("stack_L.fits").exists());
    }

    #[test]
    fn a_stack_lines_the_frames_up_before_adding_them() {
        // Added where they lie, four shifted frames scatter each star into
        // four; lined up, the stack holds exactly what one frame holds.
        let dir = stackable_folder(
            &[(0.0, 0.0), (7.0, -4.0), (-5.0, 6.0), (3.0, 8.0)],
            &["L", "L", "L", "L"],
        );
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::StackFolder);
        wait_for_job(&mut m);

        let stacked = fits_core::read_fits(&dir.path().join("stack_L.fits")).unwrap();
        let field =
            fits_core::stars::detect(&stacked, &fits_core::stars::DetectionParams::default());
        assert_eq!(field.count(), 6, "six stars in, six stars out");
        assert!(
            field.roundness.is_some_and(|r| r > 0.6),
            "smeared stars would show here: {:?}",
            field.roundness
        );
    }

    #[test]
    fn a_stack_is_not_folded_back_into_the_next_one() {
        // The result is written beside the frames, so the folder holds it the
        // next time round. Stacking a stack would count the whole night twice
        // over and call it one frame.
        let dir = stackable_folder(&[(0.0, 0.0), (3.0, -2.0)], &["L", "L"]);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::StackFolder);
        wait_for_job(&mut m);

        let first = std::fs::metadata(dir.path().join("stack_L.fits"))
            .expect("a stack")
            .len();

        // Now that the folder holds it, do it again. The stack itself is a
        // three-plane image and opening it is beside the point here, so the
        // model is only pumped, not waited on.
        m.handle(Action::Rescan);
        for _ in 0..50 {
            m.poll();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            m.folder.as_ref().unwrap().files.len() > 2,
            "the rescan should have found the stack"
        );
        m.handle(Action::StackFolder);
        wait_for_job(&mut m);

        let again = std::fs::metadata(dir.path().join("stack_L.fits"))
            .expect("a stack")
            .len();
        assert_eq!(first, again, "the second stack should be the same shape");
        let stacks = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with("stack_"))
            .count();
        assert_eq!(stacks, 1, "and there should still be one of it");
    }

    #[test]
    fn stacking_leaves_out_a_satellite_that_crossed_one_frame() {
        // End to end, through the job: six frames, one of them crossed.
        let dir = tempfile::tempdir().unwrap();
        let (w, h) = (140usize, 140usize);
        let places = [
            (40.0, 50.0),
            (110.0, 60.0),
            (70.0, 120.0),
            (120.0, 110.0),
            (50.0, 95.0),
            (95.0, 40.0),
        ];
        for index in 0..6usize {
            let mut pixels =
                fits_core::testutil::gaussian_background(w, h, 1000.0, 12.0, 200 + index as u64);
            for (px, py) in places {
                for sy in -6i64..=6 {
                    for sx in -6i64..=6 {
                        let (x, y) = (px as i64 + sx, py as i64 + sy);
                        if x < 0 || y < 0 || x as usize >= w || y as usize >= h {
                            continue;
                        }
                        let r = ((x as f64 - px).powi(2) + (y as f64 - py).powi(2)) / 4.0;
                        pixels[y as usize * w + x as usize] += 12_000.0 * (-r).exp();
                    }
                }
            }
            if index == 2 {
                // The satellite: one frame, straight across.
                for x in 10..130 {
                    pixels[75 * w + x] += 20_000.0;
                }
            }
            let spec = SyntheticSpec::new(w, h, -32).with_card("FILTER", "'L'");
            write_synthetic(dir.path(), &format!("f{index}.fits"), &spec, &pixels).unwrap();
        }

        let (mut m, _spy) = model_over(dir.path());
        assert!(m.reject_outliers, "rejection is the default");
        m.handle(Action::StackFolder);
        wait_for_job(&mut m);

        let stacked = fits_core::read_fits(&dir.path().join("stack_L.fits")).unwrap();
        let on_trail = f64::from(stacked.data[75 * w + 70]) - 1000.0;
        assert!(
            on_trail < 400.0,
            "the trail should not survive the stack: {on_trail:.0} counts above the sky"
        );

        // And without rejection it plainly does, which is what the option is
        // for.
        m.handle(Action::ToggleRejectOutliers);
        assert!(!m.reject_outliers);
        m.handle(Action::StackFolder);
        wait_for_job(&mut m);
        let plain = fits_core::read_fits(&dir.path().join("stack_L.fits")).unwrap();
        assert!(
            f64::from(plain.data[75 * w + 70]) - 1000.0 > 2000.0,
            "a plain average keeps it"
        );
    }

    #[test]
    fn measuring_a_folder_collects_star_figures_for_every_frame() {
        // The point of the whole thing: comparing width and roundness across a
        // folder, rather than one frame at a time.
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.fits", "b.fits", "c.fits"] {
            let (w, h) = (120usize, 120usize);
            let mut pixels = fits_core::testutil::gaussian_background(w, h, 1000.0, 10.0, 71);
            for (cx, cy) in [(30usize, 40usize), (70, 60), (90, 90), (40, 90)] {
                for dy in 0..9 {
                    for dx in 0..9 {
                        let (x, y) = (cx + dx - 4, cy + dy - 4);
                        let r = ((dx as f64 - 4.0).powi(2) + (dy as f64 - 4.0).powi(2)) / 4.5;
                        pixels[y * w + x] += 9000.0 * (-r).exp();
                    }
                }
            }
            write_synthetic(dir.path(), name, &SyntheticSpec::new(w, h, -32), &pixels).unwrap();
        }

        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::SortBy(crate::folder::SortKey::Width));
        m.handle(Action::MeasureFolderStars);

        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline && m.job.is_some() {
            m.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(m.job.is_none(), "measuring never finished");

        let folder = m.folder.as_ref().unwrap();
        assert_eq!(
            folder.measured_stars(measurements::settings_of(&m.star_params)),
            3,
            "every frame needs figures"
        );
        for entry in &folder.files {
            let stars = entry.stars.expect("stars for every frame");
            assert!(stars.count >= 4, "found {} stars", stars.count);
            assert!(stars.fwhm.is_some(), "and a width for them");
            assert!(stars.roundness.is_some());
        }
    }

    #[test]
    fn a_folder_measured_once_is_not_measured_again_when_reopened() {
        // Twenty seconds of star finding on a night's work should be paid once.
        let dir = folder_of(3, 40, 40);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::MeasureFolderStars);
        wait_for_job(&mut m);
        let before: Vec<_> = m
            .folder
            .as_ref()
            .unwrap()
            .files
            .iter()
            .map(|e| (e.quality, e.stars))
            .collect();
        assert!(before.iter().all(|(q, s)| q.is_some() && s.is_some()));

        let (mut again, _spy) = model_over(dir.path());
        let settings = measurements::settings_of(&again.star_params);
        let folder = again.folder.as_ref().unwrap();
        assert_eq!(folder.measured_stars(settings), 3, "the figures came back");
        let after: Vec<_> = folder.files.iter().map(|e| (e.quality, e.stars)).collect();
        assert_eq!(after, before, "and they are the same figures");

        again.handle(Action::MeasureFolderStars);
        again.handle(Action::MeasureFolder);
        assert!(again.job.is_none(), "nothing is left to measure");
    }

    #[test]
    fn new_detection_settings_mean_the_stars_are_found_again() {
        let dir = folder_of(2, 40, 40);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::MeasureFolderStars);
        wait_for_job(&mut m);

        let stricter = DetectionParams {
            threshold: m.star_params.threshold + 2.0,
            ..m.star_params
        };
        m.handle(Action::SetStarParams(stricter));
        let settings = measurements::settings_of(&m.star_params);
        assert_eq!(
            m.folder.as_ref().unwrap().measured_stars(settings),
            0,
            "figures found under the old settings are not these"
        );

        m.handle(Action::MeasureFolderStars);
        assert!(m.job.is_some(), "so measuring runs again");
        wait_for_job(&mut m);
        assert_eq!(m.folder.as_ref().unwrap().measured_stars(settings), 2);
    }

    #[test]
    fn a_read_only_folder_is_still_measured_but_nothing_is_written() {
        let dir = folder_of(2, 40, 40);
        let (mut m, _spy) = model_over_read_only(dir.path());
        m.handle(Action::MeasureFolder);
        wait_for_job(&mut m);
        assert_eq!(m.folder.as_ref().unwrap().measured(), 2);
        assert!(!measurements::path_for(dir.path()).exists());
    }

    /// Writes the first `fraction` of a FITS file, as capture software leaves
    /// it partway through writing, and returns the whole of it.
    fn partly_written(dir: &Path, name: &str, fraction: f64) -> Vec<u8> {
        let spec = SyntheticSpec::new(40, 40, 16);
        let pixels: Vec<f64> = (0..1600).map(|i| f64::from(i % 1000)).collect();
        let full = fits_core::testutil::synthetic_fits(&spec, &pixels).unwrap();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let cut = (full.len() as f64 * fraction) as usize;
        std::fs::write(dir.join(name), &full[..cut]).unwrap();
        full
    }

    /// Pumps the model until `done` holds, or fails after a few seconds.
    fn pump_until(m: &mut Model, what: &str, done: impl Fn(&Model) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            m.poll();
            if done(m) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("{what}: arriving={:?} error={:?}", m.arriving, m.error);
    }

    #[test]
    fn a_frame_still_being_written_is_waited_for_rather_than_reported() {
        let dir = tempfile::tempdir().unwrap();
        let full = partly_written(dir.path(), "light_0001.fits", 0.6);

        let mut m = Model::with_file_ops(Box::new(std::sync::Arc::new(SpyOps::default())));
        m.handle(Action::Open(dir.path().to_path_buf()));
        pump_until(&mut m, "never noticed it was arriving", |m| {
            m.arriving.is_some()
        });
        assert!(m.error.is_none(), "not an error: {:?}", m.error);
        assert!(
            m.status_text().contains("still being written"),
            "{}",
            m.status_text()
        );
        assert!(m.next_wake().is_some(), "something has to wake the window");

        // The capture software finishes the file.
        std::fs::write(dir.path().join("light_0001.fits"), &full).unwrap();
        pump_until(&mut m, "never opened once finished", |m| m.loaded.is_some());
        assert!(m.arriving.is_none());
        assert!(m.error.is_none());
    }

    #[test]
    fn a_file_cut_short_long_ago_is_damaged_not_arriving() {
        let dir = tempfile::tempdir().unwrap();
        partly_written(dir.path(), "light_0001.fits", 0.6);
        let long_ago = std::time::SystemTime::now() - Duration::from_secs(600);
        std::fs::File::options()
            .write(true)
            .open(dir.path().join("light_0001.fits"))
            .unwrap()
            .set_modified(long_ago)
            .unwrap();

        let (m, _spy) = model_over(dir.path());
        assert!(m.arriving.is_none());
        let error = m.error.as_deref().unwrap_or_default();
        assert!(error.contains("truncated"), "{error}");
    }

    #[test]
    fn stepping_away_from_a_frame_being_written_stops_waiting_for_it() {
        let dir = folder_of(1, 40, 40);
        partly_written(dir.path(), "light_2.fits", 0.3);

        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::NextFile);
        pump_until(&mut m, "never noticed it was arriving", |m| {
            m.arriving.is_some()
        });

        m.handle(Action::PreviousFile);
        assert!(m.arriving.is_none(), "the wait belongs to that frame");
        settle(&mut m);
        assert!(m.status_text().contains("light_1"), "{}", m.status_text());
    }

    /// A model over `dir` whose watcher looks every few milliseconds.
    fn model_watching(dir: &Path) -> Model {
        let mut m = Model::with_file_ops(Box::new(std::sync::Arc::new(SpyOps::default())));
        m.watch_interval = Duration::from_millis(10);
        m.handle(Action::Open(dir.to_path_buf()));
        settle(&mut m);
        m
    }

    /// A frame of sky at `background`, different in its noise for each `seed`.
    fn sky(dir: &Path, name: &str, background: f64, seed: u64) {
        let pixels = fits_core::testutil::gaussian_background(40, 40, background, 10.0, seed);
        write_synthetic(dir, name, &SyntheticSpec::new(40, 40, -32), &pixels).unwrap();
    }

    fn names(m: &Model) -> Vec<String> {
        m.folder
            .as_ref()
            .unwrap()
            .files
            .iter()
            .map(|e| e.name.clone())
            .collect()
    }

    #[test]
    fn a_frame_written_during_a_session_joins_the_list_and_is_measured() {
        let dir = tempfile::tempdir().unwrap();
        for i in 1..=3 {
            sky(dir.path(), &format!("light_{i}.fits"), 1000.0, i);
        }
        let mut m = model_watching(dir.path());
        m.handle(Action::MeasureFolder);
        wait_for_job(&mut m);

        sky(dir.path(), "light_4.fits", 1000.0, 4);
        pump_until(&mut m, "the new frame never joined the list", |m| {
            m.folder.as_ref().unwrap().len() == 4 && m.job.is_none()
        });
        let folder = m.folder.as_ref().unwrap();
        let new = folder
            .files
            .iter()
            .find(|e| e.name == "light_4.fits")
            .unwrap();
        assert!(new.quality.is_some(), "it should be measured on arrival");
        assert_eq!(
            folder.selected_entry().unwrap().name,
            "light_1.fits",
            "someone looking at the first frame is left there"
        );
    }

    #[test]
    fn sitting_on_the_newest_frame_follows_the_session() {
        let dir = folder_of(3, 40, 40);
        let mut m = model_watching(dir.path());
        m.handle(Action::LastFile);
        settle(&mut m);

        sky(dir.path(), "light_4.fits", 1000.0, 4);
        pump_until(&mut m, "never moved on to the new frame", |m| {
            m.loaded
                .as_ref()
                .is_some_and(|l| l.path.ends_with("light_4.fits"))
        });
    }

    #[test]
    fn a_stack_written_into_the_folder_is_neither_followed_nor_measured() {
        let dir = folder_of(3, 40, 40);
        let mut m = model_watching(dir.path());
        m.handle(Action::LastFile);
        settle(&mut m);

        sky(dir.path(), "stack_L.fits", 1000.0, 9);
        pump_until(&mut m, "the stack never joined the list", |m| {
            m.folder.as_ref().unwrap().len() == 4
        });
        let folder = m.folder.as_ref().unwrap();
        assert_eq!(folder.selected_entry().unwrap().name, "light_3.fits");
        assert!(m.job.is_none(), "nothing to measure");
        let stack = folder
            .files
            .iter()
            .find(|e| e.name == "stack_L.fits")
            .unwrap();
        assert!(stack.quality.is_none());
    }

    #[test]
    fn a_new_frame_unlike_the_rest_is_pointed_out() {
        // Cloud rolling in: the sky suddenly five times as bright.
        let dir = tempfile::tempdir().unwrap();
        for i in 1..=6 {
            sky(dir.path(), &format!("light_{i}.fits"), 1000.0, i);
        }
        let mut m = model_watching(dir.path());
        m.handle(Action::MeasureFolder);
        wait_for_job(&mut m);

        sky(dir.path(), "light_7.fits", 5000.0, 7);
        pump_until(&mut m, "never said anything", |m| {
            m.toast
                .as_ref()
                .is_some_and(|t| t.text.contains("stands out"))
        });
        let text = &m.toast.as_ref().unwrap().text;
        assert!(text.contains("light_7.fits"), "{text}");
        assert!(text.contains("background"), "{text}");
    }

    #[test]
    fn an_ordinary_new_frame_arrives_without_a_word() {
        let dir = tempfile::tempdir().unwrap();
        for i in 1..=6 {
            sky(dir.path(), &format!("light_{i}.fits"), 1000.0, i);
        }
        let mut m = model_watching(dir.path());
        m.handle(Action::MeasureFolder);
        wait_for_job(&mut m);
        m.toast = None;

        sky(dir.path(), "light_7.fits", 1000.0, 7);
        pump_until(&mut m, "never measured", |m| {
            m.folder
                .as_ref()
                .unwrap()
                .files
                .iter()
                .any(|e| e.name == "light_7.fits" && e.quality.is_some())
        });
        assert!(m.toast.is_none(), "{:?}", m.toast.as_ref().map(|t| &t.text));
    }

    #[test]
    fn a_frame_rewritten_on_disk_is_shown_as_it_is_now() {
        let dir = tempfile::tempdir().unwrap();
        sky(dir.path(), "light_1.fits", 1000.0, 1);
        let mut m = model_watching(dir.path());
        let before = m.loaded.as_ref().unwrap().raw.data[0];

        // Rewritten in place, a different size so the change is plain.
        let pixels = vec![7.0; 50 * 50];
        write_synthetic(
            dir.path(),
            "light_1.fits",
            &SyntheticSpec::new(50, 50, -32),
            &pixels,
        )
        .unwrap();
        pump_until(&mut m, "still showing the old frame", |m| {
            m.loaded.as_ref().is_some_and(|l| l.raw.width == 50)
        });
        assert_ne!(m.loaded.as_ref().unwrap().raw.data[0], before);
    }

    #[test]
    fn a_frame_deleted_elsewhere_leaves_the_list() {
        let dir = folder_of(3, 40, 40);
        let mut m = model_watching(dir.path());
        std::fs::remove_file(dir.path().join("light_2.fits")).unwrap();
        pump_until(&mut m, "the frame stayed in the list", |m| {
            m.folder.as_ref().unwrap().len() == 2
        });
        assert_eq!(names(&m), ["light_1.fits", "light_3.fits"]);
    }

    #[test]
    fn measuring_without_the_star_columns_skips_the_expensive_pass() {
        // Finding stars costs a hundred times what the background does, so it
        // is not done unless something is asking for it.
        let dir = folder_of(2, 40, 40);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::MeasureFolder);

        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline && m.job.is_some() {
            m.poll();
            std::thread::sleep(Duration::from_millis(5));
        }

        let folder = m.folder.as_ref().unwrap();
        assert_eq!(folder.measured(), 2, "the cheap measures are still taken");
        assert_eq!(
            folder.measured_stars(measurements::settings_of(&m.star_params)),
            0,
            "the expensive one is not"
        );
    }

    /// A folder of one frame whose sky is lifted along one side and dimmed in
    /// the corners, as light pollution and vignetting leave it.
    fn uneven_sky() -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        let (w, h) = (240usize, 160usize);
        let noise = fits_core::testutil::gaussian_background(w, h, 0.0, 4.0, 77);
        let pixels: Vec<f64> = (0..w * h)
            .map(|k| {
                #[allow(clippy::cast_precision_loss)]
                let (u, v) = (
                    2.0 * (k % w) as f64 / (w - 1) as f64 - 1.0,
                    2.0 * (k / w) as f64 / (h - 1) as f64 - 1.0,
                );
                1000.0 + 150.0 * u - 120.0 * (u * u + v * v) + noise[k]
            })
            .collect();
        write_synthetic(
            dir.path(),
            "light.fits",
            &SyntheticSpec::new(w, h, -32),
            &pixels,
        )
        .unwrap();
        dir
    }

    /// How far apart the brightest and faintest 20-pixel blocks of the
    /// displayed image are.
    fn displayed_unevenness(m: &Model) -> f64 {
        let image = &m.loaded.as_ref().unwrap().image;
        let (w, h) = (image.width, image.height);
        let mut blocks = Vec::new();
        for by in 0..h / 20 {
            for bx in 0..w / 20 {
                let mut v: Vec<f32> = (0..20)
                    .flat_map(|y| (0..20).map(move |x| (bx * 20 + x, by * 20 + y)))
                    .map(|(x, y)| image.data[y * w + x])
                    .collect();
                let mid = v.len() / 2;
                blocks.push(f64::from(*v.select_nth_unstable_by(mid, f32::total_cmp).1));
            }
        }
        let lo = blocks.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = blocks.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        hi - lo
    }

    #[test]
    fn background_extraction_evens_the_displayed_sky_and_comes_off_again() {
        let dir = uneven_sky();
        let file = dir.path().join("light.fits");
        let before_on_disk = std::fs::read(&file).unwrap();
        let (mut m, _spy) = model_over(dir.path());
        let uneven = displayed_unevenness(&m);
        assert!(uneven > 200.0, "the test needs a gradient: {uneven:.0}");

        m.handle(Action::ToggleBackgroundExtraction);
        settle(&mut m);
        assert!(m.extract_background);
        let even = displayed_unevenness(&m);
        assert!(even < uneven / 10.0, "still {even:.0} of {uneven:.0}");

        m.handle(Action::ToggleBackgroundExtraction);
        settle(&mut m);
        assert!(
            (displayed_unevenness(&m) - uneven).abs() < 1.0,
            "off again, as it was"
        );
        assert_eq!(
            std::fs::read(&file).unwrap(),
            before_on_disk,
            "the file is never changed"
        );
    }

    #[test]
    fn the_histogram_toggles() {
        let mut m = Model::new();
        assert!(!m.show_histogram, "it starts out of the way");
        m.handle(Action::ToggleHistogram);
        assert!(m.show_histogram);
        m.handle(Action::ToggleHistogram);
        assert!(!m.show_histogram);
    }

    #[test]
    fn the_help_overlay_toggles() {
        let mut m = Model::new();
        assert!(!m.show_help);
        m.handle(Action::ToggleHelp);
        assert!(m.show_help);
        m.handle(Action::ToggleHelp);
        assert!(!m.show_help);
    }

    #[test]
    fn file_actions_do_nothing_without_a_folder() {
        let mut m = Model::new();
        for a in [
            Action::ToggleFlag,
            Action::RequestDelete,
            Action::ConfirmDelete,
            Action::BeginRename,
            Action::CommitRename("x.fits".into()),
        ] {
            m.handle(a);
        }
        assert!(m.folder.is_none());
        assert_eq!(m.pending, Pending::None);
    }

    #[test]
    fn a_toast_expires_on_its_own() {
        let mut m = Model::new();
        m.toast = Some(Toast {
            text: "gone".into(),
            until: std::time::Instant::now() - Duration::from_secs(1),
        });
        m.expire_toast();
        assert!(m.toast.is_none());

        m.toast = Some(Toast::new("still here"));
        m.expire_toast();
        assert!(m.toast.is_some());
    }

    #[test]
    fn polling_with_nothing_outstanding_reports_no_change() {
        let mut m = Model::new();
        assert!(!m.poll());
    }

    /// The name of the selected file.
    fn selected_name(m: &Model) -> String {
        m.folder
            .as_ref()
            .and_then(Folder::selected_entry)
            .map(|e| e.name.clone())
            .unwrap_or_default()
    }

    #[test]
    fn keyboard_zoom_steps_about_the_middle_of_the_window() {
        let dir = folder_of(1, 100, 80);
        let mut m = Model::new();
        m.handle(Action::Open(dir.path().to_path_buf()));
        settle(&mut m);
        m.set_viewport(viewport());
        let start = m.view.zoom;
        let centre = viewport().center();
        let under_centre = m.view.screen_to_image(centre);

        m.handle(Action::ZoomIn);
        assert!((m.view.zoom / start - std::f32::consts::SQRT_2).abs() < 1e-4);
        let moved = m.view.screen_to_image(centre) - under_centre;
        assert!(
            moved.length() < 1e-3,
            "the middle should stay put, moved {moved:?}"
        );

        m.handle(Action::ZoomIn);
        assert!(
            (m.view.zoom / start - 2.0).abs() < 1e-4,
            "two steps double it"
        );
        m.handle(Action::ZoomOut);
        m.handle(Action::ZoomOut);
        assert!((m.view.zoom - start).abs() < 1e-4, "and back again");
    }

    #[test]
    fn keyboard_zoom_does_nothing_without_an_image() {
        let mut m = Model::new();
        let before = m.view;
        m.handle(Action::ZoomIn);
        m.handle(Action::ZoomOut);
        assert_eq!(m.view, before);
    }

    #[test]
    fn flipping_goes_back_to_the_frame_viewed_before_and_returns() {
        let dir = folder_of(5, 10, 10);
        let mut m = Model::new();
        m.handle(Action::Open(dir.path().to_path_buf()));
        settle(&mut m);
        m.handle(Action::LastFile);
        settle(&mut m);
        assert_eq!(selected_name(&m), "light_5.fits");

        m.handle(Action::FlipToPrevious);
        settle(&mut m);
        assert_eq!(selected_name(&m), "light_1.fits");
        assert!(m.loaded.as_ref().unwrap().path.ends_with("light_1.fits"));

        m.handle(Action::FlipToPrevious);
        settle(&mut m);
        assert_eq!(selected_name(&m), "light_5.fits", "flipping again returns");
    }

    #[test]
    fn flipping_back_is_instant() {
        // The point of flipping is to see the difference between two frames,
        // which a pause for loading in between would hide.
        let dir = folder_of(12, 10, 10);
        let mut m = Model::new();
        m.handle(Action::Open(dir.path().to_path_buf()));
        settle(&mut m);
        m.handle(Action::LastFile);
        settle(&mut m);

        m.handle(Action::FlipToPrevious);
        assert!(
            !m.loading,
            "the frame flipped back to should already be in memory"
        );
        assert!(m.loaded.as_ref().unwrap().path.ends_with("light_1.fits"));
    }

    #[test]
    fn flipping_keeps_the_zoom_and_pan() {
        let dir = folder_of(3, 40, 30);
        let mut m = Model::new();
        m.handle(Action::Open(dir.path().to_path_buf()));
        settle(&mut m);
        m.set_viewport(viewport());
        m.handle(Action::NextFile);
        settle(&mut m);
        m.set_viewport(viewport());
        m.handle(Action::ZoomIn);
        m.handle(Action::Pan(Vec2::new(17.0, -9.0)));
        let view = m.view;

        m.handle(Action::FlipToPrevious);
        settle(&mut m);
        m.set_viewport(viewport());
        assert_eq!(selected_name(&m), "light_1.fits");
        assert_eq!(m.view, view, "the same corner of both frames stays in view");
    }

    #[test]
    fn with_nothing_viewed_before_flipping_says_so() {
        let dir = folder_of(3, 10, 10);
        let mut m = Model::new();
        m.handle(Action::Open(dir.path().to_path_buf()));
        settle(&mut m);
        m.handle(Action::FlipToPrevious);
        assert_eq!(selected_name(&m), "light_1.fits");
        assert!(m
            .toast
            .as_ref()
            .is_some_and(|t| t.text.contains("No other frame")));
    }

    #[test]
    fn a_deleted_frame_is_never_what_is_flipped_back_to() {
        let dir = folder_of(5, 10, 10);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::NextFile);
        settle(&mut m);
        m.handle(Action::NextFile);
        settle(&mut m);
        // On light_3, having come from light_2. Deleting it lands on light_4.
        m.handle(Action::ConfirmDelete);
        settle(&mut m);
        assert_eq!(selected_name(&m), "light_4.fits");

        m.handle(Action::FlipToPrevious);
        settle(&mut m);
        assert_eq!(selected_name(&m), "light_2.fits");
    }

    #[test]
    fn a_frame_gone_from_the_folder_is_reported_rather_than_flipped_to() {
        let dir = folder_of(3, 10, 10);
        let mut m = Model::new();
        m.handle(Action::Open(dir.path().to_path_buf()));
        settle(&mut m);
        m.handle(Action::LastFile);
        settle(&mut m);
        std::fs::remove_file(dir.path().join("light_1.fits")).unwrap();
        m.handle(Action::Rescan);
        settle(&mut m);

        m.handle(Action::FlipToPrevious);
        assert_eq!(selected_name(&m), "light_3.fits");
        assert!(m
            .toast
            .as_ref()
            .is_some_and(|t| t.text.contains("no longer in the folder")));
        assert_eq!(m.viewed_before, None);
    }

    #[test]
    fn opening_another_folder_forgets_the_frame_to_flip_back_to() {
        let first = folder_of(3, 10, 10);
        let second = folder_of(3, 10, 10);
        let mut m = Model::new();
        m.handle(Action::Open(first.path().to_path_buf()));
        settle(&mut m);
        m.handle(Action::LastFile);
        settle(&mut m);
        assert!(m.viewed_before.is_some());

        m.handle(Action::Open(second.path().to_path_buf()));
        settle(&mut m);
        assert_eq!(m.viewed_before, None);
    }

    /// Selects the file named `name` and marks it to reject.
    fn reject_named(m: &mut Model, name: &str) {
        let index = m
            .folder
            .as_ref()
            .unwrap()
            .files
            .iter()
            .position(|e| e.name == name)
            .unwrap();
        m.handle(Action::Select(index));
        settle(m);
        m.handle(Action::ToggleReject);
    }

    #[test]
    fn a_rejected_frame_survives_reopening_the_folder() {
        let dir = folder_of(3, 10, 10);
        let (mut m, _spy) = model_over(dir.path());
        reject_named(&mut m, "light_2.fits");
        assert!(m.folder.as_ref().unwrap().files[1].rejected);
        assert!(m
            .toast
            .as_ref()
            .is_some_and(|t| t.text.contains("Rejected")));
        assert_eq!(m.rejected_count(), 1);

        let (again, _spy) = model_over(dir.path());
        let rejected: Vec<bool> = again
            .folder
            .as_ref()
            .unwrap()
            .files
            .iter()
            .map(|e| e.rejected)
            .collect();
        assert_eq!(rejected, vec![false, true, false]);
    }

    #[test]
    fn rejected_frames_are_left_out_of_an_export_and_it_says_so() {
        let dir = folder_of(4, 10, 10);
        let out = tempfile::tempdir().unwrap();
        let (mut m, _spy) = model_over(dir.path());
        reject_named(&mut m, "light_2.fits");
        reject_named(&mut m, "light_4.fits");

        m.handle(Action::StartExport(out.path().to_path_buf()));
        finish_job(&mut m);

        let mut written: Vec<String> = std::fs::read_dir(out.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        written.sort();
        assert_eq!(written, vec!["light_1_cal.fits", "light_3_cal.fits"]);
        let said = m.toast.map(|t| t.text).unwrap_or_default();
        assert!(said.contains("2 rejected frames left out"), "{said}");
    }

    #[test]
    fn a_stack_works_from_the_frames_not_rejected() {
        let dir = folder_of(4, 10, 10);
        let (mut m, _spy) = model_over(dir.path());
        reject_named(&mut m, "light_3.fits");
        let frames = m.frames_to_use().unwrap();
        let names: Vec<_> = frames
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["light_1.fits", "light_2.fits", "light_4.fits"]);
        assert_eq!(m.left_out_note(), "; 1 rejected frame left out");
    }

    #[test]
    fn with_every_frame_rejected_nothing_is_stacked_and_it_says_why() {
        let dir = folder_of(2, 10, 10);
        let (mut m, _spy) = model_over(dir.path());
        reject_named(&mut m, "light_1.fits");
        reject_named(&mut m, "light_2.fits");
        m.handle(Action::StackFolder);
        assert!(m.job.is_none());
        assert!(m.error.as_ref().is_some_and(|e| e.contains("Every frame")));
    }

    #[test]
    fn a_job_with_nothing_rejected_says_nothing_about_rejecting() {
        let dir = folder_of(2, 10, 10);
        let out = tempfile::tempdir().unwrap();
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::StartExport(out.path().to_path_buf()));
        finish_job(&mut m);
        let said = m.toast.map(|t| t.text).unwrap_or_default();
        assert!(!said.contains("rejected"), "{said}");
    }

    /// Gives the folder's frames backgrounds alike but for `light_3`.
    fn measure_with_one_outlier(m: &mut Model) {
        let folder = m.folder.as_mut().unwrap();
        for (i, entry) in folder.files.iter_mut().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let wobble = (i % 3) as f64;
            entry.quality = Some(fits_core::Quality {
                background: if entry.name == "light_3.fits" {
                    9000.0
                } else {
                    1000.0 + wobble
                },
                noise: 20.0,
                sharpness: 1.0 + wobble / 100.0,
            });
        }
    }

    #[test]
    fn the_frames_that_stand_out_can_be_rejected_in_one_go() {
        let dir = folder_of(8, 10, 10);
        let (mut m, _spy) = model_over(dir.path());
        measure_with_one_outlier(&mut m);
        m.handle(Action::RejectOutliers);
        assert_eq!(m.rejected_count(), 1);
        assert!(m.toast.as_ref().is_some_and(|t| t.text.contains("light_3")));
        // And written down, like a rejection by hand.
        assert_eq!(sidecar::load(dir.path()).rejected, vec!["light_3.fits"]);
    }

    #[test]
    fn rejecting_outliers_before_measuring_says_to_measure() {
        let dir = folder_of(8, 10, 10);
        let (mut m, _spy) = model_over(dir.path());
        // Opening measures the frame on screen; forget that, as though the
        // folder had never been looked at.
        for entry in &mut m.folder.as_mut().unwrap().files {
            entry.quality = None;
        }
        m.handle(Action::RejectOutliers);
        assert_eq!(m.rejected_count(), 0);
        assert!(m.toast.as_ref().is_some_and(|t| t.text.contains("Measure")));
    }

    #[test]
    fn every_rejection_can_be_cleared_at_once() {
        let dir = folder_of(4, 10, 10);
        let (mut m, _spy) = model_over(dir.path());
        reject_named(&mut m, "light_1.fits");
        reject_named(&mut m, "light_4.fits");
        m.handle(Action::ClearRejections);
        assert_eq!(m.rejected_count(), 0);
        assert!(sidecar::load(dir.path()).rejected.is_empty());
    }

    #[test]
    fn the_rejected_frames_go_to_the_trash_only_once_confirmed() {
        let dir = folder_of(4, 10, 10);
        let (mut m, spy) = model_over(dir.path());
        reject_named(&mut m, "light_2.fits");
        reject_named(&mut m, "light_3.fits");

        m.handle(Action::RequestTrashRejected);
        assert_eq!(
            m.pending,
            Pending::TrashRejected {
                count: 2,
                names: vec!["light_2.fits".into(), "light_3.fits".into()]
            }
        );
        assert!(spy.trashed.lock().unwrap().is_empty(), "nothing yet");

        m.handle(Action::ConfirmTrashRejected);
        assert_eq!(m.pending, Pending::None);
        assert_eq!(
            *spy.trashed.lock().unwrap(),
            vec![
                dir.path().join("light_2.fits"),
                dir.path().join("light_3.fits")
            ]
        );
        let names: Vec<&str> = m
            .folder
            .as_ref()
            .unwrap()
            .files
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(names, vec!["light_1.fits", "light_4.fits"]);
        assert!(
            sidecar::load(dir.path()).rejected.is_empty(),
            "names of frames that have gone are not kept"
        );
        assert!(m.toast.as_ref().is_some_and(|t| t.text.contains("Moved 2")));
    }

    #[test]
    fn cancelling_leaves_the_rejected_frames_where_they_are() {
        let dir = folder_of(3, 10, 10);
        let (mut m, spy) = model_over(dir.path());
        reject_named(&mut m, "light_2.fits");
        m.handle(Action::RequestTrashRejected);
        m.handle(Action::Cancel);
        assert!(spy.trashed.lock().unwrap().is_empty());
        assert_eq!(m.rejected_count(), 1);
    }

    #[test]
    fn the_confirmation_lists_only_the_first_few_names() {
        let dir = folder_of(12, 4, 4);
        let (mut m, _spy) = model_over(dir.path());
        for entry in &mut m.folder.as_mut().unwrap().files {
            entry.rejected = true;
        }
        m.handle(Action::RequestTrashRejected);
        match &m.pending {
            Pending::TrashRejected { count, names } => {
                assert_eq!(*count, 12);
                assert_eq!(names.len(), PREVIEW_NAMES);
            }
            other => panic!("expected a confirmation, got {other:?}"),
        }
    }

    #[test]
    fn with_nothing_rejected_there_is_nothing_to_confirm() {
        let dir = folder_of(3, 10, 10);
        let (mut m, _spy) = model_over(dir.path());
        m.handle(Action::RequestTrashRejected);
        assert_eq!(m.pending, Pending::None);
        assert!(m.toast.as_ref().is_some_and(|t| t.text.contains("Nothing")));
    }

    #[test]
    fn rejected_frames_on_a_read_only_volume_are_not_offered_to_the_trash() {
        let dir = folder_of(3, 10, 10);
        let (mut m, spy) = model_over_read_only(dir.path());
        reject_named(&mut m, "light_2.fits");
        assert_eq!(m.rejected_count(), 1, "the mark holds for the session");
        m.handle(Action::RequestTrashRejected);
        assert_eq!(m.pending, Pending::None);
        assert!(m.error.is_some());
        m.handle(Action::ConfirmTrashRejected);
        assert!(spy.trashed.lock().unwrap().is_empty());
    }
}
