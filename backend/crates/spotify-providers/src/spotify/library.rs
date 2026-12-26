//! User library operations over Spotify's native collection-v2 protocol.
//! Never holds cache locks across network I/O.

use super::collection_proto::CollectionItem;
use super::mapping::{map_album, map_artist, map_episode, map_show, map_track};
use super::playlists;
use super::session::{LibraryEntry, SpotifySession};
use super::transport::retry_read;
use chrono::{DateTime, Utc};
use spotify_core::collections::{filter_entries, sort_entries};
use spotify_core::error::{ApiError, ErrorCode};
use spotify_core::protocol::{CollectionEntry, CollectionPage};
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

const CACHE_TTL: Duration = Duration::from_secs(30);
const PAGE_SIZE: i32 = 300;
const MAX_COLLECTION_PAGES: usize = 200;

fn set_for(uri: &str) -> Option<&'static str> {
    match uri.split(':').nth(1)? {
        "track" | "album" => Some("collection"),
        "artist" => Some("artist"),
        "show" => Some("show"),
        "episode" => Some("listenlater"),
        _ => None,
    }
}

fn format_added_at(secs: i64) -> String {
    DateTime::<Utc>::from_timestamp(secs, 0)
        .unwrap_or_default()
        .to_rfc3339()
}

/// Fetches a collection set without holding the cache mutex across network I/O.
async fn load_set(
    session: &SpotifySession,
    set: &'static str,
    refresh: bool,
) -> Result<Vec<LibraryEntry>, ApiError> {
    if !refresh {
        let guard = session.caches.library_sets.lock().await;
        if let Some((entries, fetched)) = guard.get(set)
            && fetched.elapsed() < CACHE_TTL
        {
            return Ok(entries.clone());
        }
    }

    let mut entries = Vec::new();
    let mut token = String::new();
    for _ in 0..MAX_COLLECTION_PAGES {
        let api = session.api();
        let page = retry_read(|| api.get_collection_page(set, &token, PAGE_SIZE))
            .await
            .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?;
        entries.extend(
            page.items
                .iter()
                .filter(|item| !item.is_removed)
                .map(|item| LibraryEntry {
                    uri: item.uri.clone(),
                    added_at: i64::from(item.added_at),
                }),
        );
        if page.next_page_token.is_empty() {
            break;
        }
        token = page.next_page_token;
    }
    entries.sort_by_key(|e| std::cmp::Reverse(e.added_at));

    let mut guard = session.caches.library_sets.lock().await;
    guard.insert(set, (entries.clone(), Instant::now()));
    Ok(entries)
}

async fn update_cache(session: &SpotifySession, set: &'static str, uris: &[String], removed: bool) {
    let now = Utc::now().timestamp();
    let mut guard = session.caches.library_sets.lock().await;
    let Some((entries, _)) = guard.get_mut(set) else {
        return;
    };
    entries.retain(|e| !uris.contains(&e.uri));
    if !removed {
        for uri in uris.iter().rev() {
            entries.insert(
                0,
                LibraryEntry {
                    uri: uri.clone(),
                    added_at: now,
                },
            );
        }
    }
}

