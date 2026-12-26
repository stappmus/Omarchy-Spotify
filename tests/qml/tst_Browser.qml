import QtQuick
import QtTest
import "../../qml/core"

TestCase {
    id: suite
    name: "Browser"
    property var browser
    property var calls: []
    property var edits: []
    property string conflict: ""
    QtObject {
        id: engine
        property bool ready: true
        property bool signedIn: true
        property var queue: ({})
        property var playback: ({})
        property var receiver: ({})
        property var playlists: []
        signal accountReset()
        signal resynced()
        signal collectionChanged(string id)
        function t(key) { return key === "limited" ? "Limit %1" : key }
        function number(n) { return String(n) }
        function tell(message) {}
        function rpc(method, params, callback) {
            suite.calls.push({method:method, params:params, reply:callback})
            return suite.calls.length
        }
        function changePlaylist(method, params) { suite.edits.push({method:method,params:params}) }
        function fail(error) { suite.conflict = error.code }
    }
    Component { id: modelComponent; BrowserModel { active: true } }
    function init() {
        calls = []
        engine.queue = ({})
        engine.playback = ({})
        engine.receiver = ({})
        edits = []
        conflict = ""
        browser = createTemporaryObject(modelComponent, suite, {svc:engine})
    }
    function last() { return calls[calls.length - 1] }
    function entry(i) {
        return {occurrence_id:"p:" + i,source_index:i,available:true,item:{kind:"track",name:"Song " + i,uri:"spotify:track:a"}}
    }
    function test_filterBudget() {
        browser.tab = "liked"
        browser.query = "song"
        browser.refresh(false)
        for (let i = 0; i < 5; ++i) {
            compare(last().params.kind,"liked_tracks")
            compare(last().params.scan_limit,5-i)
            last().reply({items:[entry(i)],next_cursor:String(i+1),scanned_pages:1},null)
        }
        compare(calls.length,5)
        verify(browser.page.scan_paused)
        compare(browser.rows.length,5)
        browser.refresh(false,true)
        compare(last().params.scan_limit,5)
        compare(last().params.cursor,"5")
        last().reply({items:[entry(5)],complete:true},null)
        compare(browser.rows.length,6)
        verify(!browser.loading)
    }
    function test_cancelAndIgnore() {
        browser.search("slow",true)
        browser.refresh(false)
        compare(last().method,"search.query")
        let previous = last()
        browser.search("new",true)
        compare(last().method,"system.cancel")
        compare(last().params.request_id,1)
        browser.refresh(false)
        last().reply({results:{track:{items:[entry(3)]}}},null)
        previous.reply({results:{track:{items:[entry(1)]}}},null)
        compare(browser.rows[0].source_index,3)
    }
    function test_moveLocalQueueOccurrence() {
        engine.playback = {active_device_id:"local",active_is_local:true}
        engine.receiver = {lifecycle:"ready"}
        let first = Object.assign(entry(0), {occurrence_id:"queue:manual:a"})
        let second = Object.assign(entry(1), {occurrence_id:"queue:manual:b"})
        let queue = {owner_id:"local",manual_order:["a","b"],upcoming:[first,second]}
        engine.queue = queue
        browser.tab = "queue"
        verify(browser.moveQueue(second, 0, queue))
        compare(last().method, "queue.move")
        compare(last().params, {owner_id:"local",expected:["a","b"],from:1,to:0})
        verify(!browser.moveQueue(first, 1, queue))
        last().reply({queue:queue}, null)
        engine.playback = {active_device_id:"remote",active_is_local:false}
        verify(!browser.moveQueue(second, 0, queue))
    }
    function test_playlistConflicts() {
        browser.go("playlist",{id:"abc"})
        let e = entry(8)
        last().reply({editable:true,snapshot_id:"r1",items:[e]},null)
        browser.edit(e,-1,"r1")
        compare(edits[0].params,{playlist_id:"abc",snapshot_id:"r1",range_start:8,insert_before:7,range_length:1})
        browser.sort = "title"
        browser.edit(e,1,"r1")
        compare(edits.length,1)
        browser.edit(e,0,"r1")
        compare(edits[1].params.occurrences[0].occurrence_id,"p:8")
        browser.edit(e,0,"older")
        compare(conflict,"conflict")
        compare(edits.length,2)
    }
    function test_backAndLogout() {
        browser.go("liked")
        last().reply({items:[entry(1),entry(2)]},null)
        browser.scroll = 48
        browser.go("artist",{id:"a"})
        compare(last().method,"detail.get")
        verify(browser.back())
        compare(browser.rows.length,2)
        compare(browser.scroll,48)
        engine.accountReset()
        compare(browser.history.length,0)
        compare(browser.rows.length,0)
    }
    function test_longSequence() {
        let items = []
        for (let i=0;i<160;i++) {
            let e = entry(i)
            e.item.uri = "spotify:track:" + i
            items.push(e)
        }
        browser.tab = "liked"
        browser.page = {items:items}
        browser.play(browser.rows[140])
        compare(last().params.uris.length,100)
        compare(last().params.uris[0],"spotify:track:140")
        compare(last().params.uris[20],"spotify:track:0")
    }
}
