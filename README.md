# UtterPipe OpenAI-compatible HTTP

`utterpipe-openai-http` connects an UtterPipe host to an OpenAI-compatible
`POST /v1/audio/speech` endpoint. It is one native executable: it installs no
service or model and stores no configuration.

It supports complete WAV, incremental raw PCM16, and complete or incremental
MP3, Ogg Opus, AAC, and FLAC. The host chooses one initialized exact
delivery/format pair for every synthesis; the provider requests that format
upstream and relays the result. Redirects,
proxies, and automatic retries are disabled.

## Install

Install, reinstall, or update to the latest release with the same command:

```sh
curl -fsSL https://raw.githubusercontent.com/4piu/utterpipe-openai-http/main/install.sh | sh
```

```powershell
irm https://raw.githubusercontent.com/4piu/utterpipe-openai-http/main/install.ps1 | iex
```

The default destination is `${XDG_BIN_HOME:-$HOME/.local/bin}` on Unix and
`%LOCALAPPDATA%\Programs\UtterPipe\bin` on Windows. Agent Speak discovers the
provider on `PATH` or beside its own executable.

### Uninstall

```sh
curl -fsSL https://raw.githubusercontent.com/4piu/utterpipe-openai-http/main/install.sh | sh -s -- --uninstall
```

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/4piu/utterpipe-openai-http/main/install.ps1))) -Uninstall
```

## Commands

```text
utterpipe-openai-http info
utterpipe-openai-http doctor --base-url http://127.0.0.1:7788/v1 --model local-model --voice local-voice
utterpipe-openai-http doctor --base-url https://api.openai.com/v1 --transport remote_https --model gpt-4o-mini-tts --voice coral
utterpipe-openai-http protocol --stdio
```

`info` describes the executable. `doctor` validates endpoint policy and options
without contacting the service. `protocol --stdio` is the machine entry point;
stdout is reserved for UtterPipe frames.

## Configuration

These are provider-specific options supplied by an UtterPipe host:

| Option | Required | Meaning |
| --- | --- | --- |
| `base_url` | yes | API root ending in `/v1` |
| `model` | yes | Upstream speech model string |
| `transport` | no | `loopback_http` (default) or `remote_https` |
| `api_key` | no | Bearer credential |
| `pcm_sample_rate_hz`, `pcm_channels` | conditional | Raw PCM metadata for compatible endpoints; configure both |

`loopback_http` accepts only an IP literal in `127.0.0.0/8` or `::1`.
`remote_https` must be selected explicitly. URLs cannot contain credentials,
queries, fragments, or dot segments.

The output format is not a provider option. Initialization resolves the
host-offered formats this provider can serve, then each synthesis request names
one exact member of that set. For raw PCM from the exact official OpenAI endpoint, the provider knows
the documented 24 kHz mono layout. Other compatible endpoints must configure
both PCM metadata fields if PCM should be selectable.

`voice`, `speed`, and `instructions` are per-utterance options. The host may
send configured defaults on every request, then allow an agent to override
selected keys for that request only; omitted voice defaults to `alloy`.

OpenAI-compatible speech APIs have no portable model or voice catalog, so this
provider does not invent one. Configure the identifiers documented by your
service.

### Agent Speak example

```toml
schema_version = 1

# Selects the provider and host-side synthesis policy.
[tts]
enabled = true
backend = "utterpipe-openai-http"
maximum_characters = 500
agent_utterance_options = ["instructions", "speed"]
audio_deliveries = [
  { mode = "incremental", format = "audio/ogg;codecs=opus" },
  { mode = "complete", format = "audio/wav;codec=pcm_s16le" },
]

# Fixes endpoint and model settings for the provider process.
[tts.provider_options]
base_url = "https://api.openai.com/v1"
transport = "remote_https"
api_key = "replace-with-service-api-key"
model = "gpt-4o-mini-tts"

# Sets per-request defaults that authorized agent values may override.
[tts.utterance_options]
voice = "coral"
speed = 1.0
instructions = "Speak clearly and naturally."
```

The API key is necessarily present in the host configuration and initialization
frame. Keep the file private. The provider redacts the key from diagnostics,
keeps owned copies in zeroizing memory, and never persists it. A process with
the same user privileges may still be able to inspect another process's memory;
that is an operating-system boundary, not a protocol guarantee.

## Audio, privacy, and billing

The provider sends synthesis text to the configured service. It validates WAV
and PCM itself. Encoded audio is relayed unchanged; the downstream host performs
the single validation and decoding pass. Incremental delivery uses bounded
buffers and backpressure.

Every synthesis may be billable, so the provider sends exactly one HTTP request
and never retries automatically. Cancellation promptly closes its local request,
but cannot prove that a remote service stopped inference or billing. Consult the
service for model/voice availability, privacy, retention, pricing, and licenses.

## Build

Rust 1.88 or newer is required:

```sh
cargo build --release --locked
cargo test --locked --all-targets
cargo clippy --locked --all-targets --all-features -- -D warnings
```

The executable has no Python, OpenSSL, model, or voice-asset prerequisite.
Tagged releases contain native Windows, macOS, and Linux archives plus checksums
and an SBOM. See the [third-party notices](THIRD_PARTY_NOTICES.md) and exact
[release-integrity status](docs/release-integrity.md).

See the [provider specification](docs/SPEC.md) and the host-neutral
[UtterPipe v1 specification](https://github.com/4piu/utterpipe/blob/main/docs/SPEC.md).

Licensed under Apache-2.0.
