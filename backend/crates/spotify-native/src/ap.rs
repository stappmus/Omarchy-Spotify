//! Spotify Access Point (AP) resolver, Diffie-Hellman + RSA-2048 handshake,
//! Shannon-encrypted framed TCP connection, in-process Premium verification
//! (never calling `process::exit`), and AudioKey request multiplexer.

use crate::error::{Error, ErrorKind, Result};
use crate::id::{FileId, SpotifyId};
use crate::proto::{auth, keyexchange};
use crate::shannon::Shannon;
use bytes::{BufMut, Bytes, BytesMut};
use hmac::{Hmac, Mac};
use num_bigint::BigUint;
use prost::Message;
use rand::RngCore;
use rsa::{Pkcs1v15Sign, RsaPublicKey};
use serde::Deserialize;
use sha1::{Digest, Sha1};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};

pub const KEYMASTER_CLIENT_ID: &str = "65b708073fc0480ea92a077233ca87bd";
pub const SPOTIFY_VERSION: u64 = 124_200_290;
pub const SPOTIFY_SEMANTIC_VERSION: &str = "1.2.52.442";
pub const SPOTIFY_SPIRC_VERSION: &str = "3.2.6";

const PACKET_PING: u8 = 0x04;
const PACKET_REQUEST_KEY: u8 = 0x0c;
const PACKET_AES_KEY: u8 = 0x0d;
const PACKET_AES_KEY_ERROR: u8 = 0x0e;
const PACKET_COUNTRY_CODE: u8 = 0x1b;
const PACKET_PONG: u8 = 0x49;
const PACKET_PONG_ACK: u8 = 0x4a;
const PACKET_PRODUCT_INFO: u8 = 0x50;
const PACKET_LOGIN: u8 = 0xab;
const PACKET_AP_WELCOME: u8 = 0xac;
const PACKET_AUTH_FAILURE: u8 = 0xad;

const MAX_AP_HANDSHAKE_PACKET: usize = 64 * 1024;
const AP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const AUDIO_KEY_TIMEOUT: Duration = Duration::from_secs(4);
const PRODUCT_INFO_TIMEOUT: Duration = Duration::from_secs(5);

/// Oakley Group 1 (768-bit) MODP prime used by Spotify's AP key exchange.
const DH_PRIME_BYTES: [u8; 96] = [
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xc9, 0x0f, 0xda, 0xa2, 0x21, 0x68, 0xc2, 0x34,
    0xc4, 0xc6, 0x62, 0x8b, 0x80, 0xdc, 0x1c, 0xd1, 0x29, 0x02, 0x4e, 0x08, 0x8a, 0x67, 0xcc, 0x74,
    0x02, 0x0b, 0xbe, 0xa6, 0x3b, 0x13, 0x9b, 0x22, 0x51, 0x4a, 0x08, 0x79, 0x8e, 0x34, 0x04, 0xdd,
    0xef, 0x95, 0x19, 0xb3, 0xcd, 0x3a, 0x43, 0x1b, 0x30, 0x2b, 0x0a, 0x6d, 0xf2, 0x5f, 0x14, 0x37,
    0x4f, 0xe1, 0x35, 0x6d, 0x6d, 0x51, 0xc2, 0x45, 0xe4, 0x85, 0xb5, 0x76, 0x62, 0x5e, 0x7e, 0xc6,
    0xf4, 0x4c, 0x42, 0xe9, 0xa6, 0x3a, 0x36, 0x20, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
];

