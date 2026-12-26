//! Spotify `client-token` and `login5` token managers with SHA-1 hashcash
//! challenge solving and single-flight caching.

use crate::ap::{KEYMASTER_CLIENT_ID, SPOTIFY_SEMANTIC_VERSION};
use crate::error::{Error, Result};
use crate::proto::{clienttoken, login5};
use prost::Message;
use sha1::{Digest, Sha1};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const TOKEN_SAFETY_MARGIN: Duration = Duration::from_secs(60);
const HASHCASH_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CHALLENGE_TRIES: u8 = 3;

#[derive(Clone)]
struct CachedToken {
    value: String,
    expires_at: Instant,
}

impl CachedToken {
    fn is_valid(&self) -> bool {
        Instant::now() + TOKEN_SAFETY_MARGIN < self.expires_at
    }
}

pub struct TokenManager {
    http: reqwest::Client,
    device_id: String,
    username: String,
    stored_credential: Vec<u8>,
    client_token: Mutex<Option<CachedToken>>,
    auth_token: Mutex<Option<CachedToken>>,
}

impl TokenManager {
    pub fn new(
        http: reqwest::Client,
        device_id: String,
        username: String,
        stored_credential: Vec<u8>,
    ) -> Self {
        Self {
            http,
            device_id,
            username,
            stored_credential,
            client_token: Mutex::new(None),
            auth_token: Mutex::new(None),
        }
    }

    pub async fn client_token(&self) -> Result<String> {
        let mut guard = self.client_token.lock().await;
        if let Some(tok) = guard.as_ref()
            && tok.is_valid()
        {
            return Ok(tok.value.clone());
        }

        let token = self.fetch_client_token().await?;
        let value = token.value.clone();
        *guard = Some(token);
        Ok(value)
    }

    pub async fn auth_token(&self) -> Result<String> {
        let mut guard = self.auth_token.lock().await;
        if let Some(tok) = guard.as_ref()
            && tok.is_valid()
        {
            return Ok(tok.value.clone());
        }

        let token = self.fetch_login5_token().await?;
        let value = token.value.clone();
        *guard = Some(token);
        Ok(value)
    }

    pub async fn invalidate_auth_token(&self) {
        *self.auth_token.lock().await = None;
    }

