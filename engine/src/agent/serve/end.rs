//! Why `serve` ends, or does not start: the reasons, what the user is told about each, and the
//! exit code by which a service knows whether starting it again can help.

use crate::matrix::Hold;

/// Why `serve` cannot go on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// There is no session, or it needs a new login.
    NeedLogin,
    /// The saved session is there but could not be opened at this start: why.
    Held(Hold),
    /// The worker has stopped.
    WorkerGone,
}

impl End {
    /// What the user is told; `profile` is the user's own word for the account. The
    /// cause is in fixed words ([`Hold::cause`]): no file, account or error text.
    pub fn message(self, profile: &str) -> String {
        match self {
            Self::NeedLogin => format!(
                "this profile has no session that can be used. Log in once with \
                 `matrix-rat --profile {profile}` (the app shows what is wrong, if \
                 something is), then start `matrix-rat --profile {profile} serve` again"
            ),
            Self::Held(hold) if hold.passing() => format!(
                "the saved session could not be opened just now: {}. Once that is \
                 mended, start `matrix-rat --profile {profile} serve` again (a service \
                 that restarts on failure tries again by itself)",
                hold.cause()
            ),
            Self::Held(hold) => format!(
                "the saved session cannot be used here: {}. Open `matrix-rat --profile \
                 {profile}`, which says what to do, then start `matrix-rat --profile \
                 {profile} serve` again",
                hold.cause()
            ),
            Self::WorkerGone => "the Matrix side has stopped".to_owned(),
        }
    }
}

/// The exit code of `serve` when the profile has no session that can be used: what is
/// missing is a login (or a newer matrix-rat), which only a person can give.
/// `EX_CONFIG` of `sysexits.h`. A service can tell it from a failure worth a restart
/// (`RestartPreventExitStatus=78`).
pub const EXIT_NEED_LOGIN: u8 = 78;

/// The exit code of `serve` when the saved session could not be opened just now (a
/// locked keyring after boot, a store that could not be read): `EX_TEMPFAIL` of
/// `sysexits.h`. A service that restarts on failure tries again, as it should.
pub const EXIT_TEMPORARY: u8 = 75;

/// The exit code `serve`'s error asks for, if it asks for one of its own
/// ([`EXIT_NEED_LOGIN`], [`EXIT_TEMPORARY`]).
pub fn exit_code(err: &anyhow::Error) -> Option<u8> {
    if err.is::<NeedLogin>() {
        Some(EXIT_NEED_LOGIN)
    } else if err.is::<NotNow>() {
        Some(EXIT_TEMPORARY)
    } else {
        None
    }
}

/// `serve` did not start because the saved session could not be opened just now. The
/// text is [`End::message`].
pub struct NotNow(String);

/// Hand-written: the text names the profile.
impl std::fmt::Debug for NotNow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NotNow")
    }
}

impl std::fmt::Display for NotNow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotNow {}

/// `serve` ended, or did not start, because the profile needs a login. The text is
/// [`End::message`].
pub struct NeedLogin(String);

/// Hand-written: the text names the profile.
impl std::fmt::Debug for NeedLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NeedLogin")
    }
}

impl std::fmt::Display for NeedLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NeedLogin {}

impl End {
    /// The error `serve` ends with.
    pub(super) fn into_error(self, profile: &str) -> anyhow::Error {
        let message = self.message(profile);
        match self {
            Self::Held(hold) if hold.passing() => anyhow::Error::new(NotNow(message)),
            Self::NeedLogin | Self::Held(_) => anyhow::Error::new(NeedLogin(message)),
            Self::WorkerGone => anyhow::anyhow!("{message}"),
        }
    }
}

#[cfg(test)]
mod tests;
