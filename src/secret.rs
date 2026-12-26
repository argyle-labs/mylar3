use plugin_toolkit::base64;

const PREFIX: &str = "^~$z$";
const SALT_LEN: usize = 8;

pub(crate) fn encode(secret: &str) -> Result<String, getrandom::Error> {
    let mut salt = [0u8; SALT_LEN];
    getrandom::fill(&mut salt)?;
    Ok(encode_with_salt(secret, salt))
}

pub(crate) fn decode(stored: &str) -> Option<String> {
    let mut bytes = base64::base64_decode(stored.strip_prefix(PREFIX)?).ok()?;
    let len = bytes.len().checked_sub(SALT_LEN)?;
    bytes.truncate(len);
    String::from_utf8(bytes).ok()
}

fn encode_with_salt(secret: &str, salt: [u8; SALT_LEN]) -> String {
    let mut bytes = secret.as_bytes().to_vec();
    bytes.extend_from_slice(&salt);
    format!("{PREFIX}{}", base64::base64_encode(&bytes))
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
