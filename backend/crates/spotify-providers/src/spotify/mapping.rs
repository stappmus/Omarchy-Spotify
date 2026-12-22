//! Direct mapping from `librespot_metadata` entities to canonical Protocol v2
//! `MediaItem` structs, using validated canonical CDN artwork URLs.

use librespot_metadata::image::Images;
use librespot_metadata::{Album, Artist, Episode, Show, Track};
use spotify_core::artwork::canonical_image_url;
use spotify_core::protocol::{AlbumRef, ArtistRef, MediaItem, MediaKind};

pub fn best_image_url(images: &Images) -> String {
    images
        .iter()
        .max_by_key(|img| img.width)
        .and_then(|img| canonical_image_url(&img.id.to_base16()))
        .unwrap_or_default()
}

pub fn map_track(track: &Track) -> MediaItem {
    let artists: Vec<ArtistRef> = track
        .artists
        .iter()
        .map(|a| ArtistRef {
            id: a.id.to_id(),
            uri: a.id.to_uri(),
            name: a.name.clone(),
        })
        .collect();
    let subtitle = artists
        .iter()
        .map(|a| a.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    MediaItem {
        kind: MediaKind::Track,
        id: track.id.to_id(),
        uri: track.id.to_uri(),
        name: track.name.clone(),
        subtitle,
        artists,
        album: Some(AlbumRef {
            id: track.album.id.to_id(),
            uri: track.album.id.to_uri(),
            name: track.album.name.clone(),
        }),
        duration_ms: track.duration.max(0) as u32,
        artwork_url: best_image_url(&track.album.covers),
        playable: true,
        explicit: track.is_explicit,
        saved: None,
        release_date: format!("{:04}", track.album.date.year().max(0)),
        ..Default::default()
    }
}

pub fn map_album(album: &Album) -> MediaItem {
    let artists: Vec<ArtistRef> = album
        .artists
        .iter()
        .map(|a| ArtistRef {
            id: a.id.to_id(),
            uri: a.id.to_uri(),
            name: a.name.clone(),
        })
        .collect();
    let subtitle = artists
        .iter()
        .map(|a| a.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    MediaItem {
        kind: MediaKind::Album,
        id: album.id.to_id(),
        uri: album.id.to_uri(),
        name: album.name.clone(),
        subtitle,
        artists,
        album: None,
        duration_ms: 0,
        artwork_url: best_image_url(&album.covers),
        playable: true,
        explicit: false,
        saved: None,
        release_date: format!("{:04}", album.date.year().max(0)),
        item_count: album.tracks().count() as u32,
        ..Default::default()
    }
}

pub fn map_artist(artist: &Artist) -> MediaItem {
    let portraits = if artist.portraits.is_empty() {
        &artist.portrait_group
    } else {
        &artist.portraits
    };
    MediaItem {
        kind: MediaKind::Artist,
        id: artist.id.to_id(),
        uri: artist.id.to_uri(),
        name: artist.name.clone(),
        subtitle: "Artist".to_string(),
        artwork_url: best_image_url(portraits),
        playable: true,
        ..Default::default()
    }
}

pub fn map_episode(episode: &Episode) -> MediaItem {
    let published = &episode.publish_time;
    MediaItem {
        kind: MediaKind::Episode,
        id: episode.id.to_id(),
        uri: episode.id.to_uri(),
        name: episode.name.clone(),
        subtitle: episode.show_name.clone(),
        duration_ms: episode.duration.max(0) as u32,
        artwork_url: best_image_url(&episode.covers),
        playable: true,
        explicit: episode.is_explicit,
        release_date: format!(
            "{:04}-{:02}-{:02}",
            published.year().max(0),
            published.month() as u8,
            published.day()
        ),
        ..Default::default()
    }
}

pub fn map_show(show: &Show) -> MediaItem {
    MediaItem {
        kind: MediaKind::Show,
        id: show.id.to_id(),
        uri: show.id.to_uri(),
        name: show.name.clone(),
        subtitle: show.publisher.clone(),
        artwork_url: best_image_url(&show.covers),
        playable: true,
        explicit: show.is_explicit,
        item_count: show.episodes.len() as u32,
        ..Default::default()
    }
}
