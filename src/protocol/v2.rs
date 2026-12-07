//! Protocol major 2 (`UtterPipe` SPEC-V2): UTP2 framing, credit-controlled
//! audio streams, and several upstream requests at once.
//!
//! Each synthesis is one async HTTP request on the shared client. The
//! `max_concurrent_requests` provider option caps the synthesis slots, since
//! the provider cannot tell how many requests the server handles at once. This
//! loop is the only writer, which keeps the ordering rules: `stream.open`
//! before data, `END` before the terminal response, and on cancel `ABORT`, the
//! cancel response, then `cancelled`.
//!
//! Upstream reads are not paced by credit, so the synthesis deadline never
//! waits on the host: audio it has no credit for waits here, bounded by the
//! negotiated `max_audio_bytes`.

use std::collections::BTreeMap;

use tokio::sync::mpsc;

#[allow(clippy::wildcard_imports)]
use super::*;
use crate::{audio::WavMetadata, config::MAX_CONCURRENT_REQUESTS};

/// Management calls answer at once, so they never overlap.
pub const MAX_MANAGEMENT_SLOTS: u32 = 1;

const UTP2_MAGIC: &[u8; 4] = b"UTP2";
const UTP2_HEADER_LENGTH: usize = 16;
const CONTROL: u8 = 0x01;
const DATA: u8 = 0x02;
const END: u8 = 0b01;
const ABORT: u8 = 0b10;
const MAX_DATA_BYTES: usize = 1_048_576;
const DEFAULT_WINDOW: u64 = 262_144;
const MIN_WINDOW: u64 = 65_536;
const MAX_WINDOW: u64 = 16_777_216;
const MAX_GRANT: u64 = 16_777_216;

/// A validated frame. Host data frames are fatal in the core, so only the
/// kind and payload matter here.
struct Frame {
    kind: u8,
    payload: Vec<u8>,
}

/// One UTP2 frame, validated as SPEC-V2 §4.2 requires; `None` at clean EOF.
async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Option<Frame>, ()> {
    let mut header = [0_u8; UTP2_HEADER_LENGTH];
    match reader.read(&mut header[..1]).await {
        Ok(0) => return Ok(None),
        Ok(_) => {}
        Err(_) => return Err(()),
    }
    reader.read_exact(&mut header[1..]).await.map_err(|_| ())?;
    let kind = header[4];
    let flags = header[5];
    let stream = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
    let length = u32::from_be_bytes([header[12], header[13], header[14], header[15]]) as usize;
    let valid = &header[..4] == UTP2_MAGIC
        && header[6..8] == [0, 0]
        && flags & !(END | ABORT) == 0
        && flags != END | ABORT
        && match kind {
            CONTROL => stream == 0 && flags == 0 && (2..=MAX_CONTROL_BYTES).contains(&length),
            DATA => stream != 0 && length <= MAX_DATA_BYTES && (flags != ABORT || length == 0),
            _ => false,
        };
    if !valid {
        return Err(());
    }
    let mut payload = vec![0_u8; length];
    reader.read_exact(&mut payload).await.map_err(|_| ())?;
    Ok(Some(Frame { kind, payload }))
}

async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    kind: u8,
    flags: u8,
    stream: u32,
    payload: &[u8],
) -> Result<(), ProtocolFailure> {
    let length = u32::try_from(payload.len()).map_err(|_| ProtocolFailure::Output)?;
    let mut header = [0_u8; UTP2_HEADER_LENGTH];
    header[..4].copy_from_slice(UTP2_MAGIC);
    header[4] = kind;
    header[5] = flags;
    header[8..12].copy_from_slice(&stream.to_be_bytes());
    header[12..].copy_from_slice(&length.to_be_bytes());
    let output = async {
        writer.write_all(&header).await?;
        writer.write_all(payload).await?;
        writer.flush().await
    };
    output.await.map_err(|_| ProtocolFailure::Output)
}

async fn write_control<W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &Value,
) -> Result<(), ProtocolFailure> {
    let payload = serde_json::to_vec(message).map_err(|_| ProtocolFailure::Output)?;
    if payload.len() > MAX_CONTROL_BYTES {
        return Err(ProtocolFailure::Output);
    }
    write_frame(writer, CONTROL, 0, 0, &payload).await
}

