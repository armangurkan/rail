//! The route window while Rail renews its preview: snapshots at the brief's sizes, rows that do
//! not move between the states, and frames smaller than the window.

use super::*;

/// The modal pair, the compact boundary and the small route size of the brief.
const SIZES: [(u16, u16); 4] = [(90, 24), (150, 40), (60, 18), (40, 10)];
const TINY: [(u16, u16); 6] = [(0, 0), (1, 1), (1, 3), (3, 3), (2, 2), (40, 3)];

fn current() -> SplitUi {
    let mut ui = sender_route();
    shown(&mut ui, 1, 4);
    ui
}

fn updating() -> SplitUi {
    let mut ui = current();
    retire(&mut ui, 2);
    ui
}

fn due_now() -> SplitUi {
    let mut ui = sender_route();
    due(&mut ui);
    ui
}

fn running() -> SplitUi {
    let mut ui = due_now();
    preview_ticket(ui.renew_preview(0));
    ui
}

fn kept() -> SplitUi {
    let mut ui = updating();
    assert!(enter(&mut ui).is_none());
    ui
}

/// Enter kept while Rail's renewal runs.
fn kept_running() -> SplitUi {
    let mut ui = running();
    assert!(enter(&mut ui).is_none());
    ui
}

/// The renewal answered 12 where the user had seen 4.
fn changed_number() -> SplitUi {
    let mut ui = due_now();
    let ticket = preview_ticket(ui.renew_preview(0));
    assert!(enter(&mut ui).is_none());
    assert!(ui.finish(ticket, Ok(answer(2, 12))).effect.is_none());
    ui
}

fn unchosen() -> SplitUi {
    let mut ui = ui();
    assert!(ui.open_route(vec![thread(1)], Some(id(1)), Some(rules())));
    ui.route_mut().unwrap().focus = RouteFocus::Submit;
    ui
}

fn states() -> Vec<(&'static str, SplitUi)> {
    vec![
        ("current", current()),
        ("updating", updating()),
        ("kept", kept()),
        ("changed", changed_number()),
        ("unchosen", unchosen()),
    ]
}

fn render(ui: &SplitUi, width: u16, height: u16, icons: Icons) -> String {
    snapshot(width, height, |frame| {
        ui.view(frame, frame.area(), &Theme::default(), icons);
    })
}

#[test]
fn split_renewal_window_snapshots() {
    for (width, height) in SIZES {
        for (name, icons) in [("ascii", Icons::Ascii), ("unicode", Icons::Unicode)] {
            let combined = states()
                .into_iter()
                .map(|(state, ui)| format!("{state}\n{}", render(&ui, width, height, icons)))
                .collect::<Vec<_>>()
                .join("\n\n");
            insta::assert_snapshot!(
                format!("split_preview_renewal_{name}_{width}x{height}"),
                combined
            );
        }
    }
}

fn row_of(frame: &str, needle: &str) -> Option<usize> {
    frame.lines().position(|line| line.contains(needle))
}

fn assert_same_rows(frames: &[String], needles: &[&str], size: (u16, u16)) {
    for needle in needles {
        let rows: Vec<_> = frames.iter().map(|frame| row_of(frame, needle)).collect();
        assert!(
            rows[0].is_some() && rows.iter().all(|row| *row == rows[0]),
            "{needle:?} moved at {size:?}: {rows:?}\n{}",
            frames.join("\n\n")
        );
    }
}

/// From the current preview through its renewal (S2 to S5) no row moves. A row the user's own
/// Enter adds below the control (S6) may scroll the compact viewport, but not the boxed window.
#[test]
fn split_renewal_rows_below_the_number_do_not_move() {
    let needles = [
        "Preview: 4 conversations",
        "> ",
        "Other split choices",
        "Tab: scope/actions",
    ];
    for (width, height) in SIZES {
        let frames: Vec<_> = [current(), updating(), due_now(), running()]
            .iter()
            .map(|ui| render(ui, width, height, Icons::Ascii))
            .collect();
        assert_same_rows(&frames, &needles, (width, height));
    }
    for (width, height) in [(90, 24), (150, 40)] {
        let frames: Vec<_> = [current(), kept(), kept_running()]
            .iter()
            .map(|ui| render(ui, width, height, Icons::Ascii))
            .collect();
        assert_same_rows(&frames, &needles[..3], (width, height));
    }
}

#[test]
fn split_renewal_window_survives_frames_smaller_than_its_border() {
    let mut all = states();
    all.extend([("due", due_now()), ("running", running())]);
    for (_, ui) in &all {
        for (width, height) in TINY {
            for icons in [Icons::Ascii, Icons::Unicode] {
                let _ = render(ui, width, height, icons);
            }
        }
    }
}
