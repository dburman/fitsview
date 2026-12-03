//! The left panel listing the files in the folder.

use egui::{Color32, Label, Panel, RichText, ScrollArea, Sense, Ui};

use crate::app::{Action, Model};
use crate::folder::{FileEntry, SortKey};

/// Width of the panel. Wide enough for a typical capture file name.
const PANEL_WIDTH: f32 = 260.0;

/// The colour of a keep flag.
const KEPT: Color32 = Color32::from_rgb(240, 200, 80);

/// The colour of a mark to reject.
const REJECTED: Color32 = Color32::from_rgb(230, 100, 90);

/// Draws the file list, returning whatever the user asked for.
///
/// The panel can be collapsed to give the image the whole window. `egui` also
/// collapses it when the resize edge is dragged past the minimum width, or when
/// that edge is double-clicked, so the state has to be read back afterwards
/// rather than only written.
pub fn show(ui: &mut Ui, model: &Model) -> Vec<Action> {
    let mut actions = Vec::new();
    let mut expanded = model.show_filelist;

    Panel::left("filelist")
        .default_size(PANEL_WIDTH)
        .min_size(140.0)
        .resizable(true)
        .show_collapsible(ui, &mut expanded, |ui| {
            let Some(folder) = &model.folder else {
                ui.add_space(8.0);
                ui.label(RichText::new("No folder open").weak());
                return;
            };

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(folder.position_label()).strong());
                if model.loading {
                    ui.label(RichText::new("loading…").weak());
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button("◀")
                        .on_hover_text("Hide the file list (L)")
                        .clicked()
                    {
                        actions.push(Action::ToggleFileList);
                    }
                });
            });
            // Ordering, and the measurement that makes ordering useful.
            ui.horizontal(|ui| {
                egui::ComboBox::from_id_salt("sort-key")
                    .selected_text(model.sort_key.label())
                    .width(120.0)
                    .show_ui(ui, |ui| {
                        for key in SortKey::ALL {
                            if ui
                                .selectable_label(model.sort_key == key, key.label())
                                .clicked()
                            {
                                actions.push(Action::SortBy(key));
                            }
                        }
                    });

                let measured = folder.measured();
                let all = folder.len();
                let with_stars =
                    folder.measured_stars(crate::measurements::settings_of(&model.star_params));
                if measured < all
                    && ui
                        .add_enabled(model.job.is_none(), egui::Button::new("Measure"))
                        .on_hover_text(
                            "Read every frame and measure its background and sharpness, \
                             so the poor ones can be sorted to the top.\n\
                             Nothing is deleted or flagged; the numbers only advise.",
                        )
                        .clicked()
                {
                    actions.push(Action::MeasureFolder);
                }
                if measured > 0 && measured < all {
                    ui.label(RichText::new(format!("{measured}/{all}")).weak().small());
                }

                // Its own button, because it is a hundred times the work: a
                // folder of full-frame captures takes seconds rather than
                // milliseconds, and nobody should pay that without asking.
                if with_stars < all
                    && ui
                        .add_enabled(model.job.is_none(), egui::Button::new("Measure stars"))
                        .on_hover_text(
                            "Find the stars in every frame, so their width and \
                             roundness can be compared across the folder.\n\
                             This reads and searches each frame: seconds for a folder \
                             of full-frame captures, against milliseconds for the \
                             measure beside it.\n\
                             It also fills in the background and sharpness.",
                        )
                        .clicked()
                {
                    actions.push(Action::MeasureFolderStars);
                }
                if with_stars > 0 && with_stars < all {
                    ui.label(
                        RichText::new(format!("{with_stars}/{all} stars"))
                            .weak()
                            .small(),
                    );
                }
            });
            actions.extend(rejections(ui, model, folder));
            ui.separator();

            let selected = folder.selected;
            let range = folder.usual_range(model.sort_key);
            ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for (index, entry) in folder.files.iter().enumerate() {
                        let unusual = folder.is_unusual(entry, model.sort_key, range);
                        let response =
                            row(ui, entry, Some(index) == selected, model.sort_key, unusual);
                        if response.clicked {
                            actions.push(Action::Select(index));
                        }
                        // Keep the selection in view when the keyboard moves it.
                        if Some(index) == selected && model.scroll_to_selection {
                            if let Some(rect) = response.rect {
                                ui.scroll_to_rect(rect, None);
                            }
                        }
                    }
                });
        });

    if expanded != model.show_filelist {
        // The panel collapsed itself, from a drag or a double-click.
        actions.push(Action::SetFileListVisible(expanded));
    }

    actions
}

