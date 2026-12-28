#![recursion_limit = "256"]
// A test may wait for what it tests; everywhere else `clippy.toml` refuses calls that
// block their thread unless the place says why it may.
#![cfg_attr(test, allow(clippy::disallowed_methods))]
// Every match on one of our own enums names its variants, so adding one flags every
// place that must decide about it. Foreign enums (and tests) are exempt via `#[expect]`
// or the test-only allow below.
#![warn(clippy::wildcard_enum_match_arm)]
#![cfg_attr(test, allow(clippy::wildcard_enum_match_arm))]
// No `unwrap` or `expect` outside tests: what can fail is handled, and a place that
// cannot fail says why with `#[expect(clippy::expect_used, reason = "…")]`.
#![warn(clippy::unwrap_used, clippy::expect_used)]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
//! matrix-rat — a mouse-friendly Matrix client for the terminal: the command line. The
//! client itself is the library `matrix_rat_engine` (`engine/`); what this uses of it is
//! `matrix_rat_engine::cli`.

use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use matrix_rat_engine::cli::{
    agent, config, crash, doctor, files, heap, lock, logging, logsafe, notify, paths, push,
    runtime, shell, theme, watch,
};

#[derive(Parser)]
#[command(version, about)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,

    /// Profile to use; each profile has its own account, message store and log. The
    /// configuration and themes are shared between profiles.
    #[arg(long, global = true, default_value = "default")]
    profile: String,

    /// Run on built-in demo data without connecting to Matrix.
    #[arg(long)]
    demo: bool,

    /// Tell running instances to reload their theme, then exit. For the hooks of
    /// theme generators.
    #[arg(long)]
    reload_theme: bool,

    /// Print a theme template for a generator (noctalia, matugen, wallust, pywal)
    /// and exit.
    #[arg(long, value_name = "GENERATOR")]
    print_template: Option<String>,

    /// Matrix link or address to open after connecting (matrix.to, matrix:, room,
    /// alias, or user).
    #[arg(value_name = "LINK")]
    target: Option<String>,
}

// A word in the place of the LINK: a Matrix link or address is never one of these
// (they start with `https:`, `matrix:`, `#`, `!` or `@`).
#[derive(Clone, PartialEq, Eq, Subcommand)]
enum Command {
    /// Print what matrix-rat finds here (terminal, pictures, clipboard, notifications,
    /// keys, config) and exit. Nothing private is in it: paste it into a bug report.
    /// Takes no lock and logs nobody in, so it also runs beside a running matrix-rat.
    Doctor,
    /// Run without the screen, for agents and scripts: stay in sync on a profile
    /// that is already logged in, and serve `rooms`, `send`, `read`, `listen`,
    /// `download`, `send-file` and `mcp` over a private socket. Accepts no invitation and
    /// never asks for a login.
    /// Ends on SIGTERM, SIGHUP or Ctrl-C.
    Serve,
    /// Print the rooms the account is in (id, name, encrypted, direct), one JSON
    /// object per line, through a running `matrix-rat serve`. Exit codes as for
    /// `send`.
    Rooms,
    /// Send a message through a running `matrix-rat serve`. Exit codes: 0 sent,
    /// 2 wrong usage, 3 no `serve` is running for the profile, 4 `serve` refused.
    Send {
        /// The room: its id, its exact name, or its address.
        #[arg(long)]
        room: String,
        /// The text (Markdown), after the options; a single `-` reads it from
        /// standard input.
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        text: Vec<String>,
    },
    /// Print the latest messages of a room, oldest first, one JSON object per line,
    /// through a running `matrix-rat serve`. Exit codes as for `send`.
    Read {
        /// The room: its id, its exact name, or its address.
        #[arg(long)]
        room: String,
        /// How many messages (1 to 100).
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=100))]
        limit: u32,
        /// Only messages that count as this user's (`@user:server`), among the
        /// latest 100. Give it again for each other account of the same person: a
        /// message from any of them counts, each held to the same rule on its own.
        #[arg(long, value_name = "USER")]
        from: Vec<String>,
        /// With `--from`: also take messages whose sender is not verified (see
        /// docs/AUTOMATION.md), from each account alike. Without this, a message counts as that
        /// user's only if it came end-to-end encrypted from a device and an identity
        /// that are verified (each account's own).
        #[arg(long, requires = "from")]
        allow_unverified: bool,
    },
    /// Stay connected to a running `matrix-rat serve` and print messages of a room
    /// as they come (and again when they change), one JSON object per line.
    Listen {
        /// The room: its id, its exact name, or its address.
        #[arg(long)]
        room: String,
        /// Only messages that count as this user's (`@user:server`). Give it again
        /// for each other account of the same person: a message from any of them
        /// counts, each held to the same rule on its own.
        #[arg(long, value_name = "USER")]
        from: Vec<String>,
        /// With `--from`: also take messages whose sender is not verified (see
        /// docs/AUTOMATION.md), from each account alike. Without this, a message counts as that
        /// user's only if it came end-to-end encrypted from a device and an identity
        /// that are verified (each account's own).
        #[arg(long, requires = "from")]
        allow_unverified: bool,
    },
    /// Save the picture or file of one message in a folder, through a running
    /// `matrix-rat serve`, and print where it is and what it is, as a JSON object. Only
    /// a message of the user named with `--from` counts, and only end-to-end encrypted
    /// from a device and an identity that are verified. At most 25 MiB. Exit codes as
    /// for `send`.
    Download {
        /// The room: its id, its exact name, or its address.
        #[arg(long)]
        room: String,
        /// The user whose file it is (`@user:server`). Give it again for each other
        /// account of the same person.
        #[arg(long, value_name = "USER", required = true)]
        from: Vec<String>,
        /// The folder the file is saved in, which has to be there. The file gets a new
        /// name (the time, and an ending that fits what it is); nothing is
        /// overwritten.
        #[arg(long, value_name = "DIR")]
        dir: PathBuf,
        /// The id of the message (`event_id`, as `read` prints it).
        #[arg(value_name = "EVENT_ID")]
        event_id: String,
    },
    /// Send a picture or a file through a running `matrix-rat serve`. It goes as it is:
    /// a photo keeps what the camera wrote into it, the place too, unless `serve` was
    /// started with `remove_picture_metadata` on (then a picture it cannot be removed
    /// from is refused). Only a plain file of at most 25 MiB is sent; no link, and
    /// nothing hidden (a name in the path that begins with a dot). Exit codes as for
    /// `send`.
    SendFile {
        /// The room: its id, its exact name, or its address.
        #[arg(long)]
        room: String,
        /// What is said with it (Markdown).
        #[arg(long, value_name = "TEXT")]
        caption: Option<String>,
        /// The id of the message it answers (`event_id`, as `read` prints it).
        #[arg(long, value_name = "EVENT_ID")]
        reply_to: Option<String>,
        #[arg(value_name = "FILE")]
        file: PathBuf,
    },
    /// An MCP server on standard input and output for one agent, bound to one room,
    /// through a running `matrix-rat serve`: tools to send, answer, edit and react, to
    /// read, to wait for a message, to download the user's files, and to send files. No
    /// tool can reach another room.
    Mcp {
        /// The one room: its id (best), its exact name, or its address.
        #[arg(long)]
        room: String,
        /// The agent's name; its messages are signed with it: `[NAME] text`. Without
        /// this it is read from the environment variable MATRIX_RAT_AGENT_NAME, so
        /// that agents sharing one command line sign with their own names.
        #[arg(long)]
        name: Option<String>,
        /// The user whose messages count as answers (`@user:server`). Give it again
        /// for each other account of the same person: a message from any of them
        /// counts, each held to the same rule on its own. Everything else in the
        /// room is marked as not from the user.
        #[arg(long, value_name = "USER")]
        from: Vec<String>,
        /// With `--from`: also take messages whose sender is not verified (see
        /// docs/AUTOMATION.md), from each account alike. Without this, a message counts as that
        /// user's only if it came end-to-end encrypted from a device and an identity
        /// that are verified (each account's own).
        #[arg(long, requires = "from")]
        allow_unverified: bool,
        /// With `--from`: let the agent download pictures and files of the user's into
        /// this folder, which has to be there. Always only from messages that came
        /// end-to-end encrypted from a verified device and identity, with
        /// `--allow-unverified` too. Without this the agent can download nothing.
        #[arg(long, value_name = "DIR", requires = "from")]
        media_dir: Option<PathBuf>,
        /// Let the agent send files from this folder and the folders in it, which has to
        /// be there; everyone in the room can see and keep them. Give it again for each
        /// other folder. Nothing hidden (a name that begins with a dot) and no link is
        /// sent. Without this the agent can send no file.
        #[arg(long, value_name = "DIR")]
        send_dir: Vec<PathBuf>,
    },
    /// A Matrix push gateway for the browser app's notifications while it is closed,
    /// for those who run a homeserver (see docs/PUSH-GATEWAY.md): it takes the homeserver's
    /// notifications and sends them on as Web Push, encrypted for each browser.
    #[command(subcommand)]
    PushGateway(GatewayCommand),
}

