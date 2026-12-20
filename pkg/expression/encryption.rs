//! MySQL encryption builtins (`AES_ENCRYPT` / `AES_DECRYPT`).
//!
//! TiDB follows MySQL: an XOR-derived key, PKCS#7 padding for the block modes
//! (ECB/CBC), and no padding for the stream modes (OFB/CFB);
//! `block_encryption_mode` selects the key size and chaining mode.

use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use aes::{Aes128, Aes192, Aes256};

/// Parsed `block_encryption_mode` (`aes-128-ecb` by default).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BlockEncryptionMode {
    pub key_len: usize,
    pub cipher: CipherMode,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CipherMode {
    Ecb,
    Cbc,
    Ofb,
    Cfb,
}

impl Default for BlockEncryptionMode {
    fn default() -> Self {
        Self {
            key_len: 16,
            cipher: CipherMode::Ecb,
        }
    }
}

impl BlockEncryptionMode {
    /// TiDB `ParseBlockEncryptionMode`; an unknown name falls back to the
    /// default (`aes-128-ecb`).
    pub fn parse(name: &str) -> Self {
        let name = name.trim().to_ascii_lowercase();
        let mut parts = name.split('-');
        let _aes = parts.next();
        let key_len = match parts.next() {
            Some("192") => 24,
            Some("256") => 32,
            _ => 16,
        };
        let cipher = match parts.next() {
            Some("cbc") => CipherMode::Cbc,
            Some("ofb") => CipherMode::Ofb,
            Some("cfb") => CipherMode::Cfb,
            _ => CipherMode::Ecb,
        };
        Self { key_len, cipher }
    }

    /// Whether the mode needs an explicit initialization vector (every mode
    /// except ECB).
    pub fn iv_required(&self) -> bool {
        !matches!(self.cipher, CipherMode::Ecb)
    }

    /// Whether the mode pads its input (block modes only).
    fn padded(&self) -> bool {
        matches!(self.cipher, CipherMode::Ecb | CipherMode::Cbc)
    }
}

/// Why an AES call produced no value (each maps to a NULL or an error in
/// TiDB's `builtinAesEncryptSig` / `builtinAesDecryptSig`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AesError {
    /// An IV mode was called without its IV argument.
    MissingIv,
    /// The supplied IV is shorter than one AES block.
    ShortIv,
    /// Ciphertext is not a whole number of blocks (block modes only).
    CorruptedData,
    /// The PKCS#7 padding does not validate after decryption.
    BadPadding,
}

/// TiDB `DeriveKeyMySQL`: XOR the password bytes into a zeroed key, wrapping
/// around after `len` bytes.
fn derive_key(key: &[u8], len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    let mut idx = 0;
    for byte in key {
        if idx == len {
            idx = 0;
        }
        out[idx] ^= *byte;
        idx += 1;
    }
    out
}

fn xor_block(block: &mut [u8], other: &[u8]) {
    for (a, b) in block.iter_mut().zip(other.iter()) {
        *a ^= *b;
    }
}

/// PKCS#7 pad to the AES block size (TiDB `PKCS7Pad`).
fn pad(data: &[u8]) -> Vec<u8> {
    let pad_len = 16 - (data.len() % 16);
    let mut out = Vec::with_capacity(data.len() + pad_len);
    out.extend_from_slice(data);
    out.extend(std::iter::repeat_n(pad_len as u8, pad_len));
    out
}

/// TiDB `PKCS7Unpad` (strict: every padding byte must match).
fn unpad(data: &[u8]) -> Result<Vec<u8>, AesError> {
    let Some(&pad_len) = data.last() else {
        return Err(AesError::BadPadding);
    };
    let pad_len = pad_len as usize;
    if pad_len == 0 || pad_len > 16 || pad_len > data.len() {
        return Err(AesError::BadPadding);
    }
    if data[data.len() - pad_len..]
        .iter()
        .any(|b| *b as usize != pad_len)
    {
        return Err(AesError::BadPadding);
    }
    Ok(data[..data.len() - pad_len].to_vec())
}

