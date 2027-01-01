//! The settings file, `~/.config/autoport/config.toml`.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs, io,
    num::NonZeroU16,
    ops::RangeInclusive,
    path::{Path, PathBuf},
};

use autoport_proto::ServerPort;
use serde::Deserialize;
use thiserror::Error;

/// A TCP port on this computer. Never below 1024, because those ports need root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct LocalPort(NonZeroU16);

impl LocalPort {
    pub(crate) fn new(port: u16) -> Option<Self> {
        NonZeroU16::new(port)
            .filter(|port| port.get() >= 1024)
            .map(Self)
    }

    pub(crate) fn get(self) -> u16 {
        self.0.get()
    }
}

impl fmt::Display for LocalPort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// The name of the server, as used in `ssh <name>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Host(String);

impl Host {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    fn parse(name: String) -> Result<Self, InvalidConfig> {
        // A leading dash would be read by ssh as an option.
        let valid = !name.is_empty()
            && !name.starts_with('-')
            && !name.contains(|c: char| c.is_whitespace() || c.is_control());
        if !valid {
            return Err(InvalidConfig::Host(name));
        }
        Ok(Self(name))
    }
}

/// The path of the agent on the server, absolute or relative to the home folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentPath(String);

impl AgentPath {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    /// The shell on the server reads this path, so only characters without a meaning are allowed.
    pub(crate) fn parse(path: String) -> Result<Self, InvalidConfig> {
        let allowed = |c: char| c.is_ascii_alphanumeric() || "/._+-".contains(c);
        if path.is_empty() || path.starts_with('-') || !path.chars().all(allowed) {
            return Err(InvalidConfig::AgentPath(path));
        }
        Ok(Self(path))
    }
}

/// Which ports to forward, and where to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rules {
    range: RangeInclusive<ServerPort>,
    skip: BTreeSet<ServerPort>,
    fixed: BTreeMap<ServerPort, LocalPort>,
}

impl Rules {
    pub(crate) fn wants(&self, port: ServerPort) -> bool {
        self.fixed.contains_key(&port) || (self.range.contains(&port) && !self.skip.contains(&port))
    }

    /// The local port that the owner chose for a server port.
    pub(crate) fn fixed(&self, port: ServerPort) -> Option<LocalPort> {
        self.fixed.get(&port).copied()
    }

    /// Whether a local port is set aside for a fixed port.
    pub(crate) fn is_reserved(&self, port: LocalPort) -> bool {
        self.fixed.values().any(|fixed| *fixed == port)
    }
}

/// All settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Config {
    pub(crate) host: Host,
    pub(crate) agent: AgentPath,
    pub(crate) rules: Rules,
}

/// The settings as written in the file, before they are checked.
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct RawConfig {
    pub(crate) host: Option<String>,
    pub(crate) agent: String,
    pub(crate) ports: String,
    pub(crate) skip: Vec<u16>,
    pub(crate) map: BTreeMap<String, u16>,
}

impl Default for RawConfig {
    fn default() -> Self {
        Self {
            host: None,
            agent: ".local/bin/autoport-agent".to_owned(),
            ports: "1024-32767".to_owned(),
            skip: Vec::new(),
            map: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Error)]
pub(crate) enum ConfigError {
    #[error(
        "no server is set. Write the name you use with ssh into {path}, for example: \
         host = \"my-server\""
    )]
    NoHost { path: PathBuf },
    #[error("could not read the settings file {path}")]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("the settings file {path} is not valid. Correct it and start again")]
    Syntax {
        path: PathBuf,
        #[source]
        source: Box<toml::de::Error>,
    },
    #[error("the settings file {path} is not valid. Correct it and start again")]
    Invalid {
        path: PathBuf,
        #[source]
        source: InvalidConfig,
    },
}

#[derive(Debug, PartialEq, Eq, Error)]
pub(crate) enum InvalidConfig {
    #[error("host is missing")]
    NoHost,
    #[error("host {0:?} is not a name that ssh accepts")]
    Host(String),
    #[error(
        "agent {0:?} is not a plain path. Use letters, digits and / . _ + - only, and start at / \
         or in the home folder"
    )]
    AgentPath(String),
    #[error("ports {0:?} is not a range such as \"1024-32767\"")]
    Range(String),
    #[error("{0} is not a port number from 1 to 65535")]
    ServerPort(String),
    #[error("local port {0} cannot be used. Choose one from 1024 to 65535")]
    LocalPort(u16),
    #[error("local port {0} is used for two server ports in [map]")]
    DuplicateLocalPort(LocalPort),
    #[error("port {0} is in both skip and [map]")]
    SkippedAndMapped(ServerPort),
}

