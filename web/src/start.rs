//! The module's start (docs/WEB-PHASE-2.md §2, "Start"): the panic hook, the frame
//! check, the top bar, then the font and the shell.

use std::sync::atomic::Ordering;

use wasm_bindgen::prelude::wasm_bindgen;

use crate::shell::{STOPPED, Shell};
use crate::{dom, page, service_worker};

/// Called by wasm-bindgen's loader once the module is instantiated.
#[wasm_bindgen(start)]
pub fn start() {
    install_panic_hook();
    if dom::is_framed() {
        dom::log_kind("refused to run inside another page");
        dom::show_overlay(
            "matrix-rat runs only as a page of its own, not inside another page.",
            None,
        );
        return;
    }
    let version = env!("CARGO_PKG_VERSION");
    dom::set_text(
        "bar-version",
        &page::bar_text(version, dom::meta("preview").as_deref()),
    );
    if !page::wants_demo(&dom::search()) {
        // Step 11: the session (restore, the login screen) starts here. Until then the
        // page says what it can do, rather than offer a login that cannot work.
        dom::show_overlay(
            "This build of matrix-rat runs only the demo: logging in comes later.",
            Some(("Open the demo", &dom::demo_address())),
        );
        return;
    }
    // From here the worker may be registered, even if the start panics (the hook does).
    service_worker::allow_register();
    wasm_bindgen_futures::spawn_local(async {
        // ratzilla measures a cell when the grid is made: in the bundled font.
        dom::fonts_loaded().await;
        // The page's listeners hold the shell from here on, for the page's whole life.
        if let Err(kind) = Shell::start() {
            // The listeners installed before it failed do nothing more.
            STOPPED.store(true, Ordering::Relaxed);
            dom::log_kind(kind);
            dom::show_stopped("matrix-rat could not start.");
            service_worker::on_stopped();
        }
        // After the start, never before it: the worker keeps the build's files for a
        // start without the network, and offers a new build in the bar. Also after a
        // failed start, so a build that mends it can come in.
        service_worker::register();
    });
}

/// A panic ends the module: on wasm32 there is no unwinding, so nothing catches it (not
/// even the `catch_unwind` around matrix-sdk #5416, `matrix::paging`). The hook says
/// where it happened, never what (its message can quote the text it failed on), and the
/// page says that the app stopped and how to start it again. Drafts are in the storage
/// already.
fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        STOPPED.store(true, Ordering::Relaxed);
        match info.location() {
            Some(at) => dom::log_kind(&format!(
                "stopped by a panic at {}:{}",
                page::place(at.file()),
                at.line()
            )),
            None => dom::log_kind("stopped by a panic"),
        }
        dom::show_stopped("matrix-rat stopped.");
        // The bar does not wait for sending to end; a waiting build is still offered.
        service_worker::on_stopped();
    }));
}
