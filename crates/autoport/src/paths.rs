//! Where autoport keeps its files.

use std::{
    env,
    fs::DirBuilder,
    io,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

use thiserror::Error;

#[derive(Debug, Error)]
#[error("{0} is not set. Run autoport from a normal login session")]
pub(crate) struct MissingVariable(&'static str);

#[derive(Debug)]
pub(crate) struct Paths {
    home: PathBuf,
    config: PathBuf,
    runtime: PathBuf,
}

impl Paths {
    pub(crate) fn from_environment() -> Result<Self, MissingVariable> {
        let home = directory("HOME").ok_or(MissingVariable("HOME"))?;
        let runtime = directory("XDG_RUNTIME_DIR").ok_or(MissingVariable("XDG_RUNTIME_DIR"))?;
        Ok(Self {
            config: directory("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config")),
            runtime: runtime.join("autoport"),
            home,
        })
    }

    #[cfg(test)]
    pub(crate) fn in_folder(folder: &Path) -> Self {
        Self {
            home: folder.to_owned(),
            config: folder.join("config"),
            runtime: folder.join("run"),
        }
    }

    pub(crate) fn config_file(&self) -> PathBuf {
        self.config.join("autoport/config.toml")
    }

    pub(crate) fn service_file(&self) -> PathBuf {
        self.config.join("systemd/user/autoport.service")
    }

    pub(crate) fn installed_program(&self) -> PathBuf {
        self.home.join(".local/bin/autoport")
    }

    /// Held for as long as the client runs.
    pub(crate) fn lock_file(&self) -> PathBuf {
        self.runtime.join("lock")
    }

    pub(crate) fn status_file(&self) -> PathBuf {
        self.runtime.join("status.json")
    }

    /// The socket through which the live SSH connection is controlled.
    pub(crate) fn control_socket(&self) -> PathBuf {
        self.runtime.join("ssh")
    }

    /// Creates the runtime folder, private to the user.
    pub(crate) fn create_runtime(&self) -> io::Result<()> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.runtime)
    }
}

/// Like the XDG specification, ignores paths that are not absolute.
fn directory(variable: &str) -> Option<PathBuf> {
    env::var_os(variable)
        .map(PathBuf::from)
        .filter(|path| Path::is_absolute(path))
}
