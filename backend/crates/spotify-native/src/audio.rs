//! Self-contained native Spotify audio player and single-session Connect
//! receiver:
//! - Shares the daemon's single `NativeSession` (one AP connection, one dealer)
//! - Progressive ranged CDN download with 1 GiB bounded encrypted disk cache
//! - Streaming AES-128-CTR decryption + Spotify 0xa7 Ogg Vorbis header skip
//! - `symphonia` Ogg Vorbis / MP3 decoding on a dedicated thread that exits on
//!   stop, freeing 100% of decoder and audio buffers
//! - 20ms smooth endpoint-continuous fade ramps and cubic perceptual softvol
//! - Direct `libpulse-simple` output (native on PipeWire via pipewire-pulse)

use crate::ap::{KEYMASTER_CLIENT_ID, SPOTIFY_SPIRC_VERSION};
use crate::dealer::{DealerClient, IncomingCommand};
use crate::error::{Error, ErrorKind, Result};
use crate::id::{FileId, SpotifyId, SpotifyUri};
use crate::proto::{connect, metadata, storage, transfer};
use crate::session::NativeSession;
use aes::cipher::{KeyIvInit, StreamCipher, StreamCipherSeek};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use chrono::Utc;
use libpulse_binding::def::BufferAttr as PaBufferAttr;
use libpulse_binding::sample::{Format as PaFormat, Spec as PaSpec};
use libpulse_binding::stream::Direction as PaDirection;
use libpulse_simple_binding::Simple as PaSimple;
use prost::Message;
use rand::seq::SliceRandom;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, SeekMode, SeekTo};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;
use tokio::sync::{mpsc, oneshot, watch};

type Aes128Ctr = ctr::Ctr128BE<aes::Aes128>;

const AUDIO_AESIV: [u8; 16] = [
    0x72, 0xe0, 0x67, 0xfb, 0xdd, 0xcb, 0xcf, 0x77, 0xeb, 0xe8, 0xbc, 0x64, 0x3f, 0x63, 0x0d, 0x93,
];
const SPOTIFY_OGG_HEADER_END: u64 = 0xa7;
const DEMAND_RANGE_BYTES: u64 = 128 * 1024;
const MAX_AUDIO_CACHE_BYTES: u64 = 1_073_741_824; // 1 GiB
const MAX_AUDIO_FILE_BYTES: u64 = 256 * 1024 * 1024; // 256 MiB safety cap
const MAX_CDN_RESUME_ATTEMPTS: usize = 6;
const MAX_UNPLAYABLE_SKIPS: usize = 5;
const MAX_CONTEXT_PAGES: usize = 50;
const MAX_CONTEXT_TRACKS: usize = 5000;
const RAMP_DURATION_MS: u32 = 20;
const VOLUME_RAMP_MS: u32 = 10;
const PA_BUFFER_TARGET_MS: u32 = 80;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeRepeat {
    Off,
    Context,
    Track,
}

#[derive(Clone, Debug)]
pub struct LoadedMediaMeta {
    pub uri: String,
    pub id: String,
    pub is_episode: bool,
    pub name: String,
    pub subtitle: String,
    pub artists: Vec<(String, String, String)>, // (id, uri, name)
    pub album: Option<(String, String, String)>, // (id, uri, name)
    pub duration_ms: u32,
    pub artwork_url: String,
    pub explicit: bool,
    pub file_id: FileId,
    pub track_id: SpotifyId,
    pub is_ogg: bool,
}

#[derive(Clone, Debug)]
pub enum NativePlayerEvent {
    Loading {
        meta: Box<LoadedMediaMeta>,
        position_ms: u32,
    },
    Playing {
        meta: Box<LoadedMediaMeta>,
        position_ms: u32,
    },
    Paused {
        meta: Box<LoadedMediaMeta>,
        position_ms: u32,
    },
    PositionChanged {
        position_ms: u32,
    },
    Stopped,
    EndOfTrack {
        uri: String,
    },
    VolumeChanged {
        volume: u16,
    },
    ShuffleChanged {
        shuffle: bool,
    },
    RepeatChanged {
        repeat: NativeRepeat,
    },
    AudioKeyUnavailable {
        message: String,
    },
    Error {
        message: String,
    },
    Disconnected {
        reason: String,
    },
}

#[derive(Debug)]
pub enum NativePlayerCommand {
    Activate,
    Play,
    Pause,
    Toggle,
    Stop,
    Next,
    Previous,
    Seek {
        position_ms: u32,
    },
    SetVolume {
        volume: u16,
    },
    SetShuffle {
        enabled: bool,
    },
    SetRepeat {
        mode: NativeRepeat,
    },
    Load {
        context_uri: Option<String>,
        uris: Vec<String>,
        offset_uri: Option<String>,
        offset_index: Option<u32>,
        position_ms: u32,
        play: bool,
    },
    AddToQueue {
        uri: String,
    },
    MoveQueueEntry {
        expected: Vec<String>,
        from: usize,
        to: usize,
        reply: oneshot::Sender<bool>,
    },
    Shutdown,
}

#[derive(Clone, Debug)]
pub struct NativePlayerConfig {
    pub device_name: String,
    pub bitrate_kbps: u16,
    pub cache_dir: PathBuf,
    pub initial_volume: u16,
}

// ---------------------------------------------------------------------------
// Sparse progressive encrypted CDN reader + AES-128-CTR decrypting MediaSource
// ---------------------------------------------------------------------------

/// Sorted, merged half-open byte intervals `[start, end)` already written to disk.
#[derive(Default, Debug)]
struct RangeMap {
    ranges: Vec<(u64, u64)>,
}

impl RangeMap {
    fn insert(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        let mut s = start;
        let mut e = end;
        let mut out = Vec::with_capacity(self.ranges.len() + 1);
        let mut inserted = false;
        for &(rs, re) in &self.ranges {
            if re < s {
                out.push((rs, re));
            } else if e < rs {
                if !inserted {
                    out.push((s, e));
                    inserted = true;
                }
                out.push((rs, re));
            } else {
                s = s.min(rs);
                e = e.max(re);
            }
        }
        if !inserted {
            out.push((s, e));
        }
        self.ranges = out;
    }

    /// Number of contiguous bytes available starting at `pos`.
    fn available_from(&self, pos: u64) -> u64 {
        for &(rs, re) in &self.ranges {
            if pos >= rs && pos < re {
                return re - pos;
            }
            if rs > pos {
                break;
            }
        }
        0
    }

    fn max_end(&self) -> u64 {
        self.ranges.last().map(|&(_, re)| re).unwrap_or(0)
    }

    fn is_complete(&self, total: u64) -> bool {
        total > 0
            && self
                .ranges
                .first()
                .is_some_and(|&(s, e)| s == 0 && e >= total)
    }
}

struct DownloadProgress {
    ranges: RangeMap,
    total_len: Option<u64>,
    finished: bool,
    cancelled: bool,
    error: Option<String>,
}

struct ProgressiveFile {
    file: File,
    final_path: PathBuf,
    from_cache: bool,
    demand_tx: Option<mpsc::UnboundedSender<u64>>,
    state: Arc<(Mutex<DownloadProgress>, Condvar)>,
}

impl ProgressiveFile {
    fn open_cached(path: PathBuf) -> io::Result<Self> {
        let file = File::open(&path)?;
        let len = file.metadata()?.len();
        if len == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "empty cached audio file",
            ));
        }
        let mut ranges = RangeMap::default();
        ranges.insert(0, len);
        Ok(Self {
            file,
            final_path: path,
            from_cache: true,
            demand_tx: None,
            state: Arc::new((
                Mutex::new(DownloadProgress {
                    ranges,
                    total_len: Some(len),
                    finished: true,
                    cancelled: false,
                    error: None,
                }),
                Condvar::new(),
            )),
        })
    }

    fn open_reader(&self) -> io::Result<File> {
        self.file.try_clone()
    }

    fn remove_corrupt_cache(&self) {
        if self.from_cache {
            let _ = fs::remove_file(&self.final_path);
        }
    }

    fn cancel(&self) {
        let (lock, cv) = &*self.state;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.cancelled = true;
        cv.notify_all();
    }
}

struct SpotifyAudioSource {
    file: File,
    progress: Arc<(Mutex<DownloadProgress>, Condvar)>,
    demand_tx: Option<mpsc::UnboundedSender<u64>>,
    cipher: Aes128Ctr,
    header_skip: u64,
    pos: u64,
}

impl SpotifyAudioSource {
    fn new(pf: &ProgressiveFile, key: [u8; 16], is_ogg: bool) -> io::Result<Self> {
        // Wait for at least 512 bytes at offset 0 (or EOF) so we can detect
        // Spotify's 0xa7 Ogg header.
        let avail = wait_for_range(&pf.state, pf.demand_tx.as_ref(), 0, 512)?;
        let file = pf.open_reader()?;
        let mut probe_buf = [0u8; 256];
        let to_probe = (probe_buf.len() as u64).min(avail) as usize;
        let n = read_at_exact_up_to(&file, 0, &mut probe_buf[..to_probe])?;
        let mut dec = Aes128Ctr::new_from_slices(&key, &AUDIO_AESIV)
            .map_err(|_| io::Error::other("AES-128-CTR init failed"))?;
        dec.apply_keystream(&mut probe_buf[..n]);

        let header_skip = if is_ogg
            && n >= (SPOTIFY_OGG_HEADER_END as usize + 4)
            && &probe_buf[SPOTIFY_OGG_HEADER_END as usize..SPOTIFY_OGG_HEADER_END as usize + 4]
                == b"OggS"
        {
            SPOTIFY_OGG_HEADER_END
        } else {
            0
        };

        let mut cipher = Aes128Ctr::new_from_slices(&key, &AUDIO_AESIV)
            .map_err(|_| io::Error::other("AES-128-CTR init failed"))?;
        cipher.seek(header_skip);

        Ok(Self {
            file,
            progress: Arc::clone(&pf.state),
            demand_tx: pf.demand_tx.clone(),
            cipher,
            header_skip,
            pos: 0,
        })
    }
}

#[cfg(unix)]
fn read_at_exact_up_to(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    file.read_at(buf, offset)
}

#[cfg(not(unix))]
fn read_at_exact_up_to(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    let mut cloned = file.try_clone()?;
    cloned.seek(SeekFrom::Start(offset))?;
    cloned.read(buf)
}

#[cfg(unix)]
fn write_all_at(file: &File, mut offset: u64, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        let n = file.write_at(data, offset)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "failed to write audio cache bytes",
            ));
        }
        offset += n as u64;
        data = &data[n..];
    }
    Ok(())
}

#[cfg(not(unix))]
fn write_all_at(file: &File, offset: u64, data: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut cloned = file.try_clone()?;
    cloned.seek(SeekFrom::Start(offset))?;
    cloned.write_all(data)
}

/// Waits until at least `min_bytes` (or until EOF) are available starting at
/// `offset`. Already-downloaded bytes are always served even if a later CDN
/// error occurred (M7). If the requested offset is not yet present, notifies
/// `demand_tx` so an out-of-order Range request fetches it immediately (H6).
fn wait_for_range(
    state: &Arc<(Mutex<DownloadProgress>, Condvar)>,
    demand_tx: Option<&mpsc::UnboundedSender<u64>>,
    offset: u64,
    min_bytes: u64,
) -> io::Result<u64> {
    let (lock, cv) = &**state;
    let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut demanded = false;
    loop {
        if st.cancelled {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "audio stream cancelled",
            ));
        }
        let avail = st.ranges.available_from(offset);
        if avail >= min_bytes {
            return Ok(avail);
        }
        if let Some(total) = st.total_len {
            if offset >= total {
                return Ok(0);
            }
            if avail > 0 && offset + avail >= total {
                return Ok(avail);
            }
        }
        if st.finished {
            if avail > 0 {
                return Ok(avail);
            }
            if let Some(ref err) = st.error {
                return Err(io::Error::other(err.clone()));
            }
            return Ok(0);
        }
        // Serve any buffered bytes if a CDN error already happened before failing.
        if let Some(ref err) = st.error {
            if avail > 0 {
                return Ok(avail);
            }
            return Err(io::Error::other(err.clone()));
        }
        if !demanded {
            demanded = true;
            if let Some(tx) = demand_tx {
                let _ = tx.send(offset);
            }
        }
        st = cv.wait(st).unwrap_or_else(|e| e.into_inner());
    }
}

impl Read for SpotifyAudioSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let abs_pos = self.pos + self.header_skip;
        let avail = wait_for_range(&self.progress, self.demand_tx.as_ref(), abs_pos, 1)?;
        if avail == 0 {
            return Ok(0);
        }
        let to_read = (buf.len() as u64).min(avail) as usize;
        let n = read_at_exact_up_to(&self.file, abs_pos, &mut buf[..to_read])?;
        if n > 0 {
            self.cipher.seek(abs_pos);
            self.cipher.apply_keystream(&mut buf[..n]);
            self.pos += n as u64;
        }
        Ok(n)
    }
}