fn encrypt_block(mode: BlockEncryptionMode, key: &[u8], block: &mut [u8]) {
    let key = derive_key(key, mode.key_len);
    match mode.key_len {
        24 => Aes192::new_from_slice(&key)
            .unwrap()
            .encrypt_block(block.into()),
        32 => Aes256::new_from_slice(&key)
            .unwrap()
            .encrypt_block(block.into()),
        _ => Aes128::new_from_slice(&key)
            .unwrap()
            .encrypt_block(block.into()),
    }
}

fn decrypt_block(mode: BlockEncryptionMode, key: &[u8], block: &mut [u8]) {
    let key = derive_key(key, mode.key_len);
    match mode.key_len {
        24 => Aes192::new_from_slice(&key)
            .unwrap()
            .decrypt_block(block.into()),
        32 => Aes256::new_from_slice(&key)
            .unwrap()
            .decrypt_block(block.into()),
        _ => Aes128::new_from_slice(&key)
            .unwrap()
            .decrypt_block(block.into()),
    }
}

/// The 16-byte IV: TiDB truncates a longer one and rejects a shorter one.
fn block_iv(iv: Option<&[u8]>) -> Result<[u8; 16], AesError> {
    let Some(iv) = iv else {
        return Err(AesError::MissingIv);
    };
    if iv.len() < 16 {
        return Err(AesError::ShortIv);
    }
    let mut out = [0u8; 16];
    out.copy_from_slice(&iv[..16]);
    Ok(out)
}

/// OFB keystream: the IV keeps being re-encrypted; plaintext is XORed with it
/// (`aesCryptWithOFB`, no padding and no length constraint).
fn ofb(data: &[u8], key: &[u8], iv: [u8; 16], mode: BlockEncryptionMode) -> Vec<u8> {
    let mut out = data.to_vec();
    let mut feed = iv;
    for chunk in out.chunks_mut(16) {
        encrypt_block(mode, key, &mut feed);
        xor_block(chunk, &feed);
    }
    out
}

/// CFB-128 keystream: each block's ciphertext feeds the next encryption.
/// `decrypt` selects plaintext or ciphertext for the feedback block.
fn cfb(data: &[u8], key: &[u8], iv: [u8; 16], mode: BlockEncryptionMode, decrypt: bool) -> Vec<u8> {
    let mut out = data.to_vec();
    let mut feed = iv;
    for chunk in out.chunks_mut(16) {
        let mut keystream = feed;
        encrypt_block(mode, key, &mut keystream);
        let source: Vec<u8> = if decrypt {
            chunk.to_vec()
        } else {
            let mut plain = chunk.to_vec();
            xor_block(&mut plain, &keystream);
            plain
        };
        xor_block(chunk, &keystream);
        // The next feedback block is the ciphertext (partial blocks are
        // zero-filled past their length, like Go's `cipher.NewCFB*`).
        feed = [0u8; 16];
        let n = source.len().min(16);
        feed[..n].copy_from_slice(&source[..n]);
    }
    out
}

/// `AES_ENCRYPT`: PKCS#7-padded block modes, raw stream modes.
pub fn aes_encrypt(
    data: &[u8],
    key: &[u8],
    iv: Option<&[u8]>,
    mode: BlockEncryptionMode,
) -> Result<Vec<u8>, AesError> {
    if !mode.padded() {
        return Ok(match mode.cipher {
            CipherMode::Ofb => ofb(data, key, block_iv(iv)?, mode),
            _ => cfb(data, key, block_iv(iv)?, mode, false),
        });
    }
    let mut padded = pad(data);
    match mode.cipher {
        CipherMode::Cbc => {
            let mut prev = block_iv(iv)?;
            for block in padded.chunks_mut(16) {
                xor_block(block, &prev);
                encrypt_block(mode, key, block);
                prev.copy_from_slice(block);
            }
        }
        _ => {
            for block in padded.chunks_mut(16) {
                encrypt_block(mode, key, block);
            }
        }
    }
    Ok(padded)
}

