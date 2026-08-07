use std::{
    io::{Read, Write},
    net::TcpListener,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use serde_json::{Value, json};
use tempfile::TempDir;

const CONTROL: u8 = 0x01;
const AUDIO: u8 = 0x02;

struct ProviderProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
}

impl ProviderProcess {
    fn spawn() -> Self {
        Self::spawn_with_environment(None)
    }

    fn spawn_with_environment(environment: Option<(&str, &str)>) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_utterpipe-openai-http"));
        command
            .args(["protocol", "--stdio"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some((name, value)) = environment {
            command.env(name, value);
        }
        let mut child = command.spawn().expect("spawn provider");
        Self {
            stdin: child.stdin.take().expect("provider stdin"),
            stdout: child.stdout.take().expect("provider stdout"),
            child,
        }
    }

    #[allow(clippy::needless_pass_by_value)]
    fn request(&mut self, id: &str, method: &str, params: Value) {
        write_frame(
            &mut self.stdin,
            CONTROL,
            &serde_json::to_vec(&json!({
                "kind": "request",
                "id": id,
                "method": method,
                "params": params
            }))
            .unwrap(),
        );
    }

    fn response(&mut self) -> Value {
        let (kind, payload) = read_frame(&mut self.stdout);
        assert_eq!(kind, CONTROL);
        serde_json::from_slice(&payload).unwrap()
    }

    fn hello(&mut self, session: &str) {
        self.request(
            "hello",
            "protocol.hello",
            json!({
                "protocol": "utterpipe.tts",
                "versions": [1],
                "expected_provider": "openai-http",
                "session": session,
                "host": {"name": "integration-test", "version": "0.1.0"}
            }),
        );
        let response = self.response();
        assert_eq!(response["result"]["provider"]["slug"], "openai-http");
        assert_eq!(
            response["result"]["delivery_modes"],
            json!(["incremental", "complete"])
        );
        assert_eq!(
            response["result"]["audio_formats"],
            json!([
                "audio/flac",
                "audio/aac",
                "audio/ogg;codecs=opus",
                "audio/mpeg",
                "audio/pcm;codec=pcm_s16le",
                "audio/wav;codec=pcm_s16le"
            ])
        );
    }

    fn initialize(&mut self, base_url: &str, temp: &TempDir) {
        self.initialize_with_options(
            temp,
            &json!({
                "base_url": base_url,
                "transport": "loopback_http",
                "speed": 1.25,
                "instructions": "Speak clearly."
            }),
            "complete",
        );
    }

    fn initialize_with_options(
        &mut self,
        temp: &TempDir,
        options: &Value,
        expected_delivery: &str,
    ) {
        self.request(
            "init",
            "session.initialize",
            json!({
                "data_dir": temp.path().join("data").to_string_lossy(),
                "cache_dir": temp.path().join("cache").to_string_lossy(),
                "options": options,
                "selection": {"model_id": "mock-model", "voice_id": "mock-voice"},
                "limits": {
                    "max_text_code_points": 4096,
                    "max_audio_bytes": 1_048_576,
                    "synthesis_timeout_ms": 5000
                },
                "accepted_delivery_modes": ["incremental", "complete"],
                "accepted_audio_formats": [
                    "audio/flac",
                    "audio/aac",
                    "audio/ogg;codecs=opus",
                    "audio/mpeg",
                    "audio/pcm;codec=pcm_s16le",
                    "audio/wav;codec=pcm_s16le"
                ]
            }),
        );
        let response = self.response();
        assert_eq!(response["result"]["delivery_mode"], expected_delivery);
        let expected_format = match (options["http_audio_format"].as_str(), expected_delivery) {
            (Some("pcm"), "incremental") => "audio/pcm;codec=pcm_s16le",
            (Some("mp3"), _) => "audio/mpeg",
            (Some("opus"), _) => "audio/ogg;codecs=opus",
            (Some("aac"), _) => "audio/aac",
            (Some("flac"), _) => "audio/flac",
            _ => "audio/wav;codec=pcm_s16le",
        };
        assert_eq!(response["result"]["audio_format"], expected_format);
    }

    fn initialize_compressed(
        &mut self,
        base_url: &str,
        temp: &TempDir,
        http_audio_format: &str,
        delivery: &str,
        wire_format: &str,
    ) {
        self.request(
            "init",
            "session.initialize",
            json!({
                "data_dir": temp.path().join("data").to_string_lossy(),
                "cache_dir": temp.path().join("cache").to_string_lossy(),
                "options": {
                    "base_url": base_url,
                    "transport": "loopback_http",
                    "http_audio_format": http_audio_format
                },
                "selection": {"model_id": "mock-model", "voice_id": "mock-voice"},
                "limits": {
                    "max_text_code_points": 4096,
                    "max_audio_bytes": 1_048_576,
                    "synthesis_timeout_ms": 5000
                },
                "accepted_delivery_modes": [delivery],
                "accepted_audio_formats": [wire_format]
            }),
        );
        let response = self.response();
        assert_eq!(response["result"]["delivery_mode"], delivery);
        assert_eq!(response["result"]["audio_format"], wire_format);
    }

    fn shutdown(mut self) {
        self.request("shutdown", "session.shutdown", json!({}));
        assert_eq!(self.response()["result"]["accepted"], true);
        drop(self.stdin);
        assert!(self.child.wait().unwrap().success());
    }
}

fn write_frame(writer: &mut impl Write, kind: u8, payload: &[u8]) {
    let mut header = [0_u8; 12];
    header[..4].copy_from_slice(b"UTP1");
    header[4] = kind;
    header[8..].copy_from_slice(&u32::try_from(payload.len()).unwrap().to_be_bytes());
    writer.write_all(&header).unwrap();
    writer.write_all(payload).unwrap();
    writer.flush().unwrap();
}

fn read_frame(reader: &mut impl Read) -> (u8, Vec<u8>) {
    let mut header = [0_u8; 12];
    reader.read_exact(&mut header).unwrap();
    assert_eq!(&header[..4], b"UTP1");
    assert_eq!(&header[5..8], &[0, 0, 0]);
    let length = u32::from_be_bytes(header[8..12].try_into().unwrap()) as usize;
    let mut payload = vec![0_u8; length];
    reader.read_exact(&mut payload).unwrap();
    (header[4], payload)
}

fn pcm16_wav() -> Vec<u8> {
    let samples = [0_i16, 100, -100, 0];
    let data_size = u32::try_from(samples.len() * 2).unwrap();
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_size).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&24_000_u32.to_le_bytes());
    bytes.extend_from_slice(&48_000_u32.to_le_bytes());
    bytes.extend_from_slice(&2_u16.to_le_bytes());
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_size.to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

