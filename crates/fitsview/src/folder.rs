//! The list of files being browsed, and the selection within it.
//!
//! Plain data with no I/O beyond the single scan, so every rule about how
//! selection moves is testable directly.

use std::path::{Path, PathBuf};

use fits_core::{is_fits_path, Quality};

use crate::measurements::{self, Stamp};
use crate::natsort;
use crate::sidecar;

/// One file in the browsed folder.
#[derive(Debug, Clone, PartialEq)]
pub struct FileEntry {
    /// Full path on disk.
    pub path: PathBuf,
    /// File name, used for display and sorting.
    pub name: String,
    /// Size in bytes, shown in the list.
    pub size: u64,
    /// Size and age on disk when listed, which says whether measurements
    /// remembered from an earlier visit still describe it.
    pub stamp: Option<Stamp>,
    /// Marked to keep. Phase 4 gives this meaning; the column exists now so the
    /// list layout does not change later.
    pub flagged: bool,
    /// Marked to leave out: of stacks and exports, and of the folder
    /// altogether when the rejected frames are moved to the trash.
    ///
    /// Never set together with `flagged`. The file itself is untouched until
    /// the user asks for the rejected frames to go.
    pub rejected: bool,
    /// What its stars look like, once the folder has been measured.
    ///
    /// Separate from `quality` because it costs a hundred times as much to
    /// find out: the sky background falls out of the samples the stretch
    /// already takes, while this means searching the frame.
    pub stars: Option<StarMeasure>,
    /// What the frame looks like, once it has been measured.
    ///
    /// `None` until the file has been opened or the folder measured, since
    /// measuring means reading the file.
    pub quality: Option<Quality>,
}

/// What the file list is ordered by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortKey {
    /// Natural name order, which is capture order for most cameras.
    #[default]
    Name,
    /// Sky background: cloud, moonlight and dawn raise it.
    Background,
    /// Structure relative to noise: blur and cloud reduce it.
    Sharpness,
    /// How wide the stars are: the measure of focus, seeing and tracking.
    Width,
    /// How round the stars are, which falls when the mount slips.
    Roundness,
}

impl SortKey {
    /// Every ordering, for offering a choice.
    pub const ALL: [SortKey; 5] = [
        SortKey::Name,
        SortKey::Background,
        SortKey::Sharpness,
        SortKey::Width,
        SortKey::Roundness,
    ];

    /// What to call it in the interface.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            SortKey::Name => "Name",
            SortKey::Background => "Background",
            SortKey::Sharpness => "Sharpness",
            SortKey::Width => "Width",
            SortKey::Roundness => "Roundness",
        }
    }

    /// The measured value this key orders by.
    #[must_use]
    pub fn value_of(self, entry: &FileEntry) -> Option<f64> {
        match self {
            SortKey::Name => None,
            SortKey::Background => Some(entry.quality?.background),
            SortKey::Sharpness => Some(entry.quality?.sharpness),
            // In arcseconds where the optics are known, so that a folder shot
            // through two telescopes still sorts sensibly.
            SortKey::Width => {
                let stars = entry.stars?;
                stars.fwhm_arcsec.or(stars.fwhm)
            }
            SortKey::Roundness => entry.stars?.roundness,
        }
    }

    /// Whether this measure needs the stars to have been found.
    ///
    /// Those cost a hundred times what the others do, so the interface says
    /// when a folder has not been measured for them yet.
    #[must_use]
    pub const fn needs_stars(self) -> bool {
        matches!(self, SortKey::Width | SortKey::Roundness)
    }
}

/// What a frame's stars say about it, kept with the file in the list.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StarMeasure {
    /// Median full width at half maximum, in pixels.
    pub fwhm: Option<f64>,
    /// The same in arcseconds, when the header said what the optics were.
    ///
    /// Worked out where the header is to hand rather than in the interface,
    /// which has only the frame on screen and not the rest of the folder.
    pub fwhm_arcsec: Option<f64>,
    /// Median roundness: one for circles, falling as stars trail.
    pub roundness: Option<f64>,
    /// How many stars were found.
    pub count: usize,
    /// The detection settings they were found with, from
    /// [`measurements::settings_of`], so that figures found at another
    /// threshold are known not to be these.
    pub settings: u64,
}

/// The range of a measure that counts as ordinary for a folder.
///
/// Anything outside it is worth a second look. Derived from the median and the
/// median absolute deviation rather than the mean and standard deviation, so
/// that a handful of ruined frames do not widen the range enough to hide
/// themselves.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UsualRange {
    /// Below this is unusual.
    pub low: f64,
    /// Above this is unusual.
    pub high: f64,
}

/// How many deviations from the median count as unusual.
const OUTLIER_DEVIATIONS: f64 = 3.0;

/// A folder of FITS files and the current position within it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Folder {
    /// The folder that was scanned.
    pub dir: PathBuf,
    /// Matching files, in natural name order.
    pub files: Vec<FileEntry>,
    /// Index into `files`, or `None` when the folder is empty.
    pub selected: Option<usize>,
}

/// How many levels of subfolder are searched below the one that was opened.
///
/// Captures are filed as target, then date, then filter and frame, so opening a
/// target has to reach two levels down to find anything. Deeper than that and
/// opening an archive root would gather every frame ever shot.
pub const MAX_DEPTH: usize = 2;

