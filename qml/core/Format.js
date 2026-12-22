.pragma library

function neutral(value) {
    return String(value || "").slice(0, 512).replace(/</g, "‹").replace(/>/g, "›")
        .replace(/[\u0000-\u001f\u202a-\u202e\u2066-\u2069]/g, " ")
}

function clock(ms) {
    var s = Math.max(0, Math.floor(ms / 1000) || 0)
    function pad(n) { return n < 10 ? "0" + n : String(n) }
    return (s >= 3600 ? Math.floor(s / 3600) + ":" + pad(Math.floor(s / 60) % 60)
                      : Math.floor(s / 60)) + ":" + pad(s % 60)
}

function position(p, now, visible) {
    var elapsed = visible && p.status === "playing" && p.position_observed_at_ms > 0
        ? Math.max(0, now - p.position_observed_at_ms) : 0
    return Math.max(0, Math.min(p.duration_ms || 0, (p.position_ms || 0)
        + elapsed * (p.playback_rate === undefined ? 1 : p.playback_rate)))
}

function artwork(url, enabled) {
    if (!enabled || !url || url.length > 4096) return ""
    return /^https:\/\/(?:i\.scdn\.co|mosaic\.scdn\.co|t\.scdn\.co|newjams-images\.scdn\.co|dailymix-images\.scdn\.co|lineup-images\.scdn\.co|charts-images\.scdn\.co|image-cdn-[a-z0-9-]+\.spotifycdn\.com|wrapped-images\.spotifycdn\.com|seeded-session-images\.scdn\.co|pickasso\.spotifycdn\.com|thisis-images\.spotifycdn\.com|blend-playlist-covers\.spotifycdn\.com)\/[^\s\\]+$/.test(url) ? url : ""
}

function bootstrap(raw) {
    try {
        var hint = JSON.parse(raw)
        if (hint.schema_version === 1 && hint.protocol_version === 2 && hint.has_credentials === true)
            return hint
    } catch (_) {}
    return {}
}

function mode(label) {
    return label === "Always connected" ? "always_connected"
        : label === "On demand" ? "on_demand" : "automatic"
}

function artist(item) {
    return (item.artists || []).map(function(a) { return a.name }).join(", ") || item.subtitle || item.artist || ""
}

function occurrence(entry) {
    return {uri: entry.item.uri, source_index: entry.source_index, occurrence_id: entry.occurrence_id}
}

function move(entry, delta) {
    return {range_start: entry.source_index, insert_before: entry.source_index + (delta > 0 ? 2 : -1), range_length: 1}
}

function load(entry, rows, context) {
    var item = entry.item
    if (item.kind !== "track" && item.kind !== "episode") return {context_uri: item.uri}
    if (context) return {context_uri: context,
        offset_occurrence_id: entry.occurrence_id, offset_index: entry.source_index}
    var playable = rows.filter(function(e) {
        return e.item && e.available !== false && e.item.playable !== false
            && (e.item.kind === "track" || e.item.kind === "episode")
    })
    var index = playable.findIndex(function(e) {
        return e === entry || (entry.occurrence_id && e.occurrence_id === entry.occurrence_id)
    })
    if (index < 0) return {uris: [item.uri]}
    // The engine caps custom lists at 100. Keep the chosen occurrence in
    // range even if the user clicked an item deep in a paginated library.
    if (playable.length > 100) {
        playable = playable.slice(index).concat(playable.slice(0, index)).slice(0, 100)
        index = 0
    }
    return {uris: playable.map(function(e) { return e.item.uri }), offset_index: index}
}