fn streaming_pcm16_wav() -> Vec<u8> {
    let mut bytes = pcm16_wav();
    bytes[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    bytes[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
    bytes
}

fn read_http_request(stream: &mut impl Read) -> (String, Value) {
    let mut bytes = Vec::new();
    let header_end = loop {
        let mut byte = [0_u8; 1];
        stream.read_exact(&mut byte).unwrap();
        bytes.push(byte[0]);
        if bytes.ends_with(b"\r\n\r\n") {
            break bytes.len();
        }
        assert!(bytes.len() < 65_536);
    };
    let headers = String::from_utf8(bytes).unwrap();
    let content_length = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().unwrap())
        })
        .unwrap();
    let mut body = vec![0_u8; content_length];
    stream.read_exact(&mut body).unwrap();
    assert_eq!(header_end, headers.len());
    (headers, serde_json::from_slice(&body).unwrap())
}

fn write_http_chunk(stream: &mut impl Write, bytes: &[u8]) {
    write!(stream, "{:X}\r\n", bytes.len()).unwrap();
    stream.write_all(bytes).unwrap();
    stream.write_all(b"\r\n").unwrap();
    stream.flush().unwrap();
}

#[test]
fn complete_synthesis_uses_exact_http_contract_and_reuses_process() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (observed_sender, observed_receiver) = mpsc::channel();
    let audio = pcm16_wav();
    let expected_audio = audio.clone();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let observed = read_http_request(&mut stream);
        observed_sender.send(observed).unwrap();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            audio.len()
        )
        .unwrap();
        stream.write_all(&audio).unwrap();
    });

    let temp = TempDir::new().unwrap();
    let mut provider = ProviderProcess::spawn();
    provider.hello("runtime");
    provider.initialize(&format!("http://{address}/v1"), &temp);

    provider.request(
        "synth",
        "synthesis.start",
        json!({"text": "Hello, mock service."}),
    );
    let response = provider.response();
    assert_eq!(
        response["result"]["audio"]["byte_length"],
        expected_audio.len()
    );
    assert_eq!(response["result"]["audio"]["sample_rate_hz"], 24_000);
    let (kind, returned_audio) = read_frame(&mut provider.stdout);
    assert_eq!(kind, AUDIO);
    assert_eq!(returned_audio, expected_audio);

    provider.request("health", "runtime.health", json!({}));
    assert_eq!(provider.response()["result"]["status"], "ready");
    provider.shutdown();

    let (headers, body) = observed_receiver.recv().unwrap();
    assert!(headers.starts_with("POST /v1/audio/speech HTTP/1.1\r\n"));
    assert!(
        headers
            .to_ascii_lowercase()
            .contains("accept: audio/wav\r\n")
    );
    assert!(
        headers
            .to_ascii_lowercase()
            .contains("content-type: application/json\r\n")
    );
    assert!(!headers.to_ascii_lowercase().contains("authorization:"));
    assert_eq!(
        body,
        json!({
            "model": "mock-model",
            "input": "Hello, mock service.",
            "voice": "mock-voice",
            "response_format": "wav",
            "speed": 1.25,
            "instructions": "Speak clearly."
        })
    );
    server.join().unwrap();
}

