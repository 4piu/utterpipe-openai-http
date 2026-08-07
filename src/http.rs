use std::time::Duration;

use futures_util::StreamExt;
use reqwest::StatusCode;
use serde::Serialize;
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::{
    audio::{WavMetadata, normalize_pcm16_wav},
    config::ResolvedOptions,
};

const MAX_ERROR_BODY_BYTES: usize = 65_536;

#[derive(Clone)]
pub struct SynthesisConfig {
    pub resolved: ResolvedOptions,
    pub model_id: String,
    pub voice_id: String,
    pub max_audio_bytes: usize,
    pub timeout: Duration,
}

pub struct SynthesisOutput {
    pub bytes: Vec<u8>,
    pub metadata: WavMetadata,
}

#[derive(Debug, Error)]
pub enum SynthesisError {
    #[error("synthesis was cancelled")]
    Cancelled,
    #[error("synthesis exceeded its deadline")]
    Timeout,
    #[error("could not reach the configured speech service")]
    Network,
    #[error("the speech service rejected authentication or authorization")]
    Authentication,
    #[error("the configured speech endpoint path is unavailable")]
    EndpointUnavailable,
    #[error("the speech service is temporarily unavailable")]
    TemporarilyUnavailable,
    #[error("the speech service rejected the synthesis request")]
    ServiceFailure,
    #[error("speech audio exceeds the negotiated byte limit")]
    OutputTooLarge,
    #[error("the speech service returned invalid or unsupported WAV audio")]
    InvalidAudio,
}

impl SynthesisError {
    #[must_use]
    pub fn protocol_code(&self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::Timeout => "timeout",
            Self::Network | Self::TemporarilyUnavailable => "network_error",
            Self::Authentication | Self::EndpointUnavailable => "engine_unavailable",
            Self::ServiceFailure | Self::InvalidAudio => "synthesis_failed",
            Self::OutputTooLarge => "output_too_large",
        }
    }
}

#[derive(Serialize)]
struct SpeechRequest<'a> {
    model: &'a str,
    input: &'a str,
    voice: &'a str,
    response_format: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    speed: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    instructions: Option<&'a str>,
}

/// Perform exactly one non-retried speech request and validate its complete WAV body.
///
/// # Errors
///
/// Returns [`SynthesisError`] for cancellation, deadlines, network/HTTP failures,
/// oversized output, or invalid audio. Error values never contain text or secrets.
pub async fn synthesize(
    config: SynthesisConfig,
    text: String,
    cancellation: CancellationToken,
) -> Result<SynthesisOutput, SynthesisError> {
    let request_body = SpeechRequest {
        model: &config.model_id,
        input: &text,
        voice: &config.voice_id,
        response_format: "wav",
        speed: config.resolved.speed,
        instructions: config.resolved.instructions.as_deref(),
    };
    let mut builder = config
        .resolved
        .client
        .post(config.resolved.endpoint.clone())
        .header(reqwest::header::ACCEPT, "audio/wav")
        .json(&request_body);
    if let Some(api_key) = &config.resolved.api_key {
        builder = builder.bearer_auth(api_key.as_str());
    }

    let operation = async {
        let response = builder.send().await.map_err(|_| SynthesisError::Network)?;
        let status = response.status();
        if !status.is_success() {
            drain_error_body(response).await;
            return Err(map_status(status));
        }
        if response
            .content_length()
            .is_some_and(|length| length > config.max_audio_bytes as u64)
        {
            return Err(SynthesisError::OutputTooLarge);
        }

        let capacity = response
            .content_length()
            .and_then(|length| usize::try_from(length).ok())
            .unwrap_or(0)
            .min(config.max_audio_bytes);
        let mut bytes = Vec::with_capacity(capacity);
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|error| {
                if error.is_body() || error.is_decode() {
                    SynthesisError::InvalidAudio
                } else {
                    SynthesisError::Network
                }
            })?;
            if bytes.len().saturating_add(chunk.len()) > config.max_audio_bytes {
                return Err(SynthesisError::OutputTooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        let metadata = normalize_pcm16_wav(&mut bytes).map_err(|_| SynthesisError::InvalidAudio)?;
        Ok(SynthesisOutput { bytes, metadata })
    };

    tokio::select! {
        biased;
        () = cancellation.cancelled() => Err(SynthesisError::Cancelled),
        () = tokio::time::sleep(config.timeout) => Err(SynthesisError::Timeout),
        result = operation => result,
    }
}

async fn drain_error_body(response: reqwest::Response) {
    let mut read = 0_usize;
    let mut stream = response.bytes_stream();
    while read < MAX_ERROR_BODY_BYTES {
        match stream.next().await {
            Some(Ok(chunk)) => read = read.saturating_add(chunk.len()),
            Some(Err(_)) | None => break,
        }
    }
}

fn map_status(status: StatusCode) -> SynthesisError {
    match status.as_u16() {
        401 | 403 => SynthesisError::Authentication,
        404 => SynthesisError::EndpointUnavailable,
        408 | 429 => SynthesisError::TemporarilyUnavailable,
        _ => SynthesisError::ServiceFailure,
    }
}
