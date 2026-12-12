//! Bounded, secure HTTP client for the Anvil Scribe v3 API.
//!
//! Security and safety invariants:
//! - Strictly opt-in: never constructs a socket unless the user explicitly connects.
//! - URL scheme guard: allows `https://` or loopback `http://127.0.0.1`, `http://localhost`,
//!   `http://[::1]` only. Refuses non-loopback plaintext `http://`, embedded credentials,
//!   query strings, and fragments on the base URL.
//! - Explicit connect (5s) and read timeouts (10s standard, 60s `/process`), hard 2 MiB
//!   response body cap, and automatic redirects disabled.
//! - Content-free error taxonomy ([`ScribeError`]): never reflects raw server error bodies,
//!   headers, or transcript text into logs or UI messages.

use std::fmt;
use std::io::Read;
use std::net::IpAddr;
use std::time::Duration;

use chrono::DateTime;
use reqwest::StatusCode;
use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use serde::{Deserialize, Deserializer, Serialize};
use url::{Host, Url};

use crate::core::{
    FREEFORM_PROFILE_ID, MemoOrigin, MemoOutput, MemoRecord, ModelProvider, ModelTarget, RouteMode,
    ScribeProfile, TrainingPolicy,
};

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub const STANDARD_READ_TIMEOUT: Duration = Duration::from_secs(10);
pub const PROCESS_READ_TIMEOUT: Duration = Duration::from_secs(60);
pub const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(untagged)]
enum WireTimestamp {
    Integer(u64),
    Iso8601(String),
}

fn deserialize_timestamp_ms<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<WireTimestamp>::deserialize(deserializer)?;
    match value {
        None => Ok(0),
        Some(WireTimestamp::Integer(value)) => Ok(value),
        Some(WireTimestamp::Iso8601(value)) => DateTime::parse_from_rfc3339(&value)
            .ok()
            .and_then(|timestamp| u64::try_from(timestamp.timestamp_millis()).ok())
            .ok_or_else(|| serde::de::Error::custom("invalid timestamp")),
    }
}

fn deserialize_nullable_string<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

/// Content-free error taxonomy for Anvil Scribe v3 HTTP operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScribeError {
    InvalidUrl(&'static str),
    Unavailable,
    Unauthorized,
    Forbidden,
    NotFound,
    Conflict,
    BadRequest,
    TimedOut,
    UnknownOutcome,
    InvalidResponse,
    /// The server durably stored the recording but could not transcribe it.
    StoredMemo(String),
}

impl ScribeError {
    /// Safe, user-facing description that never leaks raw server bodies or user content.
    pub fn user_message(&self) -> &'static str {
        match self {
            Self::InvalidUrl(msg) => msg,
            Self::Unavailable => {
                "Anvil Scribe server is unavailable. Check the URL and server status."
            }
            Self::Unauthorized => {
                "Anvil Scribe server rejected authentication. Check server access settings."
            }
            Self::Forbidden => "This operation is forbidden by the Anvil Scribe server.",
            Self::NotFound => "The requested resource was not found on the Anvil Scribe server.",
            Self::Conflict => {
                "The memo changed on the server. Sync again before sending another edit."
            }
            Self::BadRequest => "The Anvil Scribe server rejected this request as invalid.",
            Self::TimedOut => "The request to the Anvil Scribe server timed out. Try again.",
            Self::UnknownOutcome => {
                "Outcome unknown: the connection dropped or timed out mid-rewrite. Use Reconcile before retrying."
            }
            Self::InvalidResponse => {
                "The Anvil Scribe server returned a malformed or oversized response."
            }
            Self::StoredMemo(_) => "Recording was saved without a transcript.",
        }
    }
}

impl fmt::Display for ScribeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.user_message())
    }
}

impl std::error::Error for ScribeError {}

/// Validates an Anvil Scribe server base URL.
///
/// Allows `https://` for any valid host, or plaintext `http://` strictly for loopback
/// (`127.0.0.1`, `localhost`, `[::1]`). Rejects embedded credentials, query strings,
/// and fragments.
pub fn validate_server_url(raw: &str) -> Result<Url, ScribeError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ScribeError::InvalidUrl(
            "Enter an https:// or loopback http:// Anvil Scribe server URL.",
        ));
    }

    let mut parsed = Url::parse(trimmed).map_err(|_| {
        ScribeError::InvalidUrl("Enter a valid https:// or loopback http:// server URL.")
    })?;

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(ScribeError::InvalidUrl(
            "Server URLs must not contain embedded credentials.",
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(ScribeError::InvalidUrl(
            "Server URLs must not contain query strings or fragments.",
        ));
    }

    let host = parsed.host().ok_or(ScribeError::InvalidUrl(
        "Server URL must include a hostname.",
    ))?;

    match parsed.scheme() {
        "https" => {}
        "http" => {
            if !is_loopback_host(&host) {
                return Err(ScribeError::InvalidUrl(
                    "Plaintext http:// is allowed only for loopback (127.0.0.1, localhost, [::1]). Use https:// for remote servers.",
                ));
            }
        }
        _ => {
            return Err(ScribeError::InvalidUrl(
                "Only https:// or loopback http:// server URLs are supported.",
            ));
        }
    }

    // Normalize trailing slash on path while preserving any explicit base path prefix.
    let clean_path = parsed.path().trim_end_matches('/').to_string();
    parsed.set_path(&clean_path);
    Ok(parsed)
}

fn is_loopback_host(host: &Host<&str>) -> bool {
    match host {
        Host::Domain(domain) => domain.eq_ignore_ascii_case("localhost"),
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => IpAddr::V6(*ip).is_loopback(),
    }
}

// ---------------------------------------------------------------------------
// Remote Anvil Scribe v3 wire DTOs

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct RemoteTarget {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub default: bool,
    /// Optional server display/routing identity. Older Scribe v3 catalogs deliberately
    /// publish only a public target ID, label, detail, and default flag.
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub endpoint_url: String,
    #[serde(default)]
    pub credential_ref: String,
    #[serde(default)]
    pub builtin: bool,
}