#[test]
fn pcm_synthesis_delivers_aligned_audio_before_http_completion() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (release_sender, release_receiver) = mpsc::channel();
    let (observed_sender, observed_receiver) = mpsc::channel();
    let (early_sender, early_receiver) = mpsc::channel();
    let expected_audio = [0_u8, 0, 100, 0, 156, 255, 25, 0, 231, 255];
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let observed = read_http_request(&mut stream);
        observed_sender.send(observed).unwrap();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        write_http_chunk(&mut stream, &expected_audio[..3]);
        write_http_chunk(&mut stream, &expected_audio[3..6]);
        let released_before_completion = release_receiver
            .recv_timeout(Duration::from_secs(2))
            .is_ok();
        early_sender.send(released_before_completion).unwrap();
        write_http_chunk(&mut stream, &expected_audio[6..7]);
        write_http_chunk(&mut stream, &expected_audio[7..]);
        stream.write_all(b"0\r\n\r\n").unwrap();
        stream.flush().unwrap();
    });

    let temp = TempDir::new().unwrap();
    let mut provider = ProviderProcess::spawn();
    provider.hello("runtime");
    provider.initialize_with_options(
        &temp,
        &json!({
            "base_url": format!("http://{address}/v1"),
            "transport": "loopback_http",
            "http_audio_format": "pcm",
            "pcm_sample_rate_hz": 24000,
            "pcm_channels": 1
        }),
        "incremental",
    );
    provider.request(
        "synth",
        "synthesis.start",
        json!({"text": "Stream this response."}),
    );

    let begin = provider.response();
    assert_eq!(begin["kind"], "event");
    assert_eq!(begin["event"], "synthesis.audio_begin");
    assert_eq!(begin["params"]["request_id"], "synth");
    assert_eq!(begin["params"]["sample_rate_hz"], 24_000);
    let mut returned_audio = Vec::new();
    let mut returned_frames = 0_usize;
    while returned_audio.len() < 6 {
        let (kind, payload) = read_frame(&mut provider.stdout);
        assert_eq!(kind, AUDIO);
        assert!(!payload.is_empty());
        assert_eq!(payload.len() % 2, 0);
        returned_audio.extend_from_slice(&payload);
        returned_frames += 1;
    }
    assert_eq!(returned_audio, expected_audio[..6]);
    release_sender.send(()).unwrap();

    let terminal = loop {
        let (kind, payload) = read_frame(&mut provider.stdout);
        if kind == AUDIO {
            assert_eq!(payload.len() % 2, 0);
            returned_audio.extend_from_slice(&payload);
            returned_frames += 1;
        } else {
            break serde_json::from_slice::<Value>(&payload).unwrap();
        }
    };
    assert!(early_receiver.recv().unwrap());
    assert_eq!(returned_audio, expected_audio);
    assert_eq!(terminal["id"], "synth");
    assert_eq!(terminal["result"]["audio"]["byte_length"], 10);
    assert_eq!(terminal["result"]["audio"]["frame_count"], returned_frames);

    let (headers, body) = observed_receiver.recv().unwrap();
    assert!(
        headers
            .to_ascii_lowercase()
            .contains("accept: application/octet-stream\r\n")
    );
    assert_eq!(body["response_format"], "pcm");
    provider.shutdown();
    server.join().unwrap();
}

