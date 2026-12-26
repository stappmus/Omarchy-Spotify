//! Playlist reads and snapshot-validated transactional mutations over
//! Spotify's native playlist/v2 protobuf interface.

use super::mapping::{map_episode, map_track};
use super::session::SpotifySession;
use super::transport::retry_read;
use chrono::{DateTime, Utc};
use http::Method;
use prost::Message as ProstMessage;
use spotify_core::artwork::{canonical_image_url, validate_artwork_url};
use spotify_core::collections::{filter_entries, sort_entries};
use spotify_core::error::{ApiError, ErrorCode};
use spotify_core::protocol::{
    AlbumRef, ArtistRef, CollectionEntry, CollectionPage, MediaItem, MediaKind,
    PlaylistRemovalOccurrence,
};
use spotify_native::SpotifyId;
use spotify_native::proto::playlist4::{
    self, Add, ChangeInfo, Delta, Item, ItemAttributes, ListAttributes, ListAttributesPartialState,
    ListChanges, MetaItem, Mov, Op, Rem, SelectedListContent, UpdateListAttributes,
};
use std::collections::HashMap;
use std::time::{Duration, Instant};

const ROOTLIST_TTL: Duration = Duration::from_secs(30);
const ROOTLIST_LENGTH: usize = 100_000;
const NEW_PLAYLIST_REVISION: &[u8] = b"\0\0\0\0root";

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

fn rev_bytes(content: &SelectedListContent) -> &[u8] {
    content.revision.as_deref().unwrap_or(&[])
}

fn items_slice(content: &SelectedListContent) -> &[Item] {
    content
        .contents
        .as_ref()
        .map(|c| c.items.as_slice())
        .unwrap_or(&[])
}

fn meta_items_slice(content: &SelectedListContent) -> &[MetaItem] {
    content
        .contents
        .as_ref()
        .map(|c| c.meta_items.as_slice())
        .unwrap_or(&[])
}

async fn rootlist(session: &SpotifySession, fresh: bool) -> Result<SelectedListContent, ApiError> {
    if !fresh {
        let guard = session.caches.rootlist.lock().await;
        if let Some((content, fetched)) = guard.as_ref()
            && fetched.elapsed() < ROOTLIST_TTL
        {
            return Ok(content.clone());
        }
    }
    let api = session.api();
    let bytes = retry_read(|| api.get_rootlist(0, Some(ROOTLIST_LENGTH)))
        .await
        .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?;
    let content = SelectedListContent::decode(bytes.as_ref())
        .map_err(|e| ApiError::new(ErrorCode::ProviderIncompatible, e.to_string()))?;
    *session.caches.rootlist.lock().await = Some((content.clone(), Instant::now()));
    Ok(content)
}

pub async fn listed_uris(session: &SpotifySession) -> Result<Vec<String>, ApiError> {
    let content = rootlist(session, false).await?;
    Ok(items_slice(&content)
        .iter()
        .filter_map(|item| item.uri.as_deref())
        .filter(|uri| uri.starts_with("spotify:playlist:"))
        .map(str::to_string)
        .collect())
}

fn playlist_artwork(attributes: Option<&ListAttributes>) -> String {
    let Some(attributes) = attributes else {
        return String::new();
    };
    if !attributes.picture_size.is_empty() {
        let size = |name: &str| match name {
            "xlarge" => 1280,
            "large" => 640,
            "default" => 300,
            _ => 64,
        };
        if let Some(best) = attributes
            .picture_size
            .iter()
            .max_by_key(|p| size(p.target_name.as_deref().unwrap_or("")))
            && let Some(url) = best.url.as_deref()
            && let Some(valid) = validate_artwork_url(url)
        {
            return valid;
        }
    }
    if let Some(pic) = attributes.picture.as_deref()
        && !pic.is_empty()
        && let Some(url) = canonical_image_url(&hex::encode(pic))
    {
        return url;
    }
    String::new()
}