    async fn post_client_token(&self, req: &clienttoken::ClientTokenRequest) -> Result<Vec<u8>> {
        let resp = self
            .http
            .post("https://clienttoken.spotify.com/v1/clienttoken")
            .header(http::header::ACCEPT, "application/x-protobuf")
            .header(http::header::CONTENT_TYPE, "application/x-protobuf")
            .body(req.encode_to_vec())
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(Error::unavailable(format!(
                "clienttoken returned HTTP {}",
                resp.status().as_u16()
            )));
        }
        Ok(crate::spclient::read_bounded_bytes(resp, 1024 * 1024)
            .await?
            .to_vec())
    }

    async fn fetch_client_token(&self) -> Result<CachedToken> {
        let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "6.0.0".to_string());

        let base_req = clienttoken::ClientTokenRequest {
            request_type: clienttoken::REQ_CLIENT_DATA,
            client_data: Some(clienttoken::ClientDataRequest {
                client_version: SPOTIFY_SEMANTIC_VERSION.to_string(),
                client_id: KEYMASTER_CLIENT_ID.to_string(),
                connectivity_sdk_data: Some(clienttoken::ConnectivitySdkData {
                    platform_specific_data: Some(clienttoken::PlatformSpecificData {
                        desktop_linux: Some(clienttoken::NativeDesktopLinuxData {
                            system_name: "Linux".into(),
                            system_release: kernel.clone(),
                            system_version: kernel,
                            hardware: std::env::consts::ARCH.into(),
                        }),
                    }),
                    device_id: self.device_id.clone(),
                }),
            }),
            challenge_answers: None,
        };

        let mut raw = self.post_client_token(&base_req).await?;
        for attempt in 1..=MAX_CHALLENGE_TRIES {
            let msg = clienttoken::ClientTokenResponse::decode(raw.as_slice())?;
            match msg.response_type {
                clienttoken::RESP_GRANTED_TOKEN => {
                    let granted = msg.granted_token.ok_or_else(|| {
                        Error::failed_precondition("clienttoken missing granted_token")
                    })?;
                    let ttl = granted.refresh_after_seconds.max(300) as u64;
                    return Ok(CachedToken {
                        value: granted.token,
                        expires_at: Instant::now() + Duration::from_secs(ttl),
                    });
                }
                clienttoken::RESP_CHALLENGES => {
                    let ch = msg.challenges.ok_or_else(|| {
                        Error::failed_precondition("clienttoken missing challenges")
                    })?;
                    let first = ch.challenges.first().ok_or_else(|| {
                        Error::failed_precondition("clienttoken returned empty challenges")
                    })?;
                    let params = first.evaluate_hashcash_parameters.as_ref().ok_or_else(|| {
                        Error::failed_precondition("Unsupported clienttoken challenge type")
                    })?;
                    let prefix = hex::decode(&params.prefix).map_err(|_| {
                        Error::failed_precondition("Invalid clienttoken hashcash hex prefix")
                    })?;
                    let length = params.length;
                    let (suffix, _) =
                        tokio::task::spawn_blocking(move || solve_hashcash(&[], &prefix, length))
                            .await
                            .map_err(|_| Error::unavailable("Hashcash solver task cancelled"))??;
                    let answer_req = clienttoken::ClientTokenRequest {
                        request_type: clienttoken::REQ_CHALLENGE_ANSWERS,
                        client_data: None,
                        challenge_answers: Some(clienttoken::ChallengeAnswersRequest {
                            state: ch.state,
                            answers: vec![clienttoken::ChallengeAnswer {
                                challenge_type: clienttoken::CHALLENGE_HASH_CASH,
                                hash_cash: Some(clienttoken::HashCashAnswer {
                                    suffix: hex::encode_upper(suffix),
                                }),
                            }],
                        }),
                    };
                    match self.post_client_token(&answer_req).await {
                        Ok(next) => raw = next,
                        Err(_) if attempt < MAX_CHALLENGE_TRIES => {
                            raw = self.post_client_token(&base_req).await?;
                        }
                        Err(e) => return Err(e),
                    }
                }
                other => {
                    return Err(Error::failed_precondition(format!(
                        "Unexpected clienttoken response_type {other}"
                    )));
                }
            }
        }
        Err(Error::failed_precondition(
            "Unable to acquire Spotify client token after challenge retries",
        ))
    }

    async fn post_login5(&self, req: &login5::LoginRequest, client_token: &str) -> Result<Vec<u8>> {
        let resp = self
            .http
            .post("https://login5.spotify.com/v3/login")
            .header(http::header::ACCEPT, "application/x-protobuf")
            .header(http::header::CONTENT_TYPE, "application/x-protobuf")
            .header("client-token", client_token)
            .body(req.encode_to_vec())
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(Error::unavailable(format!(
                "login5 returned HTTP {}",
                resp.status().as_u16()
            )));
        }
        Ok(crate::spclient::read_bounded_bytes(resp, 1024 * 1024)
            .await?
            .to_vec())
    }

    async fn fetch_login5_token(&self) -> Result<CachedToken> {
        if self.stored_credential.is_empty() {
            return Err(Error::unauthenticated(
                "No stored Spotify credentials available for login5",
            ));
        }
        let client_token = self.client_token().await?;
        let mut req = login5::LoginRequest {
            client_info: Some(login5::ClientInfo {
                client_id: KEYMASTER_CLIENT_ID.to_string(),
                device_id: self.device_id.clone(),
            }),
            login_context: Vec::new(),
            challenge_solutions: None,
            stored_credential: Some(login5::StoredCredential {
                username: self.username.clone(),
                data: self.stored_credential.clone(),
            }),
        };

        let mut raw = self.post_login5(&req, &client_token).await?;
        for attempt in 1..=MAX_CHALLENGE_TRIES {
            let msg = login5::LoginResponse::decode(raw.as_slice())?;
            if let Some(ok) = msg.ok {
                let ttl = ok.access_token_expires_in.max(300) as u64;
                return Ok(CachedToken {
                    value: ok.access_token,
                    expires_at: Instant::now() + Duration::from_secs(ttl),
                });
            }
            if let Some(err_code) = msg.error {
                if err_code == login5::LOGIN_ERR_TIMEOUT
                    || err_code == login5::LOGIN_ERR_TOO_MANY_ATTEMPTS
                {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                } else if err_code == login5::LOGIN_ERR_INVALID_CREDENTIALS {
                    return Err(Error::unauthenticated(
                        "Spotify login5 rejected credentials (invalid credentials)",
                    ));
                } else {
                    return Err(Error::unavailable(format!(
                        "Spotify login5 temporary error (code {err_code})"
                    )));
                }
            }
            if let Some(challenges) = msg.challenges {
                let mut solutions = Vec::new();
                for ch in challenges.challenges {
                    if ch.code.is_some() {
                        return Err(Error::permission_denied(
                            "Spotify login5 requested unsupported code challenge",
                        ));
                    }
                    if let Some(hc) = ch.hashcash {
                        let ctx = msg.login_context.clone();
                        let prefix = hc.prefix.clone();
                        let length = hc.length;
                        let (suffix, dur) = tokio::task::spawn_blocking(move || {
                            solve_hashcash(&ctx, &prefix, length)
                        })
                        .await
                        .map_err(|_| Error::unavailable("Hashcash solver task cancelled"))??;
                        solutions.push(login5::ChallengeSolution {
                            hashcash: Some(login5::HashcashSolution {
                                suffix: suffix.to_vec(),
                                duration: Some(login5::ProtoDuration {
                                    seconds: dur.as_secs() as i64,
                                    nanos: dur.subsec_nanos() as i32,
                                }),
                            }),
                        });
                    }
                }
                req.challenge_solutions = Some(login5::ChallengeSolutions { solutions });
                req.login_context = msg.login_context;
            }
            if attempt < MAX_CHALLENGE_TRIES {
                raw = self.post_login5(&req, &client_token).await?;
            }
        }
        Err(Error::failed_precondition(
            "Unable to acquire Spotify login5 access token",
        ))
    }
}