/// Pinned Spotify AP RSA-2048 public key modulus (`e = 65537`).
const SERVER_RSA_MODULUS: [u8; 256] = [
    0xac, 0xe0, 0x46, 0x0b, 0xff, 0xc2, 0x30, 0xaf, 0xf4, 0x6b, 0xfe, 0xc3, 0xbf, 0xbf, 0x86, 0x3d,
    0xa1, 0x91, 0xc6, 0xcc, 0x33, 0x6c, 0x93, 0xa1, 0x4f, 0xb3, 0xb0, 0x16, 0x12, 0xac, 0xac, 0x6a,
    0xf1, 0x80, 0xe7, 0xf6, 0x14, 0xd9, 0x42, 0x9d, 0xbe, 0x2e, 0x34, 0x66, 0x43, 0xe3, 0x62, 0xd2,
    0x32, 0x7a, 0x1a, 0x0d, 0x92, 0x3b, 0xae, 0xdd, 0x14, 0x02, 0xb1, 0x81, 0x55, 0x05, 0x61, 0x04,
    0xd5, 0x2c, 0x96, 0xa4, 0x4c, 0x1e, 0xcc, 0x02, 0x4a, 0xd4, 0xb2, 0x0c, 0x00, 0x1f, 0x17, 0xed,
    0xc2, 0x2f, 0xc4, 0x35, 0x21, 0xc8, 0xf0, 0xcb, 0xae, 0xd2, 0xad, 0xd7, 0x2b, 0x0f, 0x9d, 0xb3,
    0xc5, 0x32, 0x1a, 0x2a, 0xfe, 0x59, 0xf3, 0x5a, 0x0d, 0xac, 0x68, 0xf1, 0xfa, 0x62, 0x1e, 0xfb,
    0x2c, 0x8d, 0x0c, 0xb7, 0x39, 0x2d, 0x92, 0x47, 0xe3, 0xd7, 0x35, 0x1a, 0x6d, 0xbd, 0x24, 0xc2,
    0xae, 0x25, 0x5b, 0x88, 0xff, 0xab, 0x73, 0x29, 0x8a, 0x0b, 0xcc, 0xcd, 0x0c, 0x58, 0x67, 0x31,
    0x89, 0xe8, 0xbd, 0x34, 0x80, 0x78, 0x4a, 0x5f, 0xc9, 0x6b, 0x89, 0x9d, 0x95, 0x6b, 0xfc, 0x86,
    0xd7, 0x4f, 0x33, 0xa6, 0x78, 0x17, 0x96, 0xc9, 0xc3, 0x2d, 0x0d, 0x32, 0xa5, 0xab, 0xcd, 0x05,
    0x27, 0xe2, 0xf7, 0x10, 0xa3, 0x96, 0x13, 0xc4, 0x2f, 0x99, 0xc0, 0x27, 0xbf, 0xed, 0x04, 0x9c,
    0x3c, 0x27, 0x58, 0x04, 0xb6, 0xb2, 0x19, 0xf9, 0xc1, 0x2f, 0x02, 0xe9, 0x48, 0x63, 0xec, 0xa1,
    0xb6, 0x42, 0xa0, 0x9d, 0x48, 0x25, 0xf8, 0xb3, 0x9d, 0xd0, 0xe8, 0x6a, 0xf9, 0x48, 0x4d, 0xa1,
    0xc2, 0xba, 0x86, 0x30, 0x42, 0xea, 0x9d, 0xb3, 0x08, 0x6c, 0x19, 0x0e, 0x48, 0xb3, 0x9d, 0x66,
    0xeb, 0x00, 0x06, 0xa2, 0x5a, 0xee, 0xa1, 0x1b, 0x13, 0x87, 0x3c, 0xd7, 0x19, 0xe6, 0x55, 0xbd,
];

#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub username: Option<String>,
    pub auth_type: i32,
    pub auth_data: Vec<u8>,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("username", &self.username)
            .field("auth_type", &self.auth_type)
            .field("auth_data", &"[redacted]")
            .finish()
    }
}

impl Credentials {
    pub fn with_access_token(token: impl Into<String>) -> Self {
        Self {
            username: None,
            auth_type: auth::AUTH_SPOTIFY_TOKEN,
            auth_data: token.into().into_bytes(),
        }
    }

    pub fn stored(username: String, auth_type: i32, auth_data: Vec<u8>) -> Self {
        Self {
            username: Some(username),
            auth_type,
            auth_data,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct AudioKey(pub [u8; 16]);

impl std::fmt::Debug for AudioKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AudioKey([redacted])")
    }
}

#[derive(Clone, Debug, Default)]
pub struct ResolvedEndpoints {
    pub accesspoints: VecDeque<(String, u16)>,
    pub dealers: VecDeque<(String, u16)>,
    pub spclients: VecDeque<(String, u16)>,
}

#[derive(Deserialize, Default)]
struct ApResolveJson {
    #[serde(default)]
    accesspoint: Vec<String>,
    #[serde(default)]
    dealer: Vec<String>,
    #[serde(default)]
    spclient: Vec<String>,
}

fn parse_host_ports(entries: Vec<String>) -> VecDeque<(String, u16)> {
    entries
        .into_iter()
        .filter_map(|raw| {
            let (host, port) = raw.rsplit_once(':')?;
            let port: u16 = port.parse().ok()?;
            if host.is_empty() {
                return None;
            }
            Some((host.to_string(), port))
        })
        .collect()
}

pub async fn resolve_endpoints(http: &reqwest::Client) -> ResolvedEndpoints {
    let parsed = match http
        .get("https://apresolve.spotify.com/?type=accesspoint&type=dealer&type=spclient")
        .timeout(Duration::from_secs(10))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            match crate::spclient::read_bounded_bytes(resp, 512 * 1024).await {
                Ok(bytes) => serde_json::from_slice::<ApResolveJson>(&bytes).unwrap_or_default(),
                Err(err) => {
                    log::warn!("apresolve body read failed: {err}");
                    ApResolveJson::default()
                }
            }
        }
        Ok(resp) => {
            log::warn!("apresolve returned HTTP {}", resp.status().as_u16());
            ApResolveJson::default()
        }
        Err(err) => {
            log::warn!("apresolve failed: {err}");
            ApResolveJson::default()
        }
    };

    let mut out = ResolvedEndpoints {
        accesspoints: parse_host_ports(parsed.accesspoint),
        dealers: parse_host_ports(parsed.dealer),
        spclients: parse_host_ports(parsed.spclient),
    };
    if out.accesspoints.is_empty() {
        out.accesspoints.push_back(("ap.spotify.com".into(), 443));
    }
    if out.dealers.is_empty() {
        out.dealers.push_back(("dealer.spotify.com".into(), 443));
    }
    if out.spclients.is_empty() {
        out.spclients
            .push_back(("spclient.wg.spotify.com".into(), 443));
    }
    out
}