impl Seek for SpotifyAudioSource {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let next: i64 = match pos {
            SeekFrom::Start(off) => off as i64,
            SeekFrom::Current(delta) => (self.pos as i64).saturating_add(delta),
            SeekFrom::End(delta) => {
                let len = self.byte_len().ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "cannot seek from end when audio stream length is unknown",
                    )
                })?;
                (len as i64).saturating_add(delta)
            }
        };
        if next < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot seek before start of audio stream",
            ));
        }
        self.pos = next as u64;
        self.cipher.seek(self.pos + self.header_skip);
        Ok(self.pos)
    }
}

impl MediaSource for SpotifyAudioSource {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        let (lock, _) = &*self.progress;
        let st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.total_len
            .or(if st.finished {
                Some(st.ranges.max_end())
            } else {
                None
            })
            .map(|t| t.saturating_sub(self.header_skip))
    }
}

fn ensure_private_cache_dir(cache_dir: &Path) {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    let _ = builder.create(cache_dir);
}

fn sweep_stale_part_files(cache_dir: &Path) {
    let Ok(entries) = fs::read_dir(cache_dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("part") {
            continue;
        }
        let is_old = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| now.duration_since(t).ok())
            .is_none_or(|age| age > Duration::from_secs(5));
        if is_old {
            let _ = fs::remove_file(&path);
        }
    }
}

fn build_cdn_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(format!(
            "Spotify/{} Linux/0 (omarchy-spotify/{})",
            crate::ap::SPOTIFY_VERSION,
            env!("CARGO_PKG_VERSION")
        ))
        .build()
        .expect("CDN reqwest client")
}

/// Formats a reqwest error without exposing signed CDN query strings (`__token__`).
fn sanitize_cdn_error(context: &str, err: &reqwest::Error) -> String {
    if err.is_timeout() {
        format!("{context}: timed out")
    } else if err.is_connect() {
        format!("{context}: connection failed")
    } else if let Some(status) = err.status() {
        format!("{context}: HTTP {}", status.as_u16())
    } else {
        format!("{context}: network I/O error")
    }
}

fn content_range_start(resp: &reqwest::Response) -> Option<u64> {
    let val = resp
        .headers()
        .get(http::header::CONTENT_RANGE)?
        .to_str()
        .ok()?;
    let rest = val.strip_prefix("bytes ")?;
    let (start_str, _) = rest.split_once('-')?;
    start_str.trim().parse::<u64>().ok()
}

fn cache_file_path(cache_dir: &Path, file_id: FileId) -> PathBuf {
    cache_dir.join(format!("{}.enc", file_id.to_base16()))
}

fn prune_audio_cache(cache_dir: &Path) {
    let Ok(entries) = fs::read_dir(cache_dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
    let mut total: u64 = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("enc") {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            let len = meta.len();
            let modified = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            total = total.saturating_add(len);
            files.push((path, len, modified));
        }
    }
    if total <= MAX_AUDIO_CACHE_BYTES {
        return;
    }
    files.sort_by_key(|(_, _, m)| *m);
    for (path, len, _) in files {
        if total <= (MAX_AUDIO_CACHE_BYTES * 8) / 10 {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

async fn start_progressive_download(
    session: Arc<NativeSession>,
    cdn_http: reqwest::Client,
    cache_dir: PathBuf,
    file_id: FileId,
) -> Result<Arc<ProgressiveFile>> {
    ensure_private_cache_dir(&cache_dir);
    let final_path = cache_file_path(&cache_dir, file_id);
    if final_path.exists()
        && let Ok(pf) = ProgressiveFile::open_cached(final_path.clone())
    {
        return Ok(Arc::new(pf));
    }

    let resolved = session.spclient().get_audio_storage(file_id).await?;
    if resolved.result == storage::RESULT_RESTRICTED {
        return Err(Error::audio_key_unavailable(
            "Spotify restricted streaming for this audio file",
        ));
    }
    let cdn_urls: Vec<String> = resolved
        .cdnurl
        .into_iter()
        .filter(|u| u.starts_with("https://"))
        .collect();
    if cdn_urls.is_empty() {
        return Err(Error::unavailable(
            "Spotify returned no HTTPS CDN URL for track",
        ));
    }

    let tmp_path = cache_dir.join(format!(
        ".tmp-{}-{}.part",
        file_id.to_base16(),
        rand::random::<u32>()
    ));
    let mut open_opts = OpenOptions::new();
    open_opts.create(true).read(true).write(true).truncate(true);
    #[cfg(unix)]
    open_opts.mode(0o600);
    let shared_file = open_opts.open(&tmp_path)?;
    let seq_writer = shared_file.try_clone()?;
    let demand_writer = shared_file.try_clone()?;

    let state = Arc::new((
        Mutex::new(DownloadProgress {
            ranges: RangeMap::default(),
            total_len: None,
            finished: false,
            cancelled: false,
            error: None,
        }),
        Condvar::new(),
    ));
    let (demand_tx, mut demand_rx) = mpsc::unbounded_channel::<u64>();
    let pf = Arc::new(ProgressiveFile {
        file: shared_file,
        final_path: final_path.clone(),
        from_cache: false,
        demand_tx: Some(demand_tx),
        state: Arc::clone(&state),
    });

    // Priority out-of-order Range fetcher: serves Symphonia's Ogg tail probe
    // and forward seeks immediately (~40ms) without waiting for the full sequential
    // download to reach that offset (H6).
    let demand_state = Arc::clone(&state);
    let demand_http = cdn_http.clone();
    let demand_urls = cdn_urls.clone();
    tokio::spawn(async move {
        while let Some(req_offset) = demand_rx.recv().await {
            let (total_len, already_has, cancelled) = {
                let st = demand_state.0.lock().unwrap_or_else(|e| e.into_inner());
                (
                    st.total_len,
                    st.ranges.available_from(req_offset) > 0,
                    st.cancelled || st.finished,
                )
            };
            if cancelled || already_has {
                continue;
            }
            // Only do an out-of-order range fetch if sequential download hasn't
            // caught up yet (offset > 0). Offset 0 is already being streamed by the
            // primary task.
            if req_offset == 0 {
                continue;
            }
            let end = match total_len {
                Some(total) if req_offset >= total => continue,
                Some(total) => (req_offset + DEMAND_RANGE_BYTES - 1).min(total - 1),
                None => req_offset + DEMAND_RANGE_BYTES - 1,
            };
            let expected_max = (end - req_offset + 1) as usize;
            let range_hdr = format!("bytes={req_offset}-{end}");
            for url in &demand_urls {
                let Ok(resp) = demand_http
                    .get(url)
                    .header(http::header::RANGE, &range_hdr)
                    .send()
                    .await
                else {
                    continue;
                };
                // Strictly require 206 Partial Content starting at req_offset so a
                // 200 full-file response can never corrupt the sparse cache file (R3).
                if resp.status().as_u16() != 206 || content_range_start(&resp) != Some(req_offset) {
                    continue;
                }
                let Ok(bytes) = resp.bytes().await else {
                    continue;
                };
                if bytes.is_empty() {
                    continue;
                }
                let slice = &bytes[..bytes.len().min(expected_max)];
                if req_offset.saturating_add(slice.len() as u64) > MAX_AUDIO_FILE_BYTES {
                    break;
                }
                if write_all_at(&demand_writer, req_offset, slice).is_ok() {
                    let mut st = demand_state.0.lock().unwrap_or_else(|e| e.into_inner());
                    st.ranges
                        .insert(req_offset, req_offset + slice.len() as u64);
                    demand_state.1.notify_all();
                }
                break;
            }
        }
    });

    // Primary sequential full-speed streaming task with CDN URL rotation,
    // idle read timeout, and Range resume on transient interruption (M6).
    tokio::spawn(async move {
        let mut offset: u64 = 0;
        let mut total_len: Option<u64> = None;
        let mut failed: Option<String> = None;
        let mut consecutive_errors: usize = 0;
        let mut url_idx: usize = 0;

        'download: loop {
            {
                let st = state.0.lock().unwrap_or_else(|e| e.into_inner());
                if st.cancelled {
                    break;
                }
                if let Some(total) = total_len
                    && st.ranges.is_complete(total)
                {
                    break;
                }
            }
            if let Some(total) = total_len
                && offset >= total
            {
                break;
            }

            let cdn_url = &cdn_urls[url_idx % cdn_urls.len()];
            let mut req = cdn_http.get(cdn_url);
            if offset > 0 {
                req = req.header(http::header::RANGE, format!("bytes={offset}-"));
            }
            let mut resp = match req.send().await {
                Ok(r) => r,
                Err(e) => {
                    consecutive_errors += 1;
                    url_idx = url_idx.wrapping_add(1);
                    if consecutive_errors <= MAX_CDN_RESUME_ATTEMPTS {
                        tokio::time::sleep(Duration::from_millis(200 * consecutive_errors as u64))
                            .await;
                        continue;
                    }
                    failed = Some(sanitize_cdn_error("CDN fetch failed", &e));
                    break;
                }
            };
            let status = resp.status();
            if !(status.is_success() || status.as_u16() == 206) {
                consecutive_errors += 1;
                url_idx = url_idx.wrapping_add(1);
                if consecutive_errors <= MAX_CDN_RESUME_ATTEMPTS {
                    continue;
                }
                failed = Some(format!("CDN returned HTTP {}", status.as_u16()));
                break;
            }
            if offset > 0 && (status.as_u16() != 206 || content_range_start(&resp) != Some(offset))
            {
                consecutive_errors += 1;
                url_idx = url_idx.wrapping_add(1);
                if consecutive_errors <= MAX_CDN_RESUME_ATTEMPTS {
                    continue;
                }
                failed = Some("CDN did not honor Range resume request".into());
                break;
            }
            if total_len.is_none() {
                if let Some(cr) = resp
                    .headers()
                    .get(http::header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.rsplit('/').next())
                    .and_then(|n| n.parse::<u64>().ok())
                {
                    if cr > MAX_AUDIO_FILE_BYTES {
                        failed = Some("Audio file exceeds safety size limit".into());
                        break;
                    }
                    total_len = Some(cr);
                } else if status.as_u16() == 200
                    && let Some(cl) = resp.content_length()
                {
                    if cl > MAX_AUDIO_FILE_BYTES {
                        failed = Some("Audio file exceeds safety size limit".into());
                        break;
                    }
                    total_len = Some(cl);
                }
                if let Some(total) = total_len {
                    let mut st = state.0.lock().unwrap_or_else(|e| e.into_inner());
                    st.total_len = Some(total);
                    state.1.notify_all();
                }
            }

            let mut got_any = false;
            loop {
                {
                    let st = state.0.lock().unwrap_or_else(|e| e.into_inner());
                    if st.cancelled {
                        break 'download;
                    }
                }
                match resp.chunk().await {
                    Ok(Some(chunk)) => {
                        if chunk.is_empty() {
                            continue;
                        }
                        if offset.saturating_add(chunk.len() as u64) > MAX_AUDIO_FILE_BYTES {
                            failed = Some("Audio stream exceeded safety size limit".into());
                            break 'download;
                        }
                        if let Err(e) = write_all_at(&seq_writer, offset, &chunk) {
                            failed = Some(format!("Audio cache write failed: {e}"));
                            break 'download;
                        }
                        got_any = true;
                        consecutive_errors = 0;
                        let next_offset = offset + chunk.len() as u64;
                        let mut st = state.0.lock().unwrap_or_else(|e| e.into_inner());
                        st.ranges.insert(offset, next_offset);
                        st.total_len = total_len;
                        offset = next_offset;
                        state.1.notify_all();
                    }
                    Ok(None) => break,
                    Err(e) => {
                        consecutive_errors += 1;
                        url_idx = url_idx.wrapping_add(1);
                        if consecutive_errors <= MAX_CDN_RESUME_ATTEMPTS {
                            continue 'download;
                        }
                        failed = Some(sanitize_cdn_error("CDN read error", &e));
                        break 'download;
                    }
                }
            }

            match total_len {
                Some(total) if offset < total => {
                    if !got_any {
                        consecutive_errors += 1;
                    }
                    url_idx = url_idx.wrapping_add(1);
                    if consecutive_errors <= MAX_CDN_RESUME_ATTEMPTS {
                        continue;
                    }
                    failed = Some("CDN stream truncated before end of track".into());
                    break;
                }
                None => {
                    let mut st = state.0.lock().unwrap_or_else(|e| e.into_inner());
                    st.total_len = Some(offset);
                    break;
                }
                Some(_) => break,
            }
        }

        let complete_ok = {
            let mut st = state.0.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(err) = failed {
                st.error = Some(err);
            }
            st.finished = true;
            state.1.notify_all();
            !st.cancelled
                && st.error.is_none()
                && st
                    .total_len
                    .is_some_and(|t| t > 0 && st.ranges.is_complete(t))
        };
        drop(seq_writer);
        if complete_ok {
            if fs::rename(&tmp_path, &final_path).is_ok() {
                prune_audio_cache(&cache_dir);
            } else {
                let _ = fs::remove_file(&tmp_path);
            }
        } else {
            let _ = fs::remove_file(&tmp_path);
        }
    });

    Ok(pf)
}

// ---------------------------------------------------------------------------
// Dedicated decoding + PulseAudio/PipeWire playback thread (zero leak on stop)
// ---------------------------------------------------------------------------

struct PlaybackControl {
    paused: AtomicBool,
    stop: AtomicBool,
    seek_request_ms: AtomicU32, // u32::MAX = no pending seek
    volume: AtomicU16,
    position_ms: AtomicU32,
    notify: (Mutex<()>, Condvar),
}

const NO_SEEK: u32 = u32::MAX;

impl PlaybackControl {
    fn new(volume: u16, start_paused: bool, initial_pos_ms: u32) -> Self {
        Self {
            paused: AtomicBool::new(start_paused),
            stop: AtomicBool::new(false),
            seek_request_ms: AtomicU32::new(if initial_pos_ms > 0 {
                initial_pos_ms
            } else {
                NO_SEEK
            }),
            volume: AtomicU16::new(volume),
            position_ms: AtomicU32::new(initial_pos_ms),
            notify: (Mutex::new(()), Condvar::new()),
        }
    }

    fn wake(&self) {
        let _g = self.notify.0.lock().unwrap_or_else(|e| e.into_inner());
        self.notify.1.notify_all();
    }

    fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::SeqCst);
        self.wake();
    }

    fn request_seek(&self, ms: u32) {
        self.seek_request_ms.store(ms, Ordering::SeqCst);
        self.position_ms.store(ms, Ordering::SeqCst);
        self.wake();
    }

    fn request_stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.wake();
    }
}

