//! Reports the TCP ports that the current user opens and closes, until standard input closes.
//!
//! The autoport client starts this program over SSH. It can also be run by hand in a terminal.

mod names;
mod netlink;
mod ports;
mod session;

use std::{
    io,
    os::fd::AsFd,
    process::ExitCode,
    time::{Duration, Instant},
};

use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::Errno,
};

use crate::{
    netlink::Scanner,
    session::{Session, SessionError},
};

const CHECK_INTERVAL: Duration = Duration::from_millis(500);

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("autoport-agent: {}", describe(&error));
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), SessionError> {
    let uid = rustix::process::getuid().as_raw();
    let Some(mut session) = connected(Session::start(io::stdout(), uid, Instant::now()))? else {
        return Ok(());
    };
    let mut scanner = Scanner::new();
    loop {
        let result = session.update(scanner.tcp_listeners(), names::find, Instant::now());
        if connected(result)?.is_none() || !wait(CHECK_INTERVAL)? {
            return Ok(());
        }
    }
}

/// Turns "nobody reads our output any more" into `None`. It is how a session normally ends.
fn connected<T>(result: Result<T, SessionError>) -> Result<Option<T>, SessionError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(SessionError::Output(error)) if error.kind() == io::ErrorKind::BrokenPipe => Ok(None),
        Err(error) => Err(error),
    }
}

/// Waits for `duration`. Returns `false` at once if the client disconnects.
fn wait(duration: Duration) -> io::Result<bool> {
    let (stdin, stdout) = (io::stdin(), io::stdout());
    let deadline = Instant::now() + duration;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let timeout = Timespec::try_from(left).map_err(io::Error::other)?;
        // Without requested events, only errors and a closed pipe are reported for stdout.
        let mut fds = [
            PollFd::new(&stdin, PollFlags::IN),
            PollFd::new(&stdout, PollFlags::empty()),
        ];
        match poll(&mut fds, Some(&timeout)) {
            Ok(0) => return Ok(true),
            Ok(_) => {}
            Err(Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
        }
        let [input, output] = fds.map(|fd| fd.revents());
        if !output.is_empty() || (!input.is_empty() && input_closed(stdin.as_fd())?) {
            return Ok(false);
        }
    }
}

/// Reads and ignores waiting input. Returns whether the input has ended.
fn input_closed(stdin: impl AsFd) -> io::Result<bool> {
    match rustix::io::read(stdin, &mut [0_u8; 1024]) {
        Ok(length) => Ok(length == 0),
        Err(Errno::INTR | Errno::AGAIN) => Ok(false),
        // A terminal that was closed, or a connection that was reset.
        Err(Errno::IO | Errno::CONNRESET) => Ok(true),
        Err(error) => Err(error.into()),
    }
}

/// An error and all its causes, on one line.
fn describe(error: &dyn std::error::Error) -> String {
    std::iter::successors(Some(error), |error| error.source())
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(": ")
}
