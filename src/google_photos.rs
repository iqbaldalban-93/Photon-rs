//! HTTP transport for Photon’s Google Photos upload protocol.

use crate::photos_protocol;
use crate::upload::{ProgressCallback, UploadApi, UploadProgress};
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use futures_util::StreamExt;
use reqwest::header::{ACCEPT_ENCODING, ACCEPT_LANGUAGE, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::io::ReaderStream;

const UPLOAD_TOKEN_ENDPOINT: &str =
    "https://photos.googleapis.com/data/upload/uploadmedia/interactive";
const HASH_CHECK_ENDPOINT: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/5084965799730810217";
const CREATE_MEDIA_ITEMS_ENDPOINT: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/16538846908252377752";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// Supplies bearer tokens without coupling the HTTP client to a particular sign-in flow.
#[async_trait]
pub trait AccessTokenProvider: Send + Sync {
    async fn bearer_token(&self) -> Result<String>;
    async fn invalidate(&self);
}

pub struct GooglePhotosClient {
    client: reqwest::Client,
    tokens: Arc<dyn AccessTokenProvider>,
    language: String,
    user_agent: String,
    upload_endpoint: String,
}

impl GooglePhotosClient {
    /// Construct a client using the selected account in Photon configuration.
    pub fn from_config(
        config: &crate::config::Config,
        language: impl Into<String>,
    ) -> Result<Self> {
        let credential = config
            .selected_credential()
            .context("no credential found for the selected Google account")?;
        let tokens = Arc::new(crate::auth::GoogleAuthTokenSource::new(
            credential,
            Some(&config.proxy),
        )?);
        Self::new(Some(&config.proxy), tokens, language)
    }

    pub fn new(
        proxy: Option<&str>,
        tokens: Arc<dyn AccessTokenProvider>,
        language: impl Into<String>,
    ) -> Result<Self> {
        let language = language.into();
        let user_agent = format!(
            "com.google.android.apps.photos/49029607 (Linux; U; Android 9; {}; Pixel XL; Build/PQ2A.190205.001; Cronet/127.0.6510.5) (gzip)",
            if language.is_empty() {
                "en_US"
            } else {
                &language
            }
        );
        let mut builder = reqwest::Client::builder().timeout(REQUEST_TIMEOUT);
        if let Some(proxy) = proxy.filter(|value| !value.trim().is_empty()) {
            builder = builder.proxy(reqwest::Proxy::all(proxy).context("invalid HTTP proxy URL")?);
        }
        let client = builder
            .build()
            .context("create Google Photos HTTP client")?;
        Ok(Self {
            client,
            tokens,
            language: if language.is_empty() {
                "en_US".into()
            } else {
                language
            },
            user_agent,
            upload_endpoint: UPLOAD_TOKEN_ENDPOINT.to_owned(),
        })
    }

    async fn authenticated_request(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<reqwest::Response> {
        let token = self
            .tokens
            .bearer_token()
            .await
            .context("get Google Photos bearer token")?;
        let response = request
            .header(ACCEPT_ENCODING, "gzip")
            .header(ACCEPT_LANGUAGE, &self.language)
            .header(USER_AGENT, &self.user_agent)
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .send()
            .await
            .context("Google Photos request failed")?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            self.tokens.invalidate().await;
        }
        Ok(response)
    }

    async fn proto_request(
        &self,
        endpoint: &str,
        body: Vec<u8>,
        extensions: bool,
    ) -> Result<Vec<u8>> {
        let mut request = self
            .client
            .post(endpoint)
            .header(CONTENT_TYPE, "application/x-protobuf")
            .body(body);
        if extensions {
            request = request
                .header("x-goog-ext-173412678-bin", "CgcIAhClARgC")
                .header("x-goog-ext-174067345-bin", "CgIIAg==");
        }
        let response = self.authenticated_request(request).await?;
        read_success(response).await
    }
}

impl GooglePhotosClient {
    /// Retrieve album metadata from the authenticated Google Photos library.
    pub async fn list_albums(&self) -> Result<Vec<crate::albums::AlbumInfo>> {
        let response = self
            .proto_request(
                photos_protocol::LIBRARY_STATE_ENDPOINT,
                photos_protocol::library_state_request(),
                true,
            )
            .await?;
        Ok(crate::albums::parse_library_state_albums(&response)?)
    }

    /// Create an album and optionally attach its first batch of media.
    pub async fn create_album(&self, name: &str, media_keys: &[String]) -> Result<String> {
        let timestamp = chrono::Utc::now().timestamp();
        let body = photos_protocol::create_album_request(name, media_keys, timestamp);
        let response = self
            .proto_request(photos_protocol::CREATE_ALBUM_ENDPOINT, body, true)
            .await?;
        let key = photos_protocol::parse_create_album_response(&response)?;
        if key.is_empty() {
            bail!("Google Photos did not return an album key");
        }
        Ok(key)
    }

    /// Delete an album.
    pub async fn delete_album(&self, album_key: &str) -> Result<()> {
        if album_key.trim().is_empty() {
            bail!("album key cannot be empty");
        }
        let body = photos_protocol::delete_album_request(album_key);
        let _ = self
            .proto_request(photos_protocol::DELETE_ALBUM_ENDPOINT, body, true)
            .await?;
        Ok(())
    }

    /// Rename an album.
    pub async fn rename_album(&self, album_key: &str, new_name: &str) -> Result<()> {
        if album_key.trim().is_empty() {
            bail!("album key cannot be empty");
        }
        if new_name.trim().is_empty() {
            bail!("album name cannot be empty");
        }
        let body = photos_protocol::rename_album_request(album_key, new_name);
        let _ = self
            .proto_request(photos_protocol::RENAME_ALBUM_ENDPOINT, body, true)
            .await?;
        Ok(())
    }

    /// Add media to an existing album.
    pub async fn add_media_to_album(&self, album_key: &str, media_keys: &[String]) -> Result<()> {
        self.mutate_album_media(album_key, media_keys, false).await
    }

    /// Remove media from an existing album.
    pub async fn remove_media_from_album(
        &self,
        album_key: &str,
        media_keys: &[String],
    ) -> Result<()> {
        self.mutate_album_media(album_key, media_keys, true).await
    }

    async fn mutate_album_media(
        &self,
        album_key: &str,
        media_keys: &[String],
        remove: bool,
    ) -> Result<()> {
        if album_key.trim().is_empty() {
            bail!("album key cannot be empty");
        }
        if media_keys.is_empty() {
            bail!("no media keys provided");
        }
        let timestamp = chrono::Utc::now().timestamp();
        let body = photos_protocol::album_media_request(album_key, media_keys, timestamp, remove);
        let _ = self
            .proto_request(photos_protocol::ADD_MEDIA_TO_ALBUM_ENDPOINT, body, true)
            .await?;
        Ok(())
    }
}

#[async_trait]
impl UploadApi for GooglePhotosClient {
    async fn find_remote_media_by_hash(&self, sha1: &[u8]) -> Result<Option<String>> {
        let body = photos_protocol::hash_check_request(sha1);
        let response = self.proto_request(HASH_CHECK_ENDPOINT, body, false).await?;
        Ok(photos_protocol::parse_hash_check_response(&response)?)
    }

    async fn get_upload_token(&self, sha1_base64: &str, file_size: i64) -> Result<String> {
        let body = photos_protocol::upload_token_request(file_size);
        let request = self
            .client
            .post(UPLOAD_TOKEN_ENDPOINT)
            .header(CONTENT_TYPE, "application/x-protobuf")
            .header("X-Goog-Hash", format!("sha1={sha1_base64}"))
            .header("X-Upload-Content-Length", file_size.to_string())
            .body(body);
        let response = self.authenticated_request(request).await?;
        let response = ensure_success(response).await?;
        let token = response
            .headers()
            .get("X-GUploader-UploadID")
            .context("Google Photos response missing X-GUploader-UploadID")?
            .to_str()
            .context("Google Photos returned an invalid upload token header")?
            .to_owned();
        Ok(token)
    }

    async fn upload_file(
        &self,
        path: &Path,
        upload_token: &str,
        progress: Option<ProgressCallback>,
    ) -> Result<Vec<u8>> {
        const MAX_RETRIES: u32 = 3;
        const INITIAL_BACKOFF: Duration = Duration::from_secs(1);
        const MAX_BACKOFF: Duration = Duration::from_secs(30);

        let metadata = tokio::fs::metadata(path)
            .await
            .with_context(|| format!("read upload file metadata: {}", path.display()))?;
        let file_size = metadata.len();

        for attempt in 1..=MAX_RETRIES + 1 {
            if attempt > 1 {
                let exponent = attempt - 2;
                let delay = INITIAL_BACKOFF
                    .checked_mul(1_u32 << exponent)
                    .unwrap_or(MAX_BACKOFF)
                    .min(MAX_BACKOFF);
                tokio::time::sleep(delay).await;
            }

            if let Some(callback) = &progress {
                callback(UploadProgress {
                    phase: "uploading".into(),
                    message: "Uploading media bytes".into(),
                    bytes_uploaded: 0,
                    bytes_total: file_size,
                    attempt,
                });
            }

            let file = tokio::fs::File::open(path)
                .await
                .with_context(|| format!("open upload file: {}", path.display()))?;
            let progress_callback = progress.clone();
            let mut bytes_uploaded = 0_u64;
            let mut last_progress = Instant::now();
            let stream = ReaderStream::new(file).map(move |chunk| {
                if let Ok(bytes) = &chunk {
                    bytes_uploaded = bytes_uploaded.saturating_add(bytes.len() as u64);
                    if last_progress.elapsed() >= Duration::from_millis(100) {
                        last_progress = Instant::now();
                        if let Some(callback) = &progress_callback {
                            callback(UploadProgress {
                                phase: "uploading".into(),
                                message: "Uploading media bytes".into(),
                                bytes_uploaded: bytes_uploaded.min(file_size),
                                bytes_total: file_size,
                                attempt,
                            });
                        }
                    }
                }
                chunk
            });

            let token = self
                .tokens
                .bearer_token()
                .await
                .context("get Google Photos bearer token")?;
            let request = self
                .client
                .put(&self.upload_endpoint)
                .query(&[("upload_id", upload_token)])
                .header("Content-Length", file_size)
                .header(ACCEPT_ENCODING, "gzip")
                .header(ACCEPT_LANGUAGE, &self.language)
                .header(USER_AGENT, &self.user_agent)
                .header(AUTHORIZATION, format!("Bearer {token}"))
                .body(reqwest::Body::wrap_stream(stream));

            let response = match request.send().await {
                Ok(response) => response,
                Err(_error) if attempt <= MAX_RETRIES => continue,
                Err(error) => return Err(error).context("Google Photos upload request failed"),
            };

            if response.status() == reqwest::StatusCode::UNAUTHORIZED {
                self.tokens.invalidate().await;
            }
            if !response.status().is_success() {
                let status = response.status();
                let retryable = is_retryable_upload_status(status);
                if retryable && attempt <= MAX_RETRIES {
                    continue;
                }
                let body = response.text().await.unwrap_or_default();
                bail!("Google Photos upload returned HTTP {status}: {body}");
            }

            let bytes = response
                .bytes()
                .await
                .context("read Google Photos upload response")?
                .to_vec();
            if let Some(callback) = &progress {
                callback(UploadProgress {
                    phase: "uploading".into(),
                    message: "Media bytes sent".into(),
                    bytes_uploaded: file_size,
                    bytes_total: file_size,
                    attempt,
                });
            }
            return Ok(bytes);
        }

        unreachable!("upload retry loop always returns on the final attempt")
    }

    async fn commit_upload(
        &self,
        finalize_token: &[u8],
        file_name: &str,
        sha1: &[u8],
        upload_timestamp: i64,
    ) -> Result<String> {
        let body = photos_protocol::commit_request(
            finalize_token,
            file_name,
            sha1,
            upload_timestamp,
            photos_protocol::DEFAULT_MODEL,
            3,
        );
        let response = self
            .proto_request(CREATE_MEDIA_ITEMS_ENDPOINT, body, true)
            .await?;
        let media_key = photos_protocol::parse_commit_response(&response)?;
        if media_key.is_empty() {
            bail!("Google Photos did not return a media key");
        }
        Ok(media_key)
    }
}

fn is_retryable_upload_status(status: reqwest::StatusCode) -> bool {
    status.is_server_error()
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status == reqwest::StatusCode::REQUEST_TIMEOUT
}

async fn ensure_success(response: reqwest::Response) -> Result<reqwest::Response> {
    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        bail!("Google Photos returned HTTP {status}: {body}");
    }
    Ok(response)
}

