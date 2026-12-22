#!/usr/bin/env bash
# Checks the code this app shares with the rest of the suite against its single source.
# 1. Crates (libs/craft-libs/crates/<crate>) and assets (assets/<asset>) mirrored from the local-libs
#    (github.com/Styx-Studios/local-libs, public): git tree hash of the directory, byte-exact (the
#    local-libs never converts EOL).
# 2. Vendored forks: the code of libs/egui, libs/winit and libs/rustls-rustcrypto against the
#    local-libs `vendor/`, and of libs/local-ai against github.com/Styx-Studios/local-ai. "Code" is
#    everything the build reads: *.rs, *.wgsl, *.glsl, *.ttf, every Cargo.toml, the PATCHES.md
#    register, eframe's icon.png and the files under src/ that winit includes (*.js, *.dat). Text is read with CRLF as LF; binaries
#    byte for byte. Other media, snapshots and the rest of the tree may differ.
# For both:
#   - equal to the current source                 -> ok
#   - equal to an older version of the source     -> stale mirror (rerun the sync): an error for code
#     that is on, or going to, the app's `main` (a push to it, a pull request into it, the local gate
#     on it); a warning on any other branch
#   - equal to no version of the source           -> error   (someone edited the copy in the app)
# Which source: on the app's `main`, the sources' `main`. On any other branch, the sources' branch of
# the same name when it exists (a change of the source and its rollout to a pilot app go together,
# before either is merged), else their `main`.
# Every folder in libs/craft-libs/crates is a crate of the local-libs (checked as above) or one of the apps'
# own crates inherited from the upstream craft-libs, listed for the whole suite in own_crates below (not
# checked). Any other folder is an error: a copy whose crate the local-libs removed or renamed (stale, as
# above) or a copy renamed in the app, which nothing would check otherwise.
# Usage: scripts/check-mirror.sh   (at the app root, inside a git checkout)
#   LOCAL_LIBS_URL / LOCAL_AI_URL and LOCAL_LIBS_REF / LOCAL_AI_REF override the source and its ref,
#   e.g. a local clone, to test a change of the source before it is pushed.
set -euo pipefail
src_url=${LOCAL_LIBS_URL:-https://github.com/Styx-Studios/local-libs.git}
ai_url=${LOCAL_AI_URL:-https://github.com/Styx-Studios/local-ai.git}
branch=${GITHUB_HEAD_REF:-${GITHUB_REF_NAME:-$(git rev-parse --abbrev-ref HEAD 2>/dev/null || echo main)}}
# Stale mirrors fail where the code reaches `main`; MIRROR_STRICT=0/1 overrides. The CI passes the
# repository variable of that name: set it to 0 in an app that cannot follow a source change yet (the
# release script reads it too), and delete it when the app is synced.
strict=0
if [ "$branch" = main ] || [ "${GITHUB_BASE_REF:-}" = main ]; then strict=1; fi
strict=${MIRROR_STRICT:-$strict}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# clone_source <url> <dir> <explicit ref or empty>: a bare clone with refs/check/src at the ref to use.
clone_source() {
  local url=$1 dir=$2 ref=$3
  git clone -q --bare --filter=blob:none "$url" "$dir" 2>/dev/null || git clone -q --bare "$url" "$dir"
  if [ -z "$ref" ]; then
    ref=main
    if [ "$branch" != main ] && [ "$branch" != HEAD ] &&
      git --git-dir="$dir" rev-parse -q --verify "refs/heads/$branch" >/dev/null; then
      ref=$branch
    fi
  fi
  git --git-dir="$dir" fetch -q origin "+$ref:refs/check/src" 2>/dev/null ||
    git --git-dir="$dir" update-ref refs/check/src "$ref"
  echo "source: $url at $ref" >&2
}
clone_source "$src_url" "$work/src.git" "${LOCAL_LIBS_REF:-}"

# The tree as it is on disk (in CI = HEAD; in the local gate it includes what is not committed yet),
# built in a temporary index: the repository's real index is not touched.
cp "$(git rev-parse --git-path index)" "$work/index" 2>/dev/null || true
GIT_INDEX_FILE="$work/index" git add -A libs assets 2>/dev/null || true
tree=$(GIT_INDEX_FILE="$work/index" git write-tree)
fail=0
# stale <message>: an older version of the source.
stale() {
  if [ "$strict" = 1 ]; then
    echo "::error::$1"
    fail=1
  else
    echo "::warning::$1"
  fi
}
# check <source path> <app path> <sync.ps1 argument>
check() {
  local src_path=$1 app_path=$2 how=$3 app_tree head_tree found t c
  app_tree=$(git rev-parse -q --verify "$tree:$app_path" 2>/dev/null) || return 0
  head_tree=$(git --git-dir="$work/src.git" rev-parse "refs/check/src:$src_path")
  if [ "$app_tree" = "$head_tree" ]; then
    echo "ok: $app_path"
    return 0
  fi
  found=""
  for c in $(git --git-dir="$work/src.git" log --format=%H refs/check/src -- "$src_path"); do
    t=$(git --git-dir="$work/src.git" rev-parse -q --verify "$c:$src_path" 2>/dev/null) || continue
    if [ "$t" = "$app_tree" ]; then found=$c; break; fi
  done
  if [ -n "$found" ]; then
    stale "$app_path: stale mirror (equal to the source at ${found:0:7}); run sync.ps1 $how -Mode push -Dirs <this worktree> in the local-libs"
  else
    echo "::error::$app_path is no version of $src_path in the local-libs (edited in the app?)"
    fail=1
  fi
}
src_crates=$(git --git-dir="$work/src.git" ls-tree --name-only refs/check/src crates/ | sed 's#^crates/##')
for crate in $src_crates; do
  check "crates/$crate" "libs/craft-libs/crates/$crate" "-Crate $crate"
done
# The apps' own craft-libs crates (inherited from the upstream, never in the local-libs). A port that brings a
# new one adds it here, in the template.
own_crates="atomic docpath fonts-build jpeg keymap media menu pdf print quit settings ui vectorcraft-format"
# Exact membership: a folder named "a11y newname" is not the crate a11y (a pattern like *" $x "* would say it is).
in_list() { # in_list <name> <word...>
  local x=$1 w; shift
  for w in "$@"; do [ "$w" = "$x" ] && return 0; done
  return 1
}
# A loose file there is no crate either: nothing would check it (the template keeps none; .gitkeep is fine).
# (read line by line: a name with spaces is one file; -z keeps names with quotes or non-ASCII as they are)
while IFS= read -r -d '' entry; do
  f=${entry#*$'\t'}
  case ${entry%%$'\t'*} in *" tree "*) continue ;; esac
  [ "$f" = .gitkeep ] && continue
  echo "::error::libs/craft-libs/crates/$f is a loose file, not a crate folder: move it into a crate or delete it"
  fail=1
done < <(git ls-tree -z "$tree:libs/craft-libs/crates" 2>/dev/null)
while IFS= read -r -d '' crate; do
  # shellcheck disable=SC2086 # the lists are words
  in_list "$crate" $src_crates && continue
  # shellcheck disable=SC2086
  in_list "$crate" $own_crates && { echo "own: libs/craft-libs/crates/$crate (the app's, not mirrored)"; continue; }
  if [ -n "$(git --git-dir="$work/src.git" log -1 --format=%h refs/check/src -- "crates/$crate")" ]; then
    stale "libs/craft-libs/crates/$crate: the local-libs no longer has crates/$crate (removed or renamed there); delete the copy or follow the rename"
  else
    echo "::error::libs/craft-libs/crates/$crate is neither a crate of the local-libs nor one of own_crates (scripts/check-mirror.sh): renamed in the app? Use the source's name, or list it in own_crates in the template"
    fail=1
  fi
done < <(git ls-tree -z -d --name-only "$tree:libs/craft-libs/crates" 2>/dev/null)
for asset in $(git --git-dir="$work/src.git" ls-tree --name-only refs/check/src assets/ 2>/dev/null | sed 's#^assets/##'); do
  check "assets/$asset" "assets/$asset" "-Asset $asset"
done

# --- Vendored forks: code only -------------------------------------------------------------------
# keep_code: "<path><TAB><blob>" lines, only the files that are compared (the same list as the
# local-libs scripts/vendor.ps1).
keep_code() {
  awk -F'\t' '$1 ~ /(\.rs|\.wgsl|\.glsl|\.ttf|(^|\/)Cargo\.toml)$/ || $1 ~ /^(PATCHES\.md|crates\/eframe\/data\/icon\.png)$/ || $1 ~ /^src\/.*\.(js|dat)$/'
}
# code_tree <git dir>: builds, from "<path><TAB><blob>" lines on stdin, the tree of those files
# (all mode 100644) inside <git dir>, without needing the blobs there; prints its hash.
code_tree() {
  local idx="$work/idx"
  rm -f "$idx"
  awk -F'\t' '{ print "100644 " $2 "\t" $1 }' |
    GIT_INDEX_FILE="$idx" GIT_WORK_TREE="$work" git --git-dir="$1" update-index --add --index-info
  GIT_INDEX_FILE="$idx" git --git-dir="$1" write-tree --missing-ok
}
# src_code <git dir> <commit> <prefix, may be empty>: the source's code files at that commit.
src_code() {
  git -c core.quotePath=false --git-dir="$1" ls-tree -r "$2" -- ${3:+"$3/"} |
    awk -F'\t' -v n=${3:+$((${#3} + 2))} '{ split($1, m, " "); print substr($2, n ? n : 1) "\t" m[3] }' |
    keep_code
}
# app_code <app path>: the app's code files as on disk, hashed as git blobs; text with CRLF read as
# LF, binaries (.ttf, .png) as they are.
app_code() {
  git -c core.quotePath=false ls-tree -r --name-only "$tree" -- "$1/" | sed "s#^$1/##" | awk '{ print $0 "\t-" }' |
    keep_code | cut -f1 | APP_DIR="$1" perl -MDigest::SHA=sha1_hex -ne '
      chomp; open(my $f, "<:raw", "$ENV{APP_DIR}/$_") or die "$_: $!"; local $/; my $c = <$f>;
      $c =~ s/\r\n/\n/g unless /\.(ttf|png)$/;
      print "$_\t", sha1_hex("blob " . length($c) . "\0" . $c), "\n";'
}
# check_vendor <git dir of the source> <source prefix> <app path> <how to sync>
check_vendor() {
  local gd=$1 prefix=$2 app_path=$3 how=$4 app_tree head_tree found t c
  app_tree=$(app_code "$app_path" | code_tree "$gd")
  head_tree=$(src_code "$gd" refs/check/src "$prefix" | code_tree "$gd")
  if [ "$app_tree" = "$head_tree" ]; then
    echo "ok: $app_path (code)"
    return 0
  fi
  found=""
  for c in $(git --git-dir="$gd" log --format=%H refs/check/src -- ${prefix:+"$prefix/"}); do
    t=$(src_code "$gd" "$c" "$prefix" | code_tree "$gd")
    if [ "$t" = "$app_tree" ]; then found=$c; break; fi
  done
  if [ -n "$found" ]; then
    stale "$app_path: stale code (equal to the source at ${found:0:7}); $how"
  else
    echo "::error::$app_path: the code is no version of its source (edited in the app?); $how. Files that differ:"
    git --git-dir="$gd" diff-tree -r --name-status "$head_tree" "$app_tree" | sed 's/^/  /'
    fail=1
  fi
}
has_dir() { git rev-parse -q --verify "$tree:$1" >/dev/null 2>&1; }
for lib in egui winit rustls-rustcrypto; do
  has_dir "libs/$lib" || continue
  if ! git --git-dir="$work/src.git" rev-parse -q --verify "refs/check/src:vendor/$lib" >/dev/null; then
    echo "::error::libs/$lib: the local-libs has no vendor/$lib to check it against"
    fail=1
    continue
  fi
  check_vendor "$work/src.git" "vendor/$lib" "libs/$lib" "run vendor.ps1 -Lib $lib -Mode push -Dirs <this worktree> in the local-libs"
done
if has_dir libs/local-ai; then
  clone_source "$ai_url" "$work/ai.git" "${LOCAL_AI_REF:-}"
  check_vendor "$work/ai.git" "" libs/local-ai "copy the code of Styx-Studios/local-ai"
fi
exit $fail
