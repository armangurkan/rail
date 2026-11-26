//! The answer keys stay visible while the independent split choices scroll.

use rail_core::ops::splits::{SplitRulesListResponse, SplitTeachAction, SplitTeachProposalSource};
use rail_core::splits::{ResolutionKind, RuleDecision};

use super::super::teach::Teach;
use super::*;
use crate::tui::data::splits_link::SplitCommand;

impl super::super::OpeningTeach {
    pub(in crate::tui::screens::mail) fn render(
        &self,
        frame: &mut Frame,
        area: Rect,
        theme: &Theme,
        indexing: bool,
    ) {
        if area.is_empty() {
            return;
        }
        let modal = TeachModal::new(area, "Teach me");
        let mut rows = Vec::new();
        let width = modal.width;
        if modal.compact {
            plain(&mut rows, modal.title, theme.accent);
        }
        let status = self.error.or(self.read_notice).unwrap_or(if indexing {
            "Indexing splits. Checking this conversation's choices..."
        } else {
            "Checking split choices for this conversation..."
        });
        wrapped(&mut rows, status, width, theme.text);
        plain(&mut rows, "Esc Close", theme.muted);
        if let Some(subject) = &self.subject {
            wrapped(&mut rows, subject, width, theme.text);
        } else {
            wrapped(
                &mut rows,
                &format!(
                    "Conversation {} / {}",
                    self.thread.thread_id, self.thread.account_address
                ),
                width,
                theme.text,
            );
        }
        modal.draw(frame, theme, rows);
    }
}

impl SplitUi {
    pub(super) fn draw_teach(
        &self,
        frame: &mut Frame,
        modal: TeachModal,
        theme: &Theme,
        icons: Icons,
        undo: TeachUndo,
    ) {
        let (Some(teach), Some((thread, rules))) = (&self.teach, &self.rules) else {
            return;
        };
        if self.example_prompt_open() {
            self.draw_example_prompt(frame, modal, theme);
            return;
        }
        let width = modal.width;
        let mut header = Vec::new();
        if modal.compact {
            plain(&mut header, modal.title, theme.accent);
        }
        let heading = teach.subject.as_ref().map_or_else(
            || format!("Only this conversation: #{}", thread.thread_id),
            |subject| format!("Only this conversation: {subject}"),
        );
        plain(&mut header, &heading, theme.text);
        wrapped(
            &mut header,
            &format!("Account: {}", thread.account_address),
            width,
            theme.muted,
        );
        let status = if undo == TeachUndo::Undoing {
            Some(("Undoing split choice...", theme.muted))
        } else if matches!(
            self.pending.as_ref().map(|work| &work.command),
            Some(SplitCommand::TeachFeedback(_))
        ) {
            Some(("Saving your feedback and filing choice...", theme.muted))
        } else if let Some(SplitCommand::TeachApply(request)) =
            self.pending.as_ref().map(|work| &work.command)
        {
            Some((
                if request.learn_similar {
                    "Saving your choice and example..."
                } else if request.forget_example {
                    "Forgetting your example..."
                } else {
                    "Saving your choice..."
                },
                theme.muted,
            ))
        } else if let Some(error) = self.error {
            Some((error, theme.error))
        } else if self.refresh_failed {
            Some((
                "Could not refresh. Esc to mail and reopen Teach me.",
                theme.error,
            ))
        } else if self.refresh == Refresh::Required {
            Some(("Refreshing split choices...", theme.muted))
        } else {
            None
        };
        if let Some((message, style)) = status {
            wrapped(&mut header, message, width, style);
        } else if let Some(message) =
            teach.feedback(rules.rules_revision, self.snapshot.rules_revision)
        {
            wrapped(&mut header, &message, width, theme.accent);
        }
        if !self.teach_allowed() {
            wrapped(
                &mut header,
                "Split choices are read-only. Check split inbox settings.",
                width,
                theme.muted,
            );
        }
        if self.snapshot.service_status.pause_reason == Some(SplitPauseReason::ReconcilePending)
            && self.teach_writable()
        {
            wrapped(
                &mut header,
                "Inbox counts are still indexing.",
                width,
                theme.muted,
            );
        }
        if self.snapshot.definitions.iter().any(|split| split.enabled)
            && self.selected_teach_split().is_none()
        {
            wrapped(
                &mut header,
                "Selected split unavailable. Choose another split.",
                width,
                theme.muted,
            );
        }
        let choices = self.teach_membership_rows(teach, rules, width, theme, icons);
        let footer = self.teach_actions(width, theme, undo);
        let area = modal.fit(frame, theme, header.iter().chain(&choices).chain(&footer));
        draw_sections(frame, area, header, choices, footer);
    }

