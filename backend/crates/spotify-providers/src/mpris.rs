//! External desktop MPRIS adapter driven purely by the daemon's authoritative
//! `PlaybackState` watch channel. Desktop transport can target the current
//! Spotify Connect owner as well as local playback.

use mpris_server::{
    LoopStatus, Metadata, PlaybackRate, PlaybackStatus as MprisPlaybackStatus, PlayerInterface,
    Property, RootInterface, Server, Signal, Time, TrackId, Volume,
    zbus::{Result as ZbusResult, fdo},
};
use spotify_core::protocol::{CapabilityTransport, PlaybackState, PlaybackStatus, RepeatMode};
use tokio::sync::{mpsc, watch};

#[derive(Clone, Debug)]
pub enum MprisAction {
    Play,
    Pause,
    Stop,
    Next,
    Previous,
    Seek(u32),
    SetVolume(u8),
    SetShuffle(bool),
    SetRepeat(RepeatMode),
    OpenUri(String),
    Remote {
        device_id: String,
        action: RemoteTransport,
    },
}

#[derive(Clone, Copy, Debug)]
pub enum RemoteTransport {
    Play,
    Pause,
    Next,
    Previous,
}

impl RemoteTransport {
    fn available(self, state: &PlaybackState) -> bool {
        let capability = match self {
            Self::Play => state.capabilities.play,
            Self::Pause => state.capabilities.pause,
            Self::Next => state.capabilities.next,
            Self::Previous => state.capabilities.previous,
        };
        let expected = if state.active_is_local {
            CapabilityTransport::Local
        } else {
            CapabilityTransport::Connect
        };
        has_current_item(state) && capability == expected
    }
}

fn has_current_item(state: &PlaybackState) -> bool {
    state.item.is_some()
        && (state.active_is_local || !state.active_device_id.is_empty())
        && matches!(
            state.status,
            PlaybackStatus::Playing | PlaybackStatus::Paused | PlaybackStatus::Buffering
        )
}

struct MprisAdapter {
    state: watch::Receiver<PlaybackState>,
    actions: mpsc::Sender<MprisAction>,
}

impl MprisAdapter {
    fn send(&self, action: MprisAction) -> fdo::Result<()> {
        self.actions
            .try_send(action)
            .map_err(|_| fdo::Error::Failed("Playback queue busy".into()))
    }

    fn send_if_local(&self, action: MprisAction) -> fdo::Result<()> {
        if !self.current().active_is_local {
            return Ok(());
        }
        self.send(action)
    }

    fn transport(&self, action: RemoteTransport, local: MprisAction) -> fdo::Result<()> {
        self.transport_for(&self.current(), action, local)
    }

    fn transport_for(
        &self,
        state: &PlaybackState,
        action: RemoteTransport,
        local: MprisAction,
    ) -> fdo::Result<()> {
        if !action.available(state) {
            return Ok(());
        }
        if state.active_is_local {
            self.send(local)
        } else {
            self.send(MprisAction::Remote {
                device_id: state.active_device_id.clone(),
                action,
            })
        }
    }

    fn current(&self) -> PlaybackState {
        self.state.borrow().clone()
    }
}

impl RootInterface for MprisAdapter {
    async fn raise(&self) -> fdo::Result<()> {
        Ok(())
    }
    async fn quit(&self) -> fdo::Result<()> {
        self.send_if_local(MprisAction::Stop)
    }
    async fn can_quit(&self) -> fdo::Result<bool> {
        Ok(self.current().active_is_local)
    }
    async fn fullscreen(&self) -> fdo::Result<bool> {
        Ok(false)
    }
    async fn set_fullscreen(&self, _fullscreen: bool) -> ZbusResult<()> {
        Ok(())
    }
    async fn can_set_fullscreen(&self) -> fdo::Result<bool> {
        Ok(false)
    }
    async fn can_raise(&self) -> fdo::Result<bool> {
        Ok(false)
    }
    async fn has_track_list(&self) -> fdo::Result<bool> {
        Ok(false)
    }
    async fn identity(&self) -> fdo::Result<String> {
        Ok("Omarchy Spotify".into())
    }
    async fn desktop_entry(&self) -> fdo::Result<String> {
        Ok("omarchy-spotify".into())
    }
    async fn supported_uri_schemes(&self) -> fdo::Result<Vec<String>> {
        Ok(vec!["spotify".into()])
    }
    async fn supported_mime_types(&self) -> fdo::Result<Vec<String>> {
        Ok(Vec::new())
    }
}

