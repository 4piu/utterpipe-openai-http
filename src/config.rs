use std::{
    collections::HashSet,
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

const MAX_VOICES: usize = 256;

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
    #[serde(default)]
    pub transport: Transport,
    #[serde(default)]
    pub http_audio_format: HttpAudioFormat,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub voices: Vec<VoiceOption>,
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

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceOption {
    pub id: String,
    #[serde(
        default,
        deserialize_with = "optional_non_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
    #[serde(
        default,
        deserialize_with = "optional_non_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub description: Option<String>,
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
    pub http_audio_format: HttpAudioFormat,
    pub pcm_metadata: Option<PcmMetadata>,
    pub speed: Option<f64>,
    pub instructions: Option<String>,
    pub voices: Vec<VoiceOption>,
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
        validate_voice_options(&self.voices)?;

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
            http_audio_format: self.http_audio_format,
            pcm_metadata,
            speed: self.speed,
            instructions: self.instructions.clone(),
            voices: self.voices.clone(),
        })
    }

    fn resolve_pcm_metadata(&self, endpoint: &Url) -> Result<Option<PcmMetadata>, ConfigError> {
        match self.http_audio_format {
            HttpAudioFormat::Wav
            | HttpAudioFormat::Mp3
            | HttpAudioFormat::Opus
            | HttpAudioFormat::Aac
            | HttpAudioFormat::Flac => {
                if self.pcm_sample_rate_hz.is_some() || self.pcm_channels.is_some() {
                    return Err(ConfigError::Invalid(
                        "pcm_sample_rate_hz and pcm_channels require http_audio_format = pcm",
                    ));
                }
                Ok(None)
            }
            HttpAudioFormat::Pcm => {
                let (sample_rate_hz, channels) = match (self.pcm_sample_rate_hz, self.pcm_channels)
                {
                    (Some(sample_rate_hz), Some(channels)) => (sample_rate_hz, channels),
                    (None, None) if is_official_openai_speech_endpoint(endpoint) => (24_000, 1),
                    _ => {
                        return Err(ConfigError::Invalid(
                            "pcm_sample_rate_hz and pcm_channels are both required for PCM on OpenAI-compatible endpoints",
                        ));
                    }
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
    }
}

fn is_official_openai_speech_endpoint(endpoint: &Url) -> bool {
    endpoint.scheme() == "https"
        && endpoint.host_str() == Some("api.openai.com")
        && endpoint.port_or_known_default() == Some(443)
        && endpoint.path() == "/v1/audio/speech"
}

/// Validate a configured voice manifest without initializing HTTP state.
///
/// # Errors
///
/// Returns [`ConfigError`] for duplicate, malformed, or oversized entries.
pub fn validate_voice_options(voices: &[VoiceOption]) -> Result<(), ConfigError> {
    if voices.len() > MAX_VOICES {
        return Err(ConfigError::Invalid(
            "voices may contain at most 256 entries",
        ));
    }
    let mut ids = HashSet::new();
    for voice in voices {
        validate_identifier("voice ID", &voice.id)?;
        if !ids.insert(&voice.id) {
            return Err(ConfigError::Invalid("voice IDs must be unique"));
        }
        if let Some(name) = &voice.name {
            validate_text_field("voice name", name, 1, 256)?;
        }
        if voice.languages.len() > 32 {
            return Err(ConfigError::Invalid(
                "a voice may declare at most 32 languages",
            ));
        }
        let mut languages = HashSet::new();
        for language in &voice.languages {
            if !is_language_tag(language) {
                return Err(ConfigError::Invalid(
                    "voice languages must be BCP-47-like display tags",
                ));
            }
            if !languages.insert(language) {
                return Err(ConfigError::Invalid(
                    "voice languages must be unique within an entry",
                ));
            }
        }
        if let Some(description) = &voice.description {
            validate_text_field("voice description", description, 0, 512)?;
        }
    }

    Ok(())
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
pub(crate) fn paths_are_equivalent(first: &Path, second: &Path) -> bool {
    if first == second || normalize_absolute_path(first) == normalize_absolute_path(second) {
        return true;
    }
    match (std::fs::canonicalize(first), std::fs::canonicalize(second)) {
        (Ok(first), Ok(second)) => first == second,
        _ => false,
    }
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

fn is_language_tag(value: &str) -> bool {
    let mut parts = value.split('-');
    let Some(first) = parts.next() else {
        return false;
    };
    if !(2..=8).contains(&first.len()) || !first.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        return false;
    }
    parts.all(|part| {
        (1..=8).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

fn validate_endpoint(raw: &str, transport: Transport) -> Result<Url, ConfigError> {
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
pub fn options_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "additionalProperties": false,
        "required": ["base_url"],
        "properties": {
            "base_url": {"type": "string", "minLength": 1},
            "transport": {"enum": ["loopback_http", "remote_https"], "default": "loopback_http"},
            "http_audio_format": {"enum": ["wav", "pcm", "mp3", "opus", "aac", "flac"], "default": "wav"},
            "pcm_sample_rate_hz": {"type": "integer", "minimum": 8000, "maximum": 96000},
            "pcm_channels": {"type": "integer", "minimum": 1, "maximum": 2},
            "api_key": {"type": "string", "minLength": 1, "maxLength": 4096, "pattern": "^[^\\u0000-\\u001F\\u007F-\\u009F]+$"},
            "speed": {"type": "number", "minimum": 0.25, "maximum": 4.0},
            "instructions": {"type": "string", "minLength": 1, "maxLength": 2048},
            "voices": {
                "type": "array", "maxItems": 256,
                "items": {
                    "type": "object", "additionalProperties": false, "required": ["id"],
                    "properties": {
                        "id": {"type": "string", "minLength": 1, "maxLength": 256, "pattern": "^[^\\u0000-\\u001F\\u007F-\\u009F]+$"},
                        "name": {"type": "string", "minLength": 1, "maxLength": 256, "pattern": "^[^\\u0000-\\u001F\\u007F-\\u009F]+$"},
                        "languages": {"type": "array", "maxItems": 32, "uniqueItems": true, "items": {"type": "string", "pattern": "^[A-Za-z]{2,8}(-[A-Za-z0-9]{1,8})*$"}},
                        "description": {"type": "string", "maxLength": 512, "pattern": "^[^\\u0000-\\u001F\\u007F-\\u009F]*$"}
                    }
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
            transport,
            http_audio_format: HttpAudioFormat::Wav,
            pcm_sample_rate_hz: None,
            pcm_channels: None,
            api_key: None,
            speed: None,
            instructions: None,
            voices: Vec::new(),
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
            "unknown": true
        }));
        assert!(error.is_err());

        for value in [
            json!({"base_url":"http://127.0.0.1/v1", "api_key":null}),
            json!({"base_url":"http://127.0.0.1/v1", "speed":null}),
            json!({"base_url":"http://127.0.0.1/v1", "instructions":null}),
            json!({"base_url":"http://127.0.0.1/v1", "pcm_sample_rate_hz":null}),
            json!({"base_url":"http://127.0.0.1/v1", "pcm_channels":null}),
            json!({"base_url":"http://127.0.0.1/v1", "voices":[{"id":"voice", "name":null}]}),
            json!({"base_url":"http://127.0.0.1/v1", "voices":[{"id":"voice", "description":null}]}),
        ] {
            assert!(serde_json::from_value::<ProviderOptions>(value).is_err());
        }

        let error = serde_json::from_value::<ProviderOptions>(json!({
            "base_url": "http://127.0.0.1/v1",
            "voices": [{"id": "voice", "unknown": true}]
        }));
        assert!(error.is_err());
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
        options.http_audio_format = HttpAudioFormat::Pcm;
        assert!(options.validate_and_resolve().is_err());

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
        let mut official = options("https://api.openai.com/v1", Transport::RemoteHttps);
        official.http_audio_format = HttpAudioFormat::Pcm;
        let resolved = official.validate_and_resolve().unwrap();
        assert_eq!(
            resolved.pcm_metadata,
            Some(PcmMetadata {
                sample_rate_hz: 24_000,
                channels: 1
            })
        );

        let mut lookalike = options("https://api.openai.com.example/v1", Transport::RemoteHttps);
        lookalike.http_audio_format = HttpAudioFormat::Pcm;
        assert!(lookalike.validate_and_resolve().is_err());
    }

    #[test]
    fn pcm_metadata_rules_reject_partial_or_irrelevant_values() {
        let mut wav = options("http://127.0.0.1:8080/v1", Transport::LoopbackHttp);
        wav.pcm_sample_rate_hz = Some(24_000);
        assert!(wav.validate_and_resolve().is_err());

        let mut pcm = options("http://127.0.0.1:8080/v1", Transport::LoopbackHttp);
        pcm.http_audio_format = HttpAudioFormat::Pcm;
        pcm.pcm_sample_rate_hz = Some(7_999);
        pcm.pcm_channels = Some(1);
        assert!(pcm.validate_and_resolve().is_err());
        pcm.pcm_sample_rate_hz = Some(24_000);
        pcm.pcm_channels = Some(3);
        assert!(pcm.validate_and_resolve().is_err());
    }

    #[test]
    fn voice_manifest_fields_reject_every_unicode_control_range() {
        let valid = VoiceOption {
            id: "voice-🌟".to_owned(),
            name: Some("Display name".to_owned()),
            languages: vec!["en-US".to_owned()],
            description: Some("Natural voice".to_owned()),
        };
        assert!(validate_voice_options(std::slice::from_ref(&valid)).is_ok());

        for control in ['\t', '\u{1b}', '\u{7f}', '\u{85}'] {
            let mut voice = valid.clone();
            voice.id = format!("voice{control}id");
            assert!(validate_voice_options(std::slice::from_ref(&voice)).is_err());

            let mut voice = valid.clone();
            voice.name = Some(format!("display{control}name"));
            assert!(validate_voice_options(std::slice::from_ref(&voice)).is_err());

            let mut voice = valid.clone();
            voice.description = Some(format!("description{control}text"));
            assert!(validate_voice_options(std::slice::from_ref(&voice)).is_err());
        }
    }

    #[test]
    fn options_schema_forbids_both_unicode_control_ranges_in_voice_text() {
        let schema = options_schema();
        let properties = &schema["properties"]["voices"]["items"]["properties"];
        let nonempty = r"^[^\u0000-\u001F\u007F-\u009F]+$";
        let optional = r"^[^\u0000-\u001F\u007F-\u009F]*$";
        assert_eq!(properties["id"]["pattern"], nonempty);
        assert_eq!(properties["name"]["pattern"], nonempty);
        assert_eq!(properties["description"]["pattern"], optional);
    }

    #[test]
    fn equivalent_paths_include_lexical_aliases() {
        assert!(paths_are_equivalent(
            Path::new("/a/b/../c"),
            Path::new("/a/c")
        ));
        assert!(!paths_are_equivalent(Path::new("/a/c"), Path::new("/a/d")));
    }
}
