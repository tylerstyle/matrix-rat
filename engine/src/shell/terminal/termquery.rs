//! Asking the terminal what it can draw. The question is written to the terminal and
//! the answer read back from its input, which is also where the keyboard arrives. So
//! the reading is done right here with a deadline, on the calling thread: when the time
//! is up nothing is left behind that could take input away from the event loop.
//!
//! Must run in raw mode, before mouse and focus reporting are on (their reports would
//! arrive in between) and before anything else reads the terminal's input.

// The reply is the terminal's, mixed with whatever was typed or pasted meanwhile: it is
// read with `get`, never cut inside a letter, and an index or slice that cannot fail
// says why where it is.
#![cfg_attr(not(test), warn(clippy::indexing_slicing, clippy::string_slice))]

use std::os::fd::RawFd;
use std::time::Duration;

use crate::theme::ColorScheme;
use crate::time::Instant;

/// Eight questions in one write:
/// - the kitty graphics protocol, by asking it to check a one-pixel picture (`i=31`);
/// - the same with a compressed pixel (`i=32`), for compressed transmissions;
/// - whether pictures can have more than one frame: a one-pixel picture is stored
///   (`i=77`, nothing is drawn), a second frame added to it, and both taken away again;
/// - the kitty keyboard protocol (`CSI ? u`);
/// - the size of a cell in pixels (`CSI 16 t`);
/// - the terminal's background colour (`OSC 11`);
/// - its name (`CSI > q`), as two are known to do less than they answer.
///
/// The device attributes request (`CSI c`) comes last because every terminal answers
/// it: its reply means the others have been answered or ignored.
const QUERY: &[u8] = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\
\x1b_Gi=32,s=1,v=1,a=q,t=d,f=24,o=z;eJxjYGAAAAADAAE=\x1b\\\
\x1b_Ga=t,i=77,f=24,s=1,v=1,t=d;AAAA\x1b\\\
\x1b_Ga=f,i=77,f=24,s=1,v=1,t=d,z=100;AAAA\x1b\\\
\x1b_Ga=d,d=I,i=77\x1b\\\
\x1b[?u\x1b[16t\x1b]11;?\x1b\\\x1b[>q\x1b[c";

/// Same graphics + keyboard + cell probe without appearance queries, when the desktop
/// portal already supplied an initial dark/light preference.
const GRAPHICS_QUERY: &[u8] = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\
\x1b_Gi=32,s=1,v=1,a=q,t=d,f=24,o=z;eJxjYGAAAAADAAE=\x1b\\\
\x1b_Ga=t,i=77,f=24,s=1,v=1,t=d;AAAA\x1b\\\
\x1b_Ga=f,i=77,f=24,s=1,v=1,t=d,z=100;AAAA\x1b\\\
\x1b_Ga=d,d=I,i=77\x1b\\\
\x1b[?u\x1b[16t\x1b[>q\x1b[c";

/// Keyboard + appearance probe when graphics detection is skipped (disabled, half
/// blocks, or inside a multiplexer where kitty APC probes are not used).
// No `CSI ?996n` (the colour-scheme report): an answer that came after the deadline
// would reach crossterm's input parser, which does not know the report and stops
// delivering keys for good. A late answer to OSC 11 only types a few stray characters.
const APPEARANCE_QUERY: &[u8] = b"\x1b[?u\x1b]11;?\x1b\\\x1b[c";

/// Keyboard-only probe when both graphics and appearance probes are skipped.
const KEYBOARD_QUERY: &[u8] = b"\x1b[?u\x1b[c";

/// Whether the terminal draws text larger (kitty's text sizing protocol, `OSC 66`),
/// asked the way its specification says: where is the cursor (`CSI 6 n`) at the start of
/// the first row, after a blank said to be two cells wide (`w=2`), and after a blank of
/// twice the size (`s=2`)? Nothing visible is drawn, and the row is erased afterwards.
///
/// The cursor is asked for only here, before the event stream exists. (An answer that
/// came after the deadline would do no harm: crossterm knows the report and keeps it to
/// itself.)
const SIZING_QUERY: &[u8] = b"\x1b[H\x1b[6n\x1b]66;w=2; \x07\x1b[6n\x1b]66;s=2; \x07\x1b[6n\
\x1b[H\x1b[2K";

/// The device attributes request every question ends with.
const LAST: &[u8] = b"\x1b[c";

/// Which answer is the last one to come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    /// The answers come in the order of the questions, so the one to [`LAST`] ends them.
    AsAsked,
    /// The background colour may come after all others. GNU screen answers [`LAST`]
    /// itself, at once, and hands `OSC 11` on to the terminal it runs in. Its answer
    /// would be taken for typing: it would stand in the message field, and go out with
    /// the next message.
    ColourMayBeLast,
}

impl Order {
    /// Whether nothing more is to come after `reply`.
    fn is_over(self, reply: &Reply) -> bool {
        reply.complete && (self == Self::AsAsked || reply.background_scheme.is_some())
    }
}

/// More than any terminal sends in reply; reading stops there.
const MAX_REPLY: usize = 4096;

/// How the terminals name themselves that answer the questions for pictures and do not
/// draw them right (see `images::placeholders_broken`).
const PLACEHOLDERS_BROKEN: [&str; 2] = ["WezTerm", "Konsole"];
/// More than a name and a version take.
const LONGEST_NAME: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Reply {
    /// The terminal speaks the kitty graphics protocol.
    pub kitty: bool,
    /// It also accepts compressed transmissions.
    pub compression: bool,
    /// It stored a picture and a second frame for it. (Playing them, `a=a`, gets no
    /// answer from any terminal: one that has frames but does not play them has to be
    /// known by its name, see `images::placeholders_broken`.)
    pub animation: bool,
    /// It named itself, and its kitty placeholders are known not to work. Over SSH its
    /// variables, which say the same, are missing. Of the name nothing else is kept.
    pub placeholders_broken: bool,
    /// The terminal answered `CSI ? <flags> u` (kitty keyboard protocol).
    pub keyboard_enhanced: bool,
    /// Width and height of a cell in pixels.
    pub cell: Option<(u16, u16)>,
    /// Colour scheme reported by `CSI ? 997 ; 1 n` (dark) or `2 n` (light).
    pub reported_scheme: Option<ColorScheme>,
    /// Colour scheme inferred from `OSC 11` background luminance.
    pub background_scheme: Option<ColorScheme>,
    /// The terminal draws text larger (`OSC 66` with `s` and `w`): its cursor moved as
    /// kitty's text sizing protocol says for both. A terminal that only knows the width
    /// (foot), or reads the sequence without drawing it (Ghostty), does not.
    pub text_sizing: bool,
    /// The terminal answered the last question, so nothing more is coming.
    pub complete: bool,
}

impl Reply {
    /// Explicit colour-scheme report wins over perceived background luminance.
    pub fn scheme(&self) -> Option<ColorScheme> {
        self.reported_scheme.or(self.background_scheme)
    }
}

/// Parses the parameter portion (without trailing `n`) of a private CSI `n` report,
/// matching `CSI ? 997 ; 1 n` (dark) and `CSI ? 997 ; 2 n` (light).
pub fn parse_color_scheme_csi(params: &str) -> Option<ColorScheme> {
    let mode = params.strip_prefix("?997;")?.split(';').next()?;
    match mode {
        "1" => Some(ColorScheme::Dark),
        "2" => Some(ColorScheme::Light),
        _ => None,
    }
}

/// Parses an OSC payload (between `ESC ]` and BEL/ST) for `11;<color>` background
/// luminance, returning [`ColorScheme::Dark`] or [`ColorScheme::Light`].
pub fn parse_osc11_payload(payload: &[u8]) -> Option<ColorScheme> {
    let text = std::str::from_utf8(payload).ok()?;
    let color = text.strip_prefix("11;")?.trim();
    let (r, g, b) = parse_osc_rgb(color)?;
    Some(scheme_from_rgb(r, g, b))
}

fn parse_osc_rgb(color: &str) -> Option<(f64, f64, f64)> {
    let lower = color.to_ascii_lowercase();
    if let Some(rest) = lower
        .strip_prefix("rgb:")
        .or_else(|| lower.strip_prefix("rgba:"))
    {
        let mut parts = rest.split('/');
        let r = parse_hex_channel(parts.next()?)?;
        let g = parse_hex_channel(parts.next()?)?;
        let b = parse_hex_channel(parts.next()?)?;
        return Some((r, g, b));
    }
    // Six bytes are not six digits: the reply may hold any text (`#aéaaa`), and a slice
    // that ends inside a letter panics.
    if let Some(hex) = lower.strip_prefix('#')
        && hex.len() == 6
        && hex.is_ascii()
    {
        let r = parse_hex_channel(hex.get(0..2)?)?;
        let g = parse_hex_channel(hex.get(2..4)?)?;
        let b = parse_hex_channel(hex.get(4..6)?)?;
        return Some((r, g, b));
    }
    None
}

fn parse_hex_channel(hex: &str) -> Option<f64> {
    if !(1..=4).contains(&hex.len()) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let val = u32::from_str_radix(hex, 16).ok()? as f64;
    let max = ((1u32 << (4 * hex.len())) - 1) as f64;
    Some(val / max)
}

fn scheme_from_rgb(r: f64, g: f64, b: f64) -> ColorScheme {
    let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    if luma >= 0.5 {
        ColorScheme::Light
    } else {
        ColorScheme::Dark
    }
}

/// Parses a `COLORFGBG` environment value (`fg;bg` or `fg;misc;bg`) into a colour scheme.
pub fn scheme_from_colorfgbg(value: &str) -> Option<ColorScheme> {
    let bg = value.rsplit(';').next()?.trim().parse::<u8>().ok()?;
    match bg {
        0..=6 | 8 => Some(ColorScheme::Dark),
        7 | 9..=15 => Some(ColorScheme::Light),
        16..=231 => {
            const CUBE: [f64; 6] = [
                0.0,
                95.0 / 255.0,
                135.0 / 255.0,
                175.0 / 255.0,
                215.0 / 255.0,
                1.0,
            ];
            // 216 colours, six levels per channel: each index below is under six.
            let idx = usize::from(bg - 16);
            let r = *CUBE.get(idx / 36)?;
            let g = *CUBE.get((idx / 6) % 6)?;
            let b = *CUBE.get(idx % 6)?;
            Some(scheme_from_rgb(r, g, b))
        }
        232..=255 => {
            let level = (8.0 + 10.0 * f64::from(bg - 232)) / 255.0;
            Some(scheme_from_rgb(level, level, level))
        }
    }
}

/// Fallback colour-scheme detection from environment variables (`COLORFGBG`).
pub fn env_color_scheme() -> Option<ColorScheme> {
    let val = std::env::var("COLORFGBG").ok()?;
    scheme_from_colorfgbg(&val)
}

/// Resolves the initial colour scheme from a terminal reply, falling back to `COLORFGBG`
/// and finally [`ColorScheme::Dark`].
pub fn resolve_color_scheme(reply: Option<Reply>) -> ColorScheme {
    reply
        .and_then(|r| r.scheme())
        .or_else(env_color_scheme)
        .unwrap_or(ColorScheme::Dark)
}

/// What the bytes read so far say. Anything else in between (a key pressed during the
/// wait, for one) is skipped.
pub fn parse(bytes: &[u8]) -> Reply {
    let text = String::from_utf8_lossy(bytes);
    let mut reply = Reply {
        kitty: text.contains("\x1b_Gi=31;OK"),
        compression: text.contains("\x1b_Gi=32;OK"),
        // The picture alone is no answer: a terminal without frames stores that too.
        animation: text.contains("\x1b_Gi=77;OK\x1b\\") && text.contains("\x1b_Gi=77,r=2;OK\x1b\\"),
        placeholders_broken: names_a_broken_one(&text),
        ..Reply::default()
    };
    // Where the cursor was, each time it was asked for.
    let mut cursor: Vec<(u16, u16)> = Vec::new();
    for (at, _) in text.match_indices("\x1b[") {
        let Some(body) = text.get(at + 2..) else {
            continue;
        };
        let end = body
            .find(|c: char| !(c.is_ascii_digit() || c == ';' || c == '?'))
            .unwrap_or(body.len());
        let (parameters, rest) = body.split_at(end);
        match rest.chars().next() {
            // Cell size: CSI 6 ; height ; width t
            Some('t') => {
                let mut numbers = parameters.split(';').map(str::parse::<u16>);
                if let (Some(Ok(6)), Some(Ok(height)), Some(Ok(width))) =
                    (numbers.next(), numbers.next(), numbers.next())
                    && width > 0
                    && height > 0
                {
                    reply.cell = Some((width, height));
                }
            }
            // Colour scheme notification: CSI ? 997 ; 1/2 n
            Some('n') if parameters.starts_with('?') => {
                if let Some(scheme) = parse_color_scheme_csi(parameters) {
                    reply.reported_scheme = Some(scheme);
                }
            }
            // Kitty keyboard protocol flags: CSI ? <digits> u (require at least one digit
            // so an echoed `\x1b[?u` query from a dumb terminal is never mistaken for support).
            Some('u')
                if parameters.strip_prefix('?').is_some_and(|flags| {
                    !flags.is_empty() && flags.bytes().all(|b| b.is_ascii_digit())
                }) =>
            {
                reply.keyboard_enhanced = true;
            }
            // Cursor position: CSI row ; column R
            Some('R') => {
                let mut numbers = parameters.split(';').map(str::parse::<u16>);
                if let (Some(Ok(row)), Some(Ok(column)), None) =
                    (numbers.next(), numbers.next(), numbers.next())
                {
                    cursor.push((row, column));
                }
            }
            // Device attributes: CSI ? ... c
            Some('c') if parameters.starts_with('?') => reply.complete = true,
            _ => {}
        }
    }
    reply.text_sizing = sizes_text(&cursor);
    for (at, _) in text.match_indices("\x1b]") {
        let Some(body) = text.get(at + 2..) else {
            continue;
        };
        let st = body.find("\x1b\\");
        let bel = body.find('\x07');
        let end = match (st, bel) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        if let Some(end) = end
            && let Some(payload) = body.as_bytes().get(..end)
            && let Some(scheme) = parse_osc11_payload(payload)
        {
            reply.background_scheme = Some(scheme);
        }
    }
    reply
}

/// Whether the answer to `CSI > q` (`DCS > | name version ST`) names one of
/// [`PLACEHOLDERS_BROKEN`]. It is any text at all: it is compared, and that is all.
fn names_a_broken_one(text: &str) -> bool {
    let start = "\x1bP>|";
    text.match_indices(start).any(|(at, _)| {
        let answer = text.get(at + start.len()..).unwrap_or_default();
        let Some((name, rest)) = answer.split_once('\x1b') else {
            return false;
        };
        rest.starts_with('\\')
            && name.len() <= LONGEST_NAME
            && PLACEHOLDERS_BROKEN.iter().any(|broken| {
                name.strip_prefix(broken)
                    .is_some_and(|version| !version.starts_with(char::is_alphanumeric))
            })
    })
}

/// Whether the three answers to [`SIZING_QUERY`] are those of a terminal that draws text
/// larger: the cursor stayed in its row and moved by two cells each time. Fewer answers,
/// or more (a key like `Shift-F3` sends the same bytes), are no answer.
fn sizes_text(cursor: &[(u16, u16)]) -> bool {
    let &[(row, before), (row_wide, wide), (row_large, large)] = cursor else {
        return false;
    };
    row == row_wide
        && row == row_large
        && before.checked_add(2) == Some(wide)
        && wide.checked_add(2) == Some(large)
}

/// Asks the terminal on stdin/stdout. `None` if they are not a terminal. `sizing`, here
/// and below: also whether it draws text larger ([`Reply::text_sizing`]), in the same
/// round trip.
pub fn ask(sizing: bool, timeout: Duration) -> Option<Reply> {
    ask_bytes(QUERY, sizing, Order::AsAsked, timeout)
}

/// Asks only about kitty graphics and cell size (used when the portal already
/// supplied the initial dark/light scheme). `None` if not a terminal.
pub fn ask_graphics(sizing: bool, timeout: Duration) -> Option<Reply> {
    ask_bytes(GRAPHICS_QUERY, sizing, Order::AsAsked, timeout)
}

/// Asks only for keyboard + colour scheme / background (`CSI ? u` + `OSC 11`). `None` if not a tty.
pub fn ask_appearance(sizing: bool, order: Order, timeout: Duration) -> Option<Reply> {
    ask_bytes(APPEARANCE_QUERY, sizing, order, timeout)
}

/// Asks only for the kitty keyboard protocol (`CSI ? u`). `None` if not a tty.
pub fn ask_keyboard(sizing: bool, timeout: Duration) -> Option<Reply> {
    ask_bytes(KEYBOARD_QUERY, sizing, Order::AsAsked, timeout)
}

/// `request` with [`SIZING_QUERY`] before its last question, whose answer says that the
/// others have been answered.
fn with_sizing(request: &[u8]) -> Vec<u8> {
    let first = request.strip_suffix(LAST).unwrap_or(request);
    [first, SIZING_QUERY, LAST].concat()
}

fn ask_bytes(request: &[u8], sizing: bool, order: Order, timeout: Duration) -> Option<Reply> {
    // SAFETY: isatty only inspects the descriptor.
    let terminal =
        unsafe { libc::isatty(libc::STDIN_FILENO) == 1 && libc::isatty(libc::STDOUT_FILENO) == 1 };
    let request = if sizing {
        with_sizing(request)
    } else {
        request.to_vec()
    };
    terminal.then(|| {
        query_bytes(
            libc::STDIN_FILENO,
            libc::STDOUT_FILENO,
            &request,
            order,
            timeout,
        )
    })
}

/// Writes the full question to `output` and reads the answer from `input` until it is
/// complete or `timeout` has passed. Blocks for at most that long.
#[cfg(test)]
pub fn query(input: RawFd, output: RawFd, timeout: Duration) -> Reply {
    query_bytes(input, output, QUERY, Order::AsAsked, timeout)
}

/// Writes only the appearance question (`OSC 11` + `CSI c`) and reads the answer.
#[cfg(test)]
pub fn query_appearance(input: RawFd, output: RawFd, order: Order, timeout: Duration) -> Reply {
    query_bytes(input, output, APPEARANCE_QUERY, order, timeout)
}

fn query_bytes(
    input: RawFd,
    output: RawFd,
    request: &[u8],
    order: Order,
    timeout: Duration,
) -> Reply {
    let mut written = 0;
    while written < request.len() {
        let Some(rest) = request.get(written..) else {
            return Reply::default();
        };
        // SAFETY: the pointer and length describe `rest`.
        let n = unsafe { libc::write(output, rest.as_ptr().cast(), rest.len()) };
        if n > 0 {
            written += n as usize;
        } else if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
        {
            continue;
        } else {
            return Reply::default();
        }
    }

    let deadline = Instant::now() + timeout;
    let mut bytes = Vec::new();
    let mut reply = Reply::default();
    while !order.is_over(&reply) && bytes.len() < MAX_REPLY {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let mut fd = libc::pollfd {
            fd: input,
            events: libc::POLLIN,
            revents: 0,
        };
        let wait = remaining.as_millis().clamp(1, i32::MAX as u128) as i32;
        // SAFETY: one valid pollfd is passed with a count of one.
        let ready = unsafe { libc::poll(&mut fd, 1, wait) };
        if ready < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if ready == 0 {
            continue;
        }
        let mut chunk = [0u8; 256];
        // Readable now, so this does not block.
        // SAFETY: the pointer and length describe `chunk`.
        let n = unsafe { libc::read(input, chunk.as_mut_ptr().cast(), chunk.len()) };
        if n <= 0 {
            break;
        }
        let Some(read) = chunk.get(..n as usize) else {
            break;
        };
        bytes.extend_from_slice(read);
        reply = parse(&bytes);
    }
    reply
}

/// The cell size worked out from the window size in pixels, where the system knows it.
pub fn cell_from_window() -> Option<(u16, u16)> {
    // SAFETY: winsize is plain data and the ioctl fills it in.
    let size = unsafe {
        let mut size: libc::winsize = std::mem::zeroed();
        (libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut size) == 0).then_some(size)
    }?;
    if size.ws_col == 0 || size.ws_row == 0 {
        return None;
    }
    let cell = (size.ws_xpixel / size.ws_col, size.ws_ypixel / size.ws_row);
    (cell.0 > 0 && cell.1 > 0).then_some(cell)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_are_recognised_among_other_input() {
        assert_eq!(parse(b""), Reply::default());
        // kitty: both graphics checks pass, cell size, device attributes.
        let reply = parse(b"\x1b_Gi=31;OK\x1b\\\x1b_Gi=32;OK\x1b\\\x1b[6;20;10t\x1b[?62;c");
        assert_eq!(
            reply,
            Reply {
                kitty: true,
                compression: true,
                cell: Some((10, 20)),
                complete: true,
                ..Reply::default()
            }
        );
        // A terminal without graphics, and a key typed while waiting.
        let reply = parse(b"x\x1b[6;18;9t\x1b[A\x1b[?1;2c");
        assert_eq!(
            reply,
            Reply {
                kitty: false,
                compression: false,
                cell: Some((9, 18)),
                complete: true,
                ..Reply::default()
            }
        );
        // An error reply is not support; half an answer is not complete.
        let reply = parse(b"\x1b_Gi=31;ENOTSUPPORTED\x1b\\\x1b[6;20");
        assert_eq!(reply, Reply::default());
        // Kitty keyboard protocol replies (`CSI ? <digits> u`) set `keyboard_enhanced`,
        // while an echoed query (`\x1b[?u`) or other reports stay false.
        assert_eq!(
            parse(b"\x1b[?1u"),
            Reply {
                keyboard_enhanced: true,
                ..Reply::default()
            }
        );
        assert_eq!(
            parse(b"\x1b[?0u"),
            Reply {
                keyboard_enhanced: true,
                ..Reply::default()
            }
        );
        // Other reports (including an echoed `\x1b[?u`) are not mistaken for ours.
        assert_eq!(
            parse(b"\x1b[?u\x1b[4;600;800t\x1b[6;0;0t\x1b[I"),
            Reply::default()
        );
    }

    /// What terminals answer to the picture with two frames.
    #[test]
    fn frames_are_taken_only_from_a_terminal_that_stored_the_second_one() {
        // Ghostty 1.4 and kitty 0.51, as they answered.
        let ghostty = parse(
            b"\x1b_Gi=31;OK\x1b\\\x1b_Gi=32;OK\x1b\\\x1b_Gi=77;OK\x1b\\\x1b_Gi=77,r=2;OK\x1b\\\
\x1b[?0u\x1b[6;34;17t\x1b[?62;22;52c",
        );
        assert!(ghostty.complete && ghostty.kitty && ghostty.compression && ghostty.animation);
        // kitty's last answer ends with an empty parameter.
        let kitty = parse(
            b"\x1b_Gi=31;OK\x1b\\\x1b_Gi=32;OK\x1b\\\x1b_Gi=77;OK\x1b\\\x1b_Gi=77,r=2;OK\x1b\\\
\x1b[?0u\x1b[6;20;10t\x1b[?62;52;c",
        );
        assert!(kitty.complete && kitty.kitty && kitty.animation);

        let animation = |answers: &str| parse(format!("{answers}\x1b[?62;c").as_bytes()).animation;
        // No answer, and a terminal with pictures but without frames (Ghostty before 1.4).
        assert!(!animation(""));
        assert!(!animation("\x1b_Gi=31;OK\x1b\\\x1b_Gi=77;OK\x1b\\"));
        assert!(!animation(
            "\x1b_Gi=77;OK\x1b\\\x1b_Gi=77;EINVAL:unimplemented action\x1b\\"
        ));
        assert!(!animation("\x1b_Gi=77;OK\x1b\\\x1b_Gi=77,r=2;ENOSPC\x1b\\"));
        // Half an answer, and the second half alone.
        assert!(!animation("\x1b_Gi=77;OK\x1b\\\x1b_Gi=77,r=2;O"));
        assert!(!animation("\x1b_Gi=77,r=2;OK\x1b\\"));
        // One that prints the question instead of reading it.
        assert!(!animation(&String::from_utf8_lossy(QUERY)));
    }

    /// The frames are asked for in the same write as the rest and taken away again, and
    /// only where pictures are asked about at all.
    #[test]
    fn the_question_for_frames_leaves_no_picture_behind() {
        for request in [QUERY, GRAPHICS_QUERY] {
            let asked = String::from_utf8_lossy(request);
            let at = |what: &str| asked.find(what).expect(what);
            assert!(at("a=t,i=77,") < at("a=f,i=77,"));
            assert!(at("a=f,i=77,") < at("\x1b_Ga=d,d=I,i=77\x1b\\"));
            // Stored, not shown; and with answers (no `q=`).
            assert!(!asked.contains("a=T") && !asked.contains("q=2"));
        }
        for request in [APPEARANCE_QUERY, KEYBOARD_QUERY] {
            assert!(!String::from_utf8_lossy(request).contains("\x1b_G"));
        }
    }

    /// The two whose pictures come out wrong say who they are, also where their variables do
    /// not (over SSH). What a name says beyond that is nothing to us.
    #[test]
    fn a_terminal_whose_pictures_come_out_wrong_is_known_by_the_name_it_answers() {
        let broken = |answer: &str| {
            let reply = parse(format!("\x1b_Gi=31;OK\x1b\\{answer}\x1b[?65;c").as_bytes());
            assert!(reply.kitty && reply.complete, "{answer:?}");
            // Nothing of the answer is in what is kept, and logged.
            assert!(!format!("{reply:?}").contains("erm "), "{reply:?}");
            reply.placeholders_broken
        };
        // As their source code writes it.
        assert!(broken("\x1bP>|WezTerm 20240203-110809-5046fc22\x1b\\"));
        assert!(broken("\x1bP>|Konsole 25.08.1\x1b\\"));
        assert!(broken("x\x1b[A\x1bP>|WezTerm\x1b\\"));
        // The others, and no answer: as before.
        for name in [
            "kitty(0.51.1)",
            "ghostty 1.4.0",
            "foot(1.20.2)",
            "XTerm(397)",
            "",
        ] {
            assert!(!broken(&format!("\x1bP>|{name}\x1b\\")), "{name}");
        }
        assert!(!broken(""));
        // Not the name, but something in it; not the answer; an answer without an end.
        assert!(!broken("\x1bP>|Ghostty (not WezTerm)\x1b\\"));
        assert!(!broken("\x1bP>|Konsoles 1\x1b\\"));
        assert!(!broken("WezTerm 1\x1b\\"));
        assert!(!broken("\x1bP1$rWezTerm\x1b\\"));
        assert!(!broken("\x1bP>|WezTerm 1"));
        assert!(!broken("\x1bP>|WezTerm 1\x1b[0u\x1b_Gi=32;OK\x1b\\"));
        // Hostile ones: endless, and with letters of more than one byte.
        let long = "9".repeat(2000);
        assert!(!broken(&format!("\x1bP>|WezTerm {long}\x1b\\")));
        assert!(!broken(&"\x1bP>|é".repeat(500)));
        assert!(!broken("\x1bP>|Wez\u{202e}Term\x1b\\"));
        // One that prints the question instead of reading it.
        assert!(!parse(QUERY).placeholders_broken);
        assert!(!parse(GRAPHICS_QUERY).placeholders_broken);
    }

    /// WezTerm over SSH, as it would answer: in pieces, wherever they end.
    #[test]
    fn the_terminals_name_may_come_in_pieces() {
        for request in [QUERY, GRAPHICS_QUERY] {
            let asked = with_sizing(request);
            let asked = String::from_utf8_lossy(&asked);
            assert_eq!(asked.matches("\x1b[>q").count(), 1);
        }
        // It is about pictures, so it is not asked where they are not.
        for request in [APPEARANCE_QUERY, KEYBOARD_QUERY] {
            assert!(!String::from_utf8_lossy(request).contains("\x1b[>q"));
        }
        let answer = b"\x1b_Gi=31;OK\x1b\\\x1bP>|WezTerm 20240203\x1b\\\x1b[?65;4;6;18;22c";
        let end = answer.len() - b"\x1b[?65;4;6;18;22c".len();
        for cut in 0..answer.len() {
            let reply = parse(&answer[..cut]);
            assert!(!reply.complete);
            assert_eq!(reply.placeholders_broken, cut >= end, "{cut}");
        }
        let (ours, theirs) = pty();
        let terminal = std::thread::spawn(move || {
            for piece in [
                &answer[..14],
                &answer[14..22],
                &answer[22..end - 1],
                &answer[end - 1..],
            ] {
                write_all(theirs, piece);
                std::thread::sleep(Duration::from_millis(30));
            }
            theirs
        });
        let reply = query(ours, ours, Duration::from_secs(5));
        assert!(reply.complete && reply.kitty && reply.placeholders_broken);
        let theirs = terminal.join().unwrap();
        // SAFETY: both were opened by `pty`.
        unsafe {
            libc::close(ours);
            libc::close(theirs);
        }
    }

    /// What terminals answer to the three questions for the cursor (the first is at the
    /// start of the first row), with the last answer after them.
    #[test]
    fn larger_text_is_taken_only_from_a_cursor_that_moved_for_width_and_size() {
        let sizing = |answers: &str| {
            let reply = parse(format!("{answers}\x1b[?62;c").as_bytes());
            assert!(reply.complete);
            reply.text_sizing
        };
        // kitty: two cells for the width, two more for the size.
        assert!(sizing("\x1b[1;1R\x1b[1;3R\x1b[1;5R"));
        // Mixed with the other answers, and a key typed meanwhile.
        assert!(sizing(
            "\x1b_Gi=31;OK\x1b\\\x1b[?0u\x1b[6;34;17t\x1b[1;1Rx\x1b[1;3R\x1b[A\x1b[1;5R"
        ));
        // foot knows the width, and draws the larger blank as one cell or not at all.
        assert!(!sizing("\x1b[1;1R\x1b[1;3R\x1b[1;4R"));
        assert!(!sizing("\x1b[1;1R\x1b[1;3R\x1b[1;3R"));
        // Ghostty reads the sequence and draws nothing; most others do not know it.
        assert!(!sizing("\x1b[1;1R\x1b[1;1R\x1b[1;1R"));
        // One that prints the blanks as they are.
        assert!(!sizing("\x1b[1;1R\x1b[1;2R\x1b[1;3R"));
        // The size, but not the width.
        assert!(!sizing("\x1b[1;1R\x1b[1;1R\x1b[1;3R"));
        // No answer, half an answer, and one too many (`Shift-F3` sends the same).
        assert!(!sizing(""));
        assert!(!sizing("\x1b[1;1R\x1b[1;3R"));
        assert!(!sizing("\x1b[1;1R\x1b[1;3R\x1b[1;5"));
        assert!(!sizing("\x1b[1;2R\x1b[1;1R\x1b[1;3R\x1b[1;5R"));
        // The cursor went to another row: it wrapped, or the screen moved.
        assert!(!sizing("\x1b[1;1R\x1b[2;3R\x1b[2;5R"));
        assert!(!sizing("\x1b[1;1R\x1b[1;3R\x1b[2;5R"));
        // Hostile answers: numbers that do not fit, at the end of what fits, or none.
        assert!(!sizing("\x1b[1;65535R\x1b[1;1R\x1b[1;3R"));
        assert!(!sizing("\x1b[1;99999R\x1b[1;100001R\x1b[1;100003R"));
        assert!(!sizing("\x1b[R\x1b[;R\x1b[;;R"));
        assert!(!sizing("\x1b[1;1;1R\x1b[1;3;1R\x1b[1;5;1R"));
        assert!(!sizing("\x1b[?1;1R\x1b[?1;3R\x1b[?1;5R"));
        assert!(!sizing(&"\x1b[1;1R\x1b[1;3R\x1b[1;5R".repeat(100)));
    }

    /// One question more, in the same write: nothing visible, nothing left behind, and
    /// the last question still last.
    #[test]
    fn the_question_for_larger_text_goes_with_the_others_and_leaves_nothing() {
        for request in [QUERY, GRAPHICS_QUERY, APPEARANCE_QUERY, KEYBOARD_QUERY] {
            let asked = with_sizing(request);
            assert!(asked.starts_with(request.strip_suffix(LAST).unwrap()));
            assert!(asked.ends_with(LAST));
            let added = &asked[request.len() - LAST.len()..asked.len() - LAST.len()];
            assert_eq!(added, SIZING_QUERY);
        }
        let added = std::str::from_utf8(SIZING_QUERY).unwrap();
        // Where the cursor is, three times, from the start of a row on; then the row is
        // erased, and with it the blanks.
        assert!(added.starts_with("\x1b[H\x1b[6n"));
        assert_eq!(added.matches("\x1b[6n").count(), 3);
        assert!(added.ends_with("\x1b[H\x1b[2K"));
        // What is drawn is blank.
        let drawn: Vec<&str> = added
            .split("\x1b]66;")
            .skip(1)
            .map(|rest| rest.split('\x07').next().unwrap())
            .collect();
        assert_eq!(drawn, ["w=2; ", "s=2; "]);
    }

    #[test]
    fn a_terminal_that_draws_larger_text_is_found_in_the_one_round_trip() {
        let (ours, theirs) = pty();
        let terminal = std::thread::spawn(move || {
            let mut asked = Vec::new();
            while !asked.ends_with(b"\x1b[c") {
                let more = read_some(theirs, Duration::from_secs(5));
                assert!(!more.is_empty(), "no question arrived");
                asked.extend(more);
            }
            // The answers come in pieces, one of them cut.
            write_all(theirs, b"\x1b[?0u\x1b[1;1R\x1b[1;");
            std::thread::sleep(Duration::from_millis(50));
            write_all(theirs, b"3R\x1b[1;5R\x1b[?62;c");
            theirs
        });
        let reply = query_bytes(
            ours,
            ours,
            &with_sizing(KEYBOARD_QUERY),
            Order::AsAsked,
            Duration::from_secs(5),
        );
        assert!(reply.complete && reply.keyboard_enhanced && reply.text_sizing);
        let theirs = terminal.join().unwrap();
        // SAFETY: both were opened by `pty`.
        unsafe {
            libc::close(ours);
            libc::close(theirs);
        }
    }

    /// The answer that comes after the deadline is not waited for, and counts as none.
    #[test]
    fn an_answer_that_comes_too_late_is_no_larger_text() {
        let (ours, theirs) = pty();
        let terminal = std::thread::spawn(move || {
            write_all(theirs, b"\x1b[1;1R\x1b[1;3R");
            std::thread::sleep(Duration::from_millis(700));
            write_all(theirs, b"\x1b[1;5R\x1b[?62;c");
            theirs
        });
        let reply = query_bytes(
            ours,
            ours,
            &with_sizing(KEYBOARD_QUERY),
            Order::AsAsked,
            Duration::from_millis(200),
        );
        assert_eq!(reply, Reply::default());
        let theirs = terminal.join().unwrap();
        // SAFETY: both were opened by `pty`.
        unsafe {
            libc::close(ours);
            libc::close(theirs);
        }
    }

    /// A pseudo terminal: (our side, the terminal's side).
    fn pty() -> (RawFd, RawFd) {
        let (mut ours, mut theirs) = (0, 0);
        // SAFETY: openpty fills in the two descriptors; the termios calls get a
        // descriptor that was just opened and a struct they initialise.
        unsafe {
            let (name, modes, size) = (std::ptr::null_mut(), std::ptr::null(), std::ptr::null());
            assert_eq!(libc::openpty(&mut theirs, &mut ours, name, modes, size), 0);
            let mut modes: libc::termios = std::mem::zeroed();
            assert_eq!(libc::tcgetattr(ours, &mut modes), 0);
            libc::cfmakeraw(&mut modes);
            assert_eq!(libc::tcsetattr(ours, libc::TCSANOW, &modes), 0);
        }
        (ours, theirs)
    }

    fn read_some(fd: RawFd, wait: Duration) -> Vec<u8> {
        let mut pollfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let mut chunk = [0u8; 1024];
        // SAFETY: valid pollfd; the buffer is ours.
        unsafe {
            if libc::poll(&mut pollfd, 1, wait.as_millis() as i32) <= 0 {
                return Vec::new();
            }
            let n = libc::read(fd, chunk.as_mut_ptr().cast(), chunk.len());
            chunk[..n.max(0) as usize].to_vec()
        }
    }

    fn write_all(fd: RawFd, bytes: &[u8]) {
        // SAFETY: the pointer and length describe `bytes`.
        let n = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
        assert_eq!(n, bytes.len() as isize);
    }

    #[test]
    fn a_silent_terminal_costs_the_timeout_and_no_keypress() {
        let (ours, theirs) = pty();
        let started = Instant::now();
        let reply = query(ours, ours, Duration::from_millis(300));
        let took = started.elapsed();
        assert_eq!(reply, Reply::default());
        assert!(
            took >= Duration::from_millis(300) && took < Duration::from_secs(2),
            "{took:?}"
        );
        // The terminal did get the question.
        let asked = read_some(theirs, Duration::from_millis(500));
        assert!(asked.starts_with(b"\x1b_Gi=31,"));
        assert!(asked.ends_with(b"\x1b[c"));

        // What is typed afterwards reaches whoever reads next: nothing of the query is
        // still waiting on the input.
        std::thread::sleep(Duration::from_millis(100));
        write_all(theirs, b"hello");
        assert_eq!(read_some(ours, Duration::from_millis(500)), b"hello");
        // SAFETY: both were opened by `pty`.
        unsafe {
            libc::close(ours);
            libc::close(theirs);
        }
    }

    #[test]
    fn an_answering_terminal_is_understood_without_waiting() {
        let (ours, theirs) = pty();
        let terminal = std::thread::spawn(move || {
            let mut asked = Vec::new();
            while !asked.ends_with(b"\x1b[c") {
                let more = read_some(theirs, Duration::from_secs(5));
                assert!(!more.is_empty(), "no question arrived");
                asked.extend(more);
            }
            // In pieces, as it may arrive over a slow line.
            write_all(theirs, b"\x1b_Gi=31;OK\x1b\\\x1b_Gi=32;ENOTSUPP");
            std::thread::sleep(Duration::from_millis(50));
            write_all(theirs, b"ORTED\x1b\\\x1b[6;34;17t\x1b[?62;4c");
            theirs
        });
        let started = Instant::now();
        let reply = query(ours, ours, Duration::from_secs(5));
        assert!(started.elapsed() < Duration::from_secs(3));
        assert_eq!(
            reply,
            Reply {
                kitty: true,
                compression: false,
                animation: false,
                placeholders_broken: false,
                keyboard_enhanced: false,
                cell: Some((17, 34)),
                reported_scheme: None,
                background_scheme: None,
                text_sizing: false,
                complete: true,
            }
        );
        let theirs = terminal.join().unwrap();
        // SAFETY: both were opened by `pty`.
        unsafe {
            libc::close(ours);
            libc::close(theirs);
        }
    }

    #[test]
    fn csi_996_and_osc_11_pty_replies_resolve_scheme() {
        // Explicit CSI ?997;2n (light) wins even when OSC 11 arrived too, and finishes
        // as soon as DA1 arrives.
        let (ours, theirs) = pty();
        let terminal = std::thread::spawn(move || {
            let mut asked = Vec::new();
            while !asked.ends_with(b"\x1b[c") {
                let more = read_some(theirs, Duration::from_secs(5));
                assert!(!more.is_empty(), "no question arrived");
                asked.extend(more);
            }
            // The colour-scheme report is never asked for: a late answer to it
            // would stop crossterm from delivering keys.
            assert!(
                !asked
                    .windows(b"\x1b[?996n".len())
                    .any(|w| w == b"\x1b[?996n")
            );
            assert!(
                asked
                    .windows(b"\x1b]11;?\x1b\\".len())
                    .any(|w| w == b"\x1b]11;?\x1b\\")
            );
            write_all(
                theirs,
                b"\x1b]11;rgb:1e1e/1e1e/2e2e\x1b\\\x1b[?997;2n\x1b[?62;c",
            );
            theirs
        });
        let reply = query_appearance(ours, ours, Order::AsAsked, Duration::from_secs(5));
        assert!(reply.complete);
        assert_eq!(reply.reported_scheme, Some(ColorScheme::Light));
        assert_eq!(reply.background_scheme, Some(ColorScheme::Dark));
        assert_eq!(reply.scheme(), Some(ColorScheme::Light));
        let theirs = terminal.join().unwrap();
        // SAFETY: both were opened by `pty`.
        unsafe {
            libc::close(ours);
            libc::close(theirs);
        }
    }

    /// GNU screen answers the last question itself and hands the one for the colour on:
    /// its answer came when nobody read it any more, and stood in the message field.
    #[test]
    fn in_screen_the_colour_that_comes_after_the_last_answer_is_read_too() {
        for (order, scheme, pause) in [
            // Long enough for the colour to be read on its own.
            (
                Order::ColourMayBeLast,
                Some(ColorScheme::Light),
                Duration::from_millis(100),
            ),
            // Anywhere else nothing is waited for: the question is over before the pause is.
            (Order::AsAsked, None, Duration::from_secs(5)),
        ] {
            let (ours, theirs) = pty();
            let (over, is_over) = std::sync::mpsc::channel::<()>();
            let terminal = std::thread::spawn(move || {
                let mut asked = Vec::new();
                while !asked.ends_with(LAST) {
                    let more = read_some(theirs, Duration::from_secs(5));
                    assert!(!more.is_empty(), "no question arrived");
                    asked.extend(more);
                }
                write_all(theirs, b"\x1b[?1;2c");
                let _ = is_over.recv_timeout(pause);
                write_all(theirs, b"\x1b]11;rgb:fbfb/f1f1/c7c7\x1b\\");
            });
            let reply = query_appearance(ours, ours, order, Duration::from_secs(5));
            let _ = over.send(());
            terminal.join().unwrap();
            assert!(reply.complete);
            assert_eq!(reply.scheme(), scheme);
            // What is left there is taken for typing.
            write_all(theirs, b"x");
            let left = read_some(ours, Duration::from_secs(5));
            assert_eq!(left == b"x", order == Order::ColourMayBeLast);
            // SAFETY: both were opened by `pty`.
            unsafe {
                libc::close(ours);
                libc::close(theirs);
            }
        }
    }

    #[test]
    fn in_screen_a_terminal_without_a_colour_ends_the_wait_at_the_deadline() {
        let (ours, theirs) = pty();
        write_all(theirs, b"\x1b[?1;2c");
        let asked = Instant::now();
        let limit = Duration::from_millis(60);
        let reply = query_appearance(ours, ours, Order::ColourMayBeLast, limit);
        assert!(asked.elapsed() >= limit);
        assert!(reply.complete);
        assert_eq!(reply.scheme(), None);
        // SAFETY: both were opened by `pty`.
        unsafe {
            libc::close(ours);
            libc::close(theirs);
        }
    }

    #[test]
    fn osc_11_alone_detects_dark_and_light_backgrounds() {
        let light = parse(b"\x1b]11;rgb:fbfb/f1f1/c7c7\x07\x1b[?62;c");
        assert!(light.complete);
        assert_eq!(light.reported_scheme, None);
        assert_eq!(light.background_scheme, Some(ColorScheme::Light));
        assert_eq!(light.scheme(), Some(ColorScheme::Light));

        let dark = parse(b"\x1b]11;rgb:2828/2828/2828\x1b\\\x1b[?62;c");
        assert!(dark.complete);
        assert_eq!(dark.scheme(), Some(ColorScheme::Dark));

        // 1-digit, 2-digit, and #rrggbb forms also parse.
        assert_eq!(
            parse_osc11_payload(b"11;rgb:f/f/f"),
            Some(ColorScheme::Light)
        );
        assert_eq!(
            parse_osc11_payload(b"11;rgb:10/10/18"),
            Some(ColorScheme::Dark)
        );
        assert_eq!(parse_osc11_payload(b"11;#eff1f5"), Some(ColorScheme::Light));
        assert_eq!(
            parse_osc11_payload(b"11;rgba:1e/1e/2e/ff"),
            Some(ColorScheme::Dark)
        );
        assert_eq!(parse_osc11_payload(b"11;garbage"), None);
    }

    /// A `#` colour of six bytes was sliced into three pairs, which panicked at start
    /// when a pair ended inside a letter (a reply mixed with typed or pasted text).
    #[test]
    fn an_osc_11_colour_with_letters_beyond_ascii_is_no_colour_and_no_panic() {
        assert_eq!(parse_osc11_payload("11;#aéaaa".as_bytes()), None);
        assert_eq!(parse_osc11_payload("11;#ééé".as_bytes()), None);
        assert_eq!(parse_osc11_payload("11;rgb:é/f/f".as_bytes()), None);
        assert_eq!(
            parse("\x1b]11;#aéaaa\x07\x1b[?62;c".as_bytes()).background_scheme,
            None
        );
    }

    #[test]
    fn colorfgbg_fallback_maps_background_indices() {
        assert_eq!(scheme_from_colorfgbg("15;0"), Some(ColorScheme::Dark));
        assert_eq!(
            scheme_from_colorfgbg("15;default;8"),
            Some(ColorScheme::Dark)
        );
        assert_eq!(scheme_from_colorfgbg("0;15"), Some(ColorScheme::Light));
        assert_eq!(scheme_from_colorfgbg("0;7"), Some(ColorScheme::Light));
        assert_eq!(
            scheme_from_colorfgbg("0;default;231"),
            Some(ColorScheme::Light)
        );
        assert_eq!(scheme_from_colorfgbg("15;232"), Some(ColorScheme::Dark));
        assert_eq!(scheme_from_colorfgbg("15;254"), Some(ColorScheme::Light));
        assert_eq!(scheme_from_colorfgbg("default;default"), None);
        assert_eq!(scheme_from_colorfgbg(""), None);

        // Unanswered terminal falls back to Dark when no COLORFGBG matches.
        assert_eq!(resolve_color_scheme(None), ColorScheme::Dark);
    }
}