/// Scans a folder for FITS files, and its subfolders to [`MAX_DEPTH`].
///
/// Hidden files and folders are skipped, as is anything without a FITS
/// extension. Entries that cannot be read are skipped rather than failing the
/// whole scan, so one bad file — or one subfolder there is no permission to
/// read — does not make the folder unopenable.
///
/// A file below the folder is named by its path relative to it, so that two
/// nights each holding `light_0001.fits` are told apart in the list, in the
/// keep flags, and when renaming.
///
/// # Errors
///
/// Returns the underlying error if the folder itself cannot be listed. A
/// subfolder that cannot be listed is passed over.
pub fn scan_folder(dir: &Path) -> std::io::Result<Folder> {
    let mut files = list_files(dir)?;

    // Keep and reject marks live beside the images, so they survive a restart
    // and travel with the folder if it is copied elsewhere.
    let flags = sidecar::load(dir);
    for entry in &mut files {
        entry.flagged = flags.is_flagged(&entry.name);
        entry.rejected = !entry.flagged && flags.is_rejected(&entry.name);
    }

    let selected = if files.is_empty() { None } else { Some(0) };
    let mut folder = Folder {
        dir: dir.to_path_buf(),
        files,
        selected,
    };
    // What was measured last time, so a night measured once is not read again
    // every time it is opened.
    measurements::recall(&mut folder);
    Ok(folder)
}

/// Lists the FITS files in a folder and its subfolders, in natural name order,
/// without reading anything beside them.
///
/// What [`scan_folder`] starts from, and what watching a folder compares
/// against what it already has.
///
/// # Errors
///
/// As [`scan_folder`].
pub fn list_files(dir: &Path) -> std::io::Result<Vec<FileEntry>> {
    let mut files = Vec::new();
    collect(dir, dir, 0, &mut files)?;
    files.sort_by(|a, b| natsort::natural_cmp(&a.name, &b.name));
    Ok(files)
}

/// What merging a fresh listing into a folder found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    /// Files that were not there before.
    pub added: Vec<PathBuf>,
    /// Files still there whose size or modification time is different.
    pub changed: Vec<PathBuf>,
    /// Files that have gone.
    pub removed: Vec<PathBuf>,
}

impl Changes {
    /// Whether nothing at all changed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.changed.is_empty() && self.removed.is_empty()
    }
}

/// Adds the FITS files in `dir` to `out`, descending while there is depth left.
fn collect(root: &Path, dir: &Path, depth: usize, out: &mut Vec<FileEntry>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();

        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        // Hidden entries include our own sidecar, so this must come first.
        if name.starts_with('.') {
            continue;
        }

        // A symbolic link reports itself as neither file nor directory here,
        // which is what stops a link pointing back up the tree from being
        // followed round for ever.
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if depth < MAX_DEPTH {
                // One unreadable subfolder must not lose the rest of the scan.
                if let Err(e) = collect(root, &path, depth + 1, out) {
                    log::debug!("skipping {}: {e}", path.display());
                }
            }
            continue;
        }
        // A folder named `something.fits` is handled above; anything else that
        // is not a plain file is not ours to open.
        if !kind.is_file() || !is_fits_path(&path) {
            continue;
        }

        let metadata = entry.metadata().ok();
        out.push(FileEntry {
            name: relative_name(root, &path),
            path,
            size: metadata.as_ref().map_or(0, std::fs::Metadata::len),
            stamp: metadata.as_ref().and_then(Stamp::of),
            flagged: false,
            rejected: false,
            quality: None,
            stars: None,
        });
    }
    Ok(())
}

/// A file's name relative to the folder that was opened.
///
/// Always with forward slashes, whatever the platform, because it is written
/// into the keep flags beside the images: a folder copied from Windows to a Mac
/// has to keep its marks.
fn relative_name(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path);
    let parts: Vec<String> = relative
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    parts.join("/")
}

impl FileEntry {
    /// The file's own name, without the subfolder it sits in.
    ///
    /// What a rename edits, and what to show when the folder is already
    /// obvious from elsewhere.
    #[must_use]
    pub fn file_name(&self) -> &str {
        self.name.rsplit('/').next().unwrap_or(&self.name)
    }

    /// The subfolder the file sits in, relative to the folder that was opened,
    /// or empty when it sits directly in it.
    #[must_use]
    pub fn subfolder(&self) -> &str {
        match self.name.rfind('/') {
            Some(cut) => &self.name[..cut],
            None => "",
        }
    }

    /// The name this file would have if its own name became `file_name`.
    #[must_use]
    pub fn renamed_to(&self, file_name: &str) -> String {
        let folder = self.subfolder();
        if folder.is_empty() {
            file_name.to_string()
        } else {
            format!("{folder}/{file_name}")
        }
    }
}

impl Folder {
    /// Re-sorts the file list into natural name order.
    ///
    /// Needed after a rename, since the new name may belong elsewhere.
    pub fn sort(&mut self) {
        self.files
            .sort_by(|a, b| natsort::natural_cmp(&a.name, &b.name));
    }

    /// Re-orders the list by a measure, keeping the selection on the same file.
    ///
    /// Files not yet measured sort last, in name order among themselves, since
    /// an unmeasured frame is not evidence of anything and should not displace
    /// one that has been looked at.
    pub fn sort_by(&mut self, key: SortKey) {
        let selected = self.selected_path().map(Path::to_path_buf);

        match key {
            SortKey::Name => self.sort(),
            _ => self.files.sort_by(|a, b| {
                match (key.value_of(a), key.value_of(b)) {
                    (Some(x), Some(y)) => x
                        .partial_cmp(&y)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        // Ties, and they happen, fall back to the name so the
                        // order is stable rather than arbitrary.
                        .then_with(|| natsort::natural_cmp(&a.name, &b.name)),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => natsort::natural_cmp(&a.name, &b.name),
                }
            }),
        }

        if let Some(path) = selected {
            self.select_path(&path);
        }
    }