#[test]
fn mp3_synthesis_relays_arbitrary_chunks_before_http_completion() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (release_sender, release_receiver) = mpsc::channel();
    let (observed_sender, observed_receiver) = mpsc::channel();
    let encoded = b"ID3\x04\0\0mock-mp3-payload";
    let expected = encoded.to_vec();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        observed_sender
            .send(read_http_request(&mut stream))
            .unwrap();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        write_http_chunk(&mut stream, &encoded[..7]);
        release_receiver
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        write_http_chunk(&mut stream, &encoded[7..]);
        stream.write_all(b"0\r\n\r\n").unwrap();
        stream.flush().unwrap();
    });

    let temp = TempDir::new().unwrap();
    let mut provider = ProviderProcess::spawn();
    provider.hello("runtime");
    provider.initialize_compressed(
        &format!("http://{address}/v1"),
        &temp,
        "mp3",
        "incremental",
        "audio/mpeg",
    );
    provider.request("synth", "synthesis.start", json!({"text": "compressed"}));
    let begin = provider.response();
    assert_eq!(
        begin["params"],
        json!({"request_id":"synth","format":"audio/mpeg"})
    );
    let (kind, first) = read_frame(&mut provider.stdout);
    assert_eq!(kind, AUDIO);
    assert_eq!(first, expected[..7]);
    release_sender.send(()).unwrap();

    let mut returned = first;
    let mut frames = 1_usize;
    let terminal = loop {
        let (kind, payload) = read_frame(&mut provider.stdout);
        if kind == AUDIO {
            returned.extend_from_slice(&payload);
            frames += 1;
        } else {
            break serde_json::from_slice::<Value>(&payload).unwrap();
        }
    };
    assert_eq!(returned, expected);
    assert_eq!(terminal["result"]["audio"]["frame_count"], frames);
    assert!(terminal["result"]["audio"].get("sample_rate_hz").is_none());
    let (headers, body) = observed_receiver.recv().unwrap();
    assert!(
        headers
            .to_ascii_lowercase()
            .contains("accept: audio/mpeg\r\n")
    );
    assert_eq!(body["response_format"], "mp3");
    provider.shutdown();
    server.join().unwrap();
}

