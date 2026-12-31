//! Accepts browsers for servers that need unreliable packets.
//!
//! A browser cannot send UDP. It can open a WebTransport session, which carries
//! datagrams and reliable streams over HTTP/3, and where UDP is blocked, a
//! WebSocket. This crate gives a server one [`Session`] for both. The program
//! `browser-transport`, a gateway to any UDP server, is built on it.
//!
//! ```no_run
//! use browser_transport::{Certificate, Incoming, Listener, Origins, Rules};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let certificate = Certificate::from_pem(
//!     &std::fs::read("fullchain.pem")?,
//!     &std::fs::read("privkey.pem")?,
//! )?;
//! let mut listener = Listener::bind("0.0.0.0:443".parse()?, &certificate, Rules::default())?;
//! while let Some(request) = listener.accept().await {
//!     tokio::spawn(async move {
//!         if !Origins::SameHost.allow(request.origin(), request.host()) {
//!             return request.forbid().await;
//!         }
//!         let Ok(session) = request.accept().await else { return };
//!         while let Some(incoming) = session.recv().await {
//!             // An echo.
//!             let _ = match incoming {
//!                 Incoming::Packet(packet) => session.send(packet),
//!                 Incoming::Message(message) => session.send_message(message).await,
//!             };
//!         }
//!     });
//! }
//! # Ok(())
//! # }
//! ```
//!
//! The protocol is described in `docs/protocol.md`, the queues and their limits
//! in `docs/design.md`.

#![warn(missing_docs)]

mod door;
pub mod frame;
mod http3;
mod listener;
mod origin;
mod queue;
mod session;
mod tls;
mod websocket;
mod webtransport;

pub use door::Network;
pub use frame::Code;
pub use listener::{HandshakeCounts, Listener, Request, Rules, WebSocket};
pub use origin::{Origins, is_origin};
pub use queue::QueueLimits;
pub use session::{Closed, Incoming, Quality, SendError, Session, SessionLimits, Transport};
pub use tls::{Certificate, CertificateError};
