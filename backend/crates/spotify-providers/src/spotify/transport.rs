//! Native Spotify spclient, collection-v2, playlist-v2, Pathfinder, and
//! connect-state transport built directly on `spotify_native::NativeSession`.

use super::collection_proto::{
    CollectionItem, ContainsRequest, ContainsResponse, PageRequest, PageResponse, WriteRequest,
};
use bytes::Bytes;
use http::{HeaderMap, Method};
use prost::Message as ProstMessage;
use serde_json::{Value, json};
use spotify_native::proto::connect::SetVolumeCommand;
use spotify_native::proto::playlist4::{ListChanges, SelectedListContent};
use spotify_native::{
    Error, NativeSession, SPOTIFY_SEMANTIC_VERSION, SpotifyId, spclient::SpClient,
};
use std::ops::Deref;
use std::sync::Arc;
use std::time::Duration;

pub struct NativeApi {
    session: Arc<NativeSession>,
    core: Arc<SpClient>,
}

impl Deref for NativeApi {
    type Target = SpClient;
    fn deref(&self) -> &SpClient {
        &self.core
    }
}

impl NativeApi {
    pub fn new(session: &Arc<NativeSession>) -> Self {
        Self {
            session: Arc::clone(session),
            core: Arc::clone(session.spclient()),
        }
    }

    pub async fn request(
        &self,
        method: &Method,
        path: &str,
        headers: Option<HeaderMap>,
        body: Option<&[u8]>,
    ) -> Result<Bytes, Error> {
        self.core.request(method, path, headers, body, false).await
    }

    async fn proto<M: ProstMessage>(
        &self,
        path: &str,
        message: &M,
        content_type: &'static str,
    ) -> Result<Bytes, Error> {
        let headers = HeaderMap::from_iter([
            (
                http::header::CONTENT_TYPE,
                http::HeaderValue::from_static(content_type),
            ),
            (
                http::header::ACCEPT,
                http::HeaderValue::from_static(content_type),
            ),
        ]);
        self.request(
            &Method::POST,
            path,
            Some(headers),
            Some(&message.encode_to_vec()),
        )
        .await
    }

    pub async fn get_collection_page(
        &self,
        set: &str,
        token: &str,
        limit: i32,
    ) -> Result<PageResponse, Error> {
        let request = PageRequest {
            username: self.session.username().to_string(),
            set: set.into(),
            pagination_token: token.into(),
            limit,
        };
        let bytes = self.collection("/collection/v2/paging", &request).await?;
        PageResponse::decode(bytes)
            .map_err(|_| Error::failed_precondition("Invalid Spotify collection response"))
    }

    pub async fn write_collection(
        &self,
        set: &str,
        items: Vec<CollectionItem>,
    ) -> Result<(), Error> {
        let request = WriteRequest {
            username: self.session.username().to_string(),
            set: set.into(),
            items,
        };
        self.collection("/collection/v2/write", &request).await?;
        Ok(())
    }

    pub async fn collection_contains(&self, set: &str, uris: &[&str]) -> Result<Vec<bool>, Error> {
        let request = ContainsRequest {
            username: self.session.username().to_string(),
            set: set.into(),
            items: uris
                .iter()
                .map(|uri| CollectionItem {
                    uri: (*uri).into(),
                    ..Default::default()
                })
                .collect(),
        };
        let bytes = self.collection("/collection/v2/contains", &request).await?;
        let result = ContainsResponse::decode(bytes)
            .map_err(|_| Error::failed_precondition("Invalid Spotify collection response"))?;
        if result.found.len() != uris.len() {
            return Err(Error::failed_precondition(
                "Incomplete Spotify collection response",
            ));
        }
        Ok(result.found)
    }

    async fn collection<M: ProstMessage>(&self, path: &str, message: &M) -> Result<Bytes, Error> {
        let headers = HeaderMap::from_iter([
            (
                http::header::CONTENT_TYPE,
                http::HeaderValue::from_static("application/vnd.collection-v2.spotify.proto"),
            ),
            (
                http::header::ACCEPT,
                http::HeaderValue::from_static("application/vnd.collection-v2.spotify.proto"),
            ),
        ]);
        self.request(
            &Method::POST,
            path,
            Some(headers),
            Some(&message.encode_to_vec()),
        )
        .await
    }

    async fn playlist_changes(
        &self,
        path: &str,
        changes: &ListChanges,
    ) -> Result<SelectedListContent, Error> {
        let bytes = self
            .proto(path, changes, "application/x-www-form-urlencoded")
            .await?;
        Ok(SelectedListContent::decode(bytes.as_ref())?)
    }

