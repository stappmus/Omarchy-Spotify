//! Catalog details (artist, album, show), Discover playlists, Radio station
//! fallback chain, Connect queue, and remote Connect player commands.

use super::mapping::{map_album, map_artist, map_episode, map_show, map_track};
use super::playlists;
use super::search;
use super::session::SpotifySession;
use serde_json::{Value, json};
use spotify_core::error::{ApiError, ErrorCode};
use spotify_core::playback::percent_to_connect_volume;
use spotify_core::protocol::{
    CollectionEntry, DetailPage, DetailSection, MediaItem, QueueState, RepeatMode,
};
use spotify_native::{ErrorKind, SpotifyId};
use std::collections::HashSet;

fn gid_uri(kind: &str, gid: Option<&[u8]>) -> Option<String> {
    let id = SpotifyId::from_raw(gid?).ok()?;
    Some(format!("spotify:{kind}:{}", id.to_base62()))
}

pub async fn get_artist_detail(session: &SpotifySession, id: &str) -> Result<DetailPage, ApiError> {
    let uri = format!("spotify:artist:{id}");
    let artist = session
        .get_artists(std::slice::from_ref(&uri))
        .await
        .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?
        .pop()
        .flatten()
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound, "Artist not found"))?;

    let country = session.country();
    let top_group = artist
        .top_track
        .iter()
        .find(|g| g.country.as_deref() == Some(country.as_str()))
        .or_else(|| artist.top_track.first());
    let top_uris: Vec<String> = top_group
        .map(|g| {
            g.track
                .iter()
                .take(10)
                .filter_map(|t| gid_uri("track", t.gid.as_deref()))
                .collect()
        })
        .unwrap_or_default();
    let top_tracks: Vec<CollectionEntry> = session
        .get_tracks(&top_uris)
        .await
        .unwrap_or_default()
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(i, t)| {
            let item = map_track(&t);
            CollectionEntry {
                occurrence_id: format!("artist-top:{id}:{i}:{}", item.uri),
                source_index: i as u32,
                added_at: String::new(),
                available: true,
                item,
            }
        })
        .collect();

    let album_uris: Vec<String> = artist
        .album_group
        .iter()
        .chain(artist.single_group.iter())
        .chain(artist.compilation_group.iter())
        .filter_map(|group| {
            group
                .album
                .first()
                .and_then(|a| gid_uri("album", a.gid.as_deref()))
        })
        .take(30)
        .collect();
    let releases: Vec<CollectionEntry> = session
        .get_albums(&album_uris)
        .await
        .unwrap_or_default()
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(i, a)| {
            let item = map_album(&a);
            CollectionEntry {
                occurrence_id: format!("artist-rel:{id}:{i}:{}", item.uri),
                source_index: i as u32,
                added_at: String::new(),
                available: true,
                item,
            }
        })
        .collect();

    let saved = super::library::check_saved(session, &[uri])
        .await
        .ok()
        .and_then(|m| m.values().next().copied())
        .unwrap_or(false);

    let mut item = map_artist(&artist);
    item.saved = Some(saved);

    Ok(DetailPage {
        kind: "artist".to_string(),
        item,
        followers: 0,
        saved,
        sections: vec![
            DetailSection {
                id: "top_tracks".to_string(),
                title: "Top songs".to_string(),
                layout: "list".to_string(),
                entries: top_tracks,
                next_cursor: String::new(),
            },
            DetailSection {
                id: "albums".to_string(),
                title: "Albums & EPs".to_string(),
                layout: "grid".to_string(),
                entries: releases,
                next_cursor: String::new(),
            },
        ],
    })
}

