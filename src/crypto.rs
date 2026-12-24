//! Pure-Rust cryptography primitives (zero external dependencies):
//! - OS CSPRNG (`/dev/urandom`, never a weak fallback — H-16)
//! - SHA-256 (FIPS 180-4)
//! - HMAC-SHA256 (RFC 2104)
//! - PBKDF2-HMAC-SHA256 (RFC 2898 / OWASP 600,000 default iterations, bounded max, timing-safe — H-15)
//! - Constant-time byte comparison (`ct_eq` — H-16)
//! - Base64 / Base64URL (RFC 4648), Hex, UUIDv4, PKCE S256.

use std::fs::File;
use std::io::Read;

pub const DEFAULT_PBKDF2_ROUNDS: u32 = 600_000;
pub const MIN_PBKDF2_ROUNDS: u32 = 10_000;
pub const MAX_PBKDF2_ROUNDS: u32 = 2_000_000;

/// Reads cryptographically secure random bytes from the OS CSPRNG (H-16).
pub fn random_bytes(len: usize) -> Result<Vec<u8>, std::io::Error> {
    let mut buf = vec![0u8; len];
    let mut file = File::open("/dev/urandom")?;
    file.read_exact(&mut buf)?;
    Ok(buf)
}

pub fn random_hex(num_bytes: usize) -> Result<String, std::io::Error> {
    Ok(hex_encode(&random_bytes(num_bytes)?))
}

pub fn random_base64url(num_bytes: usize) -> Result<String, std::io::Error> {
    Ok(base64url_encode(&random_bytes(num_bytes)?))
}

pub fn uuid_v4() -> Result<String, std::io::Error> {
    let mut b = random_bytes(16)?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    Ok(format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    ))
}

/// SHA-256 hash (FIPS 180-4).
pub fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(((data.len() + 9 + 63) / 64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for i in 0..8 {
        out[i * 4..i * 4 + 4].copy_from_slice(&h[i].to_be_bytes());
    }
    out
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex_encode(&sha256(data))
}

/// HMAC-SHA256 (RFC 2104).
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let digest = sha256(key);
        k_block[..32].copy_from_slice(&digest);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut i_pad = Vec::with_capacity(64 + msg.len());
    let mut o_pad = Vec::with_capacity(64 + 32);
    for b in k_block {
        i_pad.push(b ^ 0x36);
        o_pad.push(b ^ 0x5c);
    }
    i_pad.extend_from_slice(msg);
    let inner = sha256(&i_pad);
    o_pad.extend_from_slice(&inner);
    sha256(&o_pad)
}

pub fn hmac_sha256_hex(key: &[u8], msg: &[u8]) -> String {
    hex_encode(&hmac_sha256(key, msg))
}

/// Constant-time comparison using SHA-256 digest reduction + XOR accumulator (H-16).
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    let da = sha256(a);
    let db = sha256(b);
    let mut diff: u8 = 0;
    for i in 0..32 {
        diff |= std::hint::black_box(da[i] ^ db[i]);
    }
    // Also verify exact lengths match in constant time relative to equal-length inputs
    let len_diff = a.len() ^ b.len();
    diff == 0 && len_diff == 0
}

/// PBKDF2-HMAC-SHA256 (RFC 2898) producing a 32-byte derived key.
pub fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut msg = Vec::with_capacity(salt.len() + 4);
    msg.extend_from_slice(salt);
    msg.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac_sha256(password, &msg);
    let mut out = u;
    for _ in 1..iterations {
        u = hmac_sha256(password, &u);
        for j in 0..32 {
            out[j] ^= u[j];
        }
    }
    out
}

/// Formats a password hash using PBKDF2-HMAC-SHA256 (`$pbkdf2-sha256$<rounds>$<salt_b64>$<dk_b64>`).
pub fn hash_password(password: &str, rounds: u32) -> Result<String, std::io::Error> {
    let clamped = rounds.clamp(MIN_PBKDF2_ROUNDS, MAX_PBKDF2_ROUNDS);
    let salt = random_bytes(16)?;
    let dk = pbkdf2_hmac_sha256(password.as_bytes(), &salt, clamped);
    Ok(format!(
        "$pbkdf2-sha256${}${}${}",
        clamped,
        base64url_encode(&salt),
        base64url_encode(&dk)
    ))
}

pub fn hash_password_default(password: &str) -> Result<String, std::io::Error> {
    hash_password(password, DEFAULT_PBKDF2_ROUNDS)
}

