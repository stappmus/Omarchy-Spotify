import QtQuick
import QtTest
import "../../qml/core"
import "../../qml/components"
import "../../qml/core/Format.js" as F

TestCase {
    id: suite
    name: "Controls"
    when: windowShown
    visible: true
    width: 280
    height: 90
    PlainText { id: title; width: 90 }
    ActionRegistry { id: keys; typing: input.activeFocus }
    FocusScope {
        id: zone
        width: 250
        height: 40
        property int toggles: 0
        Keys.onPressed: event => { if (keys.match(event.key, event.modifiers) === "play") toggles++ }
        TextInput { id: input; width: 200; height: 32 }
    }
    DragValue { id: drag }
    SignalSpy { id: commits; target: drag; signalName: "committed" }
    function init() {
        keys.mini = false
        keys.lyrics = keys.hints = true
        keys.held = 0
        title.forceActiveFocus()
        drag.reset()
        drag.live = false
        commits.clear()
    }
    function test_markup() {
        title.text = '<img src="https://example.invalid/a"><b>1 & 2</b>'
        compare(title.textFormat, Text.PlainText)
        verify(title.text.startsWith("<img"))
        verify(!/[<>]/.test(F.neutral(title.text)))
        compare(F.neutral("A & B\n<name>"), "A & B ‹name›")
        compare(F.neutral("abc".repeat(200)).length, 512)
    }
    function test_typing() {
        input.forceActiveFocus()
        verify(keys.typing)
        keyClick(Qt.Key_Space)
        compare(input.text, " ")
        compare(zone.toggles, 0)
        compare(keys.match(Qt.Key_M, 0), "")
        compare(keys.match(Qt.Key_Space, 0), "")
        compare(keys.match(Qt.Key_Escape, 0), "escape")
        zone.focus = false
        title.forceActiveFocus()
        compare(keys.match(Qt.Key_Space,0), "play")
    }
    function test_registry() {
        for (let mini of [true,false]) {
            keys.mini = mini
            let seen = {}
            for (let a of keys.entries) {
                let chord = keys.chord(a)
                verify(!seen[chord], chord)
                seen[chord] = true
                compare(keys.match(a[1], a[2]), a[0])
            }
        }
        keys.modifier(Qt.Key_Control,true)
        compare(keys.hint("help"), "/")
        compare(keys.keys("hints"), "Ctrl+H")
        keys.modifier(Qt.Key_Shift,true)
        compare(keys.hint("lyrics"),"L")
        keys.lyrics = false
        compare(keys.hint("lyrics"),"")
        keys.hints = false
        compare(keys.hint("album"),"")
        compare(keys.match(Qt.Key_B, Qt.ControlModifier | Qt.ShiftModifier),"album")
    }
    function test_volume() {
        drag.live = true
        drag.observed = 30
        drag.move(51)
        drag.move(75)
        drag.observed = 51
        compare(drag.value,75)
        compare(Array.from(commits.signalArguments[1]),[75,true])
        drag.release(75)
        compare(Array.from(commits.signalArguments[2]),[75,false])
        drag.observed = 52
        compare(drag.value,75)
        drag.observed = 75
        tryCompare(drag, "preview", -1, 1000)
    }
    function test_seek() {
        drag.move(10)
        drag.move(30)
        compare(commits.count,0)
        drag.release(30)
        compare(commits.count,1)
        drag.observed = 4
        drag.contextKey = "next"
        compare(drag.value,4)
    }
    function test_clock() {
        compare(F.clock(-1), "0:00")
        compare(F.clock(3661000), "1:01:01")
        let p = {position_ms:40,position_observed_at_ms:100,playback_rate:1.5,status:"playing",duration_ms:200}
        compare(F.position(p,150,true),115)
        compare(F.position(p,150,false),40)
        compare(F.position(p,400,true),200)
        p.status = "buffering"
        compare(F.position(p,150,true),40)
    }
    function test_hint() {
        compare(F.bootstrap("invalid"), {})
        compare(F.bootstrap('{"has_credentials":true}'), {})
        let hint = {schema_version:1,protocol_version:2,has_credentials:true}
        compare(F.bootstrap(JSON.stringify(hint)), hint)
        hint.has_credentials = false
        compare(F.bootstrap(JSON.stringify(hint)), {})
        compare(F.mode("Always connected"),"always_connected")
        compare(F.mode("On demand"),"on_demand")
        compare(F.mode("Automatic"),"automatic")
    }
    function test_artwork() {
        let url = "https://i.scdn.co/image/abc"
        compare(F.artwork(url,true),url)
        compare(F.artwork(url,false),"")
        compare(F.artwork("https://i.scdn.co.example.com/a",true),"")
        compare(F.artwork("file:///tmp/a",true),"")
    }
    function test_duplicates() {
        let m = {kind:"track",uri:"spotify:track:a"}
        let e = {item:m,source_index:8,occurrence_id:"pl:b:8:a"}
        compare(F.occurrence(e), {uri:m.uri,source_index:8,occurrence_id:e.occurrence_id})
        compare(F.move(e,1).insert_before,10)
        compare(F.move(e,-1).insert_before,7)
        compare(F.load(e,[{item:m},e],"").offset_index,1)
        compare(F.load(e,[e],"spotify:playlist:b").offset_occurrence_id,e.occurrence_id)
    }
}
