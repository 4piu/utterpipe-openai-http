use std::{
    fmt,
    net::{IpAddr, Ipv4Addr},
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use percent_encoding::percent_decode_str;
use reqwest::redirect::Policy;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use url::{Host, Url};
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    #[default]
    LoopbackHttp,
    RemoteHttps,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HttpAudioFormat {
    #[default]
    Wav,
    Pcm,
    Mp3,
    Opus,
    Aac,
    Flac,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PcmMetadata {
    pub sample_rate_hz: u32,
    pub channels: u16,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderOptions {
    pub base_url: String,
    pub model: String,
    pub voice: String,
    #[serde(default)]
    pub transport: Transport,
    #[serde(
        default,
        deserialize_with = "optional_non_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub pcm_sample_rate_hz: Option<u32>,
    #[serde(
        default,
        deserialize_with = "optional_non_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub pcm_channels: Option<u16>,
    #[serde(
        default,
        deserialize_with = "optional_non_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub api_key: Option<SecretString>,
    #[serde(
        default,
        deserialize_with = "optional_non_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub speed: Option<f64>,
    #[serde(
        default,
        deserialize_with = "optional_non_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub instructions: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ManagementOptions {
    #[serde(default, deserialize_with = "optional_non_null")]
    pub base_url: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub model: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub voice: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub transport: Option<Transport>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub pcm_sample_rate_hz: Option<u32>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub pcm_channels: Option<u16>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub api_key: Option<SecretString>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub speed: Option<f64>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub instructions: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UtteranceOptions {
    #[serde(default, deserialize_with = "optional_non_null")]
    pub speed: Option<f64>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub instructions: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(transparent)]
pub struct SecretString(Zeroizing<String>);

impl SecretString {
    #[must_use]
    pub fn new(value: String) -> Self {
        Self(Zeroizing::new(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("<redacted>")
    }
}

fn optional_non_null<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Clone)]
pub struct ResolvedOptions {
    pub endpoint: Url,
    pub client: reqwest::Client,
    pub api_key: Option<Arc<SecretString>>,
    pub model: String,
    pub voice: String,
    pub pcm_metadata: Option<PcmMetadata>,
    pub speed: Option<f64>,
    pub instructions: Option<String>,
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("{0}")]
    InvalidOwned(String),
}

impl ConfigError {
    #[must_use]
    pub fn public_message(&self) -> &str {
        match self {
            Self::Invalid(message) => message,
            Self::InvalidOwned(message) => message,
        }
    }
}

impl ProviderOptions {
    /// Validate all provider-specific policy and construct a network-idle HTTP client.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] for an unknown/invalid option, unsafe endpoint,
    /// invalid credential, or HTTP-client initialization failure.
    pub fn validate_and_resolve(&self) -> Result<ResolvedOptions, ConfigError> {
        let endpoint = validate_endpoint(&self.base_url, self.transport)?;
        let pcm_metadata = self.resolve_pcm_metadata(&endpoint)?;
        validate_identifier("model", &self.model)?;
        validate_identifier("voice", &self.voice)?;

        if let Some(speed) = self.speed
            && (!speed.is_finite() || !(0.25..=4.0).contains(&speed))
        {
            return Err(ConfigError::Invalid(
                "speed must be a finite number from 0.25 through 4.0",
            ));
        }
        if let Some(instructions) = &self.instructions {
            validate_text_field("instructions", instructions, 1, 2_048)?;
        }
        let api_key = match &self.api_key {
            Some(value) => {
                validate_text_field("api_key", value.as_str(), 1, 4_096)?;
                Some(Arc::new(value.clone()))
            }
            None => None,
        };

        let client = reqwest::Client::builder()
            .tls_backend_rustls()
            .no_proxy()
            .redirect(Policy::none())
            .connect_timeout(std::time::Duration::from_secs(5))
            .build()
            .map_err(|_| ConfigError::Invalid("could not initialize the HTTP client"))?;

        Ok(ResolvedOptions {
            endpoint,
            client,
            api_key,
            model: self.model.clone(),
            voice: self.voice.clone(),
            pcm_metadata,
            speed: self.speed,
            instructions: self.instructions.clone(),
        })
    }

    fn resolve_pcm_metadata(&self, endpoint: &Url) -> Result<Option<PcmMetadata>, ConfigError> {
        let metadata = match (self.pcm_sample_rate_hz, self.pcm_channels) {
            (Some(sample_rate_hz), Some(channels)) => Some((sample_rate_hz, channels)),
            (None, None) if is_official_openai_speech_endpoint(endpoint) => Some((24_000, 1)),
            (None, None) => None,
            _ => {
                return Err(ConfigError::Invalid(
                    "pcm_sample_rate_hz and pcm_channels must be configured together",
                ));
            }
        };
        let Some((sample_rate_hz, channels)) = metadata else {
            return Ok(None);
        };
        if !(8_000..=96_000).contains(&sample_rate_hz) {
            return Err(ConfigError::Invalid(
                "pcm_sample_rate_hz must be from 8000 through 96000",
            ));
        }
        if !(1..=2).contains(&channels) {
            return Err(ConfigError::Invalid("pcm_channels must be 1 or 2"));
        }
        Ok(Some(PcmMetadata {
            sample_rate_hz,
            channels,
        }))
    }
}

impl ManagementOptions {
    #[must_use]
    pub fn missing_required_options(&self) -> Vec<&'static str> {
        let mut missing = Vec::new();
        if self.base_url.is_none() {
            missing.push("base_url");
        }
        if self.model.is_none() {
            missing.push("model");
        }
        if self.voice.is_none() {
            missing.push("voice");
        }
        missing
    }

    /// Validate every supplied option without requiring a complete runtime configuration.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] when any supplied value is invalid.
    pub fn validate_partial(&self) -> Result<(), ConfigError> {
        if let Some(model) = &self.model {
            validate_identifier("model", model)?;
        }
        if let Some(voice) = &self.voice {
            validate_identifier("voice", voice)?;
        }
        if let Some(speed) = self.speed
            && (!speed.is_finite() || !(0.25..=4.0).contains(&speed))
        {
            return Err(ConfigError::Invalid(
                "speed must be a finite number from 0.25 through 4.0",
            ));
        }
        if let Some(instructions) = &self.instructions {
            validate_text_field("instructions", instructions, 1, 2_048)?;
        }
        if let Some(api_key) = &self.api_key {
            validate_text_field("api_key", api_key.as_str(), 1, 4_096)?;
        }
        if self.pcm_sample_rate_hz.is_some() != self.pcm_channels.is_some() {
            return Err(ConfigError::Invalid(
                "pcm_sample_rate_hz and pcm_channels must be configured together",
            ));
        }
        if let Some(sample_rate_hz) = self.pcm_sample_rate_hz
            && !(8_000..=96_000).contains(&sample_rate_hz)
        {
            return Err(ConfigError::Invalid(
                "pcm_sample_rate_hz must be from 8000 through 96000",
            ));
        }
        if let Some(channels) = self.pcm_channels
            && !(1..=2).contains(&channels)
        {
            return Err(ConfigError::Invalid("pcm_channels must be 1 or 2"));
        }
        if let Some(base_url) = &self.base_url {
            validate_endpoint(base_url, self.transport.unwrap_or_default())?;
        }
        Ok(())
    }
}

impl UtteranceOptions {
    /// Validate values supplied for one synthesis request.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] when an option is outside its advertised schema.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if let Some(speed) = self.speed
            && (!speed.is_finite() || !(0.25..=4.0).contains(&speed))
        {
            return Err(ConfigError::Invalid(
                "speed must be a finite number from 0.25 through 4.0",
            ));
        }
        if let Some(instructions) = &self.instructions {
            let length = instructions.chars().count();
            if !(1..=2_048).contains(&length) {
                return Err(ConfigError::Invalid(
                    "instructions must contain 1–2048 code points",
                ));
            }
        }
        Ok(())
    }
}

fn is_official_openai_speech_endpoint(endpoint: &Url) -> bool {
    endpoint.scheme() == "https"
        && endpoint.host_str() == Some("api.openai.com")
        && endpoint.port_or_known_default() == Some(443)
        && endpoint.path() == "/v1/audio/speech"
}

/// Validate a model or voice identifier.
///
/// # Errors
///
/// Returns [`ConfigError`] when the identifier is empty, oversized, or contains a
/// control character forbidden by the provider contract.
pub fn validate_identifier(label: &str, value: &str) -> Result<(), ConfigError> {
    validate_text_field(label, value, 1, 256)
}

#[must_use]
pub(crate) fn paths_overlap(first: &Path, second: &Path) -> bool {
    let first = std::fs::canonicalize(first).unwrap_or_else(|_| normalize_absolute_path(first));
    let second = std::fs::canonicalize(second).unwrap_or_else(|_| normalize_absolute_path(second));
    first == second || first.starts_with(&second) || second.starts_with(&first)
}

fn normalize_absolute_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                normalized.push(component.as_os_str());
            }
        }
    }
    normalized
}