struct ShannonReader {
    stream: tokio::net::tcp::OwnedReadHalf,
    dec: Shannon,
    dec_nonce: u32,
}

impl ShannonReader {
    async fn recv_packet(&mut self) -> Result<(u8, Bytes)> {
        let mut header = [0u8; 3];
        self.stream.read_exact(&mut header).await?;

        self.dec.nonce_u32(self.dec_nonce);
        self.dec_nonce = self.dec_nonce.wrapping_add(1);
        self.dec.decrypt(&mut header);

        let cmd = header[0];
        let size = u16::from_be_bytes([header[1], header[2]]) as usize;
        let mut body_and_mac = vec![0u8; size + 4];
        self.stream.read_exact(&mut body_and_mac).await?;

        let (payload, mac) = body_and_mac.split_at_mut(size);
        self.dec.decrypt(payload);
        self.dec.check_mac(mac)?;
        Ok((cmd, Bytes::copy_from_slice(payload)))
    }
}

struct ShannonWriter {
    stream: tokio::net::tcp::OwnedWriteHalf,
    enc: Shannon,
    enc_nonce: u32,
}

impl ShannonWriter {
    async fn send_packet(&mut self, cmd: u8, payload: &[u8]) -> Result<()> {
        if payload.len() > u16::MAX as usize {
            return Err(Error::invalid_argument("AP packet payload too large"));
        }
        let mut frame = BytesMut::with_capacity(3 + payload.len() + 4);
        frame.put_u8(cmd);
        frame.put_u16(payload.len() as u16);
        frame.extend_from_slice(payload);

        self.enc.nonce_u32(self.enc_nonce);
        self.enc_nonce = self.enc_nonce.wrapping_add(1);
        self.enc.encrypt(&mut frame);

        let mut mac = [0u8; 4];
        self.enc.finish(&mut mac);
        frame.extend_from_slice(&mac);

        self.stream.write_all(&frame).await?;
        self.stream.flush().await?;
        Ok(())
    }
}

struct ShannonTransport {
    stream: TcpStream,
    enc: Shannon,
    dec: Shannon,
    enc_nonce: u32,
    dec_nonce: u32,
}

impl ShannonTransport {
    fn into_split(self) -> (ShannonReader, ShannonWriter) {
        let (read_half, write_half) = self.stream.into_split();
        (
            ShannonReader {
                stream: read_half,
                dec: self.dec,
                dec_nonce: self.dec_nonce,
            },
            ShannonWriter {
                stream: write_half,
                enc: self.enc,
                enc_nonce: self.enc_nonce,
            },
        )
    }

    async fn send_packet(&mut self, cmd: u8, payload: &[u8]) -> Result<()> {
        if payload.len() > u16::MAX as usize {
            return Err(Error::invalid_argument("AP packet payload too large"));
        }
        let mut frame = BytesMut::with_capacity(3 + payload.len() + 4);
        frame.put_u8(cmd);
        frame.put_u16(payload.len() as u16);
        frame.extend_from_slice(payload);

        self.enc.nonce_u32(self.enc_nonce);
        self.enc_nonce = self.enc_nonce.wrapping_add(1);
        self.enc.encrypt(&mut frame);

        let mut mac = [0u8; 4];
        self.enc.finish(&mut mac);
        frame.extend_from_slice(&mac);

        self.stream.write_all(&frame).await?;
        self.stream.flush().await?;
        Ok(())
    }

