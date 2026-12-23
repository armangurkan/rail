//! The route window while Rail renews its preview: the number marked as updating, a readiness
//! slot of one row, the main control's label, and the status row beside that control.

use super::super::routing::{LastPreview, NO_SPLIT};
use super::{
    REFRESHING, Refresh, RouteFocus, Row, SplitScope, SplitUi, Theme, plain, text, wrapped,
};

const KEPT: &str = "Kept: Rail applies this when the update shows the same number.";
const CHANGED: &str = "The number changed. Enter applies the new number.";

fn current_text(affected: u64) -> String {
    format!("Preview: {affected} conversations affected.")
}

fn updating_text(affected: u64) -> String {
    format!("{} Updating...", current_text(affected))
}

/// The current number, padded to the height of its updating form at this width, so the rows
/// below stay where they are while Rail renews it.
pub(super) fn current_rows(rows: &mut Vec<Row>, affected: u64, width: usize, theme: &Theme) {
    let start = rows.len();
    wrapped(rows, &current_text(affected), width, theme.text);
    let height = text::wrap(&text::escape(&updating_text(affected)), width).len();
    while rows.len() < start + height {
        plain(rows, "", theme.muted);
    }
}

/// The last number, never drawn like a current one, with the reason that came with it.
pub(super) fn updating_rows(rows: &mut Vec<Row>, last: LastPreview, width: usize, theme: &Theme) {
    wrapped(rows, &updating_text(last.affected), width, theme.muted);
    if let Some(reason) = last.reason {
        wrapped(rows, reason, width, theme.muted);
    }
}

impl SplitUi {
    pub(super) fn route_label(&self) -> &'static str {
        let Some(route) = &self.route else {
            return "Move";
        };
        if self.route_needs_preview() && !self.route_takes_wish() {
            "Preview"
        } else if route.remove_only {
            "Remove"
        } else if route.source.is_some() {
            "Move"
        } else {
            "Add"
        }
    }

    pub(super) fn route_usable(&self) -> bool {
        self.route_takes_wish()
            || (!self.closed
                && self.pending.is_none()
                && self.refresh == Refresh::Current
                && self
                    .route
                    .as_ref()
                    .is_some_and(|route| route.request(&self.snapshot).is_some()))
    }

    /// One row between Cancel and the main control for a broad scope, so the control does not
    /// move while Rail renews the preview. A first preview keeps its readiness rows as before.
    pub(super) fn route_readiness_rows(&self, rows: &mut Vec<Row>, theme: &Theme) {
        let start = rows.len();
        if self.route_takes_wish() {
            if self.refresh.blocks(false) {
                plain(rows, REFRESHING, theme.muted);
            }
        } else {
            self.readiness_rows(rows, theme);
        }
        let broad = self
            .route
            .as_ref()
            .is_some_and(|route| route.scope != SplitScope::Conversation);
        if broad && rows.len() == start {
            plain(rows, "", theme.muted);
        }
    }

    /// What Enter will do with a kept wish, that the number changed, or why the control waits.
    pub(super) fn route_status_rows(&self, rows: &mut Vec<Row>, width: usize, theme: &Theme) {
        let Some(route) = &self.route else {
            return;
        };
        if route.renewal.wish.is_some() {
            wrapped(rows, KEPT, width, theme.muted);
        } else if route.renewal.changed {
            wrapped(rows, CHANGED, width, theme.text);
        } else if let Some(reason) = self.route_blocker() {
            wrapped(rows, reason, width, theme.muted);
        }
    }

    /// The reason for an unavailable main control that the readiness rows do not give.
    fn route_blocker(&self) -> Option<&'static str> {
        let route = self.route.as_ref()?;
        if self.closed || self.pending.is_some() || self.refresh != Refresh::Current {
            return None;
        }
        if route.request(&self.snapshot).is_some() {
            return None;
        }
        let reason = route.missing(&self.snapshot);
        // In Find destination the user is choosing the split; the field itself asks for it.
        (reason != NO_SPLIT || route.focus != RouteFocus::Destination).then_some(reason)
    }
}
