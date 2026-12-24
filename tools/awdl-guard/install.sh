#!/bin/bash
# sudo ./install.sh              install and start
# sudo ./install.sh --uninstall  stop, bring AWDL back, remove everything
set -euo pipefail
PATH=/usr/bin:/bin:/usr/sbin:/sbin
export PATH
cd "$(dirname "$0")"

LABEL=com.opendisplay.awdl-guard
PROGRAM=/Library/PrivilegedHelperTools/$LABEL
PLIST=/Library/LaunchDaemons/$LABEL.plist

[ "$(id -u)" = 0 ] || { echo "Run it with sudo: sudo $0 ${*:-}" >&2; exit 1; }

stop() {
    launchctl bootout "system/$LABEL" 2>/dev/null || true
    # bootout returns before the job has gone.
    for _ in 1 2 3 4 5 6 7 8 9 10; do
        launchctl print "system/$LABEL" >/dev/null 2>&1 || break
        sleep 0.5
    done
    ifconfig awdl0 up
    rm -f "/var/run/$LABEL.down"
}

if [ "${1:-}" = --uninstall ]; then
    stop
    rm -f "$PROGRAM" "$PLIST" /var/log/opendisplay-awdl-guard.log
    echo "Removed. AirDrop, Handoff and Universal Control work as before."
    exit 0
fi

stop
install -d -o root -g wheel -m 1755 /Library/PrivilegedHelperTools
# Root owns the copy that runs, so editing the repository cannot change it.
install -o root -g wheel -m 755 awdl-guard.sh "$PROGRAM"
install -o root -g wheel -m 644 $LABEL.plist "$PLIST"
launchctl enable "system/$LABEL"
launchctl bootstrap system "$PLIST"
echo "Installed. While an iPad streams over the network, AirDrop, Handoff and Universal Control are off."
echo "Log: /var/log/opendisplay-awdl-guard.log"