pub async fn get_album_detail(session: &SpotifySession, id: &str) -> Result<DetailPage, ApiError> {
    let uri = format!("spotify:album:{id}");
    let album = session
        .get_albums(std::slice::from_ref(&uri))
        .await
        .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?
        .pop()
        .flatten()
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound, "Album not found"))?;

    let track_uris: Vec<String> = album
        .disc
        .iter()
        .flat_map(|d| d.track.iter())
        .filter_map(|t| gid_uri("track", t.gid.as_deref()))
        .collect();
    let tracks: Vec<CollectionEntry> = session
        .get_tracks(&track_uris)
        .await
        .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(i, t)| {
            let item = map_track(&t);
            CollectionEntry {
                occurrence_id: format!("album:{id}:{i}:{}", item.uri),
                source_index: i as u32,
                added_at: String::new(),
                available: true,
                item,
            }
        })
        .collect();

    let saved = super::library::check_saved(session, &[uri])
        .await
        .ok()
        .and_then(|m| m.values().next().copied())
        .unwrap_or(false);
    let mut item = map_album(&album);
    item.saved = Some(saved);

    Ok(DetailPage {
        kind: "album".to_string(),
        item,
        followers: 0,
        saved,
        sections: vec![DetailSection {
            id: "tracks".to_string(),
            title: "Tracks".to_string(),
            layout: "list".to_string(),
            entries: tracks,
            next_cursor: String::new(),
        }],
    })
}

pub async fn get_show_detail(session: &SpotifySession, id: &str) -> Result<DetailPage, ApiError> {
    let uri = format!("spotify:show:{id}");
    let show = session
        .get_shows(std::slice::from_ref(&uri))
        .await
        .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?
        .pop()
        .flatten()
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound, "Podcast not found"))?;

    let ep_uris: Vec<String> = show
        .episode
        .iter()
        .take(50)
        .filter_map(|e| gid_uri("episode", e.gid.as_deref()))
        .collect();
    let episodes: Vec<CollectionEntry> = session
        .get_episodes(&ep_uris)
        .await
        .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(i, e)| {
            let item = map_episode(&e);
            CollectionEntry {
                occurrence_id: format!("show:{id}:{i}:{}", item.uri),
                source_index: i as u32,
                added_at: String::new(),
                available: true,
                item,
            }
        })
        .collect();

    let saved = super::library::check_saved(session, &[uri])
        .await
        .ok()
        .and_then(|m| m.values().next().copied())
        .unwrap_or(false);
    let mut item = map_show(&show);
    item.saved = Some(saved);

    Ok(DetailPage {
        kind: "show".to_string(),
        item,
        followers: 0,
        saved,
        sections: vec![DetailSection {
            id: "episodes".to_string(),
            title: "Episodes".to_string(),
            layout: "list".to_string(),
            entries: episodes,
            next_cursor: String::new(),
        }],
    })
}

/// Discovers personalized Spotify mixes (Discover Weekly, Release Radar, Daily
/// Mix, daylist) from the user's playlists and targeted Pathfinder lookups.
pub async fn discover_playlists(session: &SpotifySession) -> Result<Vec<MediaItem>, ApiError> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    const MIX_PATTERNS: &[&str] = &[
        "discover weekly",
        "release radar",
        "daily mix",
        "daylist",
        "on repeat",
        "repeat rewind",
    ];

    if let Ok(user_pls) = playlists::user_playlists(session, false).await {
        for pl in user_pls {
            let lower = pl.name.to_ascii_lowercase();
            if MIX_PATTERNS.iter().any(|p| lower.contains(p)) && seen.insert(pl.uri.clone()) {
                out.push(pl);
            }
        }
    }

    for term in ["Discover Weekly", "Release Radar", "Daily Mix 1", "daylist"] {
        if out.len() >= 12 {
            break;
        }
        if let Ok(found) = search::query_search(session, term, &["playlist".into()], 0, 4).await
            && let Some(page) = found.results.get("playlist")
        {
            for entry in &page.items {
                if entry.item.owner_name.eq_ignore_ascii_case("Spotify")
                    && seen.insert(entry.item.uri.clone())
                {
                    out.push(entry.item.clone());
                }
            }
        }
    }

    Ok(out)
}

