//! Correlate dialog replies and project confirmed changes into the open split manager.

use super::learning_page::of_learning;
use super::*;

impl SplitUi {
    pub fn finish(&mut self, ticket: u64, result: Result<SplitReply, SplitErrorCode>) -> UiOutcome {
        if self.closed {
            return UiOutcome::default();
        }
        let Some(pending) = self.pending.take_if(|work| work.ticket == ticket) else {
            return self.retired_answer(ticket, result.err());
        };
        match result {
            Ok(reply) => self.apply_reply(pending.command, reply),
            Err(error) => self.reject_command(&pending.command, error),
        }
    }

    /// A counter notice retired this read. Its failure is still shown once, so Rail stops
    /// renewing; its answer, or a failure for a choice that changed since, is moot.
    fn retired_answer(&mut self, ticket: u64, error: Option<SplitErrorCode>) -> UiOutcome {
        let Some((_, request)) = self
            .retired_preview
            .take_if(|(retired, _)| *retired == ticket)
        else {
            return UiOutcome::default();
        };
        let asked = self
            .route
            .as_ref()
            .and_then(|route| route.request(&self.snapshot))
            .is_some_and(|current| routing::same_request(&current, &request));
        match error {
            Some(error) if asked => self.reject_command(&SplitCommand::Preview(request), error),
            _ => UiOutcome::default(),
        }
    }

    fn reject_command(&mut self, command: &SplitCommand, error: SplitErrorCode) -> UiOutcome {
        if of_learning(command) {
            return self.learning_failed(command);
        }
        self.error = Some(match command {
            SplitCommand::TeachBulkRead(_) | SplitCommand::TeachBulkApply(_) => {
                self.bulk_failed();
                match error {
                    SplitErrorCode::Conflict => {
                        "A selected conversation or its split changed. Review the entire group again."
                    }
                    SplitErrorCode::NotFound => {
                        "A selected conversation or split is unavailable. Close and select the group again."
                    }
                    _ => error_message(error),
                }
            }
            SplitCommand::TeachRead(_)
            | SplitCommand::TeachApply(_)
            | SplitCommand::TeachFeedback(_) => {
                self.invalidate_teach();
                selected_error(Some(error), "")
            }
            _ => error_message(error),
        });
        // A failed preview is shown once; the user asks again with Enter, Rail does not loop.
        if matches!(command, SplitCommand::Preview(_))
            && let Some(route) = &mut self.route
        {
            route.forget_preview();
        }
        if error == SplitErrorCode::Conflict {
            if matches!(command, SplitCommand::Put(put) if !put.create)
                && let Some(editor) = &mut self.editor
            {
                editor.reload_after_conflict = true;
            }
            self.require_snapshot();
        }
        UiOutcome {
            refresh: self.refresh != Refresh::Current,
            ..UiOutcome::default()
        }
    }

    pub fn command_failed(
        &mut self,
        ticket: u64,
        code: Option<SplitErrorCode>,
        reason: &str,
    ) -> UiOutcome {
        if let Some(work) = self
            .pending
            .take_if(|work| work.ticket == ticket && of_learning(&work.command))
        {
            return self.learning_failed(&work.command);
        }
        let Some(work) = self.pending.as_ref().filter(|work| work.ticket == ticket) else {
            return self.retired_answer(ticket, code);
        };
        let Some(code) = code else {
            return self.connection_lost();
        };
        let selected = matches!(
            work.command,
            SplitCommand::TeachRead(_)
                | SplitCommand::TeachApply(_)
                | SplitCommand::TeachFeedback(_)
        );
        let outcome = self.finish(ticket, Err(code));
        if selected {
            self.error = Some(selected_error(Some(code), reason));
        }
        outcome
    }

