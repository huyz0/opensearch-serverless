//! The two Kerberos encryption types this acceptor takes, aes128- and aes256-cts-hmac-sha1-96
//! (RFC 3962 over RFC 3961's simplified profile): key derivation, CBC with ciphertext stealing,
//! and the truncated HMAC-SHA1 checked in constant time
//! ([ADR 0192](../../../../docs/adr/0192-kerberos-by-a-native-ticket-acceptor.md)).

use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit, generic_array::GenericArray};
use ring::hmac;

/// aes128-cts-hmac-sha1-96.
pub const AES128: i32 = 17;
/// aes256-cts-hmac-sha1-96.
pub const AES256: i32 = 18;
/// The AES block.
const BLOCK: usize = 16;
/// The truncated HMAC-SHA1 at the end of every ciphertext.
const MAC: usize = 12;

/// Key usage of a ticket's encrypted part.
pub const USAGE_TICKET: u32 = 2;
/// Key usage of an AP-REQ's authenticator.
pub const USAGE_AP_REQ_AUTHENTICATOR: u32 = 11;

/// The key length of `etype`, if this acceptor takes it.
#[must_use]
pub fn key_len(etype: i32) -> Option<usize> {
    match etype {
        AES128 => Some(16),
        AES256 => Some(32),
        _ => None,
    }
}

// Built on the stack for one call and never stored, so its size does not matter.
#[allow(clippy::large_enum_variant)]
enum Aes {
    A128(aes::Aes128),
    A256(aes::Aes256),
}

impl Aes {
    fn new(key: &[u8]) -> Option<Self> {
        match key.len() {
            16 => aes::Aes128::new_from_slice(key).ok().map(Self::A128),
            32 => aes::Aes256::new_from_slice(key).ok().map(Self::A256),
            _ => None,
        }
    }

    fn encrypt(&self, block: &mut [u8; BLOCK]) {
        let b = GenericArray::from_mut_slice(block);
        match self {
            Self::A128(c) => c.encrypt_block(b),
            Self::A256(c) => c.encrypt_block(b),
        }
    }

    fn decrypt(&self, block: &mut [u8; BLOCK]) {
        let b = GenericArray::from_mut_slice(block);
        match self {
            Self::A128(c) => c.decrypt_block(b),
            Self::A256(c) => c.decrypt_block(b),
        }
    }
}

/// RFC 3961's n-fold of `input` to `out.len()` bytes.
// ARITH: lengths are at most 64 bytes (the callers fold a 5-byte constant to 16 bytes and the
// tests fold short strings); sums are of bytes into a u32 and stay below 2^9 per position.
#[allow(clippy::arithmetic_side_effects)]
pub fn n_fold(input: &[u8], out: &mut [u8]) {
    let (l, n) = (input.len(), out.len());
    if l == 0 || n == 0 {
        return;
    }
    let lcm = l / gcd(l, n) * n;
    out.fill(0);
    let bits = l * 8;
    let mut carry = 0u32;
    for i in (0..lcm).rev() {
        // The byte of the copy that sits at position `i`: copy `i / l` is rotated right by
        // 13 bits per copy.
        let msbit = ((l * 8 - 1) + (((8 * l) + 13) * (i / l)) + ((l - i % l) * 8)) % bits;
        let hi = input[((l - 1) - (msbit >> 3)) % l];
        let lo = input[(l - (msbit >> 3)) % l];
        let byte = (((u32::from(hi) << 8) | u32::from(lo)) >> ((msbit & 7) + 1)) & 0xff;
        let at = i % n;
        carry += u32::from(out[at]) + byte;
        out[at] = (carry & 0xff) as u8;
        carry >>= 8;
    }
    if carry != 0 {
        for at in (0..n).rev() {
            carry += u32::from(out[at]);
            out[at] = (carry & 0xff) as u8;
            carry >>= 8;
        }
    }
}

// ARITH: `%` of positive numbers.
#[allow(clippy::arithmetic_side_effects)]
fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// RFC 3961's DK(base, usage || kind) for AES: the n-folded constant encrypted block by block.
fn derive(base: &[u8], usage: u32, kind: u8) -> Option<Vec<u8>> {
    let aes = Aes::new(base)?;
    let mut constant = [0u8; 5];
    constant[..4].copy_from_slice(&usage.to_be_bytes());
    constant[4] = kind;
    let mut block = [0u8; BLOCK];
    n_fold(&constant, &mut block);
    // ALLOC: one derived key, 16 or 32 bytes.
    let mut key = Vec::with_capacity(base.len());
    while key.len() < base.len() {
        aes.encrypt(&mut block);
        key.extend_from_slice(&block);
    }
    key.truncate(base.len());
    Some(key)
}