struct ActiveStream {
    control: Arc<PlaybackControl>,
    file: Arc<ProgressiveFile>,
    _thread: std::thread::JoinHandle<()>,
}

impl ActiveStream {
    fn stop_now(self) {
        self.control.request_stop();
        self.file.cancel();
    }
}

impl Drop for ActiveStream {
    fn drop(&mut self) {
        self.control.request_stop();
        self.file.cancel();
    }
}

/// Perceptual 60 dB soft-volume gain curve matching Spotify Connect volume.
#[inline]
fn volume_to_gain(vol: u16) -> f32 {
    if vol == 0 {
        return 0.0;
    }
    let norm = (vol as f32) / 65535.0;
    // Cubic perceptual curve gives smooth quiet-end control without dead zones.
    norm * norm * norm
}

enum DecodeOutcome {
    Ended,
    Stopped,
    Failed(String),
}

fn spawn_decode_thread(
    meta: LoadedMediaMeta,
    key: [u8; 16],
    pf: Arc<ProgressiveFile>,
    control: Arc<PlaybackControl>,
    event_tx: mpsc::UnboundedSender<DecodeThreadEvent>,
    generation: u64,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("spotify-audio".into())
        .spawn(move || {
            let outcome = run_decode_loop(&meta, key, &pf, &control, &event_tx, generation);
            match outcome {
                DecodeOutcome::Ended => {
                    let _ = event_tx.send(DecodeThreadEvent::Ended {
                        generation,
                        uri: meta.uri.clone(),
                    });
                }
                DecodeOutcome::Stopped => {}
                DecodeOutcome::Failed(msg) => {
                    let _ = event_tx.send(DecodeThreadEvent::Error {
                        generation,
                        message: msg,
                    });
                }
            }
        })
        .expect("spawn spotify-audio thread")
}

enum DecodeThreadEvent {
    Position { generation: u64, position_ms: u32 },
    Ended { generation: u64, uri: String },
    Error { generation: u64, message: String },
}

fn run_decode_loop(
    meta: &LoadedMediaMeta,
    key: [u8; 16],
    pf: &Arc<ProgressiveFile>,
    control: &Arc<PlaybackControl>,
    event_tx: &mpsc::UnboundedSender<DecodeThreadEvent>,
    generation: u64,
) -> DecodeOutcome {
    let source = match SpotifyAudioSource::new(pf, key, meta.is_ogg) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::Interrupted => return DecodeOutcome::Stopped,
        Err(e) => return DecodeOutcome::Failed(format!("Failed to open audio stream: {e}")),
    };

    let mss = MediaSourceStream::new(Box::new(source), Default::default());
    let mut hint = Hint::new();
    hint.with_extension(if meta.is_ogg { "ogg" } else { "mp3" });

    let probed = match symphonia::default::get_probe().format(
        &hint,
        mss,
        &FormatOptions::default(),
        &MetadataOptions::default(),
    ) {
        Ok(p) => p,
        Err(SymphoniaError::IoError(ref e)) if e.kind() == io::ErrorKind::Interrupted => {
            return DecodeOutcome::Stopped;
        }
        Err(e) => {
            if control.stop.load(Ordering::SeqCst) {
                return DecodeOutcome::Stopped;
            }
            pf.remove_corrupt_cache();
            return DecodeOutcome::Failed(format!("Audio format probe failed: {e}"));
        }
    };

    let mut format = probed.format;
    let track = match format.default_track() {
        Some(t) => t.clone(),
        None => {
            if !control.stop.load(Ordering::SeqCst) {
                pf.remove_corrupt_cache();
            }
            return DecodeOutcome::Failed("Audio stream contains no playable track".into());
        }
    };
    let track_id = track.id;
    let sample_rate = track.codec_params.sample_rate.unwrap_or(44_100);
    let channels = track
        .codec_params
        .channels
        .map(|c| c.count())
        .unwrap_or(2)
        .clamp(1, 2) as u8;
    let time_base = track.codec_params.time_base;

    let mut decoder = match symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
    {
        Ok(d) => d,
        Err(e) => {
            if !control.stop.load(Ordering::SeqCst) {
                pf.remove_corrupt_cache();
            }
            return DecodeOutcome::Failed(format!("Audio decoder init failed: {e}"));
        }
    };

    let spec = PaSpec {
        format: PaFormat::FLOAT32NE,
        channels,
        rate: sample_rate,
    };
    if !spec.is_valid() {
        return DecodeOutcome::Failed("Invalid audio stream spec".into());
    }
    let target_bytes = ((sample_rate as u64 * channels as u64 * 4 * PA_BUFFER_TARGET_MS as u64)
        / 1000)
        .max(4096) as u32;
    let buf_attr = PaBufferAttr {
        maxlength: u32::MAX,
        tlength: target_bytes,
        prebuf: u32::MAX,
        minreq: u32::MAX,
        fragsize: u32::MAX,
    };
    let sink = match PaSimple::new(
        None,
        "Omarchy Spotify",
        PaDirection::Playback,
        None,
        "Music",
        &spec,
        None,
        Some(&buf_attr),
    ) {
        Ok(s) => s,
        Err(e) => return DecodeOutcome::Failed(format!("Audio output open failed: {e}")),
    };

    let ramp_frames = ((sample_rate as u64 * RAMP_DURATION_MS as u64) / 1000).max(1) as usize;
    let vol_ramp_frames = ((sample_rate as u64 * VOLUME_RAMP_MS as u64) / 1000).max(1) as f32;
    let mut fade_in_remaining: usize = ramp_frames;
    let mut current_gain: f32 = volume_to_gain(control.volume.load(Ordering::Relaxed));
    let mut last_tick = Instant::now();
    let mut sample_buf: Option<SampleBuffer<f32>> = None;
    let mut pcm_bytes: Vec<u8> = Vec::new();
    let mut last_frame: [f32; 2] = [0.0; 2];

    loop {
        if control.stop.load(Ordering::SeqCst) {
            write_fade_out(&sink, last_frame, channels as usize, ramp_frames);
            let _ = sink.drain();
            return DecodeOutcome::Stopped;
        }

        if control.paused.load(Ordering::SeqCst) {
            write_fade_out(&sink, last_frame, channels as usize, ramp_frames);
            // Drain (not flush!) so the 20ms fade-out reaches silence cleanly
            // without clicking or discarding buffered audio before resume (H7).
            let _ = sink.drain();
            last_frame = [0.0; 2];
            fade_in_remaining = ramp_frames;
            let guard = control.notify.0.lock().unwrap_or_else(|e| e.into_inner());
            drop(
                control
                    .notify
                    .1
                    .wait_while(guard, |_| {
                        control.paused.load(Ordering::SeqCst)
                            && !control.stop.load(Ordering::SeqCst)
                    })
                    .unwrap_or_else(|e| e.into_inner()),
            );
            last_tick = Instant::now();
            continue;
        }

        let seek_ms = control.seek_request_ms.swap(NO_SEEK, Ordering::SeqCst);
        if seek_ms != NO_SEEK {
            let secs = (seek_ms / 1000) as u64;
            let frac = ((seek_ms % 1000) as f64) / 1000.0;
            if format
                .seek(
                    SeekMode::Coarse,
                    SeekTo::Time {
                        time: Time::new(secs, frac),
                        track_id: Some(track_id),
                    },
                )
                .is_ok()
            {
                decoder.reset();
                write_fade_out(&sink, last_frame, channels as usize, ramp_frames);
                let _ = sink.drain();
                last_frame = [0.0; 2];
                fade_in_remaining = ramp_frames;
                control.position_ms.store(seek_ms, Ordering::SeqCst);
                let _ = event_tx.send(DecodeThreadEvent::Position {
                    generation,
                    position_ms: seek_ms,
                });
            }
        }

        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphoniaError::IoError(ref e)) if e.kind() == io::ErrorKind::UnexpectedEof => {
                let _ = sink.drain();
                return DecodeOutcome::Ended;
            }
            Err(SymphoniaError::IoError(ref e)) if e.kind() == io::ErrorKind::Interrupted => {
                let _ = sink.flush();
                return DecodeOutcome::Stopped;
            }
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(e) => {
                if control.stop.load(Ordering::SeqCst) {
                    let _ = sink.flush();
                    return DecodeOutcome::Stopped;
                }
                return DecodeOutcome::Failed(format!("Stream read error: {e}"));
            }
        };

        if packet.track_id() != track_id {
            continue;
        }

        if let Some(tb) = time_base {
            let t = tb.calc_time(packet.ts());
            let decoded_ms = ((t.seconds as f64 + t.frac) * 1000.0).max(0.0) as u32;
            let latency_ms = sink.get_latency().map(|u| (u.0 / 1000) as u32).unwrap_or(0);
            let audible_ms = decoded_ms.saturating_sub(latency_ms);
            control.position_ms.store(audible_ms, Ordering::SeqCst);
            if last_tick.elapsed() >= Duration::from_secs(1) {
                last_tick = Instant::now();
                let _ = event_tx.send(DecodeThreadEvent::Position {
                    generation,
                    position_ms: audible_ms,
                });
            }
        }

        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(e) => {
                if control.stop.load(Ordering::SeqCst) {
                    let _ = sink.flush();
                    return DecodeOutcome::Stopped;
                }
                return DecodeOutcome::Failed(format!("Audio decode error: {e}"));
            }
        };

        let frames = decoded.frames();
        if frames == 0 {
            continue;
        }
        let spec_buf = *decoded.spec();
        let sb = sample_buf
            .get_or_insert_with(|| SampleBuffer::<f32>::new(decoded.capacity() as u64, spec_buf));
        if sb.capacity() < frames * spec_buf.channels.count() {
            *sb = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec_buf);
        }
        sb.copy_interleaved_ref(decoded);

        let ch_count = channels as usize;
        let samples = sb.samples();
        let target_gain = volume_to_gain(control.volume.load(Ordering::Relaxed));
        let max_step = ((target_gain - current_gain).abs() / vol_ramp_frames).max(1e-5);
        pcm_bytes.clear();
        pcm_bytes.reserve(samples.len() * 4);

        for frame in samples.chunks_exact(ch_count) {
            let diff = target_gain - current_gain;
            if diff.abs() <= max_step {
                current_gain = target_gain;
            } else {
                current_gain += diff.signum() * max_step;
            }
            let ramp = if fade_in_remaining > 0 {
                let done = ramp_frames - fade_in_remaining;
                fade_in_remaining -= 1;
                (done as f32) / (ramp_frames as f32)
            } else {
                1.0
            };
            let scale = current_gain * ramp;
            for (c, &s) in frame.iter().enumerate() {
                let v = (s * scale).clamp(-1.0, 1.0);
                if c < 2 {
                    last_frame[c] = v;
                }
                pcm_bytes.extend_from_slice(&v.to_ne_bytes());
            }
        }

        if let Err(e) = sink.write(&pcm_bytes) {
            if control.stop.load(Ordering::SeqCst) {
                return DecodeOutcome::Stopped;
            }
            return DecodeOutcome::Failed(format!("Audio sink write failed: {e}"));
        }
    }
}

fn write_fade_out(sink: &PaSimple, start: [f32; 2], channels: usize, frames: usize) {
    if start[0].abs() < 1e-4 && start[1].abs() < 1e-4 {
        return;
    }
    let mut bytes = Vec::with_capacity(frames * channels * 4);
    for i in 0..frames {
        let t = 1.0 - (i as f32 / frames as f32);
        for c in 0..channels {
            let v = start[c.min(1)] * t;
            bytes.extend_from_slice(&v.to_ne_bytes());
        }
    }
    let _ = sink.write(&bytes);
}

