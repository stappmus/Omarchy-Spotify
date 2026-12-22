import QtQuick

QtObject {
    id: root
    property bool mini: false
    property bool lyrics: true
    property bool hints: true
    property bool typing: false
    property int held: 0
    readonly property int ctrl: Qt.ControlModifier
    readonly property int shift: Qt.ShiftModifier
    readonly property int alt: Qt.AltModifier
    readonly property var actions: [
        ["play", Qt.Key_Space, 0, "Space"],
        ["previous", Qt.Key_Left, ctrl, "←"],
        ["next", Qt.Key_Right, ctrl, "→"],
        ["rewind", Qt.Key_Left, shift, "←"],
        ["forward", Qt.Key_Right, shift, "→"],
        ["up", Qt.Key_Up, ctrl, "↑"],
        ["down", Qt.Key_Down, ctrl, "↓"],
        ["mute", Qt.Key_M, 0, "M"],
        ["shuffle", Qt.Key_S, ctrl, "S"],
        ["repeat", Qt.Key_R, ctrl, "R"],
        ["lyrics", Qt.Key_L, ctrl | shift, "L"],
        ["artist", Qt.Key_A, ctrl | shift, "A"],
        ["album", Qt.Key_B, ctrl | shift, "B"],
        ["open", Qt.Key_O, 0, "O", "mini"],
        ["search", Qt.Key_F, ctrl, "F", "full"],
        ["search", Qt.Key_Slash, 0, "/", "full"],
        ["back", Qt.Key_Left, alt, "←", "full"],
        ["settings", Qt.Key_Comma, ctrl, ",", "full"],
        ["home", Qt.Key_H, alt | shift, "H", "full"],
        ["queue", Qt.Key_Q, alt | shift, "Q", "full"],
        ["devices", Qt.Key_D, alt | shift, "D", "full"],
        ["sleep", Qt.Key_T, ctrl, "T", "full"],
        ["more", Qt.Key_C, 0, "C", "full"],
        ["zone", Qt.Key_F6, 0, "F6", "full"],
        ["hints", Qt.Key_H, ctrl, "H"],
        ["help", Qt.Key_Slash, ctrl, "/"],
        ["escape", Qt.Key_Escape, 0, "Esc"]
    ]
    readonly property var entries: actions.filter(function(a) {
        return (!a[4] || a[4] === (root.mini ? "mini" : "full")) && (a[0] !== "lyrics" || root.lyrics)
    })
    function chord(a) {
        return (a[2] & ctrl ? "Ctrl+" : "") + (a[2] & alt ? "Alt+" : "")
            + (a[2] & shift ? "Shift+" : "") + a[3]
    }
    function keys(id) {
        return entries.filter(function(a) { return a[0] === id }).map(chord).join(" / ")
    }
    function hint(id) {
        if (typing || !held || !hints) return ""
        for (let a of entries)
            if (a[0] === id && a[2] === held) return a[3]
        return ""
    }
    function modifier(key, pressed) {
        let flag = key === Qt.Key_Control ? ctrl : key === Qt.Key_Shift ? shift : key === Qt.Key_Alt ? alt : 0
        held = pressed ? held | flag : held & ~flag
        return flag !== 0
    }
    function match(key, mods) {
        for (let a of entries) {
            if (a[1] !== key || a[2] !== (mods & (ctrl | shift | alt | Qt.MetaModifier))) continue
            if (typing && a[0] !== "escape" && a[0] !== "zone" && !(a[0] === "search" && mods === ctrl)) return ""
            return a[0]
        }
        return ""
    }
}