/// CBC-CS3 decryption with a zero IV, as RFC 3962 encrypts: the last two blocks swapped and the
/// final one possibly short. `data` is at least one block.
// ARITH: indices are below `data.len()`, which is at least 16 and at most the 64 KiB token.
#[allow(clippy::arithmetic_side_effects)]
fn cts_decrypt(aes: &Aes, data: &mut [u8]) -> Option<()> {
    let len = data.len();
    if len < BLOCK {
        return None;
    }
    if len == BLOCK {
        let block: &mut [u8; BLOCK] = data.try_into().ok()?;
        aes.decrypt(block);
        return Some(());
    }
    // `tail` is the short (or full) last block's length; `last` the start of the full block
    // before it.
    let tail = match len % BLOCK {
        0 => BLOCK,
        t => t,
    };
    let last = len - tail - BLOCK;
    let mut prev = [0u8; BLOCK];
    let mut at = 0;
    while at < last {
        let mut block: [u8; BLOCK] = data[at..at + BLOCK].try_into().ok()?;
        let cipher = block;
        aes.decrypt(&mut block);
        for (b, p) in block.iter_mut().zip(prev) {
            *b ^= p;
        }
        data[at..at + BLOCK].copy_from_slice(&block);
        prev = cipher;
        at += BLOCK;
    }
    let mut d: [u8; BLOCK] = data[last..last + BLOCK].try_into().ok()?;
    aes.decrypt(&mut d);
    let mut before = [0u8; BLOCK];
    before[..tail].copy_from_slice(&data[last + BLOCK..]);
    before[tail..].copy_from_slice(&d[tail..]);
    let mut plain_tail = [0u8; BLOCK];
    for i in 0..tail {
        plain_tail[i] = d[i] ^ before[i];
    }
    let mut p = before;
    aes.decrypt(&mut p);
    for (b, q) in p.iter_mut().zip(prev) {
        *b ^= q;
    }
    data[last..last + BLOCK].copy_from_slice(&p);
    data[last + BLOCK..].copy_from_slice(&plain_tail[..tail]);
    Some(())
}

/// CBC-CS3 encryption with a zero IV; the inverse of [`cts_decrypt`].
// ARITH: as `cts_decrypt`.
#[allow(clippy::arithmetic_side_effects)]
fn cts_encrypt(aes: &Aes, data: &mut [u8]) -> Option<()> {
    let len = data.len();
    if len < BLOCK {
        return None;
    }
    let mut prev = [0u8; BLOCK];
    let full = len.div_ceil(BLOCK);
    // ALLOC: the blocks of one test ticket.
    let mut cipher_blocks: Vec<[u8; BLOCK]> = Vec::with_capacity(full);
    for k in 0..full {
        let mut block = [0u8; BLOCK];
        let end = (k * BLOCK + BLOCK).min(len);
        block[..end - k * BLOCK].copy_from_slice(&data[k * BLOCK..end]);
        for (b, p) in block.iter_mut().zip(prev) {
            *b ^= p;
        }
        aes.encrypt(&mut block);
        prev = block;
        cipher_blocks.push(block);
    }
    if full == 1 {
        data.copy_from_slice(&cipher_blocks[0]);
        return Some(());
    }
    let tail = len - (full - 1) * BLOCK;
    cipher_blocks.swap(full - 2, full - 1);
    let mut at = 0;
    for (k, block) in cipher_blocks.iter().enumerate() {
        let take = if k == full - 1 { tail } else { BLOCK };
        data[at..at + take].copy_from_slice(&block[..take]);
        at += take;
    }
    Some(())
}

fn mac(ki: &[u8], data: &[u8]) -> [u8; MAC] {
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, ki);
    let tag = hmac::sign(&key, data);
    let mut out = [0u8; MAC];
    out.copy_from_slice(&tag.as_ref()[..MAC]);
    out
}

/// Whether two equal-length byte strings are equal, in time independent of where they differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len()
        && std::hint::black_box(a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y))) == 0
}

/// Decrypts `cipher` made with `key` (of `etype`) for `usage`: the plaintext without its
/// confounder, or `None` if the key, length or HMAC is wrong.
#[must_use]
pub fn decrypt(etype: i32, key: &[u8], usage: u32, cipher: &[u8]) -> Option<Vec<u8>> {
    if key_len(etype)? != key.len() || cipher.len() < BLOCK.checked_add(MAC)? {
        return None;
    }
    let ke = derive(key, usage, 0xaa)?;
    let ki = derive(key, usage, 0x55)?;
    let (body, tag) = cipher.split_at(cipher.len().checked_sub(MAC)?);
    // ALLOC: one ticket or authenticator, bounded by the 64 KiB token.
    let mut plain = body.to_vec();
    cts_decrypt(&Aes::new(&ke)?, &mut plain)?;
    if !same(&mac(&ki, &plain), tag) {
        return None;
    }
    plain.drain(..BLOCK);
    Some(plain)
}

/// Encrypts `plain` with `key` (of `etype`) for `usage` behind the 16-byte `confounder`, as a
/// Kerberos peer would: for tests that make tickets.
#[must_use]
pub fn encrypt(
    etype: i32,
    key: &[u8],
    usage: u32,
    confounder: [u8; BLOCK],
    plain: &[u8],
) -> Option<Vec<u8>> {
    if key_len(etype)? != key.len() {
        return None;
    }
    let ke = derive(key, usage, 0xaa)?;
    let ki = derive(key, usage, 0x55)?;
    // ALLOC: one test ticket.
    let mut data = confounder.to_vec();
    data.extend_from_slice(plain);
    let tag = mac(&ki, &data);
    cts_encrypt(&Aes::new(&ke)?, &mut data)?;
    data.extend_from_slice(&tag);
    Some(data)
}

#[cfg(test)]
#[path = "crypto_tests.rs"]
mod tests;
