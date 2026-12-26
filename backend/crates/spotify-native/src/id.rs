use crate::error::{Error, Result};
use std::fmt;

const BASE62_DIGITS: &[u8; 62] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";

#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SpotifyId {
    pub id: u128,
}

impl SpotifyId {
    pub fn from_raw(src: &[u8]) -> Result<Self> {
        let bytes: [u8; 16] = src
            .try_into()
            .map_err(|_| Error::invalid_argument("Spotify ID must be 16 bytes"))?;
        Ok(Self {
            id: u128::from_be_bytes(bytes),
        })
    }

    pub fn from_base16(src: &str) -> Result<Self> {
        if src.len() != 32 {
            return Err(Error::invalid_argument(
                "Base16 Spotify ID must be 32 chars",
            ));
        }
        let id = u128::from_str_radix(src, 16)
            .map_err(|_| Error::invalid_argument("Invalid hex Spotify ID"))?;
        Ok(Self { id })
    }

    pub fn from_base62(src: &str) -> Result<Self> {
        if src.len() != 22 {
            return Err(Error::invalid_argument(
                "Base62 Spotify ID must be 22 chars",
            ));
        }
        let mut acc: u128 = 0;
        for &c in src.as_bytes() {
            let digit = match c {
                b'0'..=b'9' => c - b'0',
                b'a'..=b'z' => c - b'a' + 10,
                b'A'..=b'Z' => c - b'A' + 36,
                _ => return Err(Error::invalid_argument("Invalid base62 character")),
            } as u128;
            acc = acc
                .checked_mul(62)
                .and_then(|v| v.checked_add(digit))
                .ok_or_else(|| Error::invalid_argument("Base62 Spotify ID overflow"))?;
        }
        Ok(Self { id: acc })
    }

    pub fn to_raw(self) -> [u8; 16] {
        self.id.to_be_bytes()
    }

    pub fn to_base16(self) -> String {
        format!("{:032x}", self.id)
    }

    pub fn to_base62(self) -> String {
        let mut dst = [0u8; 22];
        let mut n = self.id;
        for slot in dst.iter_mut().rev() {
            *slot = BASE62_DIGITS[(n % 62) as usize];
            n /= 62;
        }
        String::from_utf8(dst.to_vec()).expect("BASE62_DIGITS are ASCII")
    }
}

impl fmt::Debug for SpotifyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_base62())
    }
}

impl fmt::Display for SpotifyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_base62())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct FileId(pub [u8; 20]);

impl FileId {
    pub fn from_raw(src: &[u8]) -> Result<Self> {
        let bytes: [u8; 20] = src
            .try_into()
            .map_err(|_| Error::invalid_argument("FileId must be 20 bytes"))?;
        Ok(Self(bytes))
    }

    pub fn to_base16(self) -> String {
        hex::encode(self.0)
    }
}

impl fmt::Debug for FileId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_base16())
    }
}

impl fmt::Display for FileId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_base16())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SpotifyUri {
    Track { id: SpotifyId },
    Album { id: SpotifyId },
    Artist { id: SpotifyId },
    Playlist { id: SpotifyId, user: Option<String> },
    Show { id: SpotifyId },
    Episode { id: SpotifyId },
}

impl SpotifyUri {
    pub fn from_uri(uri: &str) -> Result<Self> {
        let parts: Vec<&str> = uri.split(':').collect();
        if parts.len() == 3 && parts[0] == "spotify" {
            let id = SpotifyId::from_base62(parts[2])?;
            return match parts[1] {
                "track" => Ok(Self::Track { id }),
                "album" => Ok(Self::Album { id }),
                "artist" => Ok(Self::Artist { id }),
                "playlist" => Ok(Self::Playlist { id, user: None }),
                "show" => Ok(Self::Show { id }),
                "episode" => Ok(Self::Episode { id }),
                _ => Err(Error::invalid_argument(format!(
                    "Unsupported Spotify URI type: {uri}"
                ))),
            };
        }
        if parts.len() == 5 && parts[0] == "spotify" && parts[1] == "user" && parts[3] == "playlist"
        {
            let id = SpotifyId::from_base62(parts[4])?;
            return Ok(Self::Playlist {
                id,
                user: Some(parts[2].to_string()),
            });
        }
        Err(Error::invalid_argument(format!(
            "Invalid Spotify URI: {uri}"
        )))
    }

    pub fn id(&self) -> SpotifyId {
        match *self {
            Self::Track { id }
            | Self::Album { id }
            | Self::Artist { id }
            | Self::Playlist { id, .. }
            | Self::Show { id }
            | Self::Episode { id } => id,
        }
    }

    pub fn to_id(&self) -> String {
        self.id().to_base62()
    }

    pub fn to_uri(&self) -> String {
        match self {
            Self::Track { id } => format!("spotify:track:{}", id.to_base62()),
            Self::Album { id } => format!("spotify:album:{}", id.to_base62()),
            Self::Artist { id } => format!("spotify:artist:{}", id.to_base62()),
            Self::Playlist { id, .. } => format!("spotify:playlist:{}", id.to_base62()),
            Self::Show { id } => format!("spotify:show:{}", id.to_base62()),
            Self::Episode { id } => format!("spotify:episode:{}", id.to_base62()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base62_and_raw_round_trip() {
        let b62 = "4cOdK2wGLETKBW3PvgPWqT";
        let id = SpotifyId::from_base62(b62).expect("valid base62");
        assert_eq!(id.to_base62(), b62);
        let from_raw = SpotifyId::from_raw(&id.to_raw()).expect("valid raw");
        assert_eq!(id, from_raw);
        let from_hex = SpotifyId::from_base16(&id.to_base16()).expect("valid hex");
        assert_eq!(id, from_hex);
    }

    #[test]
    fn spotify_uri_round_trip() {
        let uri = "spotify:track:4cOdK2wGLETKBW3PvgPWqT";
        let parsed = SpotifyUri::from_uri(uri).expect("valid uri");
        assert_eq!(parsed.to_uri(), uri);
        assert_eq!(parsed.to_id(), "4cOdK2wGLETKBW3PvgPWqT");

        let legacy = "spotify:user:spotify:playlist:37i9dQZF1DXcBWIGoYBM5M";
        let pl = SpotifyUri::from_uri(legacy).expect("valid legacy playlist");
        assert_eq!(pl.to_uri(), "spotify:playlist:37i9dQZF1DXcBWIGoYBM5M");
    }
}
