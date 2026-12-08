# Local suite patches on rustls-rustcrypto 0.0.2-alpha

Base: `rustls-rustcrypto 0.0.2-alpha` as published on crates.io
(<https://github.com/RustCrypto/rustls-rustcrypto>, MIT OR Apache-2.0). The crate keeps the version
`0.0.2-alpha` so the `[patch.crates-io]` of every app matches the requirement of `craft-update` and
`local-ai` (`rustls-rustcrypto = "0.0.2-alpha"`). Every changed spot in the code carries a `fork R<n>`
comment naming its row here. Nothing else of the upstream was touched.

Drop a patch when an upstream release in use contains it. Upstream `0.1.0-pre.0` (2026-11-09) already
moved the whole crate to the next RustCrypto generation (`rsa` 0.10, `digest`/`sha2` 0.11, `p256`/`p384`
0.14, `ed25519-dalek` 3, edition 2024, MSRV 1.87) and no longer depends on `rustls-webpki`, so a rebase
on it would retire R1 and R3; it is a pre-release, and the suite has not moved to it.

| # | Since | Files | Change | Why |
|---|---|---|---|---|
| R1 | 2026-11-08 (the pure-TLS updater, first in Local Player) | `Cargo.toml`, `src/verify/{rsa,ecdsa,eddsa}.rs` | the `rustls-webpki 0.102` dependency and its `webpki/*` feature entries are gone; `use webpki::alg_id` becomes `use pki_types::alg_id`, with `rustls-pki-types` raised to `1.14`, the first release that has `alg_id` | upstream 0.0.2-alpha needed webpki 0.102 only for these DER constants, and it brought five webpki 0.102 advisories into every app's `cargo deny`. The constants have the same bytes in both crates, so no verification changes |
| R2 | 2026-11-08 | `Cargo.toml` | an empty `[workspace]` table | the app's `libs/` is in its workspace's `exclude`; without it cargo would try to fit the crate into the app's workspace |
| R3 | 2026-12-08 | `Cargo.toml`, `src/verify/rsa.rs`, `src/sign/rsa.rs`, `tests/rsa_verify.rs`, `rust-version` | `rsa` 0.9 → 0.10 (see below) | RUSTSEC-2023-0071 (Marvin attack): no fix in the `rsa` 0.9 line; 0.10 moved to `crypto-bigint` with constant-time arithmetic |

## R3 in detail

`rsa` 0.10 belongs to the next RustCrypto generation (`digest`/`sha2` 0.11, `signature` 3, `pkcs1` 0.8,
`pkcs8` 0.11, `rand_core` 0.10, `crypto-bigint` 0.7). Only the two RSA files move to it; the rest of the
crate (ECDSA, Ed25519, X25519, AEAD, HMAC, HKDF) stays on the generation it was written for (`sha2` 0.10,
`signature` 2, `pkcs8` 0.10, `rand_core` 0.6), so both generations are in the build.

- The RSA files take the new generation through `rsa`'s own re-exports (`rsa::sha2`, `rsa::signature`,
  `rsa::pkcs1`, `rsa::pkcs8`) instead of new dependencies, so a name like `Sha256` in them can only be the
  one `rsa` was built with.
- `rsa` features: `encoding` (PKCS#1/PKCS#8 decoding), `pkcs1v15` (the PKCS#1 v1.5 module is
  feature-gated in 0.10) and `getrandom` (the operating-system RNG for PSS salts and for blinding when
  signing; without it `rsa` 0.10 has no RNG-less PSS signer and signs PKCS#1 v1.5 without blinding). The
  old `sha2` feature is gone: `sha2` is always there in 0.10.
- Verification: `RsaPublicKey` → `PublicKey`; otherwise the same calls. PSS keeps the salt length equal
  to the digest length (`pss::VerifyingKey::new`, as in 0.9 and as TLS 1.3 requires).
- Signing (client certificates; no app of the suite presents one, but the provider's `key_provider`
  exposes it): `RsaPrivateKey` → `PrivateKey`; the signer is a new private `RsaSigner` in
  `src/sign/rsa.rs`, over `rsa`'s `signature::Signer` (`signature` 3, operating-system RNG inside `rsa`),
  instead of the crate's `GenericRandomizedSigner`, which is bound to `signature` 2 and to `rand_core`
  0.6's `OsRng`, neither of which `rsa` 0.10 accepts. ECDSA and Ed25519 keep the generic signers.
- The schemes offered are unchanged: PKCS#1 v1.5 and PSS with SHA-256, SHA-384 and SHA-512, for both
  verification and signing.
- `rust-version` 1.75 → 1.87 (the MSRV of `rsa` 0.10).
- Tests: `tests/rsa_verify.rs`: known-answer signatures made by OpenSSL for every scheme (see the
  file's header), rejection of a tampered signature, a tampered message, another scheme, another key and
  a PSS salt of the wrong length, and an RSA key signing every scheme. The same tests pass on the `rsa`
  0.9 tree, so the behaviour did not change; they fail if the verifier is stubbed either way.
