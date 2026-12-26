pub mod audio_engine;
pub mod lan;
pub mod mpris;
pub mod spotify;
pub mod vault;

/// Attribution retained in every distributed executable (`--licenses`).
pub const LICENSE_NOTICE: &str = r#"# Third-party notices

The native Spotify adapters in `backend/crates/spotify-providers/src/spotify/`
contain code adapted from spotatui commit `2987067afb54f79c79406f3d5fce0e4797d269ae`.
This code is maintained locally; spotatui is not a build or runtime dependency.
Protocol transport, device login, credential vault, audio worker isolation, and
process integration are implemented here.

Source: https://github.com/LargeModGames/spotatui

MIT License

Copyright (c) 2021 Alexander Keliris
Copyright (c) 2025 LargeModGames

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
"#;

/// Reads an HTTP response body with a strict upper bound even when
/// `Content-Length` is missing.
pub async fn response_bytes(
    mut response: reqwest::Response,
    limit: usize,
) -> anyhow::Result<bytes::Bytes> {
    if response
        .content_length()
        .is_some_and(|size| size > limit as u64)
    {
        anyhow::bail!("Spotify response exceeds the size limit");
    }
    let mut body = bytes::BytesMut::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > limit.saturating_sub(body.len()) {
            anyhow::bail!("Spotify response exceeds the size limit");
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body.freeze())
}
