# Upstream

## Base

- Upstream: `storytold/filmcraft` **`8fda2f2`** (2026-10-25), playback/decode only, vendored in `libs/filmcraft`.
  The vendor's divergences (and the comparison that proves the base) live in `docs/upstream/fork-patches.md`.
- `craft-update` is a mirror of local-libs (repo `Styx-Studios/local-libs`, crate `crates/update`): never edit the copy
  here — bugfix/feature go into the source and `sync.ps1` replicates them to the apps.
- `craft-platform` and `craft-i18n` (`libs/craft-libs/crates/platform`, `crates/i18n`) are ours too since 2026-12-04, with the same rule: mirrors of `Styx-Studios/local-libs`, out of the upstream sync, changed only in the source (`sync.ps1 -Crate <crate> -Mode push`).
- Mentions of `storytold/*` are historical reference and license obligation; nothing is read from `<root>/storytold`
  in build, test or release.
