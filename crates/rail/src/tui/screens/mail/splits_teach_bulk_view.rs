//! Render complete review rows before authorizing their corresponding feedback.

use super::super::bulk_teach::{Review, Stage, signed_proposal};
use super::*;
use rail_core::ops::splits::{SplitTeachAction, SplitTeachBulkRow, SplitTeachProposalSource};

impl SplitUi {
    pub(super) fn draw_bulk(
        &self,
        frame: &mut Frame,
        modal: TeachModal,
        theme: &Theme,
        icons: Icons,
        undo: TeachUndo,
    ) {
        let Some(bulk) = &self.bulk else { return };
        let mut rows = Vec::new();
        let width = modal.width;
        if modal.compact && !matches!(bulk.stage, Stage::Review(_)) {
            plain(&mut rows, self.title(), theme.accent);
        }
        if let Some(error) = self.error {
            wrapped(&mut rows, error, width, theme.error);
        }
        if self.refresh == Refresh::Required {
            wrapped(
                &mut rows,
                if self.refresh_failed {
                    "Could not refresh split choices. Esc closes."
                } else {
                    "Refreshing split choices…"
                },
                width,
                theme.muted,
            );
        }
        if matches!(bulk.stage, Stage::Choose) {
            wrapped(
                &mut rows,
                &format!(
                    "Choose a split for {} selected conversations.",
                    bulk.threads.len()
                ),
                width,
                theme.text,
            );
            if !self.teach_allowed() {
                wrapped(
                    &mut rows,
                    "Local teaching is unavailable. Esc closes.",
                    width,
                    theme.error,
                );
            } else if self.bulk_choices().next().is_none() {
                wrapped(
                    &mut rows,
                    "No enabled split is available. Esc closes.",
                    width,
                    theme.muted,
                );
            } else {
                wrapped(
                    &mut rows,
                    "One filing choice will confirm or correct the suggestions you review.",
                    width,
                    theme.text,
                );
                wrapped(
                    &mut rows,
                    "Up/Down Choose split   Enter Review   Esc Close",
                    width,
                    theme.muted,
                );
                for split in self.bulk_choices() {
                    control(
                        &mut rows,
                        &split.name,
                        Some(split.id) == bulk.split,
                        true,
                        theme,
                        icons,
                    );
                }
            }
            modal.draw(frame, theme, rows);
            return;
        }
        if let Some(split) = self
            .snapshot
            .definitions
            .iter()
            .find(|split| Some(split.id) == bulk.split)
        {
            wrapped(
                &mut rows,
                &format!("Split: {}", split.name),
                width,
                theme.accent,
            );
        }
        match &bulk.stage {
            Stage::Review(review) => {
                draw_review(frame, modal, theme, rows, review, self.can_send(true))
            }
            Stage::Choose => unreachable!(),
            stage => {
                let status = match stage {
                    Stage::Loading => "Reading selected conversations…".to_owned(),
                    Stage::Saving(_) => format!("Saving {} conversations…", bulk.threads.len()),
                    Stage::Saved(_) => format!("Saved {} conversations.", bulk.threads.len()),
                    Stage::Undone => "Group undone.".to_owned(),
                    _ => unreachable!(),
                };
                wrapped(&mut rows, &status, width, theme.text);
                if let Stage::Saved(counts) = stage {
                    if counts.signed > 0 {
                        wrapped(
                            &mut rows,
                            &format!("Feedback queued for learning: {}", counts.signed),
                            width,
                            theme.text,
                        );
                    }
                    if counts.examples > 0 {
                        wrapped(
                            &mut rows,
                            &format!("Unsigned examples saved: {}", counts.examples),
                            width,
                            theme.text,
                        );
                    }
                    if counts.file_only > 0 {
                        wrapped(
                            &mut rows,
                            &format!("Filed only: {}", counts.file_only),
                            width,
                            theme.text,
                        );
                    }
                }
                let keys = match (stage, undo) {
                    (Stage::Saved(_), TeachUndo::Available) => "u Undo group   Esc Close",
                    (Stage::Saved(_), TeachUndo::Undoing) => "Undoing group…   Esc Close",
                    (Stage::Loading, _) => "s Change split   Esc Close",
                    _ => "Esc Close",
                };
                wrapped(&mut rows, keys, width, theme.muted);
                modal.draw(frame, theme, rows);
            }
        }
    }
}

