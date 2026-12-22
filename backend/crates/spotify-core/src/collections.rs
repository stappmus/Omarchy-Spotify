//! Pure collection sorting, filtering, and playback-sequence helpers.

use crate::protocol::CollectionEntry;

pub const MAX_CUSTOM_PLAYBACK_URIS: usize = 100;

/// Filters entries case-insensitively across title, subtitle, artist names, and album name.
pub fn filter_entries(entries: &[CollectionEntry], query: &str) -> Vec<CollectionEntry> {
    let needle = query.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return entries.to_vec();
    }
    let terms: Vec<&str> = needle.split_whitespace().collect();
    entries
        .iter()
        .filter(|entry| {
            let item = &entry.item;
            let hay_name = item.name.to_ascii_lowercase();
            let hay_sub = item.subtitle.to_ascii_lowercase();
            let hay_album = item
                .album
                .as_ref()
                .map(|a| a.name.to_ascii_lowercase())
                .unwrap_or_default();
            terms.iter().all(|term| {
                hay_name.contains(term)
                    || hay_sub.contains(term)
                    || hay_album.contains(term)
                    || item
                        .artists
                        .iter()
                        .any(|a| a.name.to_ascii_lowercase().contains(term))
            })
        })
        .cloned()
        .collect()
}

/// Sorts entries by the supported UI sort keys while keeping `default` stable.
pub fn sort_entries(entries: &mut [CollectionEntry], sort: &str) {
    match sort {
        "title" | "title_asc" => entries.sort_by(|a, b| {
            a.item
                .name
                .to_lowercase()
                .cmp(&b.item.name.to_lowercase())
                .then_with(|| a.source_index.cmp(&b.source_index))
        }),
        "title_desc" => entries.sort_by(|a, b| {
            b.item
                .name
                .to_lowercase()
                .cmp(&a.item.name.to_lowercase())
                .then_with(|| a.source_index.cmp(&b.source_index))
        }),
        "artist" | "artist_asc" => entries.sort_by(|a, b| {
            a.item
                .subtitle
                .to_lowercase()
                .cmp(&b.item.subtitle.to_lowercase())
                .then_with(|| a.item.name.to_lowercase().cmp(&b.item.name.to_lowercase()))
        }),
        "added_desc" | "recent" => entries.sort_by(|a, b| {
            b.added_at
                .cmp(&a.added_at)
                .then_with(|| a.source_index.cmp(&b.source_index))
        }),
        "added_asc" => entries.sort_by(|a, b| {
            a.added_at
                .cmp(&b.added_at)
                .then_with(|| a.source_index.cmp(&b.source_index))
        }),
        "duration_asc" => entries.sort_by(|a, b| {
            a.item
                .duration_ms
                .cmp(&b.item.duration_ms)
                .then_with(|| a.source_index.cmp(&b.source_index))
        }),
        "duration_desc" => entries.sort_by(|a, b| {
            b.item
                .duration_ms
                .cmp(&a.item.duration_ms)
                .then_with(|| a.source_index.cmp(&b.source_index))
        }),
        _ => {}
    }
}

/// Builds a custom playback URI sequence starting at `start_occurrence_id` (or
/// index 0), wrapping once, skipping unavailable/unplayable entries, and capped
/// at `MAX_CUSTOM_PLAYBACK_URIS`. Returns `(uris, truncated)`.
pub fn build_playback_sequence(
    entries: &[CollectionEntry],
    start_occurrence_id: Option<&str>,
) -> (Vec<String>, bool) {
    if entries.is_empty() {
        return (Vec::new(), false);
    }
    let start_idx = start_occurrence_id
        .and_then(|occ| entries.iter().position(|e| e.occurrence_id == occ))
        .unwrap_or(0);

    let ordered = entries[start_idx..]
        .iter()
        .chain(entries[..start_idx].iter())
        .filter(|e| e.available && e.item.playable && !e.item.uri.is_empty());

    let mut uris = Vec::new();
    let mut truncated = false;
    for entry in ordered {
        if uris.len() >= MAX_CUSTOM_PLAYBACK_URIS {
            truncated = true;
            break;
        }
        uris.push(entry.item.uri.clone());
    }
    (uris, truncated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::MediaItem;

    fn entry(idx: u32, uri: &str, name: &str, available: bool) -> CollectionEntry {
        CollectionEntry {
            occurrence_id: format!("occ:{idx}"),
            source_index: idx,
            added_at: String::new(),
            available,
            item: MediaItem {
                uri: uri.into(),
                name: name.into(),
                playable: available,
                ..Default::default()
            },
        }
    }

    #[test]
    fn playback_sequence_wraps_from_clicked_occurrence_and_skips_unavailable() {
        let items = vec![
            entry(0, "spotify:track:a", "A", true),
            entry(1, "spotify:track:dead", "Dead", false),
            entry(2, "spotify:track:a", "A duplicate", true),
            entry(3, "spotify:track:b", "B", true),
        ];
        let (uris, truncated) = build_playback_sequence(&items, Some("occ:2"));
        assert!(!truncated);
        assert_eq!(
            uris,
            vec!["spotify:track:a", "spotify:track:b", "spotify:track:a"]
        );
    }

    #[test]
    fn playback_sequence_caps_at_100_and_flags_truncation() {
        let items: Vec<_> = (0..120)
            .map(|i| entry(i, &format!("spotify:track:t{i}"), "T", true))
            .collect();
        let (uris, truncated) = build_playback_sequence(&items, None);
        assert_eq!(uris.len(), 100);
        assert!(truncated);
    }
}
