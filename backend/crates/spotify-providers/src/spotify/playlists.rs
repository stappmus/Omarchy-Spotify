//! Playlist reads and snapshot-validated transactional mutations over
//! Spotify's native playlist/v2 protobuf interface.

use super::mapping::{map_episode, map_track};
use super::session::SpotifySession;
use super::transport::retry_read;
use chrono::{DateTime, Utc};
use http::Method;
use librespot_core::SpotifyId;
use librespot_protocol::playlist4_external::{
    Add, ChangeInfo, Delta, Item, ItemAttributes, ListAttributes, ListAttributesPartialState,
    ListChanges, MetaItem, Mov, Op, Rem, SelectedListContent, UpdateListAttributes, op::Kind,
};
use protobuf::{Message, MessageField};
use spotify_core::artwork::{canonical_image_url, validate_artwork_url};
use spotify_core::collections::{filter_entries, sort_entries};
use spotify_core::error::{ApiError, ErrorCode};
use spotify_core::protocol::{
    AlbumRef, ArtistRef, CollectionEntry, CollectionPage, MediaItem, MediaKind,
    PlaylistRemovalOccurrence,
};
use std::collections::HashMap;
use std::time::{Duration, Instant};

const ROOTLIST_TTL: Duration = Duration::from_secs(30);
const ROOTLIST_LENGTH: usize = 100_000;
const NEW_PLAYLIST_REVISION: &[u8] = b"\0\0\0\0root";

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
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
    let content = SelectedListContent::parse_from_bytes(&bytes)
        .map_err(|e| ApiError::new(ErrorCode::ProviderIncompatible, e.to_string()))?;
    *session.caches.rootlist.lock().await = Some((content.clone(), Instant::now()));
    Ok(content)
}

pub async fn listed_uris(session: &SpotifySession) -> Result<Vec<String>, ApiError> {
    let content = rootlist(session, false).await?;
    Ok(content
        .contents
        .items
        .iter()
        .map(|item| item.uri().to_string())
        .filter(|uri| uri.starts_with("spotify:playlist:"))
        .collect())
}

fn playlist_artwork(attributes: &ListAttributes) -> String {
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
            .max_by_key(|p| size(p.target_name()))
            && let Some(valid) = validate_artwork_url(best.url())
        {
            return valid;
        }
    }
    if attributes.has_picture()
        && !attributes.picture().is_empty()
        && let Some(url) = canonical_image_url(&hex::encode(attributes.picture()))
    {
        return url;
    }
    String::new()
}

fn map_playlist_meta(uri: &str, meta: &MetaItem, current_user: &str) -> MediaItem {
    let id = uri.rsplit(':').next().unwrap_or_default().to_string();
    let owner = meta.owner_username().to_string();
    let owned = !owner.is_empty() && owner == current_user;
    let editable = owned || meta.attributes.collaborative();
    MediaItem {
        kind: MediaKind::Playlist,
        id,
        uri: uri.to_string(),
        name: meta.attributes.name().to_string(),
        subtitle: if owner.is_empty() {
            "Playlist".to_string()
        } else {
            owner.clone()
        },
        artwork_url: playlist_artwork(&meta.attributes),
        playable: true,
        owner_name: owner,
        editable,
        owned,
        item_count: meta.length().max(0) as u32,
        snapshot_id: hex::encode(meta.revision()),
        ..Default::default()
    }
}

