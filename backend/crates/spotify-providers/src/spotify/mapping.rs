//! Direct mapping from `spotify_native::proto::metadata` entities to canonical
//! Protocol v2 `MediaItem` structs, using validated canonical CDN artwork URLs.

use spotify_core::artwork::canonical_image_url;
use spotify_core::protocol::{AlbumRef, ArtistRef, MediaItem, MediaKind};
use spotify_native::SpotifyId;
use spotify_native::proto::metadata::{Album, Artist, Episode, Image, Show, Track};

pub fn best_image_url(images: &[Image]) -> String {
    images
        .iter()
        .max_by_key(|img| img.width.unwrap_or(0))
        .and_then(|img| img.file_id.as_deref())
        .and_then(|raw| canonical_image_url(&hex::encode(raw)))
        .unwrap_or_default()
}

fn gid_to_id(gid: Option<&[u8]>) -> String {
    gid.and_then(|g| SpotifyId::from_raw(g).ok())
        .map(|id| id.to_base62())
        .unwrap_or_default()
}

pub fn map_track(track: &Track) -> MediaItem {
    let id = gid_to_id(track.gid.as_deref());
    let artists: Vec<ArtistRef> = track
        .artist
        .iter()
        .map(|a| {
            let aid = gid_to_id(a.gid.as_deref());
            ArtistRef {
                uri: if aid.is_empty() {
                    String::new()
                } else {
                    format!("spotify:artist:{aid}")
                },
                id: aid,
                name: a.name.clone().unwrap_or_default(),
            }
        })
        .collect();
    let subtitle = artists
        .iter()
        .map(|a| a.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let album = track.album.as_ref().map(|alb| {
        let aid = gid_to_id(alb.gid.as_deref());
        AlbumRef {
            uri: if aid.is_empty() {
                String::new()
            } else {
                format!("spotify:album:{aid}")
            },
            id: aid,
            name: alb.name.clone().unwrap_or_default(),
        }
    });
    let covers = track
        .album
        .as_ref()
        .map(|a| {
            if !a.cover.is_empty() {
                a.cover.as_slice()
            } else {
                a.cover_group
                    .as_ref()
                    .map(|g| g.image.as_slice())
                    .unwrap_or(&[])
            }
        })
        .unwrap_or(&[]);
    let year = track
        .album
        .as_ref()
        .and_then(|a| a.date.as_ref())
        .and_then(|d| d.year)
        .unwrap_or(0)
        .max(0);
    MediaItem {
        kind: MediaKind::Track,
        uri: if id.is_empty() {
            String::new()
        } else {
            format!("spotify:track:{id}")
        },
        id,
        name: track.name.clone().unwrap_or_default(),
        subtitle,
        artists,
        album,
        duration_ms: track.duration.unwrap_or(0).max(0) as u32,
        artwork_url: best_image_url(covers),
        playable: true,
        explicit: track.explicit.unwrap_or(false),
        saved: None,
        release_date: format!("{year:04}"),
        ..Default::default()
    }
}

pub fn map_album(album: &Album) -> MediaItem {
    let id = gid_to_id(album.gid.as_deref());
    let artists: Vec<ArtistRef> = album
        .artist
        .iter()
        .map(|a| {
            let aid = gid_to_id(a.gid.as_deref());
            ArtistRef {
                uri: if aid.is_empty() {
                    String::new()
                } else {
                    format!("spotify:artist:{aid}")
                },
                id: aid,
                name: a.name.clone().unwrap_or_default(),
            }
        })
        .collect();
    let subtitle = artists
        .iter()
        .map(|a| a.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let covers = if !album.cover.is_empty() {
        album.cover.as_slice()
    } else {
        album
            .cover_group
            .as_ref()
            .map(|g| g.image.as_slice())
            .unwrap_or(&[])
    };
    let year = album.date.as_ref().and_then(|d| d.year).unwrap_or(0).max(0);
    let track_count: usize = album.disc.iter().map(|d| d.track.len()).sum();
    MediaItem {
        kind: MediaKind::Album,
        uri: if id.is_empty() {
            String::new()
        } else {
            format!("spotify:album:{id}")
        },
        id,
        name: album.name.clone().unwrap_or_default(),
        subtitle,
        artists,
        album: None,
        duration_ms: 0,
        artwork_url: best_image_url(covers),
        playable: true,
        explicit: false,
        saved: None,
        release_date: format!("{year:04}"),
        item_count: track_count as u32,
        ..Default::default()
    }
}

pub fn map_artist(artist: &Artist) -> MediaItem {
    let id = gid_to_id(artist.gid.as_deref());
    let portraits = if !artist.portrait.is_empty() {
        artist.portrait.as_slice()
    } else {
        artist
            .portrait_group
            .as_ref()
            .map(|g| g.image.as_slice())
            .unwrap_or(&[])
    };
    MediaItem {
        kind: MediaKind::Artist,
        uri: if id.is_empty() {
            String::new()
        } else {
            format!("spotify:artist:{id}")
        },
        id,
        name: artist.name.clone().unwrap_or_default(),
        subtitle: "Artist".to_string(),
        artwork_url: best_image_url(portraits),
        playable: true,
        ..Default::default()
    }
}

pub fn map_episode(episode: &Episode) -> MediaItem {
    let id = gid_to_id(episode.gid.as_deref());
    let covers = episode
        .cover_image
        .as_ref()
        .map(|g| g.image.as_slice())
        .unwrap_or(&[]);
    let show_name = episode
        .show
        .as_ref()
        .and_then(|s| s.name.clone())
        .unwrap_or_default();
    let release_date = episode
        .publish_time
        .as_ref()
        .map(|d| {
            format!(
                "{:04}-{:02}-{:02}",
                d.year.unwrap_or(0).max(0),
                d.month.unwrap_or(0).max(0),
                d.day.unwrap_or(0).max(0)
            )
        })
        .unwrap_or_default();
    MediaItem {
        kind: MediaKind::Episode,
        uri: if id.is_empty() {
            String::new()
        } else {
            format!("spotify:episode:{id}")
        },
        id,
        name: episode.name.clone().unwrap_or_default(),
        subtitle: show_name,
        duration_ms: episode.duration.unwrap_or(0).max(0) as u32,
        artwork_url: best_image_url(covers),
        playable: true,
        explicit: episode.explicit.unwrap_or(false),
        release_date,
        ..Default::default()
    }
}

pub fn map_show(show: &Show) -> MediaItem {
    let id = gid_to_id(show.gid.as_deref());
    let covers = show
        .cover_image
        .as_ref()
        .map(|g| g.image.as_slice())
        .unwrap_or(&[]);
    MediaItem {
        kind: MediaKind::Show,
        uri: if id.is_empty() {
            String::new()
        } else {
            format!("spotify:show:{id}")
        },
        id,
        name: show.name.clone().unwrap_or_default(),
        subtitle: show.publisher.clone().unwrap_or_default(),
        artwork_url: best_image_url(covers),
        playable: true,
        explicit: show.explicit.unwrap_or(false),
        item_count: show.episode.len() as u32,
        ..Default::default()
    }
}