impl PlayerInterface for MprisAdapter {
    async fn next(&self) -> fdo::Result<()> {
        self.transport(RemoteTransport::Next, MprisAction::Next)
    }
    async fn previous(&self) -> fdo::Result<()> {
        self.transport(RemoteTransport::Previous, MprisAction::Previous)
    }
    async fn pause(&self) -> fdo::Result<()> {
        self.transport(RemoteTransport::Pause, MprisAction::Pause)
    }
    async fn play_pause(&self) -> fdo::Result<()> {
        let state = self.current();
        let action = if matches!(
            state.status,
            PlaybackStatus::Playing | PlaybackStatus::Buffering
        ) {
            RemoteTransport::Pause
        } else {
            RemoteTransport::Play
        };
        let local = match action {
            RemoteTransport::Pause => MprisAction::Pause,
            _ => MprisAction::Play,
        };
        self.transport_for(&state, action, local)
    }
    async fn stop(&self) -> fdo::Result<()> {
        self.send_if_local(MprisAction::Stop)
    }
    async fn play(&self) -> fdo::Result<()> {
        self.transport(RemoteTransport::Play, MprisAction::Play)
    }

    async fn seek(&self, offset: Time) -> fdo::Result<()> {
        let s = self.current();
        if !s.active_is_local {
            return Ok(());
        }
        let current_pos = interpolated_position_ms(&s);
        let next = i64::from(current_pos)
            .saturating_add(offset.as_millis())
            .clamp(0, i64::from(s.duration_ms.max(1)));
        self.send(MprisAction::Seek(next as u32))
    }

    async fn set_position(&self, track_id: TrackId, position: Time) -> fdo::Result<()> {
        let s = self.current();
        if !s.active_is_local {
            return Ok(());
        }
        let pos = position.as_millis();
        let valid = s.item.as_ref().is_some_and(|item| {
            track_id == track_id_for(&item.uri) && pos >= 0 && pos <= i64::from(s.duration_ms)
        });
        if valid {
            self.send(MprisAction::Seek(pos as u32))?;
        }
        Ok(())
    }

    async fn open_uri(&self, uri: String) -> fdo::Result<()> {
        self.send(MprisAction::OpenUri(uri))
    }

    async fn playback_status(&self) -> fdo::Result<MprisPlaybackStatus> {
        Ok(to_mpris_status(&self.current()))
    }

    async fn loop_status(&self) -> fdo::Result<LoopStatus> {
        Ok(to_loop_status(&self.current()))
    }

    async fn set_loop_status(&self, loop_status: LoopStatus) -> ZbusResult<()> {
        let mode = match loop_status {
            LoopStatus::None => RepeatMode::Off,
            LoopStatus::Playlist => RepeatMode::Context,
            LoopStatus::Track => RepeatMode::Track,
        };
        self.send_if_local(MprisAction::SetRepeat(mode))
            .map_err(Into::into)
    }

    async fn rate(&self) -> fdo::Result<PlaybackRate> {
        Ok(1.0)
    }
    async fn set_rate(&self, _rate: PlaybackRate) -> ZbusResult<()> {
        Ok(())
    }
    async fn shuffle(&self) -> fdo::Result<bool> {
        Ok(effective_shuffle(&self.current()))
    }
    async fn set_shuffle(&self, shuffle: bool) -> ZbusResult<()> {
        self.send_if_local(MprisAction::SetShuffle(shuffle))
            .map_err(Into::into)
    }
    async fn metadata(&self) -> fdo::Result<Metadata> {
        Ok(to_metadata(&self.current()))
    }
    async fn volume(&self) -> fdo::Result<Volume> {
        Ok(effective_volume(&self.current()))
    }
    async fn set_volume(&self, volume: Volume) -> ZbusResult<()> {
        let pct = (volume.clamp(0.0, 1.0) * 100.0).round() as u8;
        self.send_if_local(MprisAction::SetVolume(pct))
            .map_err(Into::into)
    }
    async fn position(&self) -> fdo::Result<Time> {
        Ok(Time::from_millis(i64::from(interpolated_position_ms(
            &self.current(),
        ))))
    }
    async fn minimum_rate(&self) -> fdo::Result<PlaybackRate> {
        Ok(1.0)
    }
    async fn maximum_rate(&self) -> fdo::Result<PlaybackRate> {
        Ok(1.0)
    }
    async fn can_go_next(&self) -> fdo::Result<bool> {
        Ok(can_next(&self.current()))
    }
    async fn can_go_previous(&self) -> fdo::Result<bool> {
        Ok(can_prev(&self.current()))
    }
    async fn can_play(&self) -> fdo::Result<bool> {
        Ok(can_play(&self.current()))
    }
    async fn can_pause(&self) -> fdo::Result<bool> {
        Ok(can_pause(&self.current()))
    }
    async fn can_seek(&self) -> fdo::Result<bool> {
        Ok(can_seek(&self.current()))
    }
    async fn can_control(&self) -> fdo::Result<bool> {
        Ok(true)
    }
}

