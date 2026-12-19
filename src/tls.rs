//! Certificate check for the Hue Bridge.
//!
//! A bridge has no hostname in its certificate, only its bridge ID as common
//! name, so the usual web check cannot work. Instead of switching the check
//! off, we require a chain to the Signify root certificates *and* the ID of the
//! paired bridge.

use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::verify_server_cert_signed_by_trust_anchor;
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime, pem::PemObject};
use rustls::server::ParsedCertificate;
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, Error, RootCertStore, SignatureScheme,
};

const HUE_ROOTS: &[u8] = include_bytes!("../certs/hue-root-ca.pem");

/// The root certificates used by Hue Bridges (v2 and Pro).
pub fn hue_roots() -> Result<RootCertStore> {
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(HUE_ROOTS) {
        roots.add(cert.context("embedded Hue root certificate is damaged")?)?;
    }
    Ok(roots)
}

/// Deprecated in rustls for lacking post-quantum key exchange. Hue Bridges only
/// speak classic TLS 1.2, and ring builds everywhere without extra tools.
#[allow(deprecated)]
pub fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

#[derive(Debug)]
pub struct BridgeVerifier {
    roots: RootCertStore,
    provider: Arc<CryptoProvider>,
    /// ID we insist on. `None` only while pairing with a bridge given by address.
    expected_id: Option<String>,
    seen_id: Mutex<Option<String>>,
}

impl BridgeVerifier {
    pub fn new(roots: RootCertStore, expected_id: Option<&str>) -> Arc<Self> {
        Arc::new(Self {
            roots,
            provider: provider(),
            expected_id: expected_id.map(str::to_ascii_lowercase),
            seen_id: Mutex::new(None),
        })
    }

    /// Bridge ID from the last certificate that passed the check.
    pub fn seen_id(&self) -> Option<String> {
        self.seen_id.lock().unwrap().clone()
    }

    pub fn client_config(self: &Arc<Self>) -> Result<Arc<ClientConfig>> {
        let config = ClientConfig::builder_with_provider(self.provider.clone())
            .with_safe_default_protocol_versions()?
            .dangerous() // a custom verifier, stricter than "any certificate"
            .with_custom_certificate_verifier(self.clone())
            .with_no_client_auth();
        Ok(Arc::new(config))
    }
}

fn common_name(cert: &CertificateDer<'_>) -> Option<String> {
    let (_, parsed) = x509_parser::parse_x509_certificate(cert).ok()?;
    let mut names = parsed.subject().iter_common_name();
    let name = names.next()?.as_str().ok()?.to_ascii_lowercase();
    names.next().is_none().then_some(name)
}

impl ServerCertVerifier for BridgeVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        verify_server_cert_signed_by_trust_anchor(
            &ParsedCertificate::try_from(end_entity)?,
            &self.roots,
            intermediates,
            now,
            self.provider.signature_verification_algorithms.all,
        )?;
        let id = common_name(end_entity)
            .filter(|id| id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or(Error::InvalidCertificate(CertificateError::BadEncoding))?;
        if self.expected_id.as_ref().is_some_and(|want| *want != id) {
            return Err(Error::InvalidCertificate(CertificateError::NotValidForName));
        }
        *self.seen_id.lock().unwrap() = Some(id);
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls12_signature(message, cert, dss, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls13_signature(message, cert, dss, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}
