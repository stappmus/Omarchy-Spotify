import QtQuick
import QtTest
import "../../qml/core"

TestCase {
    id: suite
    name: "Protocol"
    property var wire
    property var sent
    property var events
    property var faults
    property int snapshots: 0
    Component {
        id: component
        Protocol {
            required property var sink
            onSend: line => sink.sent.push(line)
            onSnapshot: sink.snapshots++
            onEventReceived: (name, data) => sink.events.push(name)
            onFault: code => sink.faults.push(code)
        }
    }
    function init() {
        sent = []
        events = []
        faults = []
        snapshots = 0
        wire = createTemporaryObject(component, suite, {sink: suite})
        wire.surfacesVisible = true
        wire.opened()
    }
    function last() { return JSON.parse(sent[sent.length - 1]) }
    function answer(id, data) {
        wire.receive(JSON.stringify({type:"response", v:2, id:id, ok:true, result:data}))
    }
    function sync(rev) { answer(last().id, {revision:rev,snapshot:{auth:{account_gen:7}}}) }
    function push(name, rev, data) {
        wire.receive(JSON.stringify({type:"event", v:2, event:name, revision:rev, data:data || {}}))
    }
    function test_envelope() {
        compare(last(), {v:2,id:1,method:"system.hello",params:{client_name:"omarchy-shell",client_version:"2.1.6",surfaces_visible:true}})
        verify(sent[0].endsWith("\n"))
        sync(9)
        compare(last().method, "system.set_demand")
        compare(last().params, {surfaces_visible:true,devices_visible:false})
        wire.request("playback.set_volume", {percent:25, live:true})
        compare(last().account_gen, 7)
        compare(last().params, {percent:25,live:true})
    }
    function test_fullPlayerCloseBeforeHandshake() {
        wire.surfacesVisible = false
        wire.demand(true)
        sync(0)
        compare(last().params, {surfaces_visible:false, devices_visible:false, full_player_closed:true})
        wire.demand()
        compare(last().params, {surfaces_visible:false, devices_visible:false})
    }
    function test_fullPlayerReopenCancelsQueuedClose() {
        wire.surfacesVisible = false
        wire.demand(true)
        wire.surfacesVisible = true
        sync(0)
        compare(last().params, {surfaces_visible:true, devices_visible:false})
    }
    function test_fullPlayerReopensAfterShutdownRace() {
        sync(0)
        let reopens = 0
        wire.reopenRequested.connect(function() { reopens++ })
        push("system.suspending", 1, {reason:"player_closed"})
        compare(reopens, 1)
    }
    function test_staleReply() {
        sync(0)
        let code = ""
        let id = wire.request("playlists.create", {name:"A"}, function(_, err) { code = err.code })
        push("auth.changed", 1, {account_gen:8})
        answer(id, {})
        compare(code, "stale_account")
    }
    function test_revisions() {
        sync(2)
        push("playback.changed",3)
        push("playback.changed",3)
        push("queue.changed",5)
        compare(events, ["playback.changed"])
        compare(last().method, "system.get_snapshot")
        verify(!wire.ready)
        push("devices.changed",6)
        sync(5)
        compare(last().method, "system.get_snapshot")
        sync(6)
        verify(wire.ready)
        compare(snapshots, 2)
    }
    function test_suspension() {
        sync(1)
        push("system.suspending", 4, {reason:"idle"})
        verify(wire.suspended)
        verify(!wire.connected)
        verify(!wire.backoff.running)
        wire.closed()
        verify(!wire.backoff.running)
        compare(wire.request("playback.play", {}), 0)
    }
    function test_suspendedCloseReconnectsCleanly() {
        sync(1)
        let cancelled = ""
        wire.request("playback.play", {}, function(_, err) { cancelled = err.code })
        wire.suspended = true
        wire.backoff.stop()
        wire.closed()
        verify(!wire.connected)
        verify(!wire.ready)
        verify(!wire.backoff.running)
        compare(cancelled, "cancelled")
        wire.opened()
        verify(wire.connected)
        verify(!wire.suspended)
        compare(last().method, "system.hello")
        sync(0)
        compare(last().method, "system.get_snapshot")
        sync(0)
        verify(wire.ready)
    }
    function test_disconnect() {
        sync(1)
        wire.request("queue.add", {uri:"spotify:track:a"})
        wire.closed()
        verify(wire.backoff.running)
        wire.opened()
        compare(last().method, "system.hello")
        sync(0)
        compare(last().method,"system.get_snapshot")
        sync(0)
        compare(wire.revision,0)
        compare(wire.retries,0)
        compare(sent.filter(function(s){return JSON.parse(s).method === "queue.add"}).length, 1)
    }
    function test_cancelRetiresPendingRequest() {
        sync(0)
        let calls = 0
        let id = wire.request("search.query", {query:"a",types:["track"]}, function() { calls++ })
        wire.request("system.cancel", {request_id:id})
        answer(id, {})
        compare(calls, 0)
        verify(!wire.pending[id])
    }
    function test_backoffIsBounded() {
        for (let i = 0; i < 5; ++i) {
            wire.closed()
            compare(wire.backoff.interval, 400 * Math.pow(2,i))
            wire.backoff.stop()
        }
        wire.closed()
        verify(!wire.backoff.running)
        compare(wire.retries, 5)
    }
    function test_limit() {
        wire.receive("oops")
        wire.receive('{"v":1}')
        wire.receive("a".repeat(1048577))
        compare(faults, ["invalid_request","unsupported_version","invalid_request"])
        verify(!wire.fits("é".repeat(524289)))
    }
}
