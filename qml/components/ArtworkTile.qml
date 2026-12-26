import QtQuick
import QtQuick.Effects
import qs.Commons as C
import "../core/Format.js" as F

Rectangle {
    id: root
    required property bool showArtwork
    property string url: ""
    property bool vinyl: false
    property bool spinning: false
    readonly property string canonical: F.artwork(url, showArtwork && visible)
    property int attempts: 0
    visible: showArtwork
    color: vinyl ? "#151515" : C.Style.normalFill
    border.color: C.Style.normalBorderColor
    border.width: 1
    radius: vinyl ? width / 2 : 0
    implicitWidth: 46
    implicitHeight: width
    onCanonicalChanged: { retry.stop(); attempts = 0 }
    Label {
        anchors.centerIn: parent
        text: "󰝚"
        muted: true
        visible: cover.status !== Image.Ready
        font.pixelSize: Math.round(root.width * 0.38)
    }
    Rectangle {
        id: mask
        anchors.fill: cover
        radius: width / 2
        visible: false
        layer.enabled: root.vinyl
    }
    Image {
        id: cover
        anchors.centerIn: parent
        width: Math.max(0, root.vinyl ? root.width * 0.72 : root.width - 4)
        height: width
        asynchronous: true
        fillMode: Image.PreserveAspectCrop
        sourceSize: Qt.size(Math.ceil(width * Screen.devicePixelRatio), Math.ceil(height * Screen.devicePixelRatio))
        source: retry.running ? "" : root.canonical
        onStatusChanged: {
            if (status === Image.Error && root.attempts < 2 && root.canonical) {
                root.attempts++
                retry.restart()
            }
        }
        layer.enabled: root.vinyl
        visible: !root.vinyl
    }
    MultiEffect {
        anchors.fill: cover
        visible: root.vinyl
        source: root.vinyl ? cover : null
        maskEnabled: true
        maskSource: mask
        RotationAnimator on rotation {
            from: 0
            to: 360
            duration: C.Style.duration(8000)
            running: root.vinyl && root.spinning && root.visible && duration > 0
            loops: Animation.Infinite
        }
    }
    Rectangle { visible: root.vinyl; width: 6; height: 6; radius: 3; color: root.color; anchors.centerIn: parent }
    Timer { id: retry; interval: 800 * root.attempts }
}
