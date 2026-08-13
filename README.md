# UtterPipe OpenAI HTTP — text-to-speech endpoint provider

`utterpipe-openai-http` lets an [UtterPipe](https://github.com/4piu/utterpipe)
host such as [Agent Speak](https://github.com/4piu/agent-speak) use a service
that implements `POST /v1/audio/speech`.

## Before you install

The download contains **only the provider executable**. It does not include
Agent Speak, a speech service, a model, a voice, or an API key. To hear speech
you need:

- an UtterPipe host (the quick start below uses Agent Speak); and
- a compatible local endpoint, or an HTTPS endpoint plus any credential,
  model, and voice identifiers required by that service.

Synthesis sends the text you ask it to speak to the configured endpoint. A
remote service may retain that text and charge for every request. This provider
sends one request and never retries it, but cancelling locally cannot guarantee
that remote inference or billing stopped. Check your service's privacy,
retention, pricing, model, and voice documentation before use.

## Quick start with Agent Speak

Install or update the provider:

```sh
curl -fsSL https://raw.githubusercontent.com/4piu/utterpipe-openai-http/main/install.sh | sh
```

```powershell
irm https://raw.githubusercontent.com/4piu/utterpipe-openai-http/main/install.ps1 | iex
```

Confirm that the same environment which launches Agent Speak can find it:

```sh
utterpipe-openai-http info
```

If you use the Agent Speak VS Code extension, run **Agent Speak: Open Provider
Folder** and copy the installed `utterpipe-openai-http` executable there
(`utterpipe-openai-http.exe` on Windows). The extension checks this managed
folder before inherited `PATH`, making provider selection predictable.
Use `command -v utterpipe-openai-http` on macOS/Linux or
`(Get-Command utterpipe-openai-http).Source` in PowerShell to locate it.

Install Agent Speak separately if needed, then create its complete starter
profile:

```sh
agent-speak config create --output ./.agent-speak.toml
```

In that file, replace the generated `[tts]` section with this minimal remote
HTTPS configuration (including both nested `tts` tables):

```toml
[tts]
enabled = true
provider = "utterpipe-openai-http"
maximum_characters = 500
agent_utterance_options = []
audio_deliveries = [
  { mode = "complete", format = "audio/wav;codec=pcm_s16le" },
]

[tts.provider_options]
base_url = "https://api.openai.com/v1"
transport = "remote_https"
api_key = "replace-with-service-api-key"
model = "gpt-4o-mini-tts"

[tts.utterance_options]
voice = "coral"
```

Those model and voice values are examples for the shown endpoint; use values
supported by your service. The API key is plaintext in the profile, so keep the
file private. It is not logged or persisted separately by this provider.

Validate the profile and provider without contacting the speech service:

```sh
agent-speak validate --config ./.agent-speak.toml
```

Configure your MCP client to launch Agent Speak with an **absolute** profile
path:

```text
agent-speak serve --config /absolute/path/to/.agent-speak.toml
```

After the MCP server starts, call `get_audio_capabilities`, then call
`speak_text` with a short test sentence. The `speak_text` call is the first step
above that contacts the service and it may be billable. See the
[Agent Speak MCP setup](https://github.com/4piu/agent-speak#register-with-an-mcp-host)
for client-specific examples.

For a local service, omit `api_key` when it is not needed and use
`base_url = "http://127.0.0.1:PORT/v1"`, `transport = "loopback_http"`, and the
service's model and voice identifiers. See [usage and configuration](docs/USAGE.md)
for the complete option list, local endpoint rules, diagnostics, install paths,
and uninstall commands.

## Reference

The provider supports WAV, raw PCM16, MP3, Ogg Opus, AAC, and FLAC. Redirects,
proxies, and automatic retries are disabled. See the [provider
specification](docs/SPEC.md) for the exact endpoint policy, audio negotiation,
validation limits, security model, and errors.

## Development and license

Rust 1.88 or newer is required:

```sh
cargo build --release --locked
cargo test --locked --all-targets
cargo clippy --locked --all-targets --all-features -- -D warnings
```

Tagged releases contain native archives, checksums, and an SBOM, but no Python,
OpenSSL, model, voice, or service runtime. See the [third-party
notices](THIRD_PARTY_NOTICES.md) and [release-integrity status](docs/release-integrity.md).

Licensed under Apache-2.0.