    async fn recv_packet(&mut self) -> Result<(u8, Bytes)> {
        let mut header = [0u8; 3];
        self.stream.read_exact(&mut header).await?;

        self.dec.nonce_u32(self.dec_nonce);
        self.dec_nonce = self.dec_nonce.wrapping_add(1);
        self.dec.decrypt(&mut header);

        let cmd = header[0];
        let size = u16::from_be_bytes([header[1], header[2]]) as usize;
        let mut body_and_mac = vec![0u8; size + 4];
        self.stream.read_exact(&mut body_and_mac).await?;

        let (payload, mac) = body_and_mac.split_at_mut(size);
        self.dec.decrypt(payload);
        self.dec.check_mac(mac)?;
        Ok((cmd, Bytes::copy_from_slice(payload)))
    }
}

fn dh_generate() -> (BigUint, Vec<u8>) {
    let prime = BigUint::from_bytes_be(&DH_PRIME_BYTES);
    let generator = BigUint::from(2u32);
    let mut priv_bytes = [0u8; 95];
    rand::rng().fill_bytes(&mut priv_bytes);
    let private_key = BigUint::from_bytes_le(&priv_bytes);
    let public_key = generator.modpow(&private_key, &prime);
    (private_key, public_key.to_bytes_be())
}

fn verify_server_signature(remote_key: &[u8], signature: &[u8]) -> Result<()> {
    let n = rsa::BigUint::from_bytes_be(&SERVER_RSA_MODULUS);
    let e = rsa::BigUint::from(65537u32);
    let pub_key = RsaPublicKey::new(n, e)
        .map_err(|_| Error::failed_precondition("Invalid Spotify AP server RSA key"))?;
    let hash = Sha1::digest(remote_key);
    pub_key
        .verify(Pkcs1v15Sign::new::<Sha1>(), &hash, signature)
        .map_err(|_| Error::failed_precondition("Spotify AP RSA signature verification failed"))
}

fn derive_ap_keys(shared_secret: &[u8], transcript: &[u8]) -> Result<(Vec<u8>, Vec<u8>, Vec<u8>)> {
    type HmacSha1 = Hmac<Sha1>;
    let mut data = Vec::with_capacity(0x64);
    for i in 1u8..6u8 {
        let mut mac = HmacSha1::new_from_slice(shared_secret)
            .map_err(|_| Error::internal("HMAC key error"))?;
        mac.update(transcript);
        mac.update(&[i]);
        data.extend_from_slice(&mac.finalize().into_bytes());
    }
    let mut challenge_mac =
        HmacSha1::new_from_slice(&data[..0x14]).map_err(|_| Error::internal("HMAC key error"))?;
    challenge_mac.update(transcript);
    Ok((
        challenge_mac.finalize().into_bytes().to_vec(),
        data[0x14..0x34].to_vec(),
        data[0x34..0x54].to_vec(),
    ))
}

async fn ap_handshake(mut stream: TcpStream) -> Result<ShannonTransport> {
    let (private_key, gc) = dh_generate();
    let mut nonce = vec![0u8; 16];
    rand::rng().fill_bytes(&mut nonce);

    let platform = match std::env::consts::ARCH {
        "x86_64" => keyexchange::PLATFORM_LINUX_X86_64,
        "aarch64" | "arm" => keyexchange::PLATFORM_LINUX_ARM,
        _ => keyexchange::PLATFORM_LINUX_X86,
    };

    let hello = keyexchange::ClientHello {
        build_info: Some(keyexchange::BuildInfo {
            product: Some(keyexchange::PRODUCT_CLIENT),
            product_flags: vec![keyexchange::PRODUCT_FLAG_NONE],
            platform: Some(platform),
            version: Some(SPOTIFY_VERSION),
        }),
        cryptosuites_supported: vec![keyexchange::CRYPTO_SUITE_SHANNON],
        login_crypto_hello: Some(keyexchange::LoginCryptoHelloUnion {
            diffie_hellman: Some(keyexchange::LoginCryptoDiffieHellmanHello {
                gc: Some(gc),
                server_keys_known: Some(1),
            }),
        }),
        client_nonce: Some(nonce),
        padding: Some(vec![0x1e]),
    };

    let encoded_hello = hello.encode_to_vec();
    let total_size = (2 + 4 + encoded_hello.len()) as u32;
    let mut transcript = Vec::with_capacity(total_size as usize + 1024);
    transcript.extend_from_slice(&[0x00, 0x04]);
    transcript.extend_from_slice(&total_size.to_be_bytes());
    transcript.extend_from_slice(&encoded_hello);
    stream.write_all(&transcript).await?;
    stream.flush().await?;

    let mut size_buf = [0u8; 4];
    stream.read_exact(&mut size_buf).await?;
    let resp_size = u32::from_be_bytes(size_buf) as usize;
    if !(4..=MAX_AP_HANDSHAKE_PACKET).contains(&resp_size) {
        return Err(Error::failed_precondition(format!(
            "Invalid AP handshake response size: {resp_size}"
        )));
    }
    let mut resp_payload = vec![0u8; resp_size - 4];
    stream.read_exact(&mut resp_payload).await?;
    transcript.extend_from_slice(&size_buf);
    transcript.extend_from_slice(&resp_payload);

    let ap_resp = keyexchange::ApResponseMessage::decode(resp_payload.as_slice())?;
    if let Some(failed) = ap_resp.login_failed {
        return Err(map_ap_login_error(failed.error_code.unwrap_or(0)));
    }
    let dh = ap_resp
        .challenge
        .and_then(|c| c.login_crypto_challenge)
        .and_then(|u| u.diffie_hellman)
        .ok_or_else(|| Error::failed_precondition("AP response missing DH challenge"))?;
    let remote_key = dh.gs.unwrap_or_default();
    let remote_sig = dh.gs_signature.unwrap_or_default();
    verify_server_signature(&remote_key, &remote_sig)?;

    let prime = BigUint::from_bytes_be(&DH_PRIME_BYTES);
    let shared_secret = BigUint::from_bytes_be(&remote_key)
        .modpow(&private_key, &prime)
        .to_bytes_be();
    let (challenge_hmac, send_key, recv_key) = derive_ap_keys(&shared_secret, &transcript)?;

    let client_resp = keyexchange::ClientResponsePlaintext {
        login_crypto_response: Some(keyexchange::LoginCryptoResponseUnion {
            diffie_hellman: Some(keyexchange::LoginCryptoDiffieHellmanResponse {
                hmac: Some(challenge_hmac),
            }),
        }),
        pow_response: Some(keyexchange::EmptyMessage {}),
        crypto_response: Some(keyexchange::EmptyMessage {}),
    };
    let encoded_resp = client_resp.encode_to_vec();
    let resp_len = (4 + encoded_resp.len()) as u32;
    let mut resp_buf = Vec::with_capacity(resp_len as usize);
    resp_buf.extend_from_slice(&resp_len.to_be_bytes());
    resp_buf.extend_from_slice(&encoded_resp);
    stream.write_all(&resp_buf).await?;
    stream.flush().await?;

    Ok(ShannonTransport {
        stream,
        enc: Shannon::new(&send_key),
        dec: Shannon::new(&recv_key),
        enc_nonce: 0,
        dec_nonce: 0,
    })
}

