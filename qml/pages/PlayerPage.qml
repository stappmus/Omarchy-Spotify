import QtQuick
import QtQuick.Layouts
import QtQuick.Controls as QQ
import qs.Commons as C
import "../components/theme"
import qs.Ui as Ui
import "../components"
import "../core"

FocusScope {
    id: app
    required property var svc
    signal dismiss()
    readonly property bool narrow: width < 860
    readonly property var focused: Window.window ? Window.window.activeFocusItem : null
    readonly property bool typing: !!focused && ("echoMode" in focused || "acceptableInput" in focused)
    readonly property bool settingsOpen: browserModel.tab === "settings" && !browserModel.searching
    readonly property string issue: svc.errorCode || svc.playback.error_code || svc.receiver.error_code || ""
    readonly property string status: svc.notice || (issue ? svc.problem(issue, svc.playback.error_message || svc.receiver.error_message)
        : svc.pending.target_device_name ? svc.deviceLabel : "")
    readonly property var links: [["home","󰋜"],["discover","󰍉"],["queue","󰲸"],["liked","󰋑"],["albums","󰀥"],["artists","󰠃"],["shows","󰦔"]]
    LayoutMirroring.enabled: C.I18n.rightToLeft
    LayoutMirroring.childrenInherit: true
    focus: true
    clip: true

    function start(payload) {
        forceActiveFocus()
        if (payload.item && ["artist", "album", "playlist", "show"].includes(payload.tab))
            browserModel.go(payload.tab, Object.assign({}, payload.item, {kind: payload.tab}))
        else if (["home","discover","queue","settings","playlists"].includes(payload.tab)) browserModel.go(payload.tab)
        else if (payload.tab === "devices" && svc.signedIn) popup.show("devices")
        else if (payload.tab === "search") run("search")
        browserModel.ensure()
    }

    function run(id) {
        let m = svc.now
        if (popup.visible) {
            if (id === "escape" || id === "help") popup.close()
            return
        }
        if (id === "escape") {
            if (browserModel.query || browserModel.global || search.activeFocus) {
                browserModel.search("", false)
                content.forceActiveFocus()
            } else if (typing) homeButton.forceActiveFocus()
            else if (!browserModel.back()) dismiss()
        } else if (id === "help") popup.show(id)
        else if (!svc.signedIn) return
        else if (id === "back") browserModel.back()
        else if (id === "search") {
            if (settingsOpen) browserModel.go("home")
            browserModel.search(browserModel.query, search.activeFocus ? !browserModel.global : true)
            search.forceActiveFocus()
            search.selectAll()
        } else if (id === "zone") {
            if (sidebar.activeFocus && !settingsOpen) search.forceActiveFocus()
            else if (settingsOpen && !content.activeFocus) content.forceActiveFocus()
            else if (header.activeFocus && !settingsOpen) results.focusList()
            else if (content.activeFocus) footer.forceActiveFocus()
            else homeButton.forceActiveFocus()
        } else if (["devices","sleep"].includes(id)) popup.show(id)
        else if (["home","queue","settings"].includes(id)) browserModel.go(id)
        else if (id === "artist" && m.artists && m.artists.length) browserModel.go("artist", Object.assign({kind:"artist"},m.artists[0]))
        else if (id === "album" && m.album && m.album.id) browserModel.go("album", Object.assign({kind:"album"},m.album))
        else if (id === "more" && results.selectedEntry.item) browserModel.menu(results.selectedEntry)
        else svc.transportAction(id)
    }

    ActionRegistry {
        id: shortcuts
        typing: app.typing
        hints: app.svc.settings.shortcutHints !== "Off"
        lyrics: app.svc.showLyrics
    }
    BrowserModel {
        id: browserModel
        objectName: "browser"
        svc: app.svc
        active: app.visible
        onMenu: entry => popup.show(entry.copy ? "makeCopy" : entry.add ? "addPlaylist" : "more", entry)
    }
    Component.onDestruction: browserModel.cancel()
    PlayerPopup { id: popup; registry: shortcuts; browser: browserModel }
    onActiveFocusChanged: if (!activeFocus) shortcuts.held = 0
    Keys.onPressed: event => {
        if (shortcuts.modifier(event.key, true)) return
        let key = C.Util.readingKey(event)
        let id = shortcuts.match(key, event.modifiers)
        if (id) {
            if (!event.isAutoRepeat || ["up","down","forward","rewind"].includes(id)) run(id)
            event.accepted = true
        } else if (!typing && !event.modifiers && focused && [Qt.Key_Up, Qt.Key_Down, Qt.Key_Left, Qt.Key_Right].includes(key)) {
            focused.nextItemInFocusChain(key === Qt.Key_Down || key === Qt.Key_Right).forceActiveFocus(Qt.TabFocusReason)
            event.accepted = true
        }
    }
    Keys.onReleased: event => shortcuts.modifier(event.key, false)

    component Nav: ControlButton {
        Layout.fillWidth: true
        alignStart: true
        required property var pageModel
        label: pageModel.svc.t(action)
        selected: pageModel.tab === action && !pageModel.searching
        onClicked: pageModel.go(action)
    }
    component Surface: Rectangle {
        color: C.Style.normalFill
        border.color: C.Style.normalBorderColor
        clip: true
    }

    ColumnLayout {
        anchors.fill: parent
        anchors.margins: app.narrow ? 10 : C.Style.space(16)
        spacing: C.Style.space(10)
        RowLayout {
            Layout.fillHeight: true
            Layout.fillWidth: true
            spacing: C.Style.space(12)
            Surface {
                Layout.preferredWidth: app.narrow ? 158 : Math.min(240, app.width * 0.205)
                Layout.fillHeight: true
                visible: app.svc.signedIn
                FocusScope {
                    id: sidebar
                    anchors.fill: parent
                    anchors.margins: 6
                    ColumnLayout {
                        anchors.fill: parent
                        spacing: 1
                        ControlButton {
                            id: homeButton
                            Layout.fillWidth: true
                            alignStart: true
                            icon: ""
                            glyphSize: Theme.font.display
                            label: "Spotify"
                            implicitHeight: C.Style.space(44)
                            onClicked: browserModel.go("home")
                        }
                        Rectangle { Layout.fillWidth: true; implicitHeight: 1; color: C.Style.selectedFill }
                        Repeater {
                            model: app.links.map(link => ({tab:link[0], icon:link[1], page:browserModel, keys:shortcuts, sidebar:sidebar}))
                            ColumnLayout {
                                id: navItem
                                required property var modelData
                                Layout.fillWidth: true
                                spacing: 1
                                Label {
                                    visible: navItem.modelData.tab === "liked"
                                    Layout.leftMargin: 8
                                    Layout.topMargin: 6
                                    muted: true
                                    font.capitalization: Font.AllUppercase
                                    text: navItem.modelData.page.svc.t("library")
                                }
                                Nav {
                                    pageModel: navItem.modelData.page
                                    registry: navItem.modelData.keys
                                    action: navItem.modelData.tab
                                    icon: navItem.modelData.icon
                                    implicitHeight: Math.min(C.Style.space(36), Math.floor(navItem.modelData.sidebar.height / 14))
                                }
                            }
                        }
                        RowLayout {
                            spacing: 0
                            Nav { pageModel: browserModel; registry: shortcuts; action: "playlists"; icon: "󰲸" }
                            ControlButton {
                                icon: "󰐕"
                                description: app.svc.t("create")
                                onClicked: popup.show("create")
                            }
                        }
                        ListView {
                            id: playlists
                            readonly property var browser: results.browser
                            Layout.fillWidth: true
                            Layout.fillHeight: true
                            clip: true
                            focusPolicy: Qt.TabFocus
                            model: app.svc.playlists
                            snapMode: ListView.SnapToItem
                            QQ.ScrollBar.vertical: QQ.ScrollBar {}
                            Keys.onReturnPressed: if (currentItem) browser.go("playlist", model[currentIndex])
                            delegate: ControlButton {
                                required property var modelData
                                required property int index
                                readonly property var list: ListView.view
                                width: list.width - 7
                                visible: list.moving || (y >= list.contentY - 0.5 && y + height <= list.contentY + list.height + 0.5)
                                alignStart: true
                                focusPolicy: Qt.NoFocus
                                label: modelData.name
                                icon: "󰎆"
                                selected: modelData.id === list.browser.entity.id || (list.activeFocus && ListView.isCurrentItem)
                                onClicked: { list.currentIndex = index; list.browser.go("playlist", modelData) }
                                onSecondary: list.browser.menu({item:modelData})
                            }
                        }
                        Nav { pageModel: browserModel; registry: shortcuts; action: "settings"; icon: "󰒓" }
                    }
                }
            }
            ColumnLayout {
                Layout.fillWidth: true
                Layout.fillHeight: true
                spacing: 8
                FocusScope {
                    id: header
                    Layout.fillWidth: true
                    implicitHeight: headerLayout.implicitHeight
                    ColumnLayout {
                        id: headerLayout
                        anchors.fill: parent
                        spacing: 6
                        RowLayout {
                            spacing: 3
                            ControlButton {
                                icon: C.I18n.rightToLeft ? "󰁔" : "󰁍"
                                visible: app.svc.signedIn && browserModel.history.length > 0
                                registry: shortcuts
                                action: "back"
                                description: app.svc.t("back")
                                onClicked: app.run("back")
                            }
                            Label {
                                Layout.fillWidth: true
                                font.bold: true
                                font.pixelSize: Theme.font.heading
                                text: app.svc.signedIn ? browserModel.title : "Omarchy Spotify"
                            }
                            ControlButton {
                                icon: "󰋖"
                                registry: shortcuts
                                action: "help"
                                description: app.svc.t("help")
                                onClicked: app.run("help")
                            }
                            ControlButton {
                                icon: "󰑐"
                                description: app.svc.t("refresh")
                                visible: app.svc.signedIn && !app.settingsOpen
                                onClicked: browserModel.refresh(true)
                            }
                            ControlButton { icon: "󰅖"; description: app.svc.t("close"); onClicked: app.dismiss() }
                        }
                        RowLayout {
                            visible: app.svc.signedIn && !app.settingsOpen
                            Ui.TextField {
                                id: search
                                Layout.fillWidth: true
                                text: browserModel.query
                                placeholderText: app.svc.t(browserModel.global ? "searchAll" : "filter")
                                maximumLength: 200
                                onTextEdited: browserModel.search(text, browserModel.global)
                                onAccepted: results.focusList()
                                Keys.onEscapePressed: app.run("escape")
                                Keys.onDownPressed: results.focusList()
                                Keys.onPressed: event => {
                                    if (shortcuts.match(event.key, event.modifiers) === "search") {
                                        app.run("search")
                                        event.accepted = true
                                    }
                                }
                            }
                            ControlButton { visible: !!browserModel.query; icon: "󰅖"; description: app.svc.t("clear"); onClicked: app.run("escape") }
                            ControlButton {
                                label: browserModel.global ? "Spotify" : app.svc.t("here")
                                icon: browserModel.global ? "󰍉" : "󰈲"
                                registry: shortcuts
                                action: "search"
                                description: app.svc.t("scope")
                                selected: browserModel.global
                                onClicked: { browserModel.search(browserModel.query, !browserModel.global); search.forceActiveFocus() }
                            }
                        }
                    }
                }
                RowLayout {
                    visible: app.svc.signedIn && app.svc.backend.updateAvailable && !app.svc.backend.installing
                    Label {
                        Layout.fillWidth: true
                        maximumLineCount: 2
                        wrapMode: Text.Wrap
                        color: C.Color.accent
                        text: app.svc.t("updateBanner")
                            .arg(app.svc.system.backend_version || "")
                            .arg(app.svc.manifest && app.svc.manifest.version ? app.svc.manifest.version : "")
                    }
                    ControlButton {
                        selected: true
                        label: app.svc.t("updateNow")
                        onClicked: app.svc.installOrUpdateRuntime()
                    }
                }
                RowLayout {
                    visible: !!app.status
                    Label {
                        Layout.fillWidth: true
                        maximumLineCount: 3
                        wrapMode: Text.Wrap
                        color: app.issue ? C.Color.urgent : C.Color.accent
                        text: app.status
                    }
                    ControlButton {
                        visible: app.issue === "audio_key_unavailable" || app.issue === "device_unavailable"
                        Layout.maximumWidth: app.width * 0.25
                        label: app.svc.alternateDevice ? app.svc.t("switchTo").arg(app.svc.alternateDevice.name) : app.svc.t("switch")
                        onClicked: {
                            if (app.svc.alternateDevice) app.svc.transfer(app.svc.alternateDevice)
                            else popup.show("devices")
                        }
                    }
                    ControlButton { visible: !!app.svc.notice; icon: "󰅖"; description: app.svc.t("close"); onClicked: app.svc.tell("") }
                }
                FocusScope {
                    id: content
                    Layout.fillHeight: true
                    Layout.fillWidth: true
                    clip: true
                    ConnectView { anchors.fill: parent; svc: app.svc; visible: !app.svc.signedIn }
                    BrowsePage {
                        id: results
                        anchors.fill: parent
                        visible: app.svc.signedIn && !app.settingsOpen
                        browser: browserModel
                    }
                    Loader {
                        anchors.fill: parent
                        active: app.svc.signedIn && app.settingsOpen
                        onActiveChanged: {
                            if (active) setSource("SettingsPage.qml", {svc:app.svc})
                            else source = ""
                        }
                    }
                }
            }
        }
        Surface {
            Layout.fillWidth: true
            implicitHeight: footer.implicitHeight + 8
            visible: app.svc.signedIn
            Player {
                id: footer
                anchors.fill: parent
                anchors.margins: 5
                svc: app.svc
                registry: shortcuts
                showing: app.visible
                onAction: name => app.run(name)
            }
        }
    }
}
