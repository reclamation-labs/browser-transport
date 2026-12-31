//! Accepting browsers.

use crate::door::{Answer, Door, Farewell, Place};
use crate::frame::{Code, asks_for_other_version, name_in_path, split_query};
use crate::session::{BROKE, Closed, Session, SessionLimits, Shared, Transport};
use crate::tls::Certificate;
use crate::{http3, websocket, webtransport};
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;
use tokio::sync::{mpsc, watch};

/// How long a session has to say goodbye.
pub(crate) const CLOSE_TIME: Duration = Duration::from_secs(2);

/// Whether and how the fallback is offered, on TCP with the same port number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebSocket {
    /// Not at all.
    Off,
    /// With TLS and the same certificate, as `wss://`.
    Secure,
    /// Without encryption, as `ws://`. Only for trying things on one computer:
    /// binding it to any other address is an error.
    Plain,
}

/// How a [`Listener`] behaves.
#[derive(Clone, Debug)]
pub struct Rules {
    /// The fallback.
    pub websocket: WebSocket,
    /// The limits of each session.
    pub session: SessionLimits,
    /// From the first packet to the request, at most.
    pub handshake: Duration,
    /// Handshakes and undecided requests at once.
    pub handshakes: usize,
    /// The same for one address. An IPv6 /64 counts as one.
    pub handshakes_per_address: usize,
    /// How many handshakes of one address may lead to no session in a minute, a
    /// quarter of them at once. Above that they wait for their turn. Those that
    /// the program accepts do not count.
    pub handshakes_per_address_per_minute: u32,
    /// How many browsers at once are told why they are refused. Each keeps a
    /// connection for up to two seconds. Above that they are refused without a
    /// reason.
    pub refusals: usize,
    /// The same for one address.
    pub refusals_per_address: usize,
    /// When this many are open, an address must be proven (QUIC Retry) before
    /// anything is kept for it. The same when an address has used half of what it
    /// may, so that nobody uses it up in its name.
    pub retry_above: usize,
    /// How long nothing at all may be heard from a browser. It answers
    /// keep-alives by itself, so this finds dead connections, not quiet players.
    pub silence: Duration,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            websocket: WebSocket::Secure,
            session: SessionLimits::default(),
            handshake: Duration::from_secs(5),
            handshakes: 512,
            handshakes_per_address: 16,
            handshakes_per_address_per_minute: 1200,
            refusals: 256,
            refusals_per_address: 8,
            retry_above: 64,
            silence: Duration::from_secs(30),
        }
    }
}

/// What happened before there was a session, since the start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HandshakeCounts {
    /// Handshakes that failed or took too long.
    pub failed: u64,
    /// Turned away at once, because too many handshakes were open or waiting.
    pub busy: u64,
    /// Asked to prove their address first. The same browser then comes again.
    pub retried: u64,
    /// Requests for a path that is not one of this protocol.
    pub wrong_path: u64,
}

#[derive(Default)]
pub(crate) struct Counts {
    pub failed: AtomicU64,
    pub busy: AtomicU64,
    pub retried: AtomicU64,
    pub wrong_path: AtomicU64,
}

/// Accepts browsers on one address, over UDP and, for the fallback, TCP.
pub struct Listener {
    address: SocketAddr,
    requests: mpsc::Receiver<Request>,
    context: Arc<Context>,
    stop: watch::Sender<bool>,
    finished: mpsc::Receiver<()>,
}

/// What every task of a listener knows.
pub(crate) struct Context {
    pub rules: Rules,
    pub counts: Counts,
    pub stop: watch::Receiver<bool>,
    pub door: Door,
}

impl Context {
    /// Waits for the turn of a handshake. `None`, and counted, if there is no
    /// place for it.
    pub async fn turn(&self, answer: Answer) -> Option<Place> {
        let place = match answer {
            Answer::Come(place) => Some(place),
            Answer::Wait(turn, wait) => {
                tokio::time::sleep(wait).await;
                turn.come()
            }
            Answer::Busy | Answer::Prove => None,
        };
        if place.is_none() {
            self.counts.busy.fetch_add(1, Relaxed);
        }
        place
    }
}

