//! Certificates, and changing them while the server runs.

use aws_lc_rs::digest::{SHA256, digest};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The certificate a server shows. Clones share it: [`Certificate::replace`]
/// changes it for all, and sessions that are running go on.
#[derive(Clone, Debug)]
pub struct Certificate(Arc<Current>);

#[derive(Debug)]
struct Current(RwLock<(Arc<CertifiedKey>, SystemTime)>);

/// Why a certificate cannot be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CertificateError(String);

impl std::fmt::Display for CertificateError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.0)
    }
}

impl std::error::Error for CertificateError {}

impl Certificate {
    /// Reads a certificate chain and its private key, both PEM.
    ///
    /// # Errors
    ///
    /// If either cannot be read, if they do not belong together, or if the
    /// certificate has run out or is not valid yet.
    pub fn from_pem(chain: &[u8], key: &[u8]) -> Result<Self, CertificateError> {
        let loaded = load(chain, key)?;
        Ok(Self(Arc::new(Current(RwLock::new(loaded)))))
    }

    /// Uses another certificate for connections from now on.
    ///
    /// # Errors
    ///
    /// As for [`Certificate::from_pem`]. The old certificate then stays.
    pub fn replace(&self, chain: &[u8], key: &[u8]) -> Result<(), CertificateError> {
        let loaded = load(chain, key)?;
        *self
            .0
            .0
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = loaded;
        Ok(())
    }

    /// Until when the certificate in use is valid.
    #[must_use]
    pub fn valid_until(&self) -> SystemTime {
        self.0
            .0
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .1
    }

    /// Makes a certificate for this computer that a browser accepts by its
    /// hash: ECDSA on P-256, valid for 13 days, because the WebTransport
    /// specification allows at most 14. Returns it with its SHA-256 hash.
    ///
    /// # Errors
    ///
    /// If the system's clock or random numbers do not allow it.
    pub fn for_this_computer() -> Result<(Self, [u8; 32]), CertificateError> {
        let failed = |error: rcgen::Error| CertificateError(error.to_string());
        let names = ["localhost", "127.0.0.1", "::1"].map(str::to_owned);
        let mut wanted = rcgen::CertificateParams::new(names).map_err(failed)?;
        let now = SystemTime::now();
        wanted.not_before = now.into();
        wanted.not_after = (now + Duration::from_secs(13 * 24 * 60 * 60)).into();
        wanted.distinguished_name.push(
            rcgen::DnType::CommonName,
            "browser-transport on this computer",
        );
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(failed)?;
        let leaf = wanted.self_signed(&key).map_err(failed)?;
        let hash = digest(&SHA256, leaf.der());
        let hash = hash.as_ref().try_into().expect("SHA-256 has 32 bytes");
        let key = PrivatePkcs8KeyDer::from(key.serialize_der());
        let certified = certify(vec![leaf.der().clone()], key.into())?;
        let current = Current(RwLock::new(certified));
        Ok((Self(Arc::new(current)), hash))
    }

    /// Settings for TLS with this certificate.
    pub(crate) fn server_config(
        &self,
        versions: &[&'static rustls::SupportedProtocolVersion],
        protocol: &[u8],
    ) -> Result<rustls::ServerConfig, CertificateError> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let mut config = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(versions)
            .map_err(|error| CertificateError(error.to_string()))?
            .with_no_client_auth()
            .with_cert_resolver(self.0.clone());
        config.alpn_protocols = vec![protocol.to_vec()];
        Ok(config)
    }
}

impl ResolvesServerCert for Current {
    fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let current = self
            .0
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(current.0.clone())
    }
}

type Loaded = (Arc<CertifiedKey>, SystemTime);

fn load(chain: &[u8], key: &[u8]) -> Result<Loaded, CertificateError> {
    let certificates = CertificateDer::pem_slice_iter(chain)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| CertificateError(format!("the certificate is not valid PEM: {error}")))?;
    if certificates.is_empty() {
        return Err(CertificateError("there is no certificate in it".into()));
    }
    let key = PrivateKeyDer::from_pem_slice(key)
        .map_err(|error| CertificateError(format!("the private key is not valid PEM: {error}")))?;
    certify(certificates, key)
}

fn certify(
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> Result<Loaded, CertificateError> {
    let until = check_dates(&chain[0])?;
    // This also compares the key with the certificate.
    CertifiedKey::from_der(chain, key, &rustls::crypto::aws_lc_rs::default_provider())
        .map(|certified| (Arc::new(certified), until))
        .map_err(|error| {
            CertificateError(format!(
                "the certificate and the key cannot be used: {error}"
            ))
        })
}

/// Browsers refuse a certificate outside its time without telling the page why,
/// so it is said here.
fn check_dates(leaf: &CertificateDer<'_>) -> Result<SystemTime, CertificateError> {
    let (_, parsed) = x509_parser::parse_x509_certificate(leaf)
        .map_err(|error| CertificateError(format!("the certificate is not valid: {error}")))?;
    let validity = parsed.validity();
    if !validity.is_valid() {
        return Err(CertificateError(format!(
            "the certificate is valid from {} to {}, and that is not now",
            validity.not_before, validity.not_after
        )));
    }
    let seconds = u64::try_from(validity.not_after.timestamp()).unwrap_or(0);
    Ok(UNIX_EPOCH + Duration::from_secs(seconds))
}