    /// Records a measurement against the file at `path`.
    ///
    /// Returns whether the file was found, since a folder can be rescanned
    /// while a measurement job is still running.
    /// Records what a frame's stars look like.
    pub fn set_stars(&mut self, path: &Path, stars: StarMeasure) -> bool {
        if let Some(entry) = self.files.iter_mut().find(|e| e.path == path) {
            entry.stars = Some(stars);
            true
        } else {
            false
        }
    }

    pub fn set_quality(&mut self, path: &Path, quality: Quality) -> bool {
        if let Some(entry) = self.files.iter_mut().find(|e| e.path == path) {
            entry.quality = Some(quality);
            true
        } else {
            false
        }
    }

    /// How many files have had their stars found with the settings `settings`,
    /// from [`measurements::settings_of`].
    ///
    /// Figures found under other settings are still shown, since they are
    /// better than nothing, but they are not counted as done.
    #[must_use]
    pub fn measured_stars(&self, settings: u64) -> usize {
        self.files
            .iter()
            .filter(|e| e.stars.is_some_and(|s| s.settings == settings))
            .count()
    }

    /// How many files have been measured.
    #[must_use]
    pub fn measured(&self) -> usize {
        self.files.iter().filter(|e| e.quality.is_some()).count()
    }

    /// The range of a measure that counts as ordinary for this folder.
    ///
    /// `None` until enough files have been measured for a comparison to mean
    /// anything: with two or three frames, every one of them is an outlier.
    #[must_use]
    pub fn usual_range(&self, key: SortKey) -> Option<UsualRange> {
        let mut values: Vec<f64> = self
            .files
            .iter()
            .filter_map(|e| key.value_of(e))
            .filter(|v| v.is_finite())
            .collect();
        if values.len() < 5 {
            return None;
        }

        let middle = values.len() / 2;
        values.select_nth_unstable_by(middle, |a, b| {
            a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)
        });
        let median = values[middle];

