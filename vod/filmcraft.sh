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
#   native/filmcraft/vendor   a patched craft-ui-patterns (localized dock menu), kept as it is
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
base="$(cat "$base_file")"

# FilmCraft's files at <commit> in a scratch folder.
export_tree() {
  local commit="$1" dest="$2"
  rm -rf "$dest"; mkdir -p "$dest"
  git -C "$clone" -c core.autocrlf=false archive "$commit" | tar -x -C "$dest"
}

case "$cmd" in
  diff)
    # our files laid over a worktree of the base commit: git compares them with line endings
    # normalized, so only real changes land in the patch
    wt="$(mktemp -d)/wt"
    git -C "$clone" worktree add -q --detach "$wt" "$base"
    # files deleted in the working tree (upstream removed them) are still in the index: leave them out
    (cd "$tree" && git ls-files -co --exclude-standard . | grep -v '^target/' | grep -vxFf <(git ls-files -d .) | tar -cf - -T -) | tar -xf - -C "$wt"
    git -C "$wt" add -A
    # kept outside the patch: the vendor crate as it is, the lock file cargo rewrites, the icons
    git -C "$wt" diff --cached "$base" -- . ':!vendor' ':!Cargo.lock' ':!assets/app-icon' > "$patch"
    git -C "$clone" worktree remove --force "$wt"
    echo "wrote $patch ($(grep -c '^diff --git' "$patch") files)"
    ;;
  upgrade)
    [ $# -ge 3 ] || usage
    new="$(git -C "$clone" rev-parse "$3")"
    scratch="$(mktemp -d)"
    export_tree "$new" "$scratch/new"
    # replace FilmCraft's files; keep the build folder and the patched vendor crate
    find "$tree" -mindepth 1 -maxdepth 1 ! -name target ! -name vendor -exec rm -rf {} +
    cp -r "$scratch/new/." "$tree/"
    cp -r "$root/vod/assets/app-icon/." "$tree/assets/app-icon/"
    rm -rf "$scratch"
    # the patch passes through git's line-ending conversion when checked out, FilmCraft's files
    # do not: match context ignoring whitespace, or every CRLF/LF difference is a conflict
    # run from this repository's root: inside native/filmcraft, git would take the paths as relative
    # to the root and skip every file
    git -C "$root" apply --directory=native/filmcraft --reject --ignore-whitespace --whitespace=nowarn "$patch" || {
      echo "some hunks did not apply: merge the *.rej files by hand, then run 'diff' again" >&2
    }
    echo "$new" > "$base_file"
    echo "FilmCraft is now $new; build, fix what changed upstream, run the tests, then: $0 diff $clone"
    ;;
  *) usage ;;
esac