impl Listener {
    /// Starts to listen. Port 0 takes a free port, the same for UDP and TCP.
    ///
    /// # Errors
    ///
    /// If the address cannot be used, or if the rules contradict themselves.
    pub fn bind(address: SocketAddr, certificate: &Certificate, rules: Rules) -> io::Result<Self> {
        check(address, &rules)?;
        let (quic, tcp) = websocket::bind_both(address, certificate, &rules)?;
        let address = quic.endpoint.local_addr()?;
        let (stop, stopping) = watch::channel(false);
        let (alive, finished) = mpsc::channel(1);
        let (found, requests) = mpsc::channel(rules.handshakes);
        let context = Arc::new(Context {
            counts: Counts::default(),
            door: Door::new(&rules),
            stop: stopping,
            rules,
        });
        let quic = accept_quic(quic, context.clone(), found.clone(), alive.clone());
        let quic = tokio::spawn(quic);
        // This task ends early if the system takes its socket away. Half a
        // listener would go unnoticed, so all of it ends then.
        let end_all = stop.clone();
        tokio::spawn(async move {
            let _ = quic.await;
            end_all.send_replace(true);
        });
        if let Some(tcp) = tcp {
            tokio::spawn(websocket::accept(tcp, context.clone(), found, alive));
        }
        Ok(Self {
            address,
            requests,
            context,
            stop,
            finished,
        })
    }

    /// The address in use.
    #[must_use]
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Waits for the next browser that asks for a session. Its path has the
    /// right form; everything else is for the program to decide. Returns `None`
    /// if the system has taken the sockets away.
    pub async fn accept(&mut self) -> Option<Request> {
        self.requests.recv().await
    }

    /// What happened before there was a session.
    #[must_use]
    pub fn handshakes(&self) -> HandshakeCounts {
        let counts = &self.context.counts;
        HandshakeCounts {
            failed: counts.failed.load(Relaxed),
            busy: counts.busy.load(Relaxed),
            retried: counts.retried.load(Relaxed),
            wrong_path: counts.wrong_path.load(Relaxed),
        }
    }

    /// Stops accepting, tells every browser with [`Code::STOPPING`] and waits
    /// until they are gone, for a few seconds at most.
    pub async fn stop(mut self) {
        self.stop.send_replace(true);
        self.requests.close();
        while self.requests.recv().await.is_some() {}
        let _ = tokio::time::timeout(CLOSE_TIME * 2, self.finished.recv()).await;
    }
}

fn check(address: SocketAddr, rules: &Rules) -> io::Result<()> {
    let session = &rules.session;
    let wrong = if rules.websocket == WebSocket::Plain && !address.ip().is_loopback() {
        "WebSocket without TLS is for loopback addresses only"
    } else if session.largest_message > session.reliable_bytes / 2 {
        "the largest message must be at most half of the bytes for reliable data"
    } else if session.reliable_bytes > 1 << 28 {
        "the bytes for reliable data must be at most 256 MiB"
    } else if rules.handshakes == 0
        || session.incoming_messages == 0
        || rules.handshakes_per_address == 0
        || rules.handshakes_per_address_per_minute == 0
    {
        "a limit of zero would let nothing through"
    } else if rules.silence < Duration::from_secs(1) || rules.silence > Duration::from_secs(3600) {
        "the time of silence must be between a second and an hour"
    } else {
        return Ok(());
    };
    Err(io::Error::new(io::ErrorKind::InvalidInput, wrong))
}

