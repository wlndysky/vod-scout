#!/usr/bin/env bash
# VOD Scout on FilmCraft: keep our changes to the FilmCraft tree as one patch, and move to a newer
# FilmCraft with it.
#
#   vod/filmcraft.sh diff    <filmcraft-clone>            rewrite vod/filmcraft.patch from native/filmcraft
#   vod/filmcraft.sh upgrade <filmcraft-clone> <commit>   put FilmCraft <commit> in native/filmcraft, then
#                                                         re-apply the patch (conflicts left as *.rej)
#
# <filmcraft-clone> is a git clone of https://github.com/storytold/filmcraft (it must hold the base
# commit in vod/FILMCRAFT_BASE and, for an upgrade, the new commit).
#
# What lives where:
#   vod/engine, vod/ui        VOD's own engine and UI modules, pulled in with #[path] (never overwritten)
#   vod/crates                VOD's own crates, workspace members
#   vod/ui/i18n/zh-cn.tsv     VOD's own Chinese rows, appended to FilmCraft's catalog at build time
#   vod/assets/app-icon       the VOD Scout icon, copied over FilmCraft's
#   vod/filmcraft.patch       every other change to FilmCraft's files: the #[path] hooks, menus,
#                             settings page, window, packaging (text only)
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
tree="$root/native/filmcraft"
patch="$root/vod/filmcraft.patch"
base_file="$root/vod/FILMCRAFT_BASE"

usage() { sed -n '2,8p' "$0"; exit 1; }
[ $# -ge 2 ] || usage
cmd="$1"; clone="$(cd "$2" && pwd)"
base="$(tr -d '\r\n' < "$base_file")"
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT

case "$cmd" in
  diff)
    # Compare the live files with the pinned tree, without copying files or touching either index.
    upstream="$(git -C "$clone" rev-parse --absolute-git-dir)"
    native_git() { GIT_INDEX_FILE="$scratch/index" git -C "$tree" --git-dir="$upstream" --work-tree="$tree" "$@"; }
    native_git read-tree "$base"
    native_git ls-files -z --cached --others --exclude-standard -- . ':!target' ':!Cargo.lock' ':!assets/app-icon' > "$scratch/paths"
    native_git --literal-pathspecs add -A --pathspec-from-file="$scratch/paths" --pathspec-file-nul
    if [ "$(native_git config --bool --get core.filemode || echo true)" = false ]; then
      # On Windows, archive modes are not visible through the filesystem. Preserve explicit
      # overrides from the previous patch, not incidental differences in a Windows checkout.
      git -C "$clone" apply --summary "$patch" | while read -r kind change _ arrow mode path; do
        if [ "$kind $change $arrow" = 'mode change =>' ] && native_git ls-files --error-unmatch -- "$path" >/dev/null 2>&1; then
          case "$mode" in
            100644) native_git update-index --chmod=-x -- "$path" ;;
            100755) native_git update-index --chmod=+x -- "$path" ;;
          esac
        fi
      done
    fi
    native_git diff --cached --no-ext-diff --full-index "$base" > "$scratch/filmcraft.patch"
    if grep -q '^Binary files .* differ$' "$scratch/filmcraft.patch"; then
      echo 'Unexpected binary changes in the FilmCraft patch; put VOD assets outside the patch.' >&2
      exit 1
    fi
    cp "$scratch/filmcraft.patch" "$patch"
    echo "wrote $patch ($(grep -c '^diff --git' "$patch" || true) files)"
    ;;
  upgrade)
    [ $# -ge 3 ] || usage
    new="$(git -C "$clone" rev-parse --verify "$3^{commit}")"
    # Finish reading the new base before discarding the old tree.
    git -C "$clone" archive "$new" > "$scratch/base.tar"
    # Build outputs are local; everything else comes from the pinned tree and VOD patch.
    find "$tree" -mindepth 1 -maxdepth 1 ! -name target -exec rm -rf {} +
    tar -xf "$scratch/base.tar" -C "$tree"
    cp -r "$root/vod/assets/app-icon/." "$tree/assets/app-icon/"
    # Some working trees contain CRLF. Apply from the VOD root, where paths can be prefixed.
    git -C "$root" apply --directory=native/filmcraft --reject --ignore-whitespace --whitespace=nowarn "$patch" || {
      echo "some hunks did not apply: merge the *.rej files by hand, then run 'diff' again" >&2
    }
    echo "$new" > "$base_file"
    echo "FilmCraft is now $new; build, fix what changed upstream, run the tests, then: $0 diff $clone"
    ;;
  *) usage ;;
esac