/// `matrix-rat push-gateway …`.
#[derive(Clone, PartialEq, Eq, Subcommand)]
enum GatewayCommand {
    /// Make the gateway's key (VAPID) and write it to a new file that only you can
    /// read; print its public key, for the server's .well-known. An existing file is
    /// never overwritten.
    Keygen {
        #[arg(value_name = "FILE")]
        file: PathBuf,
    },
    /// Print the public key of the key in FILE.
    PublicKey {
        #[arg(value_name = "FILE")]
        file: PathBuf,
    },
    /// Serve the homeserver's notifications until SIGTERM or Ctrl-C. Logs to standard
    /// error: counts and kinds, nothing of a notification.
    Run {
        /// The address to listen on (`127.0.0.1:8787`): one that only the homeserver
        /// (through its reverse proxy) can reach.
        #[arg(long, value_name = "ADDRESS")]
        listen: SocketAddr,
        /// The key file `keygen` wrote.
        #[arg(long, value_name = "FILE")]
        key: PathBuf,
        /// A contact for the push services: `mailto:you@example.org` or an https: URL.
        #[arg(long, value_name = "CONTACT")]
        subject: String,
    },
}

/// Hand-written: a room, a user and a text are private; which command it is, is not.
impl fmt::Debug for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Doctor => "Doctor",
            Self::Serve => "Serve",
            Self::Rooms => "Rooms",
            Self::Send { .. } => "Send",
            Self::Read { .. } => "Read",
            Self::Listen { .. } => "Listen",
            Self::Download { .. } => "Download",
            Self::SendFile { .. } => "SendFile",
            Self::Mcp { .. } => "Mcp",
            Self::PushGateway(GatewayCommand::Keygen { .. }) => "PushGateway(Keygen)",
            Self::PushGateway(GatewayCommand::PublicKey { .. }) => "PushGateway(PublicKey)",
            Self::PushGateway(GatewayCommand::Run { .. }) => "PushGateway(Run)",
        })
    }
}