    fn apply_reply(&mut self, command: SplitCommand, reply: SplitReply) -> UiOutcome {
        match (command, reply) {
            (SplitCommand::List(_), SplitReply::List(snapshot)) => {
                self.refresh(snapshot);
                UiOutcome::default()
            }
            (SplitCommand::Put(request), SplitReply::Put(answer)) => self.put_done(request, answer),
            (SplitCommand::Delete(request), SplitReply::Delete(answer)) => {
                self.delete_done(request, answer)
            }
            (SplitCommand::Reorder(request), SplitReply::Reorder(answer)) => {
                self.reorder_done(request, answer)
            }
            (SplitCommand::Preview(request), SplitReply::Preview(answer)) => {
                self.preview_done(request, answer)
            }
            (command, SplitReply::Route(answer)) => self.filing_reply(command, answer),
            (SplitCommand::TeachBulkRead(request), SplitReply::TeachBulkRead(answer)) => {
                self.bulk_read_done(request, answer)
            }
            (SplitCommand::TeachRead(request), SplitReply::TeachRead(answer)) => {
                self.teach_rules_done(request, *answer)
            }
            (SplitCommand::Rules(request), SplitReply::Rules(answer)) => {
                self.rules_done(request, answer)
            }
            (SplitCommand::Reset(_), SplitReply::Reset(answer)) => self.reset_done(answer),
            (SplitCommand::Undo(_), SplitReply::Undo(answer)) => {
                self.observe_revisions(answer.view_revision, answer.rules_revision);
                committed("Split choices restored.".into(), None)
            }
            (SplitCommand::Enable(_), SplitReply::Enable(answer)) => {
                committed(saved_message(answer.state).into(), None)
            }
            (SplitCommand::Retry(_), SplitReply::Retry(_)) => {
                committed("Retry requested.".into(), None)
            }
            (SplitCommand::Learning(_), SplitReply::Learning(answer)) => self.learning_done(answer),
            (SplitCommand::HintConsent(request), SplitReply::HintConsent(answer)) => {
                self.hint_consent_done(request, &answer)
            }
            (SplitCommand::HintReset(_), SplitReply::HintReset(answer)) => {
                self.hint_reset_done(&answer)
            }
            (command, _) => self.invalid_reply(&command),
        }
    }

    fn filing_reply(&mut self, command: SplitCommand, answer: SplitRouteResponse) -> UiOutcome {
        match command {
            SplitCommand::Route(request) => self.route_done(request, answer),
            SplitCommand::TeachBulkApply(request) => self.bulk_saved(&request, &answer),
            command => match command.teach_filing() {
                Some(filing) => self.teach_committed(
                    &filing,
                    &answer,
                    matches!(command, SplitCommand::TeachFeedback(_)),
                ),
                None => self.invalid_reply(&command),
            },
        }
    }

    fn reset_done(&mut self, answer: SplitRulesResetResponse) -> UiOutcome {
        self.observe_revisions(answer.view_revision, answer.rules_revision);
        self.page = if self.teach.is_some() {
            Page::Teach
        } else {
            Page::Manage
        };
        self.teach_feedback("Split choices reset.");
        committed(
            "Split choices reset. Review routing rules for the current source.".into(),
            Some(answer.undo_token),
        )
    }

    fn invalid_reply(&mut self, command: &SplitCommand) -> UiOutcome {
        if of_learning(command) {
            return self.learning_failed(command);
        }
        match command {
            SplitCommand::TeachBulkRead(_) | SplitCommand::TeachBulkApply(_) => self.bulk_failed(),
            SplitCommand::TeachRead(_)
            | SplitCommand::TeachApply(_)
            | SplitCommand::TeachFeedback(_) => self.invalidate_teach(),
            SplitCommand::Preview(_) => {
                if let Some(route) = &mut self.route {
                    route.forget_preview();
                }
            }
            _ => {}
        }
        self.error = Some(error_message(SplitErrorCode::InvalidResponse));
        UiOutcome::default()
    }

    fn currently_unavailable_split(&self, split_id: SplitId) -> Option<SplitId> {
        (!self
            .snapshot
            .definitions
            .iter()
            .any(|split| split.id == split_id && split.enabled))
        .then_some(split_id)
    }

    fn put_done(&mut self, request: SplitPutRequest, answer: SplitPutResponse) -> UiOutcome {
        if answer.definition.id != request.definition.id {
            self.error = Some(error_message(SplitErrorCode::InvalidResponse));
            return UiOutcome::default();
        }
        let split_id = answer.definition.id;
        if self.snapshot.revision == request.expected_revision {
            if let Some(existing) = self
                .snapshot
                .definitions
                .iter_mut()
                .find(|split| split.id == answer.definition.id)
            {
                *existing = answer.definition;
            } else if request.create {
                self.selected = Some(answer.definition.id);
                self.snapshot.definitions.push(answer.definition);
            }
            self.snapshot.revision = answer.revision;
        }
        let unavailable_split = self.currently_unavailable_split(split_id);
        self.editor = None;
        self.page = Page::Manage;
        UiOutcome {
            unavailable_split,
            ..committed(saved_message(answer.state).into(), None)
        }
    }

    fn delete_done(
        &mut self,
        request: SplitDeleteRequest,
        answer: SplitDeleteResponse,
    ) -> UiOutcome {
        if self.snapshot.revision == request.expected_revision {
            let mut snapshot = self.snapshot.clone();
            snapshot
                .definitions
                .retain(|split| split.id != request.split_id);
            snapshot.revision = answer.revision;
            // A local delete projection cannot satisfy an outstanding snapshot request.
            let refresh = self.refresh;
            self.refresh(snapshot);
            self.refresh = refresh;
        }
        self.page = Page::Manage;
        UiOutcome {
            unavailable_split: self.currently_unavailable_split(request.split_id),
            ..committed(saved_message(answer.state).into(), None)
        }
    }

