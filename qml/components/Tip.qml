import QtQuick
import qs.Ui
import qs.Commons as C
import "theme"
import "../core/Format.js" as F

PanelToolTip {
    property string message
    text: F.neutral(message)
    panelBackground: C.Util.alpha(Theme.tooltip.background, 1)
    width: Math.min(implicitWidth, C.Style.space(340))
}
