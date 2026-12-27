# ROADMAP - Local Player

What has been delivered lives in the release notes; here stay the open items, the debt and the
decisions that govern the app.

## Open phases

- **7b. macOS hwdec** — VideoToolbox is missing; Linux (VA-API/NVDEC) and Windows
  (Media Foundation/DXVA) are already in the fork's `crates/hwdec` (`hwdec/src/lib.rs`).
- **8. Remaining maturation** — VFR and extracting the engine as a crate.

## Known open items

- **Formats that are not offered** — a format enters `MEDIA_EXTS`, the installers and the README together, with a real file
  that plays. What each missing one takes:
  - Bare `.ac3` and `.eac3`: small. The decoder is there, a reader of frames with no container is not.
  - AVI: the container is read, with H.264 and Motion JPEG inside, but most real files are MPEG-4 Part 2.
  - `.m2ts` and `.mts`: read as `.ts` is, but cameras and discs often carry interlaced H.264.
  - Interlaced H.264 (fields and MBAFF): large, in the vendored decoder. The hardware decoders could do it sooner.
  - MPEG-4 Part 2 (DivX, Xvid): large, a new decoder. DTS: large, a new decoder; TrueHD, another.
  - WMV: very large, a container (ASF), a family of video decoders (WMV, VC-1) and one of sound (WMA).
  - 3GP of old phones (H.263 with AMR), IMA ADPCM in AIFC and AVI: two small decoders and a medium one, for few files.
- **MPEG files are read to the end before they play** — `.ts` and `.mpg` have no index, so a large one takes as long to open
  as the disk takes to read it; the window says that it is opening. MPEG-1/2 video with no container is also kept in
  memory, and over 512 MB it is refused.
- **Covered window** — minimized, the player decodes no video; behind another window it still does, as winit does not
  report it on Windows.
- **Slow decoding** — when the decoder cannot keep up, pictures are skipped and the sound goes on. In a film with no
  pictures that can be left out (no B-frames: phones, screen recorders) the picture lags, still moving, and goes to a
  keyframe once there is one more than 80 pictures ahead that the sound has reached. With no such keyframe, and in AVI and
  MXF, whose readers do not say where theirs are, the delay grows for as long as the decoder is slow.
- **Bits of a film before its first picture** — the vendored Matroska, AVI and MPEG readers leave `pixel_format` empty. The
  player learns of 10 bits from the first decoded picture, and `--probe` decodes one to say it.
- **4K HEVC hwdec** — MF/DXVA covers Main/Main 10 and VP9/AV1; real 4K HEVC on
  hardware is still to be validated (SW may not hold up alone, and the GPU→CPU readback grows
  with the resolution).
- **BT.2020→709 gamut** — the HDR→SDR tonemap (BT.2390, 10 bits up to the GPU) is done;
  the gamut conversion is still pending.
- **VFR** — the pipeline assumes the nominal rate the container declares.
- **ASS** — basic (styles/colors/\an/outline); `\pos`/`\move`/`\fad`/karaoke/`\t`/drawings
  ignored (warnings on stderr); no line collision and no automatic wrapping.
- **Surround output and unnamed layouts** — sound is always sent to two channels. A few streams do not say which
  speaker is which where the player reads them: AAC with 8 channels (configurations 7 and 12 look alike), AC-3 with 4,
  PCM with 3, 4, 5 or 7. Of these only the first two channels play (`src/engine/channels.rs`). The vendored AC-3 and AAC
  decoders know the layout, and do not expose it.
- **Audio device hot-swap** — changing the output requires reopening the track/app.
- **Gapless** — the playlist's auto-advance works, but without gapless outside MP3.
- **Embedded subtitles** — text is supported (SRT/VTT/ASS from MKV and tx3g from MP4). Bitmap
  tracks (PGS/VobSub) are listed by `--probe` and ignored by the player; `wvtt` in MP4 (samples
  in boxes) is not interpreted yet.
- **Subtitle choice** — a subtitle loaded by hand is not remembered, and with a file next to the video
  the embedded tracks are not read, so `C` does not offer them. SRT/WebVTT inline style (`<i>`, `<b>`, `<font color>`) is removed, not drawn.
- **1:1 window and dynamic chrome** — the resize measures the chrome on opening and recomputes in
  up to 3 passes (the initial window is narrow and the bars wrap, the chrome changes after the
  resize). If the chrome changes LATER (the subtitle status line, a new item in the list), the
  video keeps a border of a few px until the next track — chasing the chrome per frame would make
  the window "breathe" on its own, so no.
- **Update TLS** — pure provider (the suite's fork of `rustls-rustcrypto`, mirrored from the local-libs
  `vendor/rustls-rustcrypto` and guarded by `check-mirror.sh`) as the only path, with no fallback;
  `ring`/`aws-lc-sys` out of the graph. The fork is on `rsa` 0.10, which closed `RUSTSEC-2023-0071`. One
  advisory stays ignored in `deny.toml`, with the reason there: `RUSTSEC-2026-0387` in `crypto-bigint 0.5`,
  which the fork's ECDSA curves (`p256`/`p384` 0.13) still pull in. It goes away when the fork moves those
  to the next RustCrypto generation.
- **Two windows, one playlist** — positions, volume and settings of two open windows merge; the list of files does
  not: of two windows that change it, the last one's stays.
- **Files with names that are not valid text** — the window opens and says it left them out; the playlist keeps names
  as text.
- **Video on OpenGL** — the window opens on OpenGL when DirectX 12 has no usable graphics card. The video on the CPU
  (WARP) is compared with the reference arithmetic by a test; on a real OpenGL driver it is not verified yet.
- **Control channel token file** — the token the app generates for `--control` is written to a file it
  removes when it closes; when the app is killed or crashes, the file stays until the next run on the same
  port replaces it. A token that cannot be set up stops `--control` with a message on stderr, which the
  Windows build (a GUI program) does not show.

## Technical debt

- A/V sync and GOP-aware seek are the hard work; the codecs themselves are not.
- 4K HEVC SW perf may require hwdec sooner than expected.

## Decisions

- **No mpv fallback** (João, 2026-11-07): the path is pure Rust; there is no escape
  valve to mpv.
- **No new PRs to filmcraft** (João, 2026-11-09): PRs #4494 and #4534 were
  closed without merging; the patches stay recorded in `docs/upstream/`.