pub async fn serve(
    mut state_rx: watch::Receiver<PlaybackState>,
    actions: mpsc::Sender<MprisAction>,
    mut shutdown: watch::Receiver<bool>,
) -> ZbusResult<()> {
    let adapter = MprisAdapter {
        state: state_rx.clone(),
        actions,
    };
    let instance = format!("omarchy_spotify.instance{}", std::process::id());
    let server = Server::new(&instance, adapter).await?;
    let mut previous = state_rx.borrow().clone();

    loop {
        tokio::select! {
            changed = state_rx.changed() => {
                if changed.is_err() {
                    break;
                }
                let next = state_rx.borrow().clone();
                let mut props = Vec::new();
                let ownership_changed = next.active_is_local != previous.active_is_local
                    || next.active_device_id != previous.active_device_id;
                if next.active_is_local != previous.active_is_local {
                    props.push(Property::CanQuit(next.active_is_local));
                }

                if ownership_changed || to_mpris_status(&next) != to_mpris_status(&previous) {
                    props.push(Property::PlaybackStatus(to_mpris_status(&next)));
                }
                if ownership_changed || next.item != previous.item || next.duration_ms != previous.duration_ms {
                    props.push(Property::Metadata(to_metadata(&next)));
                }
                if ownership_changed || can_next(&next) != can_next(&previous) {
                    props.push(Property::CanGoNext(can_next(&next)));
                }
                if ownership_changed || can_prev(&next) != can_prev(&previous) {
                    props.push(Property::CanGoPrevious(can_prev(&next)));
                }
                if ownership_changed || can_play(&next) != can_play(&previous) {
                    props.push(Property::CanPlay(can_play(&next)));
                }
                if ownership_changed || can_pause(&next) != can_pause(&previous) {
                    props.push(Property::CanPause(can_pause(&next)));
                }
                if ownership_changed || can_seek(&next) != can_seek(&previous) {
                    props.push(Property::CanSeek(can_seek(&next)));
                }
                if ownership_changed
                    || (effective_volume(&next) - effective_volume(&previous)).abs() > 0.005
                {
                    props.push(Property::Volume(effective_volume(&next)));
                }
                if ownership_changed || effective_shuffle(&next) != effective_shuffle(&previous) {
                    props.push(Property::Shuffle(effective_shuffle(&next)));
                }
                if ownership_changed || to_loop_status(&next) != to_loop_status(&previous) {
                    props.push(Property::LoopStatus(to_loop_status(&next)));
                }
                if !props.is_empty() {
                    let _ = server.properties_changed(props).await;
                }
                // Emit Seeked only on local non-trivial position jumps (never continuous 1Hz broadcasts).
                let same_track = next.active_is_local
                    && previous.active_is_local
                    && next.item.as_ref().map(|i| &i.uri)
                        == previous.item.as_ref().map(|i| &i.uri);
                if same_track && next.position_ms.abs_diff(previous.position_ms) > 2500 {
                    let _ = server
                        .emit(Signal::Seeked {
                            position: Time::from_millis(i64::from(next.position_ms)),
                        })
                        .await;
                }
                previous = next;
            }
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
        }
    }
    Ok(())
}

fn interpolated_position_ms(state: &PlaybackState) -> u32 {
    if !has_current_item(state) {
        return 0;
    }
    let mut pos = i64::from(state.position_ms);
    if state.status == PlaybackStatus::Playing && state.position_observed_at_ms > 0 {
        let elapsed =
            (chrono::Utc::now().timestamp_millis() - state.position_observed_at_ms).max(0);
        let rate = if state.playback_rate > 0.0 {
            state.playback_rate
        } else {
            1.0
        };
        pos = pos.saturating_add((elapsed as f64 * rate) as i64);
    }
    if state.duration_ms > 0 {
        pos = pos.min(i64::from(state.duration_ms));
    }
    pos.max(0) as u32
}