async fn read_success(response: reqwest::Response) -> Result<Vec<u8>> {
    Ok(ensure_success(response).await?.bytes().await?.to_vec())
}

#[cfg(test)]
mod upload_retry_tests {
    use super::*;

    #[tokio::test]
    async fn retries_transient_upload_response_and_reopens_file() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for status in [503, 200] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut byte = [0_u8; 1];
                while !request.ends_with(b"\r\n\r\n") {
                    stream.read_exact(&mut byte).await.unwrap();
                    request.push(byte[0]);
                }
                let headers = String::from_utf8_lossy(&request);
                let content_length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                let mut body = vec![0; content_length];
                stream.read_exact(&mut body).await.unwrap();
                let response_body = if status == 200 {
                    b"finalize-token".as_slice()
                } else {
                    b""
                };
                let reason = if status == 200 {
                    "OK"
                } else {
                    "Service Unavailable"
                };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    response_body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
                stream.write_all(response_body).await.unwrap();
            }
        });

        struct StaticToken;
        #[async_trait]
        impl AccessTokenProvider for StaticToken {
            async fn bearer_token(&self) -> Result<String> {
                Ok("test-token".into())
            }
            async fn invalidate(&self) {}
        }

        let mut client = GooglePhotosClient::new(None, Arc::new(StaticToken), "en_US").unwrap();
        client.upload_endpoint = format!("http://{address}/upload");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("retry.jpg");
        tokio::fs::write(&path, b"small image payload")
            .await
            .unwrap();

        let response = client.upload_file(&path, "upload-id", None).await.unwrap();
        assert_eq!(response, b"finalize-token");
        server.await.unwrap();
    }
    #[test]
    fn retries_only_transient_upload_statuses() {
        assert!(is_retryable_upload_status(
            reqwest::StatusCode::INTERNAL_SERVER_ERROR
        ));
        assert!(is_retryable_upload_status(reqwest::StatusCode::BAD_GATEWAY));
        assert!(is_retryable_upload_status(
            reqwest::StatusCode::TOO_MANY_REQUESTS
        ));
        assert!(is_retryable_upload_status(
            reqwest::StatusCode::REQUEST_TIMEOUT
        ));
        assert!(!is_retryable_upload_status(
            reqwest::StatusCode::UNAUTHORIZED
        ));
        assert!(!is_retryable_upload_status(
            reqwest::StatusCode::BAD_REQUEST
        ));
        assert!(!is_retryable_upload_status(reqwest::StatusCode::NOT_FOUND));
    }
}
