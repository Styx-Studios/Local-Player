# rustls-rustcrypto (the Local suite's fork)

A pure-Rust cryptography provider for `rustls`, built on the RustCrypto crates. The suite uses it for the
TLS of the self-updater (`craft-update`, `src/tls.rs`) and of the BYOK AI client (`local-ai`). Both only verify servers;
neither presents a client certificate.

- Upstream: `rustls-rustcrypto 0.0.2-alpha` from crates.io
  (<https://github.com/RustCrypto/rustls-rustcrypto>), MIT OR Apache-2.0 (the `LICENSE-*` files are here;
  the original README is `UPSTREAM-README.md`).
- What the fork changes, and why: [`PATCHES.md`](PATCHES.md).
- Where it lives: every app (and the app template) carries a copy in `libs/rustls-rustcrypto`, redirected
  with `[patch.crates-io]` in the app's root `Cargo.toml`. The canonical tree is `vendor/rustls-rustcrypto`
  in [`Styx-Studios/local-libs`](https://github.com/Styx-Studios/local-libs); the app's
  `scripts/check-mirror.sh` fails on a copy edited in place. Change it there and push it to the apps with
  `scripts/vendor.ps1 -Lib rustls-rustcrypto -Mode push`.
