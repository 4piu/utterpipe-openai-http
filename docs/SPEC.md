# OpenAI-compatible HTTP provider specification

- Status: implemented
- Provider slug: `openai-http`
- Executable: `utterpipe-openai-http`
- Provider version: `0.1.0`
- UtterPipe protocol major: `1`

This document is normative for this provider. It supplements the host-neutral
[UtterPipe v1 specification](https://github.com/4piu/utterpipe/blob/main/docs/SPEC.md).

## 1. Scope

The provider connects one UtterPipe session to one configured endpoint exposing
the common `POST /v1/audio/speech` shape. It supports loopback HTTP and remote
HTTPS. It does not supervise the upstream service, discover or install models,
or persist configuration.

The provider sends one non-retried request per synthesis:

```http
POST <base_url>/audio/speech
Content-Type: application/json
Authorization: Bearer <api_key>  # only when configured
Accept: <selected response media type>
```

```json
{
  "model":"<configured model>",
  "input":"<utterance text>",
  "voice":"<requested voice or alloy>",
  "response_format":"<selected upstream format>",
  "speed":1.0,
  "instructions":"optional guidance"
}
```

`speed` and `instructions` are omitted when the current utterance does not
supply them. No other vendor-specific request members are sent.

Compatibility with this provider means an endpoint implements the selected
branch of this request/response contract. It does not imply common model names,
voices, catalogs, authentication, pricing, retention, or error bodies.

## 2. Identity and capabilities

Hello reports:

```json
{
  "slug":"openai-http",
  "name":"OpenAI-compatible HTTP TTS provider",
  "vendor":"UtterPipe contributors",
  "version":"0.1.0"
}
```

Capabilities are `synthesis` and `synthesis.cancel`. `catalogs` and
`import_kinds` are empty. The common API provides no portable model or voice
catalog, and this provider MUST NOT synthesize one from local configuration.

The provider advertises these exact registered audio pairs, in this order:

| Delivery | UtterPipe format | Upstream `response_format` | HTTP `Accept` |
| --- | --- | --- | --- |
| complete | `audio/wav;codec=pcm_s16le` | `wav` | `audio/wav` |
| incremental | `audio/pcm;codec=pcm_s16le` | `pcm` | `application/octet-stream` |
| complete, incremental | `audio/mpeg` | `mp3` | `audio/mpeg` |
| complete, incremental | `audio/ogg;codecs=opus` | `opus` | `audio/ogg` |
| complete, incremental | `audio/aac` | `aac` | `audio/aac` |
| complete, incremental | `audio/flac` | `flac` | `audio/flac` |

Runtime initialization returns the nonempty order-preserving subset of
host-offered exact pairs it can serve. Every synthesis selects one returned
pair. Provider options do not independently select the wire format. Raw PCM is
available only when its sample metadata can be resolved.

## 3. Provider options

Runtime options form a closed object:

| Option | Type | Required | Default and constraints |
| --- | --- | --- | --- |
| `base_url` | string | yes | Absolute compatible API root; rules below |
| `model` | string | yes | 1–256 code points; no Unicode controls |
| `transport` | string | no | `loopback_http`; alternatively `remote_https` |
| `pcm_sample_rate_hz` | integer | conditional | 8,000–96,000; supplied with `pcm_channels` |
| `pcm_channels` | integer | conditional | 1 or 2; supplied with `pcm_sample_rate_hz` |
| `api_key` | string | no | 1–4,096 code points; no Unicode controls; `writeOnly` |
| `max_concurrent_requests` | integer | no | 1 by default; 1–8; caps protocol major 2 synthesis slots (§11) |

The runtime schema requires `base_url` and `model`. The management
schema contains the same properties but accepts `{}`. Unknown members and
explicit `null` values are errors.

For the exact resolved endpoint `https://api.openai.com/v1/audio/speech`, absent
PCM metadata resolves to 24,000 Hz mono. A different compatible endpoint may
initialize without PCM metadata when another delivery pair is negotiated, but
selecting raw PCM then returns `invalid_provider_options`. Supplying only one
metadata field is invalid.

### 3.1 Endpoint policy

`base_url` MUST:

- be an absolute hierarchical URL with a host;
- contain no username, password, query, fragment, or raw/decoded dot segment;
- end in a path segment exactly equal to `v1`;
- produce the speech endpoint by appending exactly `/audio/speech`.

`loopback_http` requires `http` and an IP-literal host in `127.0.0.0/8` or
`::1`; names such as `localhost` are rejected. `remote_https` requires `https`
with platform certificate and hostname validation. Redirects and all
environment/system proxies are disabled in both modes. Custom headers, custom
CAs, TLS bypasses, arbitrary paths, and URL credentials are unsupported.

Hello, initialization, validation, and health MUST NOT resolve, connect, or
send a request. Only synthesis contacts the endpoint.

## 4. Utterance options

Runtime initialization returns an `utterpipe.utterance-options/1` schema with:

- `voice`: string from 1 through 256 code points; omission uses `alloy`;
- `speed`: finite number from 0.25 through 4.0;
- `instructions`: string from 1 through 2,048 code points.

All are optional. The host may send its configured defaults and per-call
overrides together on `synthesis.start`; omission uses the documented provider
behavior. A request never changes later requests or process state.

The provider validates the entire utterance-options object before network I/O.
Unknown members, explicit nulls, and invalid values return
`invalid_utterance_options`. These options cannot change endpoint, credential,
model, delivery pair, storage, or service-management state.

## 5. Initialization and management

Runtime initialization validates complete provider options, nonzero negotiated
limits, distinct absolute data/cache roots, and a nonempty duplicate-free audio
offer. It builds a network-idle HTTP client and returns its resolved exact-pair
set, the resolved utterance schema, and its JCS SHA-256 digest.

Management initialization accepts partial provider options and returns ready
without audio negotiation. `provider.validate` is local and read-only. It
returns `incomplete` with a bounded issue when `base_url` or `model` is missing;
otherwise it returns `ready`. Unsupported catalog, prepare, remove,
and import methods return `method_not_supported`.

The provider writes nothing beneath `data_dir` or `cache_dir`. Any number of
instances may share those empty roots; they share no mutable process state or
HTTP client.

## 6. Synthesis and audio

Before sending a request, the provider rejects empty text, NUL, text beyond the
host limit, invalid utterance options, or an unusable raw-PCM selection. It uses
a five-second connect timeout and the host's total synthesis deadline. It
rejects redirects, non-2xx responses, declared oversized bodies, and cumulative
output beyond the negotiated limit.

### 6.1 Complete WAV

The provider buffers the bounded entity body, validates a PCM16 RIFF/WAVE
container, and returns one complete frame with sample rate and channel metadata.
Paired `0xFFFFFFFF` streaming length sentinels are accepted and normalized to
exact sizes. Compressed WAV, inconsistent sizes, trailing data, and malformed
containers fail.

### 6.2 Incremental PCM

The body is raw interleaved signed PCM16LE. The provider emits
`synthesis.audio_begin` immediately before the first audio frame, preserves
sample alignment across arbitrary HTTP chunks, and emits frames no larger than
1 MiB through a bounded four-frame channel. Empty or partially aligned output
fails. The terminal result contains exact byte and frame counts.

### 6.3 Encoded formats

MP3, Ogg Opus, AAC, and FLAC entity bytes are relayed without decoding,
container parsing, or rewriting. Complete delivery emits one bounded frame.
Incremental delivery forwards nonempty response ranges promptly, splitting only
at UtterPipe's 1 MiB frame limit. UtterPipe frame boundaries have no codec
meaning. Empty output fails.

The downstream host performs the single codec/container validation, decoded
duration check, decoding, and playback pass. Encoded terminal metadata omits
sample rate and channels.

HTTP transfer framing and content encoding are not part of relayed audio. The
provider never writes response audio or error bodies to disk and never includes
the spoken text or an upstream error body in diagnostics.

## 7. Cancellation and lifecycle

Under protocol major 1, only one synthesis may be active; another request
receives `busy`. Major 2 allows several (§11). The protocol
reader remains responsive while HTTP work runs. Accepted cancellation stops all
further audio writes, returns the cancellation response, and then terminates the
original request with `cancelled`, following UtterPipe's stdout linearization
rule. Later synthesis may reuse the same process with a fresh connection.

Cancellation and shutdown have a one-second local grace period. Failure to stop
causes a nonzero provider exit so the host can replace it. Closing the local
request cannot prove that the remote service stopped inference or billing.

The process has no idle timeout and normally lives for its host session.
Independent processes are supported.

## 8. Error mapping

| Condition | UtterPipe code |
| --- | --- |
| Invalid fixed configuration | `invalid_provider_options` |
| Invalid per-call option | `invalid_utterance_options` |
| Invalid text | `invalid_text` |
| DNS, connect, TLS, transport, HTTP 408 | `network_error` |
| Total deadline | `timeout` |
| HTTP 401 or 403 | `authentication_failed` |
| HTTP 404 | `engine_unavailable` |
| HTTP 429 | `rate_limited` |
| Other non-2xx or invalid/empty audio | `synthesis_failed` |
| Output exceeds limit | `output_too_large` |
| Accepted cancellation | `cancelled` |

The provider never retries a synthesis, including connect failures, 429, 5xx,
truncated responses, or invalid audio. A synthesis may be billable and is not
known to be idempotent.

## 9. Credentials and diagnostics

The API key necessarily exists in the host configuration, the initialization
frame, and provider memory. It is sent only as a Bearer credential, omitted
when absent, redacted from `Debug`, and held in zeroizing owned storage. It is
never returned, logged, placed in process arguments, or persisted. The fixed
schema marks it `writeOnly` and provides no default or example.

The host must protect its configuration file. The protocol does not defend a
process from another process already running with sufficient operating-system
inspection privileges.

Top-level CLI/protocol failures produce one timestamp-free `error:` line on
stderr. Stdout contains only UtterPipe frames in protocol mode. Diagnostics
MUST NOT contain the credential, request JSON, spoken text, upstream error body,
or response audio.

## 10. Direct CLI, packaging, and license

The direct CLI contains only `info`, local `doctor`, and `protocol --stdio`.
It owns no configuration file and accepts no credential argument. `doctor
--network` explains the absence of a portable non-billable probe and still
sends no request.

The implementation is Rust 2024 with minimum Rust 1.88. Release archives
contain one native executable, documentation, license, checksum, and SBOM. They
bundle no runtime, engine, model, voice, credential, or provider configuration.

Provider license: Apache-2.0. The provider name describes an API shape and does
not claim endorsement by OpenAI.

## 11. Protocol major 2 (draft)

The provider also implements the draft
[UtterPipe v2](https://github.com/4piu/utterpipe/blob/main/docs/SPEC-V2.md). It
selects the first major in the host's `versions` that it implements, so a host
offering `[2, 1]` gets major 2 and one offering `[1]` gets the session described
above. The hello exchange stays in UTP1; everything after a major-2 hello result
uses UTP2.

- **Extensions:** none are implemented. Offers are answered with an empty
  `extensions` list; a `required` offer fails hello with
  `unsupported_extension`.
- **Slots:** hello advertises `max_slots` `{"synthesis":8,"management":1}`.
  Runtime initialization grants the smallest of the host's request and
  `max_concurrent_requests` (default 1): the provider cannot tell how many
  requests the server handles at once. Many self-hosted servers handle one at a
  time, and each request to a paid service is billed separately; a 429 still
  ends that request with `rate_limited`, never a retry. Management grants 1.
  Requesting another class is `invalid_message`.
- **Concurrency:** each synthesis is one HTTP/1.1 request, so one connection,
  on the shared client. A request beyond the grant gets `busy`; a request holds
  its slot until its terminal response, including while audio waits for credit.
- **Audio:** complete delivery opens its stream with `byte_length` once the
  whole response has been read and checked; WAV and raw PCM content carries
  `sample_rate_hz` and `channels`, other encodings do not. Incremental delivery
  opens the stream at the first response bytes. Audio goes out as credit
  allows; when the response ends after every byte was sent, the stream closes
  with an empty `END` frame. The result is `{"audio":{"stream":N}}`. The
  upstream response is read at its own pace, never paused for credit, so the
  synthesis deadline does not depend on the host: audio waiting for credit is
  held in memory, within the negotiated `max_audio_bytes` per request.
- **Cancellation and limits:** cancel drops the HTTP response and ends an open
  stream with `ABORT` before the cancel response; the request then ends with
  `cancelled`. A request that does not stop within the grace period is fatal,
  as in major 1. Shutdown cancels every active request before answering.

`utterpipe-conformance --major 2` checks this against a speech endpoint:
concurrent requests, `busy`, cancellation order, and shutdown, in both delivery
modes. After answering `session.shutdown`, the process exits without waiting
for the host to close stdin, in both majors.