    fn teach_membership_rows(
        &self,
        teach: &Teach,
        rules: &SplitRulesListResponse,
        width: usize,
        theme: &Theme,
        icons: Icons,
    ) -> Vec<Row> {
        let mut choices = Vec::new();
        let confirmed =
            self.teach_membership_current() && rules.view_revision.0 >= self.known_view_revision.0;
        for split in self
            .snapshot
            .definitions
            .iter()
            .filter(|split| split.enabled)
        {
            let resolution = rules.resolutions.get(&split.id).filter(|_| confirmed);
            let state = match resolution.map(|result| result.kind) {
                Some(ResolutionKind::Included) => "Included",
                Some(ResolutionKind::Excluded) => "Excluded",
                Some(ResolutionKind::Uncertain) => "Uncertain",
                Some(ResolutionKind::Pending) => "Pending",
                Some(ResolutionKind::Error) => "Failed",
                None if !confirmed => "Checking",
                None => "Unavailable",
            };
            control(
                &mut choices,
                &format!("{state:<9} {}", split.name),
                teach.selected == Some(split.id),
                true,
                theme,
                icons,
            );
            let reason = resolution.map_or_else(
                || {
                    if confirmed {
                        "This split has no current choice for this conversation.".into()
                    } else {
                        "Current membership has not been confirmed.".into()
                    }
                },
                |result| {
                    routing::source_reason(
                        result,
                        rules.routing_sender.as_ref(),
                        rules.question_versions.get(&split.id).copied(),
                    )
                },
            );
            wrapped(&mut choices, &format!("  {reason}"), width, theme.muted);
            if teach.selected == Some(split.id) {
                if confirmed && let Some(decision) = teach.lessons.get(&split.id) {
                    plain(&mut choices, example_label(*decision), theme.text);
                }
                let criterion = if split.is_filter_only() {
                    &split.filter
                } else {
                    &split.question
                };
                if !criterion.is_empty() {
                    wrapped(
                        &mut choices,
                        &format!("  Criterion: {criterion}"),
                        width,
                        theme.muted,
                    );
                }
            }
        }
        if choices.is_empty() {
            wrapped(
                &mut choices,
                "No enabled splits. Create or enable a split to choose where this conversation belongs.",
                width,
                theme.text,
            );
        }
        choices
    }

    fn teach_actions(&self, width: usize, theme: &Theme, undo: TeachUndo) -> Vec<Row> {
        let mut footer = Vec::new();
        let mut actions = Vec::new();
        let accepts_choice = undo != TeachUndo::Undoing
            && !self.pending.as_ref().is_some_and(|work| {
                matches!(
                    work.command,
                    SplitCommand::TeachApply(_) | SplitCommand::TeachFeedback(_)
                )
            });
        if accepts_choice && self.teach_writable() {
            actions.extend(["i Include once", "e Exclude once"]);
        }
        if undo == TeachUndo::Available {
            actions.push("u Undo");
        }
        if !actions.is_empty() {
            wrapped(&mut footer, &actions.join("   "), width, theme.accent);
        }
        if accepts_choice && self.example_available() {
            plain(
                &mut footer,
                if self.can_teach_example() {
                    "t Teach similar mail"
                } else {
                    "t Review saved example"
                },
                theme.accent,
            );
        }
        wrapped(
            &mut footer,
            "Up/Down Select   r Rules   Esc Close",
            width,
            theme.muted,
        );
        footer
    }

