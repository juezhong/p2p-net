#!/usr/bin/env bash
# p2p-net Linux 真机验收辅助脚本（x86_64）
#
# 用法：
#   ./acceptance-linux.sh help
#   ./acceptance-linux.sh install
#   ./acceptance-linux.sh baseline
#
# 环境变量：EV（证据目录）、P2P（二进制）、PEER（对端虚拟 IP）、
#           BIND（本机虚拟 IP）、PORT、TUN
set -euo pipefail

EV="${EV:-$HOME/p2p-evidence}"
P2P="${P2P:-p2p-net}"
PEER="${PEER:-10.77.0.1}"
BIND="${BIND:-10.77.0.2}"
PORT="${PORT:-12345}"
TUN="${TUN:-p2pnet0}"

mkdir -p "$EV"
fails=0

ok() {
    local name="$1" passed="$2" detail="${3:-}"
    if [ "$passed" = 1 ]; then
        echo "[PASS] $name $detail"
    else
        echo "[FAIL] $name $detail"
        fails=$((fails + 1))
    fi
}
info() { echo "[INFO] $*"; }

step_install() {
    local version="v0.1.0"
    local asset="p2p-net-${version}-linux-x86_64-musl"
    local base="https://github.com/juezhong/p2p-net/releases/download/${version}"
    cd "$EV"
    curl -fLO "${base}/${asset}"
    curl -fLO "${base}/SHA256SUMS"
    sha256sum -c SHA256SUMS --ignore-missing
    chmod +x "$asset"
    sudo install -m 0755 "$asset" /usr/local/bin/p2p-net
    p2p-net --version
}

step_baseline() {
    { uname -a; echo; "$P2P" --version; } | tee "$EV/linux-version.txt"
    ip -4 addr show > "$EV/addr-before.txt"
    ip -4 route show > "$EV/route-before.txt"
    ip -4 rule show > "$EV/rule-before.txt"
    ip link show > "$EV/link-before.txt"
    ok "baseline captured" 1 "$EV"
}

step_verify_tun() {
    if ! ip link show "$TUN" >/dev/null 2>&1; then
        ok "TUN $TUN exists" 0 "not found - did the engine start?"
        return
    fi
    ok "TUN $TUN exists" 1
    local flags mtu addresses up
    # tun 的 operstate 常为 UNKNOWN，用 IFF_UP 位判断（0x1）。
    flags=$(cat "/sys/class/net/$TUN/flags" 2>/dev/null || echo 0)
    if (( flags & 0x1 )); then up=1; else up=0; fi
    ok "TUN is up" "$up" "flags=$flags"

    mtu=$(cat "/sys/class/net/$TUN/mtu" 2>/dev/null || echo "")
    ok "MTU 1160" "$([ "$mtu" = 1160 ] && echo 1 || echo 0)" "mtu=$mtu"

    addresses=$(ip -4 -o addr show dev "$TUN" | awk '{print $4}' | paste -sd, -)
    ok "address $BIND/24" "$(printf '%s' "$addresses" | grep -q "^${BIND}/24" && echo 1 || echo 0)" "got=$addresses"

    ip -4 route show dev "$TUN" | tee "$EV/linux-tun-route.txt"
    ok "on-link 10.77.0.0/24 route" "$(grep -q '^10\.77\.0\.0/24' "$EV/linux-tun-route.txt" && echo 1 || echo 0)"
    if grep -q '^default' "$EV/linux-tun-route.txt"; then
        ok "no default route on tun" 0
    else
        ok "no default route on tun" 1
    fi
    ip -4 addr show dev "$TUN" > "$EV/linux-tun-addr.txt"
    ip link show "$TUN" > "$EV/linux-tun-link.txt"
}

step_ping() {
    if ping -c 10 "$PEER" | tee "$EV/ping.txt"; then
        ok "ping $PEER x10" 1
    else
        ok "ping $PEER x10" 0
    fi
}

