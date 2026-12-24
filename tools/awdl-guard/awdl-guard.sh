#!/bin/bash
# Keeps AWDL (Apple's peer-to-peer WiFi: AirDrop, Handoff, Universal Control)
# down while this Mac streams to a receiver over the network, and brings it
# back afterwards. AWDL makes the WiFi radio leave the access point's channel
# about twice a second, which stalls the stream for 60-90 ms each time.
#
# Runs as root from launchd. It takes no input from any other process: the
# only trigger is an established TCP connection to port 9000 of another host.
# A stream over USB makes no such connection, so AWDL stays up for it.
PATH=/usr/bin:/bin:/usr/sbin:/sbin
export PATH LC_ALL=C

INTERFACE=awdl0
STATE=/var/run/com.opendisplay.awdl-guard.down   # exists while AWDL is down because of us
GRACE=15                                         # seconds a stream may be gone before AWDL returns

log() { echo "$(date '+%F %T') $*"; }

streaming() {
    netstat -anW -p tcp | awk '
        $6 == "ESTABLISHED" && $5 ~ /[.]9000$/ && $5 !~ /^(127[.]|::1[.]|localhost[.])/ { found = 1 }
        END { exit !found }'
}

is_up() { ifconfig "$INTERFACE" 2>/dev/null | head -1 | grep -q '[<,]UP[,>]'; }

restore() {
    [ -e "$STATE" ] || return 0
    ifconfig "$INTERFACE" up && rm -f "$STATE" && log "$INTERFACE up again"
}

trap 'restore; exit 0' TERM INT HUP

log "started"
active=0
last_seen=0
downs=0
while :; do
    if streaming; then
        last_seen=$SECONDS
        if [ "$active" = 0 ]; then active=1; downs=0; log "stream started"; fi
        # macOS brings the interface back whenever a service asks for it.
        if is_up; then
            touch "$STATE"
            if ifconfig "$INTERFACE" down; then
                downs=$((downs + 1))
                log "$INTERFACE down (#$downs)"
            else
                log "could not take $INTERFACE down"
            fi
        fi
    elif [ "$active" = 0 ]; then
        restore   # left over from a run that was killed
    elif [ $((SECONDS - last_seen)) -ge "$GRACE" ]; then
        active=0
        log "stream ended"
        restore
    fi
    # `wait` lets the trap run at once instead of after the sleep.
    sleep "$([ "$active" = 1 ] && echo 1 || echo 3)" & wait $!
done
