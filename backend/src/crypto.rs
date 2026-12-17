use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD},
};
use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{ApiResult, App, Error};

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Encrypted {
    version: u8,
    iv: String,
    ciphertext: String,
}

pub(crate) fn master_key(value: &str) -> Option<[u8; 32]> {
    let compact: String = value
        .chars()
        .filter(|ch| !ch.is_ascii_whitespace())
        .collect();
    decode_base64(&compact)
        .or_else(|| URL_SAFE.decode(&compact).ok())
        .or_else(|| URL_SAFE_NO_PAD.decode(&compact).ok())?
        .try_into()
        .ok()
}

fn decode_base64(value: &str) -> Option<Vec<u8>> {
    STANDARD
        .decode(value)
        .or_else(|_| STANDARD_NO_PAD.decode(value))
        .ok()
}

pub(crate) fn random<const N: usize>() -> Result<[u8; N], ring::error::Unspecified> {
    let mut bytes = [0; N];
    SystemRandom::new().fill(&mut bytes)?;
    Ok(bytes)
}

fn key(master: &[u8; 32], context: &str) -> Result<LessSafeKey, ring::error::Unspecified> {
    let hmac = hmac::Key::new(hmac::HMAC_SHA256, master);
    let derived = hmac::sign(&hmac, context.as_bytes());
    UnboundKey::new(&AES_256_GCM, derived.as_ref()).map(LessSafeKey::new)
}

impl App {
    pub(crate) fn seal<T: Serialize>(
        &self,
        value: &T,
        id: &str,
        epoch: i64,
    ) -> ApiResult<Encrypted> {
        let master = self.vault_key.as_ref().ok_or_else(missing_key)?;
        seal(master, value, id, epoch)
            .ok_or_else(|| Error::unavailable("Не удалось зашифровать данные."))
    }

    pub(crate) fn open<T: DeserializeOwned>(
        &self,
        value: Encrypted,
        id: &str,
        epoch: i64,
    ) -> ApiResult<T> {
        let master = self.vault_key.as_ref().ok_or_else(missing_key)?;
        open(master, value, id, epoch)
            .ok_or_else(|| Error::unavailable("Не удалось расшифровать данные."))
    }
}

fn missing_key() -> Error {
    Error::unavailable("Серверное хранилище ещё не настроено")
}

fn seal<T: Serialize>(master: &[u8; 32], value: &T, id: &str, epoch: i64) -> Option<Encrypted> {
    let context = format!("shared-vault:{id}:{epoch}");
    let iv = random::<12>().ok()?;
    let mut ciphertext = serde_json::to_vec(value).ok()?;
    key(master, &context)
        .ok()?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(iv),
            Aad::from(context.as_bytes()),
            &mut ciphertext,
        )
        .ok()?;
    Some(Encrypted {
        version: 1,
        iv: STANDARD.encode(iv),
        ciphertext: STANDARD.encode(ciphertext),
    })
}

fn open<T: DeserializeOwned>(
    master: &[u8; 32],
    value: Encrypted,
    id: &str,
    epoch: i64,
) -> Option<T> {
    if value.version != 1 {
        return None;
    }
    let context = format!("shared-vault:{id}:{epoch}");
    let iv = decode_base64(&value.iv)?.try_into().ok()?;
    let mut ciphertext = decode_base64(&value.ciphertext)?;
    let plaintext = key(master, &context)
        .ok()?
        .open_in_place(
            Nonce::assume_unique_for_key(iv),
            Aad::from(context.as_bytes()),
            &mut ciphertext,
        )
        .ok()?;
    serde_json::from_slice(plaintext).ok()
}

pub(crate) fn open_legacy<T: DeserializeOwned>(
    user: &str,
    password: &str,
    salt: &str,
    value: &Encrypted,
) -> Option<T> {
    let salt = decode_base64(salt)?;
    let nonce = decode_base64(&value.iv)?.try_into().ok()?;
    let mut ciphertext = decode_base64(&value.ciphertext)?;
    let mut derived = zeroize::Zeroizing::new([0u8; 32]);
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA256,
        std::num::NonZeroU32::new(600_000).unwrap(),
        &salt,
        password.as_bytes(),
        derived.as_mut(),
    );
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, derived.as_ref()).ok()?);
    let plaintext = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(user.as_bytes()),
            &mut ciphertext,
        )
        .ok()?;
    serde_json::from_slice(plaintext).ok()
}

impl App {
    pub(crate) fn vault_hash(&self, value: &str) -> ApiResult<String> {
        use std::fmt::Write;
        let master = self.vault_key.as_ref().ok_or_else(missing_key)?;
        let key = hmac::Key::new(hmac::HMAC_SHA256, master);
        let tag = hmac::sign(&key, value.as_bytes());
        let mut digest = String::with_capacity(64);
        for byte in tag.as_ref() {
            write!(digest, "{byte:02x}").expect("writing to a string");
        }
        Ok(digest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_existing_node_envelopes_and_rejects_other_contexts() {
        let legacy = || Encrypted {
            version: 1,
            iv: "FRUVFRUVFRUVFRUV".into(),
            ciphertext: "dWHzuTf9/PeSrv8ZLoCsAtvtbA6j02H7zBVaHcahDQTnTAnGoEBLd6s=".into(),
        };
        let key = [42; 32];
        assert_eq!(
            open::<String>(&key, legacy(), "password-reset:test-hash", 1).as_deref(),
            Some("Тестовый код")
        );
        assert!(open::<String>(&key, legacy(), "password-reset:other-hash", 1).is_none());
        assert!(open::<String>(&key, legacy(), "password-reset:test-hash", 2).is_none());
    }
}