step_http_server() {
    info "listening http://$BIND:$PORT - run on Windows: acceptance-windows.ps1 tcp-client"
    python3 -m http.server "$PORT" --bind "$BIND"
}

step_tcp_send() {
    python3 - "$PEER" "$PORT" <<'PY'
import socket
import sys

host, port = sys.argv[1], int(sys.argv[2])
with socket.create_connection((host, port), timeout=10) as sock:
    sock.sendall(b"hello-tcp-from-linux")
print(f"sent 20 bytes to {host}:{port}")
PY
    ok "TCP send ${PEER}:${PORT}" 1
}

step_udp_recv() {
    info "listening UDP $BIND:$PORT - run on Windows: acceptance-windows.ps1 udp-send"
    python3 - "$BIND" "$PORT" <<'PY'
import socket
import sys

bind, port = sys.argv[1], int(sys.argv[2])
sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
sock.bind((bind, port))
data, addr = sock.recvfrom(2048)
print(f"received from {addr}: {data!r}")
PY
    ok "UDP receive" 1
}

step_udp_send() {
    python3 - "$PEER" "$PORT" <<'PY'
import socket
import sys

host, port = sys.argv[1], int(sys.argv[2])
sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
sock.sendto(b"hello-udp-from-linux", (host, port))
print(f"sent to {host}:{port}")
PY
    ok "UDP send ${PEER}:${PORT}" 1
}

step_mtu() {
    if ! ip link show "$TUN" >/dev/null 2>&1; then
        ok "TUN $TUN exists" 0 "not found"
        return
    fi
    local mtu
    mtu=$(cat "/sys/class/net/$TUN/mtu")
    ok "MTU readback 1160" "$([ "$mtu" = 1160 ] && echo 1 || echo 0)" "mtu=$mtu"
    ip link show "$TUN" | tee "$EV/linux-mtu.txt"

    if ! ping -M do -c 1 127.0.0.1 >/dev/null 2>&1; then
        ok "DF ping supported" 0 "this ping lacks -M do; install iputils-ping and rerun"
        return
    fi

    if ping -M do -s 1100 -c 3 "$PEER" 2>&1 | tee "$EV/mtu-1100.txt"; then
        ok "DF ping 1100 bytes passes" 1
    else
        ok "DF ping 1100 bytes passes" 0
    fi

    if ping -M do -s 1400 -c 1 "$PEER" > "$EV/mtu-1400.txt" 2>&1; then
        ok "1400 bytes rejected (expected)" 0 "unexpected success"
        cat "$EV/mtu-1400.txt"
    else
        ok "1400 bytes rejected (expected)" 1
    fi
}

step_after_stop() {
    if ip link show "$TUN" >/dev/null 2>&1; then
        ok "TUN $TUN gone" 0
    else
        ok "TUN $TUN gone" 1
    fi
    if ip -4 addr show | grep -q '10\.77\.'; then
        ok "10.77.* address gone" 0
    else
        ok "10.77.* address gone" 1
    fi
    if pgrep -x "$(basename "$P2P")" >/dev/null 2>&1; then
        ok "engine exited" 0
    else
        ok "engine exited" 1
    fi

    ip -4 addr show > "$EV/addr-after.txt"
    ip -4 route show > "$EV/route-after.txt"
    if diff -u "$EV/addr-before.txt" "$EV/addr-after.txt" > "$EV/addr-diff.txt"; then
        ok "addresses unchanged vs baseline" 1
    else
        ok "addresses unchanged vs baseline" 0 "see addr-diff.txt"
    fi
    if diff -u "$EV/route-before.txt" "$EV/route-after.txt" > "$EV/route-diff.txt"; then
        ok "routes unchanged vs baseline" 1
    else
        ok "routes unchanged vs baseline" 0 "see route-diff.txt"
    fi
}

