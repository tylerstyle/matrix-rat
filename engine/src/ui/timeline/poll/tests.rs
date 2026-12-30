use crate::images::ImageStore;
use crate::model::{Message, Room, RoomKind};
use crate::theme::Theme;
use crate::ui::hit::HitId;
use crate::ui::timeline::lay::build_rows;

#[test]
fn poll_rows_render_disclosed_undisclosed_and_ended_winners() {
    use crate::model::{PollAnswer, PollInfo};

    let open_undisclosed = Message {
        id: "$p1".into(),
        sender: "alice".into(),
        day: "Today".into(),
        time: "12:00".into(),
        body: "📊 Secret vote?".into(),
        poll: Some(PollInfo {
            question: "Secret vote?".into(),
            disclosed: false,
            max_selections: 2,
            answers: vec![
                PollAnswer {
                    id: "a1".into(),
                    text: "Option A".into(),
                    votes: 4,
                    own: true,
                },
                PollAnswer {
                    id: "a2".into(),
                    text: "Option B".into(),
                    votes: 2,
                    own: false,
                },
            ],
            total_voters: 5,
            ended: false,
            editable: false,
        }),
        ..Message::default()
    };
    let ended_disclosed = Message {
        id: "$p2".into(),
        sender: "bob".into(),
        day: "Today".into(),
        time: "12:05".into(),
        body: "📊 Best editor?".into(),
        poll: Some(PollInfo {
            question: "Best editor?".into(),
            disclosed: true,
            max_selections: 1,
            answers: vec![
                PollAnswer {
                    id: "b1".into(),
                    text: "Helix".into(),
                    votes: 3,
                    own: false,
                },
                PollAnswer {
                    id: "b2".into(),
                    text: "Neovim".into(),
                    votes: 1,
                    own: true,
                },
            ],
            total_voters: 4,
            ended: true,
            editable: false,
        }),
        ..Message::default()
    };
    let room = Room {
        messages: vec![open_undisclosed, ended_disclosed],
        ..Room::new("!r:example.org", "test", RoomKind::Room)
    };
    let theme = Theme::builtin(crate::theme::DEFAULT_THEME).unwrap();
    let images = ImageStore::new(crate::images::Graphics::off());
    let rows = build_rows(&room, 72, &theme, None, &images);

    let p1_text: Vec<String> = rows
        .iter()
        .filter(|r| r.source == 0)
        .map(|r| {
            r.line
                .spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect();
    // Open undisclosed poll marks own vote (`[✓]`), states `undisclosed · up to 2`,
    // and NEVER leaks vote counts, percentages, bars, or voter counts.
    assert!(p1_text.iter().any(|l| l.contains("📊 Secret vote?")));
    assert!(p1_text.iter().any(|l| l.contains("[✓] Option A")));
    assert!(p1_text.iter().any(|l| l.contains("[ ] Option B")));
    assert!(
        p1_text
            .iter()
            .any(|l| l.contains("undisclosed · up to 2 · results hidden until ended"))
    );
    for line in &p1_text {
        assert!(!line.contains('%'), "leaked pct in {line}");
        assert!(!line.contains('█'), "leaked bar in {line}");
        assert!(!line.contains("voter"), "leaked voters in {line}");
    }
    // Open poll answers are clickable.
    assert!(
        rows.iter()
            .any(|r| r.hits.iter().any(|h| h.2 == HitId::PollAnswer(0, 0)))
    );
    assert!(
        rows.iter()
            .any(|r| r.hits.iter().any(|h| h.2 == HitId::PollAnswer(0, 1)))
    );

    let p2_text: Vec<String> = rows
        .iter()
        .filter(|r| r.source == 1)
        .map(|r| {
            r.line
                .spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect();
    // Ended disclosed poll shows counts, bars, winner star (`★`), and is not clickable.
    assert!(
        p2_text
            .iter()
            .any(|l| l.contains("Helix") && l.contains("3 (75%) ★"))
    );
    assert!(
        p2_text
            .iter()
            .any(|l| l.contains("● Neovim") && l.contains("1 (25%)"))
    );
    assert!(
        p2_text
            .iter()
            .any(|l| l.contains("ended · disclosed · single choice · 4 voters"))
    );
    assert!(!rows.iter().any(|r| {
        r.hits
            .iter()
            .any(|h| matches!(h.2, HitId::PollAnswer(1, _)))
    }));
}