async fn write_result<W: AsyncWrite + Unpin>(
    writer: &mut W,
    id: &str,
    result: Value,
) -> Result<(), ProtocolFailure> {
    write_control(writer, &json!({"kind":"response","id":id,"result":result})).await
}

async fn write_error<W: AsyncWrite + Unpin>(
    writer: &mut W,
    id: &str,
    error: &WireError,
) -> Result<(), ProtocolFailure> {
    write_control(
        writer,
        &json!({"kind":"response","id":id,"error":{"code":error.code,"message":error.message}}),
    )
    .await
}

/// Major 2's additions to the hello result (SPEC-V2 §4.1, §7, §8.1). No
/// extensions are implemented, so a required offer cannot be met.
pub(super) fn hello_v2(offers: &[ExtensionOffer], result: &mut Value) -> Result<(), WireError> {
    if offers
        .iter()
        .any(|offer| offer.name.is_empty() || offer.versions.is_empty())
    {
        return Err(WireError::new(
            "invalid_message",
            "extension offers need a name and versions",
        ));
    }
    if offers.iter().any(|offer| offer.required) {
        return Err(WireError::new(
            "unsupported_extension",
            "this provider implements no protocol extensions",
        ));
    }
    result["version"] = json!(2);
    result["framing"] = json!("UTP2");
    result["extensions"] = json!([]);
    result["required_extensions"] = json!([]);
    result["max_slots"] = json!({
        "synthesis": MAX_CONCURRENT_REQUESTS,
        "management": MAX_MANAGEMENT_SLOTS
    });
    Ok(())
}

fn cancelled() -> WireError {
    WireError::new("cancelled", "synthesis was cancelled")
}

/// What a synthesis driver reports to the loop, in order per request.
enum Event {
    Chunk(String, Vec<u8>),
    Done(String, Result<SynthesisOutput, SynthesisError>),
    /// A request ignored cancellation past the grace period.
    Stuck,
}

/// An open audio stream and the bytes still waiting for credit.
struct Outgoing {
    stream: u32,
    pending: Vec<u8>,
    credit: u64,
    /// No more bytes will be added; the last piece carries `END`.
    finished: bool,
}

struct Active {
    delivery: Delivery,
    format: HttpAudioFormat,
    cancellation: CancellationToken,
    cancelled: bool,
    /// The driver has reported `Done`.
    done: bool,
    driver: JoinHandle<()>,
    received_bytes: usize,
    received_frames: usize,
    audio: Option<Outgoing>,
}

struct Provider {
    mode: Session,
    runtime: Option<RuntimeState>,
    management: Option<ManagementOptions>,
    synthesis_slots: u32,
    window: u64,
    next_stream: u32,
    active: BTreeMap<String, Active>,
}

/// Serves the rest of a session after a hello that selected major 2.
pub(super) async fn run<R, W>(
    reader: R,
    mut writer: W,
    mode: Session,
) -> Result<(), ProtocolFailure>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin,
{
    // A reader task, so a finishing request never interrupts a half-read
    // frame.
    let (input_tx, mut input) = mpsc::channel(16);
    let reader_task = tokio::spawn(async move {
        let mut reader = reader;
        loop {
            let frame = read_frame(&mut reader).await;
            let done = !matches!(frame, Ok(Some(_)));
            if let Some(frame) = frame.transpose()
                && input_tx.send(frame).await.is_err()
            {
                break;
            }
            if done {
                break;
            }
        }
    });
    let (event_tx, mut events) = mpsc::unbounded_channel();
    let mut provider = Provider {
        mode,
        runtime: None,
        management: None,
        synthesis_slots: 0,
        window: DEFAULT_WINDOW,
        next_stream: 1,
        active: BTreeMap::new(),
    };
    let result = loop {
        let step = tokio::select! {
            Some(event) = events.recv() => provider.event(event, &mut writer).await.map(|()| false),
            frame = input.recv() => match frame {
                None => break Ok(()),
                Some(Err(())) => Err(ProtocolFailure::Input),
                Some(Ok(frame)) => provider.handle(frame, &mut writer, &event_tx).await,
            },
        };
        match step {
            Ok(false) => {}
            Ok(true) => break Ok(()),
            Err(error) => break Err(error),
        }
    };
    reader_task.abort();
    provider.stop_all().await;
    result
}

