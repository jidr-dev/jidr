#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Handshakes between `server_config` and `client_config` over an in-memory
//! pipe (D57).

use std::sync::Arc;
use std::time::Duration;

use jidr_tls::{ALPN, KeyPair, Pin, client_config, is_pin_mismatch, peer_pin, server_config};
use rustls::client::ResolvesClientCert;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::server::AlwaysResolvesServerRawPublicKeys;
use rustls::sign::CertifiedKey;
use rustls::{ClientConfig, ServerConfig, SignatureScheme};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::{TlsAcceptor, TlsConnector};

struct Outcome {
    /// The client's pin as the server saw it, or the server's error.
    server: std::io::Result<Option<Pin>>,
    /// The server's pin as the client saw it, or the client's error.
    client: std::io::Result<Option<Pin>>,
}

/// Runs one handshake, then a one-byte exchange each way so that a server
/// that refuses the client's key is noticed by both sides.
async fn handshake(server: Arc<ServerConfig>, client: Arc<ClientConfig>) -> Outcome {
    let (server_io, client_io) = tokio::io::duplex(64 * 1024);
    let accept = async move {
        let mut tls = TlsAcceptor::from(server).accept(server_io).await?;
        assert_eq!(tls.get_ref().1.alpn_protocol(), Some(ALPN));
        let pin = peer_pin(tls.get_ref().1);
        let mut byte = [0u8; 1];
        tls.read_exact(&mut byte).await?;
        tls.write_all(&byte).await?;
        tls.flush().await?;
        Ok::<_, std::io::Error>(pin)
    };
    let connect = async move {
        let name = ServerName::try_from("jidr").unwrap();
        let mut tls = TlsConnector::from(client).connect(name, client_io).await?;
        let pin = peer_pin(tls.get_ref().1);
        tls.write_all(b"j").await?;
        tls.flush().await?;
        let mut byte = [0u8; 1];
        tls.read_exact(&mut byte).await?;
        Ok::<_, std::io::Error>(pin)
    };
    let (server, client) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(accept, connect)
    })
    .await
    .expect("the handshake hung");
    Outcome { server, client }
}

#[tokio::test]
async fn a_client_and_a_server_see_each_others_pins() {
    let server_key = KeyPair::generate().unwrap();
    let client_key = KeyPair::generate().unwrap();
    let out = handshake(
        server_config(&server_key).unwrap(),
        client_config(&client_key, server_key.pin()).unwrap(),
    )
    .await;
    assert_eq!(out.server.unwrap(), Some(client_key.pin()));
    assert_eq!(out.client.unwrap(), Some(server_key.pin()));
}

#[tokio::test]
async fn a_wrong_expected_pin_fails_the_client() {
    let server_key = KeyPair::generate().unwrap();
    let client_key = KeyPair::generate().unwrap();
    let other = KeyPair::generate().unwrap();
    let out = handshake(
        server_config(&server_key).unwrap(),
        client_config(&client_key, other.pin()).unwrap(),
    )
    .await;
    let err = out.client.unwrap_err();
    assert!(is_pin_mismatch(&err), "{err}");
    assert!(out.server.is_err());
}

#[tokio::test]
async fn a_server_with_the_pinned_key_but_another_private_key_fails_the_client() {
    let pinned = KeyPair::generate().unwrap();
    let impostor = KeyPair::generate().unwrap();
    let client_key = KeyPair::generate().unwrap();
    // The impostor presents the pinned public key but can only sign with its own.
    let mut server = (*server_config(&impostor).unwrap()).clone();
    let lying = CertifiedKey::new(
        vec![CertificateDer::from(pinned.spki_der().to_vec())],
        impostor.signing_key().unwrap(),
    );
    server.cert_resolver = Arc::new(AlwaysResolvesServerRawPublicKeys::new(Arc::new(lying)));
    let out = handshake(
        Arc::new(server),
        client_config(&client_key, pinned.pin()).unwrap(),
    )
    .await;
    let err = out.client.unwrap_err();
    assert!(!is_pin_mismatch(&err), "{err}");
    assert!(out.server.is_err());
}

/// A client that has no key to present.
#[derive(Debug)]
struct NoKey;

impl ResolvesClientCert for NoKey {
    fn resolve(&self, _: &[&[u8]], _: &[SignatureScheme]) -> Option<Arc<CertifiedKey>> {
        None
    }

    fn only_raw_public_keys(&self) -> bool {
        true
    }

    fn has_certs(&self) -> bool {
        false
    }
}

#[tokio::test]
async fn a_client_without_a_key_fails_the_server() {
    let server_key = KeyPair::generate().unwrap();
    let client_key = KeyPair::generate().unwrap();
    let mut client = (*client_config(&client_key, server_key.pin()).unwrap()).clone();
    client.client_auth_cert_resolver = Arc::new(NoKey);
    let out = handshake(server_config(&server_key).unwrap(), Arc::new(client)).await;
    assert!(out.server.is_err());
    assert!(out.client.is_err());
}