/// The count of rejected frames, and what can be done with them.
fn rejections(ui: &mut Ui, model: &Model, folder: &crate::folder::Folder) -> Vec<Action> {
    let mut actions = Vec::new();
    let count = model.rejected_count();
    let measured = folder.measured() > 0;

    ui.horizontal(|ui| {
        ui.menu_button("Rejected", |ui| {
            ui.set_min_width(280.0);
            if ui
                .add_enabled(
                    measured,
                    egui::Button::new("Reject the frames that stand out"),
                )
                .on_hover_text(
                    "Mark to reject every frame whose background, sharpness, star \
                     width or roundness is unlike the rest of the folder — the ones \
                     shown in orange when the list is sorted by that measure.\n\
                     Frames marked to keep are left alone. Nothing is deleted.",
                )
                .on_disabled_hover_text("Measure the folder first")
                .clicked()
            {
                actions.push(Action::RejectOutliers);
                ui.close();
            }
            if ui
                .add_enabled(count > 0, egui::Button::new("Clear all rejections"))
                .clicked()
            {
                actions.push(Action::ClearRejections);
                ui.close();
            }
            ui.separator();
            let trash = if count == 1 {
                "Move the rejected frame to the trash…".to_string()
            } else {
                format!("Move {count} rejected frames to the trash…")
            };
            if ui
                .add_enabled(count > 0 && !model.read_only, egui::Button::new(trash))
                .on_hover_text("Asks first. They go to the system trash, not away for good.")
                .clicked()
            {
                actions.push(Action::RequestTrashRejected);
                ui.close();
            }
        })
        .response
        .on_hover_text(
            "Rejected frames (X) are left out of stacks and exports, and stay on \
             disk until moved to the trash from here.",
        );
        if count > 0 {
            ui.label(
                RichText::new(format!("{count} left out of stacks"))
                    .color(REJECTED)
                    .small(),
            );
        }
    });
    actions
}

/// What drawing one row produced.
pub struct RowResponse {
    /// Whether the row was clicked.
    pub clicked: bool,
    /// Where it was drawn, so the list can scroll to it.
    pub rect: Option<egui::Rect>,
}

/// Draws one row.
fn row(ui: &mut Ui, entry: &FileEntry, selected: bool, key: SortKey, unusual: bool) -> RowResponse {
    // Whether the name itself was clicked. A label claims the pointer where it
    // sits, so the row's own click never fires over the text — which is
    // precisely where anyone aims.
    let mut name_clicked = false;
    let scoped = ui
        .scope(|ui| {
            ui.horizontal(|ui| {
                // One column for both marks, since a frame is never both kept
                // and rejected.
                let (mark, colour) = if entry.flagged {
                    ("★", KEPT)
                } else if entry.rejected {
                    ("×", REJECTED)
                } else {
                    (" ", KEPT)
                };
                ui.label(RichText::new(mark).color(colour));

                let text = RichText::new(&entry.name);
                let text = if selected { text.strong() } else { text };
                // Struck through, as the frame is struck out of the stack, but
                // still legible: it is still there to be looked at and
                // changed back.
                let text = if entry.rejected {
                    text.strikethrough().weak()
                } else {
                    text
                };
                name_clicked = ui
                    .add(Label::new(text).truncate().sense(Sense::click()))
                    .clicked();

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // The measure being sorted by, where there is one, in place
                    // of the size, which matters less once frames are compared.
                    match measure_text(entry, key) {
                        Some(text) => {
                            let colour = if unusual {
                                Color32::from_rgb(240, 170, 90)
                            } else {
                                ui.visuals().weak_text_color()
                            };
                            ui.label(RichText::new(text).color(colour).small())
                                .on_hover_text(if unusual {
                                    "Unlike the rest of this folder"
                                } else {
                                    "Compares within this folder only"
                                });
                        }
                        None => {
                            ui.label(RichText::new(human_size(entry.size)).weak().small());
                        }
                    }
                });
            });
        })
        .response;
    let response = scoped.interact(Sense::click());

    if selected {
        ui.painter().rect_filled(
            response.rect,
            2.0,
            Color32::from_rgba_unmultiplied(90, 130, 200, 40),
        );
    }
    RowResponse {
        clicked: response.clicked() || name_clicked,
        rect: Some(response.rect),
    }
}