pub async fn user_playlists(
    session: &SpotifySession,
    refresh: bool,
) -> Result<Vec<MediaItem>, ApiError> {
    let content = rootlist(session, refresh).await?;
    let me = session.username();
    Ok(content
        .contents
        .items
        .iter()
        .enumerate()
        .filter(|(idx, item)| {
            let viewable = content
                .contents
                .meta_items
                .get(*idx)
                .is_none_or(|m| m.status_code() < 400);
            item.uri().starts_with("spotify:playlist:") && viewable
        })
        .map(|(idx, item)| match content.contents.meta_items.get(idx) {
            Some(meta) => map_playlist_meta(item.uri(), meta, &me),
            None => MediaItem {
                kind: MediaKind::Playlist,
                id: item
                    .uri()
                    .rsplit(':')
                    .next()
                    .unwrap_or_default()
                    .to_string(),
                uri: item.uri().to_string(),
                name: "Playlist".to_string(),
                playable: true,
                ..Default::default()
            },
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
    SelectedListContent::parse_from_bytes(&bytes)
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
    let total = content.length().max(0) as usize;
    let raw_items = &content.contents.items;

    let track_uris: Vec<String> = raw_items
        .iter()
        .map(|i| i.uri().to_string())
        .filter(|u| u.starts_with("spotify:track:"))
        .collect();
    let episode_uris: Vec<String> = raw_items
        .iter()
        .map(|i| i.uri().to_string())
        .filter(|u| u.starts_with("spotify:episode:"))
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
            let uri = raw.uri();
            let added_at = if raw.attributes.timestamp() > 0 {
                DateTime::<Utc>::from_timestamp_millis(raw.attributes.timestamp())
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
    let owner = content.owner_username().to_string();
    let owned = !owner.is_empty() && owner == me;
    let editable = owned || content.attributes.collaborative();
    let next_offset = offset + raw_items.len();
    let next_cursor = if next_offset < total && !raw_items.is_empty() {
        next_offset.to_string()
    } else {
        String::new()
    };

    Ok(CollectionPage {
        collection_key: format!("playlist:{id}"),
        kind: "playlist".to_string(),
        title: content.attributes.name().to_string(),
        subtitle: format!("{total} items"),
        description: content.attributes.description().to_string(),
        artwork_url: playlist_artwork(&content.attributes),
        context_uri: format!("spotify:playlist:{id}"),
        snapshot_id: hex::encode(content.revision()),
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
    let mut info = ChangeInfo::new();
    info.set_user(session.username());
    info.set_timestamp(now_ms());
    let mut changes = ListChanges::new();
    changes.set_base_revision(base_revision.to_vec());
    changes.deltas.push(Delta {
        ops,
        info: MessageField::some(info),
        ..Default::default()
    });
    changes.set_want_resulting_revisions(true);
    changes.set_want_sync_result(true);
    changes
}

fn proto_item(uri: &str, timestamp: bool, public: Option<bool>) -> Item {
    let mut item = Item::new();
    item.set_uri(uri.to_string());
    let mut attrs = ItemAttributes::new();
    if timestamp {
        attrs.set_timestamp(now_ms());
    }
    if let Some(p) = public {
        attrs.set_public(p);
    }
    item.attributes = MessageField::some(attrs);
    item
}

fn add_op(items: Vec<Item>, from_index: Option<i32>) -> Op {
    let mut add = Add::new();
    add.items = items;
    match from_index {
        Some(idx) => add.set_from_index(idx),
        None => add.set_add_last(true),
    }
    let mut op = Op::new();
    op.set_kind(Kind::ADD);
    op.add = MessageField::some(add);
    op
}

fn remove_op(index: i32, uri: &str) -> Op {
    let mut rem = Rem::new();
    rem.set_from_index(index);
    rem.set_length(1);
    rem.items.push(proto_item(uri, false, None));
    let mut op = Op::new();
    op.set_kind(Kind::REM);
    op.rem = MessageField::some(rem);
    op
}

fn rename_op(name: Option<&str>, description: Option<&str>) -> Op {
    let mut values = ListAttributes::new();
    if let Some(n) = name {
        values.set_name(n.to_string());
    }
    if let Some(d) = description {
        values.set_description(d.to_string());
    }
    let mut op = Op::new();
    op.set_kind(Kind::UPDATE_LIST_ATTRIBUTES);
    op.update_list_attributes = MessageField::some(UpdateListAttributes {
        new_attributes: MessageField::some(ListAttributesPartialState {
            values: MessageField::some(values),
            ..Default::default()
        }),
        ..Default::default()
    });
    op
}

fn parse_playlist_id(id: &str) -> Result<SpotifyId, ApiError> {
    SpotifyId::from_base62(id)
        .map_err(|_| ApiError::new(ErrorCode::InvalidRequest, "Invalid playlist ID"))
}

fn map_mutation_error(err: librespot_core::Error) -> ApiError {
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
        snapshot_id: hex::encode(reply.revision()),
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
    let changes = build_changes(session, current.revision(), vec![add_op(items, from_index)]);
    let reply = session
        .api()
        .post_playlist_changes(&parse_playlist_id(id)?, &changes)
        .await
        .map_err(map_mutation_error)?;
    *session.caches.rootlist.lock().await = None;
    Ok(hex::encode(reply.revision()))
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
    let total = head.length().max(0) as usize;
    let current = fetch_playlist_raw(session, id, 0, total.max(1)).await?;
    let current_snap = hex::encode(current.revision());
    if snapshot_id != current_snap {
        return Err(ApiError::new(
            ErrorCode::Conflict,
            "The playlist changed. Reload it before removing tracks.",
        ));
    }
    let contents: Vec<&str> = current.contents.items.iter().map(|i| i.uri()).collect();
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
    // Remove highest index first so earlier positions remain valid.
    targets.sort_by_key(|(pos, _)| std::cmp::Reverse(*pos));
    targets.dedup();
    let ops: Vec<Op> = targets
        .into_iter()
        .map(|(pos, uri)| remove_op(pos, &uri))
        .collect();
    let changes = build_changes(session, current.revision(), ops);
    let reply = session
        .api()
        .post_playlist_changes(&parse_playlist_id(id)?, &changes)
        .await
        .map_err(map_mutation_error)?;
    *session.caches.rootlist.lock().await = None;
    Ok(hex::encode(reply.revision()))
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
    let current_snap = hex::encode(current.revision());
    if snapshot_id != current_snap {
        return Err(ApiError::new(
            ErrorCode::Conflict,
            "The playlist changed. Reload it before reordering tracks.",
        ));
    }
    let total = current.length().max(0) as u32;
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
    let mut mov = Mov::new();
    mov.set_from_index(range_start as i32);
    mov.set_length(length as i32);
    mov.set_to_index(insert_before as i32);
    let mut op = Op::new();
    op.set_kind(Kind::MOV);
    op.mov = MessageField::some(mov);
    let changes = build_changes(session, current.revision(), vec![op]);
    let reply = session
        .api()
        .post_playlist_changes(&parse_playlist_id(id)?, &changes)
        .await
        .map_err(map_mutation_error)?;
    Ok(hex::encode(reply.revision()))
}

pub async fn make_editable_copy(
    session: &SpotifySession,
    source_id: &str,
    name_override: Option<&str>,
) -> Result<(MediaItem, u32, u32, bool), ApiError> {
    let head = fetch_playlist_raw(session, source_id, 0, 1).await?;
    let total = head.length().max(0) as usize;
    let initial_rev = head.revision().to_vec();
    let title = name_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| head.attributes.name())
        .to_string();

    let mut copyable_uris = Vec::new();
    let mut omitted: u32 = 0;
    let mut offset = 0;
    while offset < total {
        let page = fetch_playlist_raw(session, source_id, offset, 100).await?;
        if page.revision() != initial_rev.as_slice() {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "Source playlist changed while copying. Try again.",
            ));
        }
        if page.contents.items.is_empty() {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "Source playlist returned an incomplete page while copying. Try again.",
            ));
        }
        for item in &page.contents.items {
            let u = item.uri();
            if u.starts_with("spotify:track:") || u.starts_with("spotify:episode:") {
                copyable_uris.push(u.to_string());
            } else {
                omitted = omitted.saturating_add(1);
            }
        }
        offset += page.contents.items.len();
    }
    if offset != total || copyable_uris.len() + omitted as usize != total {
        return Err(ApiError::new(
            ErrorCode::Conflict,
            "Source playlist item count did not match expected length. Try again.",
        ));
    }

    let mut created =
        create_playlist(session, &title, head.attributes.description(), false).await?;
    for chunk in copyable_uris.chunks(100) {
        let snap = add_items(session, &created.id, chunk, None).await?;
        created.snapshot_id = snap;
    }
    created.item_count = copyable_uris.len() as u32;

    // Verify destination item count AND source revision, and only unlist the
    // original when zero items were omitted so content is never lost (H16).
    let created_head = fetch_playlist_raw(session, &created.id, 0, 1).await?;
    let dest_verified = created_head.length().max(0) as usize == copyable_uris.len();
    let final_head = fetch_playlist_raw(session, source_id, 0, 1).await?;
    let original_removed =
        if dest_verified && omitted == 0 && final_head.revision() == initial_rev.as_slice() {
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
        current.revision(),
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
    let Some(pos) = current
        .contents
        .items
        .iter()
        .position(|item| item.uri() == uri)
    else {
        return Ok(false);
    };
    let changes = build_changes(
        session,
        current.revision(),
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
