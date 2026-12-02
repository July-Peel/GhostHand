#!/system/bin/sh

[ "$BOOTMODE" = true ] || abort "Install GhostHand from your root manager on a running device."
[ "$(getprop ro.product.cpu.abi)" = "arm64-v8a" ] || abort "GhostHand requires arm64-v8a."
[ "$(getprop ro.build.version.sdk)" -ge 28 ] || abort "GhostHand requires Android 9 or later."

GH_DIR=/data/adb/ghosthand
umask 077
mkdir -p "$GH_DIR/bin" "$GH_DIR/tmp" "$GH_DIR/run" "$GH_DIR/logs" "$GH_DIR/module" ||
    abort "Cannot create GhostHand runtime directories."
chmod 700 "$GH_DIR" "$GH_DIR/bin" "$GH_DIR/tmp" "$GH_DIR/run" "$GH_DIR/logs" "$GH_DIR/module"
[ -f "$MODPATH/bin/ghosthand-core" ] || abort "Missing GhostHand ARM64 Core."
chmod 0755 "$MODPATH/bin/ghosthand-core"
for script in service.sh action.sh uninstall.sh module_common.sh; do
    chmod 0755 "$MODPATH/$script" || abort "Cannot set script permissions."
    cp "$MODPATH/$script" "$GH_DIR/module/$script.new" &&
        mv -f "$GH_DIR/module/$script.new" "$GH_DIR/module/$script" ||
        abort "Cannot stage $script."
done
if [ ! -x "$GH_DIR/bin/ghosthand-core" ]; then
    cp "$MODPATH/bin/ghosthand-core" "$GH_DIR/bin/ghosthand-core.new" &&
        chmod 0700 "$GH_DIR/bin/ghosthand-core.new" &&
        mv -f "$GH_DIR/bin/ghosthand-core.new" "$GH_DIR/bin/ghosthand-core" ||
        abort "Cannot install GhostHand Core."
fi
ui_print "- GhostHand Core installed. Pair the device in the APK."
