//! Asking the terminal what it can draw, and what the environment says about it.

use std::time::Duration;

use super::{Graphics, Protocol};
use crate::config::ImageMode;
use crate::shell::terminal::termquery;

/// How long the terminal gets to answer the question about what it can draw.
const QUERY_TIMEOUT: Duration = Duration::from_millis(1000);

impl Graphics {
    /// Asks the terminal what it can do (see [`termquery`] for when this may
    /// run). Takes at most [`QUERY_TIMEOUT`]; without an answer it falls back to
    /// half blocks for graphics. When `probe_appearance` is true, colour-scheme and
    /// background probes are batched into the same round-trip (or run alone when
    /// graphics probing is disabled). Whether the terminal draws text larger is asked in
    /// that round-trip too, whatever is said about pictures, but never in a multiplexer.
    ///
    /// Only kitty's protocol with Unicode placeholders is used for real graphics: its
    /// pictures live in ordinary cells, so they cannot be left behind or painted over
    /// popups. Terminals that only do sixel or the iTerm2 protocol get half blocks, and
    /// so does everything inside a multiplexer.
    pub fn detect_with_term(
        mode: ImageMode,
        probe_appearance: bool,
    ) -> (Self, Option<termquery::Reply>) {
        // Larger text does not get through a multiplexer either: it knows nothing of it,
        // and would draw over it.
        let sizing = !in_multiplexer();
        let probe_graphics =
            matches!(mode, ImageMode::Auto) && !in_multiplexer() && !placeholders_broken();
        if !probe_graphics {
            let graphics = match mode {
                ImageMode::Off => Self::off(),
                ImageMode::Halfblocks => Self::halfblocks(),
                ImageMode::Auto if in_multiplexer() => {
                    tracing::info!("images: inside a terminal multiplexer, using half blocks");
                    Self::halfblocks()
                }
                ImageMode::Auto => {
                    tracing::info!(
                        "images: this terminal's kitty placeholders are unreliable, using half blocks"
                    );
                    Self::halfblocks()
                }
            };
            let reply = if probe_appearance {
                let order = if in_screen() {
                    termquery::Order::ColourMayBeLast
                } else {
                    termquery::Order::AsAsked
                };
                let reply = termquery::ask_appearance(sizing, order, QUERY_TIMEOUT);
                if let Some(reply) = reply {
                    tracing::info!(?reply, "appearance: terminal queried");
                }
                reply
            } else {
                termquery::ask_keyboard(sizing, QUERY_TIMEOUT)
            };
            return (graphics, reply);
        }
        let reply = if probe_appearance {
            termquery::ask(sizing, QUERY_TIMEOUT)
        } else {
            termquery::ask_graphics(sizing, QUERY_TIMEOUT)
        };
        let Some(reply) = reply else {
            return (Self::halfblocks(), None);
        };
        let graphics = Self::from_reply(reply, termquery::cell_from_window());
        tracing::info!(?reply, ?graphics, "images: terminal queried");
        (graphics, Some(reply))
    }

    /// `window_cell`: the cell size the system reports, for terminals that do not
    /// answer that part.
    fn from_reply(reply: termquery::Reply, window_cell: Option<(u16, u16)>) -> Self {
        if reply.placeholders_broken {
            return Self::halfblocks();
        }
        match (reply.kitty, reply.cell.or(window_cell)) {
            (true, Some(font)) => Self {
                protocol: Some(Protocol::Kitty {
                    compress: reply.compression,
                    animate: reply.animation,
                }),
                font,
            },
            // No graphics, no answer in time, or no way to size a picture.
            _ => Self::halfblocks(),
        }
    }
}