pub async fn get_library_page(
    session: &SpotifySession,
    kind: &str,
    offset: usize,
    limit: usize,
    sort: &str,
    filter: &str,
    refresh: bool,
) -> Result<CollectionPage, ApiError> {
    let (set, prefix, title): (&'static str, &str, &str) = match kind {
        "liked_tracks" => ("collection", "spotify:track:", "Liked Songs"),
        "saved_albums" => ("collection", "spotify:album:", "Albums"),
        "followed_artists" => ("artist", "spotify:artist:", "Artists"),
        "saved_shows" => ("show", "spotify:show:", "Podcasts"),
        "saved_episodes" => ("listenlater", "spotify:episode:", "Saved Episodes"),
        _ => {
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                format!("Unknown library collection kind: {kind}"),
            ));
        }
    };

    let all: Vec<LibraryEntry> = load_set(session, set, refresh)
        .await?
        .into_iter()
        .filter(|e| e.uri.starts_with(prefix))
        .collect();
    let total = all.len();
    let limit = limit.clamp(1, 100);
    let start = offset.min(total);
    let end = (start + limit).min(total);
    let window = &all[start..end];
    let uris: Vec<String> = window.iter().map(|e| e.uri.clone()).collect();

    let mut entries: Vec<CollectionEntry> = match kind {
        "liked_tracks" => {
            let tracks = session
                .get_tracks(&uris)
                .await
                .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?;
            window
                .iter()
                .enumerate()
                .zip(tracks)
                .filter_map(|((i, entry), track)| {
                    let mut item = map_track(track.as_deref()?);
                    item.saved = Some(true);
                    Some(CollectionEntry {
                        occurrence_id: format!("liked:{}:{}", start + i, entry.uri),
                        source_index: (start + i) as u32,
                        added_at: format_added_at(entry.added_at),
                        available: true,
                        item,
                    })
                })
                .collect()
        }
        "saved_albums" => {
            let albums = session
                .get_albums(&uris)
                .await
                .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?;
            window
                .iter()
                .enumerate()
                .zip(albums)
                .filter_map(|((i, entry), album)| {
                    let mut item = map_album(album.as_deref()?);
                    item.saved = Some(true);
                    Some(CollectionEntry {
                        occurrence_id: format!("album:{}:{}", start + i, entry.uri),
                        source_index: (start + i) as u32,
                        added_at: format_added_at(entry.added_at),
                        available: true,
                        item,
                    })
                })
                .collect()
        }
        "followed_artists" => {
            let artists = session
                .get_artists(&uris)
                .await
                .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?;
            window
                .iter()
                .enumerate()
                .zip(artists)
                .filter_map(|((i, entry), artist)| {
                    let mut item = map_artist(artist.as_deref()?);
                    item.saved = Some(true);
                    Some(CollectionEntry {
                        occurrence_id: format!("artist:{}:{}", start + i, entry.uri),
                        source_index: (start + i) as u32,
                        added_at: format_added_at(entry.added_at),
                        available: true,
                        item,
                    })
                })
                .collect()
        }
        "saved_shows" => {
            let shows = session
                .get_shows(&uris)
                .await
                .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?;
            window
                .iter()
                .enumerate()
                .zip(shows)
                .filter_map(|((i, entry), show)| {
                    let mut item = map_show(show.as_deref()?);
                    item.saved = Some(true);
                    Some(CollectionEntry {
                        occurrence_id: format!("show:{}:{}", start + i, entry.uri),
                        source_index: (start + i) as u32,
                        added_at: format_added_at(entry.added_at),
                        available: true,
                        item,
                    })
                })
                .collect()
        }
        "saved_episodes" => {
            let episodes = session
                .get_episodes(&uris)
                .await
                .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?;
            window
                .iter()
                .enumerate()
                .zip(episodes)
                .filter_map(|((i, entry), ep)| {
                    let mut item = map_episode(ep.as_deref()?);
                    item.saved = Some(true);
                    Some(CollectionEntry {
                        occurrence_id: format!("episode:{}:{}", start + i, entry.uri),
                        source_index: (start + i) as u32,
                        added_at: format_added_at(entry.added_at),
                        available: true,
                        item,
                    })
                })
                .collect()
        }
        _ => Vec::new(),
    };

    if !filter.trim().is_empty() {
        entries = filter_entries(&entries, filter);
    }
    sort_entries(&mut entries, sort);

    let next_cursor = if end < total {
        end.to_string()
    } else {
        String::new()
    };

    Ok(CollectionPage {
        collection_key: format!("library:{kind}"),
        kind: kind.to_string(),
        title: title.to_string(),
        subtitle: format!("{total} items"),
        items: entries,
        total: total as u32,
        offset: start as u32,
        next_cursor: next_cursor.clone(),
        complete: next_cursor.is_empty(),
        filter: filter.to_string(),
        sort: if sort.is_empty() {
            "default".to_string()
        } else {
            sort.to_string()
        },
        scanned_pages: 1,
        ..Default::default()
    })
}

pub async fn check_saved(
    session: &SpotifySession,
    uris: &[String],
) -> Result<BTreeMap<String, bool>, ApiError> {
    let mut out = BTreeMap::new();
    let mut by_set: HashMap<&'static str, Vec<String>> = HashMap::new();
    let mut playlist_uris = Vec::new();
    for uri in uris {
        match set_for(uri) {
            Some(set) => by_set.entry(set).or_default().push(uri.clone()),
            None if uri.starts_with("spotify:playlist:") => playlist_uris.push(uri.clone()),
            None => {
                out.insert(uri.clone(), false);
            }
        }
    }

    for (set, set_uris) in by_set {
        let refs: Vec<&str> = set_uris.iter().map(String::as_str).collect();
        let answers = session
            .api()
            .collection_contains(set, &refs)
            .await
            .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?;
        for (uri, saved) in set_uris.into_iter().zip(answers) {
            out.insert(uri, saved);
        }
    }

    if !playlist_uris.is_empty() {
        let listed = playlists::listed_uris(session).await?;
        for uri in playlist_uris {
            let found = listed.contains(&uri);
            out.insert(uri, found);
        }
    }

    Ok(out)
}

pub async fn set_saved(
    session: &SpotifySession,
    uris: &[String],
    saved: bool,
) -> Result<BTreeMap<String, bool>, ApiError> {
    if uris.is_empty() {
        return Err(ApiError::new(ErrorCode::InvalidRequest, "No URIs provided"));
    }
    let removed = !saved;
    let now = Utc::now().timestamp();
    let mut by_set: HashMap<&'static str, Vec<String>> = HashMap::new();
    let mut playlist_uris = Vec::new();
    for uri in uris {
        match set_for(uri) {
            Some(set) => by_set.entry(set).or_default().push(uri.clone()),
            None if uri.starts_with("spotify:playlist:") => playlist_uris.push(uri.clone()),
            None => {
                return Err(ApiError::new(
                    ErrorCode::InvalidRequest,
                    format!("Unsupported URI for library save: {uri}"),
                ));
            }
        }
    }

    for (set, set_uris) in by_set {
        let items: Vec<CollectionItem> = set_uris
            .iter()
            .map(|uri| CollectionItem {
                uri: uri.clone(),
                added_at: if removed { 0 } else { now as i32 },
                is_removed: removed,
            })
            .collect();
        session
            .api()
            .write_collection(set, items)
            .await
            .map_err(|e| ApiError::new(ErrorCode::MutationUncertain, e.to_string()))?;
        update_cache(session, set, &set_uris, removed).await;
    }

    for uri in playlist_uris {
        if removed {
            playlists::unlist(session, &uri).await?;
        } else {
            playlists::list(session, &uri).await?;
        }
    }

    let mut out = BTreeMap::new();
    for uri in uris {
        out.insert(uri.clone(), saved);
    }
    Ok(out)
}
