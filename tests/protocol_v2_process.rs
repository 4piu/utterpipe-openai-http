//! Protocol major 2 over a real provider process, without a speech server:
//! hello negotiation, slot grants capped by `max_concurrent_requests`, and
//! session ends. Synthesis under v2 is covered by
//! `utterpipe-conformance --major 2` against a speech endpoint (docs/SPEC.md).

// The helpers take `json!` values by value so call sites stay literal.
#![allow(clippy::needless_pass_by_value)]

use std::{
    io::{Read, Write},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tempfile::TempDir;

const CONTROL: u8 = 0x01;
const DATA: u8 = 0x02;

struct Provider {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
}

impl Provider {
    fn spawn() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_utterpipe-openai-http"))
            .args(["protocol", "--stdio"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn OpenAI HTTP provider");
        Self {
            stdin: child.stdin.take().unwrap(),
            stdout: child.stdout.take().unwrap(),
            child,
        }
    }

    /// The hello exchange, in UTP1 framing whatever the major.
    fn hello(&mut self, versions: &[u64], session: &str, extensions: Value) -> Value {
        let payload = serde_json::to_vec(&json!({
            "kind":"request", "id":"hello", "method":"protocol.hello",
            "params":{
                "protocol":"utterpipe.tts",
                "versions":versions,
                "expected_provider":"openai-http",
                "session":session,
                "host":{"name":"provider-test", "version":"0.1.0"},
                "utterance_schema_profiles":["utterpipe.utterance-options/1"],
                "extensions":extensions
            }
        }))
        .unwrap();
        let mut header = [0_u8; 12];
        header[..4].copy_from_slice(b"UTP1");
        header[4] = CONTROL;
        header[8..].copy_from_slice(&u32::try_from(payload.len()).unwrap().to_be_bytes());
        self.stdin.write_all(&header).unwrap();
        self.stdin.write_all(&payload).unwrap();
        self.stdin.flush().unwrap();
        let mut header = [0_u8; 12];
        self.stdout.read_exact(&mut header).unwrap();
        assert_eq!(&header[..5], b"UTP1\x01");
        let mut payload = vec![0_u8; u32::from_be_bytes(header[8..].try_into().unwrap()) as usize];
        self.stdout.read_exact(&mut payload).unwrap();
        serde_json::from_slice(&payload).unwrap()
    }

    fn v2_hello(&mut self, session: &str) {
        let hello = self.hello(&[2, 1], session, json!([]));
        assert_eq!(hello["result"]["version"], 2, "{hello}");
    }

    fn send(&mut self, kind: u8, flags: u8, stream: u32, payload: &[u8]) {
        let mut header = [0_u8; 16];
        header[..4].copy_from_slice(b"UTP2");
        header[4] = kind;
        header[5] = flags;
        header[8..12].copy_from_slice(&stream.to_be_bytes());
        header[12..].copy_from_slice(&u32::try_from(payload.len()).unwrap().to_be_bytes());
        self.stdin.write_all(&header).unwrap();
        self.stdin.write_all(payload).unwrap();
        self.stdin.flush().unwrap();
    }

    fn call(&mut self, id: &str, method: &str, params: Value) -> Value {
        let payload = serde_json::to_vec(&json!({
            "kind":"request", "id":id, "method":method, "params":params
        }))
        .unwrap();
        self.send(CONTROL, 0, 0, &payload);
        let mut header = [0_u8; 16];
        self.stdout.read_exact(&mut header).unwrap();
        assert_eq!(&header[..5], b"UTP2\x01", "a UTP2 control frame");
        let mut payload = vec![0_u8; u32::from_be_bytes(header[12..].try_into().unwrap()) as usize];
        self.stdout.read_exact(&mut payload).unwrap();
        let response: Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(response["id"], id);
        response
    }

    /// The process must exit on its own: stdin stays open (v1 §16).
    fn exits(mut self) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                drop(self.stdin);
                return status.success();
            }
            assert!(Instant::now() < deadline, "provider kept running");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn shutdown(mut self) {
        let response = self.call("shutdown", "session.shutdown", json!({}));
        assert_eq!(response["result"]["accepted"], true);
        assert!(self.exits());
    }
}

fn runtime_params(temp: &TempDir, options: Value, extra: Value) -> Value {
    let mut params = json!({
        "data_dir": temp.path().join("data").to_string_lossy(),
        "cache_dir": temp.path().join("cache").to_string_lossy(),
        "provider_options": options,
        "limits": {
            "max_text_code_points": 4096,
            "max_audio_bytes": 1_048_576,
            "synthesis_timeout_ms": 5000
        },
        "accepted_audio_deliveries": [{"mode":"complete", "format":"audio/wav;codec=pcm_s16le"}]
    });
    for (key, value) in extra.as_object().unwrap() {
        params[key] = value.clone();
    }
    params
}

fn options(max_concurrent_requests: Option<u32>) -> Value {
    let mut options = json!({"base_url": "http://127.0.0.1:9/v1", "model": "tts-test"});
    if let Some(count) = max_concurrent_requests {
        options["max_concurrent_requests"] = json!(count);
    }
    options
}

#[test]
fn hello_picks_the_first_offered_major_this_provider_implements() {
    let mut v2 = Provider::spawn();
    let hello = v2.hello(&[3, 2, 1], "inspect", json!([]));
    assert_eq!(hello["result"]["version"], 2);
    assert_eq!(hello["result"]["framing"], "UTP2");
    assert_eq!(
        hello["result"]["max_slots"],
        json!({"synthesis": 8, "management": 1})
    );
    v2.shutdown();

    let mut v1 = Provider::spawn();
    let hello = v1.hello(&[1, 2], "inspect", json!([]));
    assert_eq!(hello["result"]["version"], 1);
    assert!(hello["result"].get("max_slots").is_none());
}

#[test]
fn a_required_extension_fails_the_hello() {
    let mut provider = Provider::spawn();
    let hello = provider.hello(
        &[2],
        "inspect",
        json!([{"name":"x-example.thing", "versions":[1], "required":true}]),
    );
    assert_eq!(hello["error"]["code"], "unsupported_extension");
    let hello = provider.hello(
        &[2],
        "inspect",
        json!([{"name":"x-example.thing", "versions":[1]}]),
    );
    assert_eq!(hello["result"]["extensions"], json!([]));
    provider.shutdown();
}

#[test]
fn synthesis_slots_are_capped_by_max_concurrent_requests() {
    let temp = TempDir::new().unwrap();
    // Omitted: one request at a time, whatever the host asks for.
    for (option, requested, granted) in [(None, 4, 1), (Some(2), 4, 2), (Some(8), 3, 3)] {
        let mut provider = Provider::spawn();
        provider.v2_hello("runtime");
        let response = provider.call(
            "init",
            "session.initialize",
            runtime_params(
                &temp,
                options(option),
                json!({"slots": {"synthesis": requested}}),
            ),
        );
        assert_eq!(
            response["result"]["slots"],
            json!({"synthesis": granted}),
            "{response}"
        );
        provider.shutdown();
    }
}

#[test]
fn runtime_initialization_rejects_bad_concurrency_windows_and_classes() {
    let temp = TempDir::new().unwrap();
    let mut provider = Provider::spawn();
    provider.v2_hello("runtime");
    for (options, extra, code) in [
        (options(Some(9)), json!({}), "invalid_provider_options"),
        (options(Some(0)), json!({}), "invalid_provider_options"),
        (
            options(None),
            json!({"initial_stream_window_bytes": 1024}),
            "invalid_message",
        ),
        (
            options(None),
            json!({"slots": {"management": 1}}),
            "invalid_message",
        ),
    ] {
        let response = provider.call(
            "init",
            "session.initialize",
            runtime_params(&temp, options, extra),
        );
        assert_eq!(response["error"]["code"], code, "{response}");
    }
    let response = provider.call("health", "runtime.health", json!({}));
    assert_eq!(response["error"]["code"], "invalid_state");
    provider.shutdown();
}

#[test]
fn management_grants_one_slot_and_validates() {
    let temp = TempDir::new().unwrap();
    let mut provider = Provider::spawn();
    provider.v2_hello("management");
    let response = provider.call(
        "init",
        "session.initialize",
        json!({
            "data_dir": temp.path().join("data").to_string_lossy(),
            "cache_dir": temp.path().join("cache").to_string_lossy(),
            "provider_options": {"max_concurrent_requests": 3},
            "slots": {"management": 5}
        }),
    );
    assert_eq!(
        response["result"],
        json!({"ready": true, "slots": {"management": 1}})
    );
    let response = provider.call("validate", "provider.validate", json!({}));
    assert_eq!(response["result"]["status"], "incomplete");
    let response = provider.call("catalog", "catalog.items", json!({}));
    assert_eq!(response["error"]["code"], "method_not_supported");
    let response = provider.call("synth", "synthesis.start", json!({}));
    assert_eq!(response["error"]["code"], "wrong_session");
    provider.shutdown();
}

#[test]
fn inspect_sessions_refuse_initialization_and_host_data_frames_are_fatal() {
    let mut provider = Provider::spawn();
    provider.v2_hello("inspect");
    let response = provider.call("init", "session.initialize", json!({}));
    assert_eq!(response["error"]["code"], "wrong_session");
    let response = provider.call("health", "runtime.health", json!({}));
    assert_eq!(response["error"]["code"], "wrong_session");
    provider.send(DATA, 0, 2, b"audio");
    assert!(!provider.exits());
}
