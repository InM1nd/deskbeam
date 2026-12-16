//! Protocol §2.3: `hmac = HMAC-SHA256(key = UTF8(sharedSecret), message = UTF8(nonce))`, lowercase hex.

use hmac::{Hmac, Mac};
use sha2::Sha256;

/// The key is the UTF-8 bytes of the 64-char hex secret itself, NOT its hex-decoded bytes.
pub fn hmac_hex(shared_secret: &str, nonce: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(shared_secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(nonce.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// True for a 64-char lowercase hex string (sharedSecret / nonce / hmac format).
pub fn is_hex64(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc4231_case_2() {
        // key "Jefe", data "what do ya want for nothing?"
        assert_eq!(
            hmac_hex("Jefe", "what do ya want for nothing?"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn uses_utf8_of_hex_secret_not_decoded_bytes() {
        let secret = "a".repeat(64);
        let nonce = "0".repeat(64);
        let h = hmac_hex(&secret, &nonce);
        assert!(is_hex64(&h));
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(nonce.as_bytes());
        assert_eq!(h, hex::encode(mac.finalize().into_bytes()));
    }

    #[test]
    fn hex64_validation() {
        assert!(is_hex64(&"0123456789abcdef".repeat(4)));
        assert!(!is_hex64(&"0123456789ABCDEF".repeat(4)));
        assert!(!is_hex64("abc"));
        assert!(!is_hex64(&"g".repeat(64)));
    }
}
