#!/usr/bin/env bash
# Checks the code this app shares with the rest of the suite against its single source.
# 1. Crates (libs/craft-libs/crates/<crate>) and assets (assets/<asset>) mirrored from the local-libs
#    (github.com/Styx-Studios/local-libs, public): git tree hash of the directory, byte-exact (the
#    local-libs never converts EOL).
# 2. Vendored forks (libs/egui, libs/winit from the local-libs `vendor/`; libs/local-ai from
#    github.com/Styx-Studios/local-ai): only the code is compared (*.rs, *.wgsl, every Cargo.toml and
#    the PATCHES.md register), with CRLF read as LF; media, snapshots and the rest of the tree may differ.
# For both:
#   - equal to the current source (main)          -> ok
#   - equal to an older version of the source     -> warning (stale mirror: rerun the sync)
#   - equal to no version of the source           -> error   (someone edited the copy in the app)
# craft-libs crates that do not come from the local-libs (craft-ui...) are not checked.
# Usage: scripts/check-mirror.sh   (at the app root, inside a git checkout)
#   LOCAL_LIBS_URL / LOCAL_AI_URL and LOCAL_LIBS_REF / LOCAL_AI_REF (default main) point at another
#   source, e.g. a local clone and a branch, to test a change of the source before it is merged.
set -euo pipefail
src_url=${LOCAL_LIBS_URL:-https://github.com/Styx-Studios/local-libs.git}
src_ref=${LOCAL_LIBS_REF:-main}
ai_url=${LOCAL_AI_URL:-https://github.com/Styx-Studios/local-ai.git}
ai_ref=${LOCAL_AI_REF:-main}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
git clone -q --bare --filter=blob:none "$src_url" "$work/src.git"
git --git-dir="$work/src.git" fetch -q origin "+$src_ref:refs/check/src" 2>/dev/null ||
  git --git-dir="$work/src.git" update-ref refs/check/src "$src_ref"
# The tree as it is on disk (in CI = HEAD; in the local gate it includes what is not committed yet),
# built in a temporary index: the repository's real index is not touched.
cp "$(git rev-parse --git-path index)" "$work/index" 2>/dev/null || true
GIT_INDEX_FILE="$work/index" git add -A libs assets 2>/dev/null || true
tree=$(GIT_INDEX_FILE="$work/index" git write-tree)
fail=0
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
    echo "::warning::$app_path: stale mirror (equal to the source at ${found:0:7}); run sync.ps1 $how -Mode push"
  else
    echo "::error::$app_path is no version of $src_path in the local-libs (edited in the app?)"
    fail=1
  fi
}
for crate in $(git --git-dir="$work/src.git" ls-tree --name-only refs/check/src crates/ | sed 's#^crates/##'); do
  check "crates/$crate" "libs/craft-libs/crates/$crate" "-Crate $crate"
done
for asset in $(git --git-dir="$work/src.git" ls-tree --name-only refs/check/src assets/ 2>/dev/null | sed 's#^assets/##'); do
  check "assets/$asset" "assets/$asset" "-Asset $asset"
done

# --- Vendored forks: code only -------------------------------------------------------------------
# keep_code: "<path><TAB><blob>" lines, only the code that is compared.
keep_code() { awk -F'\t' '$1 ~ /(\.rs|\.wgsl|(^|\/)Cargo\.toml|^PATCHES\.md)$/'; }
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
# app_code <app path>: the app's code files as on disk, hashed as git blobs with CRLF read as LF.
app_code() {
  git -c core.quotePath=false ls-tree -r --name-only "$tree" -- "$1/" | sed "s#^$1/##" | awk '{ print $0 "\t-" }' | keep_code |
    cut -f1 | APP_DIR="$1" perl -MDigest::SHA=sha1_hex -ne '
      chomp; open(my $f, "<:raw", "$ENV{APP_DIR}/$_") or die "$_: $!"; local $/; my $c = <$f>;
      $c =~ s/\r\n/\n/g; print "$_\t", sha1_hex("blob " . length($c) . "\0" . $c), "\n";'
}
# check_vendor <git dir of the source> <source ref> <source prefix> <app path> <how to sync>
check_vendor() {
  local gd=$1 ref=$2 prefix=$3 app_path=$4 how=$5 app_tree head_tree found t c
  git rev-parse -q --verify "$tree:$app_path" >/dev/null 2>&1 || return 0
  app_tree=$(app_code "$app_path" | code_tree "$gd")
  head_tree=$(src_code "$gd" "$ref" "$prefix" | code_tree "$gd")
  if [ "$app_tree" = "$head_tree" ]; then
    echo "ok: $app_path (code)"
    return 0
  fi
  found=""
  for c in $(git --git-dir="$gd" log --format=%H "$ref" -- ${prefix:+"$prefix/"}); do
    t=$(src_code "$gd" "$c" "$prefix" | code_tree "$gd")
    if [ "$t" = "$app_tree" ]; then found=$c; break; fi
  done
  if [ -n "$found" ]; then
    echo "::warning::$app_path: stale code (equal to the source at ${found:0:7}); $how"
  else
    echo "::error::$app_path: the code is no version of its source (edited in the app?); $how. Files that differ:"
    git --git-dir="$gd" diff-tree -r --name-status "$head_tree" "$app_tree" | sed 's/^/  /'
    fail=1
  fi
}
for lib in $(git --git-dir="$work/src.git" ls-tree --name-only refs/check/src vendor/ 2>/dev/null | sed 's#^vendor/##'); do
  check_vendor "$work/src.git" refs/check/src "vendor/$lib" "libs/$lib" "run vendor.ps1 -Lib $lib -Mode push"
done
if git rev-parse -q --verify "$tree:libs/local-ai" >/dev/null 2>&1; then
  git clone -q --bare --filter=blob:none "$ai_url" "$work/ai.git"
  git --git-dir="$work/ai.git" fetch -q origin "+$ai_ref:refs/check/src" 2>/dev/null ||
    git --git-dir="$work/ai.git" update-ref refs/check/src "$ai_ref"
  check_vendor "$work/ai.git" refs/check/src "" libs/local-ai "copy the code of Styx-Studios/local-ai"
fi
exit $fail
