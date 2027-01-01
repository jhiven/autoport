//! What the running client tells `autoport list`, through a small file.

use std::{
    fmt,
    fs::{self, File, TryLockError},
    io,
    path::PathBuf,
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{paths::Paths, planner::Assigned};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Status {
    pub(crate) connection: Connection,
    pub(crate) ports: Vec<Port>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Connection {
    Connecting,
    Connected,
    /// With the reason.
    Lost(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Port {
    pub(crate) server: u16,
    pub(crate) local: u16,
    pub(crate) program: Option<String>,
}

impl Port {
    pub(crate) fn url(&self) -> String {
        format!("http://localhost:{}", self.local)
    }

    /// The address as a link that terminals and tmux recognise (OSC 8).
    pub(crate) fn link(&self) -> String {
        let url = self.url();
        format!("\x1b]8;;{url}\x1b\\{url}\x1b]8;;\x1b\\")
    }
}

#[derive(Debug, Error)]
#[error("could not use {path}")]
pub(crate) struct StatusError {
    path: PathBuf,
    #[source]
    source: io::Error,
}

impl From<&Assigned> for Port {
    fn from(assigned: &Assigned) -> Self {
        Self {
            server: assigned.forward.server.get(),
            local: assigned.forward.local.get(),
            program: assigned.program.as_ref().map(ToString::to_string),
        }
    }
}

impl fmt::Display for Port {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // `{:#}` asks for a link.
        if f.alternate() {
            f.write_str(&self.link())?;
        } else {
            f.write_str(&self.url())?;
        }
        if self.local != self.server {
            write!(f, " (server port {})", self.server)?;
        }
        match &self.program {
            Some(program) => write!(f, " {program}"),
            None => Ok(()),
        }
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.connection {
            Connection::Connecting => writeln!(f, "Connecting...")?,
            Connection::Connected => writeln!(f, "Connected.")?,
            Connection::Lost(reason) => writeln!(f, "Not connected: {reason}")?,
        }
        if self.ports.is_empty() {
            return match self.connection {
                Connection::Connected => writeln!(f, "No ports are open on the server."),
                Connection::Connecting | Connection::Lost(_) => Ok(()),
            };
        }
        writeln!(f, "{:<8} {:<20} ADDRESS", "PORT", "PROGRAM")?;
        for port in &self.ports {
            let program = port.program.as_deref().unwrap_or("-");
            // `{:#}` asks for links.
            let address = if f.alternate() {
                port.link()
            } else {
                port.url()
            };
            writeln!(f, "{:<8} {program:<20} {address}", port.server)?;
        }
        Ok(())
    }
}

/// Writes the status, so that a reader never sees half a file.
pub(crate) fn write(paths: &Paths, status: &Status) -> io::Result<()> {
    let path = paths.status_file();
    let temporary = path.with_extension("new");
    fs::write(&temporary, serde_json::to_vec(status)?)?;
    fs::rename(temporary, path)
}

/// Removes what an earlier client left behind, so that it is not taken for current.
pub(crate) fn clear(paths: &Paths) {
    // Usually there is nothing to remove.
    let _ = fs::remove_file(paths.status_file());
}

/// Reads the status of the running client, or `None` if it does not run.
pub(crate) fn read(paths: &Paths) -> Result<Option<Status>, StatusError> {
    let path = paths.lock_file();
    let lock = match File::open(&path) {
        Ok(lock) => lock,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(StatusError { path, source }),
    };
    // A shared lock, so that two readers do not take each other for the client.
    match lock.try_lock_shared() {
        Ok(()) => return Ok(None),
        Err(TryLockError::WouldBlock) => {}
        Err(TryLockError::Error(source)) => return Err(StatusError { path, source }),
    }
    let path = paths.status_file();
    match fs::read(&path).and_then(|bytes| Ok(serde_json::from_slice(&bytes)?)) {
        Ok(status) => Ok(Some(status)),
        // The client has only just started.
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Some(Status {
            connection: Connection::Connecting,
            ports: Vec::new(),
        })),
        Err(source) => Err(StatusError { path, source }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_only_written_on_request() {
        let port = Port {
            server: 8080,
            local: 18080,
            program: None,
        };
        assert_eq!(
            port.to_string(),
            "http://localhost:18080 (server port 8080)"
        );
        assert_eq!(
            format!("{port:#}"),
            "\x1b]8;;http://localhost:18080\x1b\\http://localhost:18080\x1b]8;;\x1b\\ \
             (server port 8080)"
        );
    }

    #[test]
    fn old_ports_are_not_shown_after_a_restart() {
        let folder = tempfile::TempDir::new().unwrap();
        let paths = Paths::in_folder(folder.path());
        paths.create_runtime().unwrap();
        let old = Status {
            connection: Connection::Connected,
            ports: Vec::new(),
        };
        write(&paths, &old).unwrap();
        assert_eq!(read(&paths).unwrap(), None);

        let lock = File::create(paths.lock_file()).unwrap();
        lock.try_lock().unwrap();
        assert_eq!(read(&paths).unwrap(), Some(old));
        clear(&paths);
        assert_eq!(
            read(&paths).unwrap().unwrap().to_string(),
            "Connecting...\n"
        );
    }

    #[test]
    fn shows_ports_as_a_table() {
        let status = Status {
            connection: Connection::Lost("no network".into()),
            ports: vec![
                Port {
                    server: 5173,
                    local: 5173,
                    program: Some("node".into()),
                },
                Port {
                    server: 8080,
                    local: 18080,
                    program: None,
                },
            ],
        };
        assert_eq!(
            status.to_string(),
            "Not connected: no network\n\
             PORT     PROGRAM              ADDRESS\n\
             5173     node                 http://localhost:5173\n\
             8080     -                    http://localhost:18080\n"
        );
    }
}