fn draw_review(
    frame: &mut Frame,
    modal: TeachModal,
    theme: &Theme,
    mut rows: Vec<Row>,
    review: &Review,
    writable: bool,
) {
    let width = modal.width;
    let height = usize::from(modal.height);
    let total = review.read.rows.len();
    let mut keys = Vec::new();
    wrapped(
        &mut keys,
        "Up/Down Rows  s Change split  Esc Close",
        width,
        theme.muted,
    );
    if review.offers_practice() {
        wrapped(
            &mut keys,
            if review.practice {
                "p Hide practice suggestions"
            } else {
                "p Show practice suggestions"
            },
            width,
            theme.muted,
        );
    }
    let mut choices = Vec::new();
    wrapped(
        &mut choices,
        "i Include all   e Exclude all",
        width,
        theme.accent,
    );
    // Reserve the confirmation keys even on the last page so revealing them cannot push
    // out a proposal the user is about to judge. No focused row scrolls this layout.
    let body_end = height.saturating_sub(1 + keys.len() + choices.len());
    let mut painted = 0;
    if width >= 20 && rows.iter().all(|row| row.fits(width)) {
        for (index, row) in review.read.rows.iter().enumerate().skip(review.first) {
            let item = review_item(row, review.practice, width, theme);
            if rows.len() + item.len() > body_end || item.iter().any(|line| !line.fits(width)) {
                break;
            }
            rows.extend(item);
            review.seen[index].set(true);
            painted += 1;
        }
    }
    review.page_len.set(painted);
    let reviewed = review.reviewed();
    if painted == 0 {
        wrapped(
            &mut rows,
            "Enlarge the terminal to see this conversation and its suggestion.",
            width,
            theme.error,
        );
    }
    plain(
        &mut rows,
        &format!("Reviewed {reviewed}/{total}"),
        theme.muted,
    );
    if painted > 0 && reviewed == total && writable {
        rows.append(&mut choices);
        review.armed.set(true);
    }
    rows.append(&mut keys);
    review
        .practice_key_visible
        .set(review.offers_practice() && rows.len() <= height);
    modal.draw(frame, theme, rows);
}

fn review_item(row: &SplitTeachBulkRow, practice: bool, width: usize, theme: &Theme) -> Vec<Row> {
    let mut rows = Vec::new();
    let subject = if row.subject.trim().is_empty() {
        "(no subject)"
    } else {
        &row.subject
    };
    // The local id remains in full even when a long subject needs an ellipsis.
    let id = format!("#{}", row.thread.thread_id);
    wrapped(
        &mut rows,
        &format!(
            "{id}  {}",
            text::fit(subject, width.saturating_sub(id.len() + 2))
        ),
        width,
        theme.text,
    );
    wrapped(
        &mut rows,
        &format!("Account: {}", row.thread.account_address),
        width,
        theme.muted,
    );
    if !row.can_learn {
        wrapped(
            &mut rows,
            "File only. No learning for this conversation.",
            width,
            theme.muted,
        );
    } else if let Some(proposal) = signed_proposal(row, practice) {
        let decision = match proposal.action {
            SplitTeachAction::Include => "Include",
            SplitTeachAction::Exclude => "Exclude",
            SplitTeachAction::Abstain => unreachable!(),
        };
        let label = if proposal.source == SplitTeachProposalSource::Practice {
            "Practice suggestion"
        } else {
            "Local suggestion"
        };
        wrapped(
            &mut rows,
            &format!("{label}: {decision}"),
            width,
            theme.accent,
        );
        let source = match proposal.source {
            SplitTeachProposalSource::Learned => format!("Local model v{}", proposal.model_version),
            SplitTeachProposalSource::CurrentFiling => "Based on the current filing.".to_owned(),
            SplitTeachProposalSource::Practice => "Example filing for practice.".to_owned(),
        };
        wrapped(&mut rows, &source, width, theme.muted);
    } else {
        wrapped(
            &mut rows,
            "No local suggestion. Unsigned example.",
            width,
            theme.muted,
        );
    }
    rows
}
