//! A server that browsers reach directly, without a gateway: it sends every
//! packet back as a packet and every message back as a message.
//!
//! ```sh
//! cargo run --example echo
//! ```
//!
//! It makes a certificate for this computer. A web page needs its hash:
//! `connect(url, { certificateHash, webSocketUrl })`.

use browser_transport::{Certificate, Incoming, Listener, Origins, Rules, WebSocket};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (certificate, hash) = Certificate::for_this_computer()?;
    let rules = Rules {
        websocket: WebSocket::Plain,
        ..Rules::default()
    };
    let mut listener = Listener::bind("127.0.0.1:0".parse()?, &certificate, rules)?;
    let hash: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
    println!("echo on {} with certificate {hash}", listener.address());

    while let Some(request) = listener.accept().await {
        tokio::spawn(async move {
            // Use Origins::SameHost or Origins::Only for a public server.
            if !Origins::ThisComputer.allow(request.origin(), request.host()) {
                return request.forbid().await;
            }
            let Ok(session) = request.accept().await else {
                return;
            };
            while let Some(incoming) = session.recv().await {
                let _ = match incoming {
                    Incoming::Packet(packet) => session.send(packet),
                    Incoming::Message(message) => session.send_message(message).await,
                };
            }
            println!("ended: {:?}", session.closed().await);
        });
    }
    Ok(())
}
