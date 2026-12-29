#!/system/bin/sh

umask 077
MODDIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd) || exit 1
. "$MODDIR/module_common.sh" || exit 1
[ "$(id -u)" = 0 ] || exit 1
export PATH="/system/bin:/system/xbin:/vendor/bin:$PATH"
export HOME="$GH_DIR" TMPDIR="$GH_DIR/tmp" SHELL=/system/bin/sh

trial_file=$GH_RUN/core-trial
previous=$GH_CORE.prev

valid_stage() {
    op=${stage##*-}
    [ "${#op}" = 26 ] || return 1
    case "$op" in *[!0123456789ABCDEFGHJKMNPQRSTVWXYZ]*) return 1 ;; esac
    [ "$stage" = "$GH_DIR/bin/.ghosthand-core-update-$op" ] &&
        [ -d "$stage" ] && [ ! -L "$stage" ] &&
        [ -f "$stage/expected" ] && [ ! -L "$stage/expected" ]
}

if [ "$1" = "--apply-update" ]; then
    stage=$2
    valid_stage && [ -f "$stage/ghosthand-core" ] && [ ! -L "$stage/ghosthand-core" ] || exit 1
    service_pid && core_pid && [ "$gh_pid" = "$3" ] || exit 1
    [ ! -e "$trial_file" ] && [ ! -e "$stage/ready" ] || exit 1
    actual=$(sha256sum "$stage/ghosthand-core") || exit 1
    target=${actual%% *}
    [ "$target" = "$(cat "$stage/expected")" ] || exit 1
    [ "$("$stage/ghosthand-core" --check-core-update android)" = core-binary ] || exit 1
    old=$(sha256sum "$GH_CORE") || exit 1
    running=$(sha256sum "/proc/$3/exe") || exit 1
    [ "${running%% *}" = "${old%% *}" ] && [ "$target" != "${old%% *}" ] || exit 1
    cp "$GH_CORE" "$previous.new" &&
        chmod 0700 "$previous.new" &&
        mv -f "$previous.new" "$previous" || exit 1
    printf '%s %s %s\n' "$op" "$target" "${old%% *}" > "$GH_RUN/core-record.new" &&
        mv -f "$GH_RUN/core-record.new" "$GH_RUN/core-record" &&
        rm -f "$GH_RUN/core-rollback" || exit 1
    printf '%s\n' "$(( $(date +%s) + 300 ))" > "$stage/deadline" &&
        printf '%s\n' "$stage" > "$trial_file.new" &&
        mv -f "$trial_file.new" "$trial_file" || exit 1
    if ! mv -f "$stage/ghosthand-core" "$GH_CORE"; then
        rm -f "$trial_file"
        exit 1
    fi
    log_line "Core update staged"
    [ "$4" = "--defer-restart" ] && exit 0
    kill -TERM "$3" || exit 1
    exit 0
fi

# Also called synchronously before starting each child. A candidate that
# immediately crashes must not outrun the timeout watcher on every restart.
settle_trial() {
    [ -s "$trial_file" ] || return 0
    read -r stage < "$trial_file" && valid_stage || return 1
    read -r record_id target fallback < "$GH_RUN/core-record" || return 1
    [ "$record_id" = "$op" ] && [ "$target" = "$(cat "$stage/expected")" ] || return 1
    read -r deadline < "$stage/deadline" || deadline=0
    case "$deadline" in ''|*[!0-9]*) deadline=0 ;; esac
    if [ ! -f "$stage/ready" ]; then
        [ "$(date +%s)" -ge "$deadline" ] || return 0
        # Race the Core's exclusive empty-file creation. Only one can win.
        ln "$stage/expected" "$stage/ready" 2>/dev/null || [ -f "$stage/ready" ] || return 1
    fi
    [ ! -L "$stage/ready" ] || return 1
    if [ ! -s "$stage/ready" ]; then
        log_line "Core update accepted"
    else
        actual=$(sha256sum "$GH_CORE") || return 1
        if [ "${actual%% *}" = "$target" ]; then
            saved=$(sha256sum "$previous") || return 1
            [ "${saved%% *}" = "$fallback" ] || return 1
            log_line "Core update timed out, rolling back"
            mv -f "$previous" "$GH_CORE" || return 1
        elif [ "${actual%% *}" != "$fallback" ]; then
            log_line "Core trial superseded by a different installation"
            rm -f "$trial_file"
            return 0
        fi
        printf '%s\n' "$op" > "$GH_RUN/core-rollback.new" &&
            mv -f "$GH_RUN/core-rollback.new" "$GH_RUN/core-rollback" || return 1
        rollback=1
    fi
    rm -f "$trial_file" || return 1
    rm -f "$stage/ready" "$stage/deadline" "$stage/expected"
    rmdir "$stage" 2>/dev/null || :
}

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
    settle_trial || log_line "Unable to settle Core trial"
    started=$(date +%s)
    "$GH_CORE" --service --config "$GH_DIR/config.json" </dev/null >>"$GH_LOG" 2>&1 &
    core_child=$!
    printf '%s\n' "$core_child" > "$GH_RUN/core.pid"
    if [ -s "$trial_file" ]; then
        (
            rollback=0
            while [ -s "$trial_file" ]; do
                settle_trial || { log_line "Core trial check failed"; exit 1; }
                [ -s "$trial_file" ] || break
                sleep 1
            done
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
