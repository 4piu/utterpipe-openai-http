# Third-party notices

This provider is licensed under Apache-2.0. The exact Rust dependency
inventory, copyright notices, and license texts for all release targets are in
[`THIRD_PARTY_LICENSES.html`](THIRD_PARTY_LICENSES.html). In particular, that
report preserves the ISC/Apache/MIT/BSD notices incorporated by AWS-LC. The
provider reads each platform's native certificate store, so the current
runtime graph does not distribute the separately licensed `webpki-roots` data.
`Cargo.lock` and each release SBOM record the corresponding versions and
checksums.

The executable contains no OpenAI or third-party service code, model, or voice.
“OpenAI-compatible” describes the HTTP API shape only.

Regenerate and compare the report with cargo-about 0.9.1:

```sh
cargo about generate --locked --offline --fail --all-features \
  about.hbs --output-file THIRD_PARTY_LICENSES.generated.html
tr -d '\r' < THIRD_PARTY_LICENSES.generated.html > THIRD_PARTY_LICENSES.normalized.html
cmp THIRD_PARTY_LICENSES.html THIRD_PARTY_LICENSES.normalized.html
```