fn map_ap_login_error(code: i32) -> Error {
    match code {
        keyexchange::ERR_PREMIUM_REQUIRED => {
            Error::premium_required("Spotify Premium is required.")
        }
        keyexchange::ERR_BAD_CREDENTIALS | keyexchange::ERR_COULD_NOT_VALIDATE => {
            Error::unauthenticated("Spotify rejected the saved credentials.")
        }
        keyexchange::ERR_TRY_ANOTHER_AP => {
            Error::unavailable("Spotify asked to try another access point.")
        }
        other => Error::permission_denied(format!("Spotify AP login failed (code {other})")),
    }
}

pub struct ApConnection {
    username: String,
    reusable_credentials: Credentials,
    country: Arc<Mutex<String>>,
    attributes: Arc<Mutex<HashMap<String, String>>>,
    tx: mpsc::UnboundedSender<(u8, Vec<u8>)>,
    pending_keys: Arc<Mutex<HashMap<u32, oneshot::Sender<Result<AudioKey>>>>>,
    key_seq: AtomicU32,
    closed: Arc<AtomicBool>,
    closed_rx: watch::Receiver<bool>,
    shutdown_tx: watch::Sender<bool>,
}

impl ApConnection {
    pub async fn connect_and_authenticate(
        endpoints: &ResolvedEndpoints,
        credentials: &Credentials,
        device_id: &str,
    ) -> Result<Arc<Self>> {
        let mut last_err = Error::unavailable("No Spotify access points available");
        let mut candidates: Vec<(String, u16)> = endpoints.accesspoints.iter().cloned().collect();
        if candidates.is_empty() {
            candidates.push(("ap.spotify.com".into(), 443));
        }

        for (host, port) in candidates.into_iter().take(4) {
            match Self::try_connect_ap(&host, port, credentials, device_id).await {
                Ok(conn) => return Ok(conn),
                Err(err) => {
                    let retryable = matches!(
                        err.kind,
                        ErrorKind::Unavailable | ErrorKind::DeadlineExceeded
                    );
                    last_err = err;
                    if !retryable {
                        return Err(last_err);
                    }
                }
            }
        }
        Err(last_err)
    }

