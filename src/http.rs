use std::time::Duration;

use futures_util::StreamExt;
use reqwest::StatusCode;
use serde::Serialize;
use thiserror::Error;
use tokio::{sync::mpsc, task::yield_now};
use tokio_util::sync::CancellationToken;

use crate::{
    audio::{WavMetadata, normalize_pcm16_wav},
    config::{HttpAudioFormat, PcmMetadata, ResolvedOptions},
};

const MAX_ERROR_BODY_BYTES: usize = 65_536;
pub const MAX_INCREMENTAL_FRAME_BYTES: usize = 1_048_576;

#[derive(Clone)]
pub struct SynthesisConfig {
    pub resolved: ResolvedOptions,
    pub audio_format: HttpAudioFormat,
    pub voice: String,
    pub speed: Option<f64>,
    pub instructions: Option<String>,
    pub max_audio_bytes: usize,
    pub timeout: Duration,
    pub incremental: bool,
}

pub enum SynthesisOutput {
    Complete {
        bytes: Vec<u8>,
        format: HttpAudioFormat,
        wav_metadata: Option<WavMetadata>,
    },
    Incremental {
        byte_length: usize,
        frame_count: usize,
        format: HttpAudioFormat,
        pcm_metadata: Option<PcmMetadata>,
    },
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
    #[error("the speech service rate limit was reached")]
    RateLimited,
    #[error("the speech service rejected the synthesis request")]
    ServiceFailure,
    #[error("speech audio exceeds the negotiated byte limit")]
    OutputTooLarge,
    #[error("the speech service returned invalid or unsupported audio")]
    InvalidAudio,
}