fn map_playlist_meta(uri: &str, meta: &MetaItem, current_user: &str) -> MediaItem {
    let id = uri.rsplit(':').next().unwrap_or_default().to_string();
    let owner = meta.owner_username.clone().unwrap_or_default();
    let owned = !owner.is_empty() && owner == current_user;
    let editable = owned
        || meta
            .attributes
            .as_ref()
            .and_then(|a| a.collaborative)
            .unwrap_or(false);
    let name = meta
        .attributes
        .as_ref()
        .and_then(|a| a.name.clone())
        .unwrap_or_default();
    MediaItem {
        kind: MediaKind::Playlist,
        id,
        uri: uri.to_string(),
        name,
        subtitle: if owner.is_empty() {
            "Playlist".to_string()
        } else {
            owner.clone()
        },
        artwork_url: playlist_artwork(meta.attributes.as_ref()),
        playable: true,
        owner_name: owner,
        editable,
        owned,
        item_count: meta.length.unwrap_or(0).max(0) as u32,
        snapshot_id: hex::encode(meta.revision.as_deref().unwrap_or(&[])),
        ..Default::default()
    }
}

pub async fn user_playlists(
    session: &SpotifySession,
    refresh: bool,
) -> Result<Vec<MediaItem>, ApiError> {
    let content = rootlist(session, refresh).await?;
    let me = session.username();
    let items = items_slice(&content);
    let metas = meta_items_slice(&content);
    Ok(items
        .iter()
        .enumerate()
        .filter(|(idx, item)| {
            let viewable = metas
                .get(*idx)
                .is_none_or(|m| m.status_code.unwrap_or(0) < 400);
            item.uri
                .as_deref()
                .is_some_and(|u| u.starts_with("spotify:playlist:"))
                && viewable
        })
        .map(|(idx, item)| {
            let uri = item.uri.as_deref().unwrap_or("");
            match metas.get(idx) {
                Some(meta) => map_playlist_meta(uri, meta, &me),
                None => MediaItem {
                    kind: MediaKind::Playlist,
                    id: uri.rsplit(':').next().unwrap_or_default().to_string(),
                    uri: uri.to_string(),
                    name: "Playlist".to_string(),
                    playable: true,
                    ..Default::default()
                },
            }
        })
        .collect())
}

async fn fetch_playlist_raw(
    session: &SpotifySession,
    id: &str,
    from: usize,
    length: usize,
) -> Result<SelectedListContent, ApiError> {
    let endpoint = format!(
        "/playlist/v2/playlist/{id}?decorate=revision,attributes,length,owner&from={from}&length={length}"
    );
    let api = session.api();
    let bytes = retry_read(|| api.request(&Method::GET, &endpoint, None, None))
        .await
        .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?;
    SelectedListContent::decode(bytes.as_ref())
        .map_err(|e| ApiError::new(ErrorCode::ProviderIncompatible, e.to_string()))
}

fn map_local_track(uri: &str) -> MediaItem {
    let decode = |part: &str| {
        url::form_urlencoded::parse(format!("x={part}").as_bytes())
            .next()
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default()
    };
    let parts: Vec<&str> = uri.splitn(6, ':').collect();
    let part = |idx: usize| parts.get(idx).map(|p| decode(p)).unwrap_or_default();
    let artist = part(2);
    let album = part(3);
    let title = part(4);
    let secs: u32 = part(5).parse().unwrap_or(0);
    MediaItem {
        kind: MediaKind::Track,
        uri: uri.to_string(),
        name: title,
        subtitle: artist.clone(),
        artists: if artist.is_empty() {
            Vec::new()
        } else {
            vec![ArtistRef {
                id: String::new(),
                uri: String::new(),
                name: artist,
            }]
        },
        album: if album.is_empty() {
            None
        } else {
            Some(AlbumRef {
                id: String::new(),
                uri: String::new(),
                name: album,
            })
        },
        duration_ms: secs.saturating_mul(1000),
        playable: false,
        ..Default::default()
    }
}

