import QtQuick
import QtQuick.Layouts
import QtQuick.Controls as QQ
import qs.Commons as C
import "../components"

FocusScope {
    id: view
    required property var browser
    readonly property var svc: browser.svc
    readonly property var page: browser.page
    readonly property var sorts: ["default", "title", "artist", "added_desc", "duration_asc"]
    readonly property var kinds: ["track", "album", "artist", "playlist", "show", "episode"]
    readonly property var selectedEntry: browser.rows[list.currentIndex] || ({})
    clip: true
    function focusList() { list.forceActiveFocus() }
    function choose(index) {
        list.currentIndex = index
        browser.selected = index
        list.forceActiveFocus()
        list.positionViewAtIndex(index, ListView.Contain)
        browser.scroll = Math.max(0, list.contentY - list.originY)
    }
    Timer {
        id: libraryLookup
        interval: 150
        onTriggered: {
            let first = Math.max(0, list.indexAt(4, list.contentY + 1))
            view.svc.checkSaved(view.browser.rows.slice(first, first + 50))
        }
    }
    function restore() {
        if (!list.count) return
        libraryLookup.restart()
        list.currentIndex = Math.min(list.count - 1, browser.selected)
        if (view.selectedEntry.heading) list.incrementCurrentIndex()
        list.contentY = list.originY + browser.scroll
        list.returnToBounds()
    }
    Connections {
        target: view.browser
        function onLoaded() { Qt.callLater(view.restore) }
    }
    ColumnLayout {
        anchors.fill: parent
        spacing: 6
        RowLayout {
            visible: view.browser.searching
            spacing: 2
            Repeater {
                model: view.kinds.map(kind => ({kind:kind, browser:view.browser}))
                ControlButton {
                    required property var modelData
                    Layout.fillWidth: true
                    Layout.minimumWidth: 30
                    inset: 3
                    label: modelData.browser.svc.t(modelData.kind)
                    selected: modelData.browser.searchKind === modelData.kind
                    onClicked: {
                        modelData.browser.searchKind = modelData.kind
                        modelData.browser.page = ({})
                        modelData.browser.refresh(false)
                    }
                }
            }
        }
        MediaRow {
            Layout.fillWidth: true
            visible: !!view.browser.header.uri
            svc: view.svc
            browser: view.browser
            hero: true
            entry: ({item: view.browser.header})
        }
        RowLayout {
            visible: view.browser.collection && !view.browser.searching && view.browser.tab !== "discover"
            ControlButton {
                icon: "󰒺"
                label: view.svc.t(view.browser.sort)
                onClicked: {
                    view.browser.sort = view.sorts[(view.sorts.indexOf(view.browser.sort) + 1) % view.sorts.length]
                    view.browser.scroll = view.browser.selected = 0
                    view.browser.refresh(false)
                }
            }
            Label {
                Layout.fillWidth: true
                muted: true
                text: view.page.subtitle || (view.page.total !== undefined ? view.svc.number(view.page.total) : "")
            }
            ControlButton {
                visible: view.browser.tab === "playlist" && view.page.editable === false
                label: view.svc.t("makeCopy")
                onClicked: view.browser.menu({copy: true, item: view.browser.entity})
            }
        }
        Label {
            Layout.fillWidth: true
            muted: true
            text: view.page.unavailable_notice || view.page.local_history_note || ""
            visible: !!text
        }
        ListView {
            id: list
            readonly property var pageView: view
            focus: true
            focusPolicy: Qt.TabFocus
            Layout.fillWidth: true
            Layout.fillHeight: true
            clip: true
            boundsBehavior: Flickable.StopAtBounds
            model: view.browser.rows
            QQ.ScrollBar.vertical: QQ.ScrollBar {}
            FastScrollHandler {
                parent: list
                flickable: list
                onScrolled: {
                    view.browser.scroll = Math.max(0, list.contentY - list.originY)
                    libraryLookup.restart()
                }
            }
            onMovementEnded: {
                view.browser.scroll = Math.max(0, contentY - originY)
                libraryLookup.restart()
            }
            keyNavigationEnabled: false
            Keys.onPressed: event => {
                let key = event.key
                let browser = view.browser
                if (event.modifiers === Qt.ShiftModifier && (key === Qt.Key_Up || key === Qt.Key_Down)) {
                    let from = browser.queueIndex(view.selectedEntry)
                    if (from >= 0) {
                        if (!event.isAutoRepeat)
                            browser.moveQueue(view.selectedEntry, from + (key === Qt.Key_Up ? -1 : 1), browser.queueState)
                        event.accepted = true
                    }
                    return
                }
                if (event.modifiers) return
                let delta = key === Qt.Key_Down || key === Qt.Key_J ? 1 : key === Qt.Key_Up || key === Qt.Key_K ? -1 : 0
                if (!delta) return
                let next = currentIndex + delta
                if (model[next] && model[next].heading) next += delta
                if (next >= 0 && next < count) view.choose(next)
                event.accepted = true
            }
            Keys.onReturnPressed: view.browser.activate(view.selectedEntry)
            Keys.onEnterPressed: view.browser.activate(view.selectedEntry)
            delegate: Item {
                id: line
                required property int index
                required property var modelData
                readonly property var owner: ListView.view
                width: line.owner.width - 12
                height: modelData.heading ? C.Style.space(36) : media.implicitHeight
                clip: true
                Label {
                    anchors.fill: parent
                    visible: !!line.modelData.heading
                    text: line.modelData.heading || ""
                    font.capitalization: Font.AllUppercase
                    font.bold: true
                    muted: true
                }
                MediaRow {
                    id: media
                    anchors.fill: parent
                    visible: !line.modelData.heading
                    svc: line.owner.pageView.svc
                    browser: line.owner.pageView.browser
                    entry: line.modelData
                    current: line.owner.activeFocus && line.ListView.isCurrentItem
                    onPick: line.owner.pageView.choose(line.index)
                    onQueueDragFinished: (point, snapshot) => {
                        let target = media.mapToItem(line.owner.contentItem, point.x, point.y)
                        let index = line.owner.indexAt(target.x, target.y)
                        if (index >= 0)
                            browser.moveQueue(entry, browser.queueIndex(browser.rows[index]), snapshot)
                    }
                }
            }
            Label {
                anchors.centerIn: parent
                muted: true
                visible: list.count === 0
                text: view.svc.t(view.browser.loading ? "loading" : view.browser.failed ? "failed" : "empty")
            }
        }
        RowLayout {
            visible: view.browser.loading || view.browser.failed || !!view.page.next_cursor || !!view.page.scan_paused
            Label {
                Layout.fillWidth: true
                muted: true
                text: view.browser.loading ? view.svc.t("loading") : view.page.scan_paused
                    ? view.svc.t("scanned").arg(view.svc.number(view.page.scanned_pages || 5)) : ""
            }
            ControlButton {
                visible: !view.browser.loading
                label: view.svc.t(view.browser.failed ? "retry" : view.page.scan_paused ? "continueScan" : "moreResults")
                onClicked: view.browser.refresh(view.browser.failed, !view.browser.failed)
            }
            ControlButton {
                visible: view.browser.loading || !!view.page.scan_paused
                label: view.svc.t("cancel")
                onClicked: {
                    view.browser.cancel()
                    if (view.page.scan_paused) view.browser.page = Object.assign({}, view.page, {scan_paused:false, next_cursor:""})
                }
            }
        }
    }
}
