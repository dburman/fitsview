//! Deleting, renaming, flagging and rejecting files.
//!
//! This is the only module that changes the user's files, so it is written to
//! be tested exhaustively without ever touching a real trash can. Every
//! filesystem effect goes through [`FileOps`]; tests substitute a recording
//! implementation, and only [`RealFileOps`] talks to the operating system.
//!
//! Deleting always means moving to the operating system's trash. There is no
//! code path in this application that permanently removes a file.

use std::path::Path;

use crate::folder::Folder;
use crate::sidecar::{self, Sidecar};

/// The filesystem effects this module needs.
///
/// Existing behind a trait is not architecture for its own sake: it is what
/// lets the delete tests run in continuous integration without filling a
/// build agent's trash, and what lets failure paths be tested at all.
pub trait FileOps: std::fmt::Debug {
    /// Moves a file to the operating system's trash. Never a permanent delete.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be moved, for example on read-only
    /// media or where no trash is available.
    fn trash(&self, path: &Path) -> Result<(), String>;

    /// Renames a file within its folder.
    ///
    /// # Errors
    ///
    /// Returns an error if the rename fails.
    fn rename(&self, from: &Path, to: &Path) -> Result<(), String>;

    /// Whether a path already exists.
    fn exists(&self, path: &Path) -> bool;

    /// Whether files in this folder can be changed at all.
    ///
    /// Nothing short of trying tells the truth here. A read-only *mount* — an
    /// NTFS drive on macOS, a disk image, a network share exported read-only —
    /// leaves the folder's own permission bits saying it is writable, so
    /// asking the metadata gives the wrong answer. This writes a hidden file
    /// and removes it again.
    fn writable(&self, dir: &Path) -> bool;
}

/// What to tell the user when a folder cannot be written to.
///
/// Worth its own function because the underlying error is actively
/// misleading: macOS reports a read-only volume as the volume having no
/// trash, which sounds like a preference rather than a mounted-read-only
/// disk.
#[must_use]
pub fn read_only_message(dir: &Path) -> String {
    let where_ = dir.display();
    if cfg!(target_os = "macos") {
        format!(
            "{where_} is on a read-only volume, so files there cannot be deleted, \
             renamed, or flagged. A drive formatted for Windows (NTFS) does this: \
             macOS can read it but not write to it. Copy the folder to this Mac, \
             or reformat the drive as exFAT, which both systems can write."
        )
    } else {
        format!(
            "{where_} is on a read-only volume, so files there cannot be deleted, \
             renamed, or flagged."
        )
    }
}

/// The real filesystem.
#[derive(Debug, Clone, Copy, Default)]
pub struct RealFileOps;

/// Moves a path to the operating system's trash.
///
/// On macOS the trash crate defaults to driving Finder through AppleScript.
/// That approach needs automation permission, and when it does not have it the
/// call blocks for two minutes before failing with an Apple Event timeout,
/// which would freeze the window. `NSFileManager` does the same job through a
/// direct API call: no extra permission, no Finder dependency, and fast.
///
/// The trade-off is that files trashed this way may not offer "Put Back" in
/// Finder. That costs nothing here, because programmatic restore is unavailable
/// on macOS regardless, which is why [`undo_supported`] reports false there.
#[cfg(target_os = "macos")]
fn move_to_trash(path: &Path) -> Result<(), String> {
    use trash::macos::{DeleteMethod, TrashContextExtMacos};

    let mut context = trash::TrashContext::default();
    context.set_delete_method(DeleteMethod::NsFileManager);
    context.delete(path).map_err(|e| e.to_string())
}

/// Moves a path to the operating system's trash.
///
/// Windows and Freedesktop systems have a real trash API, so the crate's
/// default is already the right thing.
#[cfg(not(target_os = "macos"))]
fn move_to_trash(path: &Path) -> Result<(), String> {
    trash::delete(path).map_err(|e| e.to_string())
}

impl FileOps for RealFileOps {
    fn trash(&self, path: &Path) -> Result<(), String> {
        // This is deliberately the only deletion call in the whole crate, and
        // it moves the file rather than destroying it.
        move_to_trash(path)
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<(), String> {
        std::fs::rename(from, to).map_err(|e| e.to_string())
    }

    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn writable(&self, dir: &Path) -> bool {
        // The name carries the process id so two copies running at once cannot
        // delete each other's probe, and starts with a dot so that a crash
        // between creating and removing it leaves something the folder scan
        // ignores.
        let probe = dir.join(format!(".fitsview-write-probe-{}", std::process::id()));
        match std::fs::File::create(&probe) {
            Ok(_) => {
                let _ = std::fs::remove_file(&probe);
                true
            }
            Err(_) => false,
        }
    }
}

/// Whether this platform can restore files from the trash.
///
/// Available on Windows and on Freedesktop systems, not on macOS. The interface
/// hides the undo hint where it would not work rather than offering something
/// that silently fails.
#[must_use]
pub const fn undo_supported() -> bool {
    cfg!(any(
        target_os = "windows",
        all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        )
    ))
}

