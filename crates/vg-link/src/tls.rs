//! Client-side TLS. The server's certificate is self-signed, so the usual CA checks don't apply:
//! - pairing: accept the certificate but record its key fingerprint; the HMAC proofs then bind the code to it
//! - after pairing: accept only the pinned key (the server may renew the certificate around the same key)
//!
//! Handshake signatures are still verified normally (the server must hold the certificate's private key).

use std::sync::{Arc, Mutex};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};

use crate::pair::fingerprint;

/// Which certificate the client accepts
#[derive(Debug, Clone)]
pub enum Expect {
    /// Pairing: anything, the fingerprint is recorded into [`Seen`]
    Any,
    /// Reconnecting: exactly this fingerprint
    Pinned(String),
}

/// Fingerprint of the certificate the server presented
pub type Seen = Arc<Mutex<Option<String>>>;

#[derive(Debug)]
struct Verifier {
    expect: Expect,
    seen: Seen,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let fp = fingerprint(end_entity.as_ref());
        *self.seen.lock().unwrap() = Some(fp.clone());
        match &self.expect {
            Expect::Any => Ok(ServerCertVerified::assertion()),
            Expect::Pinned(pin) if crate::pair::constant_time_eq(pin.as_bytes(), fp.as_bytes()) => Ok(ServerCertVerified::assertion()),
            Expect::Pinned(_) => Err(rustls::Error::General("server certificate changed".into())),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// Client config plus the slot that receives the server's fingerprint
pub fn client_config(expect: Expect) -> std::io::Result<(Arc<rustls::ClientConfig>, Seen)> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let seen: Seen = Arc::new(Mutex::new(None));
    let verifier = Arc::new(Verifier { expect, seen: seen.clone(), provider: provider.clone() });
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(std::io::Error::other)?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    // Tells the shared listener this is a client, not a browser
    config.alpn_protocols = vec![crate::ALPN.to_vec()];
    Ok((Arc::new(config), seen))
}