async fn accept_quic(
    quic: websocket::Quic,
    context: Arc<Context>,
    found: mpsc::Sender<Request>,
    alive: mpsc::Sender<()>,
) {
    let mut stop = context.stop.clone();
    loop {
        let incoming = tokio::select! {
            incoming = quic.endpoint.accept() => incoming,
            _ = stop.wait_for(|stop| *stop) => break,
        };
        // The socket is gone, so nobody is left who could be told.
        let Some(incoming) = incoming else { return };
        let remote = incoming.remote_address();
        let proven = incoming.remote_address_validated();
        let answer = if context.door.is_blocked(remote.ip()) {
            Answer::Busy
        } else {
            context.door.knock(remote.ip(), proven)
        };
        match answer {
            Answer::Come(_) | Answer::Wait(..) => {}
            Answer::Prove => {
                context.counts.retried.fetch_add(1, Relaxed);
                // Fails only if the address is proven already.
                let _ = incoming.retry();
                continue;
            }
            Answer::Busy => {
                context.counts.busy.fetch_add(1, Relaxed);
                incoming.refuse();
                continue;
            }
        }
        let (context, found, alive) = (context.clone(), found.clone(), alive.clone());
        let config = quic.config.clone();
        tokio::spawn(async move {
            let Some(place) = context.turn(answer).await else {
                incoming.refuse();
                return;
            };
            let (rules, door) = (&context.rules, &context.door);
            let asking = http3::handshake(incoming, &config, rules, door, remote.ip()).await;
            let Some(asking) = asking else {
                context.counts.failed.fetch_add(1, Relaxed);
                return;
            };
            let ask = Ask::Quic(Box::new(asking));
            Request::take(ask, remote, context, alive, place, &found).await;
        });
    }
    drop(found);
    // The endpoint has to live until the last session has said goodbye.
    http3::until_gone(&quic.endpoint, CLOSE_TIME * 2).await;
    drop(alive);
}

/// A browser that asks for a session. Dropping it refuses.
pub struct Request {
    path: String,
    query: Option<String>,
    origin: Option<String>,
    host: String,
    place: Place,
    asked: Asked,
}

/// What is needed to answer a request.
struct Asked {
    remote: SocketAddr,
    ask: Ask,
    context: Arc<Context>,
    alive: mpsc::Sender<()>,
}

/// A request on its transport.
pub(crate) enum Ask {
    Quic(Box<http3::Asking>),
    Tcp(Box<websocket::Upgrade>),
}

impl Ask {
    fn transport(&self) -> Transport {
        match self {
            Self::Quic(_) => Transport::WebTransport,
            Self::Tcp(_) => Transport::WebSocket,
        }
    }
}

impl std::fmt::Debug for Request {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(out, "Request({} {})", self.transport().name(), self.path)
    }
}

impl Request {
    /// Gives a request to the program, or answers it if its path is not one of
    /// this version. Only the Close frame is the same in every version.
    pub(crate) async fn take(
        ask: Ask,
        remote: SocketAddr,
        context: Arc<Context>,
        alive: mpsc::Sender<()>,
        place: Place,
        found: &mpsc::Sender<Self>,
    ) {
        let (whole, origin, host) = match &ask {
            Ask::Quic(asking) => (asking.path(), asking.origin(), asking.host()),
            Ask::Tcp(upgrade) => (&*upgrade.path, upgrade.origin.as_deref(), &*upgrade.host),
        };
        let parts = split_query(whole);
        let (path, query) = parts.unwrap_or_default();
        let request = Self {
            path: path.to_owned(),
            query: query.map(str::to_owned),
            origin: origin.map(str::to_owned),
            host: host.to_owned(),
            place,
            asked: Asked {
                remote,
                ask,
                context,
                alive,
            },
        };
        let wrong_path = &request.asked.context.counts.wrong_path;
        if name_in_path(&request.path).is_some() {
            let _ = found.send(request).await;
        } else if asks_for_other_version(&request.path) {
            wrong_path.fetch_add(1, Relaxed);
            let text = "this server speaks bt1, so the page may be out of date";
            request.turn_away(Code::VERSION, text).await;
        } else {
            wrong_path.fetch_add(1, Relaxed);
            request.answer(false).await;
        }
    }