pub async fn get_playlist_page(
    session: &SpotifySession,
    id: &str,
    offset: usize,
    limit: usize,
    sort: &str,
    filter: &str,
) -> Result<CollectionPage, ApiError> {
    let limit = limit.clamp(1, 100);
    let content = fetch_playlist_raw(session, id, offset, limit).await?;
    let total = content.length.unwrap_or(0).max(0) as usize;
    let raw_items = items_slice(&content);

    let track_uris: Vec<String> = raw_items
        .iter()
        .filter_map(|i| i.uri.as_deref())
        .filter(|u| u.starts_with("spotify:track:"))
        .map(str::to_string)
        .collect();
    let episode_uris: Vec<String> = raw_items
        .iter()
        .filter_map(|i| i.uri.as_deref())
        .filter(|u| u.starts_with("spotify:episode:"))
        .map(str::to_string)
        .collect();

    let mut media_map: HashMap<String, MediaItem> = HashMap::new();
    if !track_uris.is_empty() {
        let fetched = session
            .get_tracks(&track_uris)
            .await
            .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?;
        for (uri, track) in track_uris.into_iter().zip(fetched) {
            if let Some(t) = track {
                media_map.insert(uri, map_track(&t));
            }
        }
    }
    if !episode_uris.is_empty() {
        let fetched = session
            .get_episodes(&episode_uris)
            .await
            .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?;
        for (uri, ep) in episode_uris.into_iter().zip(fetched) {
            if let Some(e) = ep {
                media_map.insert(uri, map_episode(&e));
            }
        }
    }

    let mut entries: Vec<CollectionEntry> = raw_items
        .iter()
        .enumerate()
        .map(|(i, raw)| {
            let source_index = (offset + i) as u32;
            let uri = raw.uri.as_deref().unwrap_or("");
            let ts = raw
                .attributes
                .as_ref()
                .and_then(|a| a.timestamp)
                .unwrap_or(0);
            let added_at = if ts > 0 {
                DateTime::<Utc>::from_timestamp_millis(ts)
                    .unwrap_or_default()
                    .to_rfc3339()
            } else {
                String::new()
            };
            if uri.starts_with("spotify:local:") {
                CollectionEntry {
                    occurrence_id: format!("pl:{id}:{source_index}:{uri}"),
                    source_index,
                    added_at,
                    available: false,
                    item: map_local_track(uri),
                }
            } else if let Some(item) = media_map.get(uri) {
                CollectionEntry {
                    occurrence_id: format!("pl:{id}:{source_index}:{uri}"),
                    source_index,
                    added_at,
                    available: true,
                    item: item.clone(),
                }
            } else {
                CollectionEntry {
                    occurrence_id: format!("pl:{id}:{source_index}:{uri}"),
                    source_index,
                    added_at,
                    available: false,
                    item: MediaItem {
                        kind: MediaKind::Track,
                        uri: uri.to_string(),
                        name: "Unavailable item".to_string(),
                        playable: false,
                        ..Default::default()
                    },
                }
            }
        })
        .collect();

    if !filter.trim().is_empty() {
        entries = filter_entries(&entries, filter);
    }
    sort_entries(&mut entries, sort);

    let me = session.username();
    let owner = content.owner_username.clone().unwrap_or_default();
    let owned = !owner.is_empty() && owner == me;
    let editable = owned
        || content
            .attributes
            .as_ref()
            .and_then(|a| a.collaborative)
            .unwrap_or(false);
    let next_offset = offset + raw_items.len();
    let next_cursor = if next_offset < total && !raw_items.is_empty() {
        next_offset.to_string()
    } else {
        String::new()
    };

    Ok(CollectionPage {
        collection_key: format!("playlist:{id}"),
        kind: "playlist".to_string(),
        title: content
            .attributes
            .as_ref()
            .and_then(|a| a.name.clone())
            .unwrap_or_default(),
        subtitle: format!("{total} items"),
        description: content
            .attributes
            .as_ref()
            .and_then(|a| a.description.clone())
            .unwrap_or_default(),
        artwork_url: playlist_artwork(content.attributes.as_ref()),
        context_uri: format!("spotify:playlist:{id}"),
        snapshot_id: hex::encode(rev_bytes(&content)),
        editable,
        owned,
        items: entries,
        total: total as u32,
        offset: offset as u32,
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

fn build_changes(session: &SpotifySession, base_revision: &[u8], ops: Vec<Op>) -> ListChanges {
    ListChanges {
        base_revision: Some(base_revision.to_vec()),
        deltas: vec![Delta {
            base_version: None,
            ops,
            info: Some(ChangeInfo {
                user: Some(session.username()),
                timestamp: Some(now_ms()),
            }),
        }],
        want_resulting_revisions: Some(true),
        want_sync_result: Some(true),
    }
}

fn proto_item(uri: &str, timestamp: bool, public: Option<bool>) -> Item {
    Item {
        uri: Some(uri.to_string()),
        attributes: Some(ItemAttributes {
            added_by: None,
            timestamp: timestamp.then(now_ms),
            public,
            item_id: None,
        }),
    }
}

fn add_op(items: Vec<Item>, from_index: Option<i32>) -> Op {
    Op {
        kind: Some(playlist4::OP_ADD),
        add: Some(Add {
            from_index,
            items,
            add_last: from_index.is_none().then_some(true),
            add_first: None,
        }),
        ..Default::default()
    }
}

fn remove_op(index: i32, uri: &str) -> Op {
    Op {
        kind: Some(playlist4::OP_REM),
        rem: Some(Rem {
            from_index: Some(index),
            length: Some(1),
            items: vec![proto_item(uri, false, None)],
            items_as_key: None,
        }),
        ..Default::default()
    }
}

fn rename_op(name: Option<&str>, description: Option<&str>) -> Op {
    Op {
        kind: Some(playlist4::OP_UPDATE_LIST_ATTRIBUTES),
        update_list_attributes: Some(UpdateListAttributes {
            new_attributes: Some(ListAttributesPartialState {
                values: Some(ListAttributes {
                    name: name.map(str::to_string),
                    description: description.map(str::to_string),
                    ..Default::default()
                }),
            }),
        }),
        ..Default::default()
    }
}

fn parse_playlist_id(id: &str) -> Result<SpotifyId, ApiError> {
    SpotifyId::from_base62(id)
        .map_err(|_| ApiError::new(ErrorCode::InvalidRequest, "Invalid playlist ID"))
}

fn map_mutation_error(err: spotify_native::Error) -> ApiError {
    let msg = err.to_string();
    if msg.contains("HTTP 412") || msg.contains("FailedPrecondition") {
        ApiError::new(
            ErrorCode::Conflict,
            "The playlist changed. Reload it before making changes.",
        )
    } else if msg.contains("HTTP 401") {
        ApiError::new(ErrorCode::Unauthenticated, "Not logged in to Spotify.")
    } else if msg.contains("HTTP 403") {
        ApiError::new(
            ErrorCode::UnsupportedFeature,
            "You do not have permission to edit this playlist.",
        )
    } else if msg.contains("HTTP 429") {
        ApiError::new(
            ErrorCode::RateLimited,
            "Spotify rate-limited this request. Try again shortly.",
        )
    } else if msg.contains("HTTP 400") {
        ApiError::new(ErrorCode::InvalidRequest, msg)
    } else {
        ApiError::new(ErrorCode::MutationUncertain, msg)
    }
}

pub async fn create_playlist(
    session: &SpotifySession,
    name: &str,
    description: &str,
    public: bool,
) -> Result<MediaItem, ApiError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(ApiError::new(
            ErrorCode::InvalidRequest,
            "Playlist name cannot be empty",
        ));
    }
    let mut raw = [0u8; 16];
    rand::RngCore::fill_bytes(&mut rand::rng(), &mut raw);
    let id = SpotifyId::from_raw(&raw)
        .map_err(|_| ApiError::new(ErrorCode::InternalError, "Invalid generated playlist ID"))?
        .to_base62();
    let desc = (!description.trim().is_empty()).then_some(description.trim());
    let changes = build_changes(
        session,
        NEW_PLAYLIST_REVISION,
        vec![rename_op(Some(trimmed), desc)],
    );
    let reply = session
        .api()
        .post_playlist_changes(&parse_playlist_id(&id)?, &changes)
        .await
        .map_err(map_mutation_error)?;
    let uri = format!("spotify:playlist:{id}");
    add_to_rootlist(session, &uri, Some(public)).await?;

    let owner = session.username();
    Ok(MediaItem {
        kind: MediaKind::Playlist,
        id,
        uri,
        name: trimmed.to_string(),
        subtitle: owner.clone(),
        playable: true,
        owner_name: owner,
        editable: true,
        owned: true,
        item_count: 0,
        snapshot_id: hex::encode(rev_bytes(&reply)),
        ..Default::default()
    })
}

pub async fn add_items(
    session: &SpotifySession,
    id: &str,
    uris: &[String],
    position: Option<u32>,
) -> Result<String, ApiError> {
    if uris.is_empty() {
        return Err(ApiError::new(ErrorCode::InvalidRequest, "No items to add"));
    }
    let current = fetch_playlist_raw(session, id, 0, 1).await?;
    let items: Vec<Item> = uris.iter().map(|u| proto_item(u, true, None)).collect();
    let from_index = position.map(|p| p as i32);
    let changes = build_changes(
        session,
        rev_bytes(&current),
        vec![add_op(items, from_index)],
    );
    let reply = session
        .api()
        .post_playlist_changes(&parse_playlist_id(id)?, &changes)
        .await
        .map_err(map_mutation_error)?;
    *session.caches.rootlist.lock().await = None;
    Ok(hex::encode(rev_bytes(&reply)))
}

pub async fn remove_items(
    session: &SpotifySession,
    id: &str,
    snapshot_id: &str,
    occurrences: &[PlaylistRemovalOccurrence],
) -> Result<String, ApiError> {
    if snapshot_id.trim().is_empty() {
        return Err(ApiError::new(
            ErrorCode::InvalidRequest,
            "snapshot_id is required to remove playlist items",
        ));
    }
    if occurrences.is_empty() {
        return Err(ApiError::new(
            ErrorCode::InvalidRequest,
            "No occurrences specified",
        ));
    }
    let head = fetch_playlist_raw(session, id, 0, 1).await?;
    let total = head.length.unwrap_or(0).max(0) as usize;
    let current = fetch_playlist_raw(session, id, 0, total.max(1)).await?;
    let current_snap = hex::encode(rev_bytes(&current));
    if snapshot_id != current_snap {
        return Err(ApiError::new(
            ErrorCode::Conflict,
            "The playlist changed. Reload it before removing tracks.",
        ));
    }
    let contents: Vec<&str> = items_slice(&current)
        .iter()
        .map(|i| i.uri.as_deref().unwrap_or(""))
        .collect();
    let mut targets: Vec<(i32, String)> = Vec::new();
    for occ in occurrences {
        let idx = occ.source_index as usize;
        if contents.get(idx).is_some_and(|&listed| listed == occ.uri) {
            targets.push((occ.source_index as i32, occ.uri.clone()));
        } else {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "The selected playlist row has changed. Reload the playlist.",
            ));
        }
    }
    targets.sort_by_key(|(pos, _)| std::cmp::Reverse(*pos));
    targets.dedup();
    let ops: Vec<Op> = targets
        .into_iter()
        .map(|(pos, uri)| remove_op(pos, &uri))
        .collect();
    let changes = build_changes(session, rev_bytes(&current), ops);
    let reply = session
        .api()
        .post_playlist_changes(&parse_playlist_id(id)?, &changes)
        .await
        .map_err(map_mutation_error)?;
    *session.caches.rootlist.lock().await = None;
    Ok(hex::encode(rev_bytes(&reply)))
}

