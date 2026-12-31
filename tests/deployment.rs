//! Plays through a gateway that `tests/deployment.sh` has installed.

mod common;

use common::*;

fn chain(name: &str) -> Option<Trust> {
    let file = std::env::var(name).ok().filter(|file| !file.is_empty())?;
    Some(Trust::of(&std::fs::read_to_string(file).unwrap()))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs an installed gateway, see tests/deployment.sh"]
async fn an_installed_gateway_carries_a_game() {
    let at = std::env::var("DEPLOYED").unwrap().parse().unwrap();
    let trust = chain("CHAIN").unwrap();
    for transport in BOTH {
        let connected = Client::connect(transport, at, "zone", &trust).await;
        let mut client = connected.unwrap();
        client.echo(b"through the installed gateway").await;
        client.close(4000, "").await;
        println!("{} works", transport.name());
        if let Some(old) = chain("OLD_CHAIN") {
            let refused = Client::connect(transport, at, "zone", &old).await;
            assert!(refused.is_err(), "the old certificate is still in use");
        }
    }
}
