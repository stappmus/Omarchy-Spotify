//! Spotify `spclient` HTTP transport with endpoint rotation, bounded response
//! reads, and single-retry 401 token refresh.

use crate::ap::{ApConnection, ResolvedEndpoints};
use crate::error::{Error, Result};
use crate::id::{FileId, SpotifyId, SpotifyUri};
use crate::proto::{connect, metadata, storage};
use crate::tokens::TokenManager;
use bytes::{Bytes, BytesMut};
use http::{HeaderMap, HeaderValue, Method};
use prost::Message;
use rand::RngCore;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

pub struct SpClient {
    http: reqwest::Client,
    ap: Arc<ApConnection>,
    tokens: Arc<TokenManager>,
    device_id: String,
    connection_id: Arc<Mutex<String>>,
    spclients: Mutex<VecDeque<(String, u16)>>,
}

impl SpClient {
    pub fn new(
        http: reqwest::Client,
        ap: Arc<ApConnection>,
        tokens: Arc<TokenManager>,
        device_id: String,
        connection_id: Arc<Mutex<String>>,
        endpoints: &ResolvedEndpoints,
    ) -> Self {
        let mut queue = endpoints.spclients.clone();
        if queue.is_empty() {
            queue.push_back(("spclient.wg.spotify.com".into(), 443));
        }
        Self {
            http,
            ap,
            tokens,
            device_id,
            connection_id,
            spclients: Mutex::new(queue),
        }
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    pub fn base_url(&self) -> String {
        let guard = self.spclients.lock().unwrap_or_else(|e| e.into_inner());
        let (host, port) = guard
            .front()
            .cloned()
            .unwrap_or_else(|| ("spclient.wg.spotify.com".into(), 443));
        format!("https://{host}:{port}")
    }

    fn rotate_endpoint(&self) {
        let mut guard = self.spclients.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() > 1
            && let Some(first) = guard.pop_front()
        {
            guard.push_back(first);
        }
    }

    pub fn connection_id(&self) -> String {
        self.connection_id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub async fn send_absolute(
        &self,
        method: &Method,
        url: &str,
        extra_headers: HeaderMap,
        body: &[u8],
    ) -> Result<Bytes> {
        for attempt in 0..2 {
            let bearer = self.tokens.auth_token().await?;
            let client_token = self.tokens.client_token().await.ok();

            let mut req = self
                .http
                .request(method.clone(), url)
                .headers(extra_headers.clone())
                .bearer_auth(&bearer)
                .body(body.to_vec());
            if let Some(ct) = client_token {
                req = req.header("client-token", ct);
            }

            let resp = req
                .send()
                .await
                .map_err(|e| Error::unavailable(format!("Spotify HTTP request failed: {e}")))?;
            let status = resp.status();
            if status.as_u16() == 401 && attempt == 0 {
                self.tokens.invalidate_auth_token().await;
                continue;
            }
            if !status.is_success() {
                if status.is_server_error() {
                    self.rotate_endpoint();
                }
                return Err(map_http_status(status.as_u16()));
            }
            return read_bounded_bytes(resp, MAX_RESPONSE_BYTES).await;
        }
        Err(Error::unauthenticated("Spotify returned HTTP 401"))
    }

    pub async fn request(
        &self,
        method: &Method,
        path: &str,
        extra_headers: Option<HeaderMap>,
        body: Option<&[u8]>,
        with_metrics_and_salt: bool,
    ) -> Result<Bytes> {
        if !path.starts_with('/') || path.starts_with("//") {
            return Err(Error::invalid_argument("Invalid spclient path"));
        }
        let mut url = format!("{}{}", self.base_url(), path);
        if with_metrics_and_salt {
            if !url.contains("product=0") {
                let sep = if url.contains('?') { '&' } else { '?' };
                let cc = self.ap.country();
                url.push_str(&format!("{sep}product=0&country={cc}"));
            }
            if !url.contains("salt=") {
                let sep = if url.contains('?') { '&' } else { '?' };
                url.push_str(&format!("{sep}salt={}", rand::rng().next_u32()));
            }
        }
        self.send_absolute(
            method,
            &url,
            extra_headers.unwrap_or_default(),
            body.unwrap_or_default(),
        )
        .await
    }

    pub async fn request_protobuf<M: Message>(
        &self,
        method: &Method,
        path: &str,
        extra_headers: Option<HeaderMap>,
        msg: &M,
        with_metrics_and_salt: bool,
    ) -> Result<Bytes> {
        let mut headers = extra_headers.unwrap_or_default();
        headers.insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-protobuf"),
        );
        self.request(
            method,
            path,
            Some(headers),
            Some(&msg.encode_to_vec()),
            with_metrics_and_salt,
        )
        .await
    }

    pub async fn get_extended_metadata(
        &self,
        req: &metadata::BatchedEntityRequest,
    ) -> Result<metadata::BatchedExtensionResponse> {
        let bytes = self
            .request_protobuf(
                &Method::POST,
                "/extended-metadata/v0/extended-metadata",
                None,
                req,
                true,
            )
            .await?;
        Ok(metadata::BatchedExtensionResponse::decode(bytes.as_ref())?)
    }

    pub async fn get_rootlist(&self, from: usize, length: Option<usize>) -> Result<Bytes> {
        let length = length.unwrap_or(120);
        let user = encode_path_segment(self.ap.username());
        let path = format!(
            "/playlist/v2/user/{user}/rootlist?decorate=revision,attributes,length,owner,capabilities,status_code&from={from}&length={length}"
        );
        self.request(&Method::GET, &path, None, None, true).await
    }

    pub async fn get_playlist(&self, id: &SpotifyId) -> Result<Bytes> {
        let path = format!("/playlist/v2/playlist/{}", id.to_base62());
        self.request(&Method::GET, &path, None, None, true).await
    }

    pub async fn get_user_profile(
        &self,
        username: &str,
        playlist_limit: Option<u32>,
        artist_limit: Option<u32>,
    ) -> Result<Bytes> {
        let user = encode_path_segment(username);
        let mut path = format!("/user-profile-view/v3/profile/{user}");
        let mut params = Vec::new();
        if let Some(p) = playlist_limit {
            params.push(format!("playlist_limit={p}"));
        }
        if let Some(a) = artist_limit {
            params.push(format!("artist_limit={a}"));
        }
        if !params.is_empty() {
            path.push('?');
            path.push_str(&params.join("&"));
        }
        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::ACCEPT,
            HeaderValue::from_static("application/json"),
        );
        self.request(&Method::GET, &path, Some(headers), None, true)
            .await
    }

