//! The size of a file in words, such as "2.4 MB". A size beside a limit is rounded away from it, so that a
//! file over the limit never reads as if it were just as large.

/// "1.2 MB", for titles.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "kB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit + 1 < UNITS.len() {
        value /= 1000.0;
        unit += 1;
    }
    let Some(name) = UNITS.get(unit).filter(|_| unit > 0) else {
        return format!("{bytes} B");
    };
    if value < 10.0 {
        format!("{value:.1} {name}")
    } else {
        format!("{value:.0} {name}")
    }
}

/// [`human_size`] of a size that is refused for being over a limit: rounded up to the
/// last digit shown, so that it never reads the same as the limit
/// ([`human_size_down`]) or less. 104,857,601 bytes read "105 MB".
pub fn human_size_up(bytes: u64) -> String {
    human_size(round_shown(bytes, true))
}

/// [`human_size`] of a limit, in a refusal: rounded down to the last digit shown, so
/// that it never reads as more than is taken. 104,857,600 bytes read "104 MB".
pub fn human_size_down(bytes: u64) -> String {
    human_size(round_shown(bytes, false))
}

/// `bytes` rounded, up or down, to the last digit [`human_size`] shows of them: a tenth
/// of the unit below ten of it, a whole one from there. Worked out in whole bytes, so
/// that what is rounded to is shown exactly (1,100 bytes are 1.1 kB, not 1.2).
fn round_shown(bytes: u64, up: bool) -> u64 {
    // The unit `human_size` picks: the largest one that is at most a thousandth of the
    // size, up to GB.
    let mut unit: u64 = 1;
    for _ in 0..3 {
        if bytes / unit < 1000 {
            break;
        }
        unit *= 1000;
    }
    if unit == 1 {
        return bytes;
    }
    let step = if bytes / unit < 10 { unit / 10 } else { unit };
    if up {
        bytes.div_ceil(step).saturating_mul(step)
    } else {
        bytes / step * step
    }
}

#[cfg(test)]
mod tests;
