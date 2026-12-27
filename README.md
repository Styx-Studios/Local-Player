<p align="center">
  <img src="assets/app-icon/hicolor/128x128/apps/local-player-rs.png" width="96" height="96" alt="Local Player icon">
</p>

<h1 align="center">Local Player</h1>

<p align="center">
  A video and audio player for Windows and Linux whose file readers and decoders are written in Rust.<br>
  <a href="https://github.com/Styx-Studios/Local-Player/releases/latest">Download</a> ·
  <a href="ROADMAP.md">Roadmap and status</a> ·
  <a href="#where-it-comes-from">Where it comes from</a> ·
  <a href="#how-it-is-made">How it is made</a>
</p>

<!-- README-SHOT: a film playing with subtitles, controls visible; dark and light -->
<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/readme/main-dark.png">
    <img src="docs/images/readme/main-light.png" width="820" alt="Local Player playing a video with subtitles">
  </picture>
</p>

## What is different about it

Most players, including mpv and VLC, decode through FFmpeg or GStreamer, which are large C libraries.
Local Player reads the containers and decodes the video and audio with Rust code: the clean-room
decoders of [FilmCraft](https://github.com/storytold/filmcraft), plus
[symphonia](https://github.com/pdeljanov/Symphonia) for part of the audio formats. When the system offers hardware
decoding (Media Foundation/DXVA on Windows, VA-API/NVDEC on Linux), it is used first, and the Rust
decoder takes over when it is not available.

What that buys: no C code reads the file you open, and one toolchain builds the whole player. What
it costs: fewer formats than FFmpeg, and software decoding that is slower than FFmpeg's hand-tuned
assembly, so very large files (4K HEVC, for example) depend on hardware decoding. When the computer cannot keep up,
the picture skips and the sound goes on.

## What it plays

- **Video containers:** MP4, M4V, MOV, MKV, WebM, MPEG transport stream (`.ts`), MPEG program stream
  and MPEG video with no container (`.mpg`, `.mpeg`). What is inside decides how a file is read, whatever its
  extension says.
- **Video codecs:** H.264 (progressive), HEVC (Main and Main 10), AV1, VP8, VP9, MPEG-2.
- **HDR:** HEVC Main 10 with PQ or HLG, kept at 10 or 12 bits all the way to the GPU and tone-mapped
  to SDR with ITU-R BT.2390 (the peak comes from the file's MaxCLL or mastering metadata).
- **Audio files:** MP3, FLAC, Opus, Vorbis, WAV, AIFF, AAC, M4A (AAC, ALAC).
- **Audio inside video:** AAC, MP3, Opus, AC-3, E-AC-3, FLAC, Vorbis, PCM.
- **Surround sound** is mixed down to two speakers: the centre and the surrounds go in 3 dB under the fronts, the
  LFE stays out (ITU-R BS.775), and the whole is lowered so that it never clips.
- **Subtitles:** external `.srt`, `.vtt`, `.ass` and `.ssa`, and text tracks inside MKV and MP4; see
  [Subtitles and audio tracks](#subtitles-and-audio-tracks).
- **Several audio tracks** (dual audio in MKV and MP4): switch while it plays.
- **Playlist** kept between sessions; open files or a whole folder, or drop them on the window.

Local Player says so, and goes on to the next file, when it does not play a format: AVI, WMV and 3GP files, MPEG-4 Part 2
(DivX, Xvid), VC-1, interlaced H.264 (camcorders, broadcasts), and bare `.ac3`, `.dts` and `.thd` files. A film whose sound
is DTS or TrueHD plays its picture with no sound, or with another audio track when it has one.

What is missing or partial (bitmap subtitles such as PGS, gapless playback, variable frame rate, the
BT.2020 color gamut, advanced ASS effects, more formats) is tracked in the
[roadmap](ROADMAP.md). It plays local files only: no network streams, discs or online services.

## Subtitles and audio tracks

**Subtitle next to the video.** Put the subtitle file in the video's folder with the same name: `Film.mkv`
picks up `Film.srt` by itself. A language tag between the name and the extension works too (`Film.por.srt`,
`Film.pt-BR.srt`, `Film.en.forced.ass`). With several, the order is: the file with no tag, then the one in the
app's language, then any other; within the same language a `forced` (signs only) file comes after a full one
(so `Film.pt-BR.forced.srt` still wins over `Film.en.srt` in a Portuguese app); `.srt` before `.vtt`
before `.ass`/`.ssa`. A file next to the video wins over the tracks inside it.

**Choosing a subtitle by hand.** Drop a subtitle file on the window while the video plays, or use
*Load subtitle file…* in the command palette (`Ctrl+K`). It replaces the subtitle showing, for this video;
the choice is not remembered for the next time.

**Subtitles inside the file.** Text tracks of MKV (SRT, WebVTT, ASS/SSA) and MP4 (`tx3g`/`mov_text`) are read
when there is no file next to the video. The track in the app's language plays first; `C` goes to the next one,
and from a file chosen by hand to the first.
`S` turns subtitles off and on, `Z`/`X` move them 0.5 s earlier or later.

**What of ASS is honoured.** The text, line breaks (`\N`), the script's styles (font size, bold, italic,
colours, outline, alignment, margins) and the `\an`, `\b`, `\i`, `\fs`, `\c` and `\r` overrides. Not honoured:
`\pos`/`\move` positioning, fades, karaoke, animation (`\t`), rotation and scaling, drawings, embedded fonts and
collision between lines; those tags are removed, never printed. In SRT and WebVTT, tags such as `<i>`, `<b>`
and `<font>` (and `{\an8}` left by converters) are removed: the text shows in one plain style.

**Not supported:** image subtitles (PGS from Blu-ray, VobSub from DVD) and WebVTT inside MP4 (`wvtt`); they are
listed by `--probe` and skipped.

**Audio tracks.** When a file has more than one audio track, a button with the playing track's language
(`JPN`, `POR`, or `1/2` when the file does not say) appears next to the subtitle button; it, the `A` key and
*Next audio track* in the palette switch to the next track without stopping. The track's language, title and
codec show in the status line and in the button's tooltip. The language you pick is remembered: the next file
starts on a track in that language when it has one; otherwise on the track the file marks as default, else
the first.

## Download

Windows: `.msi` installer or portable `.zip`. It needs Windows 10 version 1709 or later, 64-bit. Without a graphics
card that DirectX 12 or OpenGL 3.3 can use, the window and the video are drawn by the CPU, which is slow for large
videos; when nothing can draw the window, a message says what was tried and where the details are (`graphics.log`, in
the settings folder `%APPDATA%\local-player-rs`).
Linux (x86_64): `.AppImage` or `.tar.gz`. All in [Releases](https://github.com/Styx-Studios/Local-Player/releases/latest). macOS is not published.

Each release has a `SHA256SUMS.txt` with the SHA-256 of every file. To check a download, compare
its hash with the file's line there (`sha256sum <file>` on Linux, `Get-FileHash <file>` in
PowerShell). The in-app updater makes the same check and refuses a file that doesn't match.

## Network and privacy

- The player never sends anything about what you watch.
- On start it asks GitHub if a newer version exists, and downloads it only if you accept. Installing one closes the
  player, so it is refused while a file dialog is open, a folder is being added or an agent waits for a reply; a video
  that is playing does not hold it, since its position is saved.
  "Check for updates at startup" in Settings turns that check off; the manual check stays.
- No account, analytics or crash reporting. The diagnostic logs below stay in your user folder.

Security notes, all checkable in this repository:

- The container readers and the video decoders (H.264, HEVC, AV1, VP8, VP9) contain no `unsafe`
  code. In the player itself, `unsafe` appears only in calls to the Windows API (console, thread
  priority, opening a link) and in one line at start, which takes the control channel's token
  variable out of the app's own environment before any of its threads exists; the hardware decoding
  layer uses it to talk to the OS video APIs.
- The control channel for scripts and agents (`--control PORT`, off unless asked for) listens on
  loopback only and runs nothing for a connection that does not first send its token. When the app
  generated its token (no `--control-token`, no `LOCALPLAYER_CONTROL_TOKEN`),
  `local-player-rs mcp --connect PORT` reads it from the file the app wrote for that port, so the same
  user on the same machine passes nothing by hand ([AGENTS.md](AGENTS.md)).
- TLS for the update check is pure Rust (rustls with RustCrypto); no `ring`, `aws-lc` or OpenSSL.
- Releases are built by GitHub Actions from a tagged commit with locked dependencies, checked by
  `cargo-deny`.

## Where it comes from

Local Player is our own app, not a fork of another player. The decoding side is vendored from
[FilmCraft](https://github.com/storytold/filmcraft), an open-source video editor by
[ArtCraft](https://getartcraft.com) (MIT or Apache-2.0), at commit `8fda2f2`: only the parts a player
needs (containers, decoders, hardware decoding), without the editor, effects or encoders. The
decoders are their work.

We keep the vendored copy close to upstream and record every change we make to it in
[docs/upstream/fork-patches.md](docs/upstream/fork-patches.md). Fixes to the decoders that apply
upstream should go to FilmCraft as issues or pull requests rather than live only here.

What is ours: the playback engine (audio as the master clock, frame queue, seeking), the GPU
presentation (YUV to RGB in a WGSL shader, the 10-bit path and the HDR tone mapping), the subtitle
parsers and renderer, the playlist, the diagnostics, and the shell shared by all Local apps.

## How the app is built

```
UI (egui)
 └─ engine thread: read container → decode (FilmCraft codecs, or hardware) → frame queue
      ├─ video: YUV → wgpu texture → shader to RGB, tone mapping for HDR
      ├─ subtitles: the cue active at the master clock, drawn over the video
      └─ audio: cpal output fed from a ring buffer; audio is the master clock
```

## Diagnostics

Every run writes a session log (the last 10 are kept) to `%APPDATA%\local-player-rs\logs\` on Windows
or `~/.local/share/local-player-rs/logs/` on Linux: one line per file played and one per anomaly
(stalls, dropped frames, slow uploads, high memory, a position that could not be saved). Press `D` for a live overlay with decode and
display rates, drops, delay and memory. From the command line:

```sh
local-player-rs --probe film.mkv                 # container, codecs, size, frame rate, bitrate
local-player-rs --bench film.mkv --seconds 120   # decode speed without audio, GPU or UI
local-player-rs -- -film.mkv                     # after -- everything is a file, whatever its name
```

An option it does not know is an error (exit code 2), and no window opens.

Optional environment variables (the defaults are the recommended values):

| Variable | Effect |
|---|---|
| `LOCALPLAYER_STATS` | `<file.csv>` (or `1` for a file in the temp folder): one row per second; the most useful thing to attach when reporting a stutter |
| `LOCALPLAYER_DECODE_THREADS` | maximum decoder threads (default `0` = all cores) |
| `LOCALPLAYER_FRAME_CACHE_MB` | cap on the decoded-frame cache (default 128) |
| `LOCALPLAYER_HDR_PEAK` | peak brightness in nits when the file does not say (default 1000) |
| `LOCALPLAYER_HDR_TONEMAP` | `bt2390` (default) or `hable` |

On Windows the release `.exe` is a GUI program, so PowerShell does not wait for `--probe` or `--bench`
to finish; use `cmd /c "local-player-rs --bench film.mkv"` in scripts.

## Keyboard shortcuts

| Key | Action |
|---|---|
| `Space` | play / pause |
| `←` / `→` | back / forward 5 s; held, `→` stops 5 s short of the end, and does not repeat in a file that does not say its length |
| `F`, `Esc` | full screen / leave full screen |
| `R` / `Shift+R` | rotate 90° clockwise / counterclockwise |
| `M` | mute |
| `A` | next audio track (files with more than one) |
| `S` / `C` | subtitles on/off / next embedded subtitle track |
| `Z` / `X` | subtitle delay −0.5 s / +0.5 s |
| `D` | statistics overlay |

### Keyboard only and screen readers

`Tab` and `Shift+Tab` walk every control of each screen and dialog, and `Space` or `Enter` activates the focused
one; a test walks them on every change, so a control that Tab cannot reach fails the build. Controls announce a
name and a role to screen readers through AccessKit (UI Automation on Windows, AT-SPI on Linux). We have not yet
run the app end to end with NVDA, Narrator or Orca: if something reads wrong or cannot be reached, please open an
issue.

## Build from source

```sh
git clone https://github.com/Styx-Studios/Local-Player
cd Local-Player
cargo build --release
```

## How it is made

Local Player follows the same rules as every Local app: local files and no account, Rust only
(including the UI and the cryptography), one self-contained repository per app, governed
dependencies, releases built from a tag, and MCP so agents can use the app. Most of the code
is written by AI coding agents from written plans, reviewed by the
maintainer and held to the same checks and CI. The reasons for each decision:
[How we make the Local apps](https://github.com/Styx-Studios/.github/blob/main/profile/README.md#how-we-make-the-local-apps).

## License and credits

MIT or Apache-2.0, at your option ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)).
The vendored FilmCraft crates keep their authors' licenses and notices in `libs/filmcraft`.
Other Local apps: [the full list](https://github.com/Styx-Studios).
