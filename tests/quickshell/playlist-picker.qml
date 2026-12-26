import QtQuick
import "plugin/components" as Spotify

Window {
    id: win
    width: 650
    height: 650
    visible: true

    QtObject {
        id: service
        property bool devicePicker: false
        property var playlists: []
        signal accountReset()
        function t(key) { return key }
    }
    QtObject {
        id: browser
        property var svc: service
        property var page: ({})
    }
    QtObject { id: registry; property int held: 0 }
    Spotify.PlayerPopup { id: dialog; browser: browser; registry: registry }

    Timer {
        running: true
        onTriggered: {
            dialog.show("addPlaylist", {item: {uri: "spotify:track:fixture"}})
            if (dialog.rows.length !== 1) {
                console.error("Expected only the create action before the playlists arrive")
                Qt.exit(1)
                return
            }
            service.playlists = Array.from({length: 50}, (_, i) =>
                ({id: String(i), name: "Followed playlist " + i, editable: false})).concat([
                    {id: "owned", name: "Owned later", editable: true},
                    {id: "collaborative", name: "Collaborative later", editable: true}
                ])
            const labels = dialog.rows.map(row => row.label)
            if (JSON.stringify(labels) !== JSON.stringify(["create", "Owned later", "Collaborative later"])) {
                console.error("Unexpected playlist destinations: " + labels.join(", "))
                Qt.exit(1)
                return
            }
            console.info("QUICKSHELL_TEST_PASS")
            Qt.quit()
        }
    }
}
