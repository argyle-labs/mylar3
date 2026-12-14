const PREFIX: &str = "^~$z$";
const SALT_LEN: usize = 8;
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub(crate) fn encode(secret: &str) -> Result<String, getrandom::Error> {
    let mut salt = [0u8; SALT_LEN];
    getrandom::fill(&mut salt)?;
    Ok(encode_with_salt(secret, salt))
}

pub(crate) fn decode(stored: &str) -> Option<String> {
    let mut bytes = base64_decode(stored.strip_prefix(PREFIX)?)?;
    let len = bytes.len().checked_sub(SALT_LEN)?;
    bytes.truncate(len);
    String::from_utf8(bytes).ok()
}

fn encode_with_salt(secret: &str, salt: [u8; SALT_LEN]) -> String {
    let mut bytes = secret.as_bytes().to_vec();
    bytes.extend_from_slice(&salt);
    format!("{PREFIX}{}", base64_encode(&bytes))
}

pub(crate) fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |acc, (i, &b)| acc | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                let sextet = usize::try_from((n >> (18 - 6 * i)) & 63).unwrap_or_default();
                out.push(ALPHABET.get(sextet).map_or('=', |&b| char::from(b)));
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(4) {
        return None;
    }
    let body = s
        .strip_suffix("==")
        .or_else(|| s.strip_suffix('='))
        .unwrap_or(s);
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in body.bytes() {
        let v = u32::try_from(ALPHABET.iter().position(|&a| a == c)?).ok()?;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            let [low, ..] = (acc >> bits).to_le_bytes();
            out.push(low);
        }
    }
    if acc & ((1 << bits) - 1) != 0 {
        return None;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_resalts() {
        for s in [
            "",
            "hunter2",
            "pä$$ wörd=/+",
            "a much longer api key 0123456789",
        ] {
            let stored = encode(s).unwrap();
            assert!(stored.starts_with(PREFIX));
            assert_eq!(decode(&stored).as_deref(), Some(s));
        }
        assert_ne!(encode("hunter2").unwrap(), encode("hunter2").unwrap());
    }

    #[test]
    fn decodes_a_vector_built_by_upstream_algorithm() {
        let stored = "^~$z$aHVudGVyMsOpAQIDBAUGBwg=";
        assert_eq!(decode(stored).as_deref(), Some("hunter2é"));
        assert_eq!(
            encode_with_salt("hunter2é", [1, 2, 3, 4, 5, 6, 7, 8]),
            stored
        );
    }

    #[test]
    fn decodes_a_vector_with_high_salt_bytes() {
        let stored = "^~$z$aHVudGVyMoD/kKCwwNDg";
        let salt = [0x80, 0xff, 0x90, 0xa0, 0xb0, 0xc0, 0xd0, 0xe0];
        assert_eq!(decode(stored).as_deref(), Some("hunter2"));
        assert_eq!(encode_with_salt("hunter2", salt), stored);
    }

    #[test]
    fn a_value_without_the_prefix_is_none() {
        assert_eq!(decode("aHVudGVyMsOpAQIDBAUGBwg="), None);
        assert_eq!(decode("hunter2"), None);
    }

    #[test]
    fn bad_base64_is_none() {
        assert_eq!(decode("^~$z$not base64!"), None);
        assert_eq!(decode("^~$z$aHVudGVyMsOpAQIDBAUGBwg"), None);
    }

    #[test]
    fn valid_base64_shorter_than_the_salt_is_none() {
        assert_eq!(decode("^~$z$AAAA"), None);
    }

    #[test]
    fn non_canonical_trailing_bits_are_none() {
        assert_eq!(decode("^~$z$aHVudGVyMsOpAQIDBAUGBwh="), None);
    }
}
