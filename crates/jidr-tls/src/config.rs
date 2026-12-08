//! The rustls configurations: TLS 1.3 only, raw public keys (RFC 7250), ALPN
//! `jidr`, the aws-lc-rs provider, no tickets, resumption or early data.

use std::sync::Arc;

use jidr_core::{JidrError, JidrResult};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{AlwaysResolvesClientRawPublicKeys, Resumption};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, ServerName, SubjectPublicKeyInfoDer, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::{AlwaysResolvesServerRawPublicKeys, NoServerSessionStorage};
use rustls::sign::CertifiedKey;
use rustls::{
    CertificateError, ClientConfig, CommonState, DigitallySignedStruct, DistinguishedName, Error,
    ServerConfig, SignatureScheme,
};

use crate::keys::{KeyPair, Pin};

/// The ALPN protocol both sides offer.
pub const ALPN: &[u8] = b"jidr";

/// The server side: presents `key` and requires a client key, which may be
/// any key that signs its handshake (the daemon decides what it may do, by
/// its pin from [`peer_pin`]).
pub fn server_config(key: &KeyPair) -> JidrResult<Arc<ServerConfig>> {
    let provider = provider();
    let verifier = AnyClientKey {
        algorithms: provider.signature_verification_algorithms,
    };
    let certified = certified_key(key)?;
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(tls_setup)?
        .with_client_cert_verifier(Arc::new(verifier))
        .with_cert_resolver(Arc::new(AlwaysResolvesServerRawPublicKeys::new(certified)));
    config.alpn_protocols = vec![ALPN.to_vec()];
    config.send_tls13_tickets = 0;
    config.session_storage = Arc::new(NoServerSessionStorage {});
    config.max_early_data_size = 0;
    Ok(Arc::new(config))
}

/// The client side: presents `key` and accepts only a server whose key has
/// the pin `expected` and signs its handshake. Any other key fails the
/// handshake with an error [`is_pin_mismatch`] recognises.
pub fn client_config(key: &KeyPair, expected: Pin) -> JidrResult<Arc<ClientConfig>> {
    let provider = provider();
    let verifier = PinnedServerKey {
        expected,
        algorithms: provider.signature_verification_algorithms,
    };
    let certified = certified_key(key)?;
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(tls_setup)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_client_cert_resolver(Arc::new(AlwaysResolvesClientRawPublicKeys::new(certified)));
    config.alpn_protocols = vec![ALPN.to_vec()];
    config.resumption = Resumption::disabled();
    config.enable_early_data = false;
    Ok(Arc::new(config))
}

/// The pin of the peer's key once the handshake is done: the client's key on
/// a server connection, the server's on a client connection.
pub fn peer_pin(conn: &CommonState) -> Option<Pin> {
    conn.peer_certificates()?
        .first()
        .map(|spki| Pin::of(spki.as_ref()))
}

/// Whether a failed client handshake (as `tokio-rustls` returns it) failed
/// because the server's key isn't the pinned one.
pub fn is_pin_mismatch(err: &std::io::Error) -> bool {
    err.get_ref()
        .and_then(|e| e.downcast_ref::<Error>())
        .is_some_and(|e| *e == pin_mismatch())
}

fn pin_mismatch() -> Error {
    Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure)
}

/// The provider is set explicitly in each configuration, never through the
/// process-wide default.
fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// The raw public key and the private key that signs for it. Built from the
/// SubjectPublicKeyInfo directly: `CertifiedKey::from_der` would parse a
/// certificate.
fn certified_key(key: &KeyPair) -> JidrResult<Arc<CertifiedKey>> {
    let spki = CertificateDer::from(key.spki_der().to_vec());
    Ok(Arc::new(CertifiedKey::new(vec![spki], key.signing_key()?)))
}

fn tls_setup(e: Error) -> JidrError {
    JidrError::unexpected(format!("cannot set up TLS: {e}"))
}

fn tls12_refused() -> Error {
    Error::General("TLS 1.2 is not supported".into())
}

/// Checks a TLS 1.3 handshake signature against the peer's raw public key.
fn verify_with_raw_key(
    message: &[u8],
    key: &CertificateDer<'_>,
    dss: &DigitallySignedStruct,
    algorithms: &WebPkiSupportedAlgorithms,
) -> Result<HandshakeSignatureValid, Error> {
    let spki = SubjectPublicKeyInfoDer::from(key.as_ref());
    rustls::crypto::verify_tls13_signature_with_raw_key(message, &spki, dss, algorithms)
}

#[derive(Debug)]
struct PinnedServerKey {
    expected: Pin,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for PinnedServerKey {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        if intermediates.is_empty() && Pin::of(end_entity.as_ref()) == self.expected {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(pin_mismatch())
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(tls12_refused())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_with_raw_key(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }

    fn requires_raw_public_keys(&self) -> bool {
        true
    }
}

#[derive(Debug)]
struct AnyClientKey {
    algorithms: WebPkiSupportedAlgorithms,
}

impl ClientCertVerifier for AnyClientKey {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        if intermediates.is_empty() {
            Ok(ClientCertVerified::assertion())
        } else {
            Err(Error::InvalidCertificate(CertificateError::BadEncoding))
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(tls12_refused())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_with_raw_key(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }

    fn requires_raw_public_keys(&self) -> bool {
        true
    }
}
