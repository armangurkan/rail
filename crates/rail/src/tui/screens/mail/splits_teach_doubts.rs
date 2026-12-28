//! Mail about which Jev and a lesson from similar mail disagree: the order of the splits in the
//! window, and the way to the next mail that waits for an answer.

use super::*;

impl SplitUi {
    /// What hints to Jev did for this mail. A window that opens without a split of its own starts
    /// at the first doubt.
    pub(in crate::tui::screens::mail) fn set_hints(
        &mut self,
        hints: BTreeMap<SplitId, HintSeen>,
        starts_at_a_doubt: bool,
    ) {
        let Some(teach) = &mut self.teach else {
            return;
        };
        let doubts = hints
            .iter()
            .filter(|(_, seen)| seen.doubts_lesson.is_some());
        teach.doubted = doubts.map(|(split, _)| *split).collect();
        teach.hints = hints;
        let first = self.teach_order().first().map(|split| split.id);
        if let Some(teach) = &mut self.teach
            && starts_at_a_doubt
            && first.is_some_and(|first| teach.doubted.contains(&first))
        {
            teach.selected = first;
        }
    }

    /// The enabled splits, first those with a doubt when the window opened. No row changes its
    /// place while a person answers.
    pub(in crate::tui::screens::mail::splits) fn teach_order(&self) -> Vec<&SplitDefinition> {
        let doubted = self.teach.as_ref().map(|teach| &teach.doubted);
        let enabled = self
            .snapshot
            .definitions
            .iter()
            .filter(|split| split.enabled);
        let mut order: Vec<_> = enabled.collect();
        order.sort_by_key(|split| !doubted.is_some_and(|first| first.contains(&split.id)));
        order
    }

    pub(super) fn move_teach(&mut self, backwards: bool) {
        let ids: Vec<_> = self.teach_order().iter().map(|split| split.id).collect();
        let Some(teach) = self.teach.as_mut().filter(|_| !ids.is_empty()) else {
            return;
        };
        let index = ids.iter().position(|id| Some(*id) == teach.selected);
        let next = match (index, backwards) {
            (Some(at), true) => (at + ids.len() - 1) % ids.len(),
            (Some(at), false) => (at + 1) % ids.len(),
            (None, true) => ids.len() - 1,
            (None, false) => 0,
        };
        teach.selected = Some(ids[next]);
    }

    /// A choice is on its way to the daemon.
    pub(in crate::tui::screens::mail::splits) fn saves_teach_choice(&self) -> bool {
        self.pending.as_ref().is_some_and(|work| {
            matches!(
                work.command,
                SplitCommand::TeachApply(_) | SplitCommand::TeachFeedback(_)
            )
        })
    }

    /// How many other conversations wait for an answer, and the first of them. The window does not
    /// leave a choice that is on its way.
    pub(in crate::tui::screens::mail) fn next_waiting(
        &self,
    ) -> Option<(u32, &WaitingConversation)> {
        let open = self.teach_thread()?;
        if self.example_prompt_open() || self.saves_teach_choice() {
            return None;
        }
        let waiting = &self.snapshot.waiting;
        let mut others = waiting.first.iter().filter(|mail| mail.thread != *open);
        let next = others.next()?;
        let named = 1 + others.count();
        // The list names only the newest mail, and it can be older than the window.
        let teach = self.teach.as_ref()?;
        let doubted = teach
            .hints
            .values()
            .any(|seen| seen.doubts_lesson.is_some());
        let open_waits = doubted || named < waiting.first.len();
        let total = waiting.total.saturating_sub(u32::from(open_waits));
        Some((total.max(u32::try_from(named).unwrap_or(u32::MAX)), next))
    }

    pub(super) fn teach_next(&self) -> UiOutcome {
        UiOutcome {
            teach: self.next_waiting().map(|(_, next)| next.clone()),
            ..UiOutcome::default()
        }
    }
}
