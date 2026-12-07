//! Publish the remote Connect owner separately from the local receiver.
use super::session;
use librespot_protocol::connect::Cluster;
use mpris_server::{Metadata, PlaybackStatus, Player};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::mpsc;

fn owner<'a>(cluster: &'a Cluster, local: &str) -> Option<&'a str> {
    let id = cluster.active_device_id.as_str();
    let device = cluster.device.get(id)?;
    (!id.is_empty()
        && id != local
        && !device.is_private_session
        && !device.capabilities.hidden
        && !cluster.player_state.track.uri.is_empty())
    .then_some(id)
}

fn transport_endpoint<'a>(
    cluster: &Cluster,
    local: &str,
    target: &str,
    action: &'a str,
) -> Option<&'a str> {
    if owner(cluster, local) != Some(target) {
        return None;
    }
    let state = &cluster.player_state;
    let playing = state.is_playing && !state.is_paused;
    let endpoint = match action {
        "toggle" if playing => "pause",
        "toggle" => "resume",
        action => action,
    };
    let allowed = match endpoint {
        "resume" => !playing && state.restrictions.disallow_resuming_reasons.is_empty(),
        "pause" => playing && state.restrictions.disallow_pausing_reasons.is_empty(),
        "skip_next" => state.restrictions.disallow_skipping_next_reasons.is_empty(),
        "skip_prev" => state.restrictions.disallow_skipping_prev_reasons.is_empty(),
        _ => false,
    };
    allowed.then_some(endpoint)
}