impl RemoteTarget {
    pub fn into_model_target(self) -> ModelTarget {
        let provider = if self.provider == "custom" && !self.builtin {
            ModelProvider::Custom
        } else {
            ModelProvider::AnvilServing
        };
        let model = if self.model.trim().is_empty() {
            self.id.clone()
        } else {
            self.model
        };
        ModelTarget {
            id: self.id,
            label: self.label,
            detail: if self.detail.is_empty() {
                "Anvil Serving model target".to_string()
            } else {
                self.detail
            },
            // A target ID is the public routing handle in the minimal v3 catalog.
            // Preserve an explicit server model when supplied, otherwise use that
            // handle for the UI identity and process request.
            model,
            provider,
            endpoint_url: self.endpoint_url,
            credential_ref: self.credential_ref,
            builtin: self.builtin,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct RemoteProfile {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    pub prompt: String,
    #[serde(default)]
    pub builtin: bool,
    #[serde(default, alias = "target")]
    pub default_target: Option<String>,
}

impl RemoteProfile {
    pub fn into_scribe_profile(self) -> ScribeProfile {
        ScribeProfile {
            id: self.id,
            label: self.label,
            description: self.description,
            prompt: self.prompt,
            builtin: self.builtin,
            default_target: self.default_target.filter(|s| !s.trim().is_empty()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct RemoteOutput {
    pub id: String,
    #[serde(default)]
    pub job_id: String,
    #[serde(default)]
    #[serde(alias = "profile")]
    pub profile_id: String,
    #[serde(default)]
    #[serde(alias = "profileLabel")]
    pub profile_label: String,
    #[serde(default)]
    #[serde(alias = "target")]
    pub target_id: String,
    #[serde(default)]
    #[serde(alias = "targetLabel")]
    pub target_label: String,
    #[serde(default)]
    #[serde(alias = "targetModel")]
    pub target_model: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub mode: String,
    /// Server-declared provenance. In particular, a live draft is created from
    /// client-held preview state, not generated from the final uploaded memo.
    #[serde(default)]
    pub source: String,
    #[serde(default, rename = "idempotencyKey", alias = "idempotency_key")]
    pub idempotency_key: String,
    #[serde(default, deserialize_with = "deserialize_nullable_string")]
    pub steering: String,
    pub text: String,
    #[serde(default)]
    #[serde(alias = "transcriptRevision")]
    pub source_revision: u64,
    #[serde(default)]
    #[serde(alias = "steeringRevision")]
    pub steering_revision: u64,
    #[serde(default, rename = "createdAt", alias = "created_at", deserialize_with = "deserialize_timestamp_ms")]
    pub created_at: u64,
}

/// One ephemeral formatted update produced while a microphone recording is active.
/// It is deliberately separate from a stored memo or rewrite output.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct LivePreview {
    #[serde(default)]
    pub transcript: String,
    #[serde(default)]
    pub draft: String,
    #[serde(default)]
    pub model: String,
    #[serde(default, rename = "clientRevision")]
    pub client_revision: u64,
    #[serde(default, rename = "elapsedMs")]
    pub elapsed_ms: u64,
}

fn validate_live_preview(
    preview: LivePreview,
    requested_revision: u64,
    prior_draft: &str,
) -> Result<LivePreview, ScribeError> {
    if preview.client_revision != requested_revision {
        return Err(ScribeError::InvalidResponse);
    }
    // A true silence may preserve the prior draft. Any recognized dictation must carry a
    // non-empty formatted draft so callers never replace a live document with stale emptiness.
    if preview.transcript.trim().is_empty() {
        if preview.draft != prior_draft {
            return Err(ScribeError::InvalidResponse);
        }
    } else if preview.draft.trim().is_empty() {
        return Err(ScribeError::InvalidResponse);
    }
    Ok(preview)
}

impl RemoteOutput {
    /// Converts a server output into a local [`MemoOutput`].
    ///
    /// When `use_local_revisions` is `true` (e.g. fresh output returned from `POST /process`
    /// or recovered via `reconcile_job`), stamps `source_revision` and `steering_revision`
    /// with the caller's local revisions so a memo edited locally before its first remote
    /// rewrite is not falsely flagged as `"Edited since run"`.
    pub fn into_memo_output(
        self,
        fallback_profile_id: &str,
        fallback_profile_label: &str,
        fallback_target_id: &str,
        fallback_target_label: &str,
        fallback_target_model: &str,
        local_source_rev: u64,
        local_steering_rev: u64,
        use_local_revisions: bool,
    ) -> MemoOutput {
        let mode = parse_route_mode(&self.mode, &self.source);
        let client_submitted = mode == RouteMode::ClientSubmittedLiveDraft;
        let profile_id = if self.profile_id.is_empty() {
            fallback_profile_id.to_string()
        } else {
            self.profile_id
        };
        let profile_label = if self.profile_label.is_empty() {
            fallback_profile_label.to_string()
        } else {
            self.profile_label
        };
        let target_id = if self.target_id.is_empty() {
            fallback_target_id.to_string()
        } else {
            self.target_id
        };
        let target_label = if self.target_label.is_empty() {
            if client_submitted {
                target_id.clone()
            } else {
                fallback_target_label.to_string()
            }
        } else {
            self.target_label
        };
        let target_model = if !self.target_model.is_empty() {
            self.target_model
        } else if !self.model.is_empty() {
            self.model.clone()
        } else if client_submitted {
            String::new()
        } else {
            fallback_target_model.to_string()
        };
        let identity = if !self.model.is_empty() {
            self.model
        } else if client_submitted {
            String::new()
        } else {
            target_model.clone()
        };

        let source_revision = if use_local_revisions || self.source_revision == 0 {
            local_source_rev
        } else {
            self.source_revision
        };
        let steering_revision = if use_local_revisions {
            local_steering_rev
        } else {
            self.steering_revision
        };

        MemoOutput {
            draft_handle: format!("remote-{}", self.id),
            job_id: if self.job_id.is_empty() {
                self.id.clone()
            } else {
                self.job_id
            },
            id: self.id,
            profile_id,
            profile_label,
            target_id,
            target_label,
            target_model,
            steering: self.steering,
            mode,
            identity,
            text: self.text,
            source_revision,
            steering_revision,
            created_at: self.created_at,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct RemoteMemo {
    pub id: String,
    #[serde(default)]
    pub origin: String,
    #[serde(default)]
    #[serde(alias = "trainingPolicy")]
    pub training_policy: String,
    #[serde(default, rename = "createdAt", alias = "created_at", deserialize_with = "deserialize_timestamp_ms")]
    pub created_at: u64,
    #[serde(default, rename = "updatedAt", alias = "updated_at", deserialize_with = "deserialize_timestamp_ms")]
    pub updated_at: u64,
    /// `Some(\"\")` is a known empty immutable transcript; `None` is an older response
    /// that omitted it (or explicitly returned null) and may use the editable transcript.
    #[serde(default, alias = "rawTranscript")]
    pub raw_transcript: Option<String>,
    #[serde(default, deserialize_with = "deserialize_nullable_string")]
    pub transcript: String,
    #[serde(default)]
    pub steering: String,
    #[serde(default)]
    #[serde(alias = "selectedProfileId")]
    pub selected_profile_id: String,
    #[serde(default)]
    #[serde(alias = "transcriptRevision")]
    pub revision: u64,
    #[serde(default)]
    pub outputs: Vec<RemoteOutput>,
}

impl RemoteMemo {
    pub fn into_memo_record(self) -> MemoRecord {
        let origin = parse_memo_origin(&self.origin);
        // Fail-closed: Glasses origin OR server-reported excluded_device_terms always enforces exclusion.
        let training_policy = if origin == MemoOrigin::Glasses
            || self.training_policy == "excluded_device_terms"
        {
            TrainingPolicy::ExcludedDeviceTerms
        } else {
            origin.training_policy()
        };
        let raw_transcript = self.raw_transcript.unwrap_or_else(|| self.transcript.clone());
        let selected_profile_id = if self.selected_profile_id.is_empty() {
            FREEFORM_PROFILE_ID.to_string()
        } else {
            self.selected_profile_id
        };
        let rev = self.revision.max(1);
        let outputs: Vec<MemoOutput> = self
            .outputs
            .into_iter()
            .map(|o| {
                o.into_memo_output(
                    &selected_profile_id,
                    "Rewrite",
                    "voice",
                    "Voice LLM",
                    "llm.voice",
                    rev,
                    0,
                    false,
                )
            })
            .collect();
        let active_output_id = outputs.last().map(|o| o.id.clone());

        MemoRecord {
            id: self.id.clone(),
            remote_id: Some(self.id),
            remote_revision: rev,
            origin,
            training_policy,
            created_at: self.created_at,
            updated_at: if self.updated_at > 0 {
                self.updated_at
            } else {
                self.created_at
            },
            raw_transcript,
            transcript: self.transcript,
            steering: self.steering,
            selected_profile_id,
            source_revision: rev,
            steering_revision: 0,
            outputs,
            active_output_id,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct RemoteMemoPage {
    #[serde(default)]
    pub memos: Vec<RemoteMemo>,
    #[serde(default)]
    #[serde(alias = "next")]
    pub next_before: Option<String>,
    #[serde(default)]
    pub has_more: bool,
}

/// Reconciliation outcome returned by `GET /v1/memos/{id}/jobs/{idempotencyKey}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteJobStatus {
    Pending,
    Succeeded {
        output_id: String,
        output: Option<RemoteOutput>,
    },
    Failed {
        status: String,
    },
    NotFound,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum TargetsEnvelope {
    Wrapped { targets: Vec<RemoteTarget> },
    List(Vec<RemoteTarget>),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ProfilesEnvelope {
    Wrapped { profiles: Vec<RemoteProfile> },
    List(Vec<RemoteProfile>),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ProfileEnvelope {
    Wrapped { profile: RemoteProfile },
    Bare(RemoteProfile),
}

impl ProfileEnvelope {
    fn into_profile(self) -> RemoteProfile {
        match self {
            Self::Wrapped { profile } | Self::Bare(profile) => profile,
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum OutputEnvelope {
    Wrapped { output: RemoteOutput },
    Bare(RemoteOutput),
}

impl OutputEnvelope {
    fn into_output(self) -> RemoteOutput {
        match self {
            Self::Wrapped { output } | Self::Bare(output) => output,
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum MemosEnvelope {
    Page(RemoteMemoPage),
    List(Vec<RemoteMemo>),
}

#[derive(Deserialize)]
struct JobStatusDto {
    status: String,
    #[serde(default)]
    #[serde(alias = "outputId")]
    output_id: Option<String>,
    #[serde(default)]
    output: Option<RemoteOutput>,
    #[serde(default)]
    #[serde(alias = "errorStatus")]
    error_status: Option<WireErrorStatus>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum WireErrorStatus {
    Code(u16),
    Text(String),
}

impl WireErrorStatus {
    fn into_status(self) -> String {
        match self {
            Self::Code(code) => code.to_string(),
            Self::Text(status) => status,
        }
    }
}

fn parse_memo_origin(raw: &str) -> MemoOrigin {
    match raw {
        "desktop_mic" => MemoOrigin::DesktopMic,
        "desktop_import" => MemoOrigin::DesktopImport,
        "glasses" => MemoOrigin::Glasses,
        _ => MemoOrigin::DesktopTyped,
    }
}

fn parse_route_mode(mode: &str, source: &str) -> RouteMode {
    if source == "client_submitted_live_draft" || mode == "client_submitted_live_draft" {
        return RouteMode::ClientSubmittedLiveDraft;
    }
    match mode {
        "fixture" => RouteMode::Fixture,
        "personalized" => RouteMode::Personalized,
        _ => RouteMode::Base,
    }
}

pub fn origin_wire_str(origin: MemoOrigin) -> &'static str {
    match origin {
        MemoOrigin::DesktopTyped => "desktop_typed",
        MemoOrigin::DesktopMic => "desktop_mic",
        MemoOrigin::DesktopImport => "desktop_import",
        MemoOrigin::Glasses => "glasses",
    }
}

// ---------------------------------------------------------------------------
// ScribeClient

/// Bounded, blocking Anvil Scribe v3 HTTP client intended to run on a background thread.
#[derive(Clone)]
pub struct ScribeClient {
    base_url: Url,
    auth_bearer: Option<String>,
    standard_client: Client,
    process_client: Client,
}

impl Drop for ScribeClient {
    fn drop(&mut self) {
        if let Some(token) = self.auth_bearer.take() {
            let mut bytes = token.into_bytes();
            bytes.fill(0);
        }
    }
}

impl fmt::Debug for ScribeClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScribeClient")
            .field("base_url", &self.base_url.as_str())
            .field("has_auth", &self.auth_bearer.is_some())
            .finish()
    }
}

impl ScribeClient {
    pub fn new(base_url: &str, auth_bearer: Option<String>) -> Result<Self, ScribeError> {
        Self::with_timeouts(
            base_url,
            auth_bearer,
            CONNECT_TIMEOUT,
            STANDARD_READ_TIMEOUT,
            PROCESS_READ_TIMEOUT,
        )
    }

    pub fn with_timeouts(
        base_url: &str,
        auth_bearer: Option<String>,
        connect_timeout: Duration,
        standard_timeout: Duration,
        process_timeout: Duration,
    ) -> Result<Self, ScribeError> {
        let parsed = validate_server_url(base_url)?;
        let is_loopback = parsed.host().is_some_and(|h| is_loopback_host(&h));

        let build = |read_timeout: Duration| -> Result<Client, ScribeError> {
            let mut builder = Client::builder()
                .redirect(Policy::none())
                .connect_timeout(connect_timeout)
                .timeout(read_timeout);
            if is_loopback {
                builder = builder.no_proxy();
            }
            builder.build().map_err(|_| ScribeError::Unavailable)
        };

        Ok(Self {
            base_url: parsed,
            auth_bearer: auth_bearer.filter(|s| !s.trim().is_empty()),
            standard_client: build(standard_timeout)?,
            process_client: build(process_timeout)?,
        })
    }

    #[allow(dead_code)]
    pub fn base_url_str(&self) -> &str {
        self.base_url.as_str()
    }

    /// Returns a copy of this client configured with an optional Bearer token.
    ///
    /// Zeroes any previous token buffer and the incoming untrimmed buffer before dropping.
    pub fn with_bearer_token(mut self, token: Option<String>) -> Self {
        if let Some(prev) = self.auth_bearer.take() {
            let mut prev_bytes = prev.into_bytes();
            prev_bytes.fill(0);
        }
        self.auth_bearer = token.and_then(|raw| {
            let trimmed = raw.trim().to_string();
            let mut raw_bytes = raw.into_bytes();
            raw_bytes.fill(0);
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        });
        self
    }

    fn endpoint(&self, segments: &[&str]) -> Result<Url, ScribeError> {
        for &seg in segments {
            if seg.is_empty()
                || seg == "."
                || seg == ".."
                || seg.contains('/')
                || seg.contains('\\')
            {
                return Err(ScribeError::BadRequest);
            }
        }
        let mut url = self.base_url.clone();
        {
            let mut path = url
                .path_segments_mut()
                .map_err(|_| ScribeError::InvalidUrl("Invalid server base URL."))?;
            for seg in segments {
                path.push(seg);
            }
        }
        Ok(url)
    }

    fn attach_auth(&self, mut req: RequestBuilder) -> RequestBuilder {
        if let Some(ref token) = self.auth_bearer {
            if let Ok(mut val) = HeaderValue::from_str(&format!("Bearer {token}")) {
                val.set_sensitive(true);
                req = req.header(AUTHORIZATION, val);
            }
        }
        req
    }

    fn read_bounded_body(response: Response, is_process: bool) -> Result<Vec<u8>, ScribeError> {
        let mut buf = Vec::new();
        let mut limited = response.take((MAX_RESPONSE_BYTES + 1) as u64);
        limited.read_to_end(&mut buf).map_err(|_| {
            if is_process {
                ScribeError::UnknownOutcome
            } else {
                ScribeError::Unavailable
            }
        })?;
        if buf.len() > MAX_RESPONSE_BYTES {
            return Err(if is_process {
                ScribeError::UnknownOutcome
            } else {
                ScribeError::InvalidResponse
            });
        }
        Ok(buf)
    }

    fn map_transport_err(err: reqwest::Error, is_process: bool) -> ScribeError {
        if err.is_connect() {
            return ScribeError::Unavailable;
        }
        if err.is_timeout() {
            return if is_process {
                ScribeError::UnknownOutcome
            } else {
                ScribeError::TimedOut
            };
        }
        if is_process {
            ScribeError::UnknownOutcome
        } else {
            ScribeError::Unavailable
        }
    }

    fn map_status(status: StatusCode, is_process: bool) -> Result<(), ScribeError> {
        if status.is_success() {
            return Ok(());
        }
        Err(match status {
            StatusCode::UNAUTHORIZED => ScribeError::Unauthorized,
            StatusCode::FORBIDDEN => ScribeError::Forbidden,
            StatusCode::NOT_FOUND => ScribeError::NotFound,
            StatusCode::CONFLICT => ScribeError::Conflict,
            StatusCode::BAD_REQUEST
            | StatusCode::PAYLOAD_TOO_LARGE
            | StatusCode::UNPROCESSABLE_ENTITY => ScribeError::BadRequest,
            StatusCode::GATEWAY_TIMEOUT | StatusCode::REQUEST_TIMEOUT => {
                if is_process {
                    ScribeError::UnknownOutcome
                } else {
                    ScribeError::TimedOut
                }
            }
            s if s.is_redirection() => ScribeError::InvalidResponse,
            _ => {
                if is_process && status.is_server_error() {
                    ScribeError::UnknownOutcome
                } else {
                    ScribeError::Unavailable
                }
            }
        })
    }

    fn send_json<T: for<'de> Deserialize<'de>>(
        &self,
        req: RequestBuilder,
        is_process: bool,
    ) -> Result<T, ScribeError> {
        let resp = self
            .attach_auth(req)
            .send()
            .map_err(|e| Self::map_transport_err(e, is_process))?;
        Self::map_status(resp.status(), is_process)?;
        let bytes = Self::read_bounded_body(resp, is_process)?;
        serde_json::from_slice(&bytes).map_err(|_| {
            if is_process {
                ScribeError::UnknownOutcome
            } else {
                ScribeError::InvalidResponse
            }
        })
    }

    fn send_empty(&self, req: RequestBuilder) -> Result<(), ScribeError> {
        let resp = self
            .attach_auth(req)
            .send()
            .map_err(|e| Self::map_transport_err(e, false))?;
        Self::map_status(resp.status(), false)?;
        let _ = Self::read_bounded_body(resp, false)?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Endpoints

    /// `GET /healthz`
    pub fn healthz(&self) -> Result<(), ScribeError> {
        let url = self.endpoint(&["healthz"])?;
        self.send_empty(self.standard_client.get(url))
    }

    /// `GET /v1/memos/targets`
    pub fn list_targets(&self) -> Result<Vec<RemoteTarget>, ScribeError> {
        let url = self.endpoint(&["v1", "memos", "targets"])?;
        let env: TargetsEnvelope = self.send_json(self.standard_client.get(url), false)?;
        let mut targets = match env {
            TargetsEnvelope::Wrapped { targets } => targets,
            TargetsEnvelope::List(targets) => targets,
        };
        // Use the declared default for initial setup. Explicit choices remain
        // selected even when a later catalog omits them.
        targets.sort_by_key(|target| !target.default);
        Ok(targets)
    }

    /// `GET /v1/memos/profiles`
    pub fn list_profiles(&self) -> Result<Vec<RemoteProfile>, ScribeError> {
        let url = self.endpoint(&["v1", "memos", "profiles"])?;
        let env: ProfilesEnvelope = self.send_json(self.standard_client.get(url), false)?;
        Ok(match env {
            ProfilesEnvelope::Wrapped { profiles } => profiles,
            ProfilesEnvelope::List(profiles) => profiles,
        })
    }

    /// `POST /v1/memos/profiles`
    pub fn create_profile(
        &self,
        label: &str,
        description: &str,
        prompt: &str,
        default_target: Option<&str>,
    ) -> Result<RemoteProfile, ScribeError> {
        #[derive(Serialize)]
        struct Body<'a> {
            label: &'a str,
            description: &'a str,
            prompt: &'a str,
            #[serde(rename = "target")]
            default_target: Option<&'a str>,
        }
        let url = self.endpoint(&["v1", "memos", "profiles"])?;
        self.send_json::<ProfileEnvelope>(
            self.standard_client
                .post(url)
                .header(CONTENT_TYPE, "application/json")
                .json(&Body {
                    label,
                    description,
                    prompt,
                    default_target,
                }),
            false,
        )
        .map(ProfileEnvelope::into_profile)
    }

    /// `PUT /v1/memos/profiles/{id}`
    pub fn update_profile(
        &self,
        id: &str,
        label: &str,
        description: &str,
        prompt: &str,
        default_target: Option<&str>,
    ) -> Result<RemoteProfile, ScribeError> {
        #[derive(Serialize)]
        struct Body<'a> {
            label: &'a str,
            description: &'a str,
            prompt: &'a str,
            #[serde(rename = "target")]
            default_target: Option<&'a str>,
        }
        let url = self.endpoint(&["v1", "memos", "profiles", id])?;
        let response = self.send_json::<ProfileEnvelope>(
            self.standard_client
                .put(url)
                .header(CONTENT_TYPE, "application/json")
                .json(&Body {
                    label,
                    description,
                    prompt,
                    default_target,
                }),
            false,
        )?;
        let saved = response.into_profile();
        if saved.id != id || saved.builtin {
            return Err(ScribeError::InvalidResponse);
        }
        Ok(saved)
    }

    /// `DELETE /v1/memos/profiles/{id}`
    pub fn delete_profile(&self, id: &str) -> Result<(), ScribeError> {
        let url = self.endpoint(&["v1", "memos", "profiles", id])?;
        self.send_empty(self.standard_client.delete(url))
    }

    /// `PATCH /v1/memos/profiles/{id}/target`
    pub fn set_profile_target(
        &self,
        profile_id: &str,
        target_id: Option<&str>,
    ) -> Result<(), ScribeError> {
        #[derive(Serialize)]
        struct Body<'a> {
            #[serde(rename = "target")]
            default_target: Option<&'a str>,
        }
        let url = self.endpoint(&["v1", "memos", "profiles", profile_id, "target"])?;
        self.send_empty(
            self.standard_client
                .patch(url)
                .header(CONTENT_TYPE, "application/json")
                .json(&Body {
                    default_target: target_id,
                }),
        )
    }

    /// `GET /v1/memos?limit=...(&before=...)`
    pub fn list_memos(
        &self,
        limit: usize,
        before: Option<&str>,
    ) -> Result<RemoteMemoPage, ScribeError> {
        let mut url = self.endpoint(&["v1", "memos"])?;
        {
            let mut qp = url.query_pairs_mut();
            qp.append_pair("limit", &limit.to_string());
            if let Some(cursor) = before {
                qp.append_pair("before", cursor);
            }
        }
        let env: MemosEnvelope = self.send_json(self.standard_client.get(url), false)?;
        Ok(match env {
            MemosEnvelope::Page(mut page) => {
                page.has_more |= page.next_before.is_some();
                page
            }
            MemosEnvelope::List(memos) => RemoteMemoPage {
                memos,
                next_before: None,
                has_more: false,
            },
        })
    }

    /// `GET /v1/memos/{id}`
    pub fn get_memo(&self, memo_id: &str) -> Result<RemoteMemo, ScribeError> {
        let url = self.endpoint(&["v1", "memos", memo_id])?;
        self.send_json(self.standard_client.get(url), false)
    }

    /// `POST /v1/memos` (JSON `application/json`, e.g. `origin: "desktop_typed"`)
    pub fn create_text_memo(
        &self,
        transcript: &str,
        origin: &str,
    ) -> Result<RemoteMemo, ScribeError> {
        #[derive(Serialize)]
        struct Body<'a> {
            transcript: &'a str,
            origin: &'a str,
        }
        let url = self.endpoint(&["v1", "memos"])?;
        self.send_json(
            self.standard_client
                .post(url)
                .header(CONTENT_TYPE, "application/json")
                .json(&Body { transcript, origin }),
            false,
        )
    }

    /// `PATCH /v1/memos/{id}/transcript`
    pub fn update_transcript(
        &self,
        memo_id: &str,
        transcript: &str,
        expected_revision: u64,
    ) -> Result<RemoteMemo, ScribeError> {
        #[derive(Serialize)]
        struct Body<'a> {
            transcript: &'a str,
            #[serde(rename = "expectedRevision")]
            expected_revision: u64,
        }
        let url = self.endpoint(&["v1", "memos", memo_id, "transcript"])?;
        self.send_json(
            self.standard_client
                .patch(url)
                .header(CONTENT_TYPE, "application/json")
                .json(&Body {
                    transcript,
                    expected_revision,
                }),
            false,
        )
    }

    /// `POST /v1/memos/{id}/process` with `Idempotency-Key` header.
    pub fn process_memo(
        &self,
        memo_id: &str,
        profile_id: &str,
        target_id: &str,
        steering: &str,
        expected_revision: u64,
        idempotency_key: &str,
    ) -> Result<RemoteOutput, ScribeError> {
        #[derive(Serialize)]
        struct Body<'a> {
            #[serde(rename = "profile")]
            profile_id: &'a str,
            #[serde(rename = "target")]
            target_id: &'a str,
            steering: &'a str,
            #[serde(rename = "expectedRevision")]
            expected_revision: u64,
        }
        let url = self.endpoint(&["v1", "memos", memo_id, "process"])?;
        let idem_header = HeaderName::from_static("idempotency-key");
        let idem_val =
            HeaderValue::from_str(idempotency_key).map_err(|_| ScribeError::BadRequest)?;
        self.send_json::<OutputEnvelope>(
            self.process_client
                .post(url)
                .header(CONTENT_TYPE, "application/json")
                .header(idem_header, idem_val)
                .json(&Body {
                    profile_id,
                    target_id,
                    steering,
                    expected_revision,
                }),
            true,
        )
        .map(OutputEnvelope::into_output)
    }

    /// `POST /v1/memos/{id}/live-draft` persists a completed client preview beside raw audio.
    pub fn save_live_draft(
        &self,
        memo_id: &str,
        profile_id: &str,
        target_id: &str,
        steering: &str,
        draft: &str,
        expected_revision: u64,
        client_revision: u64,
        idempotency_key: &str,
    ) -> Result<RemoteOutput, ScribeError> {
        #[derive(Serialize)]
        struct Body<'a> {
            #[serde(rename = "profile")]
            profile_id: &'a str,
            #[serde(rename = "target")]
            target_id: &'a str,
            steering: &'a str,
            draft: &'a str,
            #[serde(rename = "expectedRevision")]
            expected_revision: u64,
            #[serde(rename = "clientRevision")]
            client_revision: u64,
        }
        let url = self.endpoint(&["v1", "memos", memo_id, "live-draft"])?;
        let idem_header = HeaderName::from_static("idempotency-key");
        let idem_val =
            HeaderValue::from_str(idempotency_key).map_err(|_| ScribeError::BadRequest)?;
        self.send_json::<OutputEnvelope>(
            self.process_client
                .post(url)
                .header(CONTENT_TYPE, "application/json")
                .header(idem_header, idem_val)
                .json(&Body {
                    profile_id,
                    target_id,
                    steering,
                    draft,
                    expected_revision,
                    client_revision,
                }),
            true,
        )
        .map(OutputEnvelope::into_output)
    }

    /// `GET /v1/memos/{id}/jobs/{idempotencyKey}`
    pub fn reconcile_job(
        &self,
        memo_id: &str,
        idempotency_key: &str,
    ) -> Result<RemoteJobStatus, ScribeError> {
        let url = self.endpoint(&["v1", "memos", memo_id, "jobs", idempotency_key])?;
        let resp = self
            .attach_auth(self.standard_client.get(url))
            .send()
            .map_err(|e| Self::map_transport_err(e, false))?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(RemoteJobStatus::NotFound);
        }
        Self::map_status(resp.status(), false)?;
        let bytes = Self::read_bounded_body(resp, false)?;
        let dto: JobStatusDto =
            serde_json::from_slice(&bytes).map_err(|_| ScribeError::InvalidResponse)?;
        match dto.status.as_str() {
            "pending" | "running" => Ok(RemoteJobStatus::Pending),
            "succeeded" | "completed" => {
                let output_id = dto
                    .output_id
                    .or_else(|| dto.output.as_ref().map(|o| o.id.clone()))
                    .unwrap_or_default();
                Ok(RemoteJobStatus::Succeeded {
                    output_id,
                    output: dto.output,
                })
            }
            "not_found" => Ok(RemoteJobStatus::NotFound),
            "failed" => Ok(RemoteJobStatus::Failed {
                status: dto
                    .error_status
                    .map(WireErrorStatus::into_status)
                    .unwrap_or_else(|| "failed".to_string()),
            }),
            _ => Err(ScribeError::InvalidResponse),
        }
    }

    /// `DELETE /v1/memos/{id}`
    pub fn delete_memo(&self, memo_id: &str) -> Result<(), ScribeError> {
        let url = self.endpoint(&["v1", "memos", memo_id])?;
        self.send_empty(self.standard_client.delete(url))
    }

    /// `DELETE /v1/memos/{id}/outputs/{outputId}`
    pub fn delete_output(&self, memo_id: &str, output_id: &str) -> Result<(), ScribeError> {
        let url = self.endpoint(&["v1", "memos", memo_id, "outputs", output_id])?;
        self.send_empty(self.standard_client.delete(url))
    }

    /// `POST /v1/memos/preview` with one disjoint audio segment and the visible draft.
    /// The service stores neither the audio nor this ephemeral draft.
    pub fn preview_audio(
        &self,
        filename: &str,
        content_type: &str,
        audio_bytes: &[u8],
        profile_id: &str,
        target_id: &str,
        steering: &str,
        prior_draft: &str,
        client_revision: u64,
    ) -> Result<LivePreview, ScribeError> {
        let revision = client_revision.to_string();
        let (header_ct, body) = build_audio_multipart(
            filename,
            content_type,
            audio_bytes,
            &[
                ("profile", profile_id),
                ("target", target_id),
                ("steering", steering),
                ("priorDraft", prior_draft),
                ("clientRevision", &revision),
            ],
        )?;
        let url = self.endpoint(&["v1", "memos", "preview"])?;
        let preview = self.send_json(
            // A formatted preview may invoke the server's bounded live rewrite. It has
            // the same allowed duration as `/process`, while response semantics remain
            // non-mutating preview semantics (`is_process = false` below).
            self.process_client
                .post(url)
                .header(CONTENT_TYPE, header_ct)
                .body(body),
            false,
        )?;
        validate_live_preview(preview, client_revision, prior_draft)
    }

    /// `POST /v1/memos` (`multipart/form-data`, parts `audio`, `durationMs`, `origin`).
    ///
    /// Uploads a captured microphone recording (`MemoOrigin::DesktopMic`) or imported
    /// WAV/Ogg file (`MemoOrigin::DesktopImport`) for server transcription.
    pub fn upload_audio_memo(
        &self,
        filename: &str,
        content_type: &str,
        audio_bytes: &[u8],
        duration_ms: u32,
        origin: MemoOrigin,
    ) -> Result<RemoteMemo, ScribeError> {
        let duration_str = duration_ms.to_string();
        let origin_str = origin_wire_str(origin);
        let (header_ct, body) = build_audio_multipart(
            filename,
            content_type,
            audio_bytes,
            &[("durationMs", &duration_str), ("origin", origin_str)],
        )?;
        let url = self.endpoint(&["v1", "memos"])?;
        let response = self.attach_auth(self.process_client.post(url).header(CONTENT_TYPE, header_ct).body(body))
            .send().map_err(|error| Self::map_transport_err(error, false))?;
        if matches!(response.status(), StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE) {
            #[derive(Deserialize)] struct Stored { id: String }
            let body = Self::read_bounded_body(response, false)?;
            if let Ok(stored) = serde_json::from_slice::<Stored>(&body) {
                if !stored.id.is_empty()
                    && !stored.id.contains('/')
                    && !stored.id.contains('\\')
                    && stored.id != "."
                    && stored.id != ".."
                {
                    return Err(ScribeError::StoredMemo(stored.id));
                }
            }
            return Err(ScribeError::Unavailable);
        }
        Self::map_status(response.status(), false)?;
        let bytes = Self::read_bounded_body(response, false)?;
        serde_json::from_slice(&bytes).map_err(|_| ScribeError::InvalidResponse)
    }
}

fn sanitize_multipart_filename(raw: &str, content_type: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("").trim();
    let cleaned: String = base
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' '))
        .take(96)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        if content_type == "audio/ogg" {
            "audio.ogg".to_string()
        } else {
            "audio.wav".to_string()
        }
    } else {
        trimmed.to_string()
    }
}

/// Builds a pure-Rust RFC 2046 `multipart/form-data` body for Anvil Scribe audio endpoints.
fn build_audio_multipart(
    filename: &str,
    content_type: &str,
    audio_bytes: &[u8],
    extra_fields: &[(&str, &str)],
) -> Result<(String, Vec<u8>), ScribeError> {
    if audio_bytes.is_empty() {
        return Err(ScribeError::BadRequest);
    }
    if content_type != "audio/wav" && content_type != "audio/ogg" {
        return Err(ScribeError::BadRequest);
    }
    let safe_filename = sanitize_multipart_filename(filename, content_type);
    let boundary = format!("anvil-scribe-{}", uuid::Uuid::new_v4().simple());

    let mut body = Vec::with_capacity(audio_bytes.len() + 512);
    // Audio file part
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!(
            "Content-Disposition: form-data; name=\"audio\"; filename=\"{safe_filename}\"\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(format!("Content-Type: {content_type}\r\n\r\n").as_bytes());
    body.extend_from_slice(audio_bytes);
    body.extend_from_slice(b"\r\n");

    // Additional text fields
    for (name, value) in extra_fields {
        if name.contains(['\r', '\n', '"']) {
            return Err(ScribeError::BadRequest);
        }
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
        );
        body.extend_from_slice(value.as_bytes());
        body.extend_from_slice(b"\r\n");
    }

    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    let header_ct = format!("multipart/form-data; boundary={boundary}");
    Ok((header_ct, body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    struct ParsedHttpReq {
        method: String,
        target: String,
        headers: HashMap<String, String>,
        body: String,
        raw_body: Vec<u8>,
    }

    fn read_http_request(stream: &mut std::net::TcpStream) -> Option<ParsedHttpReq> {
        let mut reader = BufReader::new(stream.try_clone().ok()?);
        let mut request_line = String::new();
        if reader.read_line(&mut request_line).ok()? == 0 {
            return None;
        }
        let mut parts = request_line.split_whitespace();
        let method = parts.next()?.to_string();
        let target = parts.next()?.to_string();

        let mut headers = HashMap::new();
        let mut content_len = 0usize;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).ok()?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                break;
            }
            if let Some((k, v)) = trimmed.split_once(':') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim().to_string();
                if key == "content-length" {
                    content_len = val.parse().unwrap_or(0);
                }
                headers.insert(key, val);
            }
        }

        let mut body_bytes = vec![0u8; content_len];
        if content_len > 0 {
            reader.read_exact(&mut body_bytes).ok()?;
        }
        let body = String::from_utf8_lossy(&body_bytes).to_string();

        Some(ParsedHttpReq {
            method,
            target,
            headers,
            body,
            raw_body: body_bytes,
        })
    }

    fn write_http_response(stream: &mut std::net::TcpStream, status: &str, body: &str) {
        let resp = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(resp.as_bytes());
        let _ = stream.flush();
    }

    fn spawn_mock_server<F>(max_requests: usize, handler: F) -> (String, thread::JoinHandle<()>)
    where
        F: Fn(&ParsedHttpReq, &mut std::net::TcpStream) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://127.0.0.1:{}", addr.port());
        let handler = Arc::new(handler);

        let handle = thread::spawn(move || {
            for _ in 0..max_requests {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                if let Some(req) = read_http_request(&mut stream) {
                    handler(&req, &mut stream);
                }
            }
        });
        (base_url, handle)
    }

    #[test]
    fn url_scheme_guard_enforces_https_or_loopback_only() {
        // Accepted URLs
        assert!(validate_server_url("https://scribe.example.test").is_ok());
        assert!(validate_server_url("https://scribe.example.test/api/").is_ok());
        assert!(validate_server_url("http://127.0.0.1:8787").is_ok());
        assert!(validate_server_url("http://localhost:8787").is_ok());
        assert!(validate_server_url("http://[::1]:8787").is_ok());

        // Rejected URLs: plaintext non-loopback, embedded credentials, query/fragment, bad scheme
        assert!(validate_server_url("http://scribe.example.test").is_err());
        assert!(validate_server_url("https://user:pass@scribe.example.test").is_err());
        assert!(validate_server_url("https://scribe.example.test?foo=bar").is_err());
        assert!(validate_server_url("https://scribe.example.test#frag").is_err());
        assert!(validate_server_url("ftp://scribe.example.test").is_err());
        assert!(validate_server_url("   ").is_err());
    }

    #[test]
    fn hermetic_loopback_health_targets_profiles_and_memos() {
        let (base_url, handle) = spawn_mock_server(4, |req, stream| match (req.method.as_str(), req.target.as_str()) {
            ("GET", "/healthz") => write_http_response(stream, "200 OK", r#"{"ok":true}"#),
            ("GET", "/v1/memos/targets") => write_http_response(
                stream,
                "200 OK",
                r#"{"targets":[{"id":"voice","label":"Voice LLM","detail":"Fast","model":"llm.voice","provider":"anvil-serving","builtin":true}]}"#,
            ),
            ("GET", "/v1/memos/profiles") => write_http_response(
                stream,
                "200 OK",
                r#"{"profiles":[{"id":"email","label":"Email","description":"Polished","prompt":"Rewrite","builtin":true,"default_target":"voice"}]}"#,
            ),
            ("GET", "/v1/memos?limit=25") => write_http_response(
                stream,
                "200 OK",
                r#"{"memos":[{"id":"m-1","origin":"glasses","training_policy":"excluded_device_terms","created_at":100,"updated_at":110,"transcript":"Glasses note","revision":2,"outputs":[]}],"has_more":false}"#,
            ),
            _ => write_http_response(stream, "404 Not Found", "{}"),
        });

        let client = ScribeClient::new(&base_url, None).expect("client");
        client.healthz().expect("healthz ok");

        let targets = client.list_targets().expect("targets ok");
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].model, "llm.voice");

        let profiles = client.list_profiles().expect("profiles ok");
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].default_target.as_deref(), Some("voice"));

        let page = client.list_memos(25, None).expect("memos ok");
        assert_eq!(page.memos.len(), 1);
        let memo_rec = page.memos[0].clone().into_memo_record();
        assert_eq!(memo_rec.origin, MemoOrigin::Glasses);
        assert!(memo_rec.is_training_excluded());

        handle.join().unwrap();
    }

    #[test]
    fn minimal_catalog_target_uses_public_id_when_model_is_omitted() {
        let (base_url, handle) = spawn_mock_server(1, |req, stream| match req.target.as_str() {
            "/v1/memos/targets" => write_http_response(
                stream,
                "200 OK",
                r#"{"targets":[{"id":"other","label":"Other","detail":"Other target","default":false},{"id":"speech-live","label":"Speech live","detail":"Speech input and rewrite","default":true}]}"#,
            ),
            _ => write_http_response(stream, "404 Not Found", "{}"),
        });

        let client = ScribeClient::new(&base_url, None).expect("client");
        let target = client
            .list_targets()
            .expect("minimal target catalog is accepted")
            .into_iter()
            .next()
            .expect("declared default target")
            .into_model_target();

        assert_eq!(target.id, "speech-live");
        assert_eq!(target.model, "speech-live");

        handle.join().unwrap();
    }

    #[test]
    fn failed_job_receipt_accepts_numeric_error_status() {
        let (base_url, handle) = spawn_mock_server(2, |req, stream| match req.target.as_str() {
            "/v1/memos/m-1/jobs/failed-job" => write_http_response(
                stream,
                "200 OK",
                r#"{"status":"failed","errorStatus":502}"#,
            ),
            "/v1/memos/m-1/jobs/failed-job-text" => write_http_response(
                stream,
                "200 OK",
                r#"{"status":"failed","errorStatus":"gateway_failed"}"#,
            ),
            _ => write_http_response(stream, "404 Not Found", "{}"),
        });

        let client = ScribeClient::new(&base_url, None).expect("client");
        assert_eq!(
            client.reconcile_job("m-1", "failed-job"),
            Ok(RemoteJobStatus::Failed {
                status: "502".to_string(),
            })
        );
        assert_eq!(
            client.reconcile_job("m-1", "failed-job-text"),
            Ok(RemoteJobStatus::Failed {
                status: "gateway_failed".to_string(),
            })
        );

        handle.join().unwrap();
    }

    #[test]
    fn v3_camel_case_memo_and_output_shapes_preserve_revisions_and_timestamps() {
        let memo: RemoteMemo = serde_json::from_str(
            r#"{"id":"m-1","origin":"desktop_import","trainingPolicy":"non_training_default","createdAt":"2026-01-02T03:04:05Z","rawTranscript":"Original fictional phrase","transcript":"Edited fictional phrase","transcriptRevision":4,"outputs":[{"id":"out-1","profile":"tasks","profileLabel":"Task list","target":"speech-live","mode":"base","model":"speech-live","transcriptRevision":4,"text":"- [ ] Fictional task","createdAt":"2026-01-02T03:04:06+00:00"}]}"#,
        )
        .expect("v3 memo is accepted");
        assert_eq!(memo.revision, 4);
        assert!(memo.created_at > 0);
        assert_eq!(memo.outputs[0].target_id, "speech-live");
        assert_eq!(memo.outputs[0].source_revision, 4);
        assert!(memo.outputs[0].created_at > memo.created_at);

        let retained: RemoteMemo = serde_json::from_str(
            r#"{"id":"m-2","origin":"desktop_import","createdAt":null,"rawTranscript":null,"transcript":null,"transcriptRevision":1,"outputs":[]}"#,
        )
        .expect("retained capture summary is accepted");
        assert_eq!(retained.created_at, 0);
        assert_eq!(retained.raw_transcript, None);
        assert!(retained.transcript.is_empty());

        let empty_raw: RemoteMemo = serde_json::from_str(
            r#"{"id":"m-3","rawTranscript":"","transcript":"An edited silent memo","transcriptRevision":1,"outputs":[]}"#,
        )
        .expect("an explicit empty raw transcript is accepted");
        assert_eq!(empty_raw.into_memo_record().raw_transcript, "");

        let output: OutputEnvelope = serde_json::from_str(
            r#"{"output":{"id":"out-2","profile":"tasks","target":"speech-live","model":"speech-live","steering":null,"text":"- [ ] Fictional task","transcriptRevision":4,"createdAt":"2026-01-02T03:04:06Z"}}"#,
        )
        .expect("v3 process envelope is accepted");
        let output = output.into_output();
        assert_eq!(output.target_id, "speech-live");

        let live_output: RemoteOutput = serde_json::from_str(
            r#"{"id":"out-live","source":"client_submitted_live_draft","mode":"client_submitted_live_draft","text":"- [ ] Fictional task"}"#,
        )
        .expect("live draft output is accepted");
        let hydrated_live_output = live_output.into_memo_output(
            "tasks", "Tasks", "speech-live", "Speech", "invented-model", 1, 0, false,
        );
        assert_eq!(hydrated_live_output.mode, RouteMode::ClientSubmittedLiveDraft);
        assert_eq!(hydrated_live_output.target_id, "speech-live");
        assert_eq!(hydrated_live_output.target_label, "speech-live");
        assert!(hydrated_live_output.target_model.is_empty());
        assert!(hydrated_live_output.identity.is_empty());
        assert_eq!(output.source_revision, 4);
        assert!(output.steering.is_empty());
    }

    #[test]
    fn hermetic_loopback_memo_lifecycle_conflict_process_reconcile_and_deletes() {
        let seen_idem = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_idem_srv = Arc::clone(&seen_idem);

        let (base_url, handle) = spawn_mock_server(9, move |req, stream| {
            match (req.method.as_str(), req.target.as_str()) {
                ("POST", "/v1/memos") => {
                    assert!(req.body.contains("desktop_typed"));
                    write_http_response(
                        stream,
                        "201 Created",
                        r#"{"id":"srv-m1","origin":"desktop_typed","transcript":"Hello world","revision":1,"created_at":1000,"updated_at":1000,"outputs":[]}"#,
                    );
                }
                ("PATCH", "/v1/memos/srv-m1/transcript") => {
                    if req.body.contains("\"expectedRevision\":99") {
                        write_http_response(stream, "409 Conflict", r#"{"error":"stale_rev"}"#);
                    } else {
                        write_http_response(
                            stream,
                            "200 OK",
                            r#"{"id":"srv-m1","origin":"desktop_typed","transcript":"Hello updated","revision":2,"created_at":1000,"updated_at":1005,"outputs":[]}"#,
                        );
                    }
                }
                ("POST", "/v1/memos/srv-m1/process") => {
                    if let Some(key) = req.headers.get("idempotency-key") {
                        seen_idem_srv.lock().unwrap().push(key.clone());
                    }
                    write_http_response(
                        stream,
                        "200 OK",
                        r#"{"id":"out-7","job_id":"job-7","profile_id":"email","profile_label":"Email","target_id":"voice","target_label":"Voice LLM","target_model":"llm.voice","model":"llm.voice","mode":"base","text":"Subject: Hello\n\nHi,\n\nHello updated.\n\nBest,","source_revision":2,"steering_revision":0,"created_at":1010}"#,
                    );
                }
                ("GET", "/v1/memos/srv-m1/jobs/idem-ok") => write_http_response(
                    stream,
                    "200 OK",
                    r#"{"status":"succeeded","output_id":"out-7"}"#,
                ),
                ("GET", "/v1/memos/srv-m1/jobs/idem-pending") => {
                    write_http_response(stream, "200 OK", r#"{"status":"pending"}"#);
                }
                ("GET", "/v1/memos/srv-m1/jobs/idem-missing") => {
                    write_http_response(stream, "404 Not Found", "{}");
                }
                ("DELETE", "/v1/memos/srv-m1/outputs/out-7") => {
                    write_http_response(stream, "204 No Content", "");
                }
                ("PATCH", "/v1/memos/profiles/email/target") => {
                    assert!(req.body.contains("primary"));
                    write_http_response(stream, "200 OK", r#"{"ok":true}"#);
                }
                _ => write_http_response(stream, "404 Not Found", "{}"),
            }
        });

        let client = ScribeClient::new(&base_url, None).expect("client");

        let created = client
            .create_text_memo("Hello world", "desktop_typed")
            .expect("create memo");
        assert_eq!(created.id, "srv-m1");

        // 409 Conflict check
        let conflict = client.update_transcript("srv-m1", "Stale", 99);
        assert_eq!(conflict, Err(ScribeError::Conflict));

        // Valid update_transcript
        let updated = client
            .update_transcript("srv-m1", "Hello updated", 1)
            .expect("update transcript");
        assert_eq!(updated.revision, 2);

        // process_memo sends Idempotency-Key header
        let out = client
            .process_memo("srv-m1", "email", "voice", "", 2, "idem-ok")
            .expect("process memo");
        assert_eq!(out.id, "out-7");
        assert_eq!(out.model, "llm.voice");
        assert_eq!(seen_idem.lock().unwrap().as_slice(), &["idem-ok"]);

        // Reconcile variants: Succeeded, Pending, NotFound
        assert_eq!(
            client.reconcile_job("srv-m1", "idem-ok").unwrap(),
            RemoteJobStatus::Succeeded {
                output_id: "out-7".into(),
                output: None
            }
        );
        assert_eq!(
            client.reconcile_job("srv-m1", "idem-pending").unwrap(),
            RemoteJobStatus::Pending
        );
        assert_eq!(
            client.reconcile_job("srv-m1", "idem-missing").unwrap(),
            RemoteJobStatus::NotFound
        );

        // Delete output + set profile target
        client
            .delete_output("srv-m1", "out-7")
            .expect("delete output");
        client
            .set_profile_target("email", Some("primary"))
            .expect("set profile target");

        handle.join().unwrap();
    }

    #[test]
    fn hermetic_loopback_dropped_connection_and_timeout_map_without_leaking_body() {
        let (base_url, handle) = spawn_mock_server(2, |req, stream| {
            match req.target.as_str() {
                "/v1/memos/m-drop/process" => {
                    // Simulate mid-flight drop with sensitive text never returned in ScribeError
                    drop(stream.shutdown(std::net::Shutdown::Both));
                }
                "/healthz" => {
                    // Sleep longer than fast test timeout to verify TimedOut mapping
                    thread::sleep(Duration::from_millis(260));
                    write_http_response(stream, "200 OK", r#"{"secret":"never-shown"}"#);
                }
                _ => write_http_response(stream, "500 Internal Server Error", "internal_secret_body"),
            }
        });

        let client = ScribeClient::with_timeouts(
            &base_url,
            None,
            Duration::from_secs(2),
            Duration::from_millis(120),
            Duration::from_millis(200),
        )
        .expect("client");

        let drop_err = client
            .process_memo("m-drop", "email", "voice", "", 1, "idem-drop")
            .expect_err("must fail with UnknownOutcome");
        assert_eq!(drop_err, ScribeError::UnknownOutcome);
        assert!(!drop_err.user_message().contains("m-drop"));

        let timeout_err = client.healthz().expect_err("must time out");
        assert_eq!(timeout_err, ScribeError::TimedOut);
        assert!(!timeout_err.user_message().contains("never-shown"));

        handle.join().unwrap();
    }

    #[test]
    fn profile_update_requires_the_requested_custom_profile() {
        let (base_url, handle) = spawn_mock_server(2, |req, stream| {
            let body = match req.target.as_str() {
                "/v1/memos/profiles/first" => {
                    r#"{"profile":{"id":"other","label":"Other","prompt":"Old"}}"#
                }
                "/v1/memos/profiles/second" => {
                    r#"{"id":"second","label":"Reserved","prompt":"Old","builtin":true}"#
                }
                _ => panic!("unexpected profile"),
            };
            write_http_response(stream, "200 OK", body);
        });
        let client = ScribeClient::new(&base_url, None).expect("client");
        for id in ["first", "second"] {
            assert_eq!(
                client.update_profile(id, "Edited", "", "New", None),
                Err(ScribeError::InvalidResponse),
            );
        }
        handle.join().unwrap();
    }

    #[test]
    fn hermetic_loopback_profile_crud_delete_memo_and_redirect_refusal() {
        let (base_url, handle) = spawn_mock_server(5, |req, stream| {
            match (req.method.as_str(), req.target.as_str()) {
                ("POST", "/v1/memos/profiles") => write_http_response(
                    stream,
                    "201 Created",
                    r#"{"id":"standup","label":"Standup","description":"Daily","prompt":"Bullets","builtin":false,"default_target":"voice"}"#,
                ),
                ("PUT", "/v1/memos/profiles/standup") => write_http_response(
                    stream,
                    "200 OK",
                    r#"{"id":"standup","label":"Daily Standup","description":"Updated","prompt":"3 bullets","builtin":false,"default_target":"primary"}"#,
                ),
                ("DELETE", "/v1/memos/profiles/standup") => {
                    write_http_response(stream, "204 No Content", "");
                }
                ("DELETE", "/v1/memos/srv-m1") => {
                    write_http_response(stream, "204 No Content", "");
                }
                ("GET", "/healthz") => {
                    let resp = "HTTP/1.1 302 Found\r\nLocation: https://other.example.test/healthz\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                }
                _ => write_http_response(stream, "404 Not Found", "{}"),
            }
        });

        let client = ScribeClient::new(&base_url, None).expect("client");

        let created = client
            .create_profile("Standup", "Daily", "Bullets", Some("voice"))
            .expect("create profile");
        assert_eq!(created.id, "standup");

        let updated = client
            .update_profile("standup", "Daily Standup", "Updated", "3 bullets", Some("primary"))
            .expect("update profile");
        assert_eq!(updated.label, "Daily Standup");
        assert_eq!(updated.default_target.as_deref(), Some("primary"));

        client.delete_profile("standup").expect("delete profile");
        client.delete_memo("srv-m1").expect("delete memo");

        // Automatic redirects must be refused (no credential/header leakage)
        assert_eq!(client.healthz(), Err(ScribeError::InvalidResponse));

        handle.join().unwrap();
    }

    #[test]
    fn path_segment_guard_rejects_traversal_and_empty_ids_without_network() {
        let client = ScribeClient::new("http://127.0.0.1:9", None).expect("client");
        assert_eq!(client.delete_memo(".."), Err(ScribeError::BadRequest));
        assert_eq!(client.delete_memo("."), Err(ScribeError::BadRequest));
        assert_eq!(client.delete_memo(""), Err(ScribeError::BadRequest));
        assert_eq!(client.delete_memo("a/b"), Err(ScribeError::BadRequest));
        assert_eq!(client.delete_output("m1", ".."), Err(ScribeError::BadRequest));
        assert_eq!(client.delete_output("m1", "x\\y"), Err(ScribeError::BadRequest));
        assert_eq!(
            client.set_profile_target("..", Some("voice")),
            Err(ScribeError::BadRequest)
        );
    }

    #[test]
    fn malformed_process_200_maps_to_unknown_outcome_while_read_maps_to_invalid_response() {
        let (base_url, handle) = spawn_mock_server(2, |req, stream| match req.target.as_str() {
            "/v1/memos/m1/process" => {
                // Server returned 200 OK (may have committed) with malformed JSON
                write_http_response(stream, "200 OK", "{truncated_json");
            }
            "/v1/memos/targets" => {
                write_http_response(stream, "200 OK", "{not_json");
            }
            _ => write_http_response(stream, "404 Not Found", "{}"),
        });

        let client = ScribeClient::new(&base_url, None).expect("client");
        assert_eq!(
            client.process_memo("m1", "email", "voice", "", 1, "idem-bad-json"),
            Err(ScribeError::UnknownOutcome)
        );
        assert_eq!(client.list_targets(), Err(ScribeError::InvalidResponse));

        handle.join().unwrap();
    }

    #[test]
    fn hermetic_loopback_multipart_preview_and_audio_upload() {
        let wav_bytes = crate::audio::encode_pcm16_wav(&[120i16, -240, 360, -480]);
        let expected_wav = wav_bytes.clone();

        let (base_url, handle) = spawn_mock_server(4, move |req, stream| {
            if req.method == "POST" && req.target == "/v1/memos/srv-mic-1/live-draft" {
                assert_eq!(
                    req.headers.get("idempotency-key").map(String::as_str),
                    Some("live-preview-test")
                );
                assert!(req.body.contains("\"draft\":\"- [ ] Updated task\""));
                assert!(req.body.contains("\"clientRevision\":7"));
                write_http_response(
                    stream,
                    "200 OK",
                    r#"{"output":{"id":"out-live-1","text":"- [ ] Updated task","mode":"client_submitted_live_draft"}}"#,
                );
                return;
            }
            let ct = req
                .headers
                .get("content-type")
                .cloned()
                .unwrap_or_default();
            assert!(
                ct.starts_with("multipart/form-data; boundary=anvil-scribe-"),
                "unexpected content-type: {ct}"
            );
            let boundary = ct
                .split("boundary=")
                .nth(1)
                .expect("boundary")
                .to_string();
            assert_eq!(
                req.headers.get("authorization").map(String::as_str),
                Some("Bearer synthetic-test-token")
            );
            assert!(
                req.raw_body
                    .windows(expected_wav.len())
                    .any(|w| w == expected_wav.as_slice()),
                "multipart body missing exact WAV bytes"
            );
            assert!(
                req.body
                    .ends_with(&format!("--{boundary}--\r\n")),
                "missing closing multipart boundary"
            );

            match (req.method.as_str(), req.target.as_str()) {
                ("POST", "/v1/memos/preview") => {
                    assert!(req.body.contains("name=\"audio\"; filename=\"preview.wav\""));
                    assert!(req.body.contains("Content-Type: audio/wav\r\n\r\n"));
                    assert!(req.body.contains("name=\"profile\"\r\n\r\ntasks\r\n"));
                    assert!(req.body.contains("name=\"target\"\r\n\r\nvoice\r\n"));
                    assert!(req.body.contains("name=\"priorDraft\"\r\n\r\n- [ ] Earlier task\r\n"));
                    assert!(req.body.contains("name=\"clientRevision\"\r\n\r\n7\r\n"));
                    write_http_response(
                        stream,
                        "200 OK",
                        r#"{"transcript":"Live preview voice note","draft":"- [ ] Updated task","model":"test","clientRevision":7,"elapsedMs":23}"#,
                    );
                }
                ("POST", "/v1/memos") if req.body.contains("desktop_mic") => {
                    assert!(req.body.contains("name=\"audio\"; filename=\"recording.wav\""));
                    assert!(req.body.contains("name=\"durationMs\"\r\n\r\n2400\r\n"));
                    assert!(req.body.contains("name=\"origin\"\r\n\r\ndesktop_mic\r\n"));
                    write_http_response(
                        stream,
                        "201 Created",
                        r#"{
                            "id":"srv-mic-1",
                            "origin":"desktop_mic",
                            "training_policy":"eligible_personal_voice",
                            "created_at":1700000010000,
                            "updated_at":1700000010000,
                            "raw_transcript":"Captured mic transcript",
                            "transcript":"Captured mic transcript",
                            "revision":1,
                            "outputs":[]
                        }"#,
                    );
                }
                ("POST", "/v1/memos") if req.body.contains("desktop_import") => {
                    assert!(req.body.contains("name=\"audio\"; filename=\"clip.wav\""));
                    assert!(req.body.contains("name=\"durationMs\"\r\n\r\n1500\r\n"));
                    assert!(req.body.contains("name=\"origin\"\r\n\r\ndesktop_import\r\n"));
                    write_http_response(
                        stream,
                        "201 Created",
                        r#"{
                            "id":"srv-imp-1",
                            "origin":"desktop_import",
                            "training_policy":"eligible_personal_voice",
                            "created_at":1700000011000,
                            "updated_at":1700000011000,
                            "raw_transcript":"Imported file transcript",
                            "transcript":"Imported file transcript",
                            "revision":1,
                            "outputs":[]
                        }"#,
                    );
                }
                _ => write_http_response(stream, "404 Not Found", "{}"),
            }
        });

        let client = ScribeClient::new(&base_url, None)
            .expect("client")
            .with_bearer_token(Some("synthetic-test-token".to_string()));

        let preview = client
            .preview_audio(
                "preview.wav",
                "audio/wav",
                &wav_bytes,
                "tasks",
                "voice",
                "Keep corrections.",
                "- [ ] Earlier task",
                7,
            )
            .expect("preview");
        assert_eq!(preview.transcript, "Live preview voice note");
        assert_eq!(preview.draft, "- [ ] Updated task");
        assert_eq!(preview.client_revision, 7);

        let mic_memo = client
            .upload_audio_memo(
                "recording.wav",
                "audio/wav",
                &wav_bytes,
                2400,
                MemoOrigin::DesktopMic,
            )
            .expect("mic upload");
        assert_eq!(mic_memo.id, "srv-mic-1");
        assert_eq!(mic_memo.origin, "desktop_mic");
        let saved = client
            .save_live_draft(
                "srv-mic-1",
                "tasks",
                "voice",
                "",
                "- [ ] Updated task",
                1,
                7,
                "live-preview-test",
            )
            .expect("save live draft");
        assert_eq!(saved.id, "out-live-1");

        let nested_name = ["folder", "clip.wav"].join("/");
        let import_memo = client
            .upload_audio_memo(
                &nested_name,
                "audio/wav",
                &wav_bytes,
                1500,
                MemoOrigin::DesktopImport,
            )
            .expect("import upload");
        assert_eq!(import_memo.id, "srv-imp-1");
        assert_eq!(import_memo.origin, "desktop_import");
        let win_name = ["folder", "clip.wav"].join("\\");
        assert_eq!(
            sanitize_multipart_filename(&win_name, "audio/wav"),
            "clip.wav"
        );

        // Invalid content-type or empty bytes fail locally with BadRequest without network.
        assert_eq!(
            client.preview_audio("bad.mp3", "audio/mpeg", &wav_bytes, "tasks", "voice", "", "", 1),
            Err(ScribeError::BadRequest)
        );
        assert_eq!(
            client.upload_audio_memo("empty.wav", "audio/wav", &[], 0, MemoOrigin::DesktopMic),
            Err(ScribeError::BadRequest)
        );

        handle.join().unwrap();
    }

    #[test]
    fn stored_upload_failure_exposes_only_a_valid_recovery_memo_id() {
        let wav = crate::audio::encode_pcm16_wav(&[120i16, -120]);
        let (base_url, handle) = spawn_mock_server(1, |request, stream| {
            assert_eq!(request.method, "POST");
            assert_eq!(request.target, "/v1/memos");
            write_http_response(stream, "502 Bad Gateway", r#"{"id":"stored-memo-1"}"#);
        });
        let client = ScribeClient::new(&base_url, None).expect("client");
        assert_eq!(
            client.upload_audio_memo("recording.wav", "audio/wav", &wav, 1, MemoOrigin::DesktopMic),
            Err(ScribeError::StoredMemo("stored-memo-1".to_string()))
        );
        handle.join().unwrap();

        let (base_url, handle) = spawn_mock_server(1, |_, stream| {
            write_http_response(stream, "503 Service Unavailable", r#"{"id":"not/a-memo"}"#);
        });
        let client = ScribeClient::new(&base_url, None).expect("client");
        assert_eq!(
            client.upload_audio_memo("recording.wav", "audio/wav", &wav, 1, MemoOrigin::DesktopMic),
            Err(ScribeError::Unavailable)
        );
        handle.join().unwrap();
    }

    #[test]
    fn formatted_preview_rejects_wrong_revision_and_stale_empty_draft() {
        let preview = |transcript: &str, draft: &str, revision| LivePreview {
            transcript: transcript.to_string(), draft: draft.to_string(), model: String::new(),
            client_revision: revision, elapsed_ms: 0,
        };
        assert_eq!(validate_live_preview(preview("words", "- [ ] item", 2), 3, ""), Err(ScribeError::InvalidResponse));
        assert_eq!(validate_live_preview(preview("words", "", 3), 3, ""), Err(ScribeError::InvalidResponse));
        assert_eq!(validate_live_preview(preview("", "stale", 3), 3, "prior"), Err(ScribeError::InvalidResponse));
        assert!(validate_live_preview(preview("", "prior", 3), 3, "prior").is_ok());
    }
}
