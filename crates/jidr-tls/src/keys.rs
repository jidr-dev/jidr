//! Key files and pins.

use std::fmt;
use std::io::Write;
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use aws_lc_rs::encoding::AsDer;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair as _};
use jidr_core::{JidrError, JidrResult};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::sign::SigningKey;
use sha2::{Digest, Sha256};

/// An ECDSA P-256 key pair: its PKCS#8 v1 document and its public key as
/// SubjectPublicKeyInfo DER. `Debug` shows only the pin.
#[derive(Clone)]
pub struct KeyPair {
    pkcs8: Vec<u8>,
    spki: Vec<u8>,
}

impl KeyPair {
    /// A fresh key pair.
    pub fn generate() -> JidrResult<Self> {
        let pair = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_ASN1_SIGNING)
            .map_err(|_| JidrError::unexpected("cannot generate a TLS key"))?;
        let pkcs8 = pair
            .to_pkcs8v1()
            .map_err(|_| JidrError::unexpected("cannot encode the new TLS key"))?;
        Self::from_pair(&pair, pkcs8.as_ref().to_vec())
    }

    /// The key pair in a PKCS#8 document (as [`KeyPair::load_or_create`]
    /// writes it).
    pub fn from_pkcs8(der: &[u8]) -> JidrResult<Self> {
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, der)
            .map_err(|_| JidrError::usage("not an ECDSA P-256 key in PKCS#8 form"))?;
        Self::from_pair(&pair, der.to_vec())
    }

    fn from_pair(pair: &EcdsaKeyPair, pkcs8: Vec<u8>) -> JidrResult<Self> {
        let spki = pair
            .public_key()
            .as_der()
            .map_err(|_| JidrError::unexpected("cannot encode a TLS public key"))?;
        Ok(Self {
            pkcs8,
            spki: spki.as_ref().to_vec(),
        })
    }

    /// Loads the key at `path`, or creates it: the file is written with mode
    /// `0600` and its folder created with mode `0700` (on Unix). A key file
    /// that group or others can open is refused with `usage`.
    pub fn load_or_create(path: &Path) -> JidrResult<Self> {
        match std::fs::metadata(path) {
            Ok(_) => Self::load(path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::create(path),
            Err(e) => Err(io_error("cannot read the TLS key", path, &e)),
        }
    }

    fn load(path: &Path) -> JidrResult<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let meta = std::fs::metadata(path)
                .map_err(|e| io_error("cannot read the TLS key", path, &e))?;
            if meta.permissions().mode() & 0o077 != 0 {
                return Err(JidrError::usage(format!(
                    "the TLS key {} can be opened by other users; run `chmod 600 {}`",
                    path.display(),
                    path.display()
                )));
            }
        }
        let der = std::fs::read(path).map_err(|e| io_error("cannot read the TLS key", path, &e))?;
        Self::from_pkcs8(&der).map_err(|_| {
            JidrError::usage(format!(
                "the TLS key {} is not an ECDSA P-256 key in PKCS#8 form; move it away to create a new one",
                path.display()
            ))
        })
    }

    /// Writes a new key next to `path` and links it into place, so a
    /// concurrent `load_or_create` never reads half a file and the first
    /// writer wins.
    fn create(path: &Path) -> JidrResult<Self> {
        Self::create_with(path, |from, to| std::fs::hard_link(from, to))
    }

    /// [`create`](Self::create), placing the file with `link`. A folder
    /// without hard links (FAT, exFAT, some network folders) gets the file
    /// written in place instead, still only if it doesn't exist yet.
    fn create_with(
        path: &Path,
        link: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
    ) -> JidrResult<Self> {
        let key = Self::generate()?;
        let dir = path.parent().unwrap_or(Path::new("."));
        create_private_dir(dir)?;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        let tmp = dir.join(format!(
            ".{}.{}.{}.tmp",
            name.as_deref().unwrap_or("key"),
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        // A leftover of a crashed process that had the same id.
        let _ = std::fs::remove_file(&tmp);
        let written = write_private_file(&tmp, &key.pkcs8);
        let linked = match written {
            Ok(()) => link(&tmp, path),
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(io_error("cannot write the TLS key", path, &e));
            }
        };
        // Best effort: the temporary name is this call's own.
        let _ = std::fs::remove_file(&tmp);
        let placed = match linked {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
                let direct = write_private_file(path, &key.pkcs8);
                if let Err(e) = &direct
                    && e.kind() != std::io::ErrorKind::AlreadyExists
                {
                    // Created here and not written whole (or never created).
                    let _ = std::fs::remove_file(path);
                }
                direct
            }
            other => other,
        };
        match placed {
            Ok(()) => Ok(key),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Self::load(path),
            Err(e) => Err(io_error("cannot write the TLS key", path, &e)),
        }
    }

    /// The public key as SubjectPublicKeyInfo DER (`PublicKeyX509Der`): what
    /// a peer sees during the handshake.
    pub fn spki_der(&self) -> &[u8] {
        &self.spki
    }

    /// The pin of the public key.
    pub fn pin(&self) -> Pin {
        Pin::of(&self.spki)
    }

    /// The private key as rustls signs with it, through the aws-lc-rs
    /// provider's key loader.
    pub fn signing_key(&self) -> JidrResult<Arc<dyn SigningKey>> {
        let der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.pkcs8.clone()));
        rustls::crypto::aws_lc_rs::default_provider()
            .key_provider
            .load_private_key(der)
            .map_err(|_| JidrError::unexpected("the TLS provider refused the key"))
    }
}

