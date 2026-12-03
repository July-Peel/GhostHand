#!/system/bin/sh

umask 077
MODDIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd) || exit 1
. "$MODDIR/module_common.sh" || exit 1
[ "$(id -u)" = 0 ] || exit 1
export PATH="/system/bin:/system/xbin:/vendor/bin:$PATH"
export HOME="$GH_DIR" TMPDIR="$GH_DIR/tmp" SHELL=/system/bin/sh

trial_file=$GH_RUN/core-trial
previous=$GH_CORE.prev

if [ "$1" = "--apply-update" ]; then
    stage=$2
    case "$stage" in "$GH_DIR/bin/.ghosthand-core-update-"*) ;; *) exit 1 ;; esac
    case "$stage" in *'..'*|*'/.'*'/.'*) exit 1 ;; esac
    [ "$(dirname "$stage")" = "$GH_DIR/bin" ] || exit 1
    [ -d "$stage" ] && [ -f "$stage/ghosthand-core" ] && [ -f "$stage/expected" ] || exit 1
    core_pid && [ "$gh_pid" = "$3" ] || exit 1
    [ ! -e "$trial_file" ] || exit 1
    actual=$(sha256sum "$stage/ghosthand-core") || exit 1
    [ "${actual%% *}" = "$(cat "$stage/expected")" ] || exit 1
    [ "$("$stage/ghosthand-core" --check-core-update android)" = core-binary ] || exit 1
    cp "$GH_CORE" "$previous.new" &&
        chmod 0700 "$previous.new" &&
        mv -f "$previous.new" "$previous" || exit 1
    printf '%s\n' "$stage" > "$trial_file.new" &&
        mv -f "$trial_file.new" "$trial_file" || exit 1
    if ! mv -f "$stage/ghosthand-core" "$GH_CORE"; then
        rm -f "$trial_file"
        exit 1
    fi
    log_line "Core update staged"
    kill -TERM "$3" || exit 1
    # Keep the updater alive until the old Core receives its shutdown signal.
    sleep 2
    exit 0
fi

mkdir -p "$GH_RUN" "$GH_DIR/logs" "$GH_DIR/tmp" || exit 1
lock=$GH_RUN/service.lock
if ! mkdir "$lock" 2>/dev/null; then
    sleep 1
    service_pid && exit 0
    rmdir "$lock" 2>/dev/null || exit 0
    mkdir "$lock" 2>/dev/null || exit 0
fi
printf '%s\n' "$$" > "$GH_RUN/service.pid" || { rmdir "$lock"; exit 1; }
core_child=
watch_child=
apk_child=
cleanup() {
    trap - EXIT INT TERM
    for child in "$watch_child" "$apk_child" "$core_child"; do
        stop_child "$child"
    done
    rm -f "$GH_RUN/core.pid" "$GH_RUN/service.pid"
    rmdir "$lock" 2>/dev/null
}
trap cleanup EXIT
trap 'exit 0' INT TERM

(
    while [ "$(getprop sys.boot_completed)" != 1 ]; do sleep 2; done
    if [ -f "$MODDIR/apk/GhostHand.apk" ] && ! pm path --user 0 "$GH_PACKAGE" | grep -q '^package:'; then
        pm install --user 0 -r --pkg "$GH_PACKAGE" "$MODDIR/apk/GhostHand.apk" >> "$GH_LOG" 2>&1
    fi
    if pm path --user 0 "$GH_PACKAGE" | grep -q '^package:'; then
        "$GH_CORE" --prepare-android-helper >> "$GH_LOG" 2>&1
    fi
) &
apk_child=$!

while [ ! -s "$GH_DIR/config.json" ]; do
    [ ! -f "$MODDIR/disable" ] && [ ! -f "$MODDIR/remove" ] || exit 0
    sleep 5
done
attempt=0
while [ ! -f "$MODDIR/disable" ] && [ ! -f "$MODDIR/remove" ]; do
    rotate_log
    started=$(date +%s)
    "$GH_CORE" --service --config "$GH_DIR/config.json" </dev/null >>"$GH_LOG" 2>&1 &
    core_child=$!
    printf '%s\n' "$core_child" > "$GH_RUN/core.pid"
    if [ -s "$trial_file" ]; then
        (
            read -r stage < "$trial_file" || exit 1
            case "$stage" in "$GH_DIR/bin/.ghosthand-core-update-"*) ;; *) exit 1 ;; esac
            [ "$(dirname "$stage")" = "$GH_DIR/bin" ] || exit 1
            [ -s "$stage/deadline" ] || printf '%s\n' "$(( $(date +%s) + 300 ))" > "$stage/deadline"
            read -r deadline < "$stage/deadline"
            while [ ! -f "$stage/ready" ] && [ "$(date +%s)" -lt "$deadline" ]; do sleep 1; done
            if [ -f "$stage/ready" ]; then
                log_line "Core update accepted"
            elif [ -f "$previous" ]; then
                actual=$(sha256sum "$GH_CORE") || exit 1
                if [ "${actual%% *}" = "$(cat "$stage/expected")" ]; then
                    log_line "Core update timed out, rolling back"
                    mv -f "$previous" "$GH_CORE" || exit 1
                    rollback=1
                else
                    log_line "Core trial superseded by a different installation"
                fi
            fi
            rm -f "$trial_file"
            rm -rf "$stage"
            if [ "$rollback" = 1 ]; then kill -TERM "$core_child" 2>/dev/null; fi
        ) &
        watch_child=$!
    fi
    wait "$core_child"
    result=$?
    core_child=
    rm -f "$GH_RUN/core.pid"
    if [ -n "$watch_child" ]; then
        stop_child "$watch_child"
        wait "$watch_child" 2>/dev/null
        watch_child=
    fi
    [ "$result" -ne 0 ] || { attempt=0; continue; }
    [ "$(( $(date +%s) - started ))" -lt 120 ] || attempt=0
    case "$attempt" in 0) delay=3;; 1) delay=6;; 2) delay=15;; *) delay=30;; esac
    [ "$attempt" -ge 3 ] || attempt=$((attempt + 1))
    log_line "Core exited with code $result. Restart in ${delay}s."
    sleep "$delay"
done