    pub async fn get_radio_for_track(&self, uri: &SpotifyUri) -> Result<Bytes> {
        let path = format!(
            "/inspiredby-mix/v2/seed_to_playlist/{}?response-format=json",
            uri.to_uri()
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::ACCEPT,
            HeaderValue::from_static("application/json"),
        );
        self.request(&Method::GET, &path, Some(headers), None, true)
            .await
    }

    pub async fn get_apollo_station(
        &self,
        scope: &str,
        context_uri: &str,
        count: Option<usize>,
        previous_tracks: &[SpotifyId],
        autoplay: bool,
    ) -> Result<Bytes> {
        let mut path = format!("/radio-apollo/v3/{scope}/{context_uri}?autoplay={autoplay}");
        if let Some(c) = count {
            path.push_str(&format!("&count={c}"));
        }
        if !previous_tracks.is_empty() {
            let joined = previous_tracks
                .iter()
                .map(|id| id.to_base62())
                .collect::<Vec<_>>()
                .join(",");
            path.push_str(&format!("&prev_tracks={joined}"));
        }
        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::ACCEPT,
            HeaderValue::from_static("application/json"),
        );
        self.request(&Method::GET, &path, Some(headers), None, true)
            .await
    }

    pub async fn get_audio_storage(
        &self,
        file_id: FileId,
    ) -> Result<storage::StorageResolveResponse> {
        let path = format!(
            "/storage-resolve/files/audio/interactive/{}",
            file_id.to_base16()
        );
        let bytes = self.request(&Method::GET, &path, None, None, true).await?;
        Ok(storage::StorageResolveResponse::decode(bytes.as_ref())?)
    }

    pub async fn get_context_json(&self, context_uri: &str) -> Result<Value> {
        let path = format!("/context-resolve/v1/{context_uri}");
        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::ACCEPT,
            HeaderValue::from_static("application/json"),
        );
        let bytes = self
            .request(&Method::GET, &path, Some(headers), None, false)
            .await?;
        if bytes.is_empty() {
            return Err(Error::not_found("Empty context response"));
        }
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub async fn get_next_page_json(&self, page_url: &str) -> Result<Value> {
        let trimmed = page_url.trim_start_matches("hm:/");
        let path = if trimmed.starts_with('/') {
            trimmed.to_string()
        } else {
            format!("/{trimmed}")
        };
        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::ACCEPT,
            HeaderValue::from_static("application/json"),
        );
        let bytes = self
            .request(&Method::GET, &path, Some(headers), None, true)
            .await?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub async fn put_connect_state(
        &self,
        req: &connect::PutStateRequest,
    ) -> Result<connect::Cluster> {
        let conn_id = self.connection_id();
        if conn_id.is_empty() {
            return Err(Error::failed_precondition(
                "No Spotify dealer connection_id yet",
            ));
        }
        let mut headers = HeaderMap::new();
        headers.insert("x-spotify-connection-id", HeaderValue::from_str(&conn_id)?);
        let path = format!("/connect-state/v1/devices/{}", self.device_id);
        let bytes = self
            .request_protobuf(&Method::PUT, &path, Some(headers), req, true)
            .await?;
        Ok(connect::Cluster::decode(bytes.as_ref())?)
    }

    pub async fn put_connect_inactive(&self, notify: bool) -> Result<()> {
        let conn_id = self.connection_id();
        if conn_id.is_empty() {
            return Ok(());
        }
        let mut headers = HeaderMap::new();
        headers.insert("x-spotify-connection-id", HeaderValue::from_str(&conn_id)?);
        let path = format!(
            "/connect-state/v1/devices/{}/inactive?notify={notify}",
            self.device_id
        );
        let _ = self
            .request(&Method::PUT, &path, Some(headers), None, true)
            .await?;
        Ok(())
    }

    pub async fn transfer(
        &self,
        from_device_id: &str,
        to_device_id: &str,
        play: bool,
    ) -> Result<()> {
        let body = json!({
            "transfer_options": {
                "restore_paused": if play { "resume" } else { "pause" }
            }
        })
        .to_string();
        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        let path =
            format!("/connect-state/v1/connect/transfer/from/{from_device_id}/to/{to_device_id}");
        let _ = self
            .request(
                &Method::POST,
                &path,
                Some(headers),
                Some(body.as_bytes()),
                false,
            )
            .await?;
        Ok(())
    }
}

