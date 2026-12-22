import QtQuick
import Quickshell.Io
import "Format.js" as F

Process {
    id: root
    signal unavailable()
    function open(p, artwork) {
        let item = p.item
        if (running || !item || item.kind !== "track") return
        let song = {id: item.uri, title: item.name, artist: F.artist(item),
            album: item.album ? item.album.name : "", duration: p.duration_ms / 1000,
            coverUrl: F.artwork(item.artwork_url, artwork), positionSeconds: F.position(p, Date.now(), true) / 1000}
        command = ["/usr/bin/omarchy-shell", "stappmus.lyrics", "lyrics", JSON.stringify(song)]
        running = true
    }
    onExited: code => { if (code !== 0) root.unavailable() }
}