/// What an action did, for the status line and toasts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// A file was moved to the trash.
    Deleted {
        /// The file's name.
        name: String,
    },
    /// A file was renamed.
    Renamed {
        /// The name before.
        from: String,
        /// The name after.
        to: String,
    },
    /// A keep flag was turned on or off.
    Flagged {
        /// The file's name.
        name: String,
        /// Whether it is now flagged.
        flagged: bool,
    },
    /// A reject mark was put on or taken off.
    Rejected {
        /// The file's name.
        name: String,
        /// Whether it is now rejected.
        rejected: bool,
    },
    /// The request had no effect, such as renaming a file to its own name.
    NoChange,
}

/// Why a rename was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RenameError {
    /// The proposed name was blank.
    #[error("the name cannot be empty")]
    Empty,
    /// The proposed name contained a path separator.
    #[error("the name cannot contain a path separator")]
    HasSeparator,
    /// The proposed name was `.` or `..`.
    #[error("that name is reserved")]
    Reserved,
    /// A file of that name already exists in the folder.
    #[error("{0} already exists")]
    AlreadyExists(String),
}

/// Why an action could not be carried out.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ActionError {
    /// Nothing was selected.
    #[error("no file is selected")]
    NoSelection,
    /// The proposed name was not usable.
    #[error("{0}")]
    Rename(#[from] RenameError),
    /// The filesystem refused.
    #[error("{0}")]
    Failed(String),
}

/// Whether deleting the current selection should ask first.
///
/// A flagged file always asks, because flagging it is the user saying they mean
/// to keep it. `confirm_all` additionally asks for unflagged files, for people
/// who would rather be careful than fast.
#[must_use]
pub fn needs_delete_confirmation(folder: &Folder, confirm_all: bool) -> bool {
    match folder.selected_entry() {
        Some(entry) => confirm_all || entry.flagged,
        None => false,
    }
}

/// Moves the selected file to the trash and removes it from the list.
///
/// The selection moves to the file that took its place, which is the next file,
/// or the last file if the deleted one was at the end. That keeps a culling run
/// moving forwards without a keystroke.
///
/// This does not check flags: [`needs_delete_confirmation`] decides whether to
/// ask, and the interface asks before calling this.
///
/// # Errors
///
/// Returns [`ActionError::NoSelection`] with nothing selected, or
/// [`ActionError::Failed`] if the file could not be moved to the trash.
pub fn delete_selected(folder: &mut Folder, ops: &dyn FileOps) -> Result<Outcome, ActionError> {
    let index = folder.selected.ok_or(ActionError::NoSelection)?;
    let entry = folder
        .files
        .get(index)
        .ok_or(ActionError::NoSelection)?
        .clone();

    ops.trash(&entry.path).map_err(ActionError::Failed)?;

    folder.files.remove(index);
    folder.selected = if folder.files.is_empty() {
        None
    } else {
        Some(index.min(folder.files.len() - 1))
    };

    Ok(Outcome::Deleted { name: entry.name })
}

/// Checks a proposed new name and returns the name that would be used.
///
/// The extension is preserved when the user removes it, because renaming
/// `light_1.fits` to `m31` should not produce a file the viewer can no longer
/// open.
///
/// # Errors
///
/// See [`RenameError`].
pub fn validate_new_name(
    folder: &Folder,
    ops: &dyn FileOps,
    proposed: &str,
) -> Result<String, RenameError> {
    let Some(entry) = folder.selected_entry() else {
        return Err(RenameError::Empty);
    };

    let trimmed = proposed.trim();
    if trimmed.is_empty() {
        return Err(RenameError::Empty);
    }
    if trimmed.contains('/') || trimmed.contains('\\') {
        return Err(RenameError::HasSeparator);
    }
    if trimmed == "." || trimmed == ".." {
        return Err(RenameError::Reserved);
    }

    // Restore the original extension if the user dropped it.
    let original_ext = Path::new(entry.file_name())
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    let has_ext = Path::new(trimmed)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| !e.is_empty());
    let final_name = if has_ext || original_ext.is_empty() {
        trimmed.to_string()
    } else {
        format!("{trimmed}.{original_ext}")
    };

    if final_name == entry.file_name() {
        // Renaming a file to its own name is a no-op, not a clash.
        return Ok(final_name);
    }

    // Only the files beside it can clash: two nights may each hold a
    // `light_0001.fits` without either being in the other's way.
    let taken = entry.renamed_to(&final_name);
    let destination = entry
        .path
        .parent()
        .map_or_else(|| folder.dir.join(&final_name), |p| p.join(&final_name));

    // Compare case-insensitively as well, because Windows and macOS filesystems
    // usually are, and a rename that only changes case would clobber the file.
    let clashes = folder
        .files
        .iter()
        .any(|e| e.name.eq_ignore_ascii_case(&taken))
        || ops.exists(&destination);
    if clashes {
        return Err(RenameError::AlreadyExists(final_name));
    }

    Ok(final_name)
}

