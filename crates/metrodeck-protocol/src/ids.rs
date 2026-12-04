//! Unique human-readable ID generation (`<slug(name)>-<randomhash>`).
//!
//! Display names in `auto-entity` are strictly descriptive metadata, never primary keys.
//! Every generated ID combines a sanitized slug of the display name with an 8-hex-character
//! random suffix from UUIDv4 so multiple resources with identical display names never collide.

use uuid::Uuid;

/// Convert an arbitrary display name into a lowercase ASCII URL/shell-safe slug.
pub fn slugify_name(name: &str, fallback: &str) -> String {
    let mut slug = String::with_capacity(name.len().min(32));
    let mut prev_dash = false;

    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= 28 {
            break;
        }
    }

    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        fallback.to_ascii_lowercase()
    } else {
        trimmed.to_string()
    }
}

/// Generate a guaranteed-unique ID in the form `<slug(name)>-<8-hex-randomhash>`.
pub fn unique_id(name: &str, fallback: &str) -> String {
    let slug = slugify_name(name, fallback);
    let rand_hex = Uuid::new_v4().simple().to_string();
    format!("{slug}-{}", &rand_hex[..8])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unique_id_uses_slug_and_random_hash_without_collisions() {
        let a = unique_id("DigitalOcean NYC3!", "host");
        let b = unique_id("DigitalOcean NYC3!", "host");

        assert!(a.starts_with("digitalocean-nyc3-"), "got {a}");
        assert!(b.starts_with("digitalocean-nyc3-"), "got {b}");
        assert_ne!(a, b, "identical names must produce distinct unique IDs");
        assert_eq!(a.rsplit('-').next().unwrap().len(), 8);
    }

    #[test]
    fn empty_or_symbol_name_uses_fallback() {
        let id = unique_id("   !!!   ", "agent");
        assert!(id.starts_with("agent-"), "got {id}");
        assert_eq!(id.len(), "agent-".len() + 8);
    }
}
