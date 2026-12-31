//! The settings file, checked strictly.

use browser_transport::{Origins, WebSocket, frame::is_server_name, is_origin};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Settings that were checked.
#[derive(Clone, Debug)]
pub struct Settings {
    pub listen: Vec<SocketAddr>,
    pub certificate: Option<CertificateFiles>,
    pub servers: BTreeMap<String, SocketAddr>,
    pub origins: Origins,
    pub websocket: WebSocket,
    pub large_packets: bool,
    pub largest_packet: u16,
    pub metrics: Option<SocketAddr>,
    pub announce: Option<SocketAddr>,
    pub log_addresses: bool,
    pub limits: Limits,
}

#[derive(Clone, Debug)]
pub struct CertificateFiles {
    pub chain: PathBuf,
    pub key: PathBuf,
    pub reload: Duration,
}

/// The limits of the gateway.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub sessions: usize,
    pub sessions_per_address: usize,
    pub new_sessions_per_second: u32,
    pub new_sessions_per_address_per_minute: u32,
    pub packets_per_second: u32,
    pub bytes_per_second: u32,
    pub idle: Duration,
    pub handshake: Duration,
    pub silence: Duration,
    pub server_gone: Duration,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    listen: OneOrMany,
    #[serde(default)]
    origins: Option<Vec<String>>,
    #[serde(default = "yes")]
    websocket: bool,
    #[serde(default = "yes")]
    large_packets: bool,
    #[serde(default = "largest_packet")]
    largest_packet: u16,
    #[serde(default)]
    metrics: Option<String>,
    #[serde(default)]
    announce: Option<String>,
    #[serde(default)]
    log_addresses: bool,
    certificate: FileCertificate,
    servers: BTreeMap<String, String>,
    #[serde(default)]
    limits: FileLimits,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileCertificate {
    chain: PathBuf,
    key: PathBuf,
    #[serde(default = "reload_seconds")]
    reload_seconds: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FileLimits {
    sessions: u32,
    sessions_per_address: u32,
    new_sessions_per_second: u32,
    new_sessions_per_address_per_minute: u32,
    packets_per_second: u32,
    bytes_per_second: u32,
    idle_seconds: u64,
    handshake_seconds: u64,
    silence_seconds: u64,
    server_gone_seconds: u64,
}

fn yes() -> bool {
    true
}

fn largest_packet() -> u16 {
    1400
}

fn reload_seconds() -> u64 {
    60
}

impl Default for FileLimits {
    fn default() -> Self {
        Self {
            sessions: 500,
            sessions_per_address: 8,
            new_sessions_per_second: 20,
            new_sessions_per_address_per_minute: 30,
            packets_per_second: 300,
            bytes_per_second: 128 * 1024,
            idle_seconds: 120,
            handshake_seconds: 5,
            silence_seconds: 30,
            server_gone_seconds: 10,
        }
    }
}

impl FileLimits {
    fn check(&self) -> Result<Limits, String> {
        let within = |name: &str, value: u64, least: u64, most: u64| {
            if (least..=most).contains(&value) {
                Ok(value)
            } else {
                Err(format!(
                    "limits.{name} is {value}, but must be from {least} to {most}"
                ))
            }
        };
        let count = |name: &str, value: u32, most: u32| {
            within(name, value.into(), 1, most.into()).map(|_| value)
        };
        let seconds = |name: &str, value: u64, most: u64| {
            within(name, value, 1, most).map(Duration::from_secs)
        };
        let per_minute = "new_sessions_per_address_per_minute";
        Ok(Limits {
            sessions: count("sessions", self.sessions, 50_000)? as usize,
            sessions_per_address: count("sessions_per_address", self.sessions_per_address, 50_000)?
                as usize,
            new_sessions_per_second: count(
                "new_sessions_per_second",
                self.new_sessions_per_second,
                10_000,
            )?,
            new_sessions_per_address_per_minute: count(
                per_minute,
                self.new_sessions_per_address_per_minute,
                600_000,
            )?,
            packets_per_second: count("packets_per_second", self.packets_per_second, 100_000)?,
            bytes_per_second: within(
                "bytes_per_second",
                self.bytes_per_second.into(),
                70_000,
                1 << 30,
            )
            .map(|_| self.bytes_per_second)?,
            idle: seconds("idle_seconds", self.idle_seconds, 86_400)?,
            handshake: seconds("handshake_seconds", self.handshake_seconds, 60)?,
            silence: seconds("silence_seconds", self.silence_seconds, 600)?,
            server_gone: seconds("server_gone_seconds", self.server_gone_seconds, 3_600)?,
        })
    }
}

impl Default for Limits {
    fn default() -> Self {
        FileLimits::default()
            .check()
            .expect("the defaults are within their own limits")
    }
}

impl Settings {
    /// Reads and checks a file. Paths in it are relative to the file.
    pub fn read(file: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(file)
            .map_err(|error| format!("cannot read {}: {error}", file.display()))?;
        let folder = file.parent().unwrap_or(Path::new(""));
        Self::parse(&text, folder).map_err(|error| format!("{}: {error}", file.display()))
    }

    fn parse(text: &str, folder: &Path) -> Result<Self, String> {
        let file: File = toml::from_str(text).map_err(|error| error.to_string())?;
        let listen = match file.listen {
            OneOrMany::One(one) => vec![one],
            OneOrMany::Many(many) => many,
        };
        if listen.is_empty() {
            return Err("listen has no address".into());
        }
        let listen = listen
            .iter()
            .map(|text| address("listen", text))
            .collect::<Result<Vec<_>, _>>()?;
        if file.servers.is_empty() {
            return Err("servers is empty, so nobody could play anywhere".into());
        }
        let mut servers = BTreeMap::new();
        for (name, text) in file.servers {
            if !is_server_name(&name) {
                return Err(format!(
                    "servers.{name}: a name has 1 to 64 characters from a-z, 0-9, - and _"
                ));
            }
            let to = server_address(&text).map_err(|error| format!("servers.{name}: {error}"))?;
            if listen.iter().any(|at| is_same(*at, to)) {
                return Err(format!("servers.{name} is the gateway itself"));
            }
            servers.insert(name, to);
        }
        if !(1..=65_507).contains(&file.largest_packet) {
            return Err("largest_packet must be from 1 to 65507".into());
        }
        let near = |name: &str, text: Option<String>| match text {
            None => Ok(None),
            Some(text) => {
                let address = address(name, &text)?;
                if address.ip().is_loopback() {
                    Ok(Some(address))
                } else {
                    Err(format!(
                        "{name} is {address}, but must be a loopback address such as 127.0.0.1"
                    ))
                }
            }
        };
        let metrics = near("metrics", file.metrics)?;
        let announce = near("announce", file.announce)?;
        if announce.is_some_and(|address| address.port() == 0) {
            return Err("announce needs a port".into());
        }
        Ok(Self {
            listen,
            certificate: Some(CertificateFiles {
                chain: folder.join(file.certificate.chain),
                key: folder.join(file.certificate.key),
                reload: Duration::from_secs(file.certificate.reload_seconds.clamp(1, 86_400)),
            }),
            servers,
            origins: origins(file.origins)?,
            websocket: if file.websocket {
                WebSocket::Secure
            } else {
                WebSocket::Off
            },
            large_packets: file.large_packets,
            largest_packet: file.largest_packet,
            metrics,
            announce,
            log_addresses: file.log_addresses,
            limits: file.limits.check()?,
        })
    }
}

fn origins(list: Option<Vec<String>>) -> Result<Origins, String> {
    let Some(list) = list else {
        return Ok(Origins::SameHost);
    };
    if list.iter().any(|one| one == "*") {
        if list.len() > 1 {
            return Err("origins has \"*\" and others beside it, which would mean nothing".into());
        }
        return Ok(Origins::Any);
    }
    if list.is_empty() {
        return Err("origins is empty. Leave it out to allow the same host".into());
    }
    match list.iter().find(|one| !is_origin(one)) {
        Some(wrong) if wrong.contains('*') => Err(format!(
            "origins: {wrong:?} has a \"*\" inside, which matches nothing. Write every \
             origin out, or \"*\" alone for every page"
        )),
        Some(wrong) if !wrong.is_ascii() => Err(format!(
            "origins: {wrong:?} has letters that browsers write differently. Copy \
             location.origin from the page, where the name begins with \"xn--\""
        )),
        Some(wrong) => Err(format!(
            "origins: {wrong:?} is not an origin as browsers write it, like \
             \"https://play.example.com\": lower case, no path, no usual port"
        )),
        None => Ok(Origins::Only(list)),
    }
}

/// Whether what is sent to `to` arrives at the gateway's own `listen`.
fn is_same(listen: SocketAddr, to: SocketAddr) -> bool {
    let (at, ip) = (listen.ip().to_canonical(), to.ip().to_canonical());
    if listen.port() != to.port() {
        return false;
    }
    // Every address of this computer. Only the system knows which those are, and
    // it lets nobody bind one that is not.
    let all = at.is_unspecified() && at.is_ipv4() == ip.is_ipv4();
    at == ip || (all && (ip.is_loopback() || std::net::UdpSocket::bind((ip, 0)).is_ok()))
}

fn address(name: &str, text: &str) -> Result<SocketAddr, String> {
    text.parse()
        .map_err(|_| format!("{name}: {text:?} is not an address like 127.0.0.1:5000"))
}

/// Reads the address of a game server. Names are not allowed, so that nobody's
/// DNS decides where players are sent.
pub fn server_address(text: &str) -> Result<SocketAddr, String> {
    let address = address("the server", text)?;
    let ip = address.ip().to_canonical();
    let broadcast = matches!(ip, std::net::IpAddr::V4(v4) if v4.is_broadcast());
    if address.port() == 0 || ip.is_unspecified() || ip.is_multicast() || broadcast {
        return Err(format!("{address} is not the address of one server"));
    }
    Ok(address)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: &str = r#"
        listen = "127.0.0.1:4433"
        [certificate]
        chain = "a.pem"
        key = "b.pem"
        [servers]
        zone = "127.0.0.1:5000"
    "#;

    fn parse(text: &str) -> Result<Settings, String> {
        Settings::parse(text, Path::new("folder"))
    }

    #[test]
    fn g1_the_smallest_file_gives_safe_defaults() {
        let settings = parse(SMALL).unwrap();
        assert_eq!(settings.origins, Origins::SameHost);
        assert_eq!(settings.websocket, WebSocket::Secure);
        assert!(settings.metrics.is_none() && settings.announce.is_none());
        assert!(!settings.log_addresses);
        let certificate = settings.certificate.unwrap();
        assert_eq!(certificate.chain, Path::new("folder").join("a.pem"));
    }

    #[test]
    fn g1_mistakes_are_refused_and_named() {
        let top = |line: &str| format!("{line}\n{SMALL}");
        let limit = |line: &str| format!("{SMALL}\n[limits]\n{line}");
        let server = |line: &str| format!("{SMALL}\n{line}");
        for (text, part) in [
            (top("colour = 1"), "colour"),
            (top("listen = \"127.0.0.1:1\""), "listen"),
            (top("origins = []"), "origins is empty"),
            (top("origins = [\"*\", \"https://a.example\"]"), "\"*\""),
            (
                top("origins = [\"https://*.example.com\"]"),
                "matches nothing",
            ),
            (top("origins = [\"https://b\u{fc}cher.example\"]"), "xn--"),
            (top("origins = [\"play.example.com\"]"), "not an origin"),
            (top("origins = [\"https://a.example/\"]"), "not an origin"),
            (top("origins = [\"https://A.example\"]"), "not an origin"),
            (
                top("origins = [\"https://a.example:443\"]"),
                "not an origin",
            ),
            (top("metrics = \"0.0.0.0:9100\""), "loopback"),
            (top("announce = \"192.0.2.1:9\""), "loopback"),
            (top("announce = \"127.0.0.1:0\""), "port"),
            (top("largest_packet = 0"), "largest_packet"),
            (limit("sessions = 0"), "limits.sessions is 0"),
            (limit("sesions = 10"), "sesions"),
            (limit("idle_seconds = -1"), "idle_seconds"),
            (limit("bytes_per_second = 100"), "bytes_per_second"),
            (server("Zone = \"127.0.0.1:5000\""), "servers.Zone"),
            (server("a = \"example.com:5000\""), "servers.a"),
            (server("a = \"0.0.0.0:5000\""), "servers.a"),
            (server("a = \"127.0.0.1:0\""), "servers.a"),
            (server("a = \"224.0.0.1:9\""), "servers.a"),
            (server("a = \"127.0.0.1:4433\""), "gateway itself"),
        ] {
            let error = parse(&text).unwrap_err();
            assert!(error.contains(part), "{part:?} is not in {error:?}");
        }
    }

    /// Whoever connected there would reach the gateway, not a game.
    #[test]
    fn g1_a_server_that_is_the_gateway_itself_is_found_by_every_address() {
        let with = |listen: &str, server: &str| {
            let text = SMALL.replace("127.0.0.1:4433", listen);
            parse(&text.replace("127.0.0.1:5000", server))
        };
        for (listen, server) in [
            ("0.0.0.0:8443", "127.0.0.1:8443"),
            ("0.0.0.0:8443", "127.0.0.9:8443"),
            ("0.0.0.0:8443", "[::ffff:127.0.0.1]:8443"),
            ("[::]:8443", "[::1]:8443"),
        ] {
            let error = with(listen, server).unwrap_err();
            assert!(
                error.contains("gateway itself"),
                "{listen} {server}: {error}"
            );
        }
        for (listen, server) in [
            ("0.0.0.0:8443", "127.0.0.1:5000"),
            // The other family has its own ports.
            ("0.0.0.0:8443", "[::1]:8443"),
            // Another computer (RFC 5737).
            ("0.0.0.0:8443", "192.0.2.1:8443"),
        ] {
            assert!(with(listen, server).is_ok(), "{listen} {server}");
        }
    }

    #[test]
    fn g7_everybody_has_to_be_written_out() {
        let any = parse(&format!("origins = [\"*\"]\n{SMALL}")).unwrap();
        assert_eq!(any.origins, Origins::Any);
    }
}