// ---------------------------------------------------------------------------
// Single-session Connect receiver + playback state machine
// ---------------------------------------------------------------------------

pub struct NativeAudioController {
    cmd_tx: mpsc::UnboundedSender<NativePlayerCommand>,
    join_handle: Option<tokio::task::JoinHandle<()>>,
}

impl NativeAudioController {
    pub fn start(
        session: Arc<NativeSession>,
        config: NativePlayerConfig,
    ) -> (Self, mpsc::UnboundedReceiver<NativePlayerEvent>) {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (evt_tx, evt_rx) = mpsc::unbounded_channel();
        let join_handle = tokio::spawn(run_receiver_actor(session, config, cmd_rx, evt_tx));
        (
            Self {
                cmd_tx,
                join_handle: Some(join_handle),
            },
            evt_rx,
        )
    }

    pub fn send(&self, cmd: NativePlayerCommand) -> Result<()> {
        self.cmd_tx
            .send(cmd)
            .map_err(|_| Error::unavailable("Local audio controller stopped"))
    }

    pub fn is_finished(&self) -> bool {
        self.join_handle.as_ref().is_none_or(|h| h.is_finished())
    }

    /// Requests a graceful shutdown and awaits actor completion (bounded to 3s)
    /// so teardown finishes before any replacement receiver starts (H4).
    pub async fn shutdown_and_wait(mut self) {
        let _ = self.cmd_tx.send(NativePlayerCommand::Shutdown);
        if let Some(handle) = self.join_handle.take() {
            let abort_handle = handle.abort_handle();
            if tokio::time::timeout(Duration::from_secs(3), handle)
                .await
                .is_err()
            {
                abort_handle.abort();
            }
        }
    }
}

impl Drop for NativeAudioController {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(NativePlayerCommand::Shutdown);
    }
}

struct QueueEntry {
    uri: String,
    uid: String,
}

const PUBLISHED_QUEUE_LIMIT: usize = 10;

