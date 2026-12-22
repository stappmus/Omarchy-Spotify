use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};

fn temp_socket_path(label: &str) -> PathBuf {
    let id = format!(
        "omarchy-spotify-v2-{label}-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    );
    std::env::temp_dir().join(id).join("daemon.sock")
}

async fn spawn_mock_and_connect(
    label: &str,
) -> (
    PathBuf,
    Child,
    BufReader<tokio::net::unix::OwnedReadHalf>,
    tokio::net::unix::OwnedWriteHalf,
) {
    let sock = temp_socket_path(label);
    let bin = env!("CARGO_BIN_EXE_omarchy-spotify-backend");
    let child = Command::new(bin)
        .arg("--mock")
        .arg("--socket-path")
        .arg(&sock)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .expect("failed to spawn mock daemon");

    let mut stream = None;
    for _ in 0..40 {
        if let Ok(s) = UnixStream::connect(&sock).await {
            stream = Some(s);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let stream = stream.expect("mock daemon never opened Unix socket");
    let (read_half, write_half) = stream.into_split();
    (sock, child, BufReader::new(read_half), write_half)
}

async fn send_req(
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    payload: &Value,
) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(payload).unwrap();
    line.push(b'\n');
    writer.write_all(&line).await?;
    writer.flush().await
}

async fn next_msg(reader: &mut BufReader<tokio::net::unix::OwnedReadHalf>) -> Value {
    let mut line = String::new();
    let n = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
        .await
        .expect("timed out waiting for daemon message")
        .expect("read error");
    assert!(n > 0, "daemon closed socket unexpectedly");
    serde_json::from_str(&line).expect("invalid JSON from daemon")
}

#[tokio::test]
async fn mock_daemon_handshake_version_check_events_and_controls() {
    let (sock, mut child, mut reader, mut write_half) = spawn_mock_and_connect("contract").await;

    // 1. Reject unsupported protocol version.
    send_req(
        &mut write_half,
        &json!({ "v": 1, "id": 1, "method": "system.hello", "params": {} }),
    )
    .await
    .unwrap();
    let bad = next_msg(&mut reader).await;
    assert_eq!(bad["type"], "response");
    assert_eq!(bad["id"], 1);
    assert_eq!(bad["ok"], false);
    assert_eq!(bad["error"]["code"], "unsupported_version");

    // 2. Successful v2 handshake returns full snapshot.
    send_req(
        &mut write_half,
        &json!({ "v": 2, "id": 2, "method": "system.hello", "params": { "surfaces_visible": true } }),
    )
    .await
    .unwrap();
    let hello = next_msg(&mut reader).await;
    assert_eq!(hello["ok"], true);
    assert_eq!(hello["result"]["snapshot"]["system"]["protocol_version"], 2);
    assert_eq!(hello["result"]["snapshot"]["system"]["mock_mode"], true);
    assert_eq!(hello["result"]["snapshot"]["auth"]["status"], "connected");
    assert_eq!(hello["result"]["snapshot"]["playback"]["status"], "playing");

    // 3. Account-scoped mutation without account_gen is rejected (H1).
    send_req(
        &mut write_half,
        &json!({ "v": 2, "id": 30, "method": "playback.set_volume", "params": { "percent": 55, "live": false } }),
    )
    .await
    .unwrap();
    let missing_gen = next_msg(&mut reader).await;
    assert_eq!(missing_gen["id"], 30);
    assert_eq!(missing_gen["ok"], false);
    assert_eq!(missing_gen["error"]["code"], "invalid_request");

    // 4. Volume mutation with valid account_gen emits response + playback.changed push event.
    send_req(
        &mut write_half,
        &json!({ "v": 2, "id": 3, "account_gen": 1, "method": "playback.set_volume", "params": { "percent": 55, "live": false } }),
    )
    .await
    .unwrap();
    let m1 = next_msg(&mut reader).await;
    let m2 = next_msg(&mut reader).await;
    let msgs = [m1, m2];
    assert!(
        msgs.iter().any(|m| m["type"] == "response"
            && m["id"] == 3
            && m["result"]["volume_percent"] == 55)
    );
    assert!(msgs.iter().any(|m| m["type"] == "event"
        && m["event"] == "playback.changed"
        && m["data"]["volume_percent"] == 55));

    // 5. Device transfer switches active target to Sonos with LAN capabilities.
    send_req(
        &mut write_half,
        &json!({ "v": 2, "id": 4, "account_gen": 1, "method": "devices.transfer", "params": { "device_id": "mock-sonos-era100", "play": true } }),
    )
    .await
    .unwrap();
    let mut got_resp = false;
    for _ in 0..4 {
        let m = next_msg(&mut reader).await;
        if m["type"] == "response" && m["id"] == 4 {
            assert_eq!(m["ok"], true);
            assert_eq!(
                m["result"]["playback"]["active_device_id"],
                "mock-sonos-era100"
            );
            assert_eq!(m["result"]["playback"]["capabilities"]["volume"], "lan");
            got_resp = true;
            break;
        }
    }
    assert!(got_resp, "missing transfer response");

    // 5. Malformed JSON returns structured invalid_request without dropping connection.
    write_half.write_all(b"{not-json\n").await.unwrap();
    write_half.flush().await.unwrap();
    let mut bad_json = Value::Null;
    for _ in 0..6 {
        let m = next_msg(&mut reader).await;
        if m["type"] == "response" {
            bad_json = m;
            break;
        }
    }
    assert_eq!(bad_json["ok"], false);
    assert_eq!(bad_json["error"]["code"], "invalid_request");

    let _ = child.kill().await;
    let _ = child.wait().await;
    if let Some(parent) = sock.parent() {
        let _ = std::fs::remove_dir_all(parent);
    }
}

#[tokio::test]
async fn partial_frame_survives_concurrent_job_completion() {
    let (sock, mut child, mut reader, mut write_half) = spawn_mock_and_connect("partial").await;

    // Send request 1 AND immediately send only the first half of request 2.
    let req1 =
        serde_json::to_vec(&json!({ "v": 2, "id": 10, "method": "system.hello", "params": {} }))
            .unwrap();
    let req2 = serde_json::to_vec(
        &json!({ "v": 2, "id": 11, "method": "system.diagnostics", "params": {} }),
    )
    .unwrap();
    let split = req2.len() / 2;

    write_half.write_all(&req1).await.unwrap();
    write_half.write_all(b"\n").await.unwrap();
    write_half.write_all(&req2[..split]).await.unwrap();
    write_half.flush().await.unwrap();

    // Wait for request 1's response (proves its job completed in tokio::select!
    // while request 2 was buffered mid-line).
    let r1 = next_msg(&mut reader).await;
    assert_eq!(r1["type"], "response");
    assert_eq!(r1["id"], 10);
    assert_eq!(r1["ok"], true);

    // Now finish request 2 and assert the partial bytes were NOT dropped.
    write_half.write_all(&req2[split..]).await.unwrap();
    write_half.write_all(b"\n").await.unwrap();
    write_half.flush().await.unwrap();

    let r2 = next_msg(&mut reader).await;
    assert_eq!(r2["type"], "response");
    assert_eq!(r2["id"], 11);
    assert_eq!(r2["ok"], true);
    assert_eq!(r2["result"]["structured"]["mock_mode"], true);

    let _ = child.kill().await;
    let _ = child.wait().await;
    if let Some(parent) = sock.parent() {
        let _ = std::fs::remove_dir_all(parent);
    }
}

#[tokio::test]
async fn ipc_rejects_zero_id_and_non_object_params() {
    let (sock, mut child, mut reader, mut write_half) = spawn_mock_and_connect("envelope").await;

    send_req(
        &mut write_half,
        &json!({ "v": 2, "id": 0, "method": "system.hello", "params": {} }),
    )
    .await
    .unwrap();
    let r_zero = next_msg(&mut reader).await;
    assert_eq!(r_zero["ok"], false);
    assert_eq!(r_zero["error"]["code"], "invalid_request");

    send_req(
        &mut write_half,
        &json!({ "v": 2, "id": 7, "method": "system.hello", "params": [1, 2, 3] }),
    )
    .await
    .unwrap();
    let r_arr = next_msg(&mut reader).await;
    assert_eq!(r_arr["id"], 7);
    assert_eq!(r_arr["ok"], false);
    assert_eq!(r_arr["error"]["code"], "invalid_request");

    // Subsequent valid request with omitted/null params still succeeds.
    send_req(
        &mut write_half,
        &json!({ "v": 2, "id": 8, "method": "system.get_snapshot" }),
    )
    .await
    .unwrap();
    let r_ok = next_msg(&mut reader).await;
    assert_eq!(r_ok["id"], 8);
    assert_eq!(r_ok["ok"], true);

    let _ = child.kill().await;
    let _ = child.wait().await;
    if let Some(parent) = sock.parent() {
        let _ = std::fs::remove_dir_all(parent);
    }
}

#[tokio::test]
async fn sigterm_emits_suspending_event_and_exits_cleanly() {
    let (sock, mut child, mut reader, mut write_half) = spawn_mock_and_connect("sigterm").await;

    send_req(
        &mut write_half,
        &json!({ "v": 2, "id": 1, "method": "system.hello", "params": {} }),
    )
    .await
    .unwrap();
    let hello = next_msg(&mut reader).await;
    assert_eq!(hello["ok"], true);

    let pid = child.id().expect("missing daemon pid");
    let kill_status = Command::new("kill")
        .arg("-TERM")
        .arg(pid.to_string())
        .status()
        .await
        .expect("failed to send SIGTERM");
    assert!(kill_status.success());

    let mut saw_suspending = false;
    for _ in 0..4 {
        let mut line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(3), reader.read_line(&mut line))
            .await
            .expect("timed out waiting for suspending event")
            .expect("read error");
        if n == 0 {
            break;
        }
        let msg: Value = serde_json::from_str(&line).expect("valid json");
        if msg["type"] == "event"
            && msg["event"] == "system.suspending"
            && msg["data"]["reason"] == "shutdown"
        {
            saw_suspending = true;
            break;
        }
    }
    assert!(
        saw_suspending,
        "client must receive system.suspending on SIGTERM"
    );

    let exit_status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("daemon did not exit after SIGTERM")
        .expect("wait error");
    assert!(
        exit_status.success(),
        "daemon should exit cleanly on SIGTERM"
    );

    if let Some(parent) = sock.parent() {
        let _ = std::fs::remove_dir_all(parent);
    }
}

#[tokio::test]
async fn check_subcommand_is_strictly_read_only() {
    let root = std::env::temp_dir().join(format!(
        "omarchy-spotify-v2-check-ro-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    let state_dir = root.join("state");
    let cache_dir = root.join("cache");
    let bin = env!("CARGO_BIN_EXE_omarchy-spotify-backend");

    let output = Command::new(bin)
        .arg("--state-dir")
        .arg(&state_dir)
        .arg("--cache-dir")
        .arg(&cache_dir)
        .arg("check")
        .output()
        .await
        .expect("failed to run check");
    assert!(output.status.success());
    let parsed: Value = serde_json::from_slice(&output.stdout).expect("valid JSON");
    assert_eq!(parsed["protocol_version"], 2);
    assert_eq!(parsed["has_credentials"], false);
    assert_eq!(parsed["device_id"], "");
    assert!(
        !state_dir.exists(),
        "check subcommand must not create state directory or files"
    );
    assert!(
        !cache_dir.exists(),
        "check subcommand must not create cache directory or files"
    );
}
