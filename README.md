# UtterPipe OpenAI-compatible HTTP provider

`utterpipe-openai-http` is a small, self-contained provider that adapts an
OpenAI-compatible `POST /v1/audio/speech` endpoint to the UtterPipe TTS Provider
Protocol. It supervises no service and downloads no models.

The provider accepts either an explicitly loopback HTTP endpoint or an
explicitly remote HTTPS endpoint. It sends one non-retried request and accepts
complete PCM16 RIFF/WAVE, incremental raw PCM16, or unchanged
MP3/Ogg Opus/AAC/FLAC with complete or incremental delivery. Redirects and
proxies are disabled.

## Build

Rust 1.88 or newer is required.

```sh
cargo build --release --locked
cargo test --locked --all-targets
cargo clippy --locked --all-targets --all-features -- -D warnings
```

The release executable is `target/release/utterpipe-openai-http` (or `.exe` on
Windows). It has no language-runtime or OpenSSL prerequisite. Remote HTTPS uses
the operating system's certificate-verification policy through Rustls' platform
verifier.

## Commands

```text
utterpipe-openai-http info
utterpipe-openai-http doctor --base-url http://127.0.0.1:7788/v1
utterpipe-openai-http doctor --base-url https://api.openai.com/v1 --transport remote_https --http-audio-format pcm --api-key-env OPENAI_TTS_API_KEY
utterpipe-openai-http voices --voice alloy --voice nova
utterpipe-openai-http protocol --stdio
```

`doctor` validates endpoint policy, options, and a configured credential
environment variable without accessing the network. `doctor --network` explains
that protocol v1 has no portable non-billable probe and still sends no request.

`protocol --stdio` is the machine entry point. Standard output is reserved for
UtterPipe frames; diagnostics use standard error.

## Provider options

An UtterPipe host supplies options during `session.initialize`:

```json
{
  "base_url": "http://127.0.0.1:7788/v1",
  "transport": "loopback_http",
  "http_audio_format": "pcm",
  "pcm_sample_rate_hz": 24000,
  "pcm_channels": 1,
  "api_key_env": "MY_TTS_API_KEY",
  "speed": 1.05,
  "instructions": "Speak calmly.",
  "voices": [
    {"id": "alloy", "name": "Alloy", "languages": ["en"]}
  ]
}
```

`transport` defaults to `loopback_http`, which requires an IP literal in
`127.0.0.0/8` or `::1`. `remote_https` must be selected explicitly for an HTTPS
endpoint. URLs cannot contain credentials, query strings, fragments, or dot
segments and must end at a `v1` API root.

`http_audio_format` defaults to `wav`, preserving complete delivery. Selecting
`pcm` requests raw signed 16-bit little-endian samples and negotiates UtterPipe
incremental delivery. For the exact official `https://api.openai.com/v1`
endpoint, PCM defaults to 24 kHz mono. OpenAI-compatible endpoints must set both
`pcm_sample_rate_hz` and `pcm_channels`, because raw samples carry no metadata.
Selecting `mp3`, `opus`, `aac`, or `flac` asks the host to negotiate complete or
incremental encoded delivery. The provider removes HTTP transfer framing and
relays the entity body unchanged; the downstream host validates and decodes it.
This keeps the provider small and avoids duplicate codec work. Encoded modes
omit PCM metadata because their streams are self-describing. A host that cannot
decode one of these formats simply omits it from negotiation.

When `api_key_env` is present, only the environment-variable name is configured.
The provider resolves the value at initialization, sends it as a Bearer token,
and never reports or persists it. Do not place an API key directly in a URL,
command argument, TOML field, or voice manifest.

The voice list is a configured display manifest. OpenAI-compatible speech APIs
do not define portable voice discovery; the initialized voice ID is always
included even when absent from the manifest.

## Privacy, billing, and cancellation

Synthesis text is sent to the configured service. Complete responses are kept
in memory; incremental PCM/MP3/Opus/AAC/FLAC uses bounded buffers and
backpressure. The provider does not log request or response bodies and writes
no cache or operational data. Consult the selected service for its retention
and privacy policy.

Each synthesis may be billable. The provider never retries it automatically.
Cancellation closes the local HTTP request promptly, but it cannot prove that a
remote service stopped inference or billing.

## Voice and service licenses

Voice-manifest IDs, display names, and descriptions reject all Unicode control
characters so catalog output remains safe to render. Entries describe a remote
service resource, not content licensed
by this provider. Users are responsible for the selected endpoint's model,
voice, content, consent, and usage terms. The provider does not accept service
licenses on a user's behalf.

## Packaging

A future release archive must contain the executable, this README, `LICENSE`,
generated third-party notices, an SBOM, and a SHA-256 checksum. No packaging or
CI workflow is checked in yet. No engine, model, voice, credential, or provider
configuration may be bundled. Releases must be built with `--locked`; target
support and signing/notarization status must be stated per artifact.

See [SPEC.md](SPEC.md) for the complete normative provider behavior.

The provider uses Apache-2.0. The UtterPipe name remains provisional until
public name clearance.
