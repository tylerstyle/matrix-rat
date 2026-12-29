//! Files that the user picks, or drops on the page. What becomes of them is in `crate::files_dom`.

use std::rc::Rc;

use web_sys::{Document, Event};

use crate::files_dom;
use crate::listener::{NotAdded, on, with};
use crate::shell::Shell;

pub(super) fn install(shell: &Rc<Shell>, document: &Document) -> Result<(), NotAdded> {
    // Hidden file picker (step 16): chosen files are read into `App::on_files_for`, cancel
    // resets the input and leaves the app as it was.
    let picker = shell.files().picker();
    on(
        picker,
        "change",
        with(shell, |shell, _: &Event| files_dom::on_picker_change(shell)),
    )?;
    on(
        picker,
        "cancel",
        with(shell, |shell, _: &Event| files_dom::on_picker_cancel(shell)),
    )?;
    // Step 16: drops anywhere on the page always prevent navigation while the app runs;
    // dropped files go to `App::on_files_for` and drops without files (links, text) are
    // ignored.
    for kind in ["dragenter", "dragover"] {
        on(document, kind, with(shell, files_dom::drag_over))?;
    }
    on(document, "drop", with(shell, files_dom::drop_files))
}