/// WezTerm and Konsole answer the kitty graphics check but do not place pictures
/// through Unicode placeholders correctly. WezTerm also stores the frames of an animation
/// without ever playing them, which no question finds out. Neither is asked about
/// pictures at all. Over SSH these variables do not come along: there it is the name they
/// answer that says it ([`termquery::Reply::placeholders_broken`]).
pub(crate) fn placeholders_broken() -> bool {
    known_broken(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

/// [`placeholders_broken`], for an environment in which `set` says what is there.
fn known_broken(set: impl Fn(&str) -> bool) -> bool {
    set("WEZTERM_EXECUTABLE") || set("KONSOLE_VERSION")
}

pub(crate) fn in_multiplexer() -> bool {
    let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    let term = std::env::var("TERM").unwrap_or_default();
    set("TMUX")
        || set("ZELLIJ")
        || set("STY")
        || term.starts_with("tmux")
        || term.starts_with("screen")
        || std::env::var("TERM_PROGRAM").is_ok_and(|program| program == "tmux")
}

/// Whether this may be GNU screen, which gives its answers out of order
/// (see [`termquery::Order`]).
fn in_screen() -> bool {
    may_be_screen(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
}

/// [`in_screen`], for an environment in which `get` says what is there. Over SSH only
/// `TERM` comes along, and some have tmux say `screen` there: then it is waited for the
/// same way, which costs nothing where the colour is answered.
fn may_be_screen(get: impl Fn(&str) -> Option<String>) -> bool {
    // The one inside the other: the inner one sets its own TERM.
    let term = get("TERM").unwrap_or_default();
    if term.starts_with("tmux") {
        return false;
    }
    term.starts_with("screen") || get("STY").is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_is_known_by_its_variable_or_by_its_term() {
        let known = |set: &[(&str, &str)]| {
            may_be_screen(|name| {
                let (_, value) = set.iter().find(|(is, _)| *is == name)?;
                Some((*value).to_owned())
            })
        };
        assert!(known(&[
            ("STY", "123.pts-0.host"),
            ("TERM", "screen.xterm-256color")
        ]));
        // Told to call itself something else, and over SSH, where only TERM comes along.
        assert!(known(&[
            ("STY", "123.pts-0.host"),
            ("TERM", "xterm-256color")
        ]));
        assert!(known(&[("TERM", "screen-256color")]));
        // tmux, also when it was started from within screen.
        assert!(!known(&[("TMUX", "/tmp/s,1,0"), ("TERM", "tmux-256color")]));
        assert!(!known(&[
            ("STY", "123.pts-0.host"),
            ("TERM", "tmux-256color")
        ]));
        assert!(!known(&[("ZELLIJ", "0"), ("TERM", "xterm-kitty")]));
        assert!(!known(&[]));
    }

    #[test]
    fn terminal_answers_decide_how_pictures_are_drawn() {
        use crate::shell::terminal::termquery::Reply;
        let kitty = Reply {
            kitty: true,
            compression: true,
            animation: true,
            cell: Some((9, 18)),
            complete: true,
            ..Reply::default()
        };
        assert_eq!(
            Graphics::from_reply(kitty, Some((7, 14))),
            Graphics {
                protocol: Some(Protocol::Kitty {
                    compress: true,
                    animate: true,
                }),
                font: (9, 18)
            }
        );
        // One that shows pictures, but has no frames for them.
        let still = Reply {
            animation: false,
            ..kitty
        };
        assert!(Graphics::from_reply(kitty, None).animates());
        assert!(!Graphics::from_reply(still, None).animates());
        assert!(!Graphics::halfblocks().animates() && !Graphics::off().animates());
        // The cell size may come from the system instead.
        let no_cell = Reply {
            cell: None,
            ..kitty
        };
        assert_eq!(Graphics::from_reply(no_cell, Some((7, 14))).font, (7, 14));
        // Without any size a picture cannot be laid out; without kitty or without an
        // answer (the timeout) it is half blocks.
        assert_eq!(Graphics::from_reply(no_cell, None), Graphics::halfblocks());
        let plain = Reply {
            kitty: false,
            ..kitty
        };
        assert_eq!(Graphics::from_reply(plain, None), Graphics::halfblocks());
        assert_eq!(
            Graphics::from_reply(Reply::default(), Some((7, 14))),
            Graphics::halfblocks()
        );
        // One that takes all of it and draws it wrong, by the name it answered.
        let wezterm = Reply {
            placeholders_broken: true,
            ..kitty
        };
        assert_eq!(Graphics::from_reply(wezterm, None), Graphics::halfblocks());
    }

    /// WezTerm would answer the question for frames with OK twice, and play nothing.
    #[test]
    fn wezterm_is_known_by_its_name_and_not_asked_about_pictures() {
        assert!(known_broken(|name| name == "WEZTERM_EXECUTABLE"));
        assert!(known_broken(|name| name == "KONSOLE_VERSION"));
        assert!(!known_broken(
            |name| name == "GHOSTTY_BIN_DIR" || name == "KITTY_WINDOW_ID"
        ));
        assert!(!known_broken(|_| false));
    }
}
