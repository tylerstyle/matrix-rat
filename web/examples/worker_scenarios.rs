//! The page's side of the worker's scenarios (`matrix_rat_engine::worker_scenarios`): a module
//! of its own, which `check/scenarios.sh` builds and `check/scenarios.mjs` serves to a browser.
//! The app's page is built from the library, which has none of this.
#![cfg(target_family = "wasm")]

use matrix_rat_engine::worker_scenarios::play;
use wasm_bindgen::prelude::wasm_bindgen;

/// Plays the scenario `name` with the accounts in `cast` (JSON). Resolves to what was seen, and
/// rejects with it if that is not as it should be.
#[wasm_bindgen]
pub async fn play_worker_scenario(name: String, cast: String) -> Result<String, String> {
    std::panic::set_hook(Box::new(|info| {
        // Where, never what: a message can quote what it failed on.
        let place = info
            .location()
            .map(|at| format!("{}:{}", at.file(), at.line()));
        web_sys::console::error_1(&format!("panicked at {}", place.unwrap_or_default()).into());
    }));
    play(&name, &cast).await
}