    fn draw_example_prompt(&self, frame: &mut Frame, modal: TeachModal, theme: &Theme) {
        let Some((thread, _)) = &self.rules else {
            return;
        };
        let width = modal.width;
        let mut body = Vec::new();
        if modal.compact {
            plain(&mut body, modal.title, theme.accent);
        }
        let mut keys = Vec::new();
        let mut proposal_keys = Vec::new();
        let mut proposal_rows = None;
        if self.example_prompt_current()
            && let Some(split) = self.selected_teach_split()
        {
            wrapped(
                &mut body,
                &format!("Account: {}", thread.account_address),
                width,
                theme.text,
            );
            wrapped(
                &mut body,
                &format!("Split: {}", split.name),
                width,
                theme.text,
            );
            let can_teach = self.can_teach_example();
            proposal_rows = self.proposal_rows(&mut body, &mut proposal_keys, width, theme);
            if proposal_rows.is_none() && can_teach {
                plain(&mut body, "No local suggestion.", theme.muted);
                if self.practice_available() {
                    wrapped(
                        &mut keys,
                        "p Try a practice suggestion",
                        width,
                        theme.accent,
                    );
                }
            }
            if let Some(decision) = self.selected_lesson() {
                plain(&mut body, example_label(decision), theme.text);
                wrapped(
                    &mut keys,
                    "f Forget example (keep this choice)",
                    width,
                    theme.accent,
                );
            }
            wrapped(
                &mut body,
                if can_teach {
                    "Teach similar mail in this Inbox, now and as new mail arrives."
                } else {
                    "You can forget the saved example for this split."
                },
                width,
                theme.text,
            );
            wrapped(
                &mut body,
                &format!("Criterion: {}", split.question),
                width,
                theme.muted,
            );
            if can_teach {
                wrapped(
                    &mut keys,
                    "i Teach Include   e Teach Exclude",
                    width,
                    theme.accent,
                );
            }
        } else {
            let reason = self.error.unwrap_or(if self.teach_membership_current() {
                "These choices changed. Go back and review the split before teaching."
            } else {
                "Current choices are unverified. Go back and check the split before teaching."
            });
            wrapped(&mut body, reason, width, theme.text);
        }
        plain(&mut keys, "Esc Back", theme.muted);
        let show_proposal_keys = proposal_rows.is_some_and(|rows| {
            rows + keys.len() + proposal_keys.len() <= usize::from(modal.height)
                && body[..rows]
                    .iter()
                    .chain(&proposal_keys)
                    .all(|row| row.fits(width))
        });
        if show_proposal_keys {
            proposal_keys.append(&mut keys);
            keys = proposal_keys;
        }
        self.mark_proposal_displayed(show_proposal_keys);
        let area = modal.fit(frame, theme, body.iter().chain(&keys));
        let key_height = area.height.min(keys.len() as u16);
        let body_height = area.height - key_height;
        let key_area = Rect::new(area.x, area.bottom() - key_height, area.width, key_height);
        draw_rows(
            frame,
            Rect::new(area.x, area.y, area.width, body_height),
            body,
        );
        draw_rows(frame, key_area, keys);
    }

    fn proposal_rows(
        &self,
        body: &mut Vec<Row>,
        keys: &mut Vec<Row>,
        width: usize,
        theme: &Theme,
    ) -> Option<usize> {
        let proposal = self.prompt_proposal()?;
        let (suggestion, opposite) = match proposal.action {
            SplitTeachAction::Include => ("Include", "Exclude"),
            SplitTeachAction::Exclude => ("Exclude", "Include"),
            SplitTeachAction::Abstain => return None,
        };
        let (label, origin) = match proposal.source {
            SplitTeachProposalSource::Learned => (
                "Local suggestion",
                format!("Local model v{}", proposal.model_version),
            ),
            SplitTeachProposalSource::CurrentFiling => (
                "Local suggestion",
                "Based on the current filing.".to_owned(),
            ),
            SplitTeachProposalSource::Practice => (
                "Practice suggestion",
                "Trial filing for your first feedback.".to_owned(),
            ),
        };
        wrapped(body, &format!("{label}: {suggestion}"), width, theme.accent);
        wrapped(body, &origin, width, theme.muted);
        wrapped(
            keys,
            &format!("Enter Accept {suggestion}   r Choose {opposite}"),
            width,
            theme.accent,
        );
        Some(body.len())
    }
}

fn draw_sections(
    frame: &mut Frame,
    area: Rect,
    header: Vec<Row>,
    choices: Vec<Row>,
    footer: Vec<Row>,
) {
    // Keep answer keys and the selected split together on short screens.
    let footer_height = (footer.len() as u16).min(area.height.saturating_sub(1));
    let above_footer = area.height - footer_height;
    let header_height = (header.len() as u16).min(above_footer.saturating_sub(1));
    let section = |offset, height| Rect::new(area.x, area.y + offset, area.width, height);
    draw_rows(frame, section(0, header_height), header);
    draw_rows(
        frame,
        section(header_height, above_footer - header_height),
        choices,
    );
    draw_rows(frame, section(above_footer, footer_height), footer);
}

fn example_label(decision: RuleDecision) -> &'static str {
    match decision {
        RuleDecision::Include => "Saved example: Include",
        RuleDecision::Exclude => "Saved example: Exclude",
    }
}
