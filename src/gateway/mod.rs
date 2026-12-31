//! The program around the library: which browser goes to which UDP server.

pub mod admission;
pub mod announce;
pub mod arena;
pub mod bridge;
pub mod certificate;
pub mod dev;
pub mod http;
pub mod numbers;
pub mod settings;

use admission::{Admission, Refusal};
use announce::Announcer;
use browser_transport::{Certificate, Code, Listener, Request, Rules, WebSocket};
use numbers::Numbers;
use settings::Settings;
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use tokio::sync::{Notify, watch};

/// Writes a line for the operator.
pub fn log(line: &str) {
    eprintln!("browser-transport: {line}");
}

/// What all sessions share.
pub struct Gateway {
    pub settings: Settings,
    pub numbers: Numbers,
    admission: Arc<Admission>,
    announcer: Option<Announcer>,
    next: AtomicU64,
}

/// A running gateway.
pub struct Running {
    pub gateway: Arc<Gateway>,
    pub addresses: Vec<SocketAddr>,
    stop: watch::Sender<bool>,
    loops: Vec<tokio::task::JoinHandle<()>>,
    broke: Arc<Notify>,
}

impl Running {
    /// Starts to accept browsers.
    pub async fn start(settings: Settings, certificate: &Certificate) -> Result<Self, String> {
        let announcer = match settings.announce {
            Some(address) => Some(Announcer::new(address)?),
            None => None,
        };
        let gateway = Arc::new(Gateway {
            numbers: Numbers::default(),
            admission: Admission::new(&settings.limits),
            announcer,
            next: AtomicU64::new(1),
            settings,
        });
        let settings = &gateway.settings;
        if let Some(address) = settings.metrics {
            let numbers = gateway.clone();
            let page = move |asked: &http::Asked| {
                (asked.path == "/" || asked.path == "/metrics")
                    .then(|| http::Page::text(numbers.numbers.render()))
            };
            let at = http::serve(address, page)
                .await
                .map_err(|error| format!("metrics on {address}: {error}"))?;
            println!("numbers on http://{at}/");
        }
        let (stop, stopping) = watch::channel(false);
        let (mut addresses, mut loops) = (Vec::new(), Vec::new());
        let broke = Arc::new(Notify::new());
        for address in &settings.listen {
            let listener = Listener::bind(*address, certificate, rules(settings))
                .map_err(|error| cannot_listen(*address, &error))?;
            addresses.push(listener.address());
            let work = accept(listener, gateway.clone(), stopping.clone(), broke.clone());
            loops.push(tokio::spawn(work));
        }
        Ok(Self {
            gateway,
            addresses,
            stop,
            loops,
            broke,
        })
    }

    /// Runs until somebody asks to stop, or until a listener breaks. Tells the
    /// browsers and waits until they are gone.
    pub async fn until_stopped(self) -> Result<(), String> {
        let result = tokio::select! {
            result = asked_to_stop() => result,
            () = self.broke.notified() => Err("the system closed a socket".into()),
        };
        log("stopping");
        self.stop.send_replace(true);
        for one in self.loops {
            let _ = one.await;
        }
        result
    }
}

fn rules(settings: &Settings) -> Rules {
    let mut rules = Rules {
        websocket: settings.websocket,
        handshake: settings.limits.handshake,
        silence: settings.limits.silence,
        ..Rules::default()
    };
    // Everybody who may play from one address may also arrive at the same time,
    // as at a school. Half of all places stay for others.
    let together = settings.limits.sessions_per_address + 8;
    rules.handshakes_per_address = together.clamp(16, rules.handshakes / 2);
    rules.session.idle = Some(settings.limits.idle);
    rules.session.large_packets = settings.large_packets;
    rules.session.largest_packet = settings.largest_packet;
    rules
}

/// Says what is wrong with an address, and for a taken port also who may have it.
fn cannot_listen(address: SocketAddr, error: &std::io::Error) -> String {
    let mut text = format!("cannot listen on {address}: {error}");
    if error.kind() == ErrorKind::AddrInUse {
        let port = address.port();
        let who = if cfg!(windows) {
            format!("netstat -ano | findstr :{port}")
        } else if cfg!(target_os = "linux") {
            format!("sudo ss -ltnup 'sport = :{port}'")
        } else {
            format!("sudo lsof -nP -i :{port}")
        };
        text += &format!(
            "\nAnother program has port {port}, perhaps a web server or a second gateway. \
             This shows which: {who}"
        );
    }
    text
}