impl Config {
    /// Reads the settings. Only `host` is required.
    pub(crate) fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
            Err(source) => {
                return Err(ConfigError::Read {
                    path: path.to_owned(),
                    source,
                });
            }
        };
        let raw: RawConfig = toml::from_str(&text).map_err(|source| ConfigError::Syntax {
            path: path.to_owned(),
            source: Box::new(source),
        })?;
        let path = path.to_owned();
        raw.try_into().map_err(|source| match source {
            InvalidConfig::NoHost => ConfigError::NoHost { path },
            source => ConfigError::Invalid { path, source },
        })
    }
}

impl TryFrom<RawConfig> for Config {
    type Error = InvalidConfig;

    fn try_from(raw: RawConfig) -> Result<Self, Self::Error> {
        let range = parse_range(&raw.ports).ok_or(InvalidConfig::Range(raw.ports))?;
        let skip = raw
            .skip
            .into_iter()
            .map(|port| ServerPort::new(port).ok_or(InvalidConfig::ServerPort(port.to_string())))
            .collect::<Result<BTreeSet<_>, _>>()?;

        let mut fixed = BTreeMap::new();
        for (server, local) in raw.map {
            let server = server
                .parse()
                .map_err(|_| InvalidConfig::ServerPort(server))?;
            let local = LocalPort::new(local).ok_or(InvalidConfig::LocalPort(local))?;
            if skip.contains(&server) {
                return Err(InvalidConfig::SkippedAndMapped(server));
            }
            if fixed.values().any(|other| *other == local) {
                return Err(InvalidConfig::DuplicateLocalPort(local));
            }
            fixed.insert(server, local);
        }
        Ok(Self {
            host: Host::parse(raw.host.ok_or(InvalidConfig::NoHost)?)?,
            agent: AgentPath::parse(raw.agent)?,
            rules: Rules { range, skip, fixed },
        })
    }
}

fn parse_range(text: &str) -> Option<RangeInclusive<ServerPort>> {
    let (first, last) = text.split_once('-')?;
    let range = first.trim().parse().ok()?..=last.trim().parse().ok()?;
    (!range.is_empty()).then_some(range)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Config, InvalidConfig> {
        toml::from_str::<RawConfig>(text).unwrap().try_into()
    }

    fn server(port: u16) -> ServerPort {
        ServerPort::new(port).unwrap()
    }

    #[test]
    fn only_the_host_is_required() {
        let config = parse("host = 'box'").unwrap();
        let wanted = [1023, 1024, 32767, 32768].map(|port| config.rules.wants(server(port)));
        assert_eq!(wanted, [false, true, true, false]);

        let error = Config::load(Path::new("/nonexistent/config.toml")).unwrap_err();
        assert!(matches!(error, ConfigError::NoHost { .. }));
    }

    #[test]
    fn reads_every_setting() {
        let config = parse(
            "host = 'box'\nagent = '/opt/agent'\nports = '3000 - 4000'\nskip = [3306]\n[map]\n3000 = 5000\n80 = 8080\n",
        )
        .unwrap();
        assert_eq!(config.host.as_str(), "box");
        assert_eq!(config.agent.as_str(), "/opt/agent");
        let wanted = [3306, 3307, 80, 81].map(|port| config.rules.wants(server(port)));
        assert_eq!(wanted, [false, true, true, false]);
        assert_eq!(config.rules.fixed(server(3000)), LocalPort::new(5000));
        assert!(config.rules.is_reserved(LocalPort::new(8080).unwrap()));
    }

    #[test]
    fn rejects_bad_values() {
        use InvalidConfig as E;
        let cases = [
            ("host = ''", E::Host(String::new())),
            (
                "host = '-oProxyCommand=x'",
                E::Host("-oProxyCommand=x".into()),
            ),
            ("host = 'a b'", E::Host("a b".into())),
            ("agent = 'x; reboot'", E::AgentPath("x; reboot".into())),
            ("agent = '~/agent'", E::AgentPath("~/agent".into())),
            ("ports = '3000'", E::Range("3000".into())),
            ("ports = '4000-3000'", E::Range("4000-3000".into())),
            ("ports = '0-3000'", E::Range("0-3000".into())),
            ("skip = [0]", E::ServerPort("0".into())),
            ("map = { web = 3000 }", E::ServerPort("web".into())),
            ("map = { 3000 = 80 }", E::LocalPort(80)),
            (
                "map = { 3000 = 5000, 3001 = 5000 }",
                E::DuplicateLocalPort(LocalPort::new(5000).unwrap()),
            ),
            (
                "skip = [3000]\nmap = { 3000 = 5000 }",
                E::SkippedAndMapped(server(3000)),
            ),
        ];
        for (text, error) in cases {
            let host = if text.starts_with("host") {
                ""
            } else {
                "host = 'box'\n"
            };
            assert_eq!(parse(&format!("{host}{text}")), Err(error), "{text}");
        }
    }

    #[test]
    fn rejects_unknown_settings() {
        assert!(toml::from_str::<RawConfig>("hosts = 'box'").is_err());
    }
}