/// Redacts the target link/address from Debug output.
impl fmt::Debug for Args {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Args")
            .field("command", &self.command)
            .field("profile", &self.profile)
            .field("demo", &self.demo)
            .field("reload_theme", &self.reload_theme)
            .field("print_template", &self.print_template)
            .field("has_target", &self.target.is_some())
            .finish()
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "the entry point: the main thread is the runtime's"
)]
fn main() -> Result<std::process::ExitCode> {
    // Before anything can start a thread, and for every way to start: the app, `serve`, its
    // clients and the push gateway.
    heap::limit_pools();
    // Unified privacy-safe panic hook from line 1: covers CLI subcommands, daemons,
    // push-gateway, doctor, and early startup before `matrix::spawn_with` or `TerminalGuard`.
    crash::install_panic_hook(crash::CrashPart::Cli);
    let args = Args::parse();
    if let Some(generator) = &args.print_template {
        let Some((_, template)) = theme::TEMPLATES.iter().find(|(name, _)| name == generator)
        else {
            let known: Vec<&str> = theme::TEMPLATES.iter().map(|(name, _)| *name).collect();
            anyhow::bail!(
                "no template for {generator:?}; available: {}",
                known.join(", ")
            );
        };
        print!("{template}");
        return Ok(std::process::ExitCode::SUCCESS);
    }
    // A service of its own: no profile, no folders, no lock, no local crash file.
    if let Some(Command::PushGateway(command)) = args.command {
        crash::set_part(crash::CrashPart::PushGateway);
        return push_gateway(command);
    }
    let paths = paths::Paths::new(&args.profile)?;
    let serve = match args.command {
        Some(Command::Doctor) => {
            crash::set_part(crash::CrashPart::Doctor);
            // Before anything is made or locked: strictly read-only.
            print!(
                "{}",
                doctor::command_line(&paths.config_file(), &paths.crash_note_file())
            );
            return Ok(std::process::ExitCode::SUCCESS);
        }
        Some(Command::Serve) => {
            crash::set_part(crash::CrashPart::Serve);
            true
        }
        Some(Command::PushGateway(_)) => return Ok(std::process::ExitCode::from(2)),
        // The clients of a running `serve`: they make no folder, take no lock, open
        // no store and write no log. They end with their own exit codes.
        Some(command) => {
            let part = match &command {
                Command::Mcp { .. } => crash::CrashPart::Mcp,
                Command::Rooms
                | Command::Send { .. }
                | Command::Read { .. }
                | Command::Listen { .. }
                | Command::Download { .. }
                | Command::SendFile { .. }
                | Command::Doctor
                | Command::Serve
                | Command::PushGateway(_) => crash::CrashPart::Cli,
            };
            crash::set_part(part);
            // Pre-computes `<log_dir>/last-crash.txt` without creating any directories;
            // on panic it succeeds only if the profile's log dir already exists.
            crash::set_note_path(&paths);
            let env_name = std::env::var_os(agent::mcp::NAME_ENV);
            std::process::exit(i32::from(client_command(
                command,
                &paths,
                env_name.as_deref(),
            )))
        }
        None => {
            crash::set_part(crash::CrashPart::Ui);
            false
        }
    };
    if args.reload_theme {
        crash::set_part(crash::CrashPart::Cli);
        // Works without the profile lock: the running instances hold it.
        watch::signal_running_instances(&paths);
        return Ok(std::process::ExitCode::SUCCESS);
    }
    let paths = run_paths(paths, args.demo, serve);
    paths.create_dirs()?;
    if !args.demo {
        crash::set_note_path(&paths);
    }
    let config = config::Config::load(&paths.config_file())?;
    notify::set_app_icon(config.notification_icon);

    // From the lock on, `matrix-rat --reload-theme` takes this process for a running
    // instance and sends it a signal, which ends a program that does not handle it.
    // The app listens for it only once its screen is set up, and `serve` never does:
    // until something listens, the signal is ignored.
    watch::ignore_reload_signal();
    // Held for the whole run: two instances on one profile would corrupt the SDK stores.
    let _lock = lock::ProfileLock::acquire(&paths)?;
    let _log_guard = logging::init(&paths)?;
    // Not the profile's name: it is the name of the log's own directory already.
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "starting");

    let runtime = runtime::build_runtime(serve)?;
    let result = if serve {
        runtime.block_on(agent::serve::run(&paths, &config))
    } else {
        runtime.block_on(shell::terminal::run(
            &paths,
            &config,
            args.demo,
            args.target,
        ))
    };
    // Belt-and-suspenders: never let a hung blocking thread (e.g. stale NFS
    // mount) keep the process alive past quit while holding `ProfileLock`.
    runtime.shutdown_timeout(std::time::Duration::from_secs(3));
    // Best-effort bounded cleanup of any `.matrix-rat-*.part` files left open by a
    // blocking save or archive thread cut short by `shutdown_timeout`.
    files::remove_active_partials_bounded(std::time::Duration::from_millis(500));
    if let Err(err) = &result {
        tracing::error!(why = %logsafe::kind_any(err), "exited with error");
        // A missing login has an exit code of its own (a restart does not mend it), and
        // so does a session that could not be opened just now (a restart may).
        if let Some(code) = agent::serve::exit_code(err) {
            eprintln!("Error: {err}");
            return Ok(code.into());
        }
    }
    result.map(|()| std::process::ExitCode::SUCCESS)
}

/// The folders a run of the app uses. The demo's are its own (`Paths::for_demo`): it
/// writes nothing of the profile's, so it needs neither its lock nor its log, and it
/// would sweep the profile's leftovers (sounds, videos, notification icons) from under
/// an instance that runs on it. `serve` has no demo.
fn run_paths(paths: paths::Paths, demo: bool, serve: bool) -> paths::Paths {
    if demo && !serve {
        paths.for_demo()
    } else {
        paths
    }
}