impl Provider {
    /// One frame from the host. `Ok(true)` ends the session.
    async fn handle<W: AsyncWrite + Unpin>(
        &mut self,
        frame: Frame,
        writer: &mut W,
        events: &mpsc::UnboundedSender<Event>,
    ) -> Result<bool, ProtocolFailure> {
        // The core defines no host-to-provider streams.
        if frame.kind != CONTROL {
            return Err(ProtocolFailure::Frame("host data frames are not defined"));
        }
        let message = decode_strict_json(&frame.payload)?;
        if message.get("kind").and_then(Value::as_str) == Some("event") {
            return self.credit(&message, writer).await.map(|()| false);
        }
        let request = match parse_request(&message) {
            Ok(request) => request,
            Err((Some(id), error)) => {
                write_error(writer, &id, &error).await?;
                return Ok(false);
            }
            Err((None, _)) => return Err(ProtocolFailure::InvalidControl),
        };
        // Reusing an outstanding request ID is fatal (v1 §6).
        if self.active.contains_key(&request.id) {
            return Err(ProtocolFailure::InvalidControl);
        }
        let id = request.id.clone();
        let reply = match request.method.as_str() {
            "protocol.hello" => Err(WireError::new(
                "invalid_state",
                "protocol hello was already completed",
            )),
            "session.shutdown" => {
                if let Err(error) = require_empty_params(&request.params) {
                    write_error(writer, &id, &error).await?;
                    return Ok(false);
                }
                self.shutdown(writer).await?;
                write_result(writer, &id, json!({"accepted": true})).await?;
                return Ok(true);
            }
            "session.initialize" => self.initialize(&request.params),
            "synthesis.cancel" if self.runtime.is_some() => {
                return self.cancel(&request, writer).await.map(|()| false);
            }
            "synthesis.start" if self.runtime.is_some() => match self.start(request, events) {
                Ok(()) => return Ok(false),
                Err(error) => Err(error),
            },
            "runtime.health" if self.runtime.is_some() => {
                require_empty_params(&request.params).map(|()| json!({"status": "ready"}))
            }
            "provider.validate" if self.management.is_some() => {
                require_empty_params(&request.params).map(|()| {
                    validation_result(self.management.as_ref().expect("checked by the guard"))
                })
            }
            method if self.mode == Session::Inspect => Err(WireError::new(
                if is_runtime_method(method) || is_management_method(method) {
                    "wrong_session"
                } else {
                    "method_not_supported"
                },
                "method is unavailable in an inspect session",
            )),
            _ if self.runtime.is_none() && self.management.is_none() => Err(WireError::new(
                "invalid_state",
                "session is not initialized",
            )),
            method if self.runtime.is_some() && is_management_method(method) => {
                Err(WireError::new(
                    "wrong_session",
                    "management method is unavailable in a runtime session",
                ))
            }
            method if self.management.is_some() && is_runtime_method(method) => {
                Err(WireError::new(
                    "wrong_session",
                    "runtime method is unavailable in a management session",
                ))
            }
            method if is_management_method(method) => Err(WireError::new(
                "method_not_supported",
                "the provider does not support this management method",
            )),
            _ => Err(WireError::new(
                "method_not_supported",
                "unknown protocol method",
            )),
        };
        match reply {
            Ok(result) => write_result(writer, &id, result).await?,
            Err(error) => write_error(writer, &id, &error).await?,
        }
        Ok(false)
    }