pub async fn reorder_items(
    session: &SpotifySession,
    id: &str,
    snapshot_id: &str,
    range_start: u32,
    insert_before: u32,
    range_length: u32,
) -> Result<String, ApiError> {
    if snapshot_id.trim().is_empty() {
        return Err(ApiError::new(
            ErrorCode::InvalidRequest,
            "snapshot_id is required to reorder playlist items",
        ));
    }
    if range_length == 0 {
        return Err(ApiError::new(
            ErrorCode::InvalidRequest,
            "range_length must be at least 1",
        ));
    }
    let current = fetch_playlist_raw(session, id, 0, 1).await?;
    let current_snap = hex::encode(rev_bytes(&current));
    if snapshot_id != current_snap {
        return Err(ApiError::new(
            ErrorCode::Conflict,
            "The playlist changed. Reload it before reordering tracks.",
        ));
    }
    let total = current.length.unwrap_or(0).max(0) as u32;
    let length = range_length;
    if range_start.saturating_add(length) > total
        || insert_before > total
        || (insert_before > range_start && insert_before < range_start + length)
    {
        return Err(ApiError::new(
            ErrorCode::InvalidRequest,
            "Invalid playlist reorder indices",
        ));
    }
    let op = Op {
        kind: Some(playlist4::OP_MOV),
        mov: Some(Mov {
            from_index: Some(range_start as i32),
            length: Some(length as i32),
            to_index: Some(insert_before as i32),
        }),
        ..Default::default()
    };
    let changes = build_changes(session, rev_bytes(&current), vec![op]);
    let reply = session
        .api()
        .post_playlist_changes(&parse_playlist_id(id)?, &changes)
        .await
        .map_err(map_mutation_error)?;
    Ok(hex::encode(rev_bytes(&reply)))
}