    /// The path without its query, such as `/bt1/zone`.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The last part of the path: which server the browser wants.
    #[must_use]
    pub fn name(&self) -> &str {
        name_in_path(&self.path).unwrap_or_default()
    }

    /// What stands behind a `?` in the address, as the page wrote it: at most
    /// [`LONGEST_QUERY`](crate::frame::LONGEST_QUERY) visible ASCII characters.
    /// The place for a token. Do not log it.
    #[must_use]
    pub fn query(&self) -> Option<&str> {
        self.query.as_deref()
    }

    /// The origin of the web page, if the client named one.
    /// See [`Origins`](crate::Origins) for what it proves.
    #[must_use]
    pub fn origin(&self) -> Option<&str> {
        self.origin.as_deref()
    }

    /// The host the client asked for, perhaps with a port.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The address the request came from.
    #[must_use]
    pub fn remote_address(&self) -> SocketAddr {
        self.asked.remote
    }

    /// Which transport the browser uses.
    #[must_use]
    pub fn transport(&self) -> Transport {
        self.asked.ask.transport()
    }

    /// Starts the session.
    ///
    /// # Errors
    ///
    /// If the browser has gone in the meantime.
    pub async fn accept(self) -> io::Result<Session> {
        let session = self.asked.start(None).await?;
        self.place.admitted();
        Ok(session)
    }

    /// Refuses with a reason that the web page can read, which takes up to two
    /// seconds. If too many are being refused already, see [`Rules::refusals`],
    /// the connection ends without one.
    pub async fn turn_away(self, code: Code, reason: &str) {
        if let Some((asked, farewell)) = self.refuse()
            && let Ok(session) = asked.start(Some(farewell)).await
        {
            session.close(code, reason);
        }
    }

    /// Refuses with HTTP status 403, which a web page cannot tell from any
    /// other failure. For pages that may not connect.
    pub async fn forbid(self) {
        self.answer(true).await;
    }

    /// Answers with status 403 or 404.
    async fn answer(self, forbidden: bool) {
        let Some((asked, _farewell)) = self.refuse() else {
            return;
        };
        let _ = tokio::time::timeout(CLOSE_TIME, async {
            match asked.ask {
                Ask::Quic(asking) => asking.refuse(forbidden).await,
                Ask::Tcp(upgrade) if forbidden => upgrade.refuse("403 Forbidden").await,
                Ask::Tcp(upgrade) => upgrade.refuse("404 Not Found").await,
            }
        })
        .await;
    }

    /// Gives the place of the handshake to others, and takes one among the
    /// refusals. `None` if there is none, and then the connection is dropped.
    fn refuse(self) -> Option<(Asked, Farewell)> {
        let farewell = self.place.refused()?;
        Some((self.asked, farewell))
    }
}

impl Asked {
    /// Starts a session, or with a place among the refusals one that is only
    /// there to say why.
    async fn start(self, farewell: Option<Farewell>) -> io::Result<Session> {
        let context = self.context;
        let limits = context.rules.session;
        let welcome = farewell.is_none();
        // The first frame, so it is queued before the program has the session
        // and can say something itself.
        let greet = |shared: &Shared| {
            if welcome {
                shared.push_own(shared.stated_limits());
            }
        };
        let transport = self.ask.transport();
        let gone = |_| io::Error::from(io::ErrorKind::ConnectionAborted);
        let shared = match self.ask {
            Ask::Quic(asking) => {
                let accepted = tokio::time::timeout(CLOSE_TIME, asking.accept())
                    .await
                    .map_err(gone)??;
                let quic = accepted.line.quic.clone();
                let largest = webtransport::largest_datagram(&quic, accepted.id);
                let shared = Shared::new(transport, self.remote, limits, Some(quic));
                shared.largest_datagram.store(largest, Relaxed);
                greet(&shared);
                let run = webtransport::run(accepted, shared.clone());
                spawn(run, shared.clone(), context, self.alive, farewell);
                shared
            }
            Ask::Tcp(upgrade) => {
                let socket = tokio::time::timeout(CLOSE_TIME, upgrade.accept(&limits))
                    .await
                    .map_err(gone)??;
                let shared = Shared::new(transport, self.remote, limits, None);
                greet(&shared);
                let run = websocket::run(socket, shared.clone(), context.rules.silence);
                spawn(run, shared.clone(), context, self.alive, farewell);
                shared
            }
        };
        Ok(Session::new(shared))
    }
}

