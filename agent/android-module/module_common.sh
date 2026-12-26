#!/system/bin/sh

GH_DIR=/data/adb/ghosthand
GH_CORE=$GH_DIR/bin/ghosthand-core
GH_RUN=$GH_DIR/run
GH_LOG=$GH_DIR/logs/service.log
GH_PACKAGE=com.ghosthand.agent

read_pid() {
    [ -r "$1" ] && read -r gh_pid < "$1" || return 1
    case "$gh_pid" in ''|*[!0-9]*) return 1 ;; esac
    [ "$gh_pid" -gt 1 ] && kill -0 "$gh_pid" 2>/dev/null
}

core_pid() {
    read_pid "$GH_RUN/core.pid" || return 1
    case "$(readlink "/proc/$gh_pid/exe" 2>/dev/null)" in
        "$GH_CORE"|"$GH_CORE (deleted)") return 0 ;;
        *) return 1 ;;
    esac
}

service_pid() {
    read_pid "$GH_RUN/service.pid" || return 1
    tr '\000' '\n' < "/proc/$gh_pid/cmdline" 2>/dev/null |
        grep -Eq '^/data/adb/(modules(_update)?/ghosthand|ghosthand/module)/service[.]sh$'
}

stop_child() {
    [ -n "$1" ] || return 0
    target=$1
    child_stat=$(cat "/proc/$target/stat" 2>/dev/null) || return 0
    set -- ${child_stat##*) }
    [ "$2" = "$$" ] && kill -TERM "$target" 2>/dev/null
}

log_line() {
    printf '%s %s\n' "$(date -u '+%Y-%m-%dT%H:%M:%SZ')" "$*" >> "$GH_LOG"
}

rotate_log() {
    [ -f "$GH_LOG" ] || return 0
    [ "$(wc -c < "$GH_LOG")" -lt 1048576 ] || mv -f "$GH_LOG" "$GH_LOG.1"
}
