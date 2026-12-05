#!/bin/bash
# bench_results.txt for a benchmark run: the answers to PortWatch's report
# form that can be known here, and where to find the others.
# usage: bench-results.sh FOLDER rt|nort|custom EXIT_CODE ROOT
# (custom: the user's own settings, read from the environment the run had)
dir=$1 rt=$2 code=$3 root=$4
declare -A s
if [ -f "$dir/bench_stats.txt" ]; then
  while IFS='=' read -r k v; do [[ $k =~ ^[a-z0-9_]+$ ]] && s[$k]=$v; done < "$dir/bench_stats.txt"
fi
get() { echo "${s[$1]:-not measured}"; }
if [ -f "$dir/bench_stats.txt" ]; then
  crashes="none in this run"
  played="${VICTORY_BENCH_MINUTES:-5} min"
else
  played="the run did not finish: fill in how long you played"
  if (( code != 0 )); then crashes="yes, the game crashed or was killed (exit code $code); see local/run/last.log"
  else crashes="none seen (the game was closed before the time was up)"; fi
fi
off=$(sed -n 's/^VICTORY_FSR_4K=//p' "$root/local/attention" 2>/dev/null)
output=${VICTORY_OUTPUT:-}
if [ "$rt" != custom ]; then
  fsr="FSR (FSR 4), on Quality"
  [ -z "$off" ] || fsr="INVALID RUN: FSR 4 was turned off ($off)"
  render="2560x1440 upscaled to a 3840x2160 output"
  rays=$([ "$rt" = rt ] && echo On || echo Off)
  framegen="none
              you: also check nothing in your driver or desktop adds them
              (AFMF, lsfg-vk, gamescope upscaling)."
  at="at a 4K output"
  kind="RT $([ "$rt" = rt ] && echo on || echo off) benchmark run"
  summary="FSR 4 Quality, 1440p to 4K, no frame generation, intro movies skipped."
else
  if [ -z "${VICTORY_FSR_4K:-}" ]; then fsr="you: the title's own upscaling (no FSR 4 setting); name what the game's menu uses"
  elif [ -n "$off" ]; then fsr="none: FSR 4 was asked for but turned off ($off)"
  else fsr="FSR (FSR 4), on ${VICTORY_FSR_4K^}"; fi
  # The size the screenshot has is the output's, whatever set it.
  [ -z "${s[width]:-}" ] || [ -z "${s[height]:-}" ] || output=${s[width]}x${s[height]}
  output=${output:-the default size}
  render="you: the internal resolution; output $output"
  rays=$([ "${VICTORY_BVH_BUILDER:-1}" = 0 ] && echo Off || echo On)
  framegen=none
  [ "${VICTORY_FIDELITYFX_FRAMEGEN:-0}" != 1 ] || framegen="FSR frame generation"
  [ -z "${LSFGVK_PROFILE:-}${LSFG_PROCESS:-}" ] || framegen="lsfg-vk"
  framegen="$framegen
              you: add anything your driver or desktop does (AFMF, gamescope upscaling)."
  at="at a $output output"
  kind="benchmark run with custom settings (not PortWatch's comparison settings), RT ${rays,,},"
  summary="Preset: ${VICTORY_PRESET:-none}; FSR 4: ${VICTORY_FSR_4K:-not set}; output $output; intro movies skipped."
fi
# The run's settings, for a report posted in public: only the ones run.conf.default
# or a preset names, and never a value with a path in it.
allowed=$({ printf '%s\n' CONSOLE KEEP_FREE
  cat "$root/run.conf.default" "$root"/presets/*.conf 2>/dev/null \
    | sed -nE 's/^#?(VICTORY_[A-Z0-9_]+)=.*/\1/p'; } | grep -vE '^VICTORY_(MENU|BENCH)' | sort -u)
all=$(env | grep -E '^(VICTORY_[A-Z0-9_]+|CONSOLE|KEEP_FREE)=' | grep -vE '^VICTORY_(MENU|BENCH)' | sort)
settings=$(awk -F= 'NR==FNR { ok[$1]; next } $1 in ok && !/[\/\\]/' <(echo "$allowed") <(echo "$all"))
left=$(($(grep -c . <<< "$all") - $(grep -c . <<< "$settings")))
settings=$(sed 's/^/  /' <<< "$settings")
[ "$left" = 0 ] || settings="$settings
  ($left more not listed: paths, or not in run.conf.default or a preset)"
if [ -f "$dir/screenshot.png" ]; then shot="$dir/screenshot.png (${s[width]:-?}x${s[height]:-?})"
else shot="none saved: take one in the world at 4K with the panel showing"; fi
gpu=$(lspci 2>/dev/null | sed -nE 's/.*(VGA compatible controller|3D controller): //p' | paste -sd ';')
cpu=$(sed -nE 's/^model name\s*: //p' /proc/cpuinfo | head -1)
ram=$(awk '/MemTotal/{printf "%.0f GB", $2/1048576}' /proc/meminfo)
os=$(. /etc/os-release 2>/dev/null; echo "${PRETTY_NAME:-Linux}")
version=$(git -C "$root" log -1 --format='%h (%cs)' 2>/dev/null)
git -C "$root" diff --quiet HEAD 2>/dev/null || version="$version, with local changes"
cat > "$dir/bench_results.txt" <<TXT
PortWatch Lab report: https://portwatch-vi.xyz/lab/#report
Copy each answer into the form. Lines marked "you:" are for you to answer.

== What you tested ==
Build:    VIctory-xmem  (lobomfz/VIctory-xmem in the list)
PC:       you: add it under "My PC" (up to 3), with:
            Graphics card: ${gpu:-see lspci}
            Processor:     ${cpu:-see lscpu}
            RAM:           $ram
            System:        Linux ($os, kernel $(uname -r))
Version:  ${version:-you: git log -1 in the build folder}

== Your settings ==
Upscaler:     $fsr
Render:       $render
Ray tracing:  $rays
Frame generation, RSR, NIS: $framegen

== How far it got ==
you: Doesn't start / Exe runs / First frame / Main menu / In the world / Playable (you controlled a character)
Time played:  $played
Crashes:      $crashes

== Frame rate ($at) ==
Average:      $(get average)
Lowest:       $(get lowest)    (slowest whole second)
Highest:      $(get highest)    (quickest whole second)
1% low:       $(get low_1pct)    (for your notes)
Measured:     $(get seconds) s, $(get frames) frames (the first minute is left out of runs of 2 min or more;
              loading screens or menus after it are counted: say so, or run again)
Frame-time log: not made by this benchmark. The form takes PresentMon, CapFrameX or OCAT recordings.

== Memory ==
Video memory used:     $(get vram_gb) GB (peak, this process)
RAM used by the game:  $(get ram_gb) GB (peak working set of the game's process; MangoHud procmem or htop RES to check)
Ran out of video memory: you: did you see heavy stutter, missing textures or a warning?
RAM was full:            you: did the PC slow down and page to disk?

== Graphical fidelity ==
you: compare each part of the picture with the Series X.

== Evidence and notes ==
Screenshot:   $shot
              you: post it in #evidence on PortWatch's Fluxer; the bot reacts to a 4K image. Right-click your
              message -> Copy message link, and paste that into "Screenshot link".
              The picture is the game's own output, so no gamescope was used, whatever the screen's size.
Notes:        $kind of VIctory-xmem ${version}: average $(get average) fps, 1% low $(get low_1pct) fps over $(get seconds) s. $summary

== All settings of this run ==
$settings
TXT
echo "Benchmark results: $dir/bench_results.txt"
