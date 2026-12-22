import QtQuick
import qs.Commons as C
import "theme"

PlainText {
    property bool muted: false
    color: muted ? C.Color.muted : Theme.popups.text
    font.family: Theme.font.family
    font.pixelSize: muted ? Theme.font.bodySmall : Theme.font.body
}