/// Renames the selected file.
///
/// The selection and the keep flag both follow the file. The list is re-sorted,
/// because the new name may belong elsewhere in the order.
///
/// # Errors
///
/// See [`ActionError`].
pub fn rename_selected(
    folder: &mut Folder,
    ops: &dyn FileOps,
    proposed: &str,
) -> Result<Outcome, ActionError> {
    if folder.selected_entry().is_none() {
        return Err(ActionError::NoSelection);
    }
    let final_name = validate_new_name(folder, ops, proposed)?;

    let index = folder.selected.ok_or(ActionError::NoSelection)?;
    let old_name = folder.files[index].name.clone();
    let old_file_name = folder.files[index].file_name().to_string();
    if final_name == old_file_name {
        return Ok(Outcome::NoChange);
    }

    let from = folder.files[index].path.clone();
    // Renaming moves nothing: the file stays in the folder it was found in,
    // which for a file below the opened one is not the opened one.
    let to = from
        .parent()
        .map_or_else(|| folder.dir.join(&final_name), |p| p.join(&final_name));
    ops.rename(&from, &to).map_err(ActionError::Failed)?;

    folder.files[index].name = folder.files[index].renamed_to(&final_name);
    folder.files[index].path = to;

    // The new name may sort elsewhere, so re-order and follow the file.
    let moved = folder.files[index].path.clone();
    folder.sort();
    folder.select_path(&moved);

    Ok(Outcome::Renamed {
        // Both as they appear in the list, so that a file in a subfolder does
        // not look as though it moved to the top of the tree.
        from: old_name,
        to: folder.files[folder.selected.unwrap_or(index)].name.clone(),
    })
}

/// Turns the selected file's keep flag on or off.
///
/// Keeping a frame takes off any mark to reject it: the two are opposite
/// answers to the same question, and the newer one is the answer.
///
/// Returns `None` when nothing is selected.
pub fn toggle_flag(folder: &mut Folder) -> Option<Outcome> {
    let index = folder.selected?;
    let entry = folder.files.get_mut(index)?;
    entry.flagged = !entry.flagged;
    if entry.flagged {
        entry.rejected = false;
    }
    Some(Outcome::Flagged {
        name: entry.name.clone(),
        flagged: entry.flagged,
    })
}

/// Puts a mark to reject on the selected file, or takes it off.
///
/// Rejecting a frame takes off any keep flag, as keeping one takes off a
/// rejection. Nothing happens to the file: it is left out of stacks and
/// exports, and goes only when the rejected frames are moved to the trash.
///
/// Returns `None` when nothing is selected.
pub fn toggle_reject(folder: &mut Folder) -> Option<Outcome> {
    let index = folder.selected?;
    let entry = folder.files.get_mut(index)?;
    entry.rejected = !entry.rejected;
    if entry.rejected {
        entry.flagged = false;
    }
    Some(Outcome::Rejected {
        name: entry.name.clone(),
        rejected: entry.rejected,
    })
}

/// Marks to reject every frame that stands out from the rest of the folder by
/// any measure, and returns their names.
///
/// A frame marked to keep is left alone: the user has already looked at it and
/// decided. So is one already rejected, which is not news.
pub fn reject_outliers(folder: &mut Folder) -> Vec<String> {
    let mut names = Vec::new();
    for index in folder.standing_out() {
        let entry = &mut folder.files[index];
        if entry.flagged || entry.rejected {
            continue;
        }
        entry.rejected = true;
        names.push(entry.name.clone());
    }
    names
}

/// Takes the mark off every rejected frame, and returns how many there were.
pub fn clear_rejections(folder: &mut Folder) -> usize {
    let mut cleared = 0;
    for entry in folder.files.iter_mut().filter(|e| e.rejected) {
        entry.rejected = false;
        cleared += 1;
    }
    cleared
}

/// What moving the rejected frames to the trash did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Trashed {
    /// The names of the frames moved.
    pub moved: Vec<String>,
    /// The names of those that could not be, each with the reason.
    pub failed: Vec<(String, String)>,
}

/// Moves every rejected frame to the trash and takes it out of the list.
///
/// One that cannot be moved stays in the list, still rejected, and is
/// reported; the rest go regardless. The selection stays on the same file
/// where it is still there, and otherwise on the first file after the one
/// that was selected, as a single delete leaves it.
pub fn trash_rejected(folder: &mut Folder, ops: &dyn FileOps) -> Trashed {
    let selected = folder.selected;
    let mut outcome = Trashed::default();
    let mut kept = Vec::with_capacity(folder.files.len());
    // Where the selection is now: its own new place if it is still listed,
    // otherwise the place of the first file kept after it.
    let mut landing = None;

    for (index, entry) in std::mem::take(&mut folder.files).into_iter().enumerate() {
        let goes = entry.rejected
            && match ops.trash(&entry.path) {
                Ok(()) => {
                    outcome.moved.push(entry.name.clone());
                    true
                }
                Err(reason) => {
                    outcome.failed.push((entry.name.clone(), reason));
                    false
                }
            };
        let at_or_after_selection = selected.is_some_and(|s| index >= s);
        if !goes {
            if landing.is_none() && at_or_after_selection {
                landing = Some(kept.len());
            }
            kept.push(entry);
        }
    }

    folder.files = kept;
    folder.selected = if folder.files.is_empty() {
        None
    } else {
        Some(landing.unwrap_or(folder.files.len() - 1))
    };
    outcome
}