pub async fn make_editable_copy(
    session: &SpotifySession,
    source_id: &str,
    name_override: Option<&str>,
) -> Result<(MediaItem, u32, u32, bool), ApiError> {
    let head = fetch_playlist_raw(session, source_id, 0, 1).await?;
    let total = head.length.unwrap_or(0).max(0) as usize;
    let initial_rev = rev_bytes(&head).to_vec();
    let head_name = head
        .attributes
        .as_ref()
        .and_then(|a| a.name.as_deref())
        .unwrap_or("");
    let head_desc = head
        .attributes
        .as_ref()
        .and_then(|a| a.description.as_deref())
        .unwrap_or("");
    let title = name_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(head_name)
        .to_string();

    let mut copyable_uris = Vec::new();
    let mut omitted: u32 = 0;
    let mut offset = 0;
    while offset < total {
        let page = fetch_playlist_raw(session, source_id, offset, 100).await?;
        if rev_bytes(&page) != initial_rev.as_slice() {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "Source playlist changed while copying. Try again.",
            ));
        }
        let page_items = items_slice(&page);
        if page_items.is_empty() {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "Source playlist returned an incomplete page while copying. Try again.",
            ));
        }
        for item in page_items {
            let u = item.uri.as_deref().unwrap_or("");
            if u.starts_with("spotify:track:") || u.starts_with("spotify:episode:") {
                copyable_uris.push(u.to_string());
            } else {
                omitted = omitted.saturating_add(1);
            }
        }
        offset += page_items.len();
    }
    if offset != total || copyable_uris.len() + omitted as usize != total {
        return Err(ApiError::new(
            ErrorCode::Conflict,
            "Source playlist item count did not match expected length. Try again.",
        ));
    }

    let mut created = create_playlist(session, &title, head_desc, false).await?;
    for chunk in copyable_uris.chunks(100) {
        let snap = add_items(session, &created.id, chunk, None).await?;
        created.snapshot_id = snap;
    }
    created.item_count = copyable_uris.len() as u32;

    let created_head = fetch_playlist_raw(session, &created.id, 0, 1).await?;
    let dest_verified = created_head.length.unwrap_or(0).max(0) as usize == copyable_uris.len();
    let final_head = fetch_playlist_raw(session, source_id, 0, 1).await?;
    let original_removed =
        if dest_verified && omitted == 0 && rev_bytes(&final_head) == initial_rev.as_slice() {
            let original_uri = format!("spotify:playlist:{source_id}");
            unlist(session, &original_uri).await.unwrap_or(false)
        } else {
            false
        };
    Ok((
        created,
        copyable_uris.len() as u32,
        omitted,
        original_removed,
    ))
}

