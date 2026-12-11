#!/bin/sh
# Build Halicarnassium.app, the copy built from source (scripts/bundle.sh),
# and install it in /Applications, where Spotlight and Launchpad find it. It
# keeps its own data, so it runs beside an installed release (Halicarnassus).
#
# It's fine for the app to be running, from /Applications or from
# target/release (which bundle.sh rebuilds): its bundle is swapped, then it
# restarts in place on the new build (`hal restart`). Conversations, turns in
# progress and terminals keep running.
#
# It installs main from the main checkout only: the installed app is the
# everyday one, and it keeps building its plugins from the source tree it was
# installed from, so a worktree's copy would follow that branch (and break
# when the worktree goes). Test branches on a separate instance (docs/agents/testing.md).
# `--force` installs from anywhere.
#
# A plugin-only change needs no install: publishing a built-in (`hal build`)
# rebuilds it from this tree and hot-swaps it. So when the installed app is
# running from this tree and `hal whoami` says its host is up to date, this
# publishes the built-ins `hal status` says have unpublished changes (what a
# merge brought in) and stops. `--rebuild` installs anyway.
set -eu
cd "$(dirname "$0")/.."
force="" rebuild=""
for arg in "$@"; do
    case "$arg" in
        --force) force=1 ;;
        --rebuild) rebuild=1 ;;
        *) echo "usage: scripts/install.sh [--force] [--rebuild]" >&2; exit 2 ;;
    esac
done
if [ -z "$force" ]; then
    branch=$(git symbolic-ref --short -q HEAD || echo "a detached HEAD")
    if [ "$(git rev-parse --git-dir)" != "$(git rev-parse --git-common-dir)" ]; then
        echo "This is a worktree ($PWD). Install from the main checkout, or pass --force." >&2
        exit 1
    fi
    if [ "$branch" != "main" ]; then
        echo "This checkout is on $branch, not main. Install main, or pass --force." >&2
        exit 1
    fi
fi
dest=/Applications/Halicarnassium.app
dev="$PWD/target/release/Halicarnassium.app"
if [ -z "$rebuild" ] && [ -x "$dest/Contents/MacOS/hal" ]; then
    info=$(env -u HAL_SOCKET -u HAL_DATA_DIR "$dest/Contents/MacOS/hal" whoami 2>/dev/null || true)
    app=$(printf '%s\n' "$info" | sed -n 's/^app: *//p')
    kind=$(printf '%s\n' "$info" | sed -n 's/^kind: *//p')
    host=$(printf '%s\n' "$info" | sed -n 's/^host: *//p')
    case "$app|$kind|$host" in
        "$dest|built from the source tree at $PWD|up to date"*)
            echo "The installed app's host is up to date with this tree: no install or restart needed."
            # Built-ins with unpublished changes: `hal status` puts an
            # "unpublished changes" line under each one's header line.
            changed=$(env -u HAL_SOCKET -u HAL_DATA_DIR "$dest/Contents/MacOS/hal" status 2>/dev/null | awk '
                /^[^ ]/ { id = ($0 ~ /\[built-in\]/) ? $1 : "" }
                /^    unpublished changes/ && id != "" { print id }')
            for id in $changed; do
                if env -u HAL_SOCKET -u HAL_DATA_DIR "$dest/Contents/MacOS/hal" build "$id" >/dev/null; then
                    echo "published $id"
                else
                    echo "couldn't publish $id: see hal build $id" >&2
                fi
            done
            [ -n "$changed" ] || echo "No built-in plugin has unpublished changes."
            echo "(scripts/install.sh --rebuild installs anyway.)"
            exit 0
            ;;
    esac
fi
./scripts/bundle.sh
# Swap in the new copy whole, so a half-copied app is never left in place.
# A running copy keeps running from the old files until it restarts.
tmp="/Applications/.Halicarnassium.app.new"
rm -rf "$tmp"
# `ditto` keeps modification times: the prebuilt plugins must stay newer than
# their sources, or the app would take them for out of date.
ditto "$dev" "$tmp"
rm -rf "$dest"
mv "$tmp" "$dest"
# Tell Launch Services (and so Spotlight) about the new build.
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$dest" || true
echo "installed $dest"

# Restart whatever runs from a bundle we just replaced. `hal` reaches one
# instance per socket: the default data folder's, and the one a thread
# inherits ($HAL_SOCKET) when this runs inside the app.
hal="$dest/Contents/MacOS/hal"
restarted=""
restart() {
    info=$("$@" whoami 2>/dev/null) || return 0
    app=$(printf '%s\n' "$info" | sed -n 's/^app: *//p')
    pid=$(printf '%s\n' "$info" | sed -n 's/^pid: *//p')
    case "$app" in
        "$dest" | "$dev") ;;
        *) return 0 ;;
    esac
    case " $restarted " in
        *" $pid "*) return 0 ;;
    esac
    restarted="$restarted $pid"
    if "$@" restart >/dev/null; then
        echo "restarted $app in place (pid $pid)"
    else
        echo "couldn't restart $app (pid $pid): restart it to use the new build" >&2
    fi
}
restart env -u HAL_SOCKET -u HAL_DATA_DIR "$hal"
if [ -n "${HAL_SOCKET:-}" ] && [ -z "${HAL_DATA_DIR:-}" ]; then
    restart "$hal"
fi
# Anything else still running an old copy (another data folder) wasn't reached.
for path in "$dest" "$dev"; do
    for pid in $(pgrep -f "$path/Contents/MacOS/halicarnassus" || true); do
        case " $restarted " in
            *" $pid "*) ;;
            *) echo "pid $pid still runs the old $path: restart it to use the new build" >&2 ;;
        esac
    done
done