        let mut deviations: Vec<f64> = values.iter().map(|v| (v - median).abs()).collect();
        deviations.select_nth_unstable_by(middle, |a, b| {
            a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)
        });
        // The same scaling the stretch uses, turning a median deviation into a
        // standard-deviation equivalent.
        let spread = deviations[middle] * 1.482_602_218_505_602;
        if spread <= 0.0 {
            return None;
        }

        Some(UsualRange {
            low: median - OUTLIER_DEVIATIONS * spread,
            high: median + OUTLIER_DEVIATIONS * spread,
        })
    }

    /// Whether a file stands out from the rest of the folder by this measure.
    ///
    /// Advisory only. **Nothing is ever deleted or flagged because of it**; the
    /// tool points, the user decides.
    #[must_use]
    pub fn is_unusual(&self, entry: &FileEntry, key: SortKey, range: Option<UsualRange>) -> bool {
        let (Some(value), Some(range)) = (key.value_of(entry), range) else {
            return false;
        };
        value < range.low || value > range.high
    }

    /// The measures by which `entry` stands out from the rest of the folder,
    /// in the order [`SortKey::ALL`] lists them; empty when it does not.
    ///
    /// Advisory, like [`Folder::is_unusual`]: it is the user who acts on it.
    #[must_use]
    pub fn unusual_measures(&self, entry: &FileEntry) -> Vec<SortKey> {
        self.unusual_ranges()
            .into_iter()
            .filter(|(key, range)| self.is_unusual(entry, *key, *range))
            .map(|(key, _)| key)
            .collect()
    }

    /// Every file that stands out by any measure, as indices into the list.
    #[must_use]
    pub fn standing_out(&self) -> Vec<usize> {
        let ranges = self.unusual_ranges();
        self.files
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                ranges
                    .iter()
                    .any(|(key, range)| self.is_unusual(e, *key, *range))
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// The usual range of every measure, worked out once.
    fn unusual_ranges(&self) -> Vec<(SortKey, Option<UsualRange>)> {
        SortKey::ALL
            .into_iter()
            .filter(|&k| k != SortKey::Name)
            .map(|k| (k, self.usual_range(k)))
            .collect()
    }

    /// Number of files.
    #[must_use]
    pub fn len(&self) -> usize {
        self.files.len()
    }

    /// Whether the folder holds no FITS files.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// The selected entry, if any.
    #[must_use]
    pub fn selected_entry(&self) -> Option<&FileEntry> {
        self.selected.and_then(|i| self.files.get(i))
    }

    /// The selected file's path, if any.
    #[must_use]
    pub fn selected_path(&self) -> Option<&Path> {
        self.selected_entry().map(|e| e.path.as_path())
    }

    /// Selects an index, ignoring one that is out of range.
    pub fn select(&mut self, index: usize) {
        if index < self.files.len() {
            self.selected = Some(index);
        }
    }

    /// Selects the file at `path`, if the folder contains it.
    ///
    /// Returns whether it was found. Used when opening a single file, which
    /// also loads its folder so the arrow keys work immediately.
    pub fn select_path(&mut self, path: &Path) -> bool {
        if let Some(i) = self.files.iter().position(|e| e.path == path) {
            self.selected = Some(i);
            true
        } else {
            false
        }
    }

    /// Moves to the next file. Stops at the end rather than wrapping, so that
    /// holding the key down does not silently start a second pass.
    pub fn select_next(&mut self) {
        if let Some(i) = self.selected {
            if i + 1 < self.files.len() {
                self.selected = Some(i + 1);
            }
        }
    }

    /// Moves to the previous file. Stops at the start.
    pub fn select_previous(&mut self) {
        if let Some(i) = self.selected {
            if i > 0 {
                self.selected = Some(i - 1);
            }
        }
    }

    /// Selects the first file.
    pub fn select_first(&mut self) {
        if !self.files.is_empty() {
            self.selected = Some(0);
        }
    }

    /// Selects the last file.
    pub fn select_last(&mut self) {
        if !self.files.is_empty() {
            self.selected = Some(self.files.len() - 1);
        }
    }

    /// The paths worth having in memory around the current selection, in the
    /// order they should be fetched: the selected file first, then the next,
    /// then the previous.
    ///
    /// Forward comes before backward because culling runs forwards, so the next
    /// file is far more likely to be wanted than the previous one.
    #[must_use]
    pub fn prefetch_paths(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let Some(i) = self.selected else {
            return out;
        };
        for index in [Some(i), i.checked_add(1), i.checked_sub(1)] {
            if let Some(entry) = index.and_then(|n| self.files.get(n)) {
                if !out.contains(&entry.path) {
                    out.push(entry.path.clone());
                }
            }
        }
        out
    }

    /// A `3 / 142` style position label for the toolbar.
    #[must_use]
    pub fn position_label(&self) -> String {
        match self.selected {
            Some(i) => format!("{} / {}", i + 1, self.files.len()),
            None => format!("0 / {}", self.files.len()),
        }
    }

    /// Replaces the file list with a fresh scan, keeping the selection on the
    /// same file where possible.
    ///
    /// If the selected file has gone, the selection stays at the same position
    /// in the list, which is what a user expects after deleting a file.
    ///
    /// # Errors
    ///
    /// Returns the underlying error if the folder cannot be listed.
    pub fn rescan(&mut self) -> std::io::Result<Changes> {
        let listing = list_files(&self.dir)?;
        Ok(self.merge(listing))
    }

    /// Brings the list in line with a fresh listing of the folder.
    ///
    /// A file whose size and modification time are unchanged keeps everything
    /// known about it — its flag, its measurements — since it is the same file.
    /// One that has changed keeps its flag, which is the user's, and loses its
    /// measurements, which described what it used to be. A new file takes its
    /// flag from the folder's keep list and its measurements from those
    /// remembered beside it, as on opening.
    ///
    /// The list comes back in name order, and the caller re-applies any other.
    /// The selection stays on the same file where it can, and at the same
    /// position where the file has gone, which is what a user expects after
    /// deleting one.
    pub fn merge(&mut self, listing: Vec<FileEntry>) -> Changes {
        let previous = self.selected_path().map(Path::to_path_buf);
        let index = self.selected.unwrap_or(0);

        let mut known: std::collections::HashMap<PathBuf, FileEntry> =
            self.files.drain(..).map(|e| (e.path.clone(), e)).collect();
        let mut changes = Changes::default();
        let mut flags: Option<sidecar::Sidecar> = None;

        for fresh in listing {
            let entry = match known.remove(&fresh.path) {
                Some(old) if old.stamp == fresh.stamp => old,
                Some(old) => {
                    changes.changed.push(fresh.path.clone());
                    FileEntry {
                        flagged: old.flagged,
                        rejected: old.rejected,
                        ..fresh
                    }
                }
                None => {
                    changes.added.push(fresh.path.clone());
                    let flags = flags.get_or_insert_with(|| sidecar::load(&self.dir));
                    let flagged = flags.is_flagged(&fresh.name);
                    FileEntry {
                        flagged,
                        rejected: !flagged && flags.is_rejected(&fresh.name),
                        ..fresh
                    }
                }
            };
            self.files.push(entry);
        }
        changes.removed = known.into_keys().collect();
        changes.removed.sort();

        if !(changes.added.is_empty() && changes.changed.is_empty()) {
            measurements::recall(self);
        }

        self.selected = if self.files.is_empty() {
            None
        } else if let Some(p) = previous {
            self.files
                .iter()
                .position(|e| e.path == p)
                .or(Some(index.min(self.files.len() - 1)))
        } else {
            Some(0)
        };
        changes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fits_core::testutil::{write_synthetic, SyntheticSpec};
    use fits_core::Quality;
    use tempfile::TempDir;

    /// Creates a folder holding the named FITS files plus some decoys.
    fn folder_with(names: &[&str]) -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        let spec = SyntheticSpec::new(2, 2, 16);
        for n in names {
            write_synthetic(dir.path(), n, &spec, &[1.0, 2.0, 3.0, 4.0]).unwrap();
        }
        dir
    }

    #[test]
    fn only_fits_files_are_listed() {
        let dir = folder_with(&["a.fits", "b.fit", "c.fts"]);
        std::fs::write(dir.path().join("notes.txt"), b"text").unwrap();
        std::fs::write(dir.path().join("image.png"), b"png").unwrap();
        std::fs::write(dir.path().join("archive.fits.gz"), b"gz").unwrap();
        std::fs::write(dir.path().join("noextension"), b"x").unwrap();

        let f = scan_folder(dir.path()).unwrap();
        let names: Vec<&str> = f.files.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["a.fits", "b.fit", "c.fts"]);
    }

    #[test]
    fn extension_matching_ignores_case() {
        let dir = folder_with(&["UPPER.FITS", "Mixed.Fit"]);
        let f = scan_folder(dir.path()).unwrap();
        assert_eq!(f.len(), 2);
    }

    #[test]
    fn hidden_files_are_skipped() {
        let dir = folder_with(&["visible.fits"]);
        std::fs::write(dir.path().join(".hidden.fits"), b"x").unwrap();
        std::fs::write(dir.path().join(".fitsview.json"), b"{}").unwrap();

        let f = scan_folder(dir.path()).unwrap();
        let names: Vec<&str> = f.files.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["visible.fits"]);
    }

    #[test]
    fn a_directory_named_like_a_fits_file_is_not_listed() {
        let dir = folder_with(&["real.fits"]);
        std::fs::create_dir(dir.path().join("subfolder.fits")).unwrap();
        let f = scan_folder(dir.path()).unwrap();
        assert_eq!(f.len(), 1);
        assert_eq!(f.files[0].name, "real.fits");
    }

    /// Writes a small FITS file, creating the folder if it is not there.
    fn write_at(dir: &Path, relative: &str) {
        let path = dir.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let spec = SyntheticSpec::new(2, 2, 16);
        write_synthetic(
            path.parent().unwrap(),
            path.file_name().unwrap().to_str().unwrap(),
            &spec,
            &[1.0, 2.0, 3.0, 4.0],
        )
        .unwrap();
    }

    #[test]
    fn a_target_folder_finds_the_frames_filed_under_it_by_date_and_filter() {
        // The layout captures actually use: target, then date, then filter and
        // frame. Opening the target has to reach the frames.
        let dir = tempfile::tempdir().unwrap();
        write_at(dir.path(), "loose.fits");
        write_at(dir.path(), "2024-12-10/light_0001.fits");
        write_at(dir.path(), "2024-12-10/Ha/light_0002.fits");
        write_at(dir.path(), "2024-12-11/OIII/light_0003.fits");

        let f = scan_folder(dir.path()).unwrap();
        let names: Vec<&str> = f.files.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "2024-12-10/Ha/light_0002.fits",
                "2024-12-10/light_0001.fits",
                "2024-12-11/OIII/light_0003.fits",
                "loose.fits",
            ],
            "every frame, named by where it sits, grouped by folder"
        );
    }

    #[test]
    fn the_search_stops_two_folders_down() {
        // Deep enough for target, date and filter; not deep enough to gather an
        // entire archive when someone opens its root.
        let dir = tempfile::tempdir().unwrap();
        write_at(dir.path(), "one/two/within.fits");
        write_at(dir.path(), "one/two/three/too_deep.fits");

        let f = scan_folder(dir.path()).unwrap();
        let names: Vec<&str> = f.files.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["one/two/within.fits"]);
    }

    #[test]
    fn two_nights_may_hold_the_same_file_name() {
        // The reason a file is named by its path rather than by its own name:
        // capture software numbers from zero every night.
        let dir = tempfile::tempdir().unwrap();
        write_at(dir.path(), "2024-12-10/light_0001.fits");
        write_at(dir.path(), "2024-12-11/light_0001.fits");

        let f = scan_folder(dir.path()).unwrap();
        assert_eq!(f.len(), 2, "neither night may hide the other");
        assert_eq!(f.files[0].file_name(), f.files[1].file_name());
        assert_ne!(f.files[0].name, f.files[1].name);
        assert_eq!(f.files[0].subfolder(), "2024-12-10");
    }

    #[test]
    fn a_hidden_subfolder_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        write_at(dir.path(), "kept.fits");
        write_at(dir.path(), ".Trashes/deleted.fits");

        let f = scan_folder(dir.path()).unwrap();
        let names: Vec<&str> = f.files.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["kept.fits"]);
    }

    #[test]
    fn a_keep_flag_on_a_nested_file_survives_reopening() {
        let dir = tempfile::tempdir().unwrap();
        write_at(dir.path(), "2024-12-10/light_0001.fits");
        write_at(dir.path(), "2024-12-11/light_0001.fits");

        let mut f = scan_folder(dir.path()).unwrap();
        f.selected = Some(1);
        f.files[1].flagged = true;
        let mut sidecar = sidecar::load(dir.path());
        sidecar.set_flagged(vec![f.files[1].name.clone()]);
        sidecar::save(dir.path(), &sidecar).unwrap();

        let again = scan_folder(dir.path()).unwrap();
        assert!(
            !again.files[0].flagged,
            "the wrong night must not be marked"
        );
        assert!(again.files[1].flagged, "and the right one must be");
    }

    #[test]
    fn reject_marks_are_read_back_on_opening() {
        let dir = folder_with(&["a.fits", "b.fits", "c.fits"]);
        let mut saved = sidecar::Sidecar::default();
        saved.set_rejected(vec!["b.fits".into()]);
        sidecar::save(dir.path(), &saved).unwrap();

        let f = scan_folder(dir.path()).unwrap();
        let rejected: Vec<bool> = f.files.iter().map(|e| e.rejected).collect();
        assert_eq!(rejected, vec![false, true, false]);
    }

    #[test]
    fn a_file_both_kept_and_rejected_on_disk_is_kept() {
        // This version never writes both, but a sidecar edited by hand or
        // merged from two copies could. Keeping is the safe reading: a frame
        // wrongly kept costs a moment, one wrongly thrown away costs a frame.
        let dir = folder_with(&["a.fits"]);
        let mut saved = sidecar::Sidecar::default();
        saved.set_flagged(vec!["a.fits".into()]);
        saved.set_rejected(vec!["a.fits".into()]);
        sidecar::save(dir.path(), &saved).unwrap();

        let f = scan_folder(dir.path()).unwrap();
        assert!(f.files[0].flagged);
        assert!(!f.files[0].rejected);
    }

    #[test]
    fn a_rejected_file_stays_rejected_through_a_rescan() {
        let dir = folder_with(&["a.fits", "b.fits"]);
        let mut f = scan_folder(dir.path()).unwrap();
        f.files[1].rejected = true;
        // b is rewritten, and c arrives already rejected on disk.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let spec = SyntheticSpec::new(3, 3, 16);
        write_synthetic(dir.path(), "b.fits", &spec, &[1.0; 9]).unwrap();
        write_synthetic(dir.path(), "c.fits", &spec, &[1.0; 9]).unwrap();
        let mut saved = sidecar::Sidecar::default();
        saved.set_rejected(vec!["c.fits".into()]);
        sidecar::save(dir.path(), &saved).unwrap();

        f.rescan().unwrap();
        let by = |name: &str| f.files.iter().find(|e| e.name == name).unwrap();
        assert!(!by("a.fits").rejected);
        assert!(by("b.fits").rejected, "the mark is the user's, and stays");
        assert!(by("c.fits").rejected);
    }

    #[test]
    fn the_measures_a_frame_stands_out_by_are_named() {
        let mut f = fake(10);
        for (i, entry) in f.files.iter_mut().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let wobble = (i % 3) as f64;
            entry.quality = Some(Quality {
                background: if i == 4 { 9000.0 } else { 1000.0 + wobble },
                noise: 20.0,
                sharpness: if i == 6 { 0.1 } else { 1.0 + wobble / 100.0 },
            });
        }
        assert_eq!(f.unusual_measures(&f.files[4]), vec![SortKey::Background]);
        assert_eq!(f.unusual_measures(&f.files[6]), vec![SortKey::Sharpness]);
        assert!(f.unusual_measures(&f.files[0]).is_empty());
        assert_eq!(f.standing_out(), vec![4, 6]);
    }

    #[test]
    fn files_are_listed_in_natural_order() {
        let dir = folder_with(&[
            "light_10.fits",
            "light_2.fits",
            "Light_1.fits",
            "dark_1.fits",
        ]);
        let f = scan_folder(dir.path()).unwrap();
        let names: Vec<&str> = f.files.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "dark_1.fits",
                "Light_1.fits",
                "light_2.fits",
                "light_10.fits"
            ]
        );
    }

    #[test]
    fn sizes_are_recorded() {
        let dir = folder_with(&["a.fits"]);
        let f = scan_folder(dir.path()).unwrap();
        assert!(f.files[0].size > 0);
    }

    #[test]
    fn an_empty_folder_has_no_selection() {
        let dir = tempfile::tempdir().unwrap();
        let f = scan_folder(dir.path()).unwrap();
        assert!(f.is_empty());
        assert_eq!(f.selected, None);
        assert!(f.selected_entry().is_none());
        assert_eq!(f.position_label(), "0 / 0");
        assert!(f.prefetch_paths().is_empty());
    }

    #[test]
    fn merging_keeps_what_is_known_about_files_that_have_not_changed() {
        let dir = folder_with(&["a.fits", "b.fits", "c.fits"]);
        let mut f = scan_folder(dir.path()).unwrap();
        let q = Quality {
            background: 5.0,
            noise: 1.0,
            sharpness: 2.0,
        };
        for entry in &mut f.files {
            entry.quality = Some(q);
            entry.flagged = true;
        }
        f.selected = Some(1);

        // b is rewritten, c removed, d added and already flagged on disk.
        let spec = SyntheticSpec::new(3, 3, 16);
        write_synthetic(dir.path(), "b.fits", &spec, &[9.0; 9]).unwrap();
        std::fs::remove_file(dir.path().join("c.fits")).unwrap();
        write_synthetic(dir.path(), "d.fits", &spec, &[1.0; 9]).unwrap();
        let mut keep = sidecar::load(dir.path());
        keep.set_flagged(vec!["d.fits".into()]);
        sidecar::save(dir.path(), &keep).unwrap();

        let changes = f.merge(list_files(dir.path()).unwrap());
        let path = |n: &str| dir.path().join(n);
        assert_eq!(changes.added, [path("d.fits")]);
        assert_eq!(changes.changed, [path("b.fits")]);
        assert_eq!(changes.removed, [path("c.fits")]);

        let by = |n: &str| f.files.iter().find(|e| e.name == n).unwrap();
        assert_eq!(
            by("a.fits").quality,
            Some(q),
            "unchanged, so still measured"
        );
        assert!(by("a.fits").flagged);
        assert!(
            by("b.fits").quality.is_none(),
            "its figures were of the old file"
        );
        assert!(by("b.fits").flagged, "the flag is the user's, and stays");
        assert!(
            by("d.fits").flagged,
            "a new file takes its flag from the folder"
        );
        assert_eq!(f.selected_entry().unwrap().name, "b.fits");
    }

    #[test]
    fn merging_the_same_listing_changes_nothing() {
        let dir = folder_with(&["a.fits", "b.fits"]);
        let mut f = scan_folder(dir.path()).unwrap();
        let before = f.clone();
        assert!(f.merge(list_files(dir.path()).unwrap()).is_empty());
        assert_eq!(f, before);
    }

    #[test]
    fn a_frame_measured_before_brings_its_figures_when_it_reappears() {
        // Moved out of the folder and back, or a drive unplugged and
        // replugged: the remembered figures still describe it.
        let dir = folder_with(&["a.fits"]);
        let mut f = scan_folder(dir.path()).unwrap();
        let q = Quality {
            background: 5.0,
            noise: 1.0,
            sharpness: 2.0,
        };
        f.files[0].quality = Some(q);
        measurements::remember(&f);

        let mut empty = Folder {
            dir: dir.path().to_path_buf(),
            ..Folder::default()
        };
        let changes = empty.merge(list_files(dir.path()).unwrap());
        assert_eq!(changes.added.len(), 1);
        assert_eq!(empty.files[0].quality, Some(q));
    }

    #[test]
    fn a_missing_folder_is_an_error_not_a_panic() {
        assert!(scan_folder(Path::new("/definitely/not/here")).is_err());
    }

    #[test]
    fn the_first_file_is_selected_after_a_scan() {
        let dir = folder_with(&["b.fits", "a.fits"]);
        let f = scan_folder(dir.path()).unwrap();
        assert_eq!(f.selected, Some(0));
        assert_eq!(f.selected_entry().unwrap().name, "a.fits");
    }

    /// A folder model built without touching the filesystem.
    fn fake(n: usize) -> Folder {
        Folder {
            dir: PathBuf::from("/tmp/x"),
            files: (0..n)
                .map(|i| FileEntry {
                    path: PathBuf::from(format!("/tmp/x/f{i}.fits")),
                    name: format!("f{i}.fits"),
                    size: 100,
                    stamp: None,
                    flagged: false,
                    rejected: false,
                    quality: None,
                    stars: None,
                })
                .collect(),
            selected: if n == 0 { None } else { Some(0) },
        }
    }

    #[test]
    fn selection_stops_at_the_ends_rather_than_wrapping() {
        let mut f = fake(3);
        f.select_previous();
        assert_eq!(f.selected, Some(0), "must not wrap to the end");

        f.select_last();
        assert_eq!(f.selected, Some(2));
        f.select_next();
        assert_eq!(f.selected, Some(2), "must not wrap to the start");
    }

    #[test]
    fn selection_moves_through_the_list() {
        let mut f = fake(4);
        f.select_next();
        f.select_next();
        assert_eq!(f.selected, Some(2));
        f.select_previous();
        assert_eq!(f.selected, Some(1));
        f.select_first();
        assert_eq!(f.selected, Some(0));
        f.select_last();
        assert_eq!(f.selected, Some(3));
    }

    #[test]
    fn selecting_an_out_of_range_index_is_ignored() {
        let mut f = fake(3);
        f.select(99);
        assert_eq!(f.selected, Some(0));
        f.select(2);
        assert_eq!(f.selected, Some(2));
    }

    #[test]
    fn selecting_by_path_finds_the_file() {
        let mut f = fake(3);
        assert!(f.select_path(Path::new("/tmp/x/f2.fits")));
        assert_eq!(f.selected, Some(2));
        assert!(!f.select_path(Path::new("/tmp/x/absent.fits")));
        assert_eq!(
            f.selected,
            Some(2),
            "a failed lookup must not move selection"
        );
    }

    #[test]
    fn moving_in_an_empty_folder_does_nothing() {
        let mut f = fake(0);
        f.select_next();
        f.select_previous();
        f.select_first();
        f.select_last();
        assert_eq!(f.selected, None);
    }

    #[test]
    fn the_position_label_counts_from_one() {
        let mut f = fake(142);
        f.select(2);
        assert_eq!(f.position_label(), "3 / 142");
        f.select_first();
        assert_eq!(f.position_label(), "1 / 142");
        f.select_last();
        assert_eq!(f.position_label(), "142 / 142");
    }

    #[test]
    fn prefetch_asks_for_the_selection_then_forwards_then_backwards() {
        let mut f = fake(5);
        f.select(2);
        let paths: Vec<String> = f
            .prefetch_paths()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(paths, vec!["f2.fits", "f3.fits", "f1.fits"]);
    }

    #[test]
    fn prefetch_at_the_ends_asks_only_for_what_exists() {
        let mut f = fake(3);
        f.select_first();
        assert_eq!(f.prefetch_paths().len(), 2, "no previous file at the start");
        f.select_last();
        assert_eq!(f.prefetch_paths().len(), 2, "no next file at the end");

        let mut single = fake(1);
        single.select_first();
        assert_eq!(single.prefetch_paths().len(), 1);
    }

    /// A folder with measurements attached, built without touching the disk.
    fn measured(values: &[(f64, f64)]) -> Folder {
        let mut folder = fake(values.len());
        for (entry, (background, sharpness)) in folder.files.iter_mut().zip(values) {
            entry.quality = Some(Quality {
                background: *background,
                noise: 10.0,
                sharpness: *sharpness,
            });
        }
        folder
    }

    #[test]
    fn sorting_by_a_measure_orders_the_list_by_it() {
        let mut f = measured(&[(3000.0, 1.1), (1000.0, 2.5), (2000.0, 0.4)]);

        f.sort_by(SortKey::Background);
        let backgrounds: Vec<f64> = f
            .files
            .iter()
            .filter_map(|e| SortKey::Background.value_of(e))
            .collect();
        assert_eq!(backgrounds, vec![1000.0, 2000.0, 3000.0]);

        f.sort_by(SortKey::Sharpness);
        let sharpness: Vec<f64> = f
            .files
            .iter()
            .filter_map(|e| SortKey::Sharpness.value_of(e))
            .collect();
        assert_eq!(sharpness, vec![0.4, 1.1, 2.5]);
    }

    #[test]
    fn sorting_by_name_still_works_after_sorting_by_a_measure() {
        let mut f = measured(&[(3000.0, 1.0), (1000.0, 2.0), (2000.0, 3.0)]);
        f.sort_by(SortKey::Background);
        f.sort_by(SortKey::Name);
        let names: Vec<&str> = f.files.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["f0.fits", "f1.fits", "f2.fits"]);
    }

    #[test]
    fn sorting_keeps_the_selection_on_the_same_file() {
        let mut f = measured(&[(3000.0, 1.0), (1000.0, 2.0), (2000.0, 3.0)]);
        f.select(0);
        let before = f.selected_entry().unwrap().name.clone();

        f.sort_by(SortKey::Background);
        assert_eq!(
            f.selected_entry().unwrap().name,
            before,
            "the selection should follow the file, not the position"
        );
        assert_eq!(f.selected, Some(2), "which has moved to the end");
    }

    #[test]
    fn unmeasured_files_sort_last_rather_than_first() {
        // An unmeasured frame is not evidence of anything and must not displace
        // one that has been looked at.
        let mut f = measured(&[(3000.0, 1.0), (1000.0, 2.0), (2000.0, 3.0)]);
        f.files[1].quality = None;

        f.sort_by(SortKey::Background);
        assert!(f.files[0].quality.is_some());
        assert!(f.files[1].quality.is_some());
        assert!(f.files[2].quality.is_none(), "the unmeasured one goes last");
    }

    #[test]
    fn ties_fall_back_to_the_name_so_the_order_is_stable() {
        let mut f = measured(&[(1000.0, 1.0), (1000.0, 1.0), (1000.0, 1.0)]);
        f.sort_by(SortKey::Background);
        let names: Vec<&str> = f.files.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["f0.fits", "f1.fits", "f2.fits"]);
    }

    #[test]
    fn a_frame_unlike_the_rest_of_the_folder_is_marked() {
        // Nine ordinary frames and one taken through cloud.
        let mut values: Vec<(f64, f64)> = (0..9).map(|i| (1000.0 + f64::from(i), 2.0)).collect();
        values.push((9000.0, 2.0));
        let f = measured(&values);

        let range = f.usual_range(SortKey::Background);
        assert!(range.is_some(), "ten frames is enough to compare");
        assert!(
            f.is_unusual(&f.files[9], SortKey::Background, range),
            "the cloudy frame should stand out"
        );
        for ordinary in &f.files[..9] {
            assert!(
                !f.is_unusual(ordinary, SortKey::Background, range),
                "{} should not be marked",
                ordinary.name
            );
        }
    }

    #[test]
    fn a_folder_too_small_to_compare_marks_nothing() {
        // With three frames every one of them is an outlier, which is useless.
        let f = measured(&[(1000.0, 1.0), (5000.0, 2.0), (9000.0, 3.0)]);
        assert_eq!(f.usual_range(SortKey::Background), None);
        assert!(!f.is_unusual(&f.files[1], SortKey::Background, None));
    }

    #[test]
    fn a_folder_of_identical_frames_marks_nothing() {
        // No spread means no basis for calling anything unusual.
        let f = measured(&[(1000.0, 1.0); 8]);
        assert_eq!(f.usual_range(SortKey::Background), None);
    }

    #[test]
    fn marking_a_frame_never_changes_it() {
        // The tool points; the user decides. Nothing is deleted or flagged.
        let mut values: Vec<(f64, f64)> = (0..9).map(|i| (1000.0 + f64::from(i), 2.0)).collect();
        values.push((9000.0, 2.0));
        let f = measured(&values);
        let range = f.usual_range(SortKey::Background);

        for entry in &f.files {
            let _ = f.is_unusual(entry, SortKey::Background, range);
        }
        assert_eq!(f.len(), 10, "no file was removed");
        assert!(
            f.files.iter().all(|e| !e.flagged),
            "no file was flagged either"
        );
    }

    #[test]
    fn a_measurement_can_be_recorded_against_a_file() {
        let mut f = fake(3);
        assert_eq!(f.measured(), 0);
        let q = Quality {
            background: 500.0,
            noise: 5.0,
            sharpness: 1.2,
        };
        assert!(f.set_quality(Path::new("/tmp/x/f1.fits"), q));
        assert_eq!(f.measured(), 1);
        assert_eq!(f.files[1].quality, Some(q));

        assert!(
            !f.set_quality(Path::new("/tmp/x/gone.fits"), q),
            "a file that has since disappeared is reported, not panicked over"
        );
    }

    #[test]
    fn rescan_keeps_the_selection_on_the_same_file() {
        let dir = folder_with(&["a.fits", "b.fits", "c.fits"]);
        let mut f = scan_folder(dir.path()).unwrap();
        f.select(2);
        assert_eq!(f.selected_entry().unwrap().name, "c.fits");

        // A new file sorts before the selection, shifting its index.
        let spec = SyntheticSpec::new(2, 2, 16);
        write_synthetic(dir.path(), "aa.fits", &spec, &[1.0, 2.0, 3.0, 4.0]).unwrap();

        f.rescan().unwrap();
        assert_eq!(f.len(), 4);
        assert_eq!(
            f.selected_entry().unwrap().name,
            "c.fits",
            "selection should follow the file, not the index"
        );
    }

    #[test]
    fn rescan_after_the_selected_file_disappears_keeps_the_position() {
        let dir = folder_with(&["a.fits", "b.fits", "c.fits"]);
        let mut f = scan_folder(dir.path()).unwrap();
        f.select(1);

        std::fs::remove_file(dir.path().join("b.fits")).unwrap();
        f.rescan().unwrap();

        assert_eq!(f.len(), 2);
        assert_eq!(
            f.selected_entry().unwrap().name,
            "c.fits",
            "should land on whatever took the deleted file's place"
        );
    }

    #[test]
    fn rescan_of_a_folder_emptied_completely_clears_the_selection() {
        let dir = folder_with(&["only.fits"]);
        let mut f = scan_folder(dir.path()).unwrap();
        std::fs::remove_file(dir.path().join("only.fits")).unwrap();
        f.rescan().unwrap();
        assert!(f.is_empty());
        assert_eq!(f.selected, None);
    }

    #[test]
    fn rescan_picks_up_new_files() {
        let dir = folder_with(&["a.fits"]);
        let mut f = scan_folder(dir.path()).unwrap();
        assert_eq!(f.len(), 1);

        let spec = SyntheticSpec::new(2, 2, 16);
        write_synthetic(dir.path(), "b.fits", &spec, &[1.0, 2.0, 3.0, 4.0]).unwrap();
        f.rescan().unwrap();
        assert_eq!(f.len(), 2);
    }
}