/// Verifies a password against a stored PBKDF2-HMAC-SHA256 hash in constant time (H-15).
/// Refuses iteration counts outside sane bounds to prevent DoS from tampered hashes.
pub fn verify_password(password: &str, encoded: &str) -> bool {
    let parts: Vec<&str> = encoded.split('$').collect();
    if parts.len() != 5 || !parts[0].is_empty() || parts[1] != "pbkdf2-sha256" {
        return false;
    }
    let rounds: u32 = match parts[2].parse() {
        Ok(r) if (MIN_PBKDF2_ROUNDS..=MAX_PBKDF2_ROUNDS).contains(&r) => r,
        _ => return false,
    };
    let salt = match base64url_decode(parts[3]) {
        Ok(s) if !s.is_empty() => s,
        _ => return false,
    };
    let expected = match base64url_decode(parts[4]) {
        Ok(d) if d.len() == 32 => d,
        _ => return false,
    };
    let derived = pbkdf2_hmac_sha256(password.as_bytes(), &salt, rounds);
    ct_eq(&derived, &expected)
}

/// Whether a stored password hash has fewer rounds than `rounds` (H-15).
pub fn password_needs_rehash(encoded: &str, rounds: u32) -> bool {
    let parts: Vec<&str> = encoded.split('$').collect();
    if parts.len() != 5 || parts[1] != "pbkdf2-sha256" {
        return true;
    }
    match parts[2].parse::<u32>() {
        Ok(r) => r < rounds.clamp(MIN_PBKDF2_ROUNDS, MAX_PBKDF2_ROUNDS),
        Err(_) => true,
    }
}

/// Performs a dummy password verification to equalize timing for unknown users (H-15).
pub fn verify_dummy_password(password: &str, rounds: u32) {
    let clamped = rounds.clamp(MIN_PBKDF2_ROUNDS, MAX_PBKDF2_ROUNDS);
    let _ = std::hint::black_box(pbkdf2_hmac_sha256(
        password.as_bytes(),
        b"lyn-dummy-salt-01",
        clamped,
    ));
}

