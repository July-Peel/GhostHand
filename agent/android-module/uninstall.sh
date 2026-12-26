#!/system/bin/sh

MODDIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd) || exit 1
. "$MODDIR/module_common.sh" || exit 1
[ "$(id -u)" = 0 ] || exit 1
if [ "$1" = "--wait" ]; then
    read -r action && [ "$action" = uninstall ] || exit 1
    for dir in /data/adb/modules/ghosthand /data/adb/modules_update/ghosthand; do
        [ ! -d "$dir" ] || touch "$dir/remove"
    done
fi
if service_pid; then kill -TERM "$gh_pid" 2>/dev/null; fi
if core_pid; then kill -TERM "$gh_pid" 2>/dev/null; fi
am stopservice --user 0 -n "$GH_PACKAGE/.service.KeepAliveForegroundService" >/dev/null 2>&1
if [ "$1" = "--wait" ] || [ "$1" = "--remove-apk" ]; then
    pm uninstall --user 0 "$GH_PACKAGE" >/dev/null 2>&1
else
    enabled=$(settings --user 0 get secure enabled_accessibility_services 2>/dev/null)
    cleaned=$(printf '%s\n' "$enabled" | tr ':' '\n' |
        grep -v -x -F -e "$GH_PACKAGE/.service.GhostHandAccessibilityService"             -e "$GH_PACKAGE/$GH_PACKAGE.service.GhostHandAccessibilityService" |
        paste -sd ':' -)
    [ "$cleaned" = "$enabled" ] ||
        settings --user 0 put secure enabled_accessibility_services "$cleaned"
    rm -f "/data/user_de/0/$GH_PACKAGE/ghosthand-ipc.json"
fi
rm -rf /data/adb/ghosthand