async fn observe(local: &str, output: &mpsc::WeakSender<Value>) -> anyhow::Result<()> {
    let session = session::current()
        .await
        .map_err(|e| anyhow::anyhow!(e.message()))?;
    let observer = session.observer().await?;
    let mut updates = observer.cluster.subscribe();
    let (commands, mut requests) = mpsc::channel::<(String, &'static str)>(16);
    let mut workers = tokio::task::JoinSet::new();
    let command_session = session.clone();
    let current = updates.clone();
    let local_id = local.to_owned();
    workers.spawn(async move {
        while let Some((id, action)) = requests.recv().await {
            let Some(endpoint) = transport_endpoint(&current.borrow(), &local_id, &id, action)
            else {
                continue;
            };
            if command_session.session().is_invalid() {
                break;
            }
            let result = tokio::time::timeout(
                Duration::from_secs(10),
                command_session
                    .api()
                    .send_player_command(&id, json!({"endpoint":endpoint})),
            )
            .await;
            if !matches!(result, Ok(Ok(_))) {
                log::warn!("remote Spotify transport failed");
            }
        }
    });
    let mut previous = None;
    let mut runner = None;
    let mut published: Option<(String, Player)> = None;
    loop {
        let cluster = updates.borrow_and_update().clone();
        let id = owner(&cluster, local);
        if published.as_ref().map(|(id, _)| id.as_str()) != id {
            runner = None;
            published = None;
            if let Some(id) = id {
                let player = Player::builder(&format!(
                    "OmarchySpotifyConnect.instance{}",
                    std::process::id()
                ))
                .identity("Spotify Connect")
                .desktop_entry("spotify-connect")
                .can_control(true)
                .build()
                .await?;
                for endpoint in ["resume", "pause", "toggle", "skip_next", "skip_prev"] {
                    let sender = commands.clone();
                    let target = id.to_owned();
                    let callback = move |_: &Player| {
                        let _ = sender.try_send((target.clone(), endpoint));
                    };
                    match endpoint {
                        "resume" => player.connect_play(callback),
                        "pause" => player.connect_pause(callback),
                        "toggle" => player.connect_play_pause(callback),
                        "skip_next" => player.connect_next(callback),
                        _ => player.connect_previous(callback),
                    }
                }
                runner = Some(Box::pin(player.run()));
                published = Some((id.into(), player));
            }
        }
        if let Some((_, player)) = &published {
            let state = &cluster.player_state;
            let track = &state.track;
            let mut metadata = Metadata::new();
            metadata.set_trackid(Some(crate::mpris::track_id_for(&track.uri)));
            metadata.set_title(track.metadata.get("title").cloned());
            metadata.set_artist(track.metadata.get("artist_name").map(|v| vec![v.clone()]));
            metadata.set_album(track.metadata.get("album_title").cloned());
            metadata.set_length(
                (state.duration > 0).then(|| mpris_server::Time::from_millis(state.duration)),
            );
            if let Some(image) = track
                .metadata
                .get("image_url")
                .and_then(|v| v.strip_prefix("spotify:image:"))
            {
                metadata.set_art_url(Some(format!("https://i.scdn.co/image/{image}")));
            }
            metadata.set_url(Some(track.uri.clone()));
            player.set_metadata(metadata).await?;
            player
                .set_can_play(
                    state.restrictions.disallow_resuming_reasons.is_empty() || !state.is_paused,
                )
                .await?;
            player
                .set_can_pause(
                    state.restrictions.disallow_pausing_reasons.is_empty() || state.is_paused,
                )
                .await?;
            player
                .set_can_go_next(state.restrictions.disallow_skipping_next_reasons.is_empty())
                .await?;
            player
                .set_can_go_previous(state.restrictions.disallow_skipping_prev_reasons.is_empty())
                .await?;
            player
                .set_playback_status(if state.is_playing && !state.is_paused {
                    PlaybackStatus::Playing
                } else if !state.is_paused {
                    PlaybackStatus::Stopped
                } else {
                    PlaybackStatus::Paused
                })
                .await?;
        }
        let visible = id.map(|id| {
            (
                id.to_owned(),
                cluster.player_state.track.uri.clone(),
                cluster.player_state.is_playing,
                cluster.player_state.is_paused,
            )
        });
        if previous != visible {
            previous = visible;
            if let Some(out) = output.upgrade() {
                out.send(json!({"type":"playbackChanged"})).await?;
            }
        }
        if session.session().is_invalid() {
            anyhow::bail!("session disconnected");
        }
        loop {
            let run = async {
                if let Some(task) = &mut runner {
                    task.await;
                }
                std::future::pending::<()>().await
            };
            tokio::select! {
                _ = run => unreachable!(),
                change = updates.changed() => {change?; break;},
                _ = tokio::time::sleep(Duration::from_secs(5)) => {
                    if session.session().is_invalid() { anyhow::bail!("session disconnected"); }
                }

            }
        }
    }
}

pub async fn monitor(local: String, output: mpsc::WeakSender<Value>) {
    loop {
        if let Err(error) = observe(&local, &output).await {
            log::debug!("desktop playback observer unavailable: {error}");
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_matched_remote_owner_with_a_track_is_controllable() {
        let mut cluster = Cluster {
            active_device_id: "mac".into(),
            ..Default::default()
        };
        assert_eq!(owner(&cluster, "linux"), None);
        cluster.device.insert("mac".into(), Default::default());
        assert_eq!(owner(&cluster, "linux"), None);
        let state = cluster.player_state.mut_or_insert_default();
        state.track.mut_or_insert_default().uri = "spotify:track:one".into();
        state.is_playing = true;
        assert_eq!(owner(&cluster, "linux"), Some("mac"));
        assert_eq!(
            transport_endpoint(&cluster, "linux", "mac", "toggle"),
            Some("pause")
        );
        assert_eq!(
            transport_endpoint(&cluster, "linux", "old-owner", "skip_next"),
            None
        );
        cluster.player_state.mut_or_insert_default().is_paused = true;
        assert_eq!(
            transport_endpoint(&cluster, "linux", "mac", "toggle"),
            Some("resume")
        );
        assert_eq!(owner(&cluster, "linux"), Some("mac"));
        cluster.active_device_id = "linux".into();
        cluster.device.insert("linux".into(), Default::default());
        assert_eq!(owner(&cluster, "linux"), None);
    }
}