    async fn try_connect_ap(
        host: &str,
        port: u16,
        credentials: &Credentials,
        device_id: &str,
    ) -> Result<Arc<Self>> {
        let stream = tokio::time::timeout(AP_CONNECT_TIMEOUT, TcpStream::connect((host, port)))
            .await
            .map_err(|_| Error::deadline_exceeded("Timed out connecting to Spotify AP"))?
            .map_err(|e| Error::unavailable(format!("AP TCP connect failed: {e}")))?;
        let _ = stream.set_nodelay(true);

        let mut transport = tokio::time::timeout(AP_CONNECT_TIMEOUT, ap_handshake(stream))
            .await
            .map_err(|_| Error::deadline_exceeded("Timed out during Spotify AP handshake"))??;

        let cpu_family = match std::env::consts::ARCH {
            "x86_64" => auth::CPU_X86_64,
            "x86" => auth::CPU_X86,
            "aarch64" | "arm" => auth::CPU_ARM,
            _ => auth::CPU_UNKNOWN,
        };
        let login = auth::ClientResponseEncrypted {
            login_credentials: Some(auth::LoginCredentials {
                username: credentials.username.clone(),
                typ: Some(credentials.auth_type),
                auth_data: Some(credentials.auth_data.clone()),
            }),
            system_info: Some(auth::SystemInfo {
                cpu_family: Some(cpu_family),
                os: Some(auth::OS_LINUX),
                system_information_string: Some(format!(
                    "omarchy-spotify-{}",
                    env!("CARGO_PKG_VERSION")
                )),
                device_id: Some(device_id.to_string()),
            }),
            version_string: Some(format!("omarchy-spotify {}", env!("CARGO_PKG_VERSION"))),
        };
        transport
            .send_packet(PACKET_LOGIN, &login.encode_to_vec())
            .await?;

        let (cmd, payload) = tokio::time::timeout(AP_CONNECT_TIMEOUT, transport.recv_packet())
            .await
            .map_err(|_| Error::deadline_exceeded("Timed out waiting for Spotify APWelcome"))??;

        let welcome = match cmd {
            PACKET_AP_WELCOME => auth::ApWelcome::decode(payload.as_ref())?,
            PACKET_AUTH_FAILURE => {
                let fail = keyexchange::ApLoginFailed::decode(payload.as_ref())?;
                return Err(map_ap_login_error(fail.error_code.unwrap_or(0)));
            }
            other => {
                return Err(Error::failed_precondition(format!(
                    "Unexpected AP auth response packet 0x{other:02x}"
                )));
            }
        };

        let canonical_username = welcome.canonical_username.unwrap_or_default();
        let reusable_type = welcome
            .reusable_auth_credentials_type
            .unwrap_or(auth::AUTH_STORED_SPOTIFY_CREDENTIALS);
        let reusable_data = welcome.reusable_auth_credentials.unwrap_or_default();
        if canonical_username.is_empty() || reusable_data.is_empty() {
            return Err(Error::failed_precondition(
                "Spotify APWelcome omitted reusable credentials",
            ));
        }

        let reusable_credentials = Credentials {
            username: Some(canonical_username.clone()),
            auth_type: reusable_type,
            auth_data: reusable_data,
        };

        let country = Arc::new(Mutex::new(String::new()));
        let attributes = Arc::new(Mutex::new(HashMap::new()));
        let pending_keys: Arc<Mutex<HashMap<u32, oneshot::Sender<Result<AudioKey>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let (tx, mut rx) = mpsc::unbounded_channel::<(u8, Vec<u8>)>();
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let (info_tx, mut info_rx) = watch::channel(false);

        let (mut reader, mut writer) = transport.into_split();
        let (close_tx, mut close_rx_writer) = watch::channel(false);
        let mut close_rx_reader = close_tx.subscribe();
        let closed_rx = close_tx.subscribe();
        let mut shutdown_rx_writer = shutdown_rx.clone();

        let bg_country = Arc::clone(&country);
        let bg_attrs = Arc::clone(&attributes);
        let bg_keys = Arc::clone(&pending_keys);
        let bg_closed_r = Arc::clone(&closed);
        let bg_closed_w = Arc::clone(&closed);
        let bg_tx = tx.clone();
        let close_tx_r = close_tx.clone();
        let close_tx_w = close_tx;

        // Dedicated AP writer task: owns `enc` + write half so outgoing packets
        // can NEVER cancel an in-flight read frame or desync Shannon nonces.
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    res = shutdown_rx_writer.changed() => {
                        if res.is_err() || *shutdown_rx_writer.borrow() {
                            break;
                        }
                    }
                    res = close_rx_writer.changed() => {
                        if res.is_err() || *close_rx_writer.borrow() {
                            break;
                        }
                    }
                    outgoing = rx.recv() => {
                        let Some((cmd, payload)) = outgoing else { break };
                        if let Err(err) = writer.send_packet(cmd, &payload).await {
                            log::info!("Spotify AP send closed: {err}");
                            break;
                        }
                    }
                }
            }
            bg_closed_w.store(true, Ordering::SeqCst);
            let _ = close_tx_w.send(true);
        });

        // Dedicated AP reader task: owns `dec` + read half and runs Spotify's
        // exact keepalive cadence (Server Ping -> wait 60s -> Client Pong ->
        // Server PongAck -> wait 60s -> Server Ping) matching official clients
        // and librespot so both ends see traffic every 60s without silent-socket
        // resets, while still detecting genuine drops / sleep within 20-80s.
        tokio::spawn(async move {
            #[derive(Clone, Copy, Debug, PartialEq, Eq)]
            enum KeepAliveState {
                ExpectingPing,
                PendingPong,
                ExpectingPongAck,
            }

            const INITIAL_PING_TIMEOUT: Duration = Duration::from_secs(20);
            const PING_TIMEOUT: Duration = Duration::from_secs(80);
            const PONG_DELAY: Duration = Duration::from_secs(60);
            const PONG_ACK_TIMEOUT: Duration = Duration::from_secs(20);

            let mut ka_state = KeepAliveState::ExpectingPing;
            let ka_sleep = tokio::time::sleep(INITIAL_PING_TIMEOUT);
            tokio::pin!(ka_sleep);

            loop {
                tokio::select! {
                    res = shutdown_rx.changed() => {
                        if res.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    res = close_rx_reader.changed() => {
                        if res.is_err() || *close_rx_reader.borrow() {
                            break;
                        }
                    }
                    () = &mut ka_sleep => {
                        match ka_state {
                            KeepAliveState::PendingPong => {
                                let _ = bg_tx.send((PACKET_PONG, vec![0, 0, 0, 0]));
                                ka_state = KeepAliveState::ExpectingPongAck;
                                ka_sleep.as_mut().reset(tokio::time::Instant::now() + PONG_ACK_TIMEOUT);
                            }
                            KeepAliveState::ExpectingPing | KeepAliveState::ExpectingPongAck => {
                                log::warn!("Spotify AP keepalive timed out ({ka_state:?})");
                                break;
                            }
                        }
                    }
                    pkt = reader.recv_packet() => {
                        match pkt {
                            Ok((PACKET_PING, _)) => {
                                ka_state = KeepAliveState::PendingPong;
                                ka_sleep.as_mut().reset(tokio::time::Instant::now() + PONG_DELAY);
                            }
                            Ok((PACKET_PONG_ACK, _)) => {
                                ka_state = KeepAliveState::ExpectingPing;
                                ka_sleep.as_mut().reset(tokio::time::Instant::now() + PING_TIMEOUT);
                            }
                            Ok((PACKET_COUNTRY_CODE, data)) => {
                                if let Ok(cc) = std::str::from_utf8(&data) {
                                    *bg_country.lock().unwrap_or_else(|e| e.into_inner()) =
                                        cc.trim().to_string();
                                }
                            }
                            Ok((PACKET_PRODUCT_INFO, data)) => {
                                if let Ok(xml) = std::str::from_utf8(&data) {
                                    let parsed = parse_product_info_xml(xml);
                                    *bg_attrs.lock().unwrap_or_else(|e| e.into_inner()) = parsed;
                                    let _ = info_tx.send(true);
                                }
                            }
                            Ok((PACKET_AES_KEY, data)) => {
                                dispatch_audio_key(&bg_keys, PACKET_AES_KEY, &data);
                            }
                            Ok((PACKET_AES_KEY_ERROR, data)) => {
                                dispatch_audio_key(&bg_keys, PACKET_AES_KEY_ERROR, &data);
                            }
                            Ok(_) => {}
                            Err(err) => {
                                log::info!("Spotify AP recv closed: {err}");
                                break;
                            }
                        }
                    }
                }
            }
            bg_closed_r.store(true, Ordering::SeqCst);
            let _ = close_tx_r.send(true);
            let mut pending = bg_keys.lock().unwrap_or_else(|e| e.into_inner());
            for (_, waiter) in pending.drain() {
                let _ = waiter.send(Err(Error::unavailable("Spotify AP connection closed")));
            }
        });

        let conn = Arc::new(Self {
            username: canonical_username,
            reusable_credentials,
            country,
            attributes,
            tx,
            pending_keys,
            key_seq: AtomicU32::new(1),
            closed,
            closed_rx,
            shutdown_tx,
        });

        // Wait cleanly for ProductInfo to verify Premium entitlement in-process
        // (never calling process::exit on non-Premium accounts!).
        let _ = tokio::time::timeout(PRODUCT_INFO_TIMEOUT, async {
            while !*info_rx.borrow() {
                if info_rx.changed().await.is_err() {
                    break;
                }
            }
        })
        .await;

        Ok(conn)
    }

    pub fn username(&self) -> &str {
        &self.username
    }

    pub fn reusable_credentials(&self) -> &Credentials {
        &self.reusable_credentials
    }

    pub fn country(&self) -> String {
        self.country
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn user_attribute(&self, key: &str) -> Option<String> {
        self.attributes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned()
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub fn closed_receiver(&self) -> watch::Receiver<bool> {
        self.closed_rx.clone()
    }

    pub fn shutdown(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let _ = self.shutdown_tx.send(true);
    }
}

impl Drop for ApConnection {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl ApConnection {
    pub async fn request_audio_key(
        &self,
        track_id: SpotifyId,
        file_id: FileId,
    ) -> Result<AudioKey> {
        if self.is_closed() {
            return Err(Error::unavailable("Spotify AP connection is closed"));
        }
        let seq = self.key_seq.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending_keys
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(seq, tx);

        let mut payload = Vec::with_capacity(20 + 16 + 4 + 2);
        payload.extend_from_slice(&file_id.0);
        payload.extend_from_slice(&track_id.to_raw());
        payload.extend_from_slice(&seq.to_be_bytes());
        payload.extend_from_slice(&0u16.to_be_bytes());

        if self.tx.send((PACKET_REQUEST_KEY, payload)).is_err() {
            self.pending_keys
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&seq);
            return Err(Error::unavailable("Spotify AP send channel closed"));
        }

        match tokio::time::timeout(AUDIO_KEY_TIMEOUT, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(Error::unavailable("Audio key channel dropped")),
            Err(_) => {
                self.pending_keys
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&seq);
                Err(Error::audio_key_unavailable(
                    "Timed out waiting for Spotify audio key",
                ))
            }
        }
    }
}