/// `matrix-rat push-gateway …`. It reads no profile and makes no folder; `run` logs to
/// standard error (a service's journal), the others print what they made.
#[expect(
    clippy::disallowed_methods,
    reason = "the entry point of the gateway: the main thread is the runtime's"
)]
fn push_gateway(command: GatewayCommand) -> Result<std::process::ExitCode> {
    match command {
        GatewayCommand::Keygen { file } => {
            println!("{}", push::keygen(&file)?);
            eprintln!("{}", push::keygen_hint());
        }
        GatewayCommand::PublicKey { file } => println!("{}", push::public_key(&file)?),
        GatewayCommand::Run {
            listen,
            key,
            subject,
        } => {
            logging::init_stderr()?;
            tracing::info!(
                version = env!("CARGO_PKG_VERSION"),
                "push gateway: starting"
            );
            let config = push::Config::new(listen, &key, subject)?;
            let result = runtime::build_runtime(true)?.block_on(push::run(config));
            if let Err(err) = &result {
                tracing::error!(why = %logsafe::kind_any(err), "push gateway: ended with an error");
            }
            result?;
        }
    }
    Ok(std::process::ExitCode::SUCCESS)
}

/// Runs `send`, `read`, `listen`, `download`, `send-file` or `mcp` against the profile's
/// `serve` and returns the exit code. What is wrong is said on standard error, where it
/// is the user's (or the agent's) to read; nothing is logged. `env_name` is the agent's
/// name from the environment, which only `mcp` looks at.
#[expect(
    clippy::disallowed_methods,
    reason = "a command-line client: its one thread runs the request to its end"
)]
fn client_command(
    command: Command,
    paths: &paths::Paths,
    env_name: Option<&std::ffi::OsStr>,
) -> u8 {
    use agent::client::{self, exit};
    let socket = paths.agent_socket();
    let profile = paths.profile.as_str();
    let usage = |what: String| {
        eprintln!("matrix-rat: {what}");
        exit::USAGE
    };
    // The arguments are checked before anything is connected.
    let (room, from) = match &command {
        Command::Rooms => (None, &[][..]),
        Command::Send { room, .. } | Command::SendFile { room, .. } => (Some(room), &[][..]),
        Command::Read { room, from, .. }
        | Command::Listen { room, from, .. }
        | Command::Download { room, from, .. }
        | Command::Mcp { room, from, .. } => (Some(room), from.as_slice()),
        Command::Doctor | Command::Serve | Command::PushGateway(_) => return exit::USAGE,
    };
    if let Some(room) = room
        && let Err(what) = client::check_room_arg(room)
    {
        return usage(what);
    }
    if let Err(what) = client::check_from_args(from) {
        return usage(what);
    }
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("matrix-rat: could not start: {err}");
            return exit::FAILED;
        }
    };
    let mut out = std::io::stdout();
    // Where the commands note what they left out; never what a message says.
    let mut notes = std::io::stderr();
    let trust = |allow_unverified: bool| {
        if allow_unverified {
            agent::proto::Trust::AllowUnverified
        } else {
            agent::proto::Trust::Verified
        }
    };
    let outcome = match command {
        Command::Rooms => runtime.block_on(client::rooms(&socket, &mut out)),
        Command::Send { room, text } => {
            let text = match client::text_arg(&text, &mut std::io::stdin()) {
                Ok(text) => text,
                Err(what) => return usage(what),
            };
            runtime.block_on(client::send(&socket, &room, &text, &mut out))
        }
        Command::Read {
            room,
            limit,
            from,
            allow_unverified,
        } => {
            let from = client::Sender::of(&from, trust(allow_unverified));
            runtime.block_on(client::read(
                &socket,
                &room,
                limit as usize,
                from,
                &mut out,
                &mut notes,
            ))
        }
        Command::Listen {
            room,
            from,
            allow_unverified,
        } => {
            let from = client::Sender::of(&from, trust(allow_unverified));
            runtime.block_on(client::listen(&socket, &room, from, &mut out, &mut notes))
        }
        Command::Download {
            room,
            from,
            dir,
            event_id,
        } => {
            if let Err(what) = client::check_event_arg(&event_id) {
                return usage(what);
            }
            let folder = match client::folder_arg("--dir", &dir) {
                Ok(folder) => folder,
                Err(what) => return usage(what),
            };
            runtime.block_on(client::download(
                &socket, &room, &event_id, &from, &folder, &mut out,
            ))
        }
        Command::SendFile {
            room,
            caption,
            reply_to,
            file,
        } => {
            let checked = caption
                .as_deref()
                .map_or(Ok(()), client::check_caption_arg)
                .and_then(|()| reply_to.as_deref().map_or(Ok(()), client::check_reply_arg))
                .and_then(|()| client::file_arg(&file));
            let file = match checked {
                Ok(file) => file,
                Err(what) => return usage(what),
            };
            let with = client::With {
                signature: None,
                caption: caption.as_deref(),
                reply_to: reply_to.as_deref(),
                key: None,
            };
            runtime.block_on(client::send_file(&socket, &room, with, file, &mut out))
        }
        Command::Mcp {
            room,
            name,
            from,
            allow_unverified,
            media_dir,
            send_dir,
        } => {
            let name = match agent::mcp::agent_name(name.as_deref(), env_name) {
                Ok(name) => name,
                Err(what) => return usage(what),
            };
            // The folders are opened here, once: whatever their paths lead to later, the
            // agent's files go into the one the user named, and come from those.
            let media = match media_dir
                .map(|dir| client::folder_arg("--media-dir", &dir))
                .transpose()
            {
                Ok(media) => media,
                Err(what) => return usage(what),
            };
            let send = match client::send_folders_arg(&send_dir) {
                Ok(send) => send,
                Err(what) => return usage(what),
            };
            // Speaks until its input ends. What goes wrong with `serve` meanwhile is
            // told to the agent, call by call.
            runtime.block_on(agent::mcp::run_stdio(agent::mcp::Config {
                socket,
                profile: profile.to_owned(),
                room,
                name,
                from,
                trust: trust(allow_unverified),
                media,
                send,
            }));
            // Standard input and output are read and written on threads of the
            // runtime that cannot be stopped. One still in a read (the input is open
            // while nobody takes the answers) or a write (nobody reads them) would
            // hold the end of the program for good when the runtime is dropped.
            runtime.shutdown_timeout(std::time::Duration::from_secs(1));
            // A file that was still being written then.
            files::remove_active_partials_bounded(std::time::Duration::from_millis(500));
            Ok(())
        }
        Command::Doctor | Command::Serve | Command::PushGateway(_) => return exit::USAGE,
    };
    match outcome {
        Ok(()) => exit::OK,
        Err(err) => {
            eprintln!("matrix-rat: {}", err.message(profile));
            err.exit_code()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn parse(words: &[&str]) -> Args {
        Args::try_parse_from(std::iter::once("matrix-rat").chain(words.iter().copied()))
            .unwrap_or_else(|err| panic!("{words:?}: {err}"))
    }

    // What the limit does is tested where it is (`heap` in the engine); that the program
    // sets it, and before all else, shows only here: it is `main`'s first statement.
    #[test]
    fn the_memory_pools_are_limited_before_anything_else() {
        let (_, body) = include_str!("main.rs")
            .split_once("\nfn main() -> Result<std::process::ExitCode> {\n")
            .unwrap();
        let first = body
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with("//"));
        assert_eq!(first, Some("heap::limit_pools();"));
    }

    #[test]
    fn doctor_is_a_word_of_its_own_and_links_still_open() {
        Args::command().debug_assert();
        let args = parse(&["doctor"]);
        assert_eq!(args.command, Some(Command::Doctor));
        assert_eq!(args.target, None);
        let args = parse(&["--profile", "work", "doctor"]);
        assert_eq!(args.command, Some(Command::Doctor));
        assert_eq!(args.profile, "work");
        for link in [
            "#rust:matrix.org",
            "!room:example.org",
            "@bob:example.org",
            "https://matrix.to/#/#rust:matrix.org",
            "matrix:r/rust:matrix.org",
        ] {
            let args = parse(&[link]);
            assert_eq!(args.command, None, "{link}");
            assert_eq!(args.target.as_deref(), Some(link));
        }
        let args = parse(&["--demo"]);
        assert_eq!((args.command, args.demo), (None, true));
        // The link stays out of debug output; the command is no secret.
        let shown = format!("{:?}", parse(&["@bob:example.org"]));
        assert!(!shown.contains("bob"), "{shown}");
        assert!(format!("{:?}", parse(&["doctor"])).contains("Doctor"));
    }

    #[test]
    fn the_demo_runs_on_a_profile_of_its_own() {
        let profile = paths::Paths::new("default").unwrap();
        let demo = run_paths(profile.clone(), true, false);
        assert!(demo.is_demo());
        // Its lock is not the profile's, so it starts beside a matrix-rat that runs on it.
        assert_ne!(demo.lock_file(), profile.lock_file());
        assert_eq!(demo.config_file(), profile.config_file());
        // Without `--demo`, and for `serve`, which has no demo: the profile's own.
        assert_eq!(
            run_paths(profile.clone(), false, false).lock_file(),
            profile.lock_file()
        );
        assert_eq!(
            run_paths(profile.clone(), true, true).lock_file(),
            profile.lock_file()
        );
    }

    #[test]
    fn the_commands_for_agents_are_words_of_their_own_and_keep_their_arguments_private() {
        assert_eq!(parse(&["serve"]).command, Some(Command::Serve));
        let args = parse(&["--profile", "bot", "serve"]);
        assert_eq!(
            (args.command, args.profile.as_str()),
            (Some(Command::Serve), "bot")
        );
        // The profile may come after the command too.
        assert_eq!(parse(&["serve", "--profile", "bot"]).profile, "bot");
        assert_eq!(parse(&["rooms"]).command, Some(Command::Rooms));

        // Everything after the first word of the text is text, dashes and all.
        let args = parse(&["send", "--room", "Agents", "ls", "-la", "--room", "x"]);
        assert_eq!(
            args.command,
            Some(Command::Send {
                room: "Agents".into(),
                text: vec!["ls".into(), "-la".into(), "--room".into(), "x".into()],
            })
        );
        let args = parse(&["--profile", "bot", "send", "--room", "!r:example.org", "-"]);
        assert_eq!(
            (args.command, args.profile.as_str()),
            (
                Some(Command::Send {
                    room: "!r:example.org".into(),
                    text: vec!["-".into()],
                }),
                "bot"
            )
        );
        assert_eq!(
            parse(&["read", "--room", "Agents"]).command,
            Some(Command::Read {
                room: "Agents".into(),
                limit: 20,
                from: Vec::new(),
                allow_unverified: false,
            })
        );
        assert_eq!(
            parse(&[
                "read",
                "--room",
                "Agents",
                "--limit",
                "100",
                "--from",
                "@ann:example.org"
            ])
            .command,
            Some(Command::Read {
                room: "Agents".into(),
                limit: 100,
                from: vec!["@ann:example.org".into()],
                allow_unverified: false,
            })
        );
        assert_eq!(
            parse(&["listen", "--room", "Agents", "--from", "@ann:example.org"]).command,
            Some(Command::Listen {
                room: "Agents".into(),
                from: vec!["@ann:example.org".into()],
                allow_unverified: false,
            })
        );
        assert_eq!(
            parse(&["mcp", "--room", "Agents", "--name", "builder"]).command,
            Some(Command::Mcp {
                room: "Agents".into(),
                name: Some("builder".into()),
                from: Vec::new(),
                allow_unverified: false,
                media_dir: None,
                send_dir: Vec::new(),
            })
        );
        // A folder for the user's files, and the command that takes one of them.
        assert_eq!(
            parse(&[
                "mcp",
                "--room",
                "Agents",
                "--from",
                "@ann:example.org",
                "--media-dir",
                "/srv/files"
            ])
            .command,
            Some(Command::Mcp {
                room: "Agents".into(),
                name: None,
                from: vec!["@ann:example.org".into()],
                allow_unverified: false,
                media_dir: Some("/srv/files".into()),
                send_dir: Vec::new(),
            })
        );
        // Folders to send files from (for them it takes no user), and the command that
        // sends one.
        assert_eq!(
            parse(&[
                "mcp",
                "--room",
                "Agents",
                "--send-dir",
                "/srv/out",
                "--send-dir",
                "charts"
            ])
            .command,
            Some(Command::Mcp {
                room: "Agents".into(),
                name: None,
                from: Vec::new(),
                allow_unverified: false,
                media_dir: None,
                send_dir: vec!["/srv/out".into(), "charts".into()],
            })
        );
        assert_eq!(
            parse(&[
                "send-file",
                "--room",
                "Agents",
                "--caption",
                "the chart",
                "--reply-to",
                "$event",
                "chart.png"
            ])
            .command,
            Some(Command::SendFile {
                room: "Agents".into(),
                caption: Some("the chart".into()),
                reply_to: Some("$event".into()),
                file: "chart.png".into(),
            })
        );
        assert_eq!(
            parse(&[
                "download",
                "--room",
                "Agents",
                "--from",
                "@ann:example.org",
                "--dir",
                "files",
                "$event"
            ])
            .command,
            Some(Command::Download {
                room: "Agents".into(),
                from: vec!["@ann:example.org".into()],
                dir: "files".into(),
                event_id: "$event".into(),
            })
        );
        // Taking what is not verified is said in so many words, and only makes
        // sense for a user.
        assert_eq!(
            parse(&[
                "mcp",
                "--room",
                "Agents",
                "--name",
                "builder",
                "--from",
                "@ann:example.org",
                "--allow-unverified"
            ])
            .command,
            Some(Command::Mcp {
                room: "Agents".into(),
                name: Some("builder".into()),
                from: vec!["@ann:example.org".into()],
                allow_unverified: true,
                media_dir: None,
                send_dir: Vec::new(),
            })
        );
        assert!(matches!(
            parse(&[
                "read",
                "--room",
                "R",
                "--from",
                "@a:b.c",
                "--allow-unverified"
            ])
            .command,
            Some(Command::Read {
                allow_unverified: true,
                ..
            })
        ));
        assert!(matches!(
            parse(&[
                "listen",
                "--room",
                "R",
                "--allow-unverified",
                "--from",
                "@a:b.c"
            ])
            .command,
            Some(Command::Listen {
                allow_unverified: true,
                ..
            })
        ));

        // What is missing or out of range is a usage error (exit code 2).
        for words in [
            &["send"][..],
            &["send", "--room", "Agents"],
            &["send", "hello"],
            &["read"],
            &["read", "--room", "Agents", "--limit", "0"],
            &["read", "--room", "Agents", "--limit", "101"],
            &["read", "--room", "Agents", "--limit", "many"],
            &["listen"],
            &["mcp", "--name", "builder"],
            &[
                "mcp",
                "--room",
                "Agents",
                "--name",
                "builder",
                "--allow-unverified",
            ],
            &["read", "--room", "Agents", "--allow-unverified"],
            &["listen", "--room", "Agents", "--allow-unverified"],
            &["serve", "--room", "Agents"],
            // Files are the user's or nobody's, and go into a folder that is named.
            &["mcp", "--room", "Agents", "--media-dir", "/srv/files"],
            &["download", "--room", "R", "--dir", "/srv/files", "$event"],
            &["download", "--room", "R", "--from", "@a:b.c", "$event"],
            &["download", "--room", "R", "--from", "@a:b.c", "--dir", "d"],
            &[
                "download",
                "--from",
                "@a:b.c",
                "--dir",
                "/srv/files",
                "$event",
            ],
            // One file, in a room that is named.
            &["send-file", "--room", "R"],
            &["send-file", "a.txt"],
            &["send-file", "--room", "R", "a.txt", "b.txt"],
            // There is no way to take one that is not verified.
            &[
                "download",
                "--room",
                "R",
                "--from",
                "@a:b.c",
                "--dir",
                "/srv/files",
                "--allow-unverified",
                "$event",
            ],
        ] {
            let err =
                Args::try_parse_from(std::iter::once("matrix-rat").chain(words.iter().copied()))
                    .expect_err(&format!("{words:?}"));
            assert_eq!(err.exit_code(), 2, "{words:?}");
        }

        // The room, the user, the name and the text stay out of debug output.
        for words in [
            &["send", "--room", "Secret Garden", "the", "launch", "codes"][..],
            &[
                "read",
                "--room",
                "Secret Garden",
                "--from",
                "@alice:example.org",
            ],
            &[
                "listen",
                "--room",
                "!hidden:example.org",
                "--from",
                "@alice:example.org",
            ],
            &[
                "mcp",
                "--room",
                "Secret Garden",
                "--name",
                "raise-alice",
                "--from",
                "@alice:example.org",
                "--media-dir",
                "/home/alice/hidden",
                "--send-dir",
                "/home/alice/hidden",
            ],
            &[
                "send-file",
                "--room",
                "Secret Garden",
                "--caption",
                "the launch codes",
                "--reply-to",
                "$launch",
                "/home/alice/hidden/launch.txt",
            ],
            &[
                "download",
                "--room",
                "Secret Garden",
                "--from",
                "@alice:example.org",
                "--dir",
                "/home/alice/hidden",
                "$launch",
            ],
        ] {
            let shown = format!("{:?}", parse(words));
            for private in ["Garden", "launch", "alice", "hidden", "example.org"] {
                assert!(!shown.contains(private), "{private} in {shown}");
            }
        }
        assert!(format!("{:?}", parse(&["mcp", "--room", "R", "--name", "n"])).contains("Mcp"));

        // The name may be left to the environment; that there is one at all is
        // checked when the command runs.
        assert_eq!(
            parse(&["mcp", "--room", "Agents"]).command,
            Some(Command::Mcp {
                room: "Agents".into(),
                name: None,
                from: Vec::new(),
                allow_unverified: false,
                media_dir: None,
                send_dir: Vec::new(),
            })
        );
    }

    /// `push-gateway` has three words of its own; what they are given (paths, the
    /// address, the contact) stays out of debug output.
    #[test]
    fn the_push_gateway_is_a_command_of_its_own_and_keeps_its_arguments_private() {
        assert_eq!(
            parse(&["push-gateway", "keygen", "/secrets/vapid.key"]).command,
            Some(Command::PushGateway(GatewayCommand::Keygen {
                file: "/secrets/vapid.key".into()
            }))
        );
        assert_eq!(
            parse(&["push-gateway", "public-key", "/secrets/vapid.key"]).command,
            Some(Command::PushGateway(GatewayCommand::PublicKey {
                file: "/secrets/vapid.key".into()
            }))
        );
        let run = [
            "push-gateway",
            "run",
            "--listen",
            "127.0.0.1:8787",
            "--key",
            "/secrets/vapid.key",
            "--subject",
            "mailto:ops@example.org",
        ];
        assert_eq!(
            parse(&run).command,
            Some(Command::PushGateway(GatewayCommand::Run {
                listen: "127.0.0.1:8787".parse().unwrap(),
                key: "/secrets/vapid.key".into(),
                subject: "mailto:ops@example.org".into(),
            }))
        );
        let shown = format!("{:?}", parse(&run));
        for private in ["secrets", "vapid", "8787", "127.0.0.1", "ops@example"] {
            assert!(!shown.contains(private), "{private} in {shown}");
        }
        assert!(shown.contains("PushGateway(Run)"), "{shown}");

        for words in [
            &["push-gateway"][..],
            &["push-gateway", "keygen"],
            &["push-gateway", "public-key"],
            &["push-gateway", "serve"],
            &[
                "push-gateway",
                "run",
                "--key",
                "k",
                "--subject",
                "mailto:a@b.c",
            ],
            &[
                "push-gateway",
                "run",
                "--listen",
                "127.0.0.1:1",
                "--subject",
                "s",
            ],
            &[
                "push-gateway",
                "run",
                "--listen",
                "127.0.0.1:1",
                "--key",
                "k",
            ],
            &[
                "push-gateway",
                "run",
                "--listen",
                "localhost",
                "--key",
                "k",
                "--subject",
                "s",
            ],
        ] {
            let err =
                Args::try_parse_from(std::iter::once("matrix-rat").chain(words.iter().copied()))
                    .expect_err(&format!("{words:?}"));
            assert_eq!(err.exit_code(), 2, "{words:?}");
        }
    }

    /// `keygen` makes no profile's folders and never writes over a file.
    #[test]
    fn push_gateway_keygen_writes_a_new_file_only() {
        let root = std::env::temp_dir().join(format!("mr-main-keygen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("vapid.key");
        let keygen = || GatewayCommand::Keygen { file: file.clone() };
        assert_eq!(
            push_gateway(keygen()).unwrap(),
            std::process::ExitCode::SUCCESS
        );
        let written = std::fs::read_to_string(&file).unwrap();
        assert!(push_gateway(keygen()).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), written);
        assert_eq!(
            push_gateway(GatewayCommand::PublicKey { file: file.clone() }).unwrap(),
            std::process::ExitCode::SUCCESS
        );
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `--from` once for each account of the user: none, one (as it always was) or
    /// several, on `read`, `listen` and `mcp` alike, in the order given.
    #[test]
    fn from_may_name_several_accounts_of_the_user() {
        let from = |words: &[&str]| -> (Vec<String>, bool) {
            match parse(words).command {
                Some(
                    Command::Read {
                        from,
                        allow_unverified,
                        ..
                    }
                    | Command::Listen {
                        from,
                        allow_unverified,
                        ..
                    }
                    | Command::Mcp {
                        from,
                        allow_unverified,
                        ..
                    },
                ) => (from, allow_unverified),
                other => panic!("{words:?}: {other:?}"),
            }
        };
        let (ann, beeper) = ("@ann:example.org", "@ann:beeper.example");
        for command in ["read", "listen", "mcp"] {
            let base = [command, "--room", "Agents"];
            let with = |extra: &[&'static str]| -> Vec<&str> {
                base.iter().chain(extra).copied().collect()
            };
            assert_eq!(from(&base), (Vec::new(), false), "{command}");
            assert_eq!(
                from(&with(&["--from", ann])),
                (vec![ann.to_owned()], false),
                "{command}"
            );
            assert_eq!(
                from(&with(&["--from", ann, "--from", beeper])),
                (vec![ann.to_owned(), beeper.to_owned()], false),
                "{command}"
            );
            // In the order given, also around other options.
            assert_eq!(
                from(&with(&[
                    "--from",
                    beeper,
                    "--allow-unverified",
                    "--from",
                    ann
                ])),
                (vec![beeper.to_owned(), ann.to_owned()], true),
                "{command}"
            );
            // One value each time: a second word is not taken for an account.
            let words = with(&["--from", ann, beeper]);
            let parsed =
                Args::try_parse_from(std::iter::once("matrix-rat").chain(words.iter().copied()));
            assert!(parsed.is_err(), "{words:?}");
            // A `--from` without a value is a usage error.
            let words = with(&["--from"]);
            let err =
                Args::try_parse_from(std::iter::once("matrix-rat").chain(words.iter().copied()))
                    .expect_err(&format!("{words:?}"));
            assert_eq!(err.exit_code(), 2, "{words:?}");
        }
        // Both accounts stay out of debug output.
        let shown = format!(
            "{:?}",
            parse(&[
                "mcp", "--room", "Agents", "--name", "n", "--from", ann, "--from", beeper
            ])
        );
        assert!(
            !shown.contains("ann") && !shown.contains("beeper") && !shown.contains("example"),
            "{shown}"
        );
    }

    /// Every `--from` is checked, and the same account twice is a usage error too,
    /// before anything is connected; two good ones go on to look for `serve`.
    #[test]
    fn every_from_is_checked_before_connecting() {
        let root = std::env::temp_dir().join(format!("mr-main-from-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = paths::Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "bot".into(),
        };
        let (ann, beeper) = ("@ann:example.org", "@ann:beeper.example");
        for command in ["read", "listen", "mcp"] {
            let base = [command, "--room", "Agents", "--name", "builder"];
            let base = if command == "mcp" {
                &base[..]
            } else {
                &base[..3]
            };
            for (from, code) in [
                (&[ann, beeper][..], 3),
                (&[ann, ""], 2),
                (&["", ann], 2),
                (&[ann, "beeper"], 2),
                (&[ann, ann], 2),
                (&[ann, beeper, ann], 2),
            ] {
                // (`mcp` with good arguments would go on to serve on standard input.)
                if command == "mcp" && code != 2 {
                    continue;
                }
                let mut words = base.to_vec();
                for user in from {
                    words.extend(["--from", *user]);
                }
                let command = parse(&words).command.unwrap();
                assert_eq!(client_command(command, &paths, None), code, "{words:?}");
            }
        }
        assert!(!root.exists(), "a client made a folder");
    }

    #[test]
    fn a_client_command_with_a_bad_argument_ends_with_the_usage_code_before_connecting() {
        // A profile whose runtime folder is not there: nothing is made of it.
        let root = std::env::temp_dir().join(format!("mr-main-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = paths::Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "bot".into(),
        };
        for words in [
            &["read", "--room", "  "][..],
            &["read", "--room", "Agents", "--from", "ann"],
            &["listen", "--room", "Agents", "--from", "#room:example.org"],
            &["mcp", "--room", "Agents", "--name", "a]b"],
            &[
                "mcp", "--room", "Agents", "--name", "builder", "--from", "@ann",
            ],
            &["send", "--room", "Agents", "  "],
            // A folder that is not there is not made; what is no event's id names none.
            &[
                "mcp",
                "--room",
                "Agents",
                "--name",
                "builder",
                "--from",
                "@ann:example.org",
                "--media-dir",
                "/nowhere/files",
            ],
            &[
                "download",
                "--room",
                "Agents",
                "--from",
                "@ann:example.org",
                "--dir",
                "/nowhere/files",
                "$event",
            ],
            &[
                "download",
                "--room",
                "Agents",
                "--from",
                "@ann:example.org",
                "--dir",
                "/",
                "event",
            ],
            &[
                "mcp",
                "--room",
                "Agents",
                "--name",
                "builder",
                "--send-dir",
                "/nowhere/files",
            ],
            &["send-file", "--room", "Agents", "/nowhere/a.txt"],
            &["send-file", "--room", "Agents", "/"],
            &["send-file", "--room", "Agents", "/dev/null"],
            &["send-file", "--room", " ", "Cargo.toml"],
            &[
                "send-file",
                "--room",
                "Agents",
                "--caption",
                " ",
                "Cargo.toml",
            ],
            &[
                "send-file",
                "--room",
                "Agents",
                "--reply-to",
                "event",
                "Cargo.toml",
            ],
        ] {
            let command = parse(words).command.unwrap();
            assert_eq!(client_command(command, &paths, None), 2, "{words:?}");
        }
        // No name at all, and a name from the environment that is not fine: the
        // same usage error as a bad `--name`.
        let too_long = "n".repeat(agent::mcp::MAX_AGENT_NAME + 1);
        let hostile: [Option<&str>; 7] = [
            None,
            Some(""),
            Some("a]b"),
            Some("two\nlines"),
            Some("esc\u{1b}[31m"),
            Some("flip\u{202e}"),
            Some(too_long.as_str()),
        ];
        for env in hostile {
            let command = parse(&["mcp", "--room", "Agents"]).command.unwrap();
            let env = env.map(std::ffi::OsStr::new);
            assert_eq!(client_command(command, &paths, env), 2, "{env:?}");
        }
        // A bad `--name` is not mended by a good name in the environment.
        let command = parse(&["mcp", "--room", "Agents", "--name", "a]b"])
            .command
            .unwrap();
        let env = Some(std::ffi::OsStr::new("builder"));
        assert_eq!(client_command(command, &paths, env), 2);
        // With good arguments and no `serve`: said so, with its own code.
        for words in [
            &["rooms"][..],
            &["read", "--room", "Agents"],
            &["send", "--room", "Agents", "hello"],
            &["listen", "--room", "Agents", "--from", "@ann:example.org"],
        ] {
            let command = parse(words).command.unwrap();
            assert_eq!(client_command(command, &paths, None), 3, "{words:?}");
        }
        assert!(!root.exists(), "a client made a folder");
        // `download` looks for `serve` once its folder is there.
        let files = std::env::temp_dir().join(format!("mr-main-files-{}", std::process::id()));
        std::fs::create_dir_all(&files).unwrap();
        let command = Command::Download {
            room: "Agents".into(),
            from: vec!["@ann:example.org".into()],
            dir: files.clone(),
            event_id: "$event".into(),
        };
        assert_eq!(client_command(command, &paths, None), 3);
        assert_eq!(std::fs::read_dir(&files).unwrap().count(), 0);
        // And `send-file` once it has read its file.
        std::fs::write(files.join("a.txt"), b"a").unwrap();
        std::fs::write(files.join(".env"), b"a").unwrap();
        for (name, code) in [("a.txt", 3), (".env", 2)] {
            let command = Command::SendFile {
                room: "Agents".into(),
                caption: None,
                reply_to: None,
                file: files.join(name),
            };
            assert_eq!(client_command(command, &paths, None), code, "{name}");
        }
        let _ = std::fs::remove_dir_all(&files);
    }
}