#[test]
fn complete_ogg_opus_is_one_unmodified_audio_frame() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let encoded = b"OggS\0mock-opus-payload".to_vec();
    let expected = encoded.clone();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let (headers, body) = read_http_request(&mut stream);
        assert!(
            headers
                .to_ascii_lowercase()
                .contains("accept: audio/ogg\r\n")
        );
        assert_eq!(body["response_format"], "opus");
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: audio/ogg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            encoded.len()
        )
        .unwrap();
        stream.write_all(&encoded).unwrap();
    });

    let temp = TempDir::new().unwrap();
    let mut provider = ProviderProcess::spawn();
    provider.hello("runtime");
    provider.initialize_compressed(
        &format!("http://{address}/v1"),
        &temp,
        "opus",
        "complete",
        "audio/ogg;codecs=opus",
    );
    provider.request("synth", "synthesis.start", json!({"text": "compressed"}));
    let terminal = provider.response();
    assert_eq!(terminal["result"]["audio"]["byte_length"], expected.len());
    assert!(terminal["result"]["audio"].get("channels").is_none());
    let (kind, returned) = read_frame(&mut provider.stdout);
    assert_eq!(kind, AUDIO);
    assert_eq!(returned, expected);
    provider.shutdown();
    server.join().unwrap();
}

#[test]
fn aac_and_flac_use_exact_http_contract_and_relay_bytes() {
    for (http_format, media_type, wire_format, encoded) in [
        (
            "aac",
            "audio/aac",
            "audio/aac",
            b"\xff\xf1mock-aac-payload".as_slice(),
        ),
        (
            "flac",
            "audio/flac",
            "audio/flac",
            b"fLaCmock-flac-payload".as_slice(),
        ),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let expected = encoded.to_vec();
        let response_bytes = expected.clone();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (headers, body) = read_http_request(&mut stream);
            assert!(
                headers
                    .to_ascii_lowercase()
                    .contains(&format!("accept: {media_type}\r\n"))
            );
            assert_eq!(body["response_format"], http_format);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: {media_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                response_bytes.len()
            )
            .unwrap();
            stream.write_all(&response_bytes).unwrap();
        });

        let temp = TempDir::new().unwrap();
        let mut provider = ProviderProcess::spawn();
        provider.hello("runtime");
        provider.initialize_compressed(
            &format!("http://{address}/v1"),
            &temp,
            http_format,
            "complete",
            wire_format,
        );
        provider.request("synth", "synthesis.start", json!({"text": "encoded"}));
        let terminal = provider.response();
        assert_eq!(terminal["result"]["audio"]["format"], wire_format);
        assert_eq!(terminal["result"]["audio"]["byte_length"], expected.len());
        assert!(terminal["result"]["audio"].get("channels").is_none());
        let (kind, returned) = read_frame(&mut provider.stdout);
        assert_eq!(kind, AUDIO);
        assert_eq!(returned, expected);
        provider.shutdown();
        server.join().unwrap();
    }
}

#[test]
fn compressed_formats_each_negotiate_complete_and_incremental() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    for (http_format, delivery, wire_format) in [
        ("mp3", "complete", "audio/mpeg"),
        ("opus", "incremental", "audio/ogg;codecs=opus"),
        ("aac", "complete", "audio/aac"),
        ("flac", "incremental", "audio/flac"),
    ] {
        let temp = TempDir::new().unwrap();
        let mut provider = ProviderProcess::spawn();
        provider.hello("runtime");
        provider.initialize_compressed(&base_url, &temp, http_format, delivery, wire_format);
        provider.shutdown();
    }
    listener.set_nonblocking(true).unwrap();
    assert!(
        listener.accept().is_err(),
        "initialization contacted the endpoint"
    );
}

