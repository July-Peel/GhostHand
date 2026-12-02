#!/system/bin/sh

MODDIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd) || exit 1
. "$MODDIR/module_common.sh" || exit 1
if core_pid; then
    kill -HUP "$gh_pid" && printf '%s\n' 'GhostHand Core is restarting.'
elif service_pid; then
    printf '%s\n' 'GhostHand supervisor is running. Check pairing in the APK.'
else
    nohup /system/bin/sh "$MODDIR/service.sh" </dev/null >/dev/null 2>&1 &
    printf '%s\n' 'GhostHand supervisor is starting.'
fi
[ ! -r "$GH_RUN/status.json" ] || cat "$GH_RUN/status.json"
