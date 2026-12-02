# Changelog

All notable changes to this fork. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); the project uses
[Semantic Versioning](https://semver.org/).

## [0.2.0] - 2026-12-02

Target: AMD Radeon RX 6750 XT (12 GB), Ryzen 7 7800X3D, Mesa/RADV from
`setup.sh`, 2560x1440 with FSR 4 and frame generation.

### Added

- `VICTORY_CARD_KEPT_MB`: how much of the card stays free for the host
  (our textures, the swap chain, other programs); the title may page the
  rest. The 12 GiB default left a 12 GB card's title one gigabyte
  (`CARD_FOR_TITLE_AT_LEAST`); 6144 gives it about 6 GiB.
- `VICTORY_UM_CARD_MB`: the title's room on the card named directly; wins
  over `VICTORY_CARD_KEPT_MB` when both are set. From upstream PR #165.
- `VICTORY_PAGES=wc`: page only the pools the title maps write-combined,
  leave every other pool whole in system RAM. From PR #165.
- `VICTORY_PAGE_YIELD_PCT`: opt-in early yield of cold pages above a share
  of the card, with GTT headroom. From PR #165.
- `VICTORY_LATE_FENCE=1`: opt-in queue waits on fences the flights already
  sent will signal, without stalling the sender thread. From PR #212.
- `VICTORY_LIST_RESETS_MOST` (default 256): a host command list reset that
  often is let go instead of reused, and 8 while the PC's memory shared with
  the card is over 80 % of its budget, so allocators that once recorded a
  heavy frame do not keep 9 GB of it for good. From PR #3.
- `VICTORY_TITLE_ARGS`: arguments for the title itself (space-separated,
  passed after `--`). The title's executable recognises `-skipToIIS`, which
  `run.sh` can now pass; before this the front end dropped all title
  arguments at the launcher.
- `VICTORY_KEYS=<from>-<to>/<step>:<key>` repeats a 0.2 s press every
  `<step>` seconds across the span (`2-50/2:Enter`). The sample in the
  original `run.conf` used this form but the parser silently dropped it;
  the first start screen works with one press, later account/profile
  screens need the repeat.
- Frame-time statistics in the five-second `stats` log line: 1% and 0.1%
  lows, p99 frame time, worst frame time, sample count, and VRAM use, so
  changes can be compared from `local/run/*.log` without the overlay.
- The diagnosis `account` line counts rendered and generated frames
  separately and drains each counter once, so a present between two reads
  is no longer lost. From PR #198.

### Changed

- The CPU reads title memory on the card directly when it measures at least
  1000 MB/s (resizable BAR, this CPU/GPU pair), instead of waiting for the
  card's copies; `VICTORY_CARD_PULL=0`/`1` still forces either. PR #173.
- Texture eviction inside blocks bases its idle time on net occupancy
  (textures' share), not gross slab bytes, so blocks with free space no
  longer shed textures that were idle for two seconds. PR #164.
- A texture with no write watch is rechecked at the back-off intervals
  again instead of every frame, removing repeated 48 KiB reads of unchanged
  card memory (up to seconds of waiting per 30 s in still scenes). PR #163.
- Texture queue accounting scans the queue once and reports full-upload
  rechecks separately from memory waits; peak overdue frames survive log
  samples. PR #188.
- Submission preparation skips a texture refresh when earlier GPU copies
  already cover every part it would upload, so a discarded upload no longer
  reads, hashes and detiles the title's memory first. From PR #248.
- RADV no longer walks the unified-memory BO list on every submission when
  all its buffers belong to the same winsys (the common case); the owner is
  tracked under the existing list lock. A 4,096-entry fixture went from
  4,096 inspections to zero. From PR #233.
- The `VICTORY_KEYS` parser is a separate function with unit tests for a
  single press, a held range, the `from-to/step` repeat and malformed
  entries.
- `tools/bench-keys.sh`: unattended benchmark runner for the diagnostic
  build. It applies `VICTORY_KEYS` from `run.conf`, takes extra `VAR=value`
  overrides, writes `local/bench-<label>.log`, and stops its systemd scope
  at the timeout.

### Fixed

- A play session's RAM cap is no longer set below its 12 GiB working set
  while that much (less 2 GiB) is available. `KEEP_FREE=12288` on a machine
  with 16 GiB available left the title 4 GiB, it swapped 3.5 GiB, and the
  run ended in a standstill with radio only.
- `VICTORY_SKIP_BINK=1` skipped a 1920x1080, 900-frame non-looping movie
  that the safehouse TV draws, leaving its surface green (and the neutral
  texture grey elsewhere). The working copy now keeps
  `VICTORY_SKIP_BINK` unset and uses upstream's `VICTORY_SKIP_INTRO=1`:
  the intro is skipped, every in-world movie plays. A screenshot run after
  the change shows the TV playing instead of a green rectangle.
- The 12 GB working copy reserves display VRAM: `VICTORY_CARD_KEPT_MB=9216`
  leaves the title about 3 GiB, and
  `VICTORY_TEXTURE_ROOM_CAP_PERCENT=86` / `..._PERCENT=82` stop host textures
  before the card is full. At the old 92 % the kernel logged `amdgpu ...
  pin failed` / `Failed to pin framebuffer: -ENOMEM` with 11.6 GB of
  12.9 GB in use while the picture stood still and the radio kept playing.
- The unset title room no longer falls to 1 GiB on a 12 GB card: the default
  now keeps 12 GiB for the host or 30 % of the card for the title, whichever
  is more (3.7 GiB on 12 GB, 4.8 GiB on 16 GB, 12 GiB on 24 GB). Explicit
  `VICTORY_CARD_KEPT_MB`/`VICTORY_UM_CARD_MB` still win.

- `VICTORY_CARD_KEPT_MB` (previously in `run.conf` but unimplemented) no
  longer silently falls back to the 12 GiB default.
- The unified-memory log names the room, the card's reachable size, the
  default and which switch decided it.
- `VICTORY_KEYS` and `VICTORY_PAD_FOCUS` are documented (README, and the
  pad-focus comment that claimed the opposite default). The sample
  `VICTORY_KEYS=2-50/2:Enter` is now a repeat every two seconds instead of
  silently parsing to no press; the documented forms are `20:Enter` (one
  press), `20:Enter,40:Down`, `20-22:Enter` (held), or
  `2-50/2:Enter` (repeated).

### Upstream

- Merged `origin/main` through `8585cd4` (2026-12-02, PR #235) into
  `local/rx6750xt-memory`; the local branch's earlier cherry-picks of
  PRs #163, #164, #198 and #212 are now the upstream versions.
- Accepted: #230 `VICTORY_SKIP_INTRO=1` (skip only the intro movie, straight
  to the menu), #211/#236 the opt-in RAGE 9 shadow/volumetric/foliage/world
  LOD switches, #226 the 16 GiB-host `KEEP_FREE` default and GTT warning,
  #229 the "copies must be twice the processor's read speed" rule, #180 the
  menu entries for pillarbox and LOD/cull, #237 menu on by default, #176
  Proton controller/mouse capture, and the build/setup fixes.
- `pull.rs` is upstream's version: it supersedes the local PR #173
  adaptation with the worth-it check. `run.sh` combines upstream's
  host-sized `KEEP_FREE` default and GTT warning with the local play-session
  floor. `run.conf.default` and `README.md` carry both the upstream engine
  switches and the local VRAM/texture/title switches.
- Local-only work kept: `VICTORY_CARD_KEPT_MB`, the 86/82 texture room,
  frame-time lows, `VICTORY_LIST_RESETS_MOST` (PR #3), `VICTORY_TITLE_ARGS`,
  repeat `VICTORY_KEYS`, and the `run.conf.default` policy allowlist entry.

### Tests

- `cargo test --release --target x86_64-pc-windows-msvc` under Wine:
  `victory-core`, `victory-formats` and `victory-loader` 65/65; the new
  `title_room` and `frame_lows` tests pass. Five descriptor tests in
  `victory-gpu` (one more than the four recorded before this change:
  `a_structured_view_made_raw_passes_the_host_check`,
  `raw_twins_show_the_views_bytes`,
  `slots_held_for_lack_of_room_come_back_when_there_is_room`,
  `views_off_their_elements_are_told`,
  `views_are_made_beside_the_heap_and_copied_in`) were already failing on
  the unmodified checkout (stale assertions around `RAW_ALIGN` and
  indefinite texture holds) and are recorded here rather than changed
  without a decision on the host's raw-view alignment rule.
- Game measurements: four-minute diagnostic runs at 2560x1440, FSR 4
  performance and frame generation on, started by `-skipToIIS` plus
  `VICTORY_KEYS=20:Enter`, same safehouse spawn. The title's page pool
  stayed at 2.9 GiB of its 3.0 GiB room; no `pin failed` appeared.
  - 82/78 room: 1 %-low 12.34 FPS, 0.1 %-low 9.35 FPS, worst 129 ms,
    VRAM 9.26 GB; neutral texture in 1.15 frames per slot on average.
  - 86/82 room: 1 %-low 12.76 FPS, 0.1 %-low 5.3 FPS, worst 337 ms,
    VRAM 9.38 GB; neutral texture in 0.75 frames per slot. Chosen: the
    fewer grey placeholder frames matched the reported rectangular grey
    shots, and ~2 GB stayed free.
  - 84/80 room: 10.8 FPS 1 %-low, 353 ms worst, 1.75 neutral frames: no
    improvement over 86/82.
  - Frame generation off (82/78): 10.6 FPS 1 %-low, 507 ms worst, 2.01
    neutral frames; rejected, the interpolated frames also hide short
    texture catches.
  - The neutral stand-in is a 1x1 grey texture for a slot whose texture is
    still uploading. Brief grey patches during streaming remain possible;
    this is a visual trade-off of the VRAM reserve, not a crash.
  - A second identical 82/78 run had a 2.4 s worst frame, so frame-time
    spikes of that size are scene/streaming variance rather than a stable
    difference between the room caps. Longer runs at one save are needed
    before changing the code path that keeps an old view instead of the
    neutral one.
- Builds: release and diagnostic (`PROFILE=diag`) both succeed after the
  changes; `run.sh` passes `-skipToIIS` to the title and the diagnostic build
  accepted `VICTORY_KEYS=20:Enter` in the log.
- Post-merge start test: `VICTORY_SKIP_INTRO=1` logged `mode=Intro` and the
  diagnostic build accepted `VICTORY_KEYS=20:Enter`; the safehouse TV played
  a 1920x1080 movie instead of the green rectangle left by the older
  `VICTORY_SKIP_BINK=1` run.
- `victory-hle` under Wine after the merge: 153 passed, 1 ignored, 5 failed
  for host reasons: three keyboard/mouse tests take the native-pointer path
  when a Wine desktop mouse exists (zero stand-in pad), `ws2_32.dll` lacks
  `WSAConnectByList`, and the temp folder is not NTFS (1024-link limit).
  None of the five touches the changed code; the Bink intro test and the
  key-script build pass.
- PR #248 short run (three minutes, safehouse): 1 %-low 9.5 FPS, 0.1 %-low
  3.0 FPS, VRAM 9.18 GB, no `pin failed`; neutral texture 1.11 frames per
  slot. No regression against the pre-PR runs, but the one-time ~2.4 s world
  entry spike remained.
- `key_script_parses_presses_and_repeats` passes in the diagnostic test
  build: `20:Enter`, `30-32:Down`, `2-8/2:x` produce the expected six
  presses; empty and malformed entries produce none.
- Six 4-minute automated runs, same safehouse start, last ten `frame times`
  lines (1 %-low / 0.1 %-low / p99 / worst / VRAM):

  | run | 1 % | 0.1 % | p99 | worst | VRAM |
  |---|---:|---:|---:|---:|---:|
  | base | 10.70 | 5.16 | 93.5 ms | 341 ms | 9364 MB |
  | base again | 9.84 | 3.49 | 101.7 ms | 435 ms | 9577 MB |
  | `VICTORY_POOL_MOVE=1` | 11.16 | 4.66 | 89.6 ms | 376 ms | 9504 MB |
  | pages 300 ms / 64 MiB | 11.36 | 4.61 | 88.1 ms | 337 ms | 9508 MB |
  | `VICTORY_LATE_FENCE=1` | 10.90 | 4.54 | 91.8 ms | 317 ms | 9503 MB |
  | all three together | 10.91 | 4.12 | 91.7 ms | 378 ms | 9376 MB |

  The repeated baseline moved by −8 % (1 %), −32 % (0.1 %), +9 % (p99) and
  +27 % (worst), so no variant is distinguishable from run-to-run drift;
  the working copy keeps the stable defaults rather than adopting a
  speculative switch. The 2.4 s world-entry spike was present in every run
  and is a one-time load, not steady state.
- Moving benchmark (same scripted walk/turn sequence, last ten lines):

  | texture room | 1 % | 0.1 % | p99 | worst | VRAM | neutral |
  |---|---:|---:|---:|---:|---:|---:|
  | 86/82 | 10.76 | 4.93 | 92.9 ms | 347 ms | 9045 MB | 0.78 frames |
  | 82/78 | 10.87 | 3.40 | 92.0 ms | 473 ms | 9108 MB | 1.26 frames |

  The 86/82 room stays: slightly more VRAM, clearly fewer neutral-texture
  frames and a lower worst frame. The 82/78 run was repeated once after the
  first ended early (window closed before the world).
- Title room 3.5 GiB (`VICTORY_CARD_KEPT_MB=8704`) against 3.0 GiB, same
  moving sequence: 10.28 FPS 1 %-low, 5.09 0.1 %-low, 97.3 ms p99, 341 ms
  worst, 9183 MB VRAM, 0.87 neutral frames — against 10.76/4.93/92.9/347/
  9045 MB/0.78 for 3.0 GiB. More title room did not help; the 9216 setting
  stays.
- A character face went black for a few seconds in the moving run. The log
  shows the source of 731 (86/82) and 932 (82/78) texture uploads read as
  all zeros, with 0.78/1.26 neutral frames per slot; no pin failure. This
  is a first-upload/zero-memory streaming artifact, not VRAM exhaustion;
  changing the title room did not remove it. The next code step is to defer
  an all-zero first upload or keep the previous view instead of showing the
  black/neutral stand-in, but that needs a careful texture-state test.
- The same moving sequence with the two remaining runtime switches:
  `VICTORY_POOL_MOVE=1` gave 10.79 FPS 1 %-low, 3.36 0.1 %-low, 92.7 ms
  p99, 376 ms worst and 9495 MB VRAM; `VICTORY_LATE_FENCE=1` gave
  10.85/4.39/92.2 ms/1382 ms/9161 MB. Against 10.76/4.93/92.9/347/9045,
  neither is a reliable win; both stay off.

