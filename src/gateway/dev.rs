//! `--dev`: everything on this computer, in one command.

use super::settings::{Limits, Settings};
use super::{Running, arena, http};
use browser_transport::{Certificate, Origins, WebSocket};
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr};

pub struct Options {
    /// The port of the page. 0 takes a free one.
    pub port: u16,
    /// A server of the person who tries this, offered as `zone`.
    pub server: Option<SocketAddr>,
}

const PAGE: &str = include_str!("../../demo/index.html");
const SCRIPT: &str = include_str!("../../demo/arena.js");
const CLIENT: &str = include_str!("../../client/browser-transport.js");

pub async fn run(options: Options) -> Result<(), String> {
    let near = |port| SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let game = |error| format!("cannot start the small game: {error}");
    let mut servers = BTreeMap::new();
    servers.insert("arena".to_owned(), arena::start().await.map_err(game)?);
    servers.insert("echo".to_owned(), arena::start_echo().await.map_err(game)?);
    if let Some(server) = options.server {
        servers.insert("zone".to_owned(), server);
    }
    let names: Vec<String> = servers.keys().map(|name| format!("\"{name}\"")).collect();
    let (certificate, hash) =
        Certificate::for_this_computer().map_err(|error| error.to_string())?;
    let settings = Settings {
        listen: vec![near(0)],
        certificate: None,
        servers,
        origins: Origins::ThisComputer,
        websocket: WebSocket::Plain,
        large_packets: true,
        largest_packet: 1400,
        metrics: None,
        announce: None,
        log_addresses: false,
        limits: Limits {
            sessions_per_address: 64,
            new_sessions_per_address_per_minute: 600,
            ..Limits::default()
        },
    };
    let running = Running::start(settings, &certificate).await?;
    let at = running.addresses[0];
    let hex: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
    let facts = format!(
        "{{\"url\":\"https://{at}/bt1/\",\"webSocketUrl\":\"ws://{at}/bt1/\",\
         \"certificateHash\":\"{hex}\",\"servers\":[{}]}}",
        names.join(",")
    );
    let numbers = running.gateway.clone();
    let page = move |asked: &http::Asked| {
        const JS: &str = "text/javascript; charset=utf-8";
        Some(match asked.path.as_str() {
            "/" => http::Page::of("text/html; charset=utf-8", PAGE),
            "/arena.js" => http::Page::of(JS, SCRIPT),
            "/browser-transport.js" => http::Page::of(JS, CLIENT),
            "/metrics" => http::Page::text(numbers.numbers.render()),
            // Pages of your own on this computer may read it too.
            "/dev.json" => http::Page {
                share_with: asked.origin.clone().filter(|origin| http::is_near(origin)),
                ..http::Page::of("application/json", facts.clone())
            },
            _ => return None,
        })
    };
    let port = options.port;
    let address = http::serve(near(port), page)
        .await
        .map_err(|error| format!("cannot use port {port} for the page: {error}. Try --port"))?;
    println!("for trying things on this computer only");
    println!("  open           http://{address}/");
    println!("  WebTransport   https://{at}/bt1/arena");
    println!("  WebSocket      ws://{at}/bt1/arena");
    println!("  certificate    sha-256 {hex}");
    println!("                 valid for 13 days, made again at every start");
    running.until_stopped().await
}
