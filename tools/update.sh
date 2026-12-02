#!/bin/bash
# Brings this copy up to date before a run, for people who never touch git.
# Called by run.sh. AUTO_UPDATE=0 (run.conf, the in-game menu or the command
# line) turns it off.
#
# It only ever fast-forwards: it updates a clean checkout of a branch that
# tracks a remote (as `git clone` leaves it) and leaves anything else alone,
# so your own changes, other branches and offline runs are never touched.
#
# Exit status: 0 nothing new, 3 updated (run.sh starts again with the new
# files), anything else: skipped, carry on with what is here.
root=$(cd "$(dirname "$(readlink -f "$0")")/.." && pwd)
pending=$root/local/update-pending

say() { echo "[update] $*"; }

# Rebuild what changed, so the game runs the code just downloaded. What is
# left to build stays in local/update-pending and is tried again next run.
rebuild() {
  local what
  what=$(cat "$pending" 2>/dev/null) || return 0
  if [ ! -d "$root/deps" ]; then
    # Never set up: nothing to rebuild, run.sh says to run setup.sh.
    rm -f "$pending"
    return 0
  fi
  local steps=(victory)
  if [ "$what" = full ]; then
    steps=()
    [ -d "$root/deps/fsr4" ] && steps=(sdk dlls mesa vkd3d wine prefix victory fsr4)
  fi
  say "Building the new version (${steps[*]:-everything}). This can take a few minutes, once."
  local log=$root/local/update-build.log
  if "$root/setup.sh" "${steps[@]}" >"$log" 2>&1; then
    rm -f "$pending"
    say "Done."
  else
    tail -n 20 "$log"
    say "The new version did not build (full log: $log)."
    say "Starting the version you already had. It will try again next time."
  fi
}

# Same order as run.sh: run.conf (in the environment), then the menu, then the
# command line.
if [ -f "$root/local/menu.conf" ]; then
  menu=$(sed -n 's/^AUTO_UPDATE=//p' "$root/local/menu.conf" | tail -n 1)
  [ -n "$menu" ] && AUTO_UPDATE=$menu
fi
for kv in "$@"; do case "$kv" in AUTO_UPDATE=*) AUTO_UPDATE=${kv#*=};; esac; done
if [ "${AUTO_UPDATE:-1}" = 0 ]; then exit 4; fi

mkdir -p "$root/local"
cd "$root" || exit 4
if ! git rev-parse --git-dir >/dev/null 2>&1; then
  say "Not a git clone (downloaded as a zip?): no automatic updates."
  exit 4
fi
branch=$(git symbolic-ref -q --short HEAD) || { rebuild; exit 4; }
upstream=$(git rev-parse -q --abbrev-ref '@{upstream}' 2>/dev/null) || { rebuild; exit 4; }
remote=$(git config "branch.$branch.remote")

say "Checking for updates..."
if ! GIT_TERMINAL_PROMPT=0 timeout 20 git fetch -q "$remote" 2>/dev/null; then
  say "Could not reach $remote (offline?). Starting the version you have."
  rebuild
  exit 4
fi

behind=$(git rev-list --count "HEAD..$upstream")
ahead=$(git rev-list --count "$upstream..HEAD")
if (( behind == 0 )); then
  say "Up to date."
  rebuild
  exit 0
fi
if (( ahead > 0 )); then
  say "There is a new version, but this copy has commits of its own: update it yourself (git pull)."
  rebuild
  exit 4
fi
if [ -n "$(git status --porcelain --untracked-files=no)" ]; then
  say "There is a new version, but files here were changed by hand:"
  git status --short --untracked-files=no | sed 's/^/[update]   /'
  say "To throw those changes away and update: git checkout -- . (or AUTO_UPDATE=0 to stop this check)."
  rebuild
  exit 4
fi

old=$(git rev-parse HEAD)
say "Downloading $behind new change(s):"
git log --format='[update]   - %s' "HEAD..$upstream" | head -n 15
if ! git merge -q --ff-only "$upstream"; then
  say "Could not update. Starting the version you have."
  exit 4
fi

# What to rebuild: setup.sh, env.sh or a patch changed means the drivers too.
changed=$(git diff --name-only "$old" HEAD)
if grep -qE '^(setup\.sh|env\.sh|patches/)' <<<"$changed"; then
  echo full > "$pending"
elif grep -qE '^(crates/|xtask/|\.cargo/|Cargo\.(toml|lock)|build\.sh|rust-toolchain\.toml)' <<<"$changed" \
  && [ "$(cat "$pending" 2>/dev/null)" != full ]; then
  echo victory > "$pending"
fi
say "Updated."
rebuild
exit 3
