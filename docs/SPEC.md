# OpenAI-compatible HTTP provider specification

Status: locally implemented; public name and pre-release compatibility provisional
Provider slug: `openai-http`
Executable: `utterpipe-openai-http`
Initial provider version: `0.1.0`
UtterPipe protocol majors: `1`

This document is normative for this provider. It supplements the host-neutral
[UtterPipe Protocol v1](https://github.com/4piu/utterpipe/blob/main/docs/SPEC.md)
specification and does not change that contract.

## 1. Purpose

`utterpipe-openai-http` connects any UtterPipe host to one startup-configured
HTTP endpoint implementing the common subset of OpenAI's
`POST /v1/audio/speech` API.

It supports either an explicitly loopback HTTP service or an explicitly remote
HTTPS service. It does not run, install, configure, or update the service behind
that endpoint.

The authoritative compatibility anchor is the OpenAI
[Create speech API](https://platform.openai.com/docs/api-reference/audio/createSpeech):
the request contains `model`, `input`, `voice`, and `response_format`, and the
response body contains audio bytes. This provider deliberately uses only the
smallest widely implemented subset.

## 2. Goals

- One small native executable for Windows, macOS, and Linux.
- No Python, OpenSSL, engine, model, or voice assets.
- Exact configured endpoint/model/voice; synthesis cannot redirect them.
- Loopback-only operation by default.
- Explicit opt-in and disclosure for remote HTTPS.
- Optional Bearer credential supplied as a provider option.
- Bounded complete WAV, incremental raw PCM16, or complete/incremental native
  MP3, Ogg Opus, AAC, and FLAC relay.
- Fast cancellation of the local HTTP request.
- Configured voice manifest because OpenAI speech compatibility has no standard
  voice-list endpoint.

## 3. Non-goals

- OpenAI Realtime, Chat Completions audio, transcription, or voice creation.
- `/v1/models` discovery as a source of truth.
- Service installation, process supervision, model download, or health-specific
  vendor APIs.
- Arbitrary request headers, arbitrary paths, per-call URLs, per-call models,
  per-call voices, custom CAs, insecure TLS, redirects, or proxy support.
- Automatic retries of a potentially billable synthesis request.
- Decoding, codec validation, or transcoding audio responses.

## 4. Upstream contract and compatibility claim

The provider always sends:

```http
POST <base_url>/audio/speech
Content-Type: application/json
Authorization: Bearer <resolved secret>   # only when configured
```

```json
{
  "model": "<initialized model_id>",
  "input": "<synthesis text>",
  "voice": "<initialized voice_id>",
  "response_format": "<wav-pcm-mp3-opus-aac-or-flac>"
}
```

When configured, `speed` and `instructions` are added. No other OpenAI or
vendor-specific field is sent.

With the default `http_audio_format = "wav"`, it sends `Accept: audio/wav`,
requests `response_format: "wav"`, validates the complete PCM16 RIFF/WAVE body,
and uses UtterPipe complete delivery.

With `http_audio_format = "pcm"`, it sends `Accept:
application/octet-stream`, requests `response_format: "pcm"`, and treats the
body as headerless signed 16-bit little-endian samples for UtterPipe incremental
delivery. The official OpenAI API documents raw PCM as 24 kHz signed 16-bit
little-endian audio without a header. For exactly
`https://api.openai.com/v1/audio/speech`, the provider therefore supplies the
known 24 kHz mono metadata. An OpenAI-compatible endpoint must explicitly
configure its PCM rate and channel count because the body cannot declare them.

With `http_audio_format = "mp3"`, `"opus"`, `"aac"`, or `"flac"`, it requests
the same OpenAI `response_format`, sends the corresponding `Accept` value
`audio/mpeg`, `audio/ogg`, `audio/aac`, or `audio/flac`, and relays the HTTP
entity-body bytes unchanged using the registered UtterPipe media type. The
host's delivery preference chooses complete or incremental delivery. In
incremental mode, the provider removes HTTP transfer framing and promptly
forwards each nonempty entity-body range, splitting only to satisfy UtterPipe's
1 MiB frame limit. It does not parse containers, codec frames, packets, or codec
metadata. UtterPipe frame boundaries have no codec significance.

Compatibility means an endpoint implements the selected branch of this
contract. It does not imply OpenAI model names, built-in voice names, pricing,
retention, authentication, discovery, error shape, or service quality. All
Other fields remain outside the required common subset.

## 5. Technology choice

Implementation language: Rust 2024 edition, minimum Rust 1.88.

Planned libraries:

- Tokio for the protocol reader, cancellation, deadlines, and HTTP task;
- Reqwest with default features disabled and its Rustls backend;
- Rustls configured with `rustls-platform-verifier` for platform trust behavior;
- `url` for standards-based endpoint parsing;
- Serde/serde_json for the UtterPipe and HTTP request schemas;
- Clap for the direct CLI;
- `thiserror` for internal typed errors.

All dependency versions are locked per release. The implementation must call an
explicit Reqwest TLS-backend builder rather than relying on additive Cargo
features to choose TLS accidentally.

Why Rust:

- produces one native entry-point file without a language runtime;
- shares implementation skills with the first host without coupling releases;
- provides bounded async I/O and cancellation without an HTTP sidecar;
- supports all claimed desktop targets;
- avoids OpenSSL packaging by using Rustls.

Rejected alternatives:

- Python would make a tiny HTTP adapter depend on an interpreter/environment;
- curl subprocesses expose more mutable environment/configuration and complicate
  cancellation, byte limits, and portable error handling;
- embedding engine-specific HTTP code inside a host defeats provider
  independence.

## 6. Platform artifacts

Initial target matrix:

| OS | Architecture | Target | Runtime prerequisites |
| --- | --- | --- | --- |
| Windows | x86_64 | `x86_64-pc-windows-msvc` | supported Windows certificate APIs |
| macOS | arm64 | `aarch64-apple-darwin` | macOS 11+ certificate APIs |
| macOS | x86_64 | `x86_64-apple-darwin` | macOS 11+ certificate APIs |
| Linux | x86_64 | `x86_64-unknown-linux-gnu` | system CA bundle and compatible glibc |

A future public release must publish one archive, SHA-256 checksum, notices, and
SBOM per target. Signing/notarization follows the same staged policy as the host
and must be stated on each release. No model may be included.

## 7. Identity and capabilities

The hello response reports:

```json
{
  "slug": "openai-http",
  "name": "OpenAI-compatible HTTP TTS provider",
  "vendor": "UtterPipe contributors"
}
```

Hello capability and delivery declaration:

```json
{
  "capabilities": {
    "synthesis": true,
    "cancellation": true,
    "model_catalog": false,
    "voice_catalog": true,
    "prepare": false,
    "remove": false,
    "voice_import": false
  },
  "delivery_modes": ["incremental", "complete"],
  "audio_formats": [
    "audio/flac",
    "audio/aac",
    "audio/ogg;codecs=opus",
    "audio/mpeg",
    "audio/pcm;codec=pcm_s16le",
    "audio/wav;codec=pcm_s16le"
  ]
}
```

Cancellation aborts the provider's HTTP request and response body promptly. It
cannot guarantee that a remote server stops inference or billing after its
client disconnects; direct CLI/help text and host-visible diagnostics must say
so.

## 8. Provider options

The complete v1 options table is:

| Option | Type | Required | Default | Rules |
| --- | --- | --- | --- | --- |
| `base_url` | string | yes | — | Absolute URL ending at an API root such as `http://127.0.0.1:7788/v1`; no credentials, query, or fragment |
| `transport` | string enum | no | `loopback_http` | `loopback_http` or `remote_https` |
| `http_audio_format` | string enum | no | `wav` | `wav`, `pcm`, `mp3`, `opus`, `aac`, or `flac`; encoded formats support complete and incremental delivery |
| `pcm_sample_rate_hz` | integer | conditional | official PCM: `24000` | `8000..96000`; both PCM metadata fields are required in PCM mode and forbidden otherwise |
| `pcm_channels` | integer | conditional | official PCM: `1` | `1` or `2`; both PCM metadata fields are required in PCM mode and forbidden otherwise |
| `api_key` | string | no | omitted | 1–4096 code points with no Unicode control characters |
| `speed` | finite number | no | omitted | `0.25..4.0`; sent only when configured |
| `instructions` | string | no | omitted | 1–2048 Unicode scalar values; sent only when configured |
| `voices` | array of tables | no | empty | Configured discovery manifest defined below; maximum 256 |

Unknown options are errors.

Each `voices` item is strict:

| Field | Type | Required | Rules |
| --- | --- | --- | --- |
| `id` | string | yes | 1–256 code points, unique, no Unicode control characters |
| `name` | string | no | defaults to `id`; 1–256 code points, no Unicode control characters |
| `languages` | string array | no | unique BCP-47-like display tags, maximum 32 |
| `description` | string | no | maximum 512 code points, no Unicode control characters |

The initialized `voice_id` is always returned by `catalog.voices`, even if it
is absent from the manifest; its fallback display name equals its ID and its
kind is `remote`. Manifest entries are informational and do not grant per-call
voice selection.

The provider publishes a JSON Schema Draft 2020-12 for these options during
hello and validates the same rules itself during initialization.

Options are fixed for the process session. `speed` demonstrates the
provider-specific control mechanism; it is not a per-request field and cannot
be changed by synthesis text or a runtime caller.

## 9. Endpoint validation

`base_url` is parsed once during initialization. It MUST:

- be absolute and hierarchical;
- contain a host and optional port;
- contain no username, password, query, or fragment;
- have a path whose normalized final segment is `v1`;
- contain no raw or percent-decoded `.` or `..` path segment before
  normalization;
- form the final endpoint by appending exactly `/audio/speech`.

`loopback_http` requires:

- scheme `http`;
- an IP-literal host in `127.0.0.0/8` or `::1`;
- no DNS resolution;
- redirects disabled;
- all environment/system proxies disabled.

Hostnames such as `localhost` are rejected in v1. Requiring an IP literal avoids
hosts-file surprises and DNS rebinding while keeping configuration explicit.

`remote_https` requires:

- scheme `https`;
- a DNS name or IP literal;
- platform certificate verification and hostname validation;
- redirects disabled;
- proxies disabled;
- no custom CA or certificate-verification bypass.

The provider does not resolve or connect during hello, initialization,
validation, or runtime health. Connection occurs only for synthesis or an
explicit direct `doctor --network` command.

## 10. Credentials

When `api_key` is configured, the provider validates it during session
initialization, holds owned copies in zeroizing memory, and sends it as an HTTP
Bearer credential. An empty, oversized, or control-containing value is
`invalid_options`.

The secret necessarily exists in the host configuration and initialization
frame. The provider never returns it through protocol messages, stores it in
provider data/cache, places it in process arguments, or writes it to stderr.
Hosts are responsible for protecting any configuration file that contains it.

When `api_key` is omitted, no `Authorization` header is sent. Arbitrary headers
and credentials embedded in the URL are rejected. The provider does not
interpret OpenAI SDK environment variables implicitly.

## 11. Model and voice mapping

The initialized UtterPipe `model_id` maps byte-for-byte to HTTP `model` after
validation that it is 1–256 code points and contains no Unicode control
characters.

The initialized `voice_id` maps byte-for-byte to HTTP `voice` after the same
validation. Protocol v1 sends only a string voice, not the official API's custom
voice object form.

`model_catalog` is false because `/v1/models` does not establish TTS support,
voice compatibility, or portability across compatible servers.

`voice_catalog` is true because the provider can return the strict configured
manifest plus the selected voice. Catalog operations never contact the endpoint.

## 12. Storage and management

This provider owns no models, voices, license acceptances, or durable operational
state. `data_dir` remains empty. `cache_dir` may contain no response audio and is
unused in v1.

Any number of provider processes may use the same empty roots concurrently.
They share no mutable files, HTTP client, credentials, or in-memory state.

The provider advertises no prepare, remove, or voice-import capability. A host's
`prepare` command reports that the selected external service must be managed
outside this provider and performs no mutation.

## 13. Runtime initialization and health

Initialization validates options, endpoint policy, the optional credential,
model/voice IDs, and host acceptance of the delivery/format selected by
`http_audio_format`. WAV selects complete delivery, PCM selects incremental
delivery, and MP3/Opus/AAC/FLAC select the host's first accepted delivery
preference. It creates an HTTP client, but does not resolve DNS, connect, or
send a request.
This selection is mandatory for runtime sessions. A management session performs
no synthesis and may negotiate the host's complete PCM16 WAV pair independently
so validation and catalog operations do not require an incremental consumer.

`runtime.health` reports local client/configuration readiness only. It never
calls the endpoint and never incurs billing.

Direct `doctor` performs the same local checks. `doctor --network` may issue an
HTTP `HEAD` or `GET` only if a future provider version documents a portable,
non-billable probe. Until then it reports that no portable network health route
exists and does not synthesize a test phrase.

## 14. Synthesis

For each UtterPipe `synthesis.start`, the provider:

1. validates at most 4,096 Unicode scalar values and the host's lower negotiated
   limit;
2. creates the fixed JSON request from initialized state;
3. sets `Content-Type: application/json` and the selected `Accept` value;
4. applies a 5-second connect timeout and the host-negotiated total synthesis
   deadline;
5. sends exactly one HTTP POST without retry;
6. rejects redirects;
7. requires a 2xx response;
8. rejects a declared `Content-Length` above the negotiated audio limit;
9. enforces the cumulative byte limit while reading the response.

In WAV mode, it validates RIFF/WAVE PCM16 structure, channels, sample rate,
internal sizes, and decoded duration before returning one complete UtterPipe
audio frame. A complete bounded body may use paired `0xFFFFFFFF` RIFF and
`data` length sentinels emitted by streaming speech endpoints; the provider
derives and writes exact lengths before emitting it. A lone sentinel or any
other size mismatch is rejected.

In PCM mode, it emits `synthesis.audio_begin` immediately before the first
samples and streams consecutive UtterPipe audio frames before the HTTP body is
complete. It retains only an incomplete sample frame between HTTP chunks,
splits output into aligned frames no larger than 1 MiB, and uses a bounded
four-frame channel so pipe playback backpressure reaches the network reader.
Every frame is aligned to `channels * 2` bytes. An empty response or incomplete
final sample frame is `synthesis_failed`; the terminal response reports exact
cumulative byte and frame counts and is followed by no audio.

In MP3, Opus, AAC, and FLAC modes, the provider performs transport validation
only: TLS, HTTP status, redirects, transfer decoding, deadline, declared and
cumulative wire-byte limits, and exact relayed byte/frame counts. Complete
delivery reads the bounded entity body and emits one frame. Incremental delivery
uses the same bounded four-frame backpressure channel as PCM and forwards bytes
before HTTP completion without alignment or codec inspection. Empty bodies
fail. Terminal metadata omits sample rate and channels because the streams are
self-describing. The downstream host is responsible for the single
codec/container validation and decoding pass, decoded-duration limit, and
decoded playback queue.

The provider does not transcode. A server that ignores the selected
`response_format`, returns compressed/non-PCM WAV in WAV mode, or returns PCM
with metadata different from the configured contract is incompatible.

HTTP response bodies are never written to disk. Error bodies are drained only
up to 64 KiB and are not copied into diagnostics because a service may echo the
spoken input or sensitive server details. Errors report the HTTP status and a
stable protocol code.

The provider sends configured `speed` and `instructions` only when present. It
does not infer defaults beyond omission, because compatible servers may not
implement those optional official fields.

No automatic retry occurs for connect failure, timeout, 429, 5xx, truncated
body, or invalid audio: synthesis can be billable and is not known idempotent.

## 15. Cancellation and shutdown

The protocol reader remains active in its own async task while the HTTP request
runs. `synthesis.cancel` cancels the request future, drops the response body and
connection, returns `cancelled` for the original synthesis, and accepts later
runtime requests using a fresh HTTP connection.

The same process handles repeated sequential synthesis requests and has no idle
timeout. While an HTTP request is active, other synthesis/health requests return
`busy`; cancellation and shutdown remain responsive.

Cancellation grace is one second. If the network task does not terminate, the
provider exits nonzero so the host can replace it. A disconnect does not prove
that the remote service stopped work.

Shutdown cancels any active request, awaits the same grace period, drops the
HTTP client, writes the shutdown response, and exits zero. The provider creates
no subprocesses.

## 16. HTTP errors

| Condition | UtterPipe error |
| --- | --- |
| Invalid URL/options/credential | `invalid_options` |
| DNS/connect/TLS/HTTP transport failure | `network_error` |
| Total deadline | `timeout` |
| HTTP 401 or 403 | `engine_unavailable` with authentication/authorization message |
| HTTP 404 | `engine_unavailable` with endpoint-path message |
| HTTP 408 or 429 | `network_error` |
| Other non-2xx | `synthesis_failed` |
| Declared/read body too large | `output_too_large` |
| Wrong/truncated/invalid WAV, unaligned/empty PCM, or empty encoded body | `synthesis_failed` |
| Cancellation | `cancelled` |

Messages include no response body, request JSON, spoken text, credential, or
full URL query (queries are forbidden). Stderr may include the origin and status
at debug level but not the synthesis path if a future path could contain data.

## 17. Direct CLI

V1 exposes:

```text
utterpipe-openai-http info
utterpipe-openai-http doctor --base-url <URL> --transport <MODE> [OPTIONS]
utterpipe-openai-http voices --voice <ID> [--voice <ID> ...]
utterpipe-openai-http protocol --stdio
```

The direct CLI cannot read host-specific configuration, accepts no provider
configuration file of its own, and persists no settings. Non-secret diagnostic
inputs may be supplied as explicit flags; the API key is accepted only through
protocol initialization and never as a process argument. Existing files are
never modified.

`info` requires no config and prints identity/version/capabilities. `doctor` and
`voices` call the same internal validation/catalog functions as protocol mode.
No direct command places a secret value in an argument.

## 18. Diagnostics

The current executable emits one single-line, timestamp-free `error:` diagnostic
when a top-level CLI or protocol failure reaches `main`. It has no verbosity
flag or multi-level logging interface in version 0.1.

Current process tests verify that returned control errors omit Bearer values,
spoken text, and echoed HTTP error bodies. Before public release, the same
matrix must inspect bounded stderr and cover credential values, endpoint
authorities, Rust error chains, and panic output. Any future diagnostic
levels must remain single-line and timestamp-free by default. Backtraces must
remain disabled unless an explicit developer-only mode can preserve the same
redaction guarantees.

## 19. Packaging and license

Provider license: Apache-2.0.

There is no checked-in CI or release-packaging workflow yet. The following are
future release gates, not claims about the current local repository: a public
archive must contain only the executable, license, third-party notices, SBOM,
and README; CI must build from a locked dependency graph, run vulnerability and
license checks, execute protocol conformance, and test against local mock
servers. None of those gates requires an OpenAI API key.

The provider name describes an API shape and does not claim endorsement by
OpenAI. Documentation distinguishes official OpenAI behavior from third-party
“compatible” behavior.

## 20. Release acceptance matrix

The current local suite covers the core mock-HTTP lifecycle, cancellation,
redaction, storage-root independence, and network-idle validation. A public
release must complete the remaining applicable cases in this matrix in
addition to common provider conformance:

- every option and strict unknown-field rejection;
- base-path joining and rejection of credentials/query/fragment/dot segments;
- loopback IPv4/IPv6 acceptance and all non-loopback HTTP rejection;
- remote HTTPS certificate, hostname, expiry, and untrusted-root failures;
- redirect rejection for every status class;
- proxy environment ignored;
- credential absent/present/redacted behavior;
- exact minimal JSON body and optional-field omission;
- 4,096-code-point boundary and Unicode round trip;
- 2xx WAV, chunked WAV, absent/incorrect Content-Length;
- PCM first-frame delivery before HTTP completion, arbitrary HTTP chunk
  boundaries, sample alignment, cumulative counts, and bounded frame sizes;
- compressed WAV, malformed RIFF, trailing/truncated body, and oversized output
  rejection;
- MP3, Ogg Opus, AAC, and FLAC complete/incremental exact byte relay, arbitrary
  HTTP and UtterPipe boundaries, prompt first-frame delivery, counts, and
  empty-body rejection (codec validity is a host test);
- connect, header, stalled-body, and total timeouts;
- no retry after server observes a request;
- cancellation before connect, during upload, before headers, and during body;
- remote server continuing after disconnect disclosure;
- HTTP status mapping with an error body that echoes secret/text;
- concurrent second synthesis returns `busy`;
- two independent provider processes using the same roots and endpoint do not
  share or corrupt state;
- repeated sequential requests reuse one process; idle wait, stdin EOF, and
  shutdown during an HTTP request leave no orphan;
- runtime health and validation make zero network requests;
- Windows/macOS/Linux certificate and binary packaging behavior.

## 21. Accepted project decisions

Local implementation uses the provisional UtterPipe prefix and Apache-2.0. WAV
remains the default complete-delivery compatibility path; explicit PCM mode
uses genuine incremental delivery because the upstream response exposes raw
samples while generation is still in progress. MP3, Ogg Opus, AAC, and FLAC are
relayed unchanged in either host-selected delivery mode; downstream owns
decoding.

No OpenAI API key or paid integration test is required for the first
implementation. Optional official-endpoint tests, if later added, must be
manually triggered, tightly bounded, and never run on pull requests.