#[test]
fn complete_synthesis_accepts_streaming_wav_length_sentinels() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let audio = streaming_pcm16_wav();
    let expected_audio = pcm16_wav();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut stream);
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        stream.write_all(&audio).unwrap();
    });

    let temp = TempDir::new().unwrap();
    let mut provider = ProviderProcess::spawn();
    provider.hello("runtime");
    provider.initialize(&format!("http://{address}/v1"), &temp);
    provider.request(
        "synth",
        "synthesis.start",
        json!({"text": "Streaming WAV sentinel test."}),
    );
    let response = provider.response();
    assert_eq!(
        response["result"]["audio"]["byte_length"],
        expected_audio.len()
    );
    assert_eq!(response["result"]["audio"]["sample_rate_hz"], 24_000);
    let (kind, returned_audio) = read_frame(&mut provider.stdout);
    assert_eq!(kind, AUDIO);
    assert_eq!(returned_audio, expected_audio);
    provider.shutdown();
    server.join().unwrap();
}

#[test]
fn cancellation_is_responsive_and_process_remains_reusable() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (request_sender, request_receiver) = mpsc::channel();
    let server = thread::spawn(move || {
        let (mut first_stream, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut first_stream);
        request_sender.send(()).unwrap();
        let stalled_request = thread::spawn(move || {
            thread::sleep(Duration::from_secs(2));
            drop(first_stream);
        });

        let (mut second_stream, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut second_stream);
        let audio = pcm16_wav();
        write!(
            second_stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            audio.len()
        )
        .unwrap();
        second_stream.write_all(&audio).unwrap();
        stalled_request.join().unwrap();
    });

    let temp = TempDir::new().unwrap();
    let mut provider = ProviderProcess::spawn();
    provider.hello("runtime");
    provider.initialize(&format!("http://{address}/v1"), &temp);
    provider.request("synth", "synthesis.start", json!({"text": "Cancel this."}));
    request_receiver
        .recv_timeout(Duration::from_secs(3))
        .unwrap();

    provider.request(
        "second-synth",
        "synthesis.start",
        json!({"text": "This must not be queued."}),
    );
    let busy = provider.response();
    assert_eq!(busy["id"], "second-synth");
    assert_eq!(busy["error"]["code"], "busy");

    provider.request("cancel", "synthesis.cancel", json!({"request_id": "synth"}));
    let cancel = provider.response();
    assert_eq!(cancel["id"], "cancel");
    assert_eq!(cancel["result"]["accepted"], true);
    let terminal = provider.response();
    assert_eq!(terminal["id"], "synth");
    assert_eq!(terminal["error"]["code"], "cancelled");

    provider.request(
        "replacement-synth",
        "synthesis.start",
        json!({"text": "This request uses a fresh connection."}),
    );
    assert_eq!(
        provider.response()["id"],
        "replacement-synth",
        "provider did not remain reusable after cancellation"
    );
    let (kind, _) = read_frame(&mut provider.stdout);
    assert_eq!(kind, AUDIO);
    provider.shutdown();
    server.join().unwrap();
}