pub fn pkce_s256_challenge(verifier: &str) -> String {
    base64url_encode(&sha256(verifier.as_bytes()))
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn hex_decode(s: &str) -> Result<Vec<u8>, &'static str> {
    if s.len() % 2 != 0 {
        return Err("odd hex length");
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    for i in (0..bytes.len()).step_by(2) {
        let hi = from_hex_digit(bytes[i]).ok_or("invalid hex")?;
        let lo = from_hex_digit(bytes[i + 1]).ok_or("invalid hex")?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn from_hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn base64_encode(input: &[u8]) -> String {
    base64_encode_alphabet(input, b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/", true)
}

pub fn base64url_encode(input: &[u8]) -> String {
    base64_encode_alphabet(input, b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_", false)
}

fn base64_encode_alphabet(input: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity((input.len() + 2) / 3 * 4);
    let mut i = 0;
    while i + 3 <= input.len() {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8) | (input[i + 2] as u32);
        out.push(alphabet[((n >> 18) & 63) as usize] as char);
        out.push(alphabet[((n >> 12) & 63) as usize] as char);
        out.push(alphabet[((n >> 6) & 63) as usize] as char);
        out.push(alphabet[(n & 63) as usize] as char);
        i += 3;
    }
    let rem = input.len() - i;
    if rem == 1 {
        let n = (input[i] as u32) << 16;
        out.push(alphabet[((n >> 18) & 63) as usize] as char);
        out.push(alphabet[((n >> 12) & 63) as usize] as char);
        if pad {
            out.push('=');
            out.push('=');
        }
    } else if rem == 2 {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8);
        out.push(alphabet[((n >> 18) & 63) as usize] as char);
        out.push(alphabet[((n >> 12) & 63) as usize] as char);
        out.push(alphabet[((n >> 6) & 63) as usize] as char);
        if pad {
            out.push('=');
        }
    }
    out
}

pub fn base64_decode(s: &str) -> Result<Vec<u8>, &'static str> {
    base64_decode_any(s)
}

pub fn base64url_decode(s: &str) -> Result<Vec<u8>, &'static str> {
    base64_decode_any(s)
}

fn base64_decode_any(s: &str) -> Result<Vec<u8>, &'static str> {
    let mut vals = Vec::with_capacity(s.len());
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' => vals.push(b - b'A'),
            b'a'..=b'z' => vals.push(b - b'a' + 26),
            b'0'..=b'9' => vals.push(b - b'0' + 52),
            b'+' | b'-' => vals.push(62),
            b'/' | b'_' => vals.push(63),
            b'=' | b'\r' | b'\n' | b' ' | b'\t' => {}
            _ => return Err("invalid base64 character"),
        }
    }
    let mut out = Vec::with_capacity(vals.len() * 3 / 4);
    let mut i = 0;
    while i + 4 <= vals.len() {
        let n = ((vals[i] as u32) << 18)
            | ((vals[i + 1] as u32) << 12)
            | ((vals[i + 2] as u32) << 6)
            | (vals[i + 3] as u32);
        out.push(((n >> 16) & 0xff) as u8);
        out.push(((n >> 8) & 0xff) as u8);
        out.push((n & 0xff) as u8);
        i += 4;
    }
    let rem = vals.len() - i;
    if rem == 2 {
        let n = ((vals[i] as u32) << 18) | ((vals[i + 1] as u32) << 12);
        out.push(((n >> 16) & 0xff) as u8);
    } else if rem == 3 {
        let n = ((vals[i] as u32) << 18) | ((vals[i + 1] as u32) << 12) | ((vals[i + 2] as u32) << 6);
        out.push(((n >> 16) & 0xff) as u8);
        out.push(((n >> 8) & 0xff) as u8);
    } else if rem == 1 {
        return Err("invalid base64 length");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_and_hmac_rfc_vectors() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // RFC 4231 Test Case 2
        assert_eq!(
            hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn pbkdf2_rfc6070_and_password_roundtrip() {
        let dk = pbkdf2_hmac_sha256(b"password", b"salt", 1);
        assert_eq!(
            hex_encode(&dk),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
        let h = hash_password("s3cret-pass!", 10_000).unwrap();
        assert!(verify_password("s3cret-pass!", &h));
        assert!(!verify_password("wrong", &h));
        assert!(password_needs_rehash(&h, DEFAULT_PBKDF2_ROUNDS) && !password_needs_rehash(&h, 10_000));
    }

    #[test]
    fn constant_time_and_base64url() {
        assert!(ct_eq(b"hello", b"hello"));
        assert!(!ct_eq(b"hello", b"hellO"));
        assert!(!ct_eq(b"hello", b"hell"));
        let enc = base64url_encode(b"lyn-rust!");
        assert_eq!(base64url_decode(&enc).unwrap(), b"lyn-rust!");
    }

    /// The examples of RFC 4648, and texts that are none.
    #[test]
    fn bytes_as_text() {
        for (bytes, text) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy")] {
            assert_eq!((base64_encode(bytes.as_bytes()).as_str(), base64_decode(text).unwrap().as_slice()), (text, bytes.as_bytes()));
            assert_eq!((base64url_encode(bytes.as_bytes()).as_str(), base64url_decode(text.trim_end_matches('=')).unwrap().as_slice()), (text.trim_end_matches('='), bytes.as_bytes()));
        }
        assert_eq!((base64_encode(&[0xfb, 0xff]).as_str(), base64url_encode(&[0xfb, 0xff]).as_str()), ("+/8=", "-_8"));
        assert!(base64_decode("Zm9v!").is_err() && base64_decode("Zm9vY").is_err());
        assert_eq!((hex_encode(&[0, 0xab, 0xff]), hex_decode("00aBfF")), ("00abff".into(), Ok(vec![0, 0xab, 0xff])));
        assert!(hex_decode("abc").is_err() && hex_decode("zz").is_err() && hex_decode("0é").is_err());
        let (a, b) = (uuid_v4().unwrap(), uuid_v4().unwrap());
        assert!(a != b && a.len() == 36 && a.as_bytes()[14] == b'4' && b"89ab".contains(&a.as_bytes()[19]) && a.split('-').map(str::len).eq([8, 4, 4, 4, 12]), "{a}");
    }

    /// A stored hash that isn't whole lets nobody in, and one that would take minutes to check isn't tried.
    #[test]
    fn stored_hashes_that_arent_right() {
        let good = hash_password("tea", 1).unwrap();
        assert!(good.starts_with("$pbkdf2-sha256$10000$") && verify_password("tea", &good), "never fewer rounds than the least");
        let parts: Vec<&str> = good.split('$').collect();
        let of = |rounds: &str, salt: &str, key: &str| format!("$pbkdf2-sha256${rounds}${salt}${key}");
        for bad in ["".into(), "tea".into(), good[1..].into(), good.replace("sha256", "sha1"), of("9999", parts[3], parts[4]), of("4000000000", parts[3], parts[4]), of("x", parts[3], parts[4]), of("10000", "", parts[4]), of("10000", "!", parts[4]), of("10000", parts[3], ""), of("10000", parts[3], &parts[4][..40]), format!("{good}$")] {
            assert!(!verify_password("tea", &bad), "{bad}");
        }
        assert!(password_needs_rehash("tea", 10_000) && password_needs_rehash(&of("x", "a", "b"), 10_000));
    }
}
