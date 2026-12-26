//! Short random ID fragments.
//!
//! Many IDs were built as `&Uuid::now_v7().simple().to_string()[..N]`. The first 12 hex digits of a
//! UUIDv7 are its millisecond timestamp, so those prefixes are not random at all: 12 digits repeat
//! within the same millisecond, 8 within ~65 s, 6 within ~4.6 h. Two IDs minted close together
//! collided (an `ask_user` question failing to save was the visible symptom). Take the tail
//! instead: the last 15 hex digits of a UUIDv7 are random.

/// `n` random lowercase hex digits (1..=15) from a fresh UUIDv7's random tail.
pub fn random_hex(n: usize) -> String {
    let n = n.clamp(1, 15);
    let s = uuid::Uuid::now_v7().simple().to_string();
    s[s.len() - n..].to_string()
}

#[cfg(test)]
mod tests {
    use super::random_hex;
    use std::collections::HashSet;

    #[test]
    fn ids_minted_back_to_back_do_not_collide() {
        // The old prefix scheme returned the same value for every ID in one millisecond.
        let ids: HashSet<String> = (0..2000).map(|_| random_hex(12)).collect();
        assert_eq!(ids.len(), 2000);
        assert!(ids.iter().all(|s| s.len() == 12 && s.chars().all(|c| c.is_ascii_hexdigit())));
        assert_eq!(random_hex(8).len(), 8);
    }
}