    /// v1's initialization plus `slots` and, for runtime sessions,
    /// `initial_stream_window_bytes` (SPEC-V2 §8.2).
    fn initialize(&mut self, params: &Value) -> Result<Value, WireError> {
        if self.mode == Session::Inspect {
            return Err(WireError::new(
                "wrong_session",
                "inspect sessions cannot be initialized",
            ));
        }
        if self.runtime.is_some() || self.management.is_some() {
            return Err(WireError::new(
                "invalid_state",
                "session is already initialized",
            ));
        }
        let mut params = params
            .as_object()
            .cloned()
            .ok_or_else(|| WireError::new("invalid_message", "params must be an object"))?;
        let class = if self.mode == Session::Runtime {
            "synthesis"
        } else {
            "management"
        };
        let requested = requested_slots(params.remove("slots"), class)?;
        if self.mode == Session::Management {
            self.management = Some(initialize_management(&Value::Object(params))?);
            let granted = requested.min(MAX_MANAGEMENT_SLOTS);
            return Ok(json!({"ready": true, "slots": {"management": granted}}));
        }
        let window = match params.remove("initial_stream_window_bytes") {
            None => DEFAULT_WINDOW,
            Some(value) => value
                .as_u64()
                .filter(|window| (MIN_WINDOW..=MAX_WINDOW).contains(window))
                .ok_or_else(|| {
                    WireError::new("invalid_message", "initial stream window is out of range")
                })?,
        };
        let state = initialize_runtime(&Value::Object(params))?;
        let schema = utterance_options_schema();
        let digest = utterance_schema_digest(&schema)
            .map_err(|_| WireError::new("internal", "utterance schema digest failed"))?;
        let granted = requested.min(state.resolved.max_concurrent_requests);
        let result = json!({
            "ready": true,
            "audio_deliveries": state.audio_deliveries,
            "utterance_options_schema": schema,
            "utterance_options_schema_digest": digest,
            "slots": {"synthesis": granted}
        });
        self.runtime = Some(state);
        self.synthesis_slots = granted;
        self.window = window;
        Ok(result)
    }

    fn start(
        &mut self,
        request: Request,
        events: &mpsc::UnboundedSender<Event>,
    ) -> Result<(), WireError> {
        let state = self
            .runtime
            .as_ref()
            .ok_or_else(|| WireError::new("invalid_state", "session is not initialized"))?;
        let job = validate_synthesis(&request.params, state)?;
        if self.active.len() >= self.synthesis_slots as usize {
            return Err(WireError::new("busy", "every synthesis slot is in use"));
        }
        let (delivery, format) = (job.delivery, job.format);
        let (cancellation, chunks, task) = spawn_synthesis(job, state);
        let driver = tokio::spawn(drive(
            request.id.clone(),
            chunks,
            task,
            cancellation.clone(),
            events.clone(),
        ));
        self.active.insert(
            request.id,
            Active {
                delivery,
                format,
                cancellation,
                cancelled: false,
                done: false,
                driver,
                received_bytes: 0,
                received_frames: 0,
                audio: None,
            },
        );
        Ok(())
    }

    fn next_stream(&mut self) -> Result<u32, ProtocolFailure> {
        let stream = self.next_stream;
        self.next_stream = stream.checked_add(2).ok_or(ProtocolFailure::Output)?;
        Ok(stream)
    }

    /// The stream's content description (SPEC-V2 §5.2). Raw PCM and WAV
    /// carry their sample format; other encodings describe themselves.
    fn content(
        &self,
        delivery: Delivery,
        format: HttpAudioFormat,
        wav: Option<WavMetadata>,
        byte_length: Option<usize>,
    ) -> Value {
        let mut content = json!({
            "type": "audio",
            "mode": if delivery == Delivery::Complete { "complete" } else { "incremental" },
            "format": http_format_name(format)
        });
        let pcm = (format == HttpAudioFormat::Pcm)
            .then(|| {
                self.runtime
                    .as_ref()
                    .and_then(|state| state.resolved.pcm_metadata)
            })
            .flatten()
            .map(|metadata| (metadata.sample_rate_hz, metadata.channels));
        if let Some((sample_rate_hz, channels)) =
            pcm.or(wav.map(|metadata| (metadata.sample_rate_hz, metadata.channels)))
        {
            content["sample_rate_hz"] = json!(sample_rate_hz);
            content["channels"] = json!(channels);
        }
        if let Some(length) = byte_length {
            content["byte_length"] = json!(length);
        }
        content
    }

    async fn open<W: AsyncWrite + Unpin>(
        &mut self,
        id: &str,
        content: Value,
        writer: &mut W,
    ) -> Result<u32, ProtocolFailure> {
        let stream = self.next_stream()?;
        write_control(
            writer,
            &json!({"kind":"event","event":"stream.open","params":{
                "stream": stream, "request_id": id, "content": content
            }}),
        )
        .await?;
        Ok(stream)
    }

