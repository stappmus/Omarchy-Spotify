//! Native Spotify search via Pathfinder `searchDesktop` with rotating persisted
//! query hashes and per-account short-lived caching.

use super::mapping::{map_album, map_artist, map_episode, map_show, map_track};
use super::session::SpotifySession;
use librespot_core::error::ErrorKind;
use serde_json::{Value, json};
use spotify_core::artwork::validate_artwork_url;
use spotify_core::error::{ApiError, ErrorCode};
use spotify_core::protocol::{
    CollectionEntry, CollectionPage, MediaItem, MediaKind, SearchResults,
};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const SEARCH_DESKTOP_HASHES: &[&str] = &[
    "eef7cc54888d91bdd6802623477873caa3948ae173a0c34fd86827b267e94c03",
    "fcad5a3e0d5af727fb76966f06971c19cfa2275e6ff7671196753e008611873c",
    "3c9d3f60dac5dea3876b6db3f534192b1c1d90032c4233c1bbaba526db41eb31",
    "4801118d4a100f756e833d33984436a3899cff359c532f8fd3aaf174b60b3b49",
];
const RESULT_TTL: Duration = Duration::from_secs(20);
const MAX_LIMIT: usize = 50;

static WORKING_HASH: AtomicUsize = AtomicUsize::new(0);

async fn search_raw(
    session: &SpotifySession,
    term: &str,
    offset: usize,
    limit: usize,
) -> Result<Value, ApiError> {
    let key = (term.to_string(), offset, limit);
    {
        let mut cache = session.caches.search.lock().await;
        cache.retain(|_, (_, at)| at.elapsed() < RESULT_TTL);
        if let Some((val, _)) = cache.get(&key) {
            return Ok(val.clone());
        }
    }

    let variables = json!({
        "searchTerm": term,
        "offset": offset,
        "limit": limit,
        "numberOfTopResults": 5,
        "includeAudiobooks": false,
        "includeArtistHasConcertsField": false,
        "includePreReleases": false,
        "includeLocalConcertsField": false,
        "includeAuthors": false,
    });

    let start = WORKING_HASH.load(Ordering::Relaxed);
    for step in 0..SEARCH_DESKTOP_HASHES.len() {
        let idx = (start + step) % SEARCH_DESKTOP_HASHES.len();
        match session
            .api()
            .pathfinder_query(
                "searchDesktop",
                SEARCH_DESKTOP_HASHES[idx],
                variables.clone(),
            )
            .await
        {
            Ok(answer) if answer["data"]["searchV2"].is_object() => {
                WORKING_HASH.store(idx, Ordering::Relaxed);
                let result = answer["data"]["searchV2"].clone();
                let mut cache = session.caches.search.lock().await;
                if cache.len() >= 32 {
                    cache.clear();
                }
                cache.insert(key, (result.clone(), Instant::now()));
                return Ok(result);
            }
            Ok(_) => {}
            Err(e) if e.kind == ErrorKind::FailedPrecondition => {}
            Err(e) if e.kind == ErrorKind::ResourceExhausted => {
                return Err(ApiError::new(
                    ErrorCode::RateLimited,
                    "Spotify is rate limiting search. Wait a moment and try again.",
                ));
            }
            Err(e) => {
                return Err(ApiError::new(ErrorCode::Offline, e.to_string()));
            }
        }
    }

    Err(ApiError::new(
        ErrorCode::ProviderIncompatible,
        "Spotify search needs an updated query hash.",
    ))
}