pub fn encode_path_segment(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            b => {
                use std::fmt::Write;
                let _ = write!(&mut out, "%{b:02X}");
            }
        }
    }
    out
}

pub fn build_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(25))
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(format!(
            "Spotify/{} Linux/0 (omarchy-spotify/{})",
            crate::ap::SPOTIFY_VERSION,
            env!("CARGO_PKG_VERSION")
        ))
        .build()
        .expect("reqwest TLS client")
}

pub async fn read_bounded_bytes(mut resp: reqwest::Response, limit: usize) -> Result<Bytes> {
    if resp.content_length().is_some_and(|len| len > limit as u64) {
        return Err(Error::failed_precondition(
            "Spotify HTTP response exceeds size limit",
        ));
    }
    let mut out = BytesMut::new();
    while let Some(chunk) = resp.chunk().await? {
        if chunk.len() > limit.saturating_sub(out.len()) {
            return Err(Error::failed_precondition(
                "Spotify HTTP response exceeds size limit",
            ));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out.freeze())
}

fn map_http_status(code: u16) -> Error {
    let msg = format!("Spotify returned HTTP {code}");
    match code {
        400 => Error::invalid_argument(msg),
        401 => Error::unauthenticated(msg),
        403 => Error::permission_denied(msg),
        404 => Error::not_found(msg),
        412 => Error::failed_precondition(msg),
        429 => Error::resource_exhausted(msg),
        _ => Error::unavailable(msg),
    }
}