    async fn event<W: AsyncWrite + Unpin>(
        &mut self,
        event: Event,
        writer: &mut W,
    ) -> Result<(), ProtocolFailure> {
        match event {
            Event::Stuck => Err(ProtocolFailure::CancellationStuck),
            Event::Chunk(id, chunk) => self.chunk(&id, chunk, writer).await,
            Event::Done(id, outcome) => self.finished(&id, outcome, writer).await,
        }
    }

    async fn chunk<W: AsyncWrite + Unpin>(
        &mut self,
        id: &str,
        chunk: Vec<u8>,
        writer: &mut W,
    ) -> Result<(), ProtocolFailure> {
        let Some(active) = self.active.get(id).filter(|active| !active.cancelled) else {
            return Ok(());
        };
        // Only incremental requests send chunks (http.rs).
        if active.delivery != Delivery::Incremental {
            return Err(ProtocolFailure::TaskFailed);
        }
        if active.audio.is_none() {
            let content = self.content(active.delivery, active.format, None, None);
            let stream = self.open(id, content, writer).await?;
            let window = self.window;
            let active = self.active.get_mut(id).ok_or(ProtocolFailure::TaskFailed)?;
            active.audio = Some(Outgoing {
                stream,
                pending: Vec::new(),
                credit: window,
                finished: false,
            });
        }
        let active = self.active.get_mut(id).ok_or(ProtocolFailure::TaskFailed)?;
        active.received_bytes += chunk.len();
        active.received_frames += 1;
        if let Some(audio) = active.audio.as_mut() {
            audio.pending.extend_from_slice(&chunk);
        }
        self.pump(id, writer).await
    }

    /// The request finished: settle it, or for successful audio mark its
    /// stream finished and send what credit allows.
    async fn finished<W: AsyncWrite + Unpin>(
        &mut self,
        id: &str,
        outcome: Result<SynthesisOutput, SynthesisError>,
        writer: &mut W,
    ) -> Result<(), ProtocolFailure> {
        let Some(active) = self.active.get_mut(id) else {
            return Ok(());
        };
        active.done = true;
        let inconsistent = || {
            WireError::new(
                "synthesis_failed",
                "speech delivery produced inconsistent audio metadata or frame counts",
            )
        };
        let outcome = if active.cancelled {
            Err(cancelled())
        } else {
            match outcome {
                Err(error) => Err(WireError::new(error.protocol_code(), error.to_string())),
                Ok(SynthesisOutput::Complete {
                    bytes,
                    format,
                    wav_metadata,
                }) if active.delivery == Delivery::Complete && format == active.format => {
                    Ok(Some((bytes, wav_metadata)))
                }
                Ok(SynthesisOutput::Incremental {
                    byte_length,
                    frame_count,
                    format,
                    ..
                }) if active.delivery == Delivery::Incremental
                    && format == active.format
                    && active.audio.is_some()
                    && active.received_bytes == byte_length
                    && active.received_frames == frame_count =>
                {
                    Ok(None)
                }
                Ok(_) => Err(inconsistent()),
            }
        };
        match outcome {
            Err(error) => {
                let active = self.active.remove(id).ok_or(ProtocolFailure::TaskFailed)?;
                if let Some(audio) = active.audio {
                    write_frame(writer, DATA, ABORT, audio.stream, &[]).await?;
                }
                write_error(writer, id, &error).await
            }
            Ok(Some((bytes, wav))) => {
                let (delivery, format) = (active.delivery, active.format);
                let content = self.content(delivery, format, wav, Some(bytes.len()));
                let stream = self.open(id, content, writer).await?;
                let window = self.window;
                let active = self.active.get_mut(id).ok_or(ProtocolFailure::TaskFailed)?;
                active.audio = Some(Outgoing {
                    stream,
                    pending: bytes,
                    credit: window,
                    finished: true,
                });
                self.pump(id, writer).await
            }
            Ok(None) => {
                if let Some(audio) = active.audio.as_mut() {
                    audio.finished = true;
                }
                self.pump(id, writer).await
            }
        }
    }