pub fn solve_hashcash(ctx: &[u8], prefix: &[u8], length: i32) -> Result<([u8; 16], Duration)> {
    if !(0..=64).contains(&length) {
        return Err(Error::invalid_argument(format!(
            "Invalid hashcash length: {length}"
        )));
    }
    let started = Instant::now();
    let ctx_hash = Sha1::digest(ctx);
    let target = i64::from_be_bytes(ctx_hash[12..20].try_into().expect("8 bytes"));
    let needed_zeros = length as u32;
    let mut counter: i64 = 0;

    loop {
        if (counter & 0x3fff) == 0 && started.elapsed() >= HASHCASH_TIMEOUT {
            return Err(Error::deadline_exceeded("Hashcash PoW challenge timed out"));
        }
        let mut suffix = [0u8; 16];
        suffix[0..8].copy_from_slice(&target.wrapping_add(counter).to_be_bytes());
        suffix[8..16].copy_from_slice(&counter.to_be_bytes());

        let mut hasher = Sha1::new();
        hasher.update(prefix);
        hasher.update(suffix);
        let digest = hasher.finalize();
        let tail = i64::from_be_bytes(digest[12..20].try_into().expect("8 bytes"));
        if tail.trailing_zeros() >= needed_zeros {
            return Ok((suffix, started.elapsed()));
        }
        counter = counter.wrapping_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashcash_solver_satisfies_trailing_zero_requirement() {
        let prefix = b"test-prefix";
        let ctx = b"login-context";
        let (suffix, _dur) = solve_hashcash(ctx, prefix, 10).expect("hashcash solves quickly");
        let mut hasher = Sha1::new();
        hasher.update(prefix);
        hasher.update(suffix);
        let digest = hasher.finalize();
        let tail = i64::from_be_bytes(digest[12..20].try_into().unwrap());
        assert!(tail.trailing_zeros() >= 10);
    }
}
