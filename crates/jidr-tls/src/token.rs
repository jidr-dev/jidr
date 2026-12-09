//! One-time pairing tokens: `jidr-pair-1.<64 hex pin>.<32 hex secret>`.

use std::fmt;
use std::str::FromStr;

use jidr_core::{JidrError, JidrResult};

use crate::keys::Pin;

const PREFIX: &str = "jidr-pair-1.";

/// What `jidr server pair` hands to `jidr remote add --pair`: the server
/// key's pin, which the client checks during the handshake, and a 128-bit
/// secret the client sends inside the verified connection.
///
/// `Display` writes the whole token, secret included, for the owner to copy;
/// `Debug` hides the secret.
#[derive(Clone, PartialEq, Eq)]
pub struct PairToken {
    pub pin: Pin,
    pub secret: [u8; 16],
}

impl PairToken {
    /// A token for `pin` with a fresh random secret.
    pub fn generate(pin: Pin) -> JidrResult<Self> {
        let mut secret = [0u8; 16];
        aws_lc_rs::rand::fill(&mut secret)
            .map_err(|_| JidrError::unexpected("cannot draw a random pairing secret"))?;
        Ok(Self { pin, secret })
    }

    /// Parses a pasted token. Errors are `usage` and never repeat the input,
    /// so a near-miss of a real token isn't echoed into logs.
    pub fn parse(s: &str) -> JidrResult<Self> {
        let rest = s.trim().strip_prefix(PREFIX).ok_or_else(|| {
            JidrError::usage(
                "not a Jidr pairing token: it starts with `jidr-pair-1.`; copy it again from `jidr server pair`",
            )
        })?;
        let malformed = || {
            JidrError::usage(
                "the pairing token is malformed (expected `jidr-pair-1.<64 hex digits>.<32 hex digits>`); copy it again from `jidr server pair`",
            )
        };
        let (pin, secret_hex) = rest.split_once('.').ok_or_else(malformed)?;
        let pin = Pin::from_hex(pin).ok_or_else(malformed)?;
        let mut secret = [0u8; 16];
        hex::decode_to_slice(secret_hex, &mut secret).map_err(|_| malformed())?;
        Ok(Self { pin, secret })
    }
}

impl fmt::Display for PairToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{PREFIX}{}.{}",
            hex::encode(self.pin.as_bytes()),
            hex::encode(self.secret)
        )
    }
}

impl fmt::Debug for PairToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairToken")
            .field("pin", &self.pin)
            .finish_non_exhaustive()
    }
}

impl FromStr for PairToken {
    type Err = JidrError;

    fn from_str(s: &str) -> JidrResult<Self> {
        Self::parse(s)
    }
}

/// Whether two secrets are equal, in time that doesn't depend on where they
/// differ.
pub fn secret_matches(a: &[u8], b: &[u8]) -> bool {
    aws_lc_rs::constant_time::verify_slices_are_equal(a, b).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::KeyPair;
    use jidr_core::ErrorCode;

    fn token() -> PairToken {
        PairToken::generate(KeyPair::generate().unwrap().pin()).unwrap()
    }

    #[test]
    fn tokens_round_trip() {
        let t = token();
        let text = t.to_string();
        assert!(text.starts_with("jidr-pair-1."));
        assert_eq!(text.len(), PREFIX.len() + 64 + 1 + 32);
        assert_eq!(PairToken::parse(&text).unwrap(), t);
        assert_eq!(format!(" {text}\n").parse::<PairToken>().unwrap(), t);
        assert_ne!(token().secret, t.secret);
    }

    #[test]
    fn malformed_tokens_are_usage_without_the_secret() {
        let t = token();
        let pin = hex::encode(t.pin.as_bytes());
        let secret = hex::encode(t.secret);
        let cases = [
            format!("jidr-pair-2.{pin}.{secret}"),
            format!("{pin}.{secret}"),
            format!("jidr-pair-1.{pin}{secret}"),
            format!("jidr-pair-1.{pin}.{}", &secret[..30]),
            format!("jidr-pair-1.{}.{secret}", &pin[..62]),
            format!("jidr-pair-1.{pin}.{}zz", &secret[..30]),
            format!("jidr-pair-1.{pin}.{secret}00"),
            String::new(),
        ];
        for bad in cases {
            let err = PairToken::parse(&bad).unwrap_err();
            assert_eq!(err.code, ErrorCode::Usage, "{bad}");
            assert!(!err.message.contains(&secret[..8]), "{}", err.message);
            assert!(!err.message.contains(&pin[..8]), "{}", err.message);
        }
    }

    #[test]
    fn debug_hides_the_secret() {
        let t = token();
        let debug = format!("{t:?}");
        assert!(!debug.contains(&hex::encode(t.secret)), "{debug}");
        assert!(debug.contains(&t.pin.to_string()), "{debug}");
    }

    #[test]
    fn secrets_match_only_themselves() {
        let t = token();
        assert!(secret_matches(&t.secret, &t.secret));
        let mut other = t.secret;
        other[15] ^= 1;
        assert!(!secret_matches(&t.secret, &other));
        assert!(!secret_matches(&t.secret, &t.secret[..15]));
        assert!(secret_matches(b"same", b"same"));
        assert!(!secret_matches(b"same", b"diff"));
    }
}