    /// Sends as much audio as credit allows; once a finished stream is
    /// empty, its `END` and then the result.
    async fn pump<W: AsyncWrite + Unpin>(
        &mut self,
        id: &str,
        writer: &mut W,
    ) -> Result<(), ProtocolFailure> {
        let Some(audio) = self
            .active
            .get_mut(id)
            .and_then(|active| active.audio.as_mut())
        else {
            return Ok(());
        };
        while !audio.pending.is_empty() && audio.credit > 0 {
            let credit = usize::try_from(audio.credit).unwrap_or(usize::MAX);
            let length = audio.pending.len().min(credit).min(MAX_DATA_BYTES);
            let last = audio.finished && length == audio.pending.len();
            write_frame(
                writer,
                DATA,
                if last { END } else { 0 },
                audio.stream,
                &audio.pending[..length],
            )
            .await?;
            audio.pending.drain(..length);
            audio.credit -= length as u64;
            if last {
                let stream = audio.stream;
                self.active.remove(id);
                return write_result(writer, id, json!({"audio": {"stream": stream}})).await;
            }
        }
        if audio.finished && audio.pending.is_empty() {
            // Every byte went out before the response ended: an empty END.
            let stream = audio.stream;
            write_frame(writer, DATA, END, stream, &[]).await?;
            self.active.remove(id);
            return write_result(writer, id, json!({"audio": {"stream": stream}})).await;
        }
        Ok(())
    }

    /// `stream.credit` tops a stream up; other events are ignored (v1 §6).
    async fn credit<W: AsyncWrite + Unpin>(
        &mut self,
        message: &Value,
        writer: &mut W,
    ) -> Result<(), ProtocolFailure> {
        if message.get("event").and_then(Value::as_str) != Some("stream.credit") {
            return Ok(());
        }
        let params = &message["params"];
        let stream = params["stream"]
            .as_u64()
            .ok_or(ProtocolFailure::InvalidControl)?;
        let bytes = params["bytes"]
            .as_u64()
            .filter(|bytes| (1..=MAX_GRANT).contains(bytes))
            .ok_or(ProtocolFailure::InvalidControl)?;
        // A grant for a stream that has ended is ignored (SPEC-V2 §6).
        let Some((id, audio)) = self.active.iter_mut().find_map(|(id, active)| {
            active
                .audio
                .as_mut()
                .filter(|audio| u64::from(audio.stream) == stream)
                .map(|audio| (id.clone(), audio))
        }) else {
            return Ok(());
        };
        audio.credit = audio.credit.saturating_add(bytes);
        self.pump(&id, writer).await
    }

    /// `ABORT`, then the cancel response, then `cancelled` (SPEC-V2 §11).
    async fn cancel<W: AsyncWrite + Unpin>(
        &mut self,
        request: &Request,
        writer: &mut W,
    ) -> Result<(), ProtocolFailure> {
        let target = match decode_params::<CancelParams>(&request.params) {
            Ok(params) if is_request_id(&params.request_id) => params.request_id,
            Ok(_) => {
                let error = WireError::new("invalid_message", "cancellation target ID is invalid");
                return write_error(writer, &request.id, &error).await;
            }
            Err(error) => return write_error(writer, &request.id, &error).await,
        };
        let Some(active) = self.active.get_mut(&target) else {
            return write_result(writer, &request.id, json!({"accepted": false})).await;
        };
        if !active.cancelled {
            active.cancelled = true;
            active.cancellation.cancel();
            if let Some(audio) = active.audio.take() {
                write_frame(writer, DATA, ABORT, audio.stream, &[]).await?;
            }
        }
        let done = active.done;
        write_result(writer, &request.id, json!({"accepted": true})).await?;
        if done {
            // Its audio was waiting for credit; nothing more will arrive.
            self.active.remove(&target);
            write_error(writer, &target, &cancelled()).await?;
        }
        Ok(())
    }

    /// Shutdown ends every active request first (SPEC-V2 §12).
    async fn shutdown<W: AsyncWrite + Unpin>(
        &mut self,
        writer: &mut W,
    ) -> Result<(), ProtocolFailure> {
        let active = std::mem::take(&mut self.active);
        for (id, mut active) in active {
            active.cancellation.cancel();
            if let Some(audio) = active.audio.take() {
                write_frame(writer, DATA, ABORT, audio.stream, &[]).await?;
            }
            // The driver gives the request the cancellation grace.
            if tokio::time::timeout(CANCELLATION_GRACE * 2, active.driver)
                .await
                .is_err()
            {
                return Err(ProtocolFailure::CancellationStuck);
            }
            write_error(
                writer,
                &id,
                &WireError::new("cancelled", "synthesis was cancelled by shutdown"),
            )
            .await?;
        }
        Ok(())
    }