    pub async fn post_playlist_changes(
        &self,
        id: &SpotifyId,
        changes: &ListChanges,
    ) -> Result<SelectedListContent, Error> {
        self.playlist_changes(
            &format!("/playlist/v2/playlist/{}/changes", id.to_base62()),
            changes,
        )
        .await
    }

    pub async fn post_rootlist_changes(
        &self,
        changes: &ListChanges,
    ) -> Result<SelectedListContent, Error> {
        self.playlist_changes(
            &format!(
                "/playlist/v2/user/{}/rootlist/changes",
                spotify_native::spclient::encode_path_segment(self.session.username())
            ),
            changes,
        )
        .await
    }

    pub async fn pathfinder_query(
        &self,
        operation: &str,
        hash: &str,
        variables: Value,
    ) -> Result<Value, Error> {
        let body = json!({
            "operationName": operation,
            "variables": variables,
            "extensions": { "persistedQuery": { "version": 1, "sha256Hash": hash } }
        })
        .to_string();
        let headers = HeaderMap::from_iter([
            (
                http::header::CONTENT_TYPE,
                http::HeaderValue::from_static("application/json"),
            ),
            (
                http::header::HeaderName::from_static("app-platform"),
                http::HeaderValue::from_static("Win32_x86_64"),
            ),
            (
                http::header::HeaderName::from_static("spotify-app-version"),
                http::HeaderValue::from_static(SPOTIFY_SEMANTIC_VERSION),
            ),
        ]);
        let bytes = self
            .core
            .send_absolute(
                &Method::POST,
                "https://api-partner.spotify.com/pathfinder/v2/query",
                headers,
                body.as_bytes(),
            )
            .await?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub async fn send_player_command(
        &self,
        target: &str,
        mut command: Value,
    ) -> Result<Bytes, Error> {
        let now = chrono::Utc::now().timestamp_millis();
        let id = format!("{:032x}", rand::random::<u128>());
        if let Some(object) = command.as_object_mut() {
            object.entry("options").or_insert(json!({
                "override_restrictions": false,
                "only_for_local_device": false,
                "system_initiated": false
            }));
            object.entry("logging_params").or_insert(json!({
                "command_initiated_time": now,
                "command_received_time": now,
                "page_instance_ids": [],
                "interaction_ids": [],
                "device_identifier": self.session.device_id(),
                "command_id": id
            }));
        }
        let body = json!({
            "command": command,
            "connection_type": "wlan",
            "intent_id": id
        })
        .to_string();
        let mut headers = HeaderMap::new();
        headers.insert(http::header::CONTENT_TYPE, "application/json".parse()?);
        headers.insert(
            "x-spotify-connection-id",
            self.session.connection_id().parse()?,
        );
        self.request(
            &Method::POST,
            &format!(
                "/connect-state/v1/player/command/from/{}/to/{target}",
                self.session.device_id()
            ),
            Some(headers),
            Some(body.as_bytes()),
        )
        .await
    }

    pub async fn set_remote_volume(&self, target: &str, volume: u16) -> Result<Bytes, Error> {
        let body = SetVolumeCommand {
            volume: volume.into(),
        }
        .encode_to_vec();
        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::CONTENT_TYPE,
            "application/x-protobuf".parse()?,
        );
        headers.insert(
            "x-spotify-connection-id",
            self.session.connection_id().parse()?,
        );
        self.request(
            &Method::PUT,
            &format!(
                "/connect-state/v1/connect/volume/from/{}/to/{target}",
                self.session.device_id()
            ),
            Some(headers),
            Some(&body),
        )
        .await
    }
}

/// Retries idempotent reads after transient 5xx responses, at most twice.
pub async fn retry_read<T, F, Fut>(mut read: F) -> Result<T, Error>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, Error>>,
{
    let mut attempt = 0;
    loop {
        match read().await {
            Err(error) if attempt < 2 && is_server_error(&error) => {
                attempt += 1;
                tokio::time::sleep(Duration::from_millis(400 * attempt)).await;
            }
            result => return result,
        }
    }
}

fn is_server_error(error: &Error) -> bool {
    let text = error.to_string();
    [
        "HTTP 500", "HTTP 502", "HTTP 503", "HTTP 504", "500 ", "502 ", "503 ", "504 ",
    ]
    .iter()
    .any(|code| text.contains(code))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_error_detector_matches_http_status_strings() {
        assert!(is_server_error(&Error::unavailable(
            "Spotify returned HTTP 503"
        )));
        assert!(is_server_error(&Error::unavailable(
            "Spotify returned HTTP 502"
        )));
        assert!(!is_server_error(&Error::unavailable(
            "Spotify returned HTTP 404"
        )));
    }
}
