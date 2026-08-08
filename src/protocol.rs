use std::{fmt, path::Path, time::Duration};

use serde::{
    Deserialize, Deserializer, Serialize,
    de::{MapAccess, SeqAccess, Visitor},
};
use serde_json::{Map, Number, Value, json};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    task::JoinHandle,
    time::Instant,
};
use tokio_util::sync::CancellationToken;

use crate::{
    PROVIDER_NAME, PROVIDER_SLUG, PROVIDER_VENDOR, PROVIDER_VERSION,
    config::{
        HttpAudioFormat, ManagementOptions, PcmMetadata, ProviderOptions, ResolvedOptions,
        UtteranceOptions, management_options_schema, paths_overlap, provider_options_schema,
        utterance_options_schema,
    },
    http::{self, SynthesisConfig, SynthesisError, SynthesisOutput},
};

const MAGIC: &[u8; 4] = b"UTP1";
const CONTROL_KIND: u8 = 0x01;
const AUDIO_KIND: u8 = 0x02;
const HEADER_LENGTH: usize = 12;
const MAX_CONTROL_BYTES: usize = 1_048_576;
const MAX_AUDIO_BYTES: usize = 268_435_456;
const MAX_TEXT_CODE_POINTS: usize = 4_096;
const MAX_SAFE_JSON_INTEGER: u64 = 9_007_199_254_740_991;
const UTTERANCE_SCHEMA_PROFILE: &str = "utterpipe.utterance-options/1";
const CANCELLATION_GRACE: Duration = Duration::from_secs(1);
const WAV_FORMAT: &str = "audio/wav;codec=pcm_s16le";
const PCM_FORMAT: &str = "audio/pcm;codec=pcm_s16le";
const MP3_FORMAT: &str = "audio/mpeg";
const OGG_OPUS_FORMAT: &str = "audio/ogg;codecs=opus";
const AAC_FORMAT: &str = "audio/aac";
const FLAC_FORMAT: &str = "audio/flac";

