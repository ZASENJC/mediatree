#!/bin/sh
# Runs the tests that mount file systems, in a user and mount namespace of their own. Needs
# Linux, but no root. Exits with 77 where the system does not allow such namespaces; Ubuntu
# does after `sysctl kernel.apparmor_restrict_unprivileged_userns=0`.
set -eu

if [ "${1:-}" != inside ]; then
    if ! unshare --user --map-root-user --mount mount -t tmpfs tmpfs /mnt 2>/dev/null; then
        echo "SKIPPED: this system does not let users mount file systems in a namespace" >&2
        exit 77
    fi
    cd "$(dirname "$0")/.."
    cargo test -p scan --lib --test real_mounts --no-run
    cargo build -p storaged -p scan --bins
    exec unshare --user --map-root-user --mount "$PWD/tests/real_mounts.sh" inside
fi

# Here / belongs to nobody, and then modules do not trust their sockets. So the tests get a
# root folder of their own.
mount -t tmpfs tmpfs /mnt
for entry in /*; do
    if [ -L "$entry" ]; then
        ln -s "$(readlink "$entry")" "/mnt$entry"
    elif [ -d "$entry" ] && [ "$entry" != /mnt ] && [ "$entry" != /tmp ]; then
        mkdir "/mnt$entry"
        mount --rbind "$entry" "/mnt$entry"
    fi
done
mkdir -m 755 /mnt/tmp
export TMPDIR=/tmp PATH="$PATH:/usr/sbin:/sbin"
exec chroot /mnt sh -c 'cd "$1" && cargo test -p scan --lib --test real_mounts -- --ignored real_mounts' sh "$PWD"
