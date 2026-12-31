//! Tells the game server who is behind a socket. Off unless the operator asks.

use std::net::SocketAddr;

pub struct Announcer {
    socket: std::net::UdpSocket,
    to: SocketAddr,
}

/// One session as the listener of announcements sees it.
pub struct Who<'a> {
    pub name: &'a str,
    pub socket: SocketAddr,
    pub player: SocketAddr,
    /// What the page put behind the `?` of the address. Visible ASCII.
    pub query: Option<&'a str>,
}

impl Announcer {
    pub fn new(to: SocketAddr) -> Result<Self, String> {
        let from = SocketAddr::new(to.ip(), 0);
        let socket = std::net::UdpSocket::bind(from)
            .and_then(|socket| socket.set_nonblocking(true).map(|()| socket))
            .map_err(|error| format!("announce: {error}"))?;
        Ok(Self { socket, to })
    }

    pub fn open(&self, who: &Who<'_>) {
        self.say("open", who, who.query);
    }

    pub fn close(&self, who: &Who<'_>) {
        self.say("close", who, None);
    }

    fn say(&self, what: &str, who: &Who<'_>, query: Option<&str>) {
        let player = SocketAddr::new(who.player.ip().to_canonical(), who.player.port());
        let mut line = format!("bt1 {what} {} {} {player}", who.name, who.socket);
        if let Some(query) = query {
            line.push(' ');
            line.push_str(query);
        }
        // Nobody listening is no reason to stop a game. It is said again anyway.
        let _ = self.socket.send_to(line.as_bytes(), self.to);
    }
}