impl fmt::Debug for KeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyPair")
            .field("pin", &self.pin())
            .finish_non_exhaustive()
    }
}

fn io_error(what: &str, path: &Path, e: &std::io::Error) -> JidrError {
    JidrError::unexpected(format!("{what} {}: {e}", path.display()))
}

/// Creates `dir` and its missing parents with mode `0700` on Unix (on
/// Windows they rely on the user profile's permissions). An existing folder
/// is left as it is.
pub fn create_private_dir(dir: &Path) -> JidrResult<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .map_err(|e| io_error("cannot create the folder", dir, &e))
}

fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// The SHA-256 of a public key's SubjectPublicKeyInfo DER, written
/// `sha256:<64 hex>`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Pin([u8; 32]);

impl Pin {
    const PREFIX: &'static str = "sha256:";

    /// The pin of `spki` (SubjectPublicKeyInfo DER).
    pub fn of(spki: &[u8]) -> Self {
        Self(Sha256::digest(spki).into())
    }

    /// Parses `sha256:<64 hex>`.
    pub fn parse(s: &str) -> JidrResult<Self> {
        let bad = || JidrError::usage(format!("`{s}` is not a key pin (sha256:<64 hex digits>)"));
        let hex = s.strip_prefix(Self::PREFIX).ok_or_else(bad)?;
        Self::from_hex(hex).ok_or_else(bad)
    }

    /// The pin from its 64 hex digits, without the `sha256:` prefix.
    pub(crate) fn from_hex(hex: &str) -> Option<Self> {
        let mut bytes = [0u8; 32];
        hex::decode_to_slice(hex, &mut bytes).ok()?;
        Some(Self(bytes))
    }

    /// The 32 bytes of the digest.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for Pin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", Self::PREFIX, hex::encode(self.0))
    }
}

impl fmt::Debug for Pin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Pin({self})")
    }
}

impl FromStr for Pin {
    type Err = JidrError;

    fn from_str(s: &str) -> JidrResult<Self> {
        Self::parse(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jidr_core::ErrorCode;

    #[test]
    fn pins_round_trip_and_reject_garbage() {
        let key = KeyPair::generate().unwrap();
        let pin = key.pin();
        let text = pin.to_string();
        assert!(text.starts_with("sha256:"));
        assert_eq!(text.len(), 7 + 64);
        assert_eq!(Pin::parse(&text).unwrap(), pin);
        assert_eq!(text.parse::<Pin>().unwrap(), pin);
        for bad in [
            "",
            "sha256:",
            "sha1:00",
            &text[7..],
            &text[..70],
            "sha256:zz",
        ] {
            assert_eq!(Pin::parse(bad).unwrap_err().code, ErrorCode::Usage, "{bad}");
        }
    }

    #[test]
    fn two_keys_have_two_pins_and_debug_hides_the_private_key() {
        let a = KeyPair::generate().unwrap();
        let b = KeyPair::generate().unwrap();
        assert_ne!(a.pin(), b.pin());
        let debug = format!("{a:?}");
        assert!(debug.contains(&a.pin().to_string()), "{debug}");
        assert!(!debug.contains(&hex::encode(&a.pkcs8)), "{debug}");
    }

    #[test]
    fn load_or_create_keeps_the_same_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tls").join("server.key");
        let first = KeyPair::load_or_create(&path).unwrap();
        let second = KeyPair::load_or_create(&path).unwrap();
        assert_eq!(first.pin(), second.pin());
        assert_eq!(first.spki_der(), second.spki_der());
        assert_eq!(
            KeyPair::from_pkcs8(&std::fs::read(&path).unwrap())
                .unwrap()
                .pin(),
            first.pin()
        );
        assert!(first.signing_key().is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn load_or_create_writes_private_files_and_refuses_open_ones() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tls").join("client.key");
        KeyPair::load_or_create(&path).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&dir.path().join("tls")), 0o700);

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let err = KeyPair::load_or_create(&path).unwrap_err();
        assert_eq!(err.code, ErrorCode::Usage);
        assert!(err.message.contains("chmod 600"), "{}", err.message);
    }

    /// Platform P3-3: a folder without hard links still gets its key,
    /// written in place, and a second call loads it.
    #[test]
    fn a_folder_without_hard_links_gets_the_key_written_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tls").join("client.key");
        let unsupported = |_: &Path, _: &Path| -> std::io::Result<()> {
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "no hard links here",
            ))
        };
        let first = KeyPair::create_with(&path, unsupported).unwrap();
        assert_eq!(KeyPair::load_or_create(&path).unwrap().pin(), first.pin());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        // No temporary file is left behind.
        let left: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, [std::ffi::OsString::from("client.key")]);
        // Another writer that lost the race loads the first key.
        let second = KeyPair::create_with(&path, unsupported).unwrap();
        assert_eq!(second.pin(), first.pin());
    }

    #[test]
    fn a_file_that_is_not_a_key_is_usage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.key");
        std::fs::write(&path, b"not a key").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert_eq!(
            KeyPair::load_or_create(&path).unwrap_err().code,
            ErrorCode::Usage
        );
    }
}