fn validate_text_field(
    label: &str,
    value: &str,
    minimum: usize,
    maximum: usize,
) -> Result<(), ConfigError> {
    let count = value.chars().count();
    if !(minimum..=maximum).contains(&count) || value.chars().any(char::is_control) {
        return Err(ConfigError::InvalidOwned(format!(
            "{label} must contain {minimum}–{maximum} code points and no Unicode control characters"
        )));
    }
    Ok(())
}

fn validate_endpoint(raw: &str, transport: Transport) -> Result<Url, ConfigError> {
    validate_text_field("base_url", raw, 1, 2_048)?;
    reject_raw_dot_segments(raw)?;
    let mut url =
        Url::parse(raw).map_err(|_| ConfigError::Invalid("base_url is not a valid URL"))?;
    if url.cannot_be_a_base() || url.host().is_none() {
        return Err(ConfigError::Invalid(
            "base_url must be an absolute hierarchical URL with a host",
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ConfigError::Invalid(
            "base_url must not contain credentials",
        ));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(ConfigError::Invalid(
            "base_url must not contain a query or fragment",
        ));
    }
    let path_segments: Vec<_> = url
        .path_segments()
        .ok_or(ConfigError::Invalid(
            "base_url must have a hierarchical path",
        ))?
        .filter(|segment| !segment.is_empty())
        .collect();
    if path_segments.last().copied() != Some("v1") {
        return Err(ConfigError::Invalid(
            "base_url path must end with the v1 API-root segment",
        ));
    }

    match transport {
        Transport::LoopbackHttp => {
            if url.scheme() != "http" {
                return Err(ConfigError::Invalid(
                    "loopback_http requires the http scheme",
                ));
            }
            let loopback = match url.host() {
                Some(Host::Ipv4(address)) => {
                    IpAddr::V4(address).is_loopback()
                        && address.octets()[0] == Ipv4Addr::LOCALHOST.octets()[0]
                }
                Some(Host::Ipv6(address)) => address.is_loopback(),
                _ => false,
            };
            if !loopback {
                return Err(ConfigError::Invalid(
                    "loopback_http requires a 127.0.0.0/8 or ::1 IP-literal host",
                ));
            }
        }
        Transport::RemoteHttps => {
            if url.scheme() != "https" {
                return Err(ConfigError::Invalid(
                    "remote_https requires the https scheme",
                ));
            }
        }
    }

    let path = url.path().trim_end_matches('/');
    url.set_path(&format!("{path}/audio/speech"));
    Ok(url)
}

fn reject_raw_dot_segments(raw: &str) -> Result<(), ConfigError> {
    let Some(scheme_index) = raw.find("://") else {
        return Ok(());
    };
    let after_authority = &raw[scheme_index + 3..];
    let path = after_authority
        .find('/')
        .map_or("", |index| &after_authority[index..]);
    let path = path.split(['?', '#']).next().unwrap_or(path);
    for segment in path.split('/') {
        let decoded = percent_decode_str(segment).decode_utf8_lossy();
        if decoded == "." || decoded == ".." {
            return Err(ConfigError::Invalid(
                "base_url must not contain dot path segments",
            ));
        }
    }
    Ok(())
}

#[must_use]
fn options_schema(required: bool) -> Value {
    let required = if required {
        json!(["base_url", "model", "voice"])
    } else {
        json!([])
    };
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "additionalProperties": false,
        "required": required,
        "properties": {
            "base_url": {"type": "string", "minLength": 1, "maxLength": 2048, "pattern": "^[^\\u0000-\\u001F\\u007F-\\u009F]+$"},
            "model": {"type": "string", "minLength": 1, "maxLength": 256, "pattern": "^[^\\u0000-\\u001F\\u007F-\\u009F]+$"},
            "voice": {"type": "string", "minLength": 1, "maxLength": 256, "pattern": "^[^\\u0000-\\u001F\\u007F-\\u009F]+$"},
            "transport": {"enum": ["loopback_http", "remote_https"], "default": "loopback_http"},
            "pcm_sample_rate_hz": {"type": "integer", "minimum": 8000, "maximum": 96000},
            "pcm_channels": {"type": "integer", "minimum": 1, "maximum": 2},
            "api_key": {"type": "string", "minLength": 1, "maxLength": 4096, "pattern": "^[^\\u0000-\\u001F\\u007F-\\u009F]+$", "writeOnly": true},
            "speed": {"type": "number", "minimum": 0.25, "maximum": 4.0},
            "instructions": {"type": "string", "minLength": 1, "maxLength": 2048, "pattern": "^[^\\u0000-\\u001F\\u007F-\\u009F]+$"}
        }
    })
}