    fn reorder_done(
        &mut self,
        request: SplitReorderRequest,
        answer: SplitReorderResponse,
    ) -> UiOutcome {
        if self.snapshot.revision == request.expected_revision {
            self.snapshot
                .definitions
                .sort_by_key(|split| request.split_ids.iter().position(|id| *id == split.id));
            self.snapshot.revision = answer.revision;
        }
        committed(saved_message(answer.state).into(), None)
    }

    fn route_done(&mut self, request: SplitRouteRequest, answer: SplitRouteResponse) -> UiOutcome {
        if !valid_outcomes(&request, &answer.selected_outcomes) {
            self.error = Some(error_message(SplitErrorCode::InvalidResponse));
            return UiOutcome::default();
        }
        let message = routing::precedence_notice(&answer.selected_outcomes)
            .map(|reason| format!("Rule saved. {reason}"))
            .unwrap_or_else(|| {
                if let Some(id) = request.destination_split_id {
                    let name = self
                        .snapshot
                        .definitions
                        .iter()
                        .find(|split| split.id == id)
                        .map_or("split", |split| split.name.as_str());
                    format!(
                        "{} to {name}. Undo",
                        if request.source_split_id.is_some() {
                            "Moved"
                        } else {
                            "Added"
                        }
                    )
                } else {
                    "Removed from this split. Undo".into()
                }
            });
        let message = if self.refresh != Refresh::Current
            || answer.view_revision.0 < self.known_view_revision.0
        {
            "Split choices saved. Refreshing the current result.".into()
        } else {
            message
        };
        self.observe_revisions(answer.view_revision, answer.rules_revision);
        self.page = Page::Manage;
        self.route = None;
        committed(message, Some(answer.undo_token))
    }

    fn preview_done(
        &mut self,
        request: SplitRoutePreviewRequest,
        answer: SplitRoutePreviewResponse,
    ) -> UiOutcome {
        let Some(route) = &mut self.route else {
            return UiOutcome::default();
        };
        let asked = route
            .request(&self.snapshot)
            .as_ref()
            .is_some_and(|current| routing::same_request(current, &request));
        // A changed field made the answer moot. A newer view retired it; the tick renews it.
        if !asked || answer.view_revision.0 < self.known_view_revision.0 {
            return UiOutcome::default();
        }
        if answer.revision != request.expected_revision
            || answer.rules_revision != request.expected_rules_revision
            || !valid_outcomes(&request, &answer.selected_outcomes)
        {
            // The answer describes other choices than the request: show it once, renew nothing.
            route.forget_preview();
            self.error = Some(error_message(SplitErrorCode::InvalidResponse));
            return UiOutcome::default();
        }
        self.known_view_revision = answer.view_revision;
        let wish = route.accept_preview(request, answer);
        self.answer_wish(wish)
    }

    pub(in crate::tui::screens::mail) fn observe_revisions(
        &mut self,
        view: SplitViewRevision,
        rules: RulesRevision,
    ) {
        self.snapshot.rules_revision.0 = self.snapshot.rules_revision.0.max(rules.0);
        self.snapshot.view_revision.0 = self.snapshot.view_revision.0.max(view.0);
        self.known_view_revision.0 = self.known_view_revision.0.max(view.0);
    }

    fn rules_done(
        &mut self,
        request: SplitRulesListRequest,
        answer: SplitRulesListResponse,
    ) -> UiOutcome {
        let reviewing = self.page == Page::Rules
            && self
                .rules
                .as_ref()
                .is_some_and(|(thread, _)| *thread == request.thread);
        let reset_all = self.rules_focus == 0;
        let selected = self.rules_focus.checked_sub(1).and_then(|index| {
            self.resettable_rules()
                .get(index)
                .map(|rule| (rule.split_id, rule.scope, rule.subject.clone()))
        });
        self.open_rules(request.thread, answer);
        if reviewing {
            if self.snapshot.local_routing_ready() {
                let rules = self.resettable_rules();
                self.rules_focus = if reset_all {
                    0
                } else {
                    selected
                        .and_then(|(id, scope, subject)| {
                            rules.iter().position(|rule| {
                                rule.split_id == id
                                    && rule.scope == scope
                                    && rule.subject == subject
                            })
                        })
                        .map_or(rules.len() + 1, |index| index + 1)
                };
            }
            self.error = Some("Routing rules refreshed. Review them before resetting.");
        }
        UiOutcome::default()
    }
}

pub(in crate::tui::screens::mail) fn valid_outcomes(
    request: &SplitRouteRequest,
    outcomes: &[RouteOutcome],
) -> bool {
    outcomes.len() == request.threads.len()
        && request.threads.iter().all(|thread| {
            outcomes
                .iter()
                .filter(|outcome| &outcome.thread == thread)
                .count()
                == 1
        })
}
