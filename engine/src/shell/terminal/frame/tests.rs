use ratatui::Terminal;
use ratatui::widgets::Paragraph;

use super::super::modes::restore_modes_to;
use crate::shell::terminal::FrameWriter;

/// A7-1 (Finding #1): a panic inside `terminal.draw(...)` after queuing
/// `BeginSynchronizedUpdate` when the cursor is hidden MUST NOT flush `\x1b[?2026h` or
/// `\x1b[?25h` during `ratatui::Terminal::drop` (`show_cursor()` -> `execute!`).
#[test]
fn frame_writer_discards_buffered_begin_sync_update_on_panic_after_restore() {
    use std::io::{self, Write};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use ratatui::TerminalOptions;
    use ratatui::Viewport;

    #[derive(Clone, Default)]
    struct SharedSink(Arc<Mutex<Vec<u8>>>);
    impl Write for SharedSink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    // Exercise a real `Terminal<TermBackend<FrameWriter<_>>>`:
    // 1. Render one frame without setting a cursor (so ratatui marks `hidden_cursor = true`
    //    and its `Drop` will call `backend.show_cursor()` -> `execute!` -> `flush()`).
    // 2. Queue `BeginSynchronizedUpdate` + `SetTitle("stale")` for the next frame.
    // 3. Simulate the panic hook calling `restore()` (clearing `active`) right before
    //    panicking inside `terminal.draw(...)` with `terminal` moved into `catch_unwind`.
    let sink = SharedSink::default();
    let active = Arc::new(AtomicBool::new(true));
    let restore_sink = sink.clone();
    let restore_active = Arc::clone(&active);
    let inspect_sink = sink.clone();

    let out = FrameWriter::with_active_flag(64 * 1024, sink, Arc::clone(&active));
    let mut terminal = Terminal::with_options(
        crate::shell::terminal::TermBackend::new(out),
        TerminalOptions {
            viewport: Viewport::Fixed(ratatui::layout::Rect::new(0, 0, 20, 4)),
        },
    )
    .unwrap();
    // Frame 1: no cursor position -> ratatui hides cursor so `Terminal::drop` will try
    // to emit `Show` (`\x1b[?25h`) and flush `FrameWriter` when dropped.
    terminal
        .draw(|f| f.render_widget(Paragraph::new("frame 1"), f.area()))
        .unwrap();
    inspect_sink.0.lock().unwrap().clear();

    let restore_end = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let record_restore_end = Arc::clone(&restore_end);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        crossterm::queue!(
            terminal.backend_mut(),
            crossterm::terminal::BeginSynchronizedUpdate,
            crossterm::terminal::SetTitle("stale")
        )
        .unwrap();
        let _ = terminal.draw(|_frame| {
            // Panic hook runs *before* stack unwinding drops `terminal`.
            restore_active.store(false, Ordering::SeqCst);
            let mut hook_out = restore_sink.clone();
            restore_modes_to(&mut hook_out, false, false, "");
            record_restore_end.store(restore_sink.0.lock().unwrap().len(), Ordering::SeqCst);
            panic!("simulated ui::draw panic");
        });
    }));
    assert!(caught.is_err());

    let emitted = String::from_utf8(inspect_sink.0.lock().unwrap().clone()).unwrap();
    let after_restore = restore_end.load(Ordering::SeqCst);
    let end_sync = emitted
        .find("\x1b[?2026l")
        .expect("restore emitted EndSynchronizedUpdate");
    assert!(
        emitted.contains("\x1b[?1049l"),
        "restore emitted LeaveAlternateScreen"
    );
    assert_eq!(
        &emitted[after_restore..],
        "",
        "Terminal::drop leaked bytes after restore(): {:?}",
        &emitted[after_restore..]
    );
    assert!(
        !emitted[end_sync..].contains("\x1b[?2026h"),
        "BeginSynchronizedUpdate flushed after EndSynchronizedUpdate: {emitted:?}"
    );
    assert!(
        !emitted.contains("\x1b[?2026h"),
        "unflushed BeginSynchronizedUpdate must be discarded on drop: {emitted:?}"
    );
    assert!(
        !emitted.contains("stale"),
        "unflushed SetTitle must be discarded on drop: {emitted:?}"
    );

    // Normal complete frames flush all buffered bytes cleanly when active.
    let ok_sink = SharedSink::default();
    let ok_active = Arc::new(AtomicBool::new(true));
    {
        let mut out = FrameWriter::with_active_flag(64 * 1024, ok_sink.clone(), ok_active);
        crossterm::queue!(out, crossterm::terminal::BeginSynchronizedUpdate).unwrap();
        out.write_all(b"CELLS").unwrap();
        crossterm::queue!(out, crossterm::terminal::EndSynchronizedUpdate).unwrap();
        out.flush().unwrap();
    }
    let ok_text = String::from_utf8(ok_sink.0.lock().unwrap().clone()).unwrap();
    assert!(
        ok_text.contains("\x1b[?2026hCELLS\x1b[?2026l"),
        "{ok_text:?}"
    );
}

#[test]
fn synchronized_frame_tail_brackets_cleanup_and_title_before_end_marker() {
    let mut buf: Vec<u8> = Vec::new();
    crossterm::queue!(&mut buf, crossterm::terminal::BeginSynchronizedUpdate).unwrap();
    buf.extend_from_slice(b"FRAME");
    crate::shell::terminal::write_frame_tail(
        &mut crate::shell::terminal::TermBackend::new(&mut buf),
        "\x1b_Ga=d,d=I,i=7\x1b\\",
        Some("matrix-rat (2)"),
        true,
    )
    .unwrap();
    let text = String::from_utf8(buf).unwrap();
    let begin = text.find("\x1b[?2026h").expect("BeginSynchronizedUpdate");
    let frame = text.find("FRAME").expect("frame");
    let cleanup = text.find("\x1b_Ga=d,d=I,i=7\x1b\\").expect("kitty cleanup");
    let title = text.find("matrix-rat (2)").expect("window title");
    let end = text.find("\x1b[?2026l").expect("EndSynchronizedUpdate");
    assert!(begin < frame && frame < cleanup && cleanup < title && title < end);

    // With title inactive, title is omitted while EndSynchronizedUpdate still lands.
    let mut no_title: Vec<u8> = Vec::new();
    crate::shell::terminal::write_frame_tail(
        &mut crate::shell::terminal::TermBackend::new(&mut no_title),
        "",
        Some("matrix-rat (2)"),
        false,
    )
    .unwrap();
    let no_title = String::from_utf8(no_title).unwrap();
    assert!(!no_title.contains("matrix-rat (2)"));
    assert!(no_title.contains("\x1b[?2026l"));
}
