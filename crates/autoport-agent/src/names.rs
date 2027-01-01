//! Finds the names of the programs that own sockets, through `/proc`.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use autoport_proto::ProgramName;

/// Looks up the programs that hold these sockets. Sockets without a known program are left out.
///
/// This reads the open files of every process of the user, so call it only when needed.
pub(crate) fn find(inodes: &BTreeSet<u32>) -> BTreeMap<u32, ProgramName> {
    let mut names = BTreeMap::new();
    let Ok(processes) = fs::read_dir("/proc") else {
        return names;
    };
    for process in processes.flatten() {
        if names.len() == inodes.len() {
            break;
        }
        let is_process = process
            .file_name()
            .as_encoded_bytes()
            .iter()
            .all(u8::is_ascii_digit);
        // Processes of other users cannot be read, and any process can end at any moment.
        if is_process && let Ok(files) = fs::read_dir(process.path().join("fd")) {
            for inode in files
                .flatten()
                .filter_map(|file| socket_inode(&file.path()))
            {
                if inodes.contains(&inode)
                    && !names.contains_key(&inode)
                    && let Some(name) = program_name(&process.path())
                {
                    names.insert(inode, name);
                }
            }
        }
    }
    names
}

/// Links to sockets look like `socket:[12345]`.
fn socket_inode(link: &Path) -> Option<u32> {
    let target = fs::read_link(link).ok()?;
    target
        .to_str()?
        .strip_prefix("socket:[")?
        .strip_suffix(']')?
        .parse()
        .ok()
}

/// Prefers the command the program was started as, because the process name can be a thread name:
/// for Node.js it is `node-MainThread`.
fn program_name(process: &Path) -> Option<ProgramName> {
    let command_line = fs::read(process.join("cmdline")).unwrap_or_default();
    command_name(&command_line).or_else(|| {
        let name = fs::read_to_string(process.join("comm")).ok()?;
        ProgramName::sanitize(name.trim_end())
    })
}

/// Takes the name from the first argument: `/usr/bin/node` is `node`. Some programs replace it with
/// a title such as `nginx: master process`, of which only the first word is kept.
fn command_name(command_line: &[u8]) -> Option<ProgramName> {
    let command = command_line.split(|&byte| byte == 0).next()?;
    let command = String::from_utf8_lossy(command);
    let first_word = command.split([' ', ':']).next()?;
    ProgramName::sanitize(first_word.rsplit('/').next()?)
}

#[cfg(test)]
mod tests {
    use std::{net::TcpListener, os::fd::AsRawFd};

    use super::*;

    #[test]
    fn names_the_program_that_owns_a_socket() {
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = format!("/proc/self/fd/{}", socket.as_raw_fd());
        let inode = socket_inode(Path::new(&link)).unwrap();

        let names = find(&BTreeSet::from([inode]));
        assert!(names[&inode].as_str().starts_with("autoport_agent"));
    }

    #[test]
    fn takes_the_name_from_the_command_line() {
        let cases: [(&[u8], Option<&str>); 6] = [
            (b"/usr/bin/node\0server.js\0", Some("node")),
            (b"python3.12\0-m\0http.server\0", Some("python3.12")),
            (b"nginx: master process /usr/sbin/nginx\0", Some("nginx")),
            (b"next-server (v15.1.0)\0\0\0", Some("next-server")),
            (b"\0", None),
            (b"", None),
        ];
        for (command_line, expected) in cases {
            let name = command_name(command_line);
            assert_eq!(name.as_ref().map(ProgramName::as_str), expected);
        }
    }

    #[test]
    fn unknown_sockets_have_no_name() {
        assert!(find(&BTreeSet::from([0])).is_empty());
    }
}
