//! Every stage of the archive and of the summary names `Esc` in its hint line, where a
//! click or a tap takes it: found by the fuzzer, which met an archive that had failed and
//! said "Enter close" only.

use super::*;
use crate::platform::Platform;
use crate::ui::hit::HitId;

/// A function that gives every stage once. The compiler asks for a line for each: its
/// pattern (one stage each) and a sample of it.
macro_rules! every_stage {
    ($name:ident: $kind:ty, $($stage:pat_param => $sample:expr,)*) => {
        fn $name() -> Vec<$kind> {
            let _complete = |stage: $kind| match stage {
                $($stage => {})*
            };
            vec![$({
                let sample = $sample;
                assert!(matches!(sample, $stage), "a sample of another stage");
                sample
            }),*]
        }
    };
}

every_stage! {
    archive_stages: ArchiveStage,
    ArchiveStage::Asking => ArchiveStage::Asking,
    ArchiveStage::Running { .. } => ArchiveStage::Running {
        request: 1,
        loaded: 7,
    },
    ArchiveStage::Done { .. } => ArchiveStage::Done {
        place: ArchivePlace::Download("plans.md".to_owned()),
        messages: 7,
        cut: None,
    },
    ArchiveStage::Failed(_) => {
        ArchiveStage::Failed("the server did not answer in time".to_owned())
    },
}

every_stage! {
    catch_up_stages: CatchUpStage,
    CatchUpStage::Collecting { .. } => CatchUpStage::Collecting {
        request: 1,
        loaded: 7,
    },
    CatchUpStage::Asking { .. } => CatchUpStage::Asking {
        text: "what was said".to_owned(),
        messages: 7,
    },
    CatchUpStage::Summarising { .. } => CatchUpStage::Summarising {
        run: 1,
        messages: 7,
        cut: false,
        of: Of::Unread,
    },
    CatchUpStage::Done { .. } => CatchUpStage::Done {
        summary: "they agreed".to_owned(),
        messages: 7,
        cut: false,
        of: Of::Unread,
    },
    CatchUpStage::Nothing => CatchUpStage::Nothing,
    CatchUpStage::NothingInNewest => CatchUpStage::NothingInNewest,
    CatchUpStage::Failed(_) => {
        CatchUpStage::Failed("the command ended with an error".to_owned())
    },
}

/// Opens the window `action` opens and sets it to a stage with `set`: its hint line has an
/// `Esc` to click, down to a screen too narrow for the whole line, and `Esc` closes it.
fn shows_esc(platform: Platform, action: Action, what: &str, set: impl Fn(&mut Popup)) {
    for (width, height) in [(80, 24), (41, 12), (30, 10), (23, 10)] {
        let (mut app, _commands) = app();
        app.set_platform(platform);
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
    for platform in [Platform::Terminal, Platform::Browser] {
        for (at, stage) in archive_stages().into_iter().enumerate() {
            let what = format!("archive {at}, {platform:?}");
            shows_esc(platform, Action::ArchiveRoom, &what, |popup| match popup {
                Popup::Archive(popup) => popup.stage = stage.clone(),
                Popup::CatchUp(_) => panic!("{what}: the window of a summary"),
            });
        }
    }
}

/// In the terminal, which alone runs the summary command.
#[test]
fn every_stage_of_a_summary_shows_esc() {
    for (at, stage) in catch_up_stages().into_iter().enumerate() {
        let what = format!("summary {at}");
        shows_esc(
            Platform::Terminal,
            Action::CatchUp,
            &what,
            |popup| match popup {
                Popup::CatchUp(popup) => popup.stage = stage.clone(),
                Popup::Archive(_) => panic!("{what}: the window of an archive"),
            },
        );
    }
}