fn move_queue_entry(
    queue: &mut VecDeque<QueueEntry>,
    expected: &[String],
    from: usize,
    to: usize,
) -> bool {
    if from == to
        || from >= expected.len()
        || to >= expected.len()
        || queue.len().min(PUBLISHED_QUEUE_LIMIT) != expected.len()
        || expected.iter().any(String::is_empty)
        || expected.iter().collect::<HashSet<_>>().len() != expected.len()
        || !queue
            .iter()
            .zip(expected)
            .all(|(entry, uid)| entry.uid == *uid)
    {
        return false;
    }
    let entry = queue.remove(from).expect("queue length verified");
    queue.insert(to, entry);
    true
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StartTrackOutcome {
    Started,
    Unplayable,
    Fatal,
}

#[derive(Clone)]
struct PendingPutState {
    seq: u64,
    req: connect::PutStateRequest,
    urgent: bool,
}

struct ReceiverState {
    session: Arc<NativeSession>,
    owner_gen: u64,
    cdn_http: reqwest::Client,
    config: NativePlayerConfig,
    evt_tx: mpsc::UnboundedSender<NativePlayerEvent>,
    decode_tx: mpsc::UnboundedSender<DecodeThreadEvent>,
    put_tx: watch::Sender<Option<PendingPutState>>,
    put_seq: u64,
    active: bool,
    confirmed_active: Arc<AtomicBool>,
    paused: bool,
    volume: u16,
    shuffle: bool,
    repeat: NativeRepeat,
    context_uri: String,
    context_tracks: Vec<QueueEntry>,
    play_order: Vec<usize>,
    order_pos: usize,
    user_queue: VecDeque<QueueEntry>,
    current_meta: Option<LoadedMediaMeta>,
    current_uid: String,
    stream_gen: AtomicU64,
    active_stream: Option<ActiveStream>,
    session_id: String,
    playback_id: String,
    started_playing_at: u64,
    message_id: u32,
    last_command_sent_by_device_id: String,
    last_command_message_id: u32,
}

impl ReceiverState {
    #[allow(clippy::too_many_arguments)]
    fn new(
        session: Arc<NativeSession>,
        owner_gen: u64,
        cdn_http: reqwest::Client,
        config: NativePlayerConfig,
        evt_tx: mpsc::UnboundedSender<NativePlayerEvent>,
        decode_tx: mpsc::UnboundedSender<DecodeThreadEvent>,
        put_tx: watch::Sender<Option<PendingPutState>>,
        confirmed_active: Arc<AtomicBool>,
    ) -> Self {
        let volume = config.initial_volume;
        Self {
            session,
            owner_gen,
            cdn_http,
            config,
            evt_tx,
            decode_tx,
            put_tx,
            put_seq: 0,
            active: false,
            confirmed_active,
            paused: true,
            volume,
            shuffle: false,
            repeat: NativeRepeat::Off,
            context_uri: String::new(),
            context_tracks: Vec::new(),
            play_order: Vec::new(),
            order_pos: 0,
            user_queue: VecDeque::new(),
            current_meta: None,
            current_uid: String::new(),
            stream_gen: AtomicU64::new(1),
            active_stream: None,
            session_id: format!("{:032x}", rand::random::<u128>()),
            playback_id: format!("{:032x}", rand::random::<u128>()),
            started_playing_at: 0,
            message_id: 0,
            last_command_sent_by_device_id: String::new(),
            last_command_message_id: 0,
        }
    }

    fn current_position_ms(&self) -> u32 {
        self.active_stream
            .as_ref()
            .map(|s| s.control.position_ms.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    fn set_local_active(&mut self) {
        if !self.active {
            self.active = true;
            self.started_playing_at = Utc::now().timestamp_millis() as u64;
            // Reset server-confirmed active status until Spotify's Cluster
            // acknowledges our device_id, so queued stale clusters from a
            // previously active phone/speaker cannot kill newly started playback (R1).
            self.confirmed_active.store(false, Ordering::SeqCst);
        }
    }

    fn set_local_inactive(&mut self) {
        self.active = false;
        self.started_playing_at = 0;
        self.confirmed_active.store(false, Ordering::SeqCst);
    }

    fn stop_stream(&mut self) {
        if let Some(stream) = self.active_stream.take() {
            stream.stop_now();
        }
    }

    fn rebuild_play_order(&mut self, keep_context_index: Option<usize>) {
        let len = self.context_tracks.len();
        let mut order: Vec<usize> = (0..len).collect();
        if self.shuffle && len > 1 {
            let mut rng = rand::rng();
            order.shuffle(&mut rng);
            if let Some(pin) = keep_context_index
                && let Some(pos) = order.iter().position(|&idx| idx == pin)
            {
                order.swap(0, pos);
            }
            self.order_pos = 0;
        } else {
            self.order_pos = keep_context_index.unwrap_or(0).min(len.saturating_sub(1));
        }
        self.play_order = order;
    }

    /// Schedules a latest-wins Connect `PutState` upload on the background
    /// publisher task so volume drags, seeks, and controls never block the
    /// receiver actor on HTTP round-trips (M2).
    fn schedule_connect_state(&mut self, reason: i32, urgent: bool) {
        let now_ms = Utc::now().timestamp_millis();
        self.message_id = self.message_id.wrapping_add(1);
        let pos = self.current_position_ms() as i64;
        let duration = self
            .current_meta
            .as_ref()
            .map(|m| m.duration_ms as i64)
            .unwrap_or(0);
        let is_playing = self.active && self.current_meta.is_some();

        let track = self.current_meta.as_ref().map(|m| connect::ProvidedTrack {
            uri: m.uri.clone(),
            uid: self.current_uid.clone(),
            metadata: HashMap::new(),
            provider: "context".into(),
            album_uri: m.album.as_ref().map(|a| a.1.clone()).unwrap_or_default(),
            artist_uri: m.artists.first().map(|a| a.1.clone()).unwrap_or_default(),
        });

        let mut next_tracks = Vec::new();
        for q in self.user_queue.iter().take(PUBLISHED_QUEUE_LIMIT) {
            next_tracks.push(connect::ProvidedTrack {
                uri: q.uri.clone(),
                uid: q.uid.clone(),
                metadata: HashMap::new(),
                provider: "queue".into(),
                album_uri: String::new(),
                artist_uri: String::new(),
            });
        }
        if !self.play_order.is_empty() {
            for idx in self.play_order.iter().skip(self.order_pos + 1).take(15) {
                if let Some(entry) = self.context_tracks.get(*idx) {
                    next_tracks.push(connect::ProvidedTrack {
                        uri: entry.uri.clone(),
                        uid: entry.uid.clone(),
                        metadata: HashMap::new(),
                        provider: "context".into(),
                        album_uri: String::new(),
                        artist_uri: String::new(),
                    });
                }
            }
        }

        let context_track_index = self.play_order.get(self.order_pos).copied().unwrap_or(0) as u32;

        let effective_context_uri = if !self.context_uri.is_empty() {
            self.context_uri.clone()
        } else if let Some(m) = self.current_meta.as_ref() {
            m.uri.clone()
        } else {
            String::new()
        };
        let effective_context_url = if effective_context_uri.is_empty() {
            String::new()
        } else {
            format!("context://{effective_context_uri}")
        };

        let player_state = connect::PlayerState {
            timestamp: now_ms,
            context_uri: effective_context_uri,
            context_url: effective_context_url,
            play_origin: Some(connect::PlayOrigin {
                feature_identifier: "Omarchy Spotify".into(),
                feature_version: env!("CARGO_PKG_VERSION").into(),
            }),
            index: Some(connect::ContextIndex {
                page: 0,
                track: context_track_index,
            }),
            track,
            playback_id: self.playback_id.clone(),
            playback_speed: if is_playing && !self.paused { 1.0 } else { 0.0 },
            position_as_of_timestamp: pos,
            duration,
            is_playing,
            is_paused: self.paused,
            is_buffering: is_playing && self.paused,
            is_system_initiated: false,
            options: Some(connect::ContextPlayerOptions {
                shuffling_context: self.shuffle,
                repeating_context: self.repeat == NativeRepeat::Context,
                repeating_track: self.repeat == NativeRepeat::Track,
            }),
            prev_tracks: Vec::new(),
            next_tracks,
            context_metadata: HashMap::new(),
            session_id: self.session_id.clone(),
            queue_revision: self.message_id.to_string(),
            position: pos,
        };

        let req = connect::PutStateRequest {
            callback_url: String::new(),
            device: Some(connect::Device {
                device_info: Some(connect::DeviceInfo {
                    can_play: true,
                    volume: self.volume as u32,
                    name: self.config.device_name.clone(),
                    capabilities: Some(connect::Capabilities {
                        can_be_player: true,
                        gaia_eq_connect_id: true,
                        is_observable: true,
                        volume_steps: 64,
                        supported_types: vec![
                            "audio/episode".into(),
                            "audio/track".into(),
                            "audio/local".into(),
                        ],
                        command_acks: true,
                        hidden: false,
                        disable_volume: false,
                        supports_playlist_v2: true,
                        is_controllable: true,
                        supports_transfer_command: true,
                        supports_command_request: true,
                        needs_full_player_state: true,
                        supports_gzip_pushes: true,
                        supports_set_options_command: true,
                        supported_audio_quality: connect::AUDIO_QUALITY_VERY_HIGH,
                    }),
                    device_software_version: env!("CARGO_PKG_VERSION").into(),
                    device_type: connect::DEVICE_COMPUTER,
                    spirc_version: SPOTIFY_SPIRC_VERSION.into(),
                    device_id: self.session.device_id().to_string(),
                    client_id: KEYMASTER_CLIENT_ID.into(),
                    brand: "Omarchy".into(),
                    model: "Omarchy Spotify".into(),
                    ..Default::default()
                }),
                player_state: Some(player_state),
            }),
            member_type: connect::MEMBER_CONNECT_STATE,
            is_active: self.active,
            put_state_reason: reason,
            message_id: self.message_id,
            last_command_sent_by_device_id: self.last_command_sent_by_device_id.clone(),
            last_command_message_id: self.last_command_message_id,
            started_playing_at: self.started_playing_at,
            has_been_playing_for_ms: 0,
            client_side_timestamp: now_ms as u64,
            only_write_player_state: false,
        };

        self.put_seq = self.put_seq.wrapping_add(1);
        let _ = self.put_tx.send(Some(PendingPutState {
            seq: self.put_seq,
            req,
            urgent,
        }));
    }

    async fn resolve_and_load(
        &mut self,
        context_uri: Option<String>,
        uris: Vec<String>,
        offset_uri: Option<String>,
        offset_index: Option<u32>,
        position_ms: u32,
        play: bool,
    ) {
        self.set_local_active();
        if self.started_playing_at == 0 {
            self.started_playing_at = Utc::now().timestamp_millis() as u64;
        }
        self.session_id = format!("{:032x}", rand::random::<u128>());
        self.user_queue.clear();

        let mut entries: Vec<QueueEntry> = Vec::new();
        if let Some(ref ctx) = context_uri
            && !ctx.is_empty()
        {
            self.context_uri = ctx.clone();
            match self
                .resolve_context_tracks(ctx, offset_uri.as_deref())
                .await
            {
                Ok(list) if !list.is_empty() => entries = list,
                Ok(_) => {}
                Err(err) => {
                    log::warn!("Context resolve for {ctx} failed: {err}");
                }
            }
        } else {
            self.context_uri.clear();
        }

        if entries.is_empty() && !uris.is_empty() {
            entries = uris
                .into_iter()
                .enumerate()
                .map(|(i, uri)| QueueEntry {
                    uri,
                    uid: format!("t{i}"),
                })
                .collect();
        }
        if entries.is_empty()
            && let Some(ref uri) = offset_uri
            && !uri.is_empty()
        {
            entries.push(QueueEntry {
                uri: uri.clone(),
                uid: "t0".into(),
            });
        }
        if entries.is_empty() {
            let _ = self.evt_tx.send(NativePlayerEvent::Error {
                message: "No playable tracks found for selection.".into(),
            });
            return;
        }

        let start_idx = offset_uri
            .as_deref()
            .filter(|u| !u.is_empty())
            .and_then(|target_uri| entries.iter().position(|e| e.uri == target_uri))
            .or_else(|| offset_index.map(|idx| (idx as usize).min(entries.len().saturating_sub(1))))
            .unwrap_or(0);

        self.context_tracks = entries;
        self.rebuild_play_order(Some(start_idx));
        self.start_current_track_with_skip(position_ms, play, 0)
            .await;
    }

    async fn resolve_context_tracks(
        &self,
        ctx_uri: &str,
        target_uri: Option<&str>,
    ) -> Result<Vec<QueueEntry>> {
        if ctx_uri.starts_with("spotify:track:") || ctx_uri.starts_with("spotify:episode:") {
            return Ok(vec![QueueEntry {
                uri: ctx_uri.to_string(),
                uid: "t0".into(),
            }]);
        }
        let json = self.session.spclient().get_context_json(ctx_uri).await?;
        let mut out = Vec::new();
        let mut fetched_urls: HashSet<String> = HashSet::new();
        let mut pending_urls: VecDeque<String> = VecDeque::new();
        let mut pages_fetched: usize = 0;

        if let Some(pages) = json["pages"].as_array() {
            for page in pages {
                let before = out.len();
                extract_tracks_from_page(page, &mut out);
                if out.len() == before
                    && let Some(page_url) = page["page_url"].as_str()
                    && !page_url.is_empty()
                    && fetched_urls.insert(page_url.to_string())
                {
                    pending_urls.push_back(page_url.to_string());
                }
                if let Some(next_url) = page["next_page_url"].as_str()
                    && !next_url.is_empty()
                    && fetched_urls.insert(next_url.to_string())
                {
                    pending_urls.push_back(next_url.to_string());
                }
            }
        }

        while let Some(url) = pending_urls.pop_front() {
            if pages_fetched >= MAX_CONTEXT_PAGES || out.len() >= MAX_CONTEXT_TRACKS {
                break;
            }
            if out.len() >= 500 && target_uri.is_none_or(|t| out.iter().any(|e| e.uri == t)) {
                break;
            }
            pages_fetched += 1;
            let Ok(page) = self.session.spclient().get_next_page_json(&url).await else {
                continue;
            };
            extract_tracks_from_page(&page, &mut out);
            if let Some(next_url) = page["next_page_url"].as_str()
                && !next_url.is_empty()
                && fetched_urls.insert(next_url.to_string())
            {
                pending_urls.push_back(next_url.to_string());
            }
        }
        Ok(out)
    }

    async fn start_current_track_with_skip(
        &mut self,
        position_ms: u32,
        play: bool,
        mut skips: usize,
    ) {
        loop {
            let Some(&ctx_idx) = self.play_order.get(self.order_pos) else {
                self.stop_stream();
                self.current_meta = None;
                let _ = self.evt_tx.send(NativePlayerEvent::Stopped);
                self.schedule_connect_state(connect::REASON_PLAYER_STATE_CHANGED, true);
                return;
            };
            let entry = &self.context_tracks[ctx_idx];
            let uri = entry.uri.clone();
            let uid = entry.uid.clone();
            let pos = if skips == 0 { position_ms } else { 0 };
            match self.start_uri(uri, uid, pos, play).await {
                StartTrackOutcome::Started | StartTrackOutcome::Fatal => return,
                StartTrackOutcome::Unplayable => {
                    skips += 1;
                    if skips > MAX_UNPLAYABLE_SKIPS {
                        let _ = self.evt_tx.send(NativePlayerEvent::Error {
                            message: "Multiple consecutive tracks were unavailable to play.".into(),
                        });
                        self.schedule_connect_state(connect::REASON_PLAYER_STATE_CHANGED, true);
                        return;
                    }
                    if self.order_pos + 1 < self.play_order.len() {
                        self.order_pos += 1;
                    } else if self.repeat == NativeRepeat::Context && !self.play_order.is_empty() {
                        self.order_pos = 0;
                    } else {
                        self.stop_stream();
                        self.paused = true;
                        self.current_meta = None;
                        let _ = self.evt_tx.send(NativePlayerEvent::Stopped);
                        self.schedule_connect_state(connect::REASON_PLAYER_STATE_CHANGED, true);
                        return;
                    }
                }
            }
        }
    }

    async fn start_uri(
        &mut self,
        uri: String,
        uid: String,
        position_ms: u32,
        play: bool,
    ) -> StartTrackOutcome {
        self.stop_stream();
        self.playback_id = format!("{:032x}", rand::random::<u128>());
        self.current_uid = uid;
        self.paused = !play;

        let meta = match fetch_playable_meta(&self.session, &uri, self.config.bitrate_kbps).await {
            Ok(m) => m,
            Err(err)
                if matches!(
                    err.kind,
                    ErrorKind::NotFound | ErrorKind::FailedPrecondition
                ) =>
            {
                log::warn!("Skipping unplayable item {uri}: {err}");
                return StartTrackOutcome::Unplayable;
            }
            Err(err) => {
                self.paused = true;
                let _ = self.evt_tx.send(NativePlayerEvent::Error {
                    message: format!("Could not load track metadata: {err}"),
                });
                self.schedule_connect_state(connect::REASON_PLAYER_STATE_CHANGED, true);
                return StartTrackOutcome::Fatal;
            }
        };

        self.current_meta = Some(meta.clone());
        let _ = self.evt_tx.send(NativePlayerEvent::Loading {
            meta: Box::new(meta.clone()),
            position_ms,
        });

        let key = match self
            .session
            .request_audio_key(meta.track_id, meta.file_id)
            .await
        {
            Ok(k) => k,
            Err(err) if err.kind == ErrorKind::AudioKeyUnavailable => {
                self.paused = true;
                let _ = self.evt_tx.send(NativePlayerEvent::AudioKeyUnavailable {
                    message: "Spotify did not provide the audio key required to play this track on this computer. Try another Spotify Connect device.".into(),
                });
                self.schedule_connect_state(connect::REASON_PLAYER_STATE_CHANGED, true);
                return StartTrackOutcome::Fatal;
            }
            Err(err) => {
                self.paused = true;
                let _ = self.evt_tx.send(NativePlayerEvent::Error {
                    message: format!("Audio key error: {err}"),
                });
                self.schedule_connect_state(connect::REASON_PLAYER_STATE_CHANGED, true);
                return StartTrackOutcome::Fatal;
            }
        };

        let pf = match start_progressive_download(
            Arc::clone(&self.session),
            self.cdn_http.clone(),
            self.config.cache_dir.clone(),
            meta.file_id,
        )
        .await
        {
            Ok(pf) => pf,
            Err(err) if err.kind == ErrorKind::AudioKeyUnavailable => {
                log::warn!("Skipping restricted audio file for {uri}: {err}");
                return StartTrackOutcome::Unplayable;
            }
            Err(err) => {
                self.paused = true;
                let _ = self.evt_tx.send(NativePlayerEvent::Error {
                    message: format!("Audio stream failed: {err}"),
                });
                self.schedule_connect_state(connect::REASON_PLAYER_STATE_CHANGED, true);
                return StartTrackOutcome::Fatal;
            }
        };

        let generation = self.stream_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let control = Arc::new(PlaybackControl::new(self.volume, !play, position_ms));
        let thread = spawn_decode_thread(
            meta.clone(),
            key.0,
            Arc::clone(&pf),
            Arc::clone(&control),
            self.decode_tx.clone(),
            generation,
        );
        self.active_stream = Some(ActiveStream {
            control,
            file: pf,
            _thread: thread,
        });

        if play {
            let _ = self.evt_tx.send(NativePlayerEvent::Playing {
                meta: Box::new(meta),
                position_ms,
            });
        } else {
            let _ = self.evt_tx.send(NativePlayerEvent::Paused {
                meta: Box::new(meta),
                position_ms,
            });
        }
        self.schedule_connect_state(connect::REASON_PLAYER_STATE_CHANGED, true);
        StartTrackOutcome::Started
    }

    async fn advance_next(&mut self, from_end_of_track: bool) {
        if from_end_of_track
            && self.repeat == NativeRepeat::Track
            && let Some(meta) = self.current_meta.clone()
        {
            let uid = self.current_uid.clone();
            let _ = self.start_uri(meta.uri, uid, 0, true).await;
            return;
        }
        let mut queue_skips = 0usize;
        while let Some(queued) = self.user_queue.pop_front() {
            match self.start_uri(queued.uri, queued.uid, 0, true).await {
                StartTrackOutcome::Started | StartTrackOutcome::Fatal => return,
                StartTrackOutcome::Unplayable => {
                    queue_skips += 1;
                    if queue_skips >= MAX_UNPLAYABLE_SKIPS {
                        break;
                    }
                }
            }
        }
        if self.play_order.is_empty() {
            self.stop_stream();
            self.paused = true;
            let _ = self.evt_tx.send(NativePlayerEvent::Stopped);
            return;
        }
        if self.order_pos + 1 < self.play_order.len() {
            self.order_pos += 1;
            self.start_current_track_with_skip(0, true, 0).await;
        } else if self.repeat == NativeRepeat::Context {
            self.order_pos = 0;
            self.start_current_track_with_skip(0, true, 0).await;
        } else {
            self.stop_stream();
            self.paused = true;
            self.current_meta = None;
            let _ = self.evt_tx.send(NativePlayerEvent::Stopped);
            self.schedule_connect_state(connect::REASON_PLAYER_STATE_CHANGED, true);
        }
    }

    async fn skip_previous(&mut self) {
        if self.current_position_ms() > 3000 {
            if let Some(stream) = &self.active_stream {
                stream.control.request_seek(0);
            }
            self.schedule_connect_state(connect::REASON_PLAYER_STATE_CHANGED, false);
            return;
        }
        if self.order_pos > 0 {
            self.order_pos -= 1;
            self.start_current_track_with_skip(0, true, 0).await;
        } else if self.repeat == NativeRepeat::Context && !self.play_order.is_empty() {
            self.order_pos = self.play_order.len() - 1;
            self.start_current_track_with_skip(0, true, 0).await;
        } else if let Some(stream) = &self.active_stream {
            stream.control.request_seek(0);
            self.schedule_connect_state(connect::REASON_PLAYER_STATE_CHANGED, false);
        }
    }

    async fn handle_local_command(&mut self, cmd: NativePlayerCommand) -> bool {
        match cmd {
            NativePlayerCommand::Activate => {
                self.set_local_active();
                if self.started_playing_at == 0 {
                    self.started_playing_at = Utc::now().timestamp_millis() as u64;
                }
                self.schedule_connect_state(connect::REASON_NEW_DEVICE, true);
            }
            NativePlayerCommand::Play => {
                self.set_local_active();
                if let Some(stream) = &self.active_stream {
                    self.paused = false;
                    stream.control.set_paused(false);
                    if let Some(meta) = self.current_meta.clone() {
                        let _ = self.evt_tx.send(NativePlayerEvent::Playing {
                            meta: Box::new(meta),
                            position_ms: self.current_position_ms(),
                        });
                    }
                    self.schedule_connect_state(connect::REASON_PLAYER_STATE_CHANGED, true);
                } else if !self.play_order.is_empty() {
                    self.start_current_track_with_skip(0, true, 0).await;
                }
            }
            NativePlayerCommand::Pause => {
                self.paused = true;
                if let Some(stream) = &self.active_stream {
                    stream.control.set_paused(true);
                }
                if let Some(meta) = self.current_meta.clone() {
                    let _ = self.evt_tx.send(NativePlayerEvent::Paused {
                        meta: Box::new(meta),
                        position_ms: self.current_position_ms(),
                    });
                }
                self.schedule_connect_state(connect::REASON_PLAYER_STATE_CHANGED, true);
            }
            NativePlayerCommand::Toggle => {
                let next_paused = !self.paused;
                return Box::pin(self.handle_local_command(if next_paused {
                    NativePlayerCommand::Pause
                } else {
                    NativePlayerCommand::Play
                }))
                .await;
            }
            NativePlayerCommand::Stop => {
                self.stop_stream();
                self.set_local_inactive();
                self.paused = true;
                self.current_meta = None;
                let _ = self.evt_tx.send(NativePlayerEvent::Stopped);
                let _ = tokio::time::timeout(
                    Duration::from_millis(1500),
                    self.session.put_player_inactive(self.owner_gen, false),
                )
                .await;
            }
            NativePlayerCommand::Next => {
                self.set_local_active();
                self.advance_next(false).await;
            }
            NativePlayerCommand::Previous => {
                self.set_local_active();
                self.skip_previous().await;
            }
            NativePlayerCommand::Seek { position_ms } => {
                if let Some(stream) = &self.active_stream {
                    stream.control.request_seek(position_ms);
                }
                let _ = self
                    .evt_tx
                    .send(NativePlayerEvent::PositionChanged { position_ms });
                self.schedule_connect_state(connect::REASON_PLAYER_STATE_CHANGED, false);
            }
            NativePlayerCommand::SetVolume { volume } => {
                self.volume = volume;
                if let Some(stream) = &self.active_stream {
                    stream.control.volume.store(volume, Ordering::Relaxed);
                }
                let _ = self
                    .evt_tx
                    .send(NativePlayerEvent::VolumeChanged { volume });
                self.schedule_connect_state(connect::REASON_VOLUME_CHANGED, false);
            }
            NativePlayerCommand::SetShuffle { enabled } => {
                self.shuffle = enabled;
                let cur_idx = self.play_order.get(self.order_pos).copied();
                self.rebuild_play_order(cur_idx);
                let _ = self
                    .evt_tx
                    .send(NativePlayerEvent::ShuffleChanged { shuffle: enabled });
                self.schedule_connect_state(connect::REASON_PLAYER_STATE_CHANGED, true);
            }
            NativePlayerCommand::SetRepeat { mode } => {
                self.repeat = mode;
                let _ = self
                    .evt_tx
                    .send(NativePlayerEvent::RepeatChanged { repeat: mode });
                self.schedule_connect_state(connect::REASON_PLAYER_STATE_CHANGED, true);
            }
            NativePlayerCommand::Load {
                context_uri,
                uris,
                offset_uri,
                offset_index,
                position_ms,
                play,
            } => {
                self.resolve_and_load(
                    context_uri,
                    uris,
                    offset_uri,
                    offset_index,
                    position_ms,
                    play,
                )
                .await;
            }
            NativePlayerCommand::AddToQueue { uri } => {
                self.user_queue.push_back(QueueEntry {
                    uri,
                    uid: format!("q{:x}", rand::random::<u32>()),
                });
                self.schedule_connect_state(connect::REASON_PLAYER_STATE_CHANGED, true);
            }
            NativePlayerCommand::MoveQueueEntry {
                expected,
                from,
                to,
                reply,
            } => {
                let moved = !reply.is_closed()
                    && self.active
                    && self.confirmed_active.load(Ordering::SeqCst)
                    && move_queue_entry(&mut self.user_queue, &expected, from, to);
                if moved {
                    self.schedule_connect_state(connect::REASON_PLAYER_STATE_CHANGED, true);
                }
                let _ = reply.send(moved);
            }
            NativePlayerCommand::Shutdown => {
                self.stop_stream();
                self.set_local_inactive();
                let _ = tokio::time::timeout(
                    Duration::from_millis(1500),
                    self.session.put_player_inactive(self.owner_gen, false),
                )
                .await;
                return false;
            }
        }
        true
    }

    async fn handle_dealer_command(&mut self, mut incoming: IncomingCommand) {
        self.last_command_sent_by_device_id = incoming.request.sent_by_device_id.clone();
        self.last_command_message_id = incoming.request.message_id;
        let endpoint = incoming
            .request
            .command
            .get("endpoint")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let cmd = incoming.request.command.clone();

        let handled = match endpoint.as_str() {
            "pause" => {
                let _ = self.handle_local_command(NativePlayerCommand::Pause).await;
                true
            }
            "resume" => {
                let _ = self.handle_local_command(NativePlayerCommand::Play).await;
                true
            }
            "skip_next" => {
                let _ = self.handle_local_command(NativePlayerCommand::Next).await;
                true
            }
            "skip_prev" => {
                let _ = self
                    .handle_local_command(NativePlayerCommand::Previous)
                    .await;
                true
            }
            "seek_to" => {
                if let Some(val) = cmd.get("value").and_then(|v| v.as_u64()) {
                    let _ = self
                        .handle_local_command(NativePlayerCommand::Seek {
                            position_ms: val as u32,
                        })
                        .await;
                    true
                } else {
                    false
                }
            }
            "set_shuffling_context" => {
                if let Some(val) = cmd.get("value").and_then(|v| v.as_bool()) {
                    let _ = self
                        .handle_local_command(NativePlayerCommand::SetShuffle { enabled: val })
                        .await;
                    true
                } else {
                    false
                }
            }
            "set_repeating_context" => {
                if let Some(val) = cmd.get("value").and_then(|v| v.as_bool()) {
                    let mode = if val {
                        NativeRepeat::Context
                    } else {
                        NativeRepeat::Off
                    };
                    let _ = self
                        .handle_local_command(NativePlayerCommand::SetRepeat { mode })
                        .await;
                    true
                } else {
                    false
                }
            }
            "set_repeating_track" => {
                if let Some(val) = cmd.get("value").and_then(|v| v.as_bool()) {
                    let mode = if val {
                        NativeRepeat::Track
                    } else if self.repeat == NativeRepeat::Track {
                        NativeRepeat::Off
                    } else {
                        self.repeat
                    };
                    let _ = self
                        .handle_local_command(NativePlayerCommand::SetRepeat { mode })
                        .await;
                    true
                } else {
                    false
                }
            }
            "set_options" => {
                let opts = cmd.get("options").unwrap_or(&cmd);
                let mut changed = false;
                if let Some(shuf) = opts
                    .get("shuffling_context")
                    .or_else(|| cmd.get("shuffling_context"))
                    .and_then(|v| v.as_bool())
                {
                    self.shuffle = shuf;
                    let cur_idx = self.play_order.get(self.order_pos).copied();
                    self.rebuild_play_order(cur_idx);
                    let _ = self
                        .evt_tx
                        .send(NativePlayerEvent::ShuffleChanged { shuffle: shuf });
                    changed = true;
                }
                let rep_track = opts
                    .get("repeating_track")
                    .or_else(|| cmd.get("repeating_track"))
                    .and_then(|v| v.as_bool());
                let rep_ctx = opts
                    .get("repeating_context")
                    .or_else(|| cmd.get("repeating_context"))
                    .and_then(|v| v.as_bool());
                if rep_track.is_some() || rep_ctx.is_some() {
                    let next_repeat = match (rep_track, rep_ctx) {
                        (Some(true), _) => NativeRepeat::Track,
                        (Some(false), Some(true)) | (None, Some(true)) => NativeRepeat::Context,
                        (Some(false), Some(false)) => NativeRepeat::Off,
                        (Some(false), None) => {
                            if self.repeat == NativeRepeat::Track {
                                NativeRepeat::Off
                            } else {
                                self.repeat
                            }
                        }
                        (None, Some(false)) => {
                            if self.repeat == NativeRepeat::Context {
                                NativeRepeat::Off
                            } else {
                                self.repeat
                            }
                        }
                        (None, None) => self.repeat,
                    };
                    self.repeat = next_repeat;
                    let _ = self.evt_tx.send(NativePlayerEvent::RepeatChanged {
                        repeat: next_repeat,
                    });
                    changed = true;
                }
                if changed {
                    self.schedule_connect_state(connect::REASON_PLAYER_STATE_CHANGED, true);
                }
                true
            }
            "add_to_queue" => {
                if let Some(uri) = cmd
                    .get("track")
                    .and_then(|t| t.get("uri"))
                    .and_then(|v| v.as_str())
                {
                    let _ = self
                        .handle_local_command(NativePlayerCommand::AddToQueue {
                            uri: uri.to_string(),
                        })
                        .await;
                    true
                } else {
                    false
                }
            }
            "play" => {
                let ctx_uri = cmd["context"]["uri"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                let mut uris = Vec::new();
                if let Some(pages) = cmd["context"]["pages"].as_array() {
                    for page in pages {
                        if let Some(tracks) = page["tracks"].as_array() {
                            for t in tracks {
                                if let Some(u) = t["uri"].as_str() {
                                    uris.push(u.to_string());
                                }
                            }
                        }
                    }
                }
                let skip_uri = cmd["options"]["skip_to"]["track_uri"]
                    .as_str()
                    .map(String::from);
                let skip_idx = cmd["options"]["skip_to"]["track_index"]
                    .as_u64()
                    .map(|n| n as u32);
                let pos = cmd["options"]["seek_to"].as_u64().unwrap_or(0) as u32;
                let play = !cmd["options"]["initially_paused"]
                    .as_bool()
                    .unwrap_or(false);
                // Ack before potentially multi-second context resolution/download.
                incoming.reply(true);
                self.resolve_and_load(ctx_uri, uris, skip_uri, skip_idx, pos, play)
                    .await;
                return;
            }
            "transfer" => {
                incoming.reply(true);
                self.handle_transfer_command(&cmd).await;
                return;
            }
            _ => {
                log::debug!("Ignoring unhandled Connect command endpoint: {endpoint}");
                false
            }
        };
        incoming.reply(handled);
    }

    async fn handle_transfer_command(&mut self, cmd: &Value) {
        let restore_paused = cmd["options"]["restore_paused"]
            .as_str()
            .unwrap_or("resume");
        let b64 = cmd["data"].as_str().unwrap_or("");
        let Ok(raw) = BASE64.decode(b64) else {
            self.set_local_active();
            self.schedule_connect_state(connect::REASON_NEW_DEVICE, true);
            return;
        };
        let Ok(ts) = transfer::TransferState::decode(raw.as_slice()) else {
            return;
        };
        if let Some(opts) = ts.options {
            self.shuffle = opts.shuffling_context.unwrap_or(false);
            self.repeat = if opts.repeating_track.unwrap_or(false) {
                NativeRepeat::Track
            } else if opts.repeating_context.unwrap_or(false) {
                NativeRepeat::Context
            } else {
                NativeRepeat::Off
            };
            let _ = self.evt_tx.send(NativePlayerEvent::ShuffleChanged {
                shuffle: self.shuffle,
            });
            let _ = self.evt_tx.send(NativePlayerEvent::RepeatChanged {
                repeat: self.repeat,
            });
        }
        let mut pos_ms: u32 = 0;
        let mut was_paused = false;
        let mut track_uri: Option<String> = None;
        if let Some(pb) = ts.playback {
            was_paused = pb.is_paused.unwrap_or(false);
            let mut p = pb.position_as_of_timestamp.unwrap_or(0).max(0) as i64;
            if !was_paused && let Some(ts_ms) = pb.timestamp {
                let elapsed = (Utc::now().timestamp_millis() - ts_ms).max(0);
                p += elapsed;
            }
            pos_ms = p.max(0) as u32;
            track_uri = pb.current_track.and_then(context_track_uri);
        }
        let ctx_uri = ts
            .current_session
            .and_then(|s| s.context)
            .and_then(|c| c.uri);
        let transferred_queue: Vec<QueueEntry> = ts
            .queue
            .map(|q| {
                q.tracks
                    .into_iter()
                    .enumerate()
                    .filter_map(|(i, t)| {
                        let uid = t.uid.clone().unwrap_or_else(|| format!("tq{i}"));
                        let uri = context_track_uri(t)?;
                        Some(QueueEntry { uri, uid })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let play = match restore_paused {
            "pause" => false,
            "resume" => true,
            _ => !was_paused,
        };
        self.resolve_and_load(ctx_uri, Vec::new(), track_uri, None, pos_ms, play)
            .await;
        if !transferred_queue.is_empty() {
            self.user_queue = VecDeque::from(transferred_queue);
            self.schedule_connect_state(connect::REASON_PLAYER_STATE_CHANGED, true);
        }
    }
}

fn context_track_uri(track: transfer::ContextTrack) -> Option<String> {
    if let Some(uri) = track.uri.filter(|u| !u.is_empty()) {
        return Some(uri);
    }
    let gid = track.gid?;
    let id = SpotifyId::from_raw(&gid).ok()?;
    Some(format!("spotify:track:{}", id.to_base62()))
}

struct LocalPlayerGuard {
    session: Arc<NativeSession>,
    dealer: Arc<DealerClient>,
    owner_gen: u64,
    released: bool,
}

impl LocalPlayerGuard {
    fn release_now(&mut self) -> bool {
        if self.released {
            return false;
        }
        self.released = true;
        self.dealer.clear_command_sink(self.owner_gen);
        self.session.release_local_player(self.owner_gen)
    }
}

impl Drop for LocalPlayerGuard {
    fn drop(&mut self) {
        let _ = self.release_now();
    }
}

async fn run_put_state_publisher(
    session: Arc<NativeSession>,
    owner_gen: u64,
    confirmed_active: Arc<AtomicBool>,
    mut rx: watch::Receiver<Option<PendingPutState>>,
) {
    let mut last_sent_seq: u64 = 0;
    loop {
        if rx.changed().await.is_err() {
            break;
        }
        let pending = match rx.borrow().clone() {
            Some(p) if p.seq != last_sent_seq => p,
            _ => continue,
        };
        if !pending.urgent {
            // Coalesce bursts (e.g. volume slider drags / scrub ticks) for 80ms.
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        let latest = match rx.borrow().clone() {
            Some(p) if p.seq != last_sent_seq => p,
            _ => continue,
        };
        last_sent_seq = latest.seq;
        match session.put_player_state(owner_gen, &latest.req).await {
            Ok(Some(cluster)) => {
                if latest.req.is_active && cluster.active_device_id == session.device_id() {
                    confirmed_active.store(true, Ordering::SeqCst);
                }
            }
            Ok(None) => {}
            Err(err) => {
                log::warn!("Connect PutState failed: {err}");
            }
        }
    }
}

async fn run_receiver_actor(
    session: Arc<NativeSession>,
    config: NativePlayerConfig,
    mut cmd_rx: mpsc::UnboundedReceiver<NativePlayerCommand>,
    evt_tx: mpsc::UnboundedSender<NativePlayerEvent>,
) {
    ensure_private_cache_dir(&config.cache_dir);
    sweep_stale_part_files(&config.cache_dir);

    let (decode_tx, mut decode_rx) = mpsc::unbounded_channel::<DecodeThreadEvent>();
    let dealer = match session.dealer().await {
        Ok(d) => d,
        Err(err) => {
            let _ = evt_tx.send(NativePlayerEvent::Disconnected {
                reason: format!("Dealer unavailable: {err}"),
            });
            return;
        }
    };

    let owner_gen = session.acquire_local_player();
    let (dealer_cmd_tx, mut dealer_cmd_rx) = mpsc::unbounded_channel::<IncomingCommand>();
    dealer.set_command_sink(owner_gen, dealer_cmd_tx);
    // RAII guard ensures sink + owner_gen are ALWAYS released even if
    // shutdown_and_wait() aborts this task mid-network-await (R2).
    let mut ownership_guard = LocalPlayerGuard {
        session: Arc::clone(&session),
        dealer: Arc::clone(&dealer),
        owner_gen,
        released: false,
    };

    let mut vol_rx = dealer.subscribe_volumes();
    let mut conn_rx = dealer.subscribe_connection_ids();
    let mut cluster_rx = dealer.subscribe_clusters();
    let mut closed_rx = dealer.closed_receiver();
    let mut ap_closed_rx = session.ap_closed_receiver();

    let confirmed_active = Arc::new(AtomicBool::new(false));
    let (put_tx, put_rx) = watch::channel::<Option<PendingPutState>>(None);
    let put_task = tokio::spawn(run_put_state_publisher(
        Arc::clone(&session),
        owner_gen,
        Arc::clone(&confirmed_active),
        put_rx,
    ));

    let cdn_http = build_cdn_http_client();
    let mut state = ReceiverState::new(
        Arc::clone(&session),
        owner_gen,
        cdn_http,
        config,
        evt_tx.clone(),
        decode_tx,
        put_tx,
        Arc::clone(&confirmed_active),
    );
    state.schedule_connect_state(connect::REASON_NEW_DEVICE, true);

    loop {
        tokio::select! {
            cmd = cmd_rx.recv() => {
                let Some(cmd) = cmd else { break };
                if !state.handle_local_command(cmd).await {
                    break;
                }
            }
            dealer_cmd = dealer_cmd_rx.recv() => {
                if let Some(dc) = dealer_cmd {
                    state.handle_dealer_command(dc).await;
                }
            }
            vol = vol_rx.recv() => {
                if let Ok(v) = vol {
                    let clamped = v.clamp(0, 65535) as u16;
                    let _ = state.handle_local_command(NativePlayerCommand::SetVolume { volume: clamped }).await;
                }
            }
            conn = conn_rx.recv() => {
                if conn.is_ok() {
                    state.schedule_connect_state(connect::REASON_NEW_DEVICE, true);
                }
            }
            cluster = cluster_rx.recv() => {
                if let Ok(cluster) = cluster && state.active {
                    if cluster.active_device_id == session.device_id() {
                        confirmed_active.store(true, Ordering::SeqCst);
                    } else if confirmed_active.load(Ordering::SeqCst)
                        && !cluster.active_device_id.is_empty()
                    {
                        // Only stop after Spotify had confirmed us as active, so
                        // stale queued clusters from a previously active device
                        // cannot kill newly started local playback (H5 + R1).
                        state.stop_stream();
                        state.set_local_inactive();
                        state.paused = true;
                        let _ = evt_tx.send(NativePlayerEvent::Stopped);
                        let _ = tokio::time::timeout(
                            Duration::from_millis(1500),
                            session.put_player_inactive(owner_gen, false),
                        )
                        .await;
                    }
                }
            }
            devt = decode_rx.recv() => {
                if let Some(devt) = devt {
                    let current_gen = state.stream_gen.load(Ordering::SeqCst);
                    match devt {
                        DecodeThreadEvent::Position { generation, position_ms } if generation == current_gen => {
                            let _ = evt_tx.send(NativePlayerEvent::PositionChanged { position_ms });
                        }
                        DecodeThreadEvent::Ended { generation, uri } if generation == current_gen => {
                            let _ = evt_tx.send(NativePlayerEvent::EndOfTrack { uri });
                            state.advance_next(true).await;
                        }
                        DecodeThreadEvent::Error { generation, message } if generation == current_gen => {
                            state.stop_stream();
                            state.paused = true;
                            let _ = evt_tx.send(NativePlayerEvent::Error { message });
                            state.schedule_connect_state(connect::REASON_PLAYER_STATE_CHANGED, true);
                        }
                        _ => {}
                    }
                }
            }
            res = closed_rx.changed() => {
                if res.is_err() || *closed_rx.borrow() {
                    let _ = evt_tx.send(NativePlayerEvent::Disconnected {
                        reason: "Spotify dealer disconnected".into(),
                    });
                    break;
                }
            }
            res = ap_closed_rx.changed() => {
                if res.is_err() || *ap_closed_rx.borrow() {
                    let _ = evt_tx.send(NativePlayerEvent::Disconnected {
                        reason: "Spotify AP connection closed".into(),
                    });
                    break;
                }
            }
        }
    }

    state.stop_stream();
    drop(state);
    // Release command sink + ownership BEFORE waiting on network teardown so
    // an abort or slow PutState can never leak non-zero ownership (R2).
    let released = ownership_guard.release_now();
    put_task.abort();
    if released && session.is_valid() {
        let _ = tokio::time::timeout(
            Duration::from_millis(1500),
            session.register_connect_observer_if_idle(),
        )
        .await;
    }
}

fn extract_tracks_from_page(page: &Value, out: &mut Vec<QueueEntry>) {
    let Some(tracks) = page["tracks"].as_array() else {
        return;
    };
    for t in tracks {
        let Some(uri) = t["uri"].as_str() else {
            continue;
        };
        if uri.starts_with("spotify:track:") || uri.starts_with("spotify:episode:") {
            let uid = t["uid"]
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| format!("t{}", out.len()));
            out.push(QueueEntry {
                uri: uri.to_string(),
                uid,
            });
        }
    }
}

fn preferred_formats(bitrate_kbps: u16) -> &'static [i32] {
    match bitrate_kbps {
        96 => &[
            metadata::FMT_OGG_VORBIS_96,
            metadata::FMT_MP3_96,
            metadata::FMT_OGG_VORBIS_160,
            metadata::FMT_MP3_160,
            metadata::FMT_OGG_VORBIS_320,
            metadata::FMT_MP3_320,
        ],
        160 => &[
            metadata::FMT_OGG_VORBIS_160,
            metadata::FMT_MP3_160,
            metadata::FMT_OGG_VORBIS_96,
            metadata::FMT_MP3_96,
            metadata::FMT_OGG_VORBIS_320,
            metadata::FMT_MP3_320,
        ],
        _ => &[
            metadata::FMT_OGG_VORBIS_320,
            metadata::FMT_MP3_320,
            metadata::FMT_OGG_VORBIS_160,
            metadata::FMT_MP3_256,
            metadata::FMT_MP3_160,
            metadata::FMT_OGG_VORBIS_96,
            metadata::FMT_MP3_96,
        ],
    }
}

fn pick_audio_file(files: &[metadata::AudioFile], bitrate_kbps: u16) -> Option<(FileId, bool)> {
    for &fmt in preferred_formats(bitrate_kbps) {
        if let Some(f) = files.iter().find(|f| f.format == Some(fmt))
            && let Some(raw) = f.file_id.as_deref()
            && let Ok(fid) = FileId::from_raw(raw)
        {
            let is_ogg = matches!(
                fmt,
                metadata::FMT_OGG_VORBIS_96
                    | metadata::FMT_OGG_VORBIS_160
                    | metadata::FMT_OGG_VORBIS_320
            );
            return Some((fid, is_ogg));
        }
    }
    None
}

async fn fetch_playable_meta(
    session: &NativeSession,
    uri: &str,
    bitrate_kbps: u16,
) -> Result<LoadedMediaMeta> {
    let parsed = SpotifyUri::from_uri(uri)?;
    let is_episode = matches!(parsed, SpotifyUri::Episode { .. });
    let ext_kind = if is_episode {
        metadata::EXT_EPISODE_V4
    } else {
        metadata::EXT_TRACK_V4
    };
    let req = metadata::BatchedEntityRequest {
        entity_request: vec![metadata::EntityRequest {
            entity_uri: parsed.to_uri(),
            query: vec![metadata::ExtensionQuery {
                extension_kind: ext_kind,
                etag: String::new(),
            }],
        }],
    };
    let resp = session.spclient().get_extended_metadata(&req).await?;
    let raw_value = resp
        .extended_metadata
        .into_iter()
        .flat_map(|arr| arr.extension_data)
        .find_map(|d| d.extension_data.map(|a| a.value))
        .ok_or_else(|| Error::not_found("Spotify returned no metadata for playable item"))?;

    if is_episode {
        let ep = metadata::Episode::decode(raw_value.as_slice())?;
        let (file_id, is_ogg) = pick_audio_file(&ep.audio, bitrate_kbps)
            .ok_or_else(|| Error::not_found("Episode has no playable audio file"))?;
        let artwork_url = best_image_hex(
            ep.cover_image
                .as_ref()
                .map(|g| g.image.as_slice())
                .unwrap_or(&[]),
        );
        let show_name = ep
            .show
            .as_ref()
            .and_then(|s| s.name.clone())
            .unwrap_or_default();
        Ok(LoadedMediaMeta {
            uri: parsed.to_uri(),
            id: parsed.to_id(),
            is_episode: true,
            name: ep.name.unwrap_or_default(),
            subtitle: show_name,
            artists: Vec::new(),
            album: None,
            duration_ms: ep.duration.unwrap_or(0).max(0) as u32,
            artwork_url,
            explicit: ep.explicit.unwrap_or(false),
            file_id,
            track_id: parsed.id(),
            is_ogg,
        })
    } else {
        let track = metadata::Track::decode(raw_value.as_slice())?;
        let (file_id, is_ogg, resolved_track_id) =
            if let Some((fid, ogg)) = pick_audio_file(&track.file, bitrate_kbps) {
                (fid, ogg, parsed.id())
            } else {
                // Check alternative tracks when the primary track has no file for this region.
                let mut found = None;
                for alt in &track.alternative {
                    if let Some((fid, ogg)) = pick_audio_file(&alt.file, bitrate_kbps) {
                        let alt_id = alt
                            .gid
                            .as_deref()
                            .and_then(|g| SpotifyId::from_raw(g).ok())
                            .unwrap_or_else(|| parsed.id());
                        found = Some((fid, ogg, alt_id));
                        break;
                    }
                }
                found.ok_or_else(|| Error::not_found("Track has no playable audio file"))?
            };

        let artists: Vec<(String, String, String)> = track
            .artist
            .iter()
            .filter_map(|a| {
                let id = a.gid.as_deref().and_then(|g| SpotifyId::from_raw(g).ok())?;
                let b62 = id.to_base62();
                Some((
                    b62.clone(),
                    format!("spotify:artist:{b62}"),
                    a.name.clone().unwrap_or_default(),
                ))
            })
            .collect();
        let subtitle = artists
            .iter()
            .map(|a| a.2.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let album = track.album.as_ref().and_then(|alb| {
            let id = alb
                .gid
                .as_deref()
                .and_then(|g| SpotifyId::from_raw(g).ok())?;
            let b62 = id.to_base62();
            Some((
                b62.clone(),
                format!("spotify:album:{b62}"),
                alb.name.clone().unwrap_or_default(),
            ))
        });
        let covers = track
            .album
            .as_ref()
            .map(|a| {
                if !a.cover.is_empty() {
                    a.cover.as_slice()
                } else {
                    a.cover_group
                        .as_ref()
                        .map(|g| g.image.as_slice())
                        .unwrap_or(&[])
                }
            })
            .unwrap_or(&[]);
        Ok(LoadedMediaMeta {
            uri: parsed.to_uri(),
            id: parsed.to_id(),
            is_episode: false,
            name: track.name.unwrap_or_default(),
            subtitle,
            artists,
            album,
            duration_ms: track.duration.unwrap_or(0).max(0) as u32,
            artwork_url: best_image_hex(covers),
            explicit: track.explicit.unwrap_or(false),
            file_id,
            track_id: resolved_track_id,
            is_ogg,
        })
    }
}

fn best_image_hex(images: &[metadata::Image]) -> String {
    images
        .iter()
        .max_by_key(|img| img.width.unwrap_or(0))
        .and_then(|img| img.file_id.as_deref())
        .map(|raw| format!("https://i.scdn.co/image/{}", hex::encode(raw)))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_move_preserves_duplicate_tracks_and_rejects_stale_order() {
        let mut queue = VecDeque::from([
            QueueEntry {
                uri: "spotify:track:duplicate".into(),
                uid: "first".into(),
            },
            QueueEntry {
                uri: "spotify:track:duplicate".into(),
                uid: "second".into(),
            },
            QueueEntry {
                uri: "spotify:track:other".into(),
                uid: "third".into(),
            },
        ]);
        let expected = vec!["first".into(), "second".into(), "third".into()];
        assert!(move_queue_entry(&mut queue, &expected, 1, 0));
        assert!(!move_queue_entry(&mut queue, &expected, 2, 0));
        assert_eq!(
            queue
                .iter()
                .map(|entry| entry.uid.as_str())
                .collect::<Vec<_>>(),
            ["second", "first", "third"]
        );
    }

    #[test]
    fn queue_move_checks_published_ids_and_leaves_unpublished_tail() {
        let mut queue: VecDeque<_> = (0..PUBLISHED_QUEUE_LIMIT + 2)
            .map(|index| QueueEntry {
                uri: "spotify:track:duplicate".into(),
                uid: index.to_string(),
            })
            .collect();
        let expected: Vec<_> = queue
            .iter()
            .take(PUBLISHED_QUEUE_LIMIT)
            .map(|entry| entry.uid.clone())
            .collect();
        let mut invalid = expected.clone();
        invalid[0].clear();
        queue[0].uid.clear();
        assert!(!move_queue_entry(&mut queue, &invalid, 0, 1));
        invalid[0] = invalid[1].clone();
        queue[0].uid = invalid[0].clone();
        assert!(!move_queue_entry(&mut queue, &invalid, 0, 1));
        queue[0].uid = expected[0].clone();
        assert!(move_queue_entry(
            &mut queue,
            &expected,
            PUBLISHED_QUEUE_LIMIT - 1,
            0
        ));
        assert_eq!(
            queue[PUBLISHED_QUEUE_LIMIT].uid,
            PUBLISHED_QUEUE_LIMIT.to_string()
        );
        assert_eq!(
            queue[PUBLISHED_QUEUE_LIMIT + 1].uid,
            (PUBLISHED_QUEUE_LIMIT + 1).to_string()
        );
    }

    #[test]
    fn volume_to_gain_is_monotonic_cubic() {
        assert_eq!(volume_to_gain(0), 0.0);
        assert!((volume_to_gain(65535) - 1.0).abs() < 1e-6);
        let mid = volume_to_gain(32768);
        assert!(
            mid > 0.1 && mid < 0.2,
            "expected ~0.125 cubic midpoint, got {mid}"
        );
        assert!(volume_to_gain(10000) < volume_to_gain(40000));
    }

    #[test]
    fn range_map_merges_sparse_intervals_and_detects_completion() {
        let mut rm = RangeMap::default();
        rm.insert(0, 100);
        rm.insert(500, 1000);
        assert_eq!(rm.available_from(0), 100);
        assert_eq!(rm.available_from(100), 0);
        assert_eq!(rm.available_from(550), 450);
        assert!(!rm.is_complete(1000));

        rm.insert(100, 500);
        assert_eq!(rm.ranges, vec![(0, 1000)]);
        assert!(rm.is_complete(1000));
    }

    #[test]
    fn wait_for_range_serves_buffered_bytes_even_after_cdn_error() {
        let mut rm = RangeMap::default();
        rm.insert(0, 4096);
        let state = Arc::new((
            Mutex::new(DownloadProgress {
                ranges: rm,
                total_len: Some(8192),
                finished: true,
                cancelled: false,
                error: Some("CDN read error".into()),
            }),
            Condvar::new(),
        ));
        assert_eq!(wait_for_range(&state, None, 1024, 1).unwrap(), 3072);
        assert!(wait_for_range(&state, None, 4096, 1).is_err());
    }

    #[test]
    fn context_track_uri_resolves_gid_fallback() {
        let id = SpotifyId::from_base62("2LD2gT7gwAurzdQDQtILds").unwrap();
        let track = transfer::ContextTrack {
            uri: None,
            uid: None,
            gid: Some(id.to_raw().to_vec()),
            metadata: HashMap::new(),
        };
        assert_eq!(
            context_track_uri(track).as_deref(),
            Some("spotify:track:2LD2gT7gwAurzdQDQtILds")
        );
    }

    #[test]
    fn audio_source_decrypts_skips_spotify_ogg_header_and_seeks() {
        let key = [0x42u8; 16];
        let mut plaintext = vec![0u8; 1024];
        // Spotify 0xa7 proprietary header followed by an OggS capture pattern.
        plaintext[..4].copy_from_slice(b"SPOT");
        let ogg_start = SPOTIFY_OGG_HEADER_END as usize;
        plaintext[ogg_start..ogg_start + 4].copy_from_slice(b"OggS");
        for (i, byte) in plaintext[ogg_start + 4..].iter_mut().enumerate() {
            *byte = (i % 251) as u8;
        }

        let mut ciphertext = plaintext.clone();
        let mut enc = Aes128Ctr::new_from_slices(&key, &AUDIO_AESIV).unwrap();
        enc.apply_keystream(&mut ciphertext);

        let dir = std::env::temp_dir().join(format!(
            "spotify-native-audio-test-{}",
            rand::random::<u32>()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("track.enc");
        fs::write(&path, &ciphertext).unwrap();

        let pf = ProgressiveFile::open_cached(path.clone()).unwrap();
        let mut src = SpotifyAudioSource::new(&pf, key, true).unwrap();
        assert_eq!(src.header_skip, SPOTIFY_OGG_HEADER_END);
        assert_eq!(src.byte_len(), Some(1024 - SPOTIFY_OGG_HEADER_END));

        let mut head = [0u8; 16];
        src.read_exact(&mut head).unwrap();
        assert_eq!(&head[..4], b"OggS");
        assert_eq!(&head[..], &plaintext[ogg_start..ogg_start + 16]);

        // Seek relative to End and verify decrypted bytes match.
        let pos = src.seek(SeekFrom::End(-32)).unwrap();
        assert_eq!(pos, (1024 - SPOTIFY_OGG_HEADER_END) - 32);
        let mut tail = vec![0u8; 32];
        src.read_exact(&mut tail).unwrap();
        assert_eq!(&tail[..], &plaintext[1024 - 32..]);

        // Reading at EOF returns 0 cleanly.
        let mut extra = [0u8; 8];
        assert_eq!(src.read(&mut extra).unwrap(), 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn audio_source_keeps_non_ogg_header_intact() {
        let key = [0x19u8; 16];
        let mut plaintext = vec![0xAAu8; 600];
        plaintext[..3].copy_from_slice(b"ID3");

        let mut ciphertext = plaintext.clone();
        let mut enc = Aes128Ctr::new_from_slices(&key, &AUDIO_AESIV).unwrap();
        enc.apply_keystream(&mut ciphertext);

        let dir =
            std::env::temp_dir().join(format!("spotify-native-mp3-test-{}", rand::random::<u32>()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("episode.enc");
        fs::write(&path, &ciphertext).unwrap();

        let pf = ProgressiveFile::open_cached(path).unwrap();
        let mut src = SpotifyAudioSource::new(&pf, key, false).unwrap();
        assert_eq!(src.header_skip, 0);
        assert_eq!(src.byte_len(), Some(600));

        let mut out = [0u8; 3];
        src.read_exact(&mut out).unwrap();
        assert_eq!(&out, b"ID3");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pick_audio_file_respects_bitrate_preference() {
        let mk = |fmt: i32, byte: u8| metadata::AudioFile {
            file_id: Some(vec![byte; 20]),
            format: Some(fmt),
        };
        let files = vec![
            mk(metadata::FMT_OGG_VORBIS_96, 0x01),
            mk(metadata::FMT_OGG_VORBIS_160, 0x02),
            mk(metadata::FMT_OGG_VORBIS_320, 0x03),
        ];
        assert_eq!(pick_audio_file(&files, 96).unwrap().0.0[0], 0x01);
        assert_eq!(pick_audio_file(&files, 160).unwrap().0.0[0], 0x02);
        assert_eq!(pick_audio_file(&files, 320).unwrap().0.0[0], 0x03);
    }

    #[tokio::test]
    #[ignore = "requires live local Spotify credentials in ~/.local/state/omarchy-spotify/credentials.json"]
    async fn live_audio_key_cdn_decrypt_and_vorbis_probe() {
        let home = std::env::var("HOME").expect("HOME set");
        let cred_path = PathBuf::from(home).join(".local/state/omarchy-spotify/credentials.json");
        let raw = fs::read_to_string(&cred_path).expect("read local credentials.json");
        let val: Value = serde_json::from_str(&raw).expect("parse credentials.json");
        let username = val["username"].as_str().expect("username").to_string();
        let auth_type = val["auth_type"].as_i64().expect("auth_type") as i32;
        let auth_data = if let Some(s) = val["auth_data"].as_str() {
            BASE64.decode(s).expect("decode auth_data")
        } else {
            val["auth_data"]
                .as_array()
                .expect("auth_data array")
                .iter()
                .map(|v| v.as_u64().expect("byte") as u8)
                .collect()
        };
        let creds = crate::Credentials {
            username: Some(username),
            auth_type,
            auth_data,
        };
        let dev_id = format!("{:040x}", rand::random::<u128>());
        let session = NativeSession::connect(&creds, dev_id)
            .await
            .expect("NativeSession::connect");

        // Daft Punk - Veridis Quo (public catalog track)
        let meta = fetch_playable_meta(&session, "spotify:track:2LD2gT7gwAurzdQDQtILds", 320)
            .await
            .expect("fetch_playable_meta");
        assert!(meta.is_ogg, "expected Ogg Vorbis 320kbps file");

        let key = session
            .request_audio_key(meta.track_id, meta.file_id)
            .await
            .expect("AP RequestKey / AesKey");
        let storage = session
            .spclient()
            .get_audio_storage(meta.file_id)
            .await
            .expect("spclient storage-resolve");
        let cdn_url = storage
            .cdnurl
            .into_iter()
            .find(|u| u.starts_with("https://"))
            .expect("HTTPS CDN URL");

        let resp = session
            .spclient()
            .http()
            .get(&cdn_url)
            .header(http::header::RANGE, "bytes=0-65535")
            .send()
            .await
            .expect("CDN ranged GET");
        assert!(resp.status().is_success() || resp.status().as_u16() == 206);
        let mut bytes = resp.bytes().await.expect("CDN bytes").to_vec();
        assert!(bytes.len() > SPOTIFY_OGG_HEADER_END as usize + 4);

        let mut cipher = Aes128Ctr::new_from_slices(&key.0, &AUDIO_AESIV).unwrap();
        cipher.apply_keystream(&mut bytes);
        assert_eq!(
            &bytes[SPOTIFY_OGG_HEADER_END as usize..SPOTIFY_OGG_HEADER_END as usize + 4],
            b"OggS",
            "decrypted stream must start with OggS right after Spotify's 0xa7 header"
        );

        let ogg_slice = bytes[SPOTIFY_OGG_HEADER_END as usize..].to_vec();
        let mss = MediaSourceStream::new(Box::new(io::Cursor::new(ogg_slice)), Default::default());
        let mut hint = Hint::new();
        hint.with_extension("ogg");
        let probed = symphonia::default::get_probe()
            .format(
                &hint,
                mss,
                &FormatOptions::default(),
                &MetadataOptions::default(),
            )
            .expect("symphonia Ogg probe");
        let track = probed
            .format
            .default_track()
            .expect("symphonia default audio track");
        assert_eq!(track.codec_params.sample_rate, Some(44_100));
        assert_eq!(track.codec_params.channels.map(|c| c.count()), Some(2));
        session.shutdown();
    }
}
