# Usage and configuration reference

Start with the [README quick start](../README.md#quick-start-with-agent-speak).
This page collects options and maintenance commands that are not needed in the
shortest first run.

## Local endpoint

For a compatible server listening on the same machine, use provider options
like these in the Agent Speak profile:

```toml
[tts.provider_options]
base_url = "http://127.0.0.1:7788/v1"
transport = "loopback_http"
model = "local-model"

[tts.utterance_options]
voice = "local-voice"
```

Use your server's port, model, and voice. Loopback HTTP accepts only a
`127.0.0.0/8` or `::1` IP literal; `localhost` is intentionally rejected. Add
`api_key` under `[tts.provider_options]` only when the local server requires a
Bearer credential.

## Provider options

Fixed provider options belong in Agent Speak's `[tts.provider_options]` table:

| Option | Required | Meaning |
| --- | --- | --- |
| `base_url` | yes | Compatible API root ending in `/v1` |
| `model` | yes | Service-specific speech model identifier |
| `transport` | no | `loopback_http` (default) or explicit `remote_https` |
| `api_key` | no | Bearer credential; stored in the host profile |
| `pcm_sample_rate_hz`, `pcm_channels` | sometimes | Supply both for raw PCM from a compatible endpoint with a nonstandard layout |
| `max_concurrent_requests` | no | Requests run at once for a protocol v2 host (1–8, default 1); raise only if the server handles parallel requests |

Per-utterance defaults belong in `[tts.utterance_options]`: `voice` (defaults
to `alloy`), `speed`, and `instructions`. An Agent Speak profile may allow
agents to override selected values by naming them in
`tts.agent_utterance_options`. Model and voice catalogs are service-specific;
the provider does not invent or download them.

The exact official OpenAI endpoint has a known 24 kHz mono raw PCM layout. For
another compatible endpoint, configure both PCM metadata fields if raw PCM
should be selectable. They are unnecessary when using WAV or an encoded format.

## Local diagnostics

`doctor` validates endpoint policy and options without contacting the service.
Even `--network` only explains why there is no portable, non-billable probe:

```sh
utterpipe-openai-http doctor \
  --base-url https://api.openai.com/v1 \
  --transport remote_https \
  --model gpt-4o-mini-tts \
  --voice coral
```

Run `utterpipe-openai-http doctor --help` for optional PCM, speed, and
instruction checks. A real end-to-end check requires synthesis and may be
billable.

## Install location and removal

The Unix installer defaults to `${XDG_BIN_HOME:-$HOME/.local/bin}`. The Windows
installer defaults to `%LOCALAPPDATA%\Programs\UtterPipe\bin`. Agent Speak
discovers the executable on `PATH` or beside its own executable.

Uninstall on Unix:

```sh
curl -fsSL https://raw.githubusercontent.com/4piu/utterpipe-openai-http/main/install.sh | sh -s -- --uninstall
```

Uninstall on Windows:

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/4piu/utterpipe-openai-http/main/install.ps1))) -Uninstall
```

The provider stores no configuration or model assets, so the ordinary
uninstall removes everything installed by it.
