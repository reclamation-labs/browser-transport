//! Runs `tests/browser` with Node in real headless browsers.
//! They need Node 22 or newer, Python, and Chrome, Edge, or Firefox with
//! geckodriver, so they are ignored unless asked for by name:
//! `cargo test --test browser -- --ignored b6_chrome`.

use std::path::{Path, PathBuf};
use std::process::Command;

fn build_echo() -> PathBuf {
    let mut build = Command::new(env!("CARGO"));
    build.args(["build", "--locked", "--example", "echo"]);
    if !cfg!(debug_assertions) {
        build.arg("--release");
    }
    let built = build.current_dir(env!("CARGO_MANIFEST_DIR")).status();
    assert!(built.is_ok_and(|status| status.success()));
    let programs = Path::new(env!("CARGO_BIN_EXE_browser-transport"));
    let name = format!("echo{}", std::env::consts::EXE_SUFFIX);
    programs.with_file_name("examples").join(name)
}

/// A server without this library that sends every datagram back as it came, also
/// an empty one, to see what a browser does with it.
fn bare_echo(identity: &wtransport::Identity) -> std::net::SocketAddr {
    let config = wtransport::ServerConfig::builder()
        .with_bind_address(([127, 0, 0, 1], 0).into())
        .with_identity(identity.clone_identity())
        .build();
    let (tell, told) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let endpoint = wtransport::Endpoint::server(config).unwrap();
            tell.send(endpoint.local_addr().unwrap()).unwrap();
            loop {
                let incoming = endpoint.accept().await;
                tokio::spawn(async move {
                    let session = incoming.await.ok()?.accept().await.ok()?;
                    while let Ok(datagram) = session.receive_datagram().await {
                        let _ = session.send_datagram(datagram.payload());
                    }
                    Some(())
                });
            }
        });
    });
    told.recv().unwrap()
}

fn run(browser: &str) {
    let folder = std::env::temp_dir().join(format!(
        "browser-transport-certificate-{browser}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&folder).unwrap();
    let identity = wtransport::Identity::self_signed_builder()
        .subject_alt_names(["localhost", "127.0.0.1"])
        .from_now_utc()
        .validity_days(13)
        .build()
        .unwrap();
    let leaf = &identity.certificate_chain().as_slice()[0];
    let (chain, key) = (folder.join("chain.pem"), folder.join("key.pem"));
    std::fs::write(&chain, leaf.to_pem()).unwrap();
    std::fs::write(&key, identity.private_key().to_secret_pem()).unwrap();
    let hash: String = leaf
        .hash()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();

    let status = Command::new("node")
        .args([
            "--test",
            "--test-reporter=spec",
            "tests/browser/browser.test.mjs",
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("GATEWAY", env!("CARGO_BIN_EXE_browser-transport"))
        .env("ECHO", build_echo())
        .env("BROWSER", browser)
        .envs([("CHAIN", &chain), ("KEY", &key)])
        .env("HASH", hash)
        .env("BARE", bare_echo(&identity).to_string())
        .status()
        .expect("Node is needed");
    let _ = std::fs::remove_dir_all(&folder);
    assert!(status.success(), "the tests in {browser} failed");
}

#[test]
#[ignore = "needs Chrome, Node and Python"]
fn b6_chrome() {
    run("chrome");
}

#[test]
#[ignore = "needs Edge, Node and Python"]
fn b6_edge() {
    run("edge");
}

#[test]
#[ignore = "needs Firefox, geckodriver, Node and Python"]
fn b6_firefox() {
    run("firefox");
}