fn can_next(state: &PlaybackState) -> bool {
    RemoteTransport::Next.available(state)
}

fn can_prev(state: &PlaybackState) -> bool {
    RemoteTransport::Previous.available(state)
}

fn can_play(state: &PlaybackState) -> bool {
    RemoteTransport::Play.available(state)
}

fn can_pause(state: &PlaybackState) -> bool {
    RemoteTransport::Pause.available(state)
}

fn can_seek(state: &PlaybackState) -> bool {
    state.active_is_local && state.item.is_some() && state.capabilities.seek.is_available()
}

fn effective_shuffle(state: &PlaybackState) -> bool {
    state.active_is_local && state.shuffle
}

fn effective_volume(state: &PlaybackState) -> Volume {
    if !state.active_is_local {
        return 0.0;
    }
    f64::from(state.volume_percent.unwrap_or(0)) / 100.0
}

fn to_mpris_status(state: &PlaybackState) -> MprisPlaybackStatus {
    if !has_current_item(state) {
        return MprisPlaybackStatus::Stopped;
    }
    match state.status {
        PlaybackStatus::Playing | PlaybackStatus::Buffering => MprisPlaybackStatus::Playing,
        PlaybackStatus::Paused => MprisPlaybackStatus::Paused,
        _ => MprisPlaybackStatus::Stopped,
    }
}

fn to_loop_status(state: &PlaybackState) -> LoopStatus {
    if !state.active_is_local {
        return LoopStatus::None;
    }
    match state.repeat {
        RepeatMode::Off => LoopStatus::None,
        RepeatMode::Context => LoopStatus::Playlist,
        RepeatMode::Track => LoopStatus::Track,
    }
}

fn to_metadata(state: &PlaybackState) -> Metadata {
    let mut md = Metadata::new();
    if !has_current_item(state) {
        return md;
    }
    let Some(item) = state.item.as_ref() else {
        return md;
    };
    md.set_trackid(Some(track_id_for(&item.uri)));
    md.set_title(Some(item.name.clone()));
    let artists: Vec<String> = item.artists.iter().map(|a| a.name.clone()).collect();
    if !artists.is_empty() {
        md.set_artist(Some(artists));
    } else if !item.subtitle.is_empty() {
        md.set_artist(Some(vec![item.subtitle.clone()]));
    }
    if let Some(album) = item.album.as_ref() {
        md.set_album(Some(album.name.clone()));
    }
    if !item.artwork_url.is_empty() {
        md.set_art_url(Some(item.artwork_url.clone()));
    }
    if state.duration_ms > 0 {
        md.set_length(Some(Time::from_millis(i64::from(state.duration_ms))));
    }
    md
}

fn track_id_for(uri: &str) -> TrackId {
    let sanitized: String = uri
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    TrackId::try_from(format!("/org/omarchy/spotify/track/{sanitized}"))
        .unwrap_or_else(|_| TrackId::try_from("/org/omarchy/spotify/track/current").unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use spotify_core::protocol::{DeviceCapabilities, MediaItem};

    #[test]
    fn paused_connect_owner_can_resume_from_media_keys() {
        let state = PlaybackState {
            active_device_id: "remote-owner".into(),
            status: PlaybackStatus::Paused,
            item: Some(MediaItem {
                name: "Remote track".into(),
                ..Default::default()
            }),
            capabilities: DeviceCapabilities::full_connect(false),
            ..Default::default()
        };
        let (source, receiver) = watch::channel(state);
        let (actions, mut commands) = mpsc::channel(2);
        let adapter = MprisAdapter {
            state: receiver,
            actions,
        };
        assert_eq!(
            to_mpris_status(&adapter.current()),
            MprisPlaybackStatus::Paused
        );
        adapter
            .transport(RemoteTransport::Play, MprisAction::Play)
            .unwrap();
        assert!(
            matches!(commands.try_recv().unwrap(), MprisAction::Remote { device_id, action: RemoteTransport::Play } if device_id == "remote-owner")
        );

        source.send_modify(|current| current.item = None);
        assert!(!can_play(&adapter.current()));
        adapter
            .transport(RemoteTransport::Play, MprisAction::Play)
            .unwrap();
        assert!(commands.try_recv().is_err());
    }
}