/// Runs a session, and closes it when the listener stops.
fn spawn(
    run: impl Future<Output = ()> + Send + 'static,
    shared: Arc<Shared>,
    context: Arc<Context>,
    alive: mpsc::Sender<()>,
    farewell: Option<Farewell>,
) {
    tokio::spawn(async move {
        let mut stop = context.stop.clone();
        let stopping = async {
            if stop.wait_for(|stop| *stop).await.is_ok() {
                shared.close(Code::STOPPING, "the server is being stopped");
            }
            std::future::pending::<()>().await;
        };
        let idle = async {
            shared.watch_idle().await;
            std::future::pending::<()>().await;
        };
        tokio::select! {
            () = run => {}
            () = stopping => {}
            () = idle => {}
        }
        // Normally set already. This wakes readers whatever happened.
        shared.finish(Closed::Lost(BROKE));
        drop((alive, farewell));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(hash: [u8; 32]) -> wtransport::Endpoint<wtransport::endpoint::endpoint_side::Client> {
        let config = wtransport::ClientConfig::builder()
            .with_bind_default()
            .with_server_certificate_hashes([wtransport::tls::Sha256Digest::new(hash)])
            .build();
        wtransport::Endpoint::client(config).unwrap()
    }

    async fn until(what: &str, ask: impl Fn() -> bool) {
        let asking = async {
            while !ask() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        let time = Duration::from_secs(20);
        assert!(tokio::time::timeout(time, asking).await.is_ok(), "{what}");
    }

    /// That the count ends rests on what `quinn` does with its settings, so it
    /// is tested with `quinn` and not only at the door.
    #[tokio::test]
    async fn e3_connections_count_until_quic_has_forgotten_them() {
        let (certificate, hash) = Certificate::for_this_computer().unwrap();
        let here = SocketAddr::from(([127, 0, 0, 1], 0));
        let mut listener = Listener::bind(here, &certificate, Rules::default()).unwrap();
        let context = listener.context.clone();
        let url = |path: &str| format!("https://127.0.0.1:{}{path}", listener.address.port());
        let (good, wrong) = (url("/bt1/zone"), url("/other"));
        let endpoint = client(hash);

        for _ in 0..5 {
            assert!(endpoint.connect(&wrong).await.is_err());
        }
        let (session, _connection) = tokio::join!(
            async { listener.accept().await.unwrap().accept().await.unwrap() },
            async { endpoint.connect(&good).await.unwrap() },
        );
        session.close(Code::DONE, "");
        until("the session is leaving", || context.door.leaving() > 0).await;
        until("all have left", || context.door.leaving() == 0).await;

        // With too many of them on their way out, nobody comes in.
        let crowd = |_| context.door.exit(here.ip()).witness();
        let held: Vec<_> = (0..256).map(crowd).collect();
        assert!(endpoint.connect(&good).await.is_err());
        assert!(listener.handshakes().busy > 0);
        drop(held);
        let (session, connection) = tokio::join!(
            async { listener.accept().await.unwrap().accept().await },
            endpoint.connect(&good),
        );
        assert!(session.is_ok() && connection.is_ok());
    }
}