/// `AES_DECRYPT`: block modes verify the block size and the PKCS#7 padding
/// (failures are `NULL`); stream modes are the symmetric keystream XOR.
pub fn aes_decrypt(
    data: &[u8],
    key: &[u8],
    iv: Option<&[u8]>,
    mode: BlockEncryptionMode,
) -> Result<Vec<u8>, AesError> {
    if !mode.padded() {
        return Ok(match mode.cipher {
            CipherMode::Ofb => ofb(data, key, block_iv(iv)?, mode),
            _ => cfb(data, key, block_iv(iv)?, mode, true),
        });
    }
    if data.is_empty() || !data.len().is_multiple_of(16) {
        return Err(AesError::CorruptedData);
    }
    let mut out = data.to_vec();
    match mode.cipher {
        CipherMode::Cbc => {
            let mut prev = block_iv(iv)?;
            for block in out.chunks_mut(16) {
                let cipher = block.to_vec();
                decrypt_block(mode, key, block);
                xor_block(block, &prev);
                prev.copy_from_slice(&cipher);
            }
        }
        _ => {
            for block in out.chunks_mut(16) {
                decrypt_block(mode, key, block);
            }
        }
    }
    unpad(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_modes() {
        assert_eq!(
            BlockEncryptionMode::parse("aes-128-ecb"),
            BlockEncryptionMode {
                key_len: 16,
                cipher: CipherMode::Ecb
            }
        );
        assert_eq!(BlockEncryptionMode::parse("AES-256-CBC").key_len, 32);
        assert_eq!(
            BlockEncryptionMode::parse("aes-192-ofb").cipher,
            CipherMode::Ofb
        );
        assert_eq!(
            BlockEncryptionMode::parse("aes-128-cfb").cipher,
            CipherMode::Cfb
        );
    }

    #[test]
    fn encrypt_matches_mysql() {
        // MySQL: `AES_ENCRYPT('a','a')` under the default aes-128-ecb.
        let out = aes_encrypt(b"a", b"a", None, BlockEncryptionMode::default()).unwrap();
        assert_eq!(
            out,
            vec![
                0x7b, 0x20, 0x57, 0x5d, 0xa1, 0x06, 0x75, 0x9d, 0xbd, 0xb1, 0xa3, 0x2e, 0xe2, 0xd9,
                0xa7, 0x74
            ]
        );
    }

    #[test]
    fn ofb_does_not_pad() {
        // TiDB `AES_ENCRYPT('一二三', '123', '1234567890123456')` under
        // `aes-128-ofb` keeps the 9 input bytes.
        let out = aes_encrypt(
            "一二三".as_bytes(),
            b"123",
            Some(b"1234567890123456"),
            BlockEncryptionMode::parse("aes-128-ofb"),
        )
        .unwrap();
        assert_eq!(out.len(), 9);
        assert_eq!(
            out,
            vec![0x65, 0x47, 0x33, 0x46, 0xee, 0x2b, 0xf6, 0x4c, 0xd2]
        );
        let back = aes_decrypt(
            &out,
            b"123",
            Some(b"1234567890123456"),
            BlockEncryptionMode::parse("aes-128-ofb"),
        )
        .unwrap();
        assert_eq!(back, "一二三".as_bytes());
    }

    #[test]
    fn ecb_round_trip_and_bad_padding() {
        let mode = BlockEncryptionMode::default();
        let out = aes_encrypt("一二三".as_bytes(), b"123", None, mode).unwrap();
        assert_eq!(out.len(), 16);
        assert_eq!(
            out,
            vec![
                0xc5, 0x42, 0x79, 0xf3, 0x81, 0xb0, 0x71, 0x0e, 0x14, 0x5e, 0x94, 0x10, 0x6f, 0x03,
                0xc9, 0x4c
            ]
        );
        assert_eq!(
            aes_decrypt(&out, b"123", None, mode).unwrap(),
            "一二三".as_bytes()
        );
        // Clearing the high bit of the last byte breaks the padding.
        let mut corrupt = out.clone();
        *corrupt.last_mut().unwrap() ^= 0x01;
        assert_eq!(
            aes_decrypt(&corrupt, b"123", None, mode),
            Err(AesError::BadPadding)
        );
    }
}
