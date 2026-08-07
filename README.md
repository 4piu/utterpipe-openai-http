# UtterPipe OpenAI-compatible HTTP provider

`utterpipe-openai-http` is a small, self-contained provider that adapts an
OpenAI-compatible `POST /v1/audio/speech` endpoint to the UtterPipe TTS Provider
Protocol. It supervises no service and downloads no models.
All service settings arrive from the launching UtterPipe host during session
initialization.

The provider accepts either an explicitly loopback HTTP endpoint or an
explicitly remote HTTPS endpoint. It sends one non-retried request and accepts
complete PCM16 RIFF/WAVE, incremental raw PCM16, or unchanged
MP3/Ogg Opus/AAC/FLAC with complete or incremental delivery. Redirects and
proxies are disabled.

## Install

After the first tagged release, install the latest checksum-verified executable
for the current user:

```sh
curl -fsSL https://raw.githubusercontent.com/4piu/utterpipe-openai-http/main/install.sh | sh
```

```powershell
irm https://raw.githubusercontent.com/4piu/utterpipe-openai-http/main/install.ps1 | iex
```

The same one-line command handles initial installation, reinstallation, and
updates. Run it again to verify and replace the executable with the current
latest release. Stop running provider instances first, especially on Windows
where an active executable may be locked.

The default destinations are `${XDG_BIN_HOME:-$HOME/.local/bin}` on Unix and
`%LOCALAPPDATA%\Programs\UtterPipe\bin` on Windows. Agent Speak discovers the
provider there through `PATH`, or beside its own executable.

Remove the executable with:

```sh
curl -fsSL https://raw.githubusercontent.com/4piu/utterpipe-openai-http/main/install.sh | sh -s -- --uninstall
```

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/4piu/utterpipe-openai-http/main/install.ps1))) -Uninstall
```

Provider configuration and credentials are never stored by the installer.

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
utterpipe-openai-http doctor --base-url https://api.openai.com/v1 --transport remote_https --http-audio-format pcm
utterpipe-openai-http voices --voice alloy --voice nova
utterpipe-openai-http protocol --stdio
```

`doctor` validates endpoint policy and non-secret options without accessing the
network. `doctor --network` explains that protocol v1 has no portable
non-billable probe and still sends no request. Credentials are accepted only as
provider options during protocol initialization, keeping them out of process
arguments.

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
  "api_key": "replace-with-service-api-key",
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

When `api_key` is present and non-empty, the provider sends it as a Bearer token.
It redacts the value from diagnostics, holds owned copies in zeroizing memory,
and never reports or persists it. When omitted, no `Authorization` header is
sent. Keep the host configuration containing the key private; do not place it
in a URL, command argument, or voice manifest.

The voice list is a configured display manifest. OpenAI-compatible speech APIs
do not define portable voice discovery; the initialized voice ID is always
included even when absent from the manifest.

## Use with Agent Speak

The following `[tts]` portion targets OpenAI's official speech endpoint with its
current `gpt-4o-mini-tts` model and `coral` voice. The same provider also works
with a compatible endpoint by changing the provider options.

```toml
schema_version = 1

[tts]
enabled = true
backend = "utterpipe-openai-http"
model_id = "gpt-4o-mini-tts"
voice_id = "coral"
maximum_characters = 500

[tts.provider_options]
base_url = "https://api.openai.com/v1"
transport = "remote_https"
http_audio_format = "pcm"
api_key = "replace-with-service-api-key"
instructions = "Speak clearly and naturally."
voices = [{ id = "coral", name = "Coral", languages = ["en"] }]
```

Agent Speak passes `provider_options` directly during provider initialization.
The profile therefore contains the API key in plaintext and should be readable
only by its user. PCM is raw 24 kHz signed 16-bit little-endian audio for this
endpoint and allows incremental playback. See Agent Speak's complete
[`openai-http-provider.toml`](https://github.com/4piu/agent-speak/blob/master/examples/openai-http-provider.toml)
example and OpenAI's official
[text-to-speech guide](https://developers.openai.com/api/docs/guides/text-to-speech).
Validate and run the complete profile with `agent-speak validate --config
<PATH>` and `agent-speak serve --config <PATH>`.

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

Tagged releases build native Windows, macOS, and Linux archives containing the
provider, this README, the specification, and `LICENSE`. Each archive has a
SHA-256 checksum; the release also carries corresponding source and a CycloneDX
SBOM. No engine, model, voice, credential, or provider configuration is bundled.
Artifacts are unsigned unless their release notes state otherwise.

See [the provider specification](docs/SPEC.md) for the complete normative
behavior.

The provider uses Apache-2.0. The UtterPipe name remains provisional until
public name clearance.