/// Tries to listen where the settings say. Returns what could not be tried.
///
/// # Errors
///
/// If the gateway could not run with these settings here.
pub async fn try_addresses(
    settings: &Settings,
    certificate: &Certificate,
) -> Result<Vec<String>, String> {
    let mut untried = Vec::new();
    for address in &settings.listen {
        // All at the same time would be right, but one after the other tells
        // which of them is wrong.
        match Listener::bind(*address, certificate, rules(settings)) {
            Ok(listener) => listener.stop().await,
            Err(error) => match error.kind() {
                // Perhaps by the gateway that runs already.
                ErrorKind::AddrInUse => {
                    untried.push(format!("{address} is in use now ({error})"));
                }
                // A service manager may give it the right.
                ErrorKind::PermissionDenied => {
                    untried.push(format!("this user may not listen on {address}"));
                }
                _ => return Err(cannot_listen(*address, &error)),
            },
        }
    }
    Ok(untried)
}

/// Runs with the operator's settings until the system asks to stop.
pub async fn run(settings: Settings, certificate: Certificate) -> Result<(), String> {
    certificate::keep_fresh(&settings, certificate.clone());
    let running = Running::start(settings, &certificate).await?;
    let fallback = match running.gateway.settings.websocket {
        WebSocket::Off => "UDP",
        _ => "UDP and TCP",
    };
    for address in &running.addresses {
        println!("listening on {address}, {fallback}");
    }
    running.until_stopped().await
}

/// Waits for Ctrl+C or the system's signal to stop.
async fn asked_to_stop() -> Result<(), String> {
    #[cfg(unix)]
    let other = {
        use tokio::signal::unix::{SignalKind, signal};
        signal(SignalKind::terminate())
    };
    #[cfg(windows)]
    let other = tokio::signal::windows::ctrl_break();
    let mut other = other.map_err(|error| format!("cannot wait for signals: {error}"))?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => {
            result.map_err(|error| format!("cannot wait for Ctrl+C: {error}"))
        }
        _ = other.recv() => Ok(()),
    }
}

async fn accept(
    mut listener: Listener,
    gateway: Arc<Gateway>,
    mut stop: watch::Receiver<bool>,
    broke: Arc<Notify>,
) {
    let mut every = tokio::time::interval(std::time::Duration::from_secs(1));
    let mut before = listener.handshakes();
    loop {
        let request = tokio::select! {
            request = listener.accept() => request,
            _ = every.tick() => {
                let now = listener.handshakes();
                gateway.numbers.handshakes(before, now);
                before = now;
                continue;
            }
            _ = stop.wait_for(|stop| *stop) => break,
        };
        let Some(request) = request else {
            broke.notify_one();
            break;
        };
        tokio::spawn(serve(request, gateway.clone()));
    }
    listener.stop().await;
}

/// Decides about one browser, and carries its packets if it may play.
async fn serve(request: Request, gateway: Arc<Gateway>) {
    let settings = &gateway.settings;
    if !settings.origins.allow(request.origin(), request.host()) {
        gateway.numbers.refused(Refusal::Origin);
        return request.forbid().await;
    }
    let Some(server) = settings.servers.get(request.name()).copied() else {
        gateway.numbers.refused(Refusal::UnknownServer);
        let text = "there is no server of that name";
        return request.turn_away(Code::UNKNOWN_SERVER, text).await;
    };
    let ticket = match gateway.admission.admit(request.remote_address().ip()) {
        Ok(ticket) => ticket,
        Err(refusal) => {
            gateway.numbers.refused(refusal);
            let (code, text) = refusal.for_player();
            return request.turn_away(code, text).await;
        }
    };
    let number = gateway.next.fetch_add(1, Relaxed);
    let name = request.name().to_owned();
    let query = request.query().map(str::to_owned);
    let from = if settings.log_addresses {
        format!(" from {}", request.remote_address())
    } else {
        String::new()
    };
    let transport = request.transport();
    let Ok(session) = request.accept().await else {
        return;
    };
    log(&format!(
        "session {number} began: {name}, {}{from}",
        transport.name()
    ));
    gateway.numbers.session_began(transport);
    let end = bridge::run(&session, &name, query.as_deref(), server, &gateway).await;
    gateway.numbers.session_ended(transport, &end);
    log(&format!(
        "session {number} ended: {}",
        bridge::describe(&end)
    ));
    drop(ticket);
}

impl Gateway {
    fn announcer(&self) -> Option<&Announcer> {
        self.announcer.as_ref()
    }
}