#[derive(Debug, Error)]
pub enum ProtocolFailure {
    #[error("protocol input failed")]
    Input,
    #[error("protocol output failed")]
    Output,
    #[error("invalid protocol frame: {0}")]
    Frame(&'static str),
    #[error("invalid control message")]
    InvalidControl,
    #[error("the active network task did not stop after cancellation")]
    CancellationStuck,
    #[error("the active network task failed internally")]
    TaskFailed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Session {
    Inspect,
    Runtime,
    Management,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Delivery {
    Complete,
    Incremental,
}

#[derive(Debug)]
struct Request {
    id: String,
    method: String,
    params: Value,
}

struct RuntimeState {
    resolved: ResolvedOptions,
    max_text_code_points: usize,
    max_audio_bytes: usize,
    synthesis_timeout: Duration,
    audio_deliveries: Vec<AudioDelivery>,
}

struct ActiveSynthesis {
    id: String,
    cancellation: CancellationToken,
    cancellation_deadline: Option<Instant>,
    delivery: Delivery,
    audio_format: &'static str,
    pcm_metadata: Option<PcmMetadata>,
    chunks: tokio::sync::mpsc::Receiver<Vec<u8>>,
    chunks_closed: bool,
    began: bool,
    sent_bytes: usize,
    sent_frames: usize,
    task: JoinHandle<Result<SynthesisOutput, SynthesisError>>,
}

enum InputEvent {
    Control(Value),
    Eof,
    Fatal(ProtocolFailure),
}

enum ActiveEvent {
    Input(Option<InputEvent>),
    Chunk(Option<Vec<u8>>),
    Completed(Result<Result<SynthesisOutput, SynthesisError>, tokio::task::JoinError>),
    CancellationExpired,
}

#[derive(Debug)]
struct WireError {
    code: &'static str,
    message: String,
}

impl WireError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: sanitize_message(&message.into()),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HelloParams {
    protocol: String,
    versions: Vec<u64>,
    expected_provider: String,
    session: String,
    utterance_schema_profiles: Vec<String>,
    host: HostIdentity,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HostIdentity {
    name: String,
    version: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuntimeInitializeParams {
    data_dir: String,
    cache_dir: String,
    provider_options: Value,
    limits: Limits,
    accepted_audio_deliveries: Vec<AudioDelivery>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagementInitializeParams {
    data_dir: String,
    cache_dir: String,
    provider_options: Value,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct AudioDelivery {
    mode: String,
    format: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Limits {
    max_text_code_points: u64,
    max_audio_bytes: u64,
    synthesis_timeout_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SynthesisParams {
    text: String,
    audio_delivery: AudioDelivery,
    #[serde(default)]
    utterance_options: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelParams {
    request_id: String,
}

/// Run one provider session over inherited standard input and output.
///
/// # Errors
///
/// Returns [`ProtocolFailure`] after a fatal framing/I/O error or when an active
/// operation cannot be stopped inside the cancellation grace period.
///
#[allow(clippy::too_many_lines)]
pub async fn run_stdio() -> Result<(), ProtocolFailure> {
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let (input_sender, mut input_receiver) = tokio::sync::mpsc::channel(8);
    let input_task = tokio::spawn(async move {
        read_input(stdin, input_sender).await;
    });

    let mut session = None;
    let mut initialized = false;
    let mut runtime = None;
    let mut management = None;
    let mut active: Option<ActiveSynthesis> = None;

    loop {
        let input = if let Some(active_ref) = &mut active {
            if let Some(deadline) = active_ref.cancellation_deadline {
                tokio::select! {
                    biased;
                    message = input_receiver.recv() => ActiveEvent::Input(message),
                    chunk = active_ref.chunks.recv(), if !active_ref.chunks_closed => ActiveEvent::Chunk(chunk),
                    completion = &mut active_ref.task => ActiveEvent::Completed(completion),
                    () = tokio::time::sleep_until(deadline) => ActiveEvent::CancellationExpired,
                }
            } else {
                tokio::select! {
                    biased;
                    message = input_receiver.recv() => ActiveEvent::Input(message),
                    chunk = active_ref.chunks.recv(), if !active_ref.chunks_closed => ActiveEvent::Chunk(chunk),
                    completion = &mut active_ref.task => ActiveEvent::Completed(completion),
                }
            }
        } else {
            ActiveEvent::Input(input_receiver.recv().await)
        };

        match input {
            ActiveEvent::Chunk(Some(chunk)) => {
                let current = active.as_mut().ok_or(ProtocolFailure::TaskFailed)?;
                if current.cancellation_deadline.is_some() {
                    continue;
                }
                if current.delivery != Delivery::Incremental {
                    input_task.abort();
                    return Err(ProtocolFailure::TaskFailed);
                }
                if !current.began {
                    let params = if let Some(metadata) = current.pcm_metadata {
                        json!({
                            "request_id": current.id,
                            "format": current.audio_format,
                            "sample_rate_hz": metadata.sample_rate_hz,
                            "channels": metadata.channels
                        })
                    } else {
                        json!({
                            "request_id": current.id,
                            "format": current.audio_format
                        })
                    };
                    write_event(&mut stdout, "synthesis.audio_begin", params).await?;
                    current.began = true;
                }
                write_frame(&mut stdout, AUDIO_KIND, &chunk).await?;
                current.sent_bytes += chunk.len();
                current.sent_frames += 1;
            }
            ActiveEvent::Chunk(None) => {
                let current = active.as_mut().ok_or(ProtocolFailure::TaskFailed)?;
                current.chunks_closed = true;
            }
            ActiveEvent::Completed(completion) => {
                let current = active.take().ok_or(ProtocolFailure::TaskFailed)?;
                if current.cancellation_deadline.is_some() {
                    write_error(
                        &mut stdout,
                        &current.id,
                        &WireError::new("cancelled", "synthesis was cancelled"),
                    )
                    .await?;
                    continue;
                }
                let Ok(outcome) = completion else {
                    write_error(
                        &mut stdout,
                        &current.id,
                        &WireError::new("internal", "synthesis failed internally"),
                    )
                    .await?;
                    input_task.abort();
                    return Err(ProtocolFailure::TaskFailed);
                };
                write_synthesis_outcome(&mut stdout, current, outcome).await?;
            }
            ActiveEvent::CancellationExpired => {
                if let Some(current) = active.take() {
                    current.task.abort();
                }
                input_task.abort();
                return Err(ProtocolFailure::CancellationStuck);
            }
            ActiveEvent::Input(None | Some(InputEvent::Eof)) => {
                if let Some(current) = active.take() {
                    current.cancellation.cancel();
                    let _ = await_synthesis_stop(current).await;
                }
                input_task.abort();
                return Ok(());
            }
            ActiveEvent::Input(Some(InputEvent::Fatal(error))) => {
                if let Some(current) = active.take() {
                    current.cancellation.cancel();
                    current.task.abort();
                }
                input_task.abort();
                return Err(error);
            }
            ActiveEvent::Input(Some(InputEvent::Control(value))) => {
                let request = match parse_request(&value) {
                    Ok(request) => request,
                    Err((Some(id), error)) => {
                        write_error(&mut stdout, &id, &error).await?;
                        continue;
                    }
                    Err((None, _)) => {
                        input_task.abort();
                        return Err(ProtocolFailure::InvalidControl);
                    }
                };

                if active
                    .as_ref()
                    .is_some_and(|current| current.id == request.id)
                {
                    let current = active.take().ok_or(ProtocolFailure::TaskFailed)?;
                    current.cancellation.cancel();
                    current.task.abort();
                    input_task.abort();
                    return Err(ProtocolFailure::InvalidControl);
                }

                if active.is_some() {
                    match request.method.as_str() {
                        "synthesis.cancel" => {
                            let params: CancelParams = match decode_params(&request.params) {
                                Ok(params) => params,
                                Err(error) => {
                                    write_error(&mut stdout, &request.id, &error).await?;
                                    continue;
                                }
                            };
                            if !is_request_id(&params.request_id) {
                                write_error(
                                    &mut stdout,
                                    &request.id,
                                    &WireError::new(
                                        "invalid_message",
                                        "cancellation target ID is invalid",
                                    ),
                                )
                                .await?;
                                continue;
                            }
                            let current = active.as_mut().ok_or(ProtocolFailure::TaskFailed)?;
                            if params.request_id == current.id {
                                current.cancellation.cancel();
                                current
                                    .cancellation_deadline
                                    .get_or_insert_with(|| Instant::now() + CANCELLATION_GRACE);
                                write_result(&mut stdout, &request.id, json!({"accepted": true}))
                                    .await?;
                            } else {
                                write_result(&mut stdout, &request.id, json!({"accepted": false}))
                                    .await?;
                            }
                        }
                        "session.shutdown" => {
                            if let Err(error) = require_empty_params(&request.params) {
                                write_error(&mut stdout, &request.id, &error).await?;
                                continue;
                            }
                            let current = active.take().ok_or(ProtocolFailure::TaskFailed)?;
                            let current_id = current.id.clone();
                            current.cancellation.cancel();
                            if await_synthesis_stop(current).await.is_err() {
                                input_task.abort();
                                return Err(ProtocolFailure::CancellationStuck);
                            }
                            write_error(
                                &mut stdout,
                                &current_id,
                                &WireError::new("cancelled", "synthesis was cancelled"),
                            )
                            .await?;
                            write_result(&mut stdout, &request.id, json!({"accepted": true}))
                                .await?;
                            input_task.abort();
                            return Ok(());
                        }
                        _ => {
                            write_error(
                                &mut stdout,
                                &request.id,
                                &WireError::new("busy", "a synthesis request is already active"),
                            )
                            .await?;
                        }
                    }
                    continue;
                }

                if request.method == "protocol.hello" {
                    if session.is_some() {
                        write_error(
                            &mut stdout,
                            &request.id,
                            &WireError::new(
                                "invalid_state",
                                "protocol hello was already completed",
                            ),
                        )
                        .await?;
                        continue;
                    }
                    match handle_hello(&request.params) {
                        Ok((chosen_session, result)) => {
                            session = Some(chosen_session);
                            write_result(&mut stdout, &request.id, result).await?;
                        }
                        Err(error) => write_error(&mut stdout, &request.id, &error).await?,
                    }
                    continue;
                }

                let Some(chosen_session) = session else {
                    write_error(
                        &mut stdout,
                        &request.id,
                        &WireError::new(
                            "invalid_state",
                            "protocol hello must be the first request",
                        ),
                    )
                    .await?;
                    continue;
                };

                if request.method == "session.shutdown" {
                    if let Err(error) = require_empty_params(&request.params) {
                        write_error(&mut stdout, &request.id, &error).await?;
                        continue;
                    }
                    write_result(&mut stdout, &request.id, json!({"accepted": true})).await?;
                    input_task.abort();
                    return Ok(());
                }

                if request.method == "session.initialize" {
                    if chosen_session == Session::Inspect {
                        write_error(
                            &mut stdout,
                            &request.id,
                            &WireError::new(
                                "wrong_session",
                                "inspect sessions cannot be initialized",
                            ),
                        )
                        .await?;
                        continue;
                    }
                    if initialized {
                        write_error(
                            &mut stdout,
                            &request.id,
                            &WireError::new("invalid_state", "session is already initialized"),
                        )
                        .await?;
                        continue;
                    }
                    match chosen_session {
                        Session::Runtime => match initialize_runtime(&request.params) {
                            Ok(state) => {
                                let audio_deliveries = state.audio_deliveries.clone();
                                let schema = utterance_options_schema();
                                let digest = utterance_schema_digest(&schema)
                                    .map_err(|_| ProtocolFailure::TaskFailed)?;
                                runtime = Some(state);
                                initialized = true;
                                write_result(
                                    &mut stdout,
                                    &request.id,
                                    json!({
                                        "ready": true,
                                        "audio_deliveries": audio_deliveries,
                                        "utterance_options_schema": schema,
                                        "utterance_options_schema_digest": digest
                                    }),
                                )
                                .await?;
                            }
                            Err(error) => write_error(&mut stdout, &request.id, &error).await?,
                        },
                        Session::Management => match initialize_management(&request.params) {
                            Ok(options) => {
                                management = Some(options);
                                initialized = true;
                                write_result(&mut stdout, &request.id, json!({"ready": true}))
                                    .await?;
                            }
                            Err(error) => write_error(&mut stdout, &request.id, &error).await?,
                        },
                        Session::Inspect => unreachable!("inspect initialization rejected above"),
                    }
                    continue;
                }

                if chosen_session == Session::Inspect {
                    let (code, message) = if is_runtime_method(&request.method)
                        || is_management_method(&request.method)
                    {
                        (
                            "wrong_session",
                            "method is unavailable in an inspect session",
                        )
                    } else {
                        ("method_not_supported", "unknown protocol method")
                    };
                    write_error(&mut stdout, &request.id, &WireError::new(code, message)).await?;
                    continue;
                }

                if !initialized {
                    write_error(
                        &mut stdout,
                        &request.id,
                        &WireError::new("invalid_state", "session is not initialized"),
                    )
                    .await?;
                    continue;
                }

                match (chosen_session, request.method.as_str()) {
                    (Session::Runtime, "runtime.health") => {
                        if let Err(error) = require_empty_params(&request.params) {
                            write_error(&mut stdout, &request.id, &error).await?;
                        } else {
                            write_result(&mut stdout, &request.id, json!({"status": "ready"}))
                                .await?;
                        }
                    }
                    (Session::Runtime, "synthesis.start") => {
                        let params: SynthesisParams = match decode_params(&request.params) {
                            Ok(params) => params,
                            Err(error) => {
                                write_error(&mut stdout, &request.id, &error).await?;
                                continue;
                            }
                        };
                        let state = runtime.as_ref().ok_or(ProtocolFailure::TaskFailed)?;
                        let Some((delivery, upstream_format)) =
                            selected_delivery(&state.audio_deliveries, &params.audio_delivery)
                        else {
                            write_error(
                                &mut stdout,
                                &request.id,
                                &WireError::new(
                                    "unsupported_audio_delivery",
                                    "requested audio delivery is unavailable in this runtime",
                                ),
                            )
                            .await?;
                            continue;
                        };
                        let Ok(utterance_options): Result<UtteranceOptions, _> =
                            serde_json::from_value(Value::Object(params.utterance_options.clone()))
                        else {
                            write_error(
                                &mut stdout,
                                &request.id,
                                &WireError::new(
                                    "invalid_utterance_options",
                                    "utterance options do not match the resolved schema",
                                ),
                            )
                            .await?;
                            continue;
                        };
                        if utterance_options.validate().is_err() {
                            write_error(
                                &mut stdout,
                                &request.id,
                                &WireError::new(
                                    "invalid_utterance_options",
                                    "utterance options do not match the resolved schema",
                                ),
                            )
                            .await?;
                            continue;
                        }
                        let text_length = params.text.chars().count();
                        if text_length == 0
                            || text_length > state.max_text_code_points
                            || params.text.contains('\0')
                        {
                            write_error(
                                &mut stdout,
                                &request.id,
                                &WireError::new(
                                    "invalid_text",
                                    "text is empty or exceeds the negotiated code-point limit",
                                ),
                            )
                            .await?;
                            continue;
                        }
                        let cancellation = CancellationToken::new();
                        let synthesis_config = SynthesisConfig {
                            resolved: state.resolved.clone(),
                            audio_format: upstream_format,
                            voice: utterance_options.voice.unwrap_or_else(|| "alloy".into()),
                            speed: utterance_options.speed,
                            instructions: utterance_options.instructions,
                            max_audio_bytes: state.max_audio_bytes,
                            timeout: state.synthesis_timeout,
                            incremental: delivery == Delivery::Incremental,
                        };
                        let task_cancellation = cancellation.clone();
                        let (audio_sender, chunks) = tokio::sync::mpsc::channel(4);
                        let task = tokio::spawn(async move {
                            http::synthesize(
                                synthesis_config,
                                params.text,
                                task_cancellation,
                                audio_sender,
                            )
                            .await
                        });
                        active = Some(ActiveSynthesis {
                            id: request.id,
                            cancellation,
                            cancellation_deadline: None,
                            delivery,
                            audio_format: http_format_name(upstream_format),
                            pcm_metadata: (upstream_format == HttpAudioFormat::Pcm)
                                .then_some(state.resolved.pcm_metadata)
                                .flatten(),
                            chunks,
                            chunks_closed: false,
                            began: false,
                            sent_bytes: 0,
                            sent_frames: 0,
                            task,
                        });
                    }
                    (Session::Runtime, "synthesis.cancel") => {
                        if let Err(error) = decode_params::<CancelParams>(&request.params) {
                            write_error(&mut stdout, &request.id, &error).await?;
                        } else {
                            write_result(&mut stdout, &request.id, json!({"accepted": false}))
                                .await?;
                        }
                    }
                    (Session::Management, "provider.validate") => {
                        if let Err(error) = require_empty_params(&request.params) {
                            write_error(&mut stdout, &request.id, &error).await?;
                        } else {
                            let options = management.as_ref().ok_or(ProtocolFailure::TaskFailed)?;
                            let missing = options.missing_required_options();
                            let (status, issues) = if missing.is_empty() {
                                ("ready", Vec::new())
                            } else {
                                let names = missing.join(", ");
                                (
                                    "incomplete",
                                    vec![json!({
                                        "severity": "error",
                                        "code": "missing_required_options",
                                        "message": format!("Required provider options are missing: {names}"),
                                        "remediation": format!("Configure these provider options: {names}")
                                    })],
                                )
                            };
                            write_result(
                                &mut stdout,
                                &request.id,
                                json!({"status": status, "issues": issues}),
                            )
                            .await?;
                        }
                    }
                    (
                        Session::Management,
                        "catalog.items" | "prepare.plan" | "prepare.apply" | "remove.plan"
                        | "remove.apply" | "asset.import",
                    ) => {
                        write_error(
                            &mut stdout,
                            &request.id,
                            &WireError::new(
                                "method_not_supported",
                                "the provider does not support this management method",
                            ),
                        )
                        .await?;
                    }
                    (Session::Runtime, method) if is_management_method(method) => {
                        write_error(
                            &mut stdout,
                            &request.id,
                            &WireError::new(
                                "wrong_session",
                                "management method is unavailable in a runtime session",
                            ),
                        )
                        .await?;
                    }
                    (Session::Management, method) if is_runtime_method(method) => {
                        write_error(
                            &mut stdout,
                            &request.id,
                            &WireError::new(
                                "wrong_session",
                                "runtime method is unavailable in a management session",
                            ),
                        )
                        .await?;
                    }
                    _ => {
                        write_error(
                            &mut stdout,
                            &request.id,
                            &WireError::new("method_not_supported", "unknown protocol method"),
                        )
                        .await?;
                    }
                }
            }
        }
    }
}

fn handle_hello(params: &Value) -> Result<(Session, Value), WireError> {
    let hello: HelloParams = decode_params(params)?;
    if hello
        .versions
        .iter()
        .any(|version| *version > MAX_SAFE_JSON_INTEGER)
    {
        return Err(WireError::new(
            "invalid_message",
            "protocol versions contain an out-of-range integer",
        ));
    }
    if hello.protocol != "utterpipe.tts" || !hello.versions.contains(&1) {
        return Err(WireError::new(
            "unsupported_protocol",
            "the host did not offer utterpipe.tts protocol major 1",
        ));
    }
    if hello.expected_provider != PROVIDER_SLUG {
        return Err(WireError::new(
            "provider_mismatch",
            "expected provider does not match this provider",
        ));
    }
    if !hello
        .utterance_schema_profiles
        .iter()
        .any(|profile| profile == UTTERANCE_SCHEMA_PROFILE)
    {
        return Err(WireError::new(
            "unsupported_schema_profile",
            "the host did not offer utterpipe.utterance-options/1",
        ));
    }
    if hello.host.name.is_empty() || hello.host.version.is_empty() {
        return Err(WireError::new(
            "invalid_message",
            "hello identity fields are empty",
        ));
    }
    let session = match hello.session.as_str() {
        "inspect" => Session::Inspect,
        "runtime" => Session::Runtime,
        "management" => Session::Management,
        _ => return Err(WireError::new("invalid_message", "unknown session type")),
    };
    Ok((
        session,
        json!({
            "protocol": "utterpipe.tts",
            "version": 1,
            "framing": "UTP1",
            "provider": {
                "slug": PROVIDER_SLUG,
                "name": PROVIDER_NAME,
                "vendor": PROVIDER_VENDOR,
                "version": PROVIDER_VERSION
            },
            "capabilities": ["synthesis", "synthesis.cancel"],
            "audio_deliveries": supported_audio_deliveries(),
            "utterance_schema_profile": UTTERANCE_SCHEMA_PROFILE,
            "provider_options_schema": provider_options_schema(),
            "management_options_schema": management_options_schema(),
            "catalogs": [],
            "import_kinds": []
        }),
    ))
}

fn initialize_runtime(params: &Value) -> Result<RuntimeState, WireError> {
    let params: RuntimeInitializeParams = decode_params(params)?;
    let data_path = Path::new(&params.data_dir);
    let cache_path = Path::new(&params.cache_dir);
    if !data_path.is_absolute() || !cache_path.is_absolute() || paths_overlap(data_path, cache_path)
    {
        return Err(WireError::new(
            "invalid_message",
            "data_dir and cache_dir must be distinct, non-nested absolute paths",
        ));
    }
    if params.limits.max_text_code_points > MAX_SAFE_JSON_INTEGER
        || params.limits.max_audio_bytes > MAX_SAFE_JSON_INTEGER
        || params.limits.synthesis_timeout_ms > MAX_SAFE_JSON_INTEGER
        || params.limits.max_audio_bytes > u64::from(u32::MAX)
    {
        return Err(WireError::new(
            "invalid_message",
            "a negotiated limit exceeds the protocol integer range",
        ));
    }
    if params.limits.max_text_code_points == 0
        || params.limits.max_audio_bytes == 0
        || params.limits.synthesis_timeout_ms == 0
    {
        return Err(WireError::new(
            "invalid_message",
            "all negotiated limits must be positive",
        ));
    }
    let max_audio_bytes =
        usize::try_from(params.limits.max_audio_bytes.min(MAX_AUDIO_BYTES as u64))
            .map_err(|_| WireError::new("invalid_message", "audio limit is unsupported"))?;
    let max_text_code_points = usize::try_from(
        params
            .limits
            .max_text_code_points
            .min(MAX_TEXT_CODE_POINTS as u64),
    )
    .map_err(|_| WireError::new("invalid_message", "text limit is unsupported"))?;
    let synthesis_timeout = Duration::from_millis(params.limits.synthesis_timeout_ms);
    if std::time::Instant::now()
        .checked_add(synthesis_timeout)
        .is_none()
    {
        return Err(WireError::new(
            "invalid_message",
            "synthesis timeout is too large for this platform",
        ));
    }
    let options: ProviderOptions = serde_json::from_value(params.provider_options.clone())
        .map_err(|_| WireError::new("invalid_provider_options", "provider options are invalid"))?;
    let resolved = options
        .validate_and_resolve()
        .map_err(|error| WireError::new("invalid_provider_options", error.public_message()))?;
    let audio_deliveries = resolve_audio_deliveries(&resolved, &params)?;

    Ok(RuntimeState {
        resolved,
        max_text_code_points,
        max_audio_bytes,
        synthesis_timeout,
        audio_deliveries,
    })
}

fn initialize_management(params: &Value) -> Result<ManagementOptions, WireError> {
    let params: ManagementInitializeParams = decode_params(params)?;
    let data_path = Path::new(&params.data_dir);
    let cache_path = Path::new(&params.cache_dir);
    if !data_path.is_absolute() || !cache_path.is_absolute() || paths_overlap(data_path, cache_path)
    {
        return Err(WireError::new(
            "invalid_message",
            "data_dir and cache_dir must be distinct, non-nested absolute paths",
        ));
    }
    let options: ManagementOptions = serde_json::from_value(params.provider_options)
        .map_err(|_| WireError::new("invalid_provider_options", "provider options are invalid"))?;
    options
        .validate_partial()
        .map_err(|error| WireError::new("invalid_provider_options", error.public_message()))?;
    Ok(options)
}

fn resolve_audio_deliveries(
    resolved: &ResolvedOptions,
    params: &RuntimeInitializeParams,
) -> Result<Vec<AudioDelivery>, WireError> {
    if params.accepted_audio_deliveries.is_empty()
        || params
            .accepted_audio_deliveries
            .iter()
            .enumerate()
            .any(|(index, delivery)| params.accepted_audio_deliveries[..index].contains(delivery))
    {
        return Err(WireError::new(
            "invalid_message",
            "accepted audio deliveries must be nonempty and unique",
        ));
    }
    if params
        .accepted_audio_deliveries
        .iter()
        .any(|candidate| delivery_pair(candidate).is_none())
    {
        return Err(WireError::new(
            "invalid_message",
            "accepted audio deliveries contain an unsupported pair",
        ));
    }
    let audio_deliveries: Vec<_> = params
        .accepted_audio_deliveries
        .iter()
        .filter(|candidate| {
            delivery_pair(candidate).is_some_and(|(_, format)| {
                format != HttpAudioFormat::Pcm || resolved.pcm_metadata.is_some()
            })
        })
        .cloned()
        .collect();
    if audio_deliveries.is_empty() {
        if params.accepted_audio_deliveries.iter().any(|candidate| {
            delivery_pair(candidate).is_some_and(|(_, format)| format == HttpAudioFormat::Pcm)
        }) {
            return Err(WireError::new(
                "invalid_provider_options",
                "pcm_sample_rate_hz and pcm_channels are required when raw PCM is offered",
            ));
        }
        return Err(WireError::new(
            "invalid_message",
            "the host did not offer a compatible audio delivery",
        ));
    }
    Ok(audio_deliveries)
}

fn selected_delivery(
    available: &[AudioDelivery],
    requested: &AudioDelivery,
) -> Option<(Delivery, HttpAudioFormat)> {
    available
        .contains(requested)
        .then(|| delivery_pair(requested))
        .flatten()
}

fn supported_audio_deliveries() -> Value {
    json!([
        {"mode":"complete", "format":WAV_FORMAT},
        {"mode":"incremental", "format":PCM_FORMAT},
        {"mode":"complete", "format":MP3_FORMAT},
        {"mode":"incremental", "format":MP3_FORMAT},
        {"mode":"complete", "format":OGG_OPUS_FORMAT},
        {"mode":"incremental", "format":OGG_OPUS_FORMAT},
        {"mode":"complete", "format":AAC_FORMAT},
        {"mode":"incremental", "format":AAC_FORMAT},
        {"mode":"complete", "format":FLAC_FORMAT},
        {"mode":"incremental", "format":FLAC_FORMAT}
    ])
}

fn delivery_pair(candidate: &AudioDelivery) -> Option<(Delivery, HttpAudioFormat)> {
    match (candidate.mode.as_str(), candidate.format.as_str()) {
        ("complete", WAV_FORMAT) => Some((Delivery::Complete, HttpAudioFormat::Wav)),
        ("incremental", PCM_FORMAT) => Some((Delivery::Incremental, HttpAudioFormat::Pcm)),
        ("complete", MP3_FORMAT) => Some((Delivery::Complete, HttpAudioFormat::Mp3)),
        ("incremental", MP3_FORMAT) => Some((Delivery::Incremental, HttpAudioFormat::Mp3)),
        ("complete", OGG_OPUS_FORMAT) => Some((Delivery::Complete, HttpAudioFormat::Opus)),
        ("incremental", OGG_OPUS_FORMAT) => Some((Delivery::Incremental, HttpAudioFormat::Opus)),
        ("complete", AAC_FORMAT) => Some((Delivery::Complete, HttpAudioFormat::Aac)),
        ("incremental", AAC_FORMAT) => Some((Delivery::Incremental, HttpAudioFormat::Aac)),
        ("complete", FLAC_FORMAT) => Some((Delivery::Complete, HttpAudioFormat::Flac)),
        ("incremental", FLAC_FORMAT) => Some((Delivery::Incremental, HttpAudioFormat::Flac)),
        _ => None,
    }
}

fn utterance_schema_digest(schema: &Value) -> Result<String, serde_json::Error> {
    let canonical = serde_json_canonicalizer::to_vec(schema)?;
    let digest = Sha256::digest(canonical);
    Ok(format!("sha256:{digest:x}"))
}

fn is_runtime_method(method: &str) -> bool {
    matches!(
        method,
        "runtime.health" | "synthesis.start" | "synthesis.cancel"
    )
}

fn is_management_method(method: &str) -> bool {
    matches!(
        method,
        "provider.validate"
            | "catalog.items"
            | "prepare.plan"
            | "prepare.apply"
            | "remove.plan"
            | "remove.apply"
            | "asset.import"
    )
}

async fn write_synthesis_outcome<W: AsyncWrite + Unpin>(
    writer: &mut W,
    active: ActiveSynthesis,
    outcome: Result<SynthesisOutput, SynthesisError>,
) -> Result<(), ProtocolFailure> {
    match outcome {
        Ok(SynthesisOutput::Complete {
            bytes,
            format,
            wav_metadata,
        }) if active.delivery == Delivery::Complete
            && http_format_name(format) == active.audio_format
            && !active.began
            && active.sent_bytes == 0
            && active.sent_frames == 0 =>
        {
            let mut audio = json!({
                "format": active.audio_format,
                "byte_length": bytes.len()
            });
            if let Some(metadata) = wav_metadata {
                audio["sample_rate_hz"] = json!(metadata.sample_rate_hz);
                audio["channels"] = json!(metadata.channels);
            }
            write_result(writer, &active.id, json!({"audio": audio})).await?;
            write_frame(writer, AUDIO_KIND, &bytes).await
        }
        Ok(SynthesisOutput::Incremental {
            byte_length,
            frame_count,
            format,
            pcm_metadata,
        }) if active.delivery == Delivery::Incremental
            && http_format_name(format) == active.audio_format
            && active.began
            && active.sent_bytes == byte_length
            && active.sent_frames == frame_count
            && active.pcm_metadata == pcm_metadata =>
        {
            let mut audio = json!({
                "format": active.audio_format,
                "byte_length": byte_length,
                "frame_count": frame_count
            });
            if let Some(metadata) = pcm_metadata {
                audio["sample_rate_hz"] = json!(metadata.sample_rate_hz);
                audio["channels"] = json!(metadata.channels);
            }
            write_result(writer, &active.id, json!({"audio": audio})).await
        }
        Ok(_) => {
            write_error(
                writer,
                &active.id,
                &WireError::new(
                    "synthesis_failed",
                    "speech delivery produced inconsistent audio metadata or frame counts",
                ),
            )
            .await
        }
        Err(error) => {
            let wire_error = WireError::new(error.protocol_code(), error.to_string());
            write_error(writer, &active.id, &wire_error).await
        }
    }
}

fn http_format_name(format: HttpAudioFormat) -> &'static str {
    match format {
        HttpAudioFormat::Wav => WAV_FORMAT,
        HttpAudioFormat::Pcm => PCM_FORMAT,
        HttpAudioFormat::Mp3 => MP3_FORMAT,
        HttpAudioFormat::Opus => OGG_OPUS_FORMAT,
        HttpAudioFormat::Aac => AAC_FORMAT,
        HttpAudioFormat::Flac => FLAC_FORMAT,
    }
}

async fn await_synthesis_stop(mut active: ActiveSynthesis) -> Result<(), ProtocolFailure> {
    let deadline = Instant::now() + CANCELLATION_GRACE;
    loop {
        tokio::select! {
            chunk = active.chunks.recv(), if !active.chunks_closed => {
                if chunk.is_none() {
                    active.chunks_closed = true;
                }
            }
            result = &mut active.task => {
                return result.map(|_| ()).map_err(|_| ProtocolFailure::TaskFailed);
            }
            () = tokio::time::sleep_until(deadline) => {
                active.task.abort();
                return Err(ProtocolFailure::CancellationStuck);
            }
        }
    }
}

async fn read_input<R: AsyncRead + Unpin>(
    mut reader: R,
    sender: tokio::sync::mpsc::Sender<InputEvent>,
) {
    loop {
        match read_frame(&mut reader).await {
            Ok(Some(value)) => {
                if sender.send(InputEvent::Control(value)).await.is_err() {
                    return;
                }
            }
            Ok(None) => {
                let _ = sender.send(InputEvent::Eof).await;
                return;
            }
            Err(error) => {
                let _ = sender.send(InputEvent::Fatal(error)).await;
                return;
            }
        }
    }
}

async fn read_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<Option<Value>, ProtocolFailure> {
    let mut header = [0_u8; HEADER_LENGTH];
    let read = reader
        .read(&mut header[..1])
        .await
        .map_err(|_| ProtocolFailure::Input)?;
    if read == 0 {
        return Ok(None);
    }
    reader
        .read_exact(&mut header[1..])
        .await
        .map_err(|_| ProtocolFailure::Frame("truncated header"))?;
    if &header[..4] != MAGIC {
        return Err(ProtocolFailure::Frame("bad magic"));
    }
    if header[4] != CONTROL_KIND {
        return Err(ProtocolFailure::Frame("host sent a non-control frame"));
    }
    if header[5] != 0 || header[6] != 0 || header[7] != 0 {
        return Err(ProtocolFailure::Frame("nonzero flags or reserved bytes"));
    }
    let length = u32::from_be_bytes([header[8], header[9], header[10], header[11]]) as usize;
    if !(2..=MAX_CONTROL_BYTES).contains(&length) {
        return Err(ProtocolFailure::Frame(
            "control payload length is out of bounds",
        ));
    }
    let mut payload = vec![0_u8; length];
    reader
        .read_exact(&mut payload)
        .await
        .map_err(|_| ProtocolFailure::Frame("truncated payload"))?;
    decode_strict_json(&payload).map(Some)
}

async fn write_result<W: AsyncWrite + Unpin>(
    writer: &mut W,
    id: &str,
    result: Value,
) -> Result<(), ProtocolFailure> {
    write_control(
        writer,
        &json!({"kind": "response", "id": id, "result": result}),
    )
    .await
}

async fn write_error<W: AsyncWrite + Unpin>(
    writer: &mut W,
    id: &str,
    error: &WireError,
) -> Result<(), ProtocolFailure> {
    write_control(
        writer,
        &json!({
            "kind": "response",
            "id": id,
            "error": {"code": error.code, "message": error.message}
        }),
    )
    .await
}

async fn write_event<W: AsyncWrite + Unpin>(
    writer: &mut W,
    event: &str,
    params: Value,
) -> Result<(), ProtocolFailure> {
    write_control(
        writer,
        &json!({"kind": "event", "event": event, "params": params}),
    )
    .await
}

async fn write_control<W: AsyncWrite + Unpin>(
    writer: &mut W,
    value: &Value,
) -> Result<(), ProtocolFailure> {
    let payload = serde_json::to_vec(value).map_err(|_| ProtocolFailure::Output)?;
    if !(2..=MAX_CONTROL_BYTES).contains(&payload.len()) {
        return Err(ProtocolFailure::Output);
    }
    write_frame(writer, CONTROL_KIND, &payload).await
}

async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    kind: u8,
    payload: &[u8],
) -> Result<(), ProtocolFailure> {
    let length = u32::try_from(payload.len()).map_err(|_| ProtocolFailure::Output)?;
    let mut header = [0_u8; HEADER_LENGTH];
    header[..4].copy_from_slice(MAGIC);
    header[4] = kind;
    header[8..12].copy_from_slice(&length.to_be_bytes());
    writer
        .write_all(&header)
        .await
        .map_err(|_| ProtocolFailure::Output)?;
    writer
        .write_all(payload)
        .await
        .map_err(|_| ProtocolFailure::Output)?;
    writer.flush().await.map_err(|_| ProtocolFailure::Output)
}

fn parse_request(value: &Value) -> Result<Request, (Option<String>, WireError)> {
    let Some(object) = value.as_object() else {
        return Err((
            None,
            WireError::new("invalid_message", "control message must be an object"),
        ));
    };
    let id = object.get("id").and_then(Value::as_str).map(str::to_owned);
    let valid_id = id
        .as_deref()
        .filter(|value| is_request_id(value))
        .map(str::to_owned);
    if object.get("kind").and_then(Value::as_str) != Some("request") {
        return Err((
            valid_id,
            WireError::new("invalid_message", "control kind must be request"),
        ));
    }
    let Some(id) = valid_id else {
        return Err((
            None,
            WireError::new("invalid_message", "request ID is invalid"),
        ));
    };
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        return Err((
            Some(id),
            WireError::new("invalid_message", "request method is missing"),
        ));
    };
    let Some(params) = object.get("params") else {
        return Err((
            Some(id),
            WireError::new("invalid_message", "request params are missing"),
        ));
    };
    if !params.is_object() {
        return Err((
            Some(id),
            WireError::new("invalid_message", "request params must be an object"),
        ));
    }
    Ok(Request {
        id,
        method: method.to_owned(),
        params: params.clone(),
    })
}

fn is_request_id(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn decode_params<T: for<'de> Deserialize<'de>>(params: &Value) -> Result<T, WireError> {
    serde_json::from_value(params.clone())
        .map_err(|_| WireError::new("invalid_message", "request parameters are invalid"))
}

fn require_empty_params(params: &Value) -> Result<(), WireError> {
    if params.as_object().is_some_and(Map::is_empty) {
        Ok(())
    } else {
        Err(WireError::new(
            "invalid_message",
            "request parameters must be empty",
        ))
    }
}

fn sanitize_message(message: &str) -> String {
    let mut sanitized = message.replace(['\r', '\n'], " ");
    if sanitized.chars().count() > 512 {
        sanitized = sanitized.chars().take(509).collect::<String>();
        sanitized.push_str("...");
    }
    sanitized
}

fn decode_strict_json(payload: &[u8]) -> Result<Value, ProtocolFailure> {
    let mut deserializer = serde_json::Deserializer::from_slice(payload);
    let value =
        StrictValue::deserialize(&mut deserializer).map_err(|_| ProtocolFailure::InvalidControl)?;
    deserializer
        .end()
        .map_err(|_| ProtocolFailure::InvalidControl)?;
    Ok(value.0)
}

struct StrictValue(Value);

impl<'de> Deserialize<'de> for StrictValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(StrictValueVisitor)
    }
}

struct StrictValueVisitor;

impl<'de> Visitor<'de> for StrictValueVisitor {
    type Value = StrictValue;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value without duplicate object keys")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
        Ok(StrictValue(Value::Bool(value)))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
        Ok(StrictValue(Value::Number(Number::from(value))))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
        Ok(StrictValue(Value::Number(Number::from(value))))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        Number::from_f64(value)
            .map(Value::Number)
            .map(StrictValue)
            .ok_or_else(|| E::custom("JSON number is not finite"))
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
        Ok(StrictValue(Value::String(value.to_owned())))
    }

    fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
        Ok(StrictValue(Value::String(value)))
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(StrictValue(Value::Null))
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(StrictValue(Value::Null))
    }

    fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut values = Vec::new();
        while let Some(value) = sequence.next_element::<StrictValue>()? {
            values.push(value.0);
        }
        Ok(StrictValue(Value::Array(values)))
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut values = Map::new();
        while let Some((key, value)) = map.next_entry::<String, StrictValue>()? {
            if values.insert(key, value.0).is_some() {
                return Err(serde::de::Error::custom("duplicate JSON object key"));
            }
        }
        Ok(StrictValue(Value::Object(values)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_duplicate_keys_recursively() {
        assert!(decode_strict_json(br#"{"kind":"request","kind":"event"}"#).is_err());
        assert!(decode_strict_json(br#"{"a":{"x":1,"x":2}}"#).is_err());
    }

    #[test]
    fn accepts_unknown_envelope_members() {
        let value = decode_strict_json(
            br#"{"kind":"request","id":"r.1","method":"runtime.health","params":{},"future":true}"#,
        )
        .unwrap();
        assert_eq!(parse_request(&value).unwrap().id, "r.1");
    }

    #[tokio::test]
    async fn frame_round_trip() {
        let value = json!({"kind":"request","id":"r","method":"runtime.health","params":{}});
        let mut bytes = Vec::new();
        write_control(&mut bytes, &value).await.unwrap();
        let parsed = read_frame(&mut bytes.as_slice()).await.unwrap().unwrap();
        assert_eq!(parsed, value);
    }
}