async fn add_to_rootlist(
    session: &SpotifySession,
    uri: &str,
    public: Option<bool>,
) -> Result<(), ApiError> {
    let current = rootlist(session, true).await?;
    let changes = build_changes(
        session,
        rev_bytes(&current),
        vec![add_op(vec![proto_item(uri, true, public)], Some(0))],
    );
    session
        .api()
        .post_rootlist_changes(&changes)
        .await
        .map_err(map_mutation_error)?;
    *session.caches.rootlist.lock().await = None;
    Ok(())
}

pub async fn list(session: &SpotifySession, uri: &str) -> Result<(), ApiError> {
    let existing = listed_uris(session).await?;
    if existing.iter().any(|u| u == uri) {
        return Ok(());
    }
    add_to_rootlist(session, uri, None).await
}

pub async fn unlist(session: &SpotifySession, uri: &str) -> Result<bool, ApiError> {
    let current = rootlist(session, true).await?;
    let Some(pos) = items_slice(&current)
        .iter()
        .position(|item| item.uri.as_deref() == Some(uri))
    else {
        return Ok(false);
    };
    let changes = build_changes(
        session,
        rev_bytes(&current),
        vec![remove_op(pos as i32, uri)],
    );
    session
        .api()
        .post_rootlist_changes(&changes)
        .await
        .map_err(map_mutation_error)?;
    *session.caches.rootlist.lock().await = None;
    Ok(true)
}
