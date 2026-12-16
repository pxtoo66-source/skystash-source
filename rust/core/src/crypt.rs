//! Optional file encryption, compatible with the Electron app: AES-256-CTR,
//! any 16-byte-aligned part can be processed on its own.
use aes::cipher::{KeyIvInit, StreamCipher, StreamCipherSeek};
type Ctr = ctr::Ctr128BE<aes::Aes256>;

/// Encrypts or decrypts (same operation) `bytes` sitting at `offset` in the stream.
pub fn crypt_part(key: &[u8; 32], iv: &[u8; 16], offset: u64, bytes: &mut [u8]) {
    let mut c = Ctr::new(key.into(), iv.into());
    c.seek(offset);
    c.apply_keystream(bytes);
}

/// The encryption key from a passphrase and the drive's salt (same as Electron).
pub fn enc_key_from(passphrase: &str, salt: &[u8]) -> [u8; 32] {
    let params = scrypt::Params::new(15, 8, 1, 32).expect("scrypt params");
    let mut key = [0u8; 32];
    scrypt::scrypt(passphrase.as_bytes(), salt, &params, &mut key).expect("scrypt");
    key
}

/// A few bytes that tell a right key from a wrong one without revealing it.
pub fn enc_check(key: &[u8; 32]) -> String {
    use base64::Engine;
    use hmac::Mac;
    let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(key).expect("hmac");
    mac.update(b"skystash-key-check");
    base64::engine::general_purpose::STANDARD.encode(&mac.finalize().into_bytes()[..6])
}

#[cfg(test)]
mod same_as_electron {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    // Reference values made with the Electron app's own formulas (src/tg.js).
    #[test]
    fn key_check_and_part_match_electron() {
        let key = enc_key_from("test-pass", b"0123456789abcdef");
        assert_eq!(hex(&key), "27d50d08264245f25449e37e3527e20761427125439178b8154f2b0e6b9eed22");
        assert_eq!(enc_check(&key), "Bln8y2BO");
        let iv: [u8; 16] = [0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff];
        let mut part = *b"SkyStash part test, 32 bytes!!!!";
        crypt_part(&key, &iv, 512 * 1024, &mut part);
        assert_eq!(hex(&part), "c487615cde9b39f7490206b091a4b56f76043e7867e7ca8fa06721f83f90c5e4");
    }
}
