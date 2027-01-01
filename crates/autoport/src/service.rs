//! Running in the background, as a systemd service of the user.

use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
};

use thiserror::Error;

use crate::paths::Paths;

const UNIT: &str = include_str!("autoport.service");
const UNIT_NAME: &str = "autoport.service";

#[derive(Debug, Error)]
pub(crate) enum ServiceError {
    #[error("could not write {path}")]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("could not remove {path}")]
    Remove {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("could not find the running program")]
    CurrentProgram(#[source] io::Error),
    #[error("could not run systemctl. Background mode needs systemd")]
    Systemctl(#[source] io::Error),
    #[error("\"systemctl --user {0}\" failed. Its message is above")]
    SystemctlFailed(String),
}

/// Copies this program to a fixed place and starts it as a service.
///
/// Running it again updates an existing installation.
pub(crate) fn install(paths: &Paths) -> Result<(), ServiceError> {
    let program = env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(ServiceError::CurrentProgram)?;
    let installed = paths.installed_program();
    if fs::canonicalize(&installed).ok().as_ref() != Some(&program) {
        replace(&installed, |new| fs::copy(&program, new).map(drop))?;
    }
    replace(&paths.service_file(), |new| fs::write(new, UNIT))?;

    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", UNIT_NAME])?;
    systemctl(&["restart", UNIT_NAME])
}

/// Stops the service and removes what [`install`] added.
pub(crate) fn uninstall(paths: &Paths) -> Result<(), ServiceError> {
    if paths.service_file().exists() {
        systemctl(&["disable", "--now", UNIT_NAME])?;
        remove(&paths.service_file())?;
        systemctl(&["daemon-reload"])?;
    }
    remove(&paths.installed_program())
}

/// Writes a new file next to the old one and then swaps them. A running program cannot be
/// overwritten, but it can be replaced.
fn replace(path: &Path, write: impl FnOnce(&Path) -> io::Result<()>) -> Result<(), ServiceError> {
    let new = path.with_extension("new");
    path.parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| write(&new))
        .and_then(|()| fs::rename(&new, path))
        .map_err(|source| ServiceError::Write {
            path: path.to_owned(),
            source,
        })
}

fn remove(path: &Path) -> Result<(), ServiceError> {
    match fs::remove_file(path) {
        Err(source) if source.kind() != io::ErrorKind::NotFound => Err(ServiceError::Remove {
            path: path.to_owned(),
            source,
        }),
        _ => Ok(()),
    }
}

fn systemctl(arguments: &[&str]) -> Result<(), ServiceError> {
    let status = Command::new("systemctl")
        .arg("--user")
        .args(arguments)
        .status()
        .map_err(ServiceError::Systemctl)?;
    if status.success() {
        Ok(())
    } else {
        Err(ServiceError::SystemctlFailed(arguments.join(" ")))
    }
}
