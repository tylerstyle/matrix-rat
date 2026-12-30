//! Every stage of the archive and of the summary names `Esc` in its hint line, where a
//! click or a tap takes it: found by the fuzzer, which met an archive that had failed and
//! said "Enter close" only.

use super::*;
use crate::ui::hit::HitId;

/// Every stage of an archive. A new one is missed by the match, which the compiler sees.
fn archive_stages() -> Vec<ArchiveStage> {
    let stages = vec![
        ArchiveStage::Asking,
        ArchiveStage::Running {
            request: 1,
            loaded: 7,
        },
        ArchiveStage::Done {
            place: ArchivePlace::Download("plans.md".to_owned()),
            messages: 7,
            cut: None,
        },
        ArchiveStage::Failed("the server did not answer in time".to_owned()),
    ];
    for stage in &stages {
        match stage {
            ArchiveStage::Asking
            | ArchiveStage::Running { .. }
            | ArchiveStage::Done { .. }
            | ArchiveStage::Failed(_) => {}
        }
    }
    stages
}

/// Every stage of a summary, as [`archive_stages`].
fn catch_up_stages() -> Vec<CatchUpStage> {
    let stages = vec![
        CatchUpStage::Collecting {
            request: 1,
            loaded: 7,
        },
        CatchUpStage::Asking {
            text: "what was said".to_owned(),
            messages: 7,
        },
        CatchUpStage::Summarising {
            run: 1,
            messages: 7,
            cut: false,
            of: Of::Unread,
        },
        CatchUpStage::Done {
            summary: "they agreed".to_owned(),
            messages: 7,
            cut: false,
            of: Of::Unread,
        },
        CatchUpStage::Nothing,
        CatchUpStage::NothingInNewest,
        CatchUpStage::Failed("the command ended with an error".to_owned()),
    ];
    for stage in &stages {
        match stage {
            CatchUpStage::Collecting { .. }
            | CatchUpStage::Asking { .. }
            | CatchUpStage::Summarising { .. }
            | CatchUpStage::Done { .. }
            | CatchUpStage::Nothing
            | CatchUpStage::NothingInNewest
            | CatchUpStage::Failed(_) => {}
        }
    }
    stages
}

/// Opens the window `action` opens and sets it to a stage with `set`: its hint line has an
/// `Esc` to click, on a wide and on a narrow screen, and `Esc` closes it.
fn shows_esc(action: Action, what: &str, set: impl Fn(&mut Popup)) {
    for (width, height) in [(80, 24), (41, 12), (30, 10)] {
        let (mut app, _commands) = app();
        with_command(&mut app);
        app.active = 1;
        app.perform(action);
        let Some(Modal::Collect(popup)) = &mut app.modal else {
            panic!("{what}: no window at {width}x{height}");
        };
        set(popup);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
        assert!(
            app.hits.rect_of(HitId::PopupEscape).is_some(),
            "{what} at {width}x{height} shows no Esc: {}",
            terminal.backend()
        );
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none(), "{what}: Esc leaves the window open");
    }
}

#[test]
fn every_stage_of_an_archive_shows_esc() {
    for (at, stage) in archive_stages().into_iter().enumerate() {
        shows_esc(Action::ArchiveRoom, &format!("archive {at}"), |popup| {
            if let Popup::Archive(popup) = popup {
                popup.stage = stage.clone();
            }
        });
    }
}

#[test]
fn every_stage_of_a_summary_shows_esc() {
    for (at, stage) in catch_up_stages().into_iter().enumerate() {
        shows_esc(Action::CatchUp, &format!("summary {at}"), |popup| {
            if let Popup::CatchUp(popup) = popup {
                popup.stage = stage.clone();
            }
        });
    }
}
