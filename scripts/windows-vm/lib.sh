# Shared settings and helpers for the Windows VM scripts (sourced, not run).
# See CONTRIBUTOR.md, "Testing on Windows".
#
# Everything the VM needs lives outside the repo, in $HAL_WINVM_DIR:
#   downloads/          the Windows and virtio-win ISOs, OpenSSH and Git installers
#   disk.qcow2          the VM's disk (sparse)
#   efivars.fd          its UEFI variables
#   id_ed25519[.pub]    the SSH key the Mac logs in with
#   password            the VM user's generated password
#   known_hosts         the VM's host key
#   qemu.pid, monitor.sock, qemu.log   while it runs

VM_DIR=${HAL_WINVM_DIR:-$HOME/.local/share/hal-windows-vm}
VM_SSH_PORT=${HAL_WINVM_SSH_PORT:-2222}
# VNC display number, on 127.0.0.1 only (5900 + n). Empty turns VNC off.
VM_VNC=${HAL_WINVM_VNC-5}
VM_CPUS=${HAL_WINVM_CPUS:-6}
VM_MEM=${HAL_WINVM_MEM:-12G}
VM_DISK_SIZE=${HAL_WINVM_DISK:-80G}
VM_USER=hal
# The folder `deploy` copies into, inside the VM.
VM_DEPLOY_DIR='C:\hal\deploy'

QEMU=${QEMU:-qemu-system-aarch64}
EDK2_CODE=${HAL_WINVM_EDK2:-$(brew --prefix qemu 2>/dev/null || echo /opt/homebrew)/share/qemu/edk2-aarch64-code.fd}

die() {
    echo "windows-vm: $*" >&2
    exit 1
}

say() {
    echo "windows-vm: $*" >&2
}

vm_pid() {
    [ -f "$VM_DIR/qemu.pid" ] || return 1
    pid=$(cat "$VM_DIR/qemu.pid" 2>/dev/null) || return 1
    [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null || return 1
    # A stale pid file can name an unrelated process by now.
    ps -p "$pid" -o comm= | grep -q qemu || return 1
    echo "$pid"
}

vm_running() {
    vm_pid >/dev/null
}

vm_exists() {
    [ -f "$VM_DIR/disk.qcow2" ] && [ -f "$VM_DIR/created" ]
}

# Sends one HMP command to the QEMU monitor and prints the reply.
monitor() {
    [ -S "$VM_DIR/monitor.sock" ] || die "no monitor socket: is the VM running?"
    # The reply is echoed back after the command; nc closes once input ends
    # and the monitor has had a moment to answer.
    { printf '%s\n' "$*"; sleep 1; } | nc -U "$VM_DIR/monitor.sock" 2>/dev/null |
        tr -d '\r' | sed -e 's/\x1b\[[0-9;]*[A-Za-z]//g' -e '/^QEMU .* monitor/d' -e '/^(qemu)/d'
}

ssh_opts() {
    echo "-i $VM_DIR/id_ed25519 -p $VM_SSH_PORT -o IdentitiesOnly=yes \
-o StrictHostKeyChecking=accept-new -o UserKnownHostsFile=$VM_DIR/known_hosts \
-o ConnectTimeout=5 -o ServerAliveInterval=15 -o LogLevel=ERROR"
}

# Runs a command in the VM (cmd.exe is the remote shell).
vm_ssh() {
    # shellcheck disable=SC2046
    ssh $(ssh_opts) "$VM_USER@127.0.0.1" "$@"
}

# Starts QEMU in the background. Extra arguments (install media) are appended.
qemu_start() {
    [ -f "$EDK2_CODE" ] || die "UEFI firmware not found at $EDK2_CODE (brew install qemu)"
    vnc="none"
    [ -n "$VM_VNC" ] && vnc="127.0.0.1:$VM_VNC"
    rm -f "$VM_DIR/monitor.sock"
    "$QEMU" \
        -name hal-windows-vm \
        -machine virt -accel hvf -cpu host \
        -smp "$VM_CPUS" -m "$VM_MEM" \
        -drive "if=pflash,format=raw,readonly=on,file=$EDK2_CODE" \
        -drive "if=pflash,format=raw,file=$VM_DIR/efivars.fd" \
        -device ramfb \
        -device qemu-xhci -device usb-kbd -device usb-tablet \
        -drive "if=none,id=disk0,format=qcow2,discard=unmap,file=$VM_DIR/disk.qcow2" \
        -device nvme,drive=disk0,serial=halwinvm0,bootindex=1 \
        -netdev "user,id=net0,hostfwd=tcp:127.0.0.1:$VM_SSH_PORT-:22" \
        -device virtio-net-pci,netdev=net0 \
        -monitor "unix:$VM_DIR/monitor.sock,server,nowait" \
        -display none -vnc "$vnc" \
        -daemonize -pidfile "$VM_DIR/qemu.pid" \
        -D "$VM_DIR/qemu.log" \
        "$@"
}

# Waits up to $1 seconds for SSH to answer.
wait_ssh() {
    deadline=$(($(date +%s) + $1))
    while [ "$(date +%s)" -lt "$deadline" ]; do
        vm_running || die "the VM stopped (see $VM_DIR/qemu.log)"
        if vm_ssh -o BatchMode=yes exit 0 >/dev/null 2>&1; then
            return 0
        fi
        sleep 5
    done
    return 1
}
