//! Desktop notifications, through the standard `notify-send` program.

use std::{
    process::{Command, Stdio},
    thread,
};

/// Shows a notification. Without `notify-send` or a desktop, nothing happens; everything that is
/// notified is also logged.
pub(crate) fn send(text: &str) {
    let child = Command::new("notify-send")
        .args(["--app-name=autoport", "--", "autoport", text])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(mut child) = child {
        // Waiting in a thread keeps a slow notification service from delaying the client.
        thread::spawn(move || child.wait());
    }
}