/// Writes the folder's keep flags and reject marks to its sidecar, preserving
/// settings this version does not recognise.
///
/// # Errors
///
/// Returns the underlying error if the sidecar cannot be written, which happens
/// on read-only media.
pub fn save_flags(folder: &Folder) -> std::io::Result<()> {
    let mut existing: Sidecar = sidecar::load(&folder.dir);
    let names = |marked: fn(&crate::folder::FileEntry) -> bool| {
        folder
            .files
            .iter()
            .filter(|e| marked(e))
            .map(|e| e.name.clone())
            .collect()
    };
    existing.set_flagged(names(|e| e.flagged));
    existing.set_rejected(names(|e| e.rejected));
    sidecar::save(&folder.dir, &existing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folder::FileEntry;
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::path::PathBuf;

    /// A stand-in filesystem that records what it was asked to do.
    ///
    /// Tests use this so that deleting never reaches the real trash, and so
    /// that failures can be provoked on demand.
    #[derive(Debug, Default)]
    struct RecordingOps {
        trashed: RefCell<Vec<PathBuf>>,
        renamed: RefCell<Vec<(PathBuf, PathBuf)>>,
        existing: RefCell<HashSet<PathBuf>>,
        fail_trash: bool,
        fail_rename: bool,
        read_only: bool,
    }

    impl RecordingOps {
        fn with_existing(paths: &[&str]) -> Self {
            Self {
                existing: RefCell::new(paths.iter().map(PathBuf::from).collect()),
                ..Self::default()
            }
        }
        fn failing_trash() -> Self {
            Self {
                fail_trash: true,
                ..Self::default()
            }
        }
        fn failing_rename() -> Self {
            Self {
                fail_rename: true,
                ..Self::default()
            }
        }
    }

    impl FileOps for RecordingOps {
        fn trash(&self, path: &Path) -> Result<(), String> {
            if self.fail_trash {
                return Err("permission denied".into());
            }
            self.trashed.borrow_mut().push(path.to_path_buf());
            Ok(())
        }
        fn rename(&self, from: &Path, to: &Path) -> Result<(), String> {
            if self.fail_rename {
                return Err("disk full".into());
            }
            self.renamed
                .borrow_mut()
                .push((from.to_path_buf(), to.to_path_buf()));
            Ok(())
        }
        fn exists(&self, path: &Path) -> bool {
            self.existing.borrow().contains(path)
        }
        fn writable(&self, _dir: &Path) -> bool {
            !self.read_only
        }
    }

    /// A folder of numbered files, built without touching the filesystem.
    fn folder(names: &[&str]) -> Folder {
        Folder {
            dir: PathBuf::from("/session"),
            files: names
                .iter()
                .map(|n| FileEntry {
                    path: PathBuf::from("/session").join(n),
                    name: (*n).to_string(),
                    size: 100,
                    stamp: None,
                    flagged: false,
                    rejected: false,
                    quality: None,
                    stars: None,
                })
                .collect(),
            selected: if names.is_empty() { None } else { Some(0) },
        }
    }

    #[test]
    fn renaming_a_file_in_a_subfolder_leaves_it_there() {
        // The path is built from the file's own folder, not from the one that
        // was opened: joining the new name onto the opened folder would move
        // the frame out of its night.
        let mut f = folder(&["2024-12-10/light_0001.fits", "2024-12-11/other.fits"]);
        let ops = RecordingOps::default();

        let outcome = rename_selected(&mut f, &ops, "keeper").unwrap();

        assert_eq!(
            ops.renamed.borrow().as_slice(),
            &[(
                PathBuf::from("/session/2024-12-10/light_0001.fits"),
                PathBuf::from("/session/2024-12-10/keeper.fits"),
            )],
            "the file stays in the folder it was found in"
        );
        assert_eq!(f.files[0].name, "2024-12-10/keeper.fits");
        assert_eq!(f.files[0].subfolder(), "2024-12-10");
        assert_eq!(
            outcome,
            Outcome::Renamed {
                from: "2024-12-10/light_0001.fits".to_string(),
                to: "2024-12-10/keeper.fits".to_string(),
            }
        );
    }

    #[test]
    fn the_same_name_in_another_night_is_not_a_clash() {
        // Capture software numbers from zero every night, so identical names
        // in different folders are the normal case, not a collision.
        let mut f = folder(&["2024-12-10/light_0001.fits", "2024-12-11/keeper.fits"]);
        let ops = RecordingOps::default();

        assert!(
            rename_selected(&mut f, &ops, "keeper").is_ok(),
            "a name taken in another folder does not stand in the way"
        );
        assert_eq!(f.files[0].name, "2024-12-10/keeper.fits");
    }

    #[test]
    fn a_name_already_used_beside_it_is_still_a_clash() {
        let mut f = folder(&["2024-12-10/a.fits", "2024-12-10/taken.fits"]);
        let ops = RecordingOps::default();

        let result = validate_new_name(&f, &ops, "taken");
        assert!(
            matches!(result, Err(RenameError::AlreadyExists(_))),
            "got {result:?}"
        );
        assert!(ops.renamed.borrow().is_empty());
        f.selected = Some(0);
    }

    #[test]
    fn deleting_moves_to_the_trash_and_never_removes_permanently() {
        // The whole safety story of this module in one assertion.
        let mut f = folder(&["a.fits", "b.fits"]);
        let ops = RecordingOps::default();

        let outcome = delete_selected(&mut f, &ops).unwrap();
        assert_eq!(
            outcome,
            Outcome::Deleted {
                name: "a.fits".into()
            }
        );
        assert_eq!(
            *ops.trashed.borrow(),
            vec![PathBuf::from("/session/a.fits")],
            "the file must go to the trash"
        );
    }

    #[test]
    fn deleting_advances_the_selection_to_the_next_file() {
        let mut f = folder(&["a.fits", "b.fits", "c.fits"]);
        f.select(1);
        delete_selected(&mut f, &RecordingOps::default()).unwrap();

        assert_eq!(f.len(), 2);
        assert_eq!(
            f.selected_entry().unwrap().name,
            "c.fits",
            "selection should land on the file that took its place"
        );
    }

    #[test]
    fn deleting_the_last_file_falls_back_to_the_previous_one() {
        let mut f = folder(&["a.fits", "b.fits"]);
        f.select_last();
        delete_selected(&mut f, &RecordingOps::default()).unwrap();
        assert_eq!(f.selected_entry().unwrap().name, "a.fits");
    }

    #[test]
    fn deleting_the_only_file_leaves_an_empty_folder() {
        let mut f = folder(&["only.fits"]);
        delete_selected(&mut f, &RecordingOps::default()).unwrap();
        assert!(f.is_empty());
        assert_eq!(f.selected, None);
    }

    #[test]
    fn deleting_with_nothing_selected_is_refused() {
        let mut f = folder(&[]);
        assert_eq!(
            delete_selected(&mut f, &RecordingOps::default()),
            Err(ActionError::NoSelection)
        );
    }

    #[test]
    fn a_failed_delete_leaves_the_list_untouched() {
        // If the file is still on disk, it must still be in the list, or the
        // interface would be lying about what is in the folder.
        let mut f = folder(&["a.fits", "b.fits"]);
        let result = delete_selected(&mut f, &RecordingOps::failing_trash());

        assert!(matches!(result, Err(ActionError::Failed(_))));
        assert_eq!(f.len(), 2, "nothing should have been removed");
        assert_eq!(f.selected, Some(0));
    }

    #[test]
    fn an_unflagged_file_deletes_without_asking() {
        let f = folder(&["a.fits"]);
        assert!(!needs_delete_confirmation(&f, false));
    }

    #[test]
    fn a_flagged_file_always_asks_first() {
        let mut f = folder(&["a.fits"]);
        f.files[0].flagged = true;
        assert!(
            needs_delete_confirmation(&f, false),
            "a file marked to keep must not delete silently"
        );
        assert!(needs_delete_confirmation(&f, true));
    }

    #[test]
    fn confirm_every_delete_asks_for_unflagged_files_too() {
        let f = folder(&["a.fits"]);
        assert!(needs_delete_confirmation(&f, true));
    }

    #[test]
    fn nothing_selected_needs_no_confirmation() {
        assert!(!needs_delete_confirmation(&folder(&[]), true));
    }

    #[test]
    fn renaming_moves_the_file_and_updates_the_entry() {
        let mut f = folder(&["light_1.fits", "light_2.fits"]);
        let ops = RecordingOps::default();

        let outcome = rename_selected(&mut f, &ops, "m31_first.fits").unwrap();
        assert_eq!(
            outcome,
            Outcome::Renamed {
                from: "light_1.fits".into(),
                to: "m31_first.fits".into()
            }
        );
        assert_eq!(
            *ops.renamed.borrow(),
            vec![(
                PathBuf::from("/session/light_1.fits"),
                PathBuf::from("/session/m31_first.fits")
            )]
        );
        assert_eq!(f.selected_entry().unwrap().name, "m31_first.fits");
    }

    #[test]
    fn renaming_keeps_the_extension_when_the_user_drops_it() {
        let mut f = folder(&["light_1.fits"]);
        let outcome = rename_selected(&mut f, &RecordingOps::default(), "m31").unwrap();
        assert_eq!(
            outcome,
            Outcome::Renamed {
                from: "light_1.fits".into(),
                to: "m31.fits".into()
            }
        );
    }

    #[test]
    fn renaming_can_change_the_extension_deliberately() {
        let mut f = folder(&["light_1.fits"]);
        rename_selected(&mut f, &RecordingOps::default(), "light_1.fit").unwrap();
        assert_eq!(f.selected_entry().unwrap().name, "light_1.fit");
    }

    #[test]
    fn renaming_keeps_the_selection_and_the_flag() {
        let mut f = folder(&["a.fits", "b.fits", "c.fits"]);
        f.select(1);
        f.files[1].flagged = true;

        rename_selected(&mut f, &RecordingOps::default(), "zzz.fits").unwrap();

        let entry = f.selected_entry().expect("selection should survive");
        assert_eq!(entry.name, "zzz.fits");
        assert!(entry.flagged, "the keep flag must follow the file");
    }

    #[test]
    fn renaming_reorders_the_list_and_follows_the_file() {
        let mut f = folder(&["b.fits", "c.fits"]);
        f.select(0);
        rename_selected(&mut f, &RecordingOps::default(), "z.fits").unwrap();

        let names: Vec<&str> = f.files.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["c.fits", "z.fits"], "list should be re-sorted");
        assert_eq!(f.selected_entry().unwrap().name, "z.fits");
    }

    #[test]
    fn renaming_to_the_same_name_does_nothing() {
        let mut f = folder(&["a.fits"]);
        let ops = RecordingOps::default();
        assert_eq!(
            rename_selected(&mut f, &ops, "a.fits").unwrap(),
            Outcome::NoChange
        );
        assert!(ops.renamed.borrow().is_empty(), "no rename should happen");
    }

    #[test]
    fn an_empty_or_blank_name_is_refused() {
        let mut f = folder(&["a.fits"]);
        for bad in ["", "   ", "\t"] {
            assert_eq!(
                rename_selected(&mut f, &RecordingOps::default(), bad),
                Err(ActionError::Rename(RenameError::Empty)),
                "input {bad:?}"
            );
        }
    }

    #[test]
    fn a_name_containing_a_path_separator_is_refused() {
        // Otherwise a rename could move a file out of the folder, or overwrite
        // something elsewhere on the disk.
        let mut f = folder(&["a.fits"]);
        for bad in [
            "../escape.fits",
            "sub/dir.fits",
            "back\\slash.fits",
            "/abs.fits",
        ] {
            assert_eq!(
                rename_selected(&mut f, &RecordingOps::default(), bad),
                Err(ActionError::Rename(RenameError::HasSeparator)),
                "input {bad:?}"
            );
        }
    }

    #[test]
    fn the_reserved_names_are_refused() {
        let mut f = folder(&["a.fits"]);
        for bad in [".", ".."] {
            assert_eq!(
                rename_selected(&mut f, &RecordingOps::default(), bad),
                Err(ActionError::Rename(RenameError::Reserved)),
                "input {bad:?}"
            );
        }
    }

    #[test]
    fn renaming_onto_another_file_in_the_list_is_refused() {
        let mut f = folder(&["a.fits", "b.fits"]);
        assert_eq!(
            rename_selected(&mut f, &RecordingOps::default(), "b.fits"),
            Err(ActionError::Rename(RenameError::AlreadyExists(
                "b.fits".into()
            )))
        );
    }

    #[test]
    fn renaming_onto_a_file_that_is_on_disk_but_not_listed_is_refused() {
        // A non-FITS file in the folder is not in the list, but renaming over
        // it would still destroy it.
        let mut f = folder(&["a.fits"]);
        let ops = RecordingOps::with_existing(&["/session/notes.txt"]);
        assert_eq!(
            rename_selected(&mut f, &ops, "notes.txt"),
            Err(ActionError::Rename(RenameError::AlreadyExists(
                "notes.txt".into()
            )))
        );
    }

    #[test]
    fn a_clash_differing_only_in_case_is_refused() {
        // Most desktop filesystems are case-insensitive, so this would clobber.
        let mut f = folder(&["a.fits", "b.fits"]);
        assert!(matches!(
            rename_selected(&mut f, &RecordingOps::default(), "B.FITS"),
            Err(ActionError::Rename(RenameError::AlreadyExists(_)))
        ));
    }

    #[test]
    fn a_failed_rename_leaves_the_entry_untouched() {
        let mut f = folder(&["a.fits"]);
        let result = rename_selected(&mut f, &RecordingOps::failing_rename(), "b.fits");
        assert!(matches!(result, Err(ActionError::Failed(_))));
        assert_eq!(f.files[0].name, "a.fits", "the list must match the disk");
    }

    #[test]
    fn renaming_with_nothing_selected_is_refused() {
        let mut f = folder(&[]);
        assert_eq!(
            rename_selected(&mut f, &RecordingOps::default(), "x.fits"),
            Err(ActionError::NoSelection)
        );
    }

    #[test]
    fn surrounding_whitespace_is_trimmed_from_a_new_name() {
        let mut f = folder(&["a.fits"]);
        rename_selected(&mut f, &RecordingOps::default(), "  spaced.fits  ").unwrap();
        assert_eq!(f.selected_entry().unwrap().name, "spaced.fits");
    }

    #[test]
    fn flagging_toggles_and_reports_the_new_state() {
        let mut f = folder(&["a.fits"]);
        assert_eq!(
            toggle_flag(&mut f),
            Some(Outcome::Flagged {
                name: "a.fits".into(),
                flagged: true
            })
        );
        assert!(f.files[0].flagged);

        assert_eq!(
            toggle_flag(&mut f),
            Some(Outcome::Flagged {
                name: "a.fits".into(),
                flagged: false
            })
        );
        assert!(!f.files[0].flagged);
    }

    #[test]
    fn flagging_with_nothing_selected_does_nothing() {
        assert_eq!(toggle_flag(&mut folder(&[])), None);
    }

    #[test]
    fn flags_are_written_to_the_sidecar_and_read_back_by_a_scan() {
        use fits_core::testutil::{write_synthetic, SyntheticSpec};

        let dir = tempfile::tempdir().unwrap();
        let spec = SyntheticSpec::new(2, 2, 16);
        for n in ["a.fits", "b.fits"] {
            write_synthetic(dir.path(), n, &spec, &[1.0, 2.0, 3.0, 4.0]).unwrap();
        }

        let mut f = crate::folder::scan_folder(dir.path()).unwrap();
        f.select(1);
        toggle_flag(&mut f);
        save_flags(&f).unwrap();

        // A fresh scan, as though the application had been restarted.
        let reopened = crate::folder::scan_folder(dir.path()).unwrap();
        assert!(!reopened.files[0].flagged, "a.fits should not be flagged");
        assert!(reopened.files[1].flagged, "b.fits should still be flagged");
    }

    #[test]
    fn clearing_a_flag_is_persisted_too() {
        use fits_core::testutil::{write_synthetic, SyntheticSpec};

        let dir = tempfile::tempdir().unwrap();
        let spec = SyntheticSpec::new(2, 2, 16);
        write_synthetic(dir.path(), "a.fits", &spec, &[1.0, 2.0, 3.0, 4.0]).unwrap();

        let mut f = crate::folder::scan_folder(dir.path()).unwrap();
        toggle_flag(&mut f);
        save_flags(&f).unwrap();
        assert!(crate::folder::scan_folder(dir.path()).unwrap().files[0].flagged);

        toggle_flag(&mut f);
        save_flags(&f).unwrap();
        assert!(!crate::folder::scan_folder(dir.path()).unwrap().files[0].flagged);
    }

    #[test]
    fn undo_support_is_reported_honestly_for_this_platform() {
        // macOS has no programmatic restore from the trash; the interface must
        // not offer undo there.
        assert_eq!(undo_supported(), !cfg!(target_os = "macos"));
    }
    /// Marks the named files rejected.
    fn reject(folder: &mut Folder, names: &[&str]) {
        for entry in &mut folder.files {
            if names.contains(&entry.name.as_str()) {
                entry.rejected = true;
            }
        }
    }

    /// The names left in the list.
    fn names(folder: &Folder) -> Vec<&str> {
        folder.files.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn rejecting_toggles_and_says_what_it_did() {
        let mut f = folder(&["a.fits", "b.fits"]);
        assert_eq!(
            toggle_reject(&mut f),
            Some(Outcome::Rejected {
                name: "a.fits".into(),
                rejected: true
            })
        );
        assert!(f.files[0].rejected);
        assert_eq!(
            toggle_reject(&mut f),
            Some(Outcome::Rejected {
                name: "a.fits".into(),
                rejected: false
            })
        );
        assert!(!f.files[0].rejected);
    }

    #[test]
    fn rejecting_with_nothing_selected_does_nothing() {
        let mut f = folder(&[]);
        assert_eq!(toggle_reject(&mut f), None);
    }

    #[test]
    fn keeping_and_rejecting_take_each_other_off() {
        let mut f = folder(&["a.fits"]);
        toggle_flag(&mut f);
        toggle_reject(&mut f);
        assert!(
            f.files[0].rejected && !f.files[0].flagged,
            "rejecting unkeeps"
        );
        toggle_flag(&mut f);
        assert!(
            f.files[0].flagged && !f.files[0].rejected,
            "keeping unrejects"
        );
        // Taking a mark off leaves the other as it was: off.
        toggle_flag(&mut f);
        assert!(!f.files[0].flagged && !f.files[0].rejected);
    }

    /// A folder of nine frames alike in background and one far brighter.
    fn folder_with_an_outlier() -> Folder {
        let names: Vec<String> = (0..10).map(|i| format!("f{i}.fits")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut f = folder(&refs);
        for (i, entry) in f.files.iter_mut().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let wobble = (i % 3) as f64;
            entry.quality = Some(fits_core::Quality {
                background: if i == 7 { 5000.0 } else { 1000.0 + wobble },
                noise: 20.0,
                sharpness: 1.0 + wobble / 100.0,
            });
        }
        f
    }

    #[test]
    fn the_frames_that_stand_out_are_rejected_and_named() {
        let mut f = folder_with_an_outlier();
        assert_eq!(reject_outliers(&mut f), vec!["f7.fits"]);
        assert!(f.files[7].rejected);
        assert_eq!(f.files.iter().filter(|e| e.rejected).count(), 1);
    }

    #[test]
    fn a_frame_marked_to_keep_is_not_rejected_for_standing_out() {
        let mut f = folder_with_an_outlier();
        f.files[7].flagged = true;
        assert!(reject_outliers(&mut f).is_empty());
        assert!(!f.files[7].rejected);
    }

    #[test]
    fn rejecting_outliers_again_names_only_what_is_new() {
        let mut f = folder_with_an_outlier();
        reject_outliers(&mut f);
        assert!(reject_outliers(&mut f).is_empty());
    }

    #[test]
    fn an_unmeasured_folder_has_no_outliers_to_reject() {
        let mut f = folder(&["a.fits", "b.fits", "c.fits", "d.fits", "e.fits", "f.fits"]);
        assert!(reject_outliers(&mut f).is_empty());
    }

    #[test]
    fn clearing_takes_every_rejection_off_and_counts_them() {
        let mut f = folder(&["a.fits", "b.fits", "c.fits"]);
        reject(&mut f, &["a.fits", "c.fits"]);
        assert_eq!(clear_rejections(&mut f), 2);
        assert!(f.files.iter().all(|e| !e.rejected));
        assert_eq!(clear_rejections(&mut f), 0);
    }

    #[test]
    fn trashing_the_rejected_moves_only_those() {
        let mut f = folder(&["a.fits", "b.fits", "c.fits", "d.fits"]);
        reject(&mut f, &["b.fits", "d.fits"]);
        let ops = RecordingOps::default();
        let done = trash_rejected(&mut f, &ops);
        assert_eq!(done.moved, vec!["b.fits", "d.fits"]);
        assert!(done.failed.is_empty());
        assert_eq!(names(&f), vec!["a.fits", "c.fits"]);
        assert_eq!(
            *ops.trashed.borrow(),
            vec![
                PathBuf::from("/session/b.fits"),
                PathBuf::from("/session/d.fits")
            ]
        );
    }

    #[test]
    fn after_trashing_the_selection_stays_on_the_same_file() {
        let mut f = folder(&["a.fits", "b.fits", "c.fits", "d.fits"]);
        f.select(2); // c
        reject(&mut f, &["a.fits", "b.fits"]);
        trash_rejected(&mut f, &RecordingOps::default());
        assert_eq!(f.selected_entry().unwrap().name, "c.fits");
    }

    #[test]
    fn a_trashed_selection_moves_on_to_the_next_file_kept() {
        let mut f = folder(&["a.fits", "b.fits", "c.fits", "d.fits"]);
        f.select(1); // b
        reject(&mut f, &["b.fits", "c.fits"]);
        trash_rejected(&mut f, &RecordingOps::default());
        assert_eq!(f.selected_entry().unwrap().name, "d.fits");
    }

    #[test]
    fn a_trashed_selection_at_the_end_moves_back_to_the_last_file() {
        let mut f = folder(&["a.fits", "b.fits", "c.fits"]);
        f.select(2);
        reject(&mut f, &["b.fits", "c.fits"]);
        trash_rejected(&mut f, &RecordingOps::default());
        assert_eq!(f.selected_entry().unwrap().name, "a.fits");
    }

    #[test]
    fn trashing_every_file_leaves_nothing_selected() {
        let mut f = folder(&["a.fits", "b.fits"]);
        reject(&mut f, &["a.fits", "b.fits"]);
        trash_rejected(&mut f, &RecordingOps::default());
        assert!(f.files.is_empty());
        assert_eq!(f.selected, None);
    }

    #[test]
    fn a_frame_that_cannot_be_trashed_stays_listed_and_rejected() {
        #[derive(Debug)]
        struct RefusesB;
        impl FileOps for RefusesB {
            fn trash(&self, path: &Path) -> Result<(), String> {
                if path.ends_with("b.fits") {
                    Err("in use".into())
                } else {
                    Ok(())
                }
            }
            fn rename(&self, _: &Path, _: &Path) -> Result<(), String> {
                Ok(())
            }
            fn exists(&self, _: &Path) -> bool {
                false
            }
            fn writable(&self, _: &Path) -> bool {
                true
            }
        }
        let mut f = folder(&["a.fits", "b.fits", "c.fits"]);
        reject(&mut f, &["a.fits", "b.fits"]);
        let done = trash_rejected(&mut f, &RefusesB);
        assert_eq!(done.moved, vec!["a.fits"]);
        assert_eq!(
            done.failed,
            vec![("b.fits".to_string(), "in use".to_string())]
        );
        assert_eq!(names(&f), vec!["b.fits", "c.fits"]);
        assert!(f.files[0].rejected, "still rejected, to try again");
    }

    #[test]
    fn rejections_are_saved_beside_the_keep_flags() {
        let dir = tempfile::tempdir().unwrap();
        let mut f = folder(&["a.fits", "b.fits", "c.fits"]);
        f.dir = dir.path().to_path_buf();
        f.files[0].flagged = true;
        reject(&mut f, &["c.fits"]);
        save_flags(&f).unwrap();
        let saved = sidecar::load(dir.path());
        assert_eq!(saved.flagged, vec!["a.fits"]);
        assert_eq!(saved.rejected, vec!["c.fits"]);
    }
}

#[cfg(test)]
mod real_filesystem_tests {
    use super::*;

    /// Checks that [`RealFileOps`] really does move a file to the trash.
    ///
    /// Marked `#[ignore]` because it is the one test with a side effect
    /// outside the temporary directory: it genuinely puts a file in the trash
    /// can of whoever runs it. Every other test uses a recording stand-in, so
    /// this is the only thing standing between us and shipping a delete button
    /// wired to a function that does not work on some platform.
    ///
    /// Run it deliberately, on each platform, when touching this code:
    ///
    /// ```text
    /// cargo test -p fitsview --all-features -- --ignored real_delete
    /// ```
    #[test]
    #[ignore = "moves a real file to the trash; run deliberately"]
    fn real_delete_moves_the_file_to_the_trash() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fitsview-trash-check.fits");
        std::fs::write(&path, b"placeholder").unwrap();
        assert!(path.exists());

        RealFileOps
            .trash(&path)
            .expect("moving to the trash should succeed");

        assert!(!path.exists(), "the file should no longer be in the folder");
    }

    /// Checks that [`RealFileOps`] renames within a folder. No side effects
    /// outside the temporary directory, so this one runs normally.
    #[test]
    fn real_rename_moves_the_file_within_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("before.fits");
        let to = dir.path().join("after.fits");
        std::fs::write(&from, b"placeholder").unwrap();

        assert!(RealFileOps.exists(&from));
        assert!(!RealFileOps.exists(&to));

        RealFileOps
            .rename(&from, &to)
            .expect("rename should succeed");

        assert!(!from.exists());
        assert!(to.exists());
    }

    #[test]
    fn real_rename_reports_failure_rather_than_panicking() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("not-here.fits");
        let target = dir.path().join("target.fits");
        assert!(RealFileOps.rename(&missing, &target).is_err());
    }
}
