import QtQuick
import Quickshell
import "plugin" as Plugin

ShellRoot {
  id: test
  property var finishFirstPage: null
  property var offsets: []
  Plugin.Service { id: service; manifest: ({id: "quickshell.spotify"}) }
  Plugin.Panel { id: panel; service: service; opened: true }

  function playlist(id, owner, collaborative) {
    return { type: "playlist", id: id, uri: "spotify:playlist:" + id,
      name: id, owner: {id: owner}, collaborative: collaborative }
  }

  Timer {
    interval: 50
    running: true
    onTriggered: {
      service.currentUserId = "me"
      service.api.nativeSession = {
        request: function(method, path, query, body, done) {
          if (path === "/me/playlists") {
            test.offsets.push(0)
            test.finishFirstPage = done
          } else if (path.endsWith("offset=30")) {
            test.offsets.push(30)
            done(200, {items: [test.playlist("Followed", "other", false)],
              next: "/me/playlists?offset=60"}, "")
          } else if (path.endsWith("offset=60")) {
            test.offsets.push(60)
            done(200, {items: [test.playlist("Mine", "me", false),
              test.playlist("Shared", "other", true)], next: null}, "")
          } else done(200, [], "")
          return null
        }
      }
      service.loadSidebarPlaylists()
      panel.openPlaylistPicker({kind: "item", type: "track", name: "Test song"})
      finish.start()
    }
  }

  Timer {
    id: finish
    interval: 300
    onTriggered: {
      test.finishFirstPage(200, {items: [test.playlist("Saved", "other", false)],
        next: "/me/playlists?offset=30"}, "")
      verify.start()
    }
  }

  function findList(item) {
    if (item.objectName === "playlistPickerList") return item
    for (const child of item.children) {
      const match = findList(child)
      if (match) return match
    }
    return null
  }

  Timer {
    id: verify
    interval: 300
    onTriggered: {
      let list = null
      for (const child of panel.data)
        if (child.contentItem && !list) list = test.findList(child.contentItem)
      if (JSON.stringify(test.offsets) !== "[0,30,60]" || service.playlistsNext
          || !list || list.count !== 2 || list.model.map(p => p.name).join(",") !== "Mine,Shared")
        console.error("Playlist picker pagination failed at offsets", JSON.stringify(test.offsets))
      else console.log("PLAYLIST_PICKER_PASS")
      Qt.quit()
    }
  }
}