fn extract_uris(section: &Value, pointer: &str) -> Vec<String> {
    section["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item.pointer(pointer)?.as_str().map(str::to_string))
        .collect()
}

fn map_pathfinder_playlist(data: &Value) -> Option<MediaItem> {
    let uri = data["uri"].as_str()?;
    let id = uri.strip_prefix("spotify:playlist:")?.to_string();
    let owner = &data["ownerV2"]["data"];
    let owner_name = owner["name"]
        .as_str()
        .or_else(|| owner["username"].as_str())
        .unwrap_or_default()
        .to_string();
    let artwork_url = data["images"]["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|img| img["sources"].get(0).and_then(|s| s["url"].as_str()))
        .find_map(validate_artwork_url)
        .unwrap_or_default();
    Some(MediaItem {
        kind: MediaKind::Playlist,
        id,
        uri: uri.to_string(),
        name: data["name"].as_str().unwrap_or_default().to_string(),
        subtitle: owner_name.clone(),
        artwork_url,
        playable: true,
        owner_name,
        ..Default::default()
    })
}

pub async fn query_search(
    session: &SpotifySession,
    query: &str,
    types: &[String],
    offset: usize,
    limit: usize,
) -> Result<SearchResults, ApiError> {
    let term = query.trim();
    if term.is_empty() {
        return Err(ApiError::new(
            ErrorCode::InvalidRequest,
            "Search query cannot be empty",
        ));
    }
    let limit = limit.clamp(1, MAX_LIMIT);
    let raw = search_raw(session, term, offset, limit).await?;
    let requested: Vec<String> = if types.is_empty() {
        vec!["track".into()]
    } else {
        types.to_vec()
    };

    let mut results = BTreeMap::new();
    for kind in requested {
        let (items, total) = match kind.as_str() {
            "track" => {
                let sec = &raw["tracksV2"];
                let uris = extract_uris(sec, "/item/data/uri");
                let fetched = session
                    .get_tracks(&uris)
                    .await
                    .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?;
                let list: Vec<MediaItem> = fetched
                    .into_iter()
                    .flatten()
                    .map(|t| map_track(&t))
                    .collect();
                (list, sec["totalCount"].as_u64().unwrap_or(0) as usize)
            }
            "album" => {
                let sec = &raw["albumsV2"];
                let uris = extract_uris(sec, "/data/uri");
                let fetched = session
                    .get_albums(&uris)
                    .await
                    .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?;
                let list: Vec<MediaItem> = fetched
                    .into_iter()
                    .flatten()
                    .map(|a| map_album(&a))
                    .collect();
                (list, sec["totalCount"].as_u64().unwrap_or(0) as usize)
            }
            "artist" => {
                let sec = &raw["artists"];
                let uris = extract_uris(sec, "/data/uri");
                let fetched = session
                    .get_artists(&uris)
                    .await
                    .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?;
                let list: Vec<MediaItem> = fetched
                    .into_iter()
                    .flatten()
                    .map(|a| map_artist(&a))
                    .collect();
                (list, sec["totalCount"].as_u64().unwrap_or(0) as usize)
            }
            "show" => {
                let sec = &raw["podcasts"];
                let uris = extract_uris(sec, "/data/uri");
                let fetched = session
                    .get_shows(&uris)
                    .await
                    .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?;
                let list: Vec<MediaItem> = fetched
                    .into_iter()
                    .flatten()
                    .map(|s| map_show(&s))
                    .collect();
                (list, sec["totalCount"].as_u64().unwrap_or(0) as usize)
            }
            "episode" => {
                let sec = &raw["episodes"];
                let uris = extract_uris(sec, "/data/uri");
                let fetched = session
                    .get_episodes(&uris)
                    .await
                    .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?;
                let list: Vec<MediaItem> = fetched
                    .into_iter()
                    .flatten()
                    .map(|e| map_episode(&e))
                    .collect();
                (list, sec["totalCount"].as_u64().unwrap_or(0) as usize)
            }
            "playlist" => {
                let sec = &raw["playlists"];
                let list: Vec<MediaItem> = sec["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|item| map_pathfinder_playlist(&item["data"]))
                    .collect();
                (list, sec["totalCount"].as_u64().unwrap_or(0) as usize)
            }
            _ => continue,
        };

        let next_offset = offset + items.len();
        let next_cursor = if next_offset < total && !items.is_empty() {
            next_offset.to_string()
        } else {
            String::new()
        };
        let entries: Vec<CollectionEntry> = items
            .into_iter()
            .enumerate()
            .map(|(i, item)| CollectionEntry {
                occurrence_id: format!("search:{kind}:{}:{}", offset + i, item.uri),
                source_index: (offset + i) as u32,
                added_at: String::new(),
                available: true,
                item,
            })
            .collect();

        results.insert(
            kind.clone(),
            CollectionPage {
                collection_key: format!("search:{kind}:{term}"),
                kind,
                title: term.to_string(),
                subtitle: format!("{total} results"),
                items: entries,
                total: total as u32,
                offset: offset as u32,
                next_cursor: next_cursor.clone(),
                complete: next_cursor.is_empty(),
                ..Default::default()
            },
        );
    }

    Ok(SearchResults {
        query: term.to_string(),
        results,
    })
}
