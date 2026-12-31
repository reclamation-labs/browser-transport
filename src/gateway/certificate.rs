//! The certificate files, read at the start and again when they change.

use super::log;
use super::settings::{CertificateFiles, Settings};
use browser_transport::Certificate;
use std::time::{Duration, Instant, SystemTime};

/// How long before the end the operator is warned, once a day.
const WARN: Duration = Duration::from_secs(10 * 24 * 3600);
const DAY: Duration = Duration::from_secs(24 * 3600);

type Files = (Vec<u8>, Vec<u8>);

fn read(files: &CertificateFiles) -> Result<Files, String> {
    let one = |path: &std::path::Path| {
        std::fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))
    };
    Ok((one(&files.chain)?, one(&files.key)?))
}

/// Loads the certificate of the settings.
pub fn load(settings: &Settings) -> Result<Certificate, String> {
    let files = settings.certificate.as_ref().ok_or("no certificate")?;
    let (chain, key) = read(files)?;
    Certificate::from_pem(&chain, &key).map_err(|error| error.to_string())
}

/// Looks at the files again and again, and uses them when they changed.
pub fn keep_fresh(settings: &Settings, certificate: Certificate) {
    let Some(files) = settings.certificate.clone() else {
        return;
    };
    tokio::spawn(async move {
        let mut warned: Option<Instant> = None;
        let mut before: Option<Result<Files, String>> = None;
        loop {
            let now = read(&files);
            // Each state of the files is judged, and reported, once.
            if before.as_ref() != Some(&now) {
                let first = before.is_none();
                let result = now.clone().and_then(|(chain, key)| {
                    certificate
                        .replace(&chain, &key)
                        .map_err(|error| error.to_string())
                });
                match result {
                    Ok(()) if first => {}
                    Ok(()) => log("the certificate was renewed"),
                    Err(error) => log(&format!("keeping the old certificate: {error}")),
                }
                before = Some(now);
            }
            let left = certificate.valid_until().duration_since(SystemTime::now());
            let left = left.unwrap_or(Duration::ZERO);
            if left < WARN && warned.is_none_or(|last| last.elapsed() >= DAY) {
                warned = Some(Instant::now());
                let hours = left.as_secs() / 3600;
                log(&format!(
                    "the certificate runs out in {hours} hours. Renew it"
                ));
            }
            tokio::time::sleep(files.reload).await;
        }
    });
}
