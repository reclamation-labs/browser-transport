//! A few pages for this computer only: the numbers, and the page of `--dev`.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

/// What was asked for.
pub struct Asked {
    pub path: String,
    pub origin: Option<String>,
}

/// An answer.
pub struct Page {
    pub kind: &'static str,
    pub body: String,
    /// Which other origin may read it.
    pub share_with: Option<String>,
}

impl Page {
    pub fn text(body: String) -> Self {
        Self::of("text/plain; version=0.0.4; charset=utf-8", body)
    }

    pub fn of(kind: &'static str, body: impl Into<String>) -> Self {
        Self {
            kind,
            body: body.into(),
            share_with: None,
        }
    }
}

/// Serves pages at a loopback address, and returns the address.
pub async fn serve(
    address: SocketAddr,
    page: impl Fn(&Asked) -> Option<Page> + Send + Sync + 'static,
) -> io::Result<SocketAddr> {
    if !address.ip().is_loopback() {
        return Err(io::Error::other("only loopback addresses are allowed"));
    }
    let listener = TcpListener::bind(address).await?;
    let local = listener.local_addr()?;
    let page = Arc::new(page);
    let places = Arc::new(Semaphore::new(32));
    tokio::spawn(async move {
        loop {
            let Ok(place) = places.clone().acquire_owned().await else {
                return;
            };
            let Ok((stream, _)) = listener.accept().await else {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            let page = page.clone();
            tokio::spawn(async move {
                let work = answer(stream, page.as_ref());
                let _ = tokio::time::timeout(Duration::from_secs(5), work).await;
                drop(place);
            });
        }
    });
    Ok(local)
}

async fn answer(
    mut stream: TcpStream,
    page: &(dyn Fn(&Asked) -> Option<Page> + Send + Sync),
) -> io::Result<()> {
    let mut head = Vec::new();
    while !head.windows(4).any(|four| four == b"\r\n\r\n") {
        let mut part = [0; 1024];
        let count = stream.read(&mut part).await?;
        if count == 0 || head.len() > 8 * 1024 {
            return Ok(());
        }
        head.extend_from_slice(&part[..count]);
    }
    let (status, page) = match read(&head) {
        Some(asked) => match page(&asked) {
            Some(page) => ("200 OK", page),
            None => ("404 Not Found", Page::text("not here\n".into())),
        },
        None => ("400 Bad Request", Page::text("not understood\n".into())),
    };
    let share = page.share_with.map_or(String::new(), |origin| {
        format!("Access-Control-Allow-Origin: {origin}\r\nVary: Origin\r\n")
    });
    let text = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n{share}Connection: close\r\n\r\n{}",
        page.kind,
        page.body.len(),
        page.body
    );
    stream.write_all(text.as_bytes()).await?;
    stream.shutdown().await
}

fn read(head: &[u8]) -> Option<Asked> {
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut request = httparse::Request::new(&mut headers);
    request.parse(head).ok()?;
    if request.method != Some("GET") {
        return None;
    }
    let path = request.path?.split('?').next()?.to_owned();
    let find = |name: &str| {
        let header = request
            .headers
            .iter()
            .find(|header| header.name.eq_ignore_ascii_case(name))?;
        std::str::from_utf8(header.value).ok()
    };
    // A foreign name that points to 127.0.0.1 would let a foreign web page read
    // this. So the browser has to have asked for this computer by its own name.
    is_near(&format!("http://{}", find("host")?)).then(|| Asked {
        path,
        origin: find("origin").map(str::to_owned),
    })
}

/// Whether an origin is a page of this computer.
pub fn is_near(origin: &str) -> bool {
    browser_transport::Origins::ThisComputer.allow(Some(origin), "")
}

#[cfg(test)]
mod tests {
    use super::read;

    #[test]
    fn g12_a_foreign_name_for_this_computer_is_refused() {
        let ask = |host: &str| read(format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes());
        assert!(ask("127.0.0.1:9100").is_some());
        assert!(ask("localhost:9100").is_some());
        assert!(ask("evil.example:9100").is_none());
        assert!(ask("127.0.0.1.evil.example").is_none());
    }
}