    /// End of input or a fatal error: stop every request.
    async fn stop_all(&mut self) {
        for (_, active) in std::mem::take(&mut self.active) {
            active.cancellation.cancel();
            let _ = tokio::time::timeout(CANCELLATION_GRACE * 2, active.driver).await;
        }
    }
}

/// Relays one request's chunks and outcome, and gives a cancelled request
/// the grace period before reporting it stuck. `http::synthesize` enforces
/// the synthesis deadline itself.
async fn drive(
    id: String,
    mut chunks: mpsc::Receiver<Vec<u8>>,
    mut task: SynthesisTask,
    cancellation: CancellationToken,
    events: mpsc::UnboundedSender<Event>,
) {
    let mut chunks_closed = false;
    let mut stop_by: Option<Instant> = None;
    let outcome = loop {
        tokio::select! {
            biased;
            chunk = chunks.recv(), if !chunks_closed => match chunk {
                Some(chunk) => {
                    let _ = events.send(Event::Chunk(id.clone(), chunk));
                }
                None => chunks_closed = true,
            },
            completion = &mut task => {
                break completion.unwrap_or(Err(SynthesisError::ServiceFailure));
            }
            () = cancellation.cancelled(), if stop_by.is_none() => {
                stop_by = Some(Instant::now() + CANCELLATION_GRACE);
            }
            () = async {
                match stop_by {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            } => {
                task.abort();
                let _ = events.send(Event::Stuck);
                return;
            }
        }
    };
    // The request has ended, so its sender is gone: drain what it left.
    while let Some(chunk) = chunks.recv().await {
        let _ = events.send(Event::Chunk(id.clone(), chunk));
    }
    let _ = events.send(Event::Done(id, outcome));
}

/// The host's wish for one class; omitted means 1 (SPEC-V2 §8.2). A class
/// that does not exist in the session is `invalid_message` (§9).
fn requested_slots(slots: Option<Value>, class: &str) -> Result<u32, WireError> {
    let invalid = || WireError::new("invalid_message", "slots request is invalid");
    let Some(slots) = slots else {
        return Ok(1);
    };
    let slots = slots.as_object().ok_or_else(invalid)?;
    if slots.keys().any(|name| name != class) {
        return Err(WireError::new(
            "invalid_message",
            format!("only the {class} slot class exists in this session"),
        ));
    }
    match slots.get(class) {
        None => Ok(1),
        Some(value) => value
            .as_u64()
            .filter(|count| (1..=MAX_SAFE_JSON_INTEGER).contains(count))
            .map(|count| u32::try_from(count).unwrap_or(u32::MAX))
            .ok_or_else(invalid),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_requests_default_to_one_and_reject_other_classes() {
        assert_eq!(requested_slots(None, "synthesis").unwrap(), 1);
        assert_eq!(requested_slots(Some(json!({})), "synthesis").unwrap(), 1);
        assert_eq!(
            requested_slots(Some(json!({"synthesis": 9})), "synthesis").unwrap(),
            9
        );
        assert!(requested_slots(Some(json!({"synthesis": 0})), "synthesis").is_err());
        assert!(requested_slots(Some(json!({"management": 1})), "synthesis").is_err());
        assert!(requested_slots(Some(json!([1])), "synthesis").is_err());
    }

    #[tokio::test]
    async fn frames_are_validated_before_use() {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, DATA, END, 3, b"abc").await.unwrap();
        let frame = read_frame(&mut bytes.as_slice()).await.unwrap().unwrap();
        assert_eq!(frame.kind, DATA);
        assert_eq!(frame.payload, b"abc");
        for (kind, flags, stream, payload) in [
            (CONTROL, 0, 1, &b"{}"[..]),
            (DATA, ABORT, 1, &b"x"[..]),
            (DATA, END | ABORT, 1, &b""[..]),
            (DATA, 0, 0, &b"x"[..]),
        ] {
            let mut bytes = Vec::new();
            write_frame(&mut bytes, kind, flags, stream, payload)
                .await
                .unwrap();
            assert!(read_frame(&mut bytes.as_slice()).await.is_err());
        }
        assert!(read_frame(&mut &b""[..]).await.unwrap().is_none());
    }
}