step_kill_engine() {
    local pids
    pids=$(pgrep -x "$(basename "$P2P")" || true)
    if [ -z "$pids" ]; then
        info "engine is not running"
        return
    fi
    info "killing engine pid(s): $pids"
    # shellcheck disable=SC2086
    sudo kill -9 $pids
    sleep 2
    if pgrep -x "$(basename "$P2P")" >/dev/null 2>&1; then
        ok "engine killed" 0 "still running"
    else
        ok "engine killed" 1
    fi
    info "Now watch the Windows peer row: Reconnecting ~30 s, Failed ~60 s."
}

step_reset_config() {
    if pgrep -x "$(basename "$P2P")" >/dev/null 2>&1; then
        ok "engine stopped" 0 "stop the engine first"
        return
    fi
    local dir="$HOME/.config/p2p-net"
    if [ -d "$dir" ]; then
        local backup="${dir}.bak-$(date +%Y%m%d-%H%M%S)"
        mv "$dir" "$backup"
        info "moved $dir -> $backup"
    fi
    ok "config reset" 1
}

show_help() {
    cat <<'EOF'
p2p-net Linux 验收脚本

用法: ./acceptance-linux.sh <步骤> [--Port N]

阶段一 连接前:
  install                  下载并校验 v0.1.0 官方 musl 包，安装到 /usr/local/bin
  baseline                 记录 uname/版本/地址/路由/规则基线
  verify-tun               启动引擎后检查 TUN、10.77 地址、/24 路由、MTU 1160
阶段二 连接中:
  ping                      ping 对端 10 次
  http-server               监听 http://10.77.0.2:12345，等 Windows tcp-client
  tcp-send                  Linux → Windows 发一段 TCP 数据（Windows 先 tcp-listen）
  udp-recv                  监听 UDP 10.77.0.2:12345，等 Windows udp-send
  udp-send                  Linux → Windows 发 UDP（Windows 先 udp-recv）
  mtu                       读回 MTU，1100 应通、1400 应拒绝
阶段三 连接后:
  after-stop                停止引擎后检查 TUN/地址清理，地址与路由和基线对比
  kill-engine               强杀引擎，制造 30 s/60 s 重连窗口
  reset-config              切换场景前备份并移走 ~/.config/p2p-net

环境变量:
  EV=~/p2p-evidence  P2P=p2p-net  PEER=10.77.0.1
  BIND=10.77.0.2     PORT=12345   TUN=p2pnet0

默认值是场景 A：Windows 创建网络（10.77.0.1），Linux 加入（10.77.0.2）。
此时 BIND=10.77.0.2 是 Linux 自己，PEER=10.77.0.1 是 Windows。

场景 B（Linux 创建 10.77.0.1，Windows 加入 10.77.0.2）必须先覆盖：
  export BIND=10.77.0.1 PEER=10.77.0.2
然后本脚本所有数据面命令都不用再改。
EOF
}

command="${1:-help}"
shift || true
# 允许 --Port N / --port N
while [ $# -gt 0 ]; do
    case "$1" in
        --Port|--port) PORT="${2:?missing port value}"; shift 2 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

case "$command" in
    help)          show_help ;;
    install)       step_install ;;
    baseline)      step_baseline ;;
    verify-tun)    step_verify_tun ;;
    ping)          step_ping ;;
    http-server)   step_http_server ;;
    tcp-send)      step_tcp_send ;;
    udp-recv)      step_udp_recv ;;
    udp-send)      step_udp_send ;;
    mtu)           step_mtu ;;
    after-stop)    step_after_stop ;;
    kill-engine)   step_kill_engine ;;
    reset-config)  step_reset_config ;;
    *) echo "unknown step: $command (try help)" >&2; exit 2 ;;
esac

if [ "$fails" -gt 0 ]; then
    echo
    echo "$fails check(s) FAILED"
    exit 1
fi
echo
echo "All checks passed"