/// The measurement shown in the list, formatted for a narrow column.
///
/// `None` when the list is ordered by name, or the file has not been measured,
/// in which case the size is shown instead.
#[must_use]
pub fn measure_text(entry: &FileEntry, key: SortKey) -> Option<String> {
    let value = key.value_of(entry)?;
    Some(match key {
        SortKey::Name => return None,
        SortKey::Background => format!("{value:.0}"),
        SortKey::Sharpness => format!("{value:.2}"),
        // Arcseconds where the optics were recorded, pixels otherwise, marked
        // so the two are never read as the same number.
        SortKey::Width => match entry.stars.and_then(|s| s.fwhm_arcsec) {
            Some(arcsec) => format!("{arcsec:.1}\""),
            None => format!("{value:.1} px"),
        },
        SortKey::Roundness => format!("{value:.2}"),
    })
}

/// Formats a byte count for the list, in the units an astrophotographer thinks
/// in. Exact figures do not matter here; recognising a file that is the wrong
/// size does.
#[must_use]
pub fn human_size(bytes: u64) -> String {
    const UNIT: f64 = 1024.0;
    #[allow(clippy::cast_precision_loss)]
    let b = bytes as f64;
    if b < UNIT {
        format!("{bytes} B")
    } else if b < UNIT * UNIT {
        format!("{:.0} KB", b / UNIT)
    } else if b < UNIT * UNIT * UNIT {
        format!("{:.1} MB", b / (UNIT * UNIT))
    } else {
        format!("{:.2} GB", b / (UNIT * UNIT * UNIT))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::folder::FileEntry;
    use fits_core::Quality;
    use std::path::PathBuf;

    fn entry(quality: Option<Quality>) -> FileEntry {
        FileEntry {
            path: PathBuf::from("/x/a.fits"),
            name: "a.fits".into(),
            size: 1024,
            stamp: None,
            flagged: false,
            rejected: false,
            quality,
            stars: None,
        }
    }

    #[test]
    fn ordering_by_name_shows_no_measurement() {
        let measured = entry(Some(Quality {
            background: 1000.0,
            noise: 20.0,
            sharpness: 1.5,
        }));
        assert_eq!(measure_text(&measured, SortKey::Name), None);
    }

    #[test]
    fn an_unmeasured_file_shows_no_measurement() {
        assert_eq!(measure_text(&entry(None), SortKey::Background), None);
        assert_eq!(measure_text(&entry(None), SortKey::Sharpness), None);
    }

    #[test]
    fn measurements_are_formatted_for_a_narrow_column() {
        let e = entry(Some(Quality {
            background: 1234.56,
            noise: 20.0,
            sharpness: 1.4567,
        }));
        assert_eq!(measure_text(&e, SortKey::Background).unwrap(), "1235");
        assert_eq!(measure_text(&e, SortKey::Sharpness).unwrap(), "1.46");
    }

    #[test]
    fn sizes_are_shown_in_readable_units() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(2048), "2 KB");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(human_size(48 * 1024 * 1024), "48.0 MB");
        assert_eq!(human_size(3 * 1024 * 1024 * 1024), "3.00 GB");
    }

    #[test]
    fn very_large_sizes_do_not_overflow_or_panic() {
        let s = human_size(u64::MAX);
        assert!(s.ends_with("GB"), "{s}");
    }
}
