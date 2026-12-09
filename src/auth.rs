//! Google Photos bearer-token refresh from an imported Android account credential.
//!
//! Credentials are treated as secrets: this module never formats or logs their contents.
//! Token-binding aliases are rejected explicitly until their cryptographic flow is ported.

use crate::google_photos::AccessTokenProvider;
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use reqwest::header::{ACCEPT_ENCODING, CONTENT_TYPE, USER_AGENT};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;

const AUTH_ENDPOINT: &str = "https://android.googleapis.com/auth";
const AUTH_TIMEOUT: Duration = Duration::from_secs(60);
const EXPIRY_SKEW_SECONDS: u64 = 60;
const MAX_RESPONSE_BYTES: usize = 64 * 1024;
const PHOTOS_PACKAGE: &str = "com.google.android.apps.photos";

#[derive(Debug, Default)]
struct CachedToken {
    value: Option<String>,
    expires_at: u64,
}

/// Refreshes a Google Photos bearer token from a serialized Android credential.
pub struct GoogleAuthTokenSource {
    client: reqwest::Client,
    form: Vec<(String, String)>,
    android_id: String,
    endpoint: String,
    cache: Mutex<CachedToken>,
}

impl GoogleAuthTokenSource {
    /// Build a token source from the URL-encoded credential stored in Photon.config.
    pub fn new(auth_data: &str, proxy: Option<&str>) -> Result<Self> {
        let mut builder = reqwest::Client::builder()
            .timeout(AUTH_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none());
        if let Some(proxy) = proxy.filter(|value| !value.trim().is_empty()) {
            builder = builder
                .proxy(reqwest::Proxy::all(proxy).context("invalid authentication proxy URL")?);
        }
        let client = builder
            .build()
            .context("create Google authentication client")?;
        Self::with_client(auth_data, client, AUTH_ENDPOINT)
    }

    fn with_client(auth_data: &str, client: reqwest::Client, endpoint: &str) -> Result<Self> {
        let mut form: Vec<(String, String)> = url::form_urlencoded::parse(auth_data.as_bytes())
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        if form.is_empty() {
            bail!("Google account credential is empty or invalid");
        }
        let value = |key: &str| {
            form.iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.as_str())
                .unwrap_or("")
        };
        let android_id = value("androidId").to_owned();
        if android_id.is_empty() {
            bail!("Google account credential is missing androidId");
        }
        for field in ["app", "client_sig", "Email", "Token", "lang", "service"] {
            if value(field).is_empty() {
                bail!("Google account credential is missing {field}");
            }
        }
        if !value("token_binding_alias").is_empty() {
            bail!("this account uses token binding, which is not supported by the Rust client yet");
        }
        form.retain(|(key, _)| {
            key != "it_caveat_types" && key != "assertion_jwt" && key != "token_binding_alias"
        });
        set_form_value(&mut form, "app", PHOTOS_PACKAGE);
        set_form_value(&mut form, "callerPkg", PHOTOS_PACKAGE);

        Ok(Self {
            client,
            form,
            android_id,
            endpoint: endpoint.to_owned(),
            cache: Mutex::new(CachedToken::default()),
        })
    }

    async fn refresh(&self) -> Result<CachedToken> {
        let response = self
            .client
            .post(&self.endpoint)
            .header(ACCEPT_ENCODING, "gzip")
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header("app", PHOTOS_PACKAGE)
            .header("Connection", "Keep-Alive")
            .header("device", &self.android_id)
            .header(
                USER_AGENT,
                "GoogleAuth/1.4 (Pixel XL PQ2A.190205.001); gzip",
            )
            .form(&self.form)
            .send()
            .await
            .context("Google bearer-token refresh request failed")?;

        let status = response.status();
        if !status.is_success() {
            bail!("Google token refresh returned HTTP {status}");
        }
        let mut response = response;
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .context("read Google token response")?
        {
            if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                bail!("Google token response exceeded the size limit");
            }
            bytes.extend_from_slice(&chunk);
        }
        let parsed = parse_auth_response(
            std::str::from_utf8(&bytes).context("Google token response is not UTF-8")?,
        );
        if let Some(code) = parsed.get("Error") {
            bail!("{}", auth_error_message(code));
        }
        let token = parsed
            .get("Auth")
            .filter(|value| !value.is_empty())
            .context("Google authentication response is missing the Auth token")?
            .to_owned();
        let expires_at = parsed
            .get("Expiry")
            .context("Google authentication response is missing Expiry")?
            .parse::<u64>()
            .context("Google authentication response contains an invalid Expiry")?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("system clock predates Unix epoch")?
            .as_secs();
        if expires_at <= now {
            bail!("Google returned an already-expired bearer token");
        }
        Ok(CachedToken {
            value: Some(token),
            expires_at,
        })
    }
}