#[test]
fn credential_and_server_error_body_are_redacted_without_retry() {
    const SECRET: &str = "extremely-secret-test-token";
    const SPOKEN: &str = "private words that must not leak";
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (observed_sender, observed_receiver) = mpsc::channel();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let (headers, body) = read_http_request(&mut stream);
        observed_sender.send((headers, body)).unwrap();
        let error_body = format!("echoed secret={SECRET}; input={SPOKEN}");
        write!(
            stream,
            "HTTP/1.1 401 Unauthorized\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{error_body}",
            error_body.len()
        )
        .unwrap();
        listener.set_nonblocking(true).unwrap();
        thread::sleep(Duration::from_millis(100));
        assert!(
            listener.accept().is_err(),
            "provider retried a billable request"
        );
    });

    let temp = TempDir::new().unwrap();
    let mut provider = ProviderProcess::spawn_with_environment(Some(("TEST_TTS_KEY", SECRET)));
    provider.hello("runtime");
    provider.request(
        "init",
        "session.initialize",
        json!({
            "data_dir": temp.path().join("data").to_string_lossy(),
            "cache_dir": temp.path().join("cache").to_string_lossy(),
            "options": {
                "base_url": format!("http://{address}/v1"),
                "transport": "loopback_http",
                "api_key_env": "TEST_TTS_KEY"
            },
            "selection": {"model_id": "mock-model", "voice_id": "mock-voice"},
            "limits": {
                "max_text_code_points": 4096,
                "max_audio_bytes": 1_048_576,
                "synthesis_timeout_ms": 5000
            },
            "accepted_delivery_modes": ["complete"],
            "accepted_audio_formats": ["audio/wav;codec=pcm_s16le"]
        }),
    );
    assert_eq!(provider.response()["result"]["ready"], true);
    provider.request("synth", "synthesis.start", json!({"text": SPOKEN}));
    let terminal = provider.response();
    assert_eq!(terminal["error"]["code"], "engine_unavailable");
    let rendered = terminal.to_string();
    assert!(!rendered.contains(SECRET));
    assert!(!rendered.contains(SPOKEN));
    provider.shutdown();

    let (headers, body) = observed_receiver.recv().unwrap();
    assert!(
        headers
            .to_ascii_lowercase()
            .contains("authorization: bearer extremely-secret-test-token\r\n")
    );
    assert_eq!(body["input"], SPOKEN);
    server.join().unwrap();
}

#[test]
fn validation_and_health_do_not_contact_endpoint() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let temp = TempDir::new().unwrap();
    let mut provider = ProviderProcess::spawn();
    provider.hello("management");
    provider.initialize(&format!("http://{address}/v1"), &temp);
    provider.request("validate", "provider.validate", json!({}));
    assert_eq!(provider.response()["result"]["status"], "ready");
    assert!(listener.accept().is_err());
    provider.shutdown();
}

#[test]
fn pcm_configuration_keeps_management_sessions_format_agnostic() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let temp = TempDir::new().unwrap();
    let mut provider = ProviderProcess::spawn();
    provider.hello("management");
    provider.initialize_with_options(
        &temp,
        &json!({
            "base_url": format!("http://{address}/v1"),
            "transport": "loopback_http",
            "http_audio_format": "pcm",
            "pcm_sample_rate_hz": 24000,
            "pcm_channels": 1
        }),
        "complete",
    );
    provider.request("validate", "provider.validate", json!({}));
    assert_eq!(provider.response()["result"]["status"], "ready");
    assert!(listener.accept().is_err());
    provider.shutdown();
}

#[test]
fn independent_processes_can_share_empty_storage_roots() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let temp = TempDir::new().unwrap();
    let base_url = format!("http://{address}/v1");
    let mut first = ProviderProcess::spawn();
    let mut second = ProviderProcess::spawn();
    first.hello("runtime");
    second.hello("runtime");
    first.initialize(&base_url, &temp);
    second.initialize(&base_url, &temp);
    first.request("health-1", "runtime.health", json!({}));
    second.request("health-2", "runtime.health", json!({}));
    assert_eq!(first.response()["result"]["status"], "ready");
    assert_eq!(second.response()["result"]["status"], "ready");
    first.shutdown();
    second.shutdown();
    listener.set_nonblocking(true).unwrap();
    assert!(listener.accept().is_err());
}

#[test]
fn inspect_session_rejects_operational_methods_as_wrong_session() {
    let mut provider = ProviderProcess::spawn();
    provider.hello("inspect");

    provider.request("init", "session.initialize", json!({}));
    assert_eq!(provider.response()["error"]["code"], "wrong_session");

    provider.request("catalog", "catalog.voices", json!({}));
    assert_eq!(provider.response()["error"]["code"], "wrong_session");

    provider.request("unknown", "future.unknown", json!({}));
    assert_eq!(provider.response()["error"]["code"], "method_not_supported");
    provider.shutdown();
}
