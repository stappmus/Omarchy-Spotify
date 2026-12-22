use url::Url;

const APPROVED_EXACT_HOSTS: &[&str] = &[
    "i.scdn.co",
    "mosaic.scdn.co",
    "wrapped-images.spotifycdn.com",
    "seeded-session-images.scdn.co",
    "pickasso.spotifycdn.com",
    "newjams-images.scdn.co",
    "dailymix-images.scdn.co",
    "lineup-images.scdn.co",
    "thisis-images.spotifycdn.com",
    "t.scdn.co",
    "charts-images.scdn.co",
    "blend-playlist-covers.spotifycdn.com",
];

/// Builds a canonical Spotify CDN URL from a lowercase/uppercase hex file ID.
pub fn canonical_image_url(hex_id: &str) -> Option<String> {
    let trimmed = hex_id.trim();
    if trimmed.len() < 16 || trimmed.len() > 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!(
        "https://i.scdn.co/image/{}",
        trimmed.to_ascii_lowercase()
    ))
}

/// Validates an artwork URL against approved Spotify HTTPS CDN origins.
/// Rejects credentials, non-default ports, fragments, non-HTTPS schemes, and unknown hosts.
pub fn validate_artwork_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if !is_approved_host(&host) {
        return None;
    }
    if parsed.path().is_empty() || parsed.path() == "/" {
        return None;
    }
    Some(parsed.into())
}

fn is_approved_host(host: &str) -> bool {
    if APPROVED_EXACT_HOSTS.contains(&host) {
        return true;
    }
    // Spotify regional image CDN hosts: image-cdn-ak.spotifycdn.com, image-cdn-fa.spotifycdn.com, etc.
    if let Some(rest) = host.strip_prefix("image-cdn-")
        && let Some(region) = rest.strip_suffix(".spotifycdn.com")
    {
        return !region.is_empty()
            && region.len() <= 16
            && region
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    }
    false
}

/// Validates a Spotify URI like `spotify:track:<base62>` or `spotify:local:...`.
pub fn validate_spotify_uri(raw: &str) -> bool {
    if raw.len() < 10 || raw.len() > 256 || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    let mut parts = raw.split(':');
    if parts.next() != Some("spotify") {
        return false;
    }
    match parts.next() {
        Some("track" | "album" | "artist" | "playlist" | "show" | "episode") => {
            let Some(id) = parts.next() else {
                return false;
            };
            parts.next().is_none()
                && !id.is_empty()
                && id.len() <= 64
                && id.bytes().all(|b| b.is_ascii_alphanumeric())
        }
        Some("user") => {
            let Some(user) = parts.next() else {
                return false;
            };
            if user.is_empty() || user.len() > 128 {
                return false;
            }
            match (parts.next(), parts.next(), parts.next()) {
                (Some("playlist"), Some(id), None) => {
                    !id.is_empty()
                        && id.len() <= 64
                        && id.bytes().all(|b| b.is_ascii_alphanumeric())
                }
                (Some("collection"), None, None) => true,
                _ => false,
            }
        }
        _ => false,
    }
}

/// Validates a base62 Spotify entity ID.
pub fn validate_spotify_id(raw: &str) -> bool {
    !raw.is_empty() && raw.len() <= 64 && raw.bytes().all(|b| b.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_id_builds_https_scdn_url() {
        assert_eq!(
            canonical_image_url("AB67616D0000B2731234567890ABCDEF").as_deref(),
            Some("https://i.scdn.co/image/ab67616d0000b2731234567890abcdef")
        );
        assert!(canonical_image_url("not-hex!").is_none());
        assert!(canonical_image_url("short").is_none());
    }

    #[test]
    fn artwork_allowlist_blocks_untrusted_and_malformed_urls() {
        assert!(validate_artwork_url("https://i.scdn.co/image/ab67616d0000b2731234").is_some());
        assert!(validate_artwork_url("https://image-cdn-ak.spotifycdn.com/image/abc").is_some());
        assert!(validate_artwork_url("http://i.scdn.co/image/abc").is_none());
        assert!(validate_artwork_url("https://evil.example/image/abc").is_none());
        assert!(validate_artwork_url("https://i.scdn.co.evil.test/image/abc").is_none());
        assert!(validate_artwork_url("https://user@i.scdn.co/image/abc").is_none());
        assert!(validate_artwork_url("https://i.scdn.co:8443/image/abc").is_none());
        assert!(validate_artwork_url("https://i.scdn.co/image/abc#frag").is_none());
    }

    #[test]
    fn spotify_uri_validation() {
        assert!(validate_spotify_uri("spotify:track:3d9DChrdc6BOeFsbrZ3Is0"));
        assert!(validate_spotify_uri(
            "spotify:playlist:37i9dQZF1DXcBWIGoYBM5M"
        ));
        assert!(!validate_spotify_uri("https://evil.test"));
        assert!(!validate_spotify_uri("spotify:track:bad/path"));
        assert!(!validate_spotify_uri("spotify:track:abc\n"));
    }
}