/// Fetches radio station tracks via Apollo station with fallback metadata.
pub async fn radio_uris(session: &SpotifySession, seed_uri: &str) -> Result<Vec<String>, ApiError> {
    let bytes = session
        .api()
        .get_apollo_station("tracks", seed_uri, Some(50), &[], false)
        .await
        .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?;
    let station: Value = serde_json::from_slice(&bytes)
        .map_err(|e| ApiError::new(ErrorCode::ProviderIncompatible, e.to_string()))?;
    let uris: Vec<String> = station["tracks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["uri"].as_str())
        .filter(|u| u.starts_with("spotify:track:"))
        .map(str::to_string)
        .collect();
    Ok(uris)
}

pub async fn get_connect_queue(session: &SpotifySession) -> Result<QueueState, ApiError> {
    let observer = session
        .observer()
        .await
        .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?;
    let cluster = observer.cluster();
    let default_state = spotify_native::proto::connect::PlayerState::default();
    let state = cluster.player_state.as_ref().unwrap_or(&default_state);
    let default_track = spotify_native::proto::connect::ProvidedTrack::default();
    let cur_track = state.track.as_ref().unwrap_or(&default_track);

    let current_uri = cur_track.uri.clone();
    let current = if current_uri.starts_with("spotify:track:") {
        session
            .get_tracks(std::slice::from_ref(&current_uri))
            .await
            .ok()
            .and_then(|mut v| v.pop().flatten())
            .map(|t| CollectionEntry {
                occurrence_id: format!("queue:cur:{}", cur_track.uid),
                source_index: 0,
                added_at: String::new(),
                available: true,
                item: map_track(&t),
            })
    } else if current_uri.starts_with("spotify:episode:") {
        session
            .get_episodes(std::slice::from_ref(&current_uri))
            .await
            .ok()
            .and_then(|mut v| v.pop().flatten())
            .map(|e| CollectionEntry {
                occurrence_id: format!("queue:cur:{}", cur_track.uid),
                source_index: 0,
                added_at: String::new(),
                available: true,
                item: map_episode(&e),
            })
    } else {
        None
    };

    let upcoming_tracks: Vec<_> = state
        .next_tracks
        .iter()
        .filter(|track| {
            track.uri.starts_with("spotify:track:") || track.uri.starts_with("spotify:episode:")
        })
        .take(25)
        .collect();
    let manual_order: Vec<_> = state
        .next_tracks
        .iter()
        .take_while(|track| track.provider == "queue")
        .take(10)
        .map(|track| track.uid.clone())
        .collect();
    let uris = upcoming_tracks.iter().map(|track| &track.uri);

    let track_uris: Vec<String> = uris
        .clone()
        .filter(|u| u.starts_with("spotify:track:"))
        .cloned()
        .collect();
    let ep_uris: Vec<String> = uris
        .filter(|u| u.starts_with("spotify:episode:"))
        .cloned()
        .collect();

    let mut map = std::collections::HashMap::new();
    if !track_uris.is_empty()
        && let Ok(fetched) = session.get_tracks(&track_uris).await
    {
        for (u, t) in track_uris.into_iter().zip(fetched) {
            if let Some(t) = t {
                map.insert(u, map_track(&t));
            }
        }
    }
    if !ep_uris.is_empty()
        && let Ok(fetched) = session.get_episodes(&ep_uris).await
    {
        for (u, e) in ep_uris.into_iter().zip(fetched) {
            if let Some(e) = e {
                map.insert(u, map_episode(&e));
            }
        }
    }

    let upcoming: Vec<CollectionEntry> = upcoming_tracks
        .into_iter()
        .enumerate()
        .filter_map(|(i, track)| {
            let item = map.get(&track.uri)?.clone();
            Some(CollectionEntry {
                occurrence_id: if track.provider == "queue" && !track.uid.is_empty() {
                    format!("queue:manual:{}", track.uid)
                } else {
                    format!("queue:{i}:{}", track.uri)
                },
                source_index: i as u32,
                added_at: String::new(),
                available: true,
                item,
            })
        })
        .collect();

    Ok(QueueState {
        current,
        upcoming,
        complete: false,
        owner_id: cluster.active_device_id.clone(),
        manual_order,
    })
}

fn map_connect_err(error: spotify_native::Error) -> ApiError {
    match error.kind {
        ErrorKind::PermissionDenied => ApiError::new(
            ErrorCode::DeviceRestricted,
            "This Spotify Connect device refused the command.",
        ),
        ErrorKind::NotFound => ApiError::new(
            ErrorCode::DeviceUnavailable,
            "Target Spotify Connect device was not found.",
        ),
        ErrorKind::ResourceExhausted => ApiError::new(
            ErrorCode::RateLimited,
            "Spotify Connect is rate limiting commands. Try again shortly.",
        ),
        _ => ApiError::new(ErrorCode::Offline, error.to_string()),
    }
}

pub async fn connect_send_command(
    session: &SpotifySession,
    target_device_id: &str,
    command: Value,
) -> Result<(), ApiError> {
    let _ = session
        .observer()
        .await
        .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?;
    session
        .api()
        .send_player_command(target_device_id, command)
        .await
        .map_err(map_connect_err)?;
    Ok(())
}

pub async fn connect_set_volume(
    session: &SpotifySession,
    target_device_id: &str,
    percent: u8,
) -> Result<(), ApiError> {
    let _ = session
        .observer()
        .await
        .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?;
    let raw = percent_to_connect_volume(percent);
    session
        .api()
        .set_remote_volume(target_device_id, raw)
        .await
        .map_err(map_connect_err)?;
    Ok(())
}

pub async fn connect_set_repeat(
    session: &SpotifySession,
    target_device_id: &str,
    mode: RepeatMode,
) -> Result<(), ApiError> {
    let (ctx, trk) = match mode {
        RepeatMode::Off => (false, false),
        RepeatMode::Context => (true, false),
        RepeatMode::Track => (true, true),
    };
    connect_send_command(
        session,
        target_device_id,
        json!({ "endpoint": "set_repeating_context", "value": ctx }),
    )
    .await?;
    connect_send_command(
        session,
        target_device_id,
        json!({ "endpoint": "set_repeating_track", "value": trk }),
    )
    .await
}

pub async fn connect_load(
    session: &SpotifySession,
    target_device_id: &str,
    context_uri: Option<&str>,
    uris: &[String],
    offset_uri: Option<&str>,
    offset_index: Option<u32>,
) -> Result<(), ApiError> {
    let skip_to = match (offset_uri, offset_index) {
        (Some(u), _) if !u.is_empty() => json!({ "track_uri": u }),
        (_, Some(idx)) => json!({ "track_index": idx }),
        _ => json!({}),
    };
    let context = if let Some(ctx) = context_uri.filter(|s| !s.is_empty()) {
        json!({ "uri": ctx, "url": format!("context://{ctx}"), "metadata": {} })
    } else {
        let tracks: Vec<Value> = uris.iter().map(|u| json!({ "uri": u })).collect();
        json!({ "uri": "", "url": "", "metadata": {}, "pages": [{ "tracks": tracks }] })
    };
    connect_send_command(
        session,
        target_device_id,
        json!({
            "endpoint": "play",
            "context": context,
            "play_origin": { "feature_identifier": "Omarchy Spotify", "feature_version": env!("CARGO_PKG_VERSION") },
            "options": {
                "license": "premium",
                "skip_to": skip_to,
                "player_options_override": {},
            }
        }),
    )
    .await
}

pub async fn connect_transfer(
    session: &SpotifySession,
    target_device_id: &str,
    play: bool,
) -> Result<(), ApiError> {
    let observer = session
        .observer()
        .await
        .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?;
    let cluster = observer.cluster();
    let from = if !cluster.active_device_id.is_empty() {
        cluster.active_device_id
    } else if session.native().is_local_player_active() {
        session.native().device_id().to_string()
    } else {
        target_device_id.to_string()
    };
    log::info!("Spotify Connect transfer: from={from} to={target_device_id} play={play}");
    session
        .api()
        .transfer(&from, target_device_id, play)
        .await
        .map_err(map_connect_err)?;
    Ok(())
}