fn dispatch_audio_key(
    pending: &Mutex<HashMap<u32, oneshot::Sender<Result<AudioKey>>>>,
    cmd: u8,
    data: &[u8],
) {
    if data.len() < 4 {
        return;
    }
    let seq = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
    let Some(waiter) = pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&seq)
    else {
        return;
    };
    match cmd {
        PACKET_AES_KEY if data.len() >= 20 => {
            let mut key = [0u8; 16];
            key.copy_from_slice(&data[4..20]);
            let _ = waiter.send(Ok(AudioKey(key)));
        }
        PACKET_AES_KEY_ERROR => {
            let code = if data.len() >= 6 {
                format!("{:02x} {:02x}", data[4], data[5])
            } else {
                "unknown".into()
            };
            let _ = waiter.send(Err(Error::audio_key_unavailable(format!(
                "Spotify refused audio key ({code})"
            ))));
        }
        _ => {
            let _ = waiter.send(Err(Error::audio_key_unavailable(
                "Malformed Spotify audio key response",
            )));
        }
    }
}

/// Minimal flat XML tag extractor for Spotify's `ProductInfo` payload
/// (`<products><product><type>premium</type>...</product></products>`).
pub fn parse_product_info_xml(xml: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut rest = xml;
    while let Some(open_start) = rest.find('<') {
        let after_lt = &rest[open_start + 1..];
        let Some(open_end) = after_lt.find('>') else {
            break;
        };
        let tag_raw = after_lt[..open_end].trim();
        rest = &after_lt[open_end + 1..];
        if tag_raw.is_empty()
            || tag_raw.starts_with('/')
            || tag_raw.starts_with('?')
            || tag_raw.starts_with('!')
            || tag_raw.ends_with('/')
        {
            continue;
        }
        let tag_name = tag_raw.split_whitespace().next().unwrap_or("");
        if tag_name.is_empty() {
            continue;
        }
        let close_marker = format!("</{tag_name}>");
        if let Some(close_pos) = rest.find(&close_marker) {
            let value = &rest[..close_pos];
            if !value.contains('<') {
                let decoded = value
                    .trim()
                    .replace("&amp;", "&")
                    .replace("&lt;", "<")
                    .replace("&gt;", ">")
                    .replace("&quot;", "\"")
                    .replace("&apos;", "'");
                if !decoded.is_empty() {
                    map.insert(tag_name.to_string(), decoded);
                }
            }
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn product_info_xml_parses_account_type_and_attributes() {
        let xml = r#"<?xml version="1.0"?><products><product><type>premium</type><head-files-url>https://heads-fa.spotify.com/head/{file_id}</head-files-url><catalogue>premium</catalogue></product></products>"#;
        let attrs = parse_product_info_xml(xml);
        assert_eq!(attrs.get("type").map(String::as_str), Some("premium"));
        assert_eq!(attrs.get("catalogue").map(String::as_str), Some("premium"));
        assert_eq!(
            attrs.get("head-files-url").map(String::as_str),
            Some("https://heads-fa.spotify.com/head/{file_id}")
        );
    }
}
