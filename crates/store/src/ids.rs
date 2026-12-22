const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

pub fn ulid() -> String {
    let millis = u64::try_from(jiff::Timestamp::now().as_millisecond()).unwrap_or(0);
    let mut bytes = [0u8; 16];
    bytes[..6].copy_from_slice(&millis.to_be_bytes()[2..]);
    if getrandom::fill(&mut bytes[6..]).is_err() {
        let fallback = u128::from(millis).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        bytes[6..].copy_from_slice(&fallback.to_be_bytes()[6..]);
    }
    crockford(&bytes)
}

fn crockford(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(26);
    let mut accumulator: u32 = 0;
    let mut bits = 0;
    for &byte in bytes {
        accumulator = (accumulator << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(char::from(CROCKFORD[((accumulator >> bits) & 31) as usize]));
        }
        accumulator &= (1 << bits) - 1;
    }
    if bits > 0 {
        out.push(char::from(CROCKFORD[((accumulator << (5 - bits)) & 31) as usize]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_like_the_go_implementation() {
        assert_eq!(crockford(&[0u8; 16]), "00000000000000000000000000");
        assert_eq!(crockford(&[0xff; 16]), "ZZZZZZZZZZZZZZZZZZZZZZZZZW");
        assert_eq!(crockford(&[0x01, 0x8c, 0x7f]), "0667Y");
        let sample = [0x01, 0x93, 0x6a, 0x2b, 0x4c, 0x00, 0xde, 0xad, 0xbe, 0xef, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60];
        assert_eq!(crockford(&sample), "069PMATC03FAVFQF20G30G2GC0");
    }

    #[test]
    fn ulids_are_26_chars_and_time_ordered() {
        let first = ulid();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let second = ulid();
        assert_eq!(first.len(), 26);
        assert!(first.chars().all(|ch| CROCKFORD.contains(&(ch as u8))));
        assert!(first[..10] < second[..10]);
    }
}