impl SynthesisError {
    #[must_use]
    pub fn protocol_code(&self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::Timeout => "timeout",
            Self::Network | Self::TemporarilyUnavailable => "network_error",
            Self::Authentication => "authentication_failed",
            Self::RateLimited => "rate_limited",
            Self::EndpointUnavailable => "engine_unavailable",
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

/// Perform exactly one non-retried speech request and deliver its selected audio format.
///
/// # Errors
///
/// Returns [`SynthesisError`] for cancellation, deadlines, network/HTTP failures,
/// oversized output, or invalid audio. Error values never contain text or secrets.
pub async fn synthesize(
    config: SynthesisConfig,
    text: String,
    cancellation: CancellationToken,
    audio_sender: mpsc::Sender<Vec<u8>>,
) -> Result<SynthesisOutput, SynthesisError> {
    let (response_format, accept) = match config.audio_format {
        HttpAudioFormat::Wav => ("wav", "audio/wav"),
        HttpAudioFormat::Pcm => ("pcm", "application/octet-stream"),
        HttpAudioFormat::Mp3 => ("mp3", "audio/mpeg"),
        HttpAudioFormat::Opus => ("opus", "audio/ogg"),
        HttpAudioFormat::Aac => ("aac", "audio/aac"),
        HttpAudioFormat::Flac => ("flac", "audio/flac"),
    };
    let request_body = SpeechRequest {
        model: &config.resolved.model,
        input: &text,
        voice: &config.voice,
        response_format,
        speed: config.speed,
        instructions: config.instructions.as_deref(),
    };
    let mut builder = config
        .resolved
        .client
        .post(config.resolved.endpoint.clone())
        .header(reqwest::header::ACCEPT, accept)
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

        match config.audio_format {
            HttpAudioFormat::Wav => read_complete_wav(response, config.max_audio_bytes).await,
            HttpAudioFormat::Pcm => {
                let metadata = config
                    .resolved
                    .pcm_metadata
                    .ok_or(SynthesisError::InvalidAudio)?;
                stream_pcm(response, config.max_audio_bytes, metadata, audio_sender).await
            }
            HttpAudioFormat::Mp3
            | HttpAudioFormat::Opus
            | HttpAudioFormat::Aac
            | HttpAudioFormat::Flac
                if config.incremental =>
            {
                stream_encoded(
                    response,
                    config.max_audio_bytes,
                    config.audio_format,
                    audio_sender,
                )
                .await
            }
            HttpAudioFormat::Mp3
            | HttpAudioFormat::Opus
            | HttpAudioFormat::Aac
            | HttpAudioFormat::Flac => {
                read_complete_encoded(response, config.max_audio_bytes, config.audio_format).await
            }
        }
    };

    tokio::select! {
        biased;
        () = cancellation.cancelled() => Err(SynthesisError::Cancelled),
        () = tokio::time::sleep(config.timeout) => Err(SynthesisError::Timeout),
        result = operation => result,
    }
}

async fn read_complete_wav(
    response: reqwest::Response,
    max_audio_bytes: usize,
) -> Result<SynthesisOutput, SynthesisError> {
    let capacity = response
        .content_length()
        .and_then(|length| usize::try_from(length).ok())
        .unwrap_or(0)
        .min(max_audio_bytes);
    let mut bytes = Vec::with_capacity(capacity);
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| map_audio_error(&error))?;
        if bytes.len().saturating_add(chunk.len()) > max_audio_bytes {
            return Err(SynthesisError::OutputTooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    let metadata = normalize_pcm16_wav(&mut bytes).map_err(|_| SynthesisError::InvalidAudio)?;
    Ok(SynthesisOutput::Complete {
        bytes,
        format: HttpAudioFormat::Wav,
        wav_metadata: Some(metadata),
    })
}

async fn read_complete_encoded(
    response: reqwest::Response,
    max_audio_bytes: usize,
    format: HttpAudioFormat,
) -> Result<SynthesisOutput, SynthesisError> {
    debug_assert!(matches!(
        format,
        HttpAudioFormat::Mp3 | HttpAudioFormat::Opus | HttpAudioFormat::Aac | HttpAudioFormat::Flac
    ));
    let capacity = response
        .content_length()
        .and_then(|length| usize::try_from(length).ok())
        .unwrap_or(0)
        .min(max_audio_bytes);
    let mut bytes = Vec::with_capacity(capacity);
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| map_audio_error(&error))?;
        if bytes.len().saturating_add(chunk.len()) > max_audio_bytes {
            return Err(SynthesisError::OutputTooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() {
        return Err(SynthesisError::InvalidAudio);
    }
    Ok(SynthesisOutput::Complete {
        bytes,
        format,
        wav_metadata: None,
    })
}

async fn stream_pcm(
    response: reqwest::Response,
    max_audio_bytes: usize,
    metadata: PcmMetadata,
    audio_sender: mpsc::Sender<Vec<u8>>,
) -> Result<SynthesisOutput, SynthesisError> {
    let frame_alignment = usize::from(metadata.channels) * 2;
    let frame_limit = MAX_INCREMENTAL_FRAME_BYTES / frame_alignment * frame_alignment;
    let mut pending = Vec::new();
    let mut byte_length = 0_usize;
    let mut frame_count = 0_usize;
    let mut stream = response.bytes_stream();

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| map_audio_error(&error))?;
        if byte_length
            .saturating_add(pending.len())
            .saturating_add(chunk.len())
            > max_audio_bytes
        {
            return Err(SynthesisError::OutputTooLarge);
        }
        pending.extend_from_slice(&chunk);
        let aligned_length = pending.len() / frame_alignment * frame_alignment;
        let mut offset = 0_usize;
        while offset < aligned_length {
            let end = (offset + frame_limit).min(aligned_length);
            let frame = pending[offset..end].to_vec();
            let frame_length = frame.len();
            audio_sender
                .send(frame)
                .await
                .map_err(|_| SynthesisError::Cancelled)?;
            byte_length += frame_length;
            frame_count += 1;
            offset = end;
            yield_now().await;
        }
        if aligned_length != 0 {
            pending.drain(..aligned_length);
        }
    }

    if !pending.is_empty() || byte_length == 0 {
        return Err(SynthesisError::InvalidAudio);
    }
    Ok(SynthesisOutput::Incremental {
        byte_length,
        frame_count,
        format: HttpAudioFormat::Pcm,
        pcm_metadata: Some(metadata),
    })
}

async fn stream_encoded(
    response: reqwest::Response,
    max_audio_bytes: usize,
    format: HttpAudioFormat,
    audio_sender: mpsc::Sender<Vec<u8>>,
) -> Result<SynthesisOutput, SynthesisError> {
    debug_assert!(matches!(
        format,
        HttpAudioFormat::Mp3 | HttpAudioFormat::Opus | HttpAudioFormat::Aac | HttpAudioFormat::Flac
    ));
    let mut byte_length = 0_usize;
    let mut frame_count = 0_usize;
    let mut stream = response.bytes_stream();

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| map_audio_error(&error))?;
        if byte_length.saturating_add(chunk.len()) > max_audio_bytes {
            return Err(SynthesisError::OutputTooLarge);
        }
        for part in chunk.chunks(MAX_INCREMENTAL_FRAME_BYTES) {
            if part.is_empty() {
                continue;
            }
            audio_sender
                .send(part.to_vec())
                .await
                .map_err(|_| SynthesisError::Cancelled)?;
            byte_length += part.len();
            frame_count += 1;
            yield_now().await;
        }
    }

    if byte_length == 0 {
        return Err(SynthesisError::InvalidAudio);
    }
    Ok(SynthesisOutput::Incremental {
        byte_length,
        frame_count,
        format,
        pcm_metadata: None,
    })
}

fn map_audio_error(error: &reqwest::Error) -> SynthesisError {
    if error.is_body() || error.is_decode() {
        SynthesisError::InvalidAudio
    } else {
        SynthesisError::Network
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
        408 => SynthesisError::TemporarilyUnavailable,
        429 => SynthesisError::RateLimited,
        _ => SynthesisError::ServiceFailure,
    }
}
