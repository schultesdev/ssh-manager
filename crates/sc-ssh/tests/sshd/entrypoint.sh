#!/bin/sh
# Starts sshd plus an echo service on 127.0.0.1:7000 (target for forwardings).
set -e
ssh-keygen -A >/dev/null
if [ -n "$AUTHORIZED_KEY" ]; then
    mkdir -p /home/tester/.ssh
    printf '%s\n' "$AUTHORIZED_KEY" > /home/tester/.ssh/authorized_keys
    chmod 700 /home/tester/.ssh
    chmod 600 /home/tester/.ssh/authorized_keys
    chown -R tester /home/tester/.ssh
fi
socat TCP-LISTEN:7000,bind=127.0.0.1,fork,reuseaddr EXEC:/bin/cat &
exec /usr/sbin/sshd -D -e