#[must_use]
pub fn provider_options_schema() -> Value {
    options_schema(true)
}

#[must_use]
pub fn management_options_schema() -> Value {
    options_schema(false)
}

#[must_use]
pub fn utterance_options_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "additionalProperties": false,
        "maxProperties": 64,
        "properties": {
            "speed": {
                "type": "number",
                "minimum": 0.25,
                "maximum": 4.0,
                "title": "Speaking speed",
                "description": "Controls the speech speed for this utterance.",
                "x-utterpipe": {
                    "default_behavior": "Omission uses the configured provider speed or the service default.",
                    "use_when": "Use when this utterance should be spoken faster or slower.",
                    "omit_when": "Omit when the configured or service-default speed is suitable."
                }
            },
            "instructions": {
                "type": "string",
                "minLength": 1,
                "maxLength": 2048,
                "title": "Voice instructions",
                "description": "Natural-language delivery guidance for this utterance when supported by the selected model.",
                "x-utterpipe": {
                    "default_behavior": "Omission uses the configured provider instructions or no extra guidance.",
                    "use_when": "Use to request a particular tone, emotion, pacing, or delivery style.",
                    "omit_when": "Omit when no utterance-specific delivery guidance is needed."
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(base_url: &str, transport: Transport) -> ProviderOptions {
        ProviderOptions {
            base_url: base_url.to_owned(),
            model: "gpt-4o-mini-tts".to_owned(),
            voice: "alloy".to_owned(),
            transport,
            pcm_sample_rate_hz: None,
            pcm_channels: None,
            api_key: None,
            speed: None,
            instructions: None,
        }
    }

    #[test]
    fn accepts_loopback_ip_literals() {
        assert!(
            options("http://127.0.0.42:8080/v1", Transport::LoopbackHttp)
                .validate_and_resolve()
                .is_ok()
        );
        assert!(
            options("http://[::1]:8080/v1/", Transport::LoopbackHttp)
                .validate_and_resolve()
                .is_ok()
        );
    }

    #[test]
    fn rejects_loopback_names_and_unsafe_urls() {
        for url in [
            "http://localhost/v1",
            "http://10.0.0.1/v1",
            "https://127.0.0.1/v1",
            "http://user:secret@127.0.0.1/v1",
            "http://127.0.0.1/a/../v1",
            "http://127.0.0.1/a/%2e%2e/v1",
            "http://127.0.0.1/v1?secret=x",
        ] {
            assert!(
                options(url, Transport::LoopbackHttp)
                    .validate_and_resolve()
                    .is_err(),
                "accepted {url}"
            );
        }
    }

    #[test]
    fn requires_https_remotely() {
        assert!(
            options("https://example.com/v1", Transport::RemoteHttps)
                .validate_and_resolve()
                .is_ok()
        );
        assert!(
            options("http://example.com/v1", Transport::RemoteHttps)
                .validate_and_resolve()
                .is_err()
        );
    }

    #[test]
    fn option_objects_are_strict() {
        let error = serde_json::from_value::<ProviderOptions>(json!({
            "base_url": "http://127.0.0.1/v1",
            "model": "model",
            "voice": "voice",
            "unknown": true
        }));
        assert!(error.is_err());

        for value in [
            json!({"base_url":"http://127.0.0.1/v1", "model":"model", "voice":"voice", "api_key":null}),
            json!({"base_url":"http://127.0.0.1/v1", "model":"model", "voice":"voice", "speed":null}),
            json!({"base_url":"http://127.0.0.1/v1", "model":"model", "voice":"voice", "instructions":null}),
            json!({"base_url":"http://127.0.0.1/v1", "model":"model", "voice":"voice", "pcm_sample_rate_hz":null}),
            json!({"base_url":"http://127.0.0.1/v1", "model":"model", "voice":"voice", "pcm_channels":null}),
        ] {
            assert!(serde_json::from_value::<ProviderOptions>(value).is_err());
        }
    }

    #[test]
    fn direct_api_key_is_optional_validated_and_debug_redacted() {
        const SECRET: &str = "extremely-secret-test-token";
        let mut options = options("https://api.openai.com/v1", Transport::RemoteHttps);
        assert!(options.validate_and_resolve().unwrap().api_key.is_none());

        options.api_key = Some(SecretString::new(SECRET.to_owned()));
        let rendered = format!("{options:?}");
        assert!(!rendered.contains(SECRET));
        assert_eq!(
            options
                .validate_and_resolve()
                .unwrap()
                .api_key
                .unwrap()
                .as_str(),
            SECRET
        );

        options.api_key = Some(SecretString::new(String::new()));
        assert!(options.validate_and_resolve().is_err());
        options.api_key = Some(SecretString::new("bad\nkey".to_owned()));
        assert!(options.validate_and_resolve().is_err());
    }

    #[test]
    fn pcm_metadata_is_explicit_for_compatible_endpoints() {
        let mut options = options("http://127.0.0.1:8080/v1", Transport::LoopbackHttp);
        assert!(
            options
                .validate_and_resolve()
                .unwrap()
                .pcm_metadata
                .is_none()
        );

        options.pcm_sample_rate_hz = Some(22_050);
        options.pcm_channels = Some(2);
        let resolved = options.validate_and_resolve().unwrap();
        assert_eq!(
            resolved.pcm_metadata,
            Some(PcmMetadata {
                sample_rate_hz: 22_050,
                channels: 2
            })
        );
    }

    #[test]
    fn official_openai_pcm_metadata_defaults_to_24khz_mono() {
        let official = options("https://api.openai.com/v1", Transport::RemoteHttps);
        let resolved = official.validate_and_resolve().unwrap();
        assert_eq!(
            resolved.pcm_metadata,
            Some(PcmMetadata {
                sample_rate_hz: 24_000,
                channels: 1
            })
        );

        let lookalike = options("https://api.openai.com.example/v1", Transport::RemoteHttps);
        assert!(
            lookalike
                .validate_and_resolve()
                .unwrap()
                .pcm_metadata
                .is_none()
        );
    }

    #[test]
    fn pcm_metadata_rules_reject_partial_or_irrelevant_values() {
        let mut wav = options("http://127.0.0.1:8080/v1", Transport::LoopbackHttp);
        wav.pcm_sample_rate_hz = Some(24_000);
        assert!(wav.validate_and_resolve().is_err());

        let mut pcm = options("http://127.0.0.1:8080/v1", Transport::LoopbackHttp);
        pcm.pcm_sample_rate_hz = Some(7_999);
        pcm.pcm_channels = Some(1);
        assert!(pcm.validate_and_resolve().is_err());
        pcm.pcm_sample_rate_hz = Some(24_000);
        pcm.pcm_channels = Some(3);
        assert!(pcm.validate_and_resolve().is_err());
    }

    #[test]
    fn schemas_separate_runtime_management_and_utterance_options() {
        assert_eq!(
            provider_options_schema()["required"],
            json!(["base_url", "model", "voice"])
        );
        assert_eq!(management_options_schema()["required"], json!([]));
        assert_eq!(
            provider_options_schema()["properties"]["api_key"]["writeOnly"],
            true
        );
        assert!(utterance_options_schema()["properties"]["speed"]["x-utterpipe"].is_object());
    }

    #[test]
    fn overlapping_paths_include_lexical_aliases_and_nesting() {
        assert!(paths_overlap(Path::new("/a/b/../c"), Path::new("/a/c")));
        assert!(paths_overlap(Path::new("/a/c"), Path::new("/a/c/d")));
        assert!(!paths_overlap(Path::new("/a/c"), Path::new("/a/d")));
    }
}
