import QtQuick
import QtQuick.Layouts
import QtQuick.Controls as QQ
import qs.Commons as C
import qs.Ui as Ui
import "../components"

Flickable {
    id: panel
    required property var svc
    readonly property var schema: svc.manifest && svc.manifest.barWidget ? svc.manifest.barWidget.schema : []
    clip: true
    boundsBehavior: Flickable.StopAtBounds
    contentHeight: form.implicitHeight + 12
    QQ.ScrollBar.vertical: QQ.ScrollBar {}
    function reveal(item) {
        if (item.activeFocus) C.Util.clampContentY(panel, item.mapToItem(form, 0, 0).y - height / 2)
    }
    ColumnLayout {
        id: form
        width: panel.width - 16
        spacing: 6
        RowLayout {
            Label { Layout.fillWidth: true; text: panel.svc.auth.display_name || panel.svc.auth.username || ""; font.bold: true }
            ControlButton { label: panel.svc.t("logout"); onClicked: panel.svc.authenticate("logout") }
        }
        Repeater {
            model: panel.schema.map(option => ({option:option, page:panel}))
            RowLayout {
                id: row
                required property var modelData
                readonly property var page: modelData.page
                readonly property string key: modelData.option.key
                readonly property var value: row.page.svc.settings[key] === undefined ? modelData.option.defaultValue : row.page.svc.settings[key]
                readonly property var choices: modelData.option.options || []
                Layout.fillWidth: true
                Label {
                    Layout.fillWidth: true
                    id: optionName
                    text: row.page.svc.t("setting." + row.key)
                    HoverHandler { id: hover }
                    Tip { visible: hover.hovered && !!message; message: row.modelData.option.description || optionName.text }
                }
                ControlButton {
                    visible: !!row.choices.length
                    Layout.preferredWidth: Math.min(row.page.width * 0.48, 210)
                    label: row.page.svc.t(String(row.value))
                    selected: row.value === "On"
                    icon: row.choices.length > 2 ? "󰑓" : row.value === "On" ? "󰔡" : "󰨙"
                    onActiveFocusChanged: row.page.reveal(this)
                    onClicked: row.page.svc.persist(row.key, row.choices[(row.choices.indexOf(row.value) + 1) % row.choices.length])
                }
                Ui.TextField {
                    visible: !row.choices.length
                    Layout.preferredWidth: Math.min(row.page.width * 0.48, 210)
                    text: String(row.value)
                    maximumLength: 64
                    onActiveFocusChanged: row.page.reveal(this)
                    onEditingFinished: {
                        let value = text.trim()
                        if (row.key === "idleShutdownMinutes") value = Math.round(C.Util.clamp(Number(value) || 0, 0, 1440))
                        if (row.key === "scrollSpeed") value = String(C.Util.clamp(Number(value) || 1, 0.25, 3))
                        if (row.key === "maxBarTextWidth") value = String(Number(value) === 0 ? 0 : C.Util.clamp(Number(value) || 240, 160, 560))
                        if (value === "") value = row.modelData.option.defaultValue
                        text = String(value)
                        if (value !== row.value) row.page.svc.persist(row.key, value)
                    }
                }
            }
        }
        Label { text: panel.svc.t("diagnostics"); font.bold: true; Layout.topMargin: 12 }
        Flow {
            Layout.fillWidth: true
            Layout.preferredHeight: childrenRect.height
            spacing: 6
            ControlButton { label: panel.svc.t("check"); onClicked: panel.svc.backend.check() }
            ControlButton { label: panel.svc.t("report"); onClicked: panel.svc.diagnostics() }
            ControlButton { label: panel.svc.t("copy"); enabled: !!panel.svc.report; onClicked: panel.svc.copy(panel.svc.report) }
            ControlButton { label: panel.svc.t("stop"); onClicked: panel.svc.rpc("playback.stop_local") }
            ControlButton { label: panel.svc.t("clearHistory"); onClicked: panel.svc.rpc("home.clear_local_history") }
        }
        Label { text: panel.svc.backend.setupStatus ? panel.svc.t(panel.svc.backend.setupStatus) : ""; visible: !!text }
        Label {
            Layout.fillWidth: true
            text: panel.svc.report
            maximumLineCount: 500
            wrapMode: Text.Wrap
            muted: true
        }
    }
}