#[async_trait]
impl AccessTokenProvider for GoogleAuthTokenSource {
    async fn bearer_token(&self) -> Result<String> {
        let mut cache = self.cache.lock().await;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("system clock predates Unix epoch")?
            .as_secs();
        if cache.value.is_none() || cache.expires_at <= now.saturating_add(EXPIRY_SKEW_SECONDS) {
            *cache = self.refresh().await?;
        }
        cache
            .value
            .clone()
            .context("Google authentication cache has no bearer token")
    }

    async fn invalidate(&self) {
        let mut cache = self.cache.lock().await;
        cache.value = None;
        cache.expires_at = 0;
    }
}

fn set_form_value(form: &mut Vec<(String, String)>, key: &str, value: &str) {
    form.retain(|(name, _)| name != key);
    form.push((key.to_owned(), value.to_owned()));
}

fn parse_auth_response(body: &str) -> std::collections::HashMap<String, String> {
    body.lines()
        .filter_map(|line| {
            let line = line.trim();
            let (key, value) = line.split_once('=')?;
            Some((key.trim().to_owned(), value.trim().to_owned()))
        })
        .collect()
}

fn auth_error_message(code: &str) -> String {
    match code {
        "BadAuthentication" => {
            "Google rejected the saved account credential; re-add the account".into()
        }
        "NeedsBrowser" => "Google requires the account to be signed in again".into(),
        "CaptchaRequired" => "Google requires additional account verification".into(),
        "AccountDeleted" | "AccountDisabled" => "the Google account is unavailable".into(),
        "ServiceDisabled" => "Google Photos access is disabled for this account".into(),
        _ => format!("Google authentication failed: {code}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_auth_response_values_with_equals_signs() {
        let parsed = parse_auth_response("Auth=abc==\nExpiry=2000000000\n\n");
        assert_eq!(parsed.get("Auth").map(String::as_str), Some("abc=="));
        assert_eq!(parsed.get("Expiry").map(String::as_str), Some("2000000000"));
    }

    #[test]
    fn maps_common_google_auth_errors_without_exposing_credentials() {
        assert!(auth_error_message("BadAuthentication").contains("re-add"));
        assert!(auth_error_message("NeedsBrowser").contains("signed in again"));
    }

    #[test]
    fn normalizes_auth_form_for_photos_and_removes_legacy_fields() {
        let client = reqwest::Client::new();
        let source = GoogleAuthTokenSource::with_client(
            "androidId=device-123&Email=user%40example.com&Token=secret&app=old&client_sig=sig&lang=en&service=photos&it_caveat_types=x&assertion_jwt=old",
            client,
            "https://auth.invalid",
        ).unwrap();
        assert!(
            source
                .form
                .iter()
                .any(|(k, v)| k == "app" && v == PHOTOS_PACKAGE)
        );
        assert!(
            source
                .form
                .iter()
                .any(|(k, v)| k == "callerPkg" && v == PHOTOS_PACKAGE)
        );
        assert!(
            !source
                .form
                .iter()
                .any(|(k, _)| k == "it_caveat_types" || k == "assertion_jwt")
        );
        assert_eq!(source.android_id, "device-123");
    }

    #[test]
    fn rejects_missing_android_id_and_token_binding_credentials() {
        let client = reqwest::Client::new();
        assert!(
            GoogleAuthTokenSource::with_client(
                "Email=user%40example.com",
                client.clone(),
                "https://auth.invalid"
            )
            .is_err()
        );
        assert!(
            GoogleAuthTokenSource::with_client(
                "androidId=id&app=photos&client_sig=sig&Email=user%40example.com&Token=secret&lang=en&service=photos&token_binding_alias=alias",
                client,
                "https://auth.invalid"
            )
            .is_err()
        );
    }
}
