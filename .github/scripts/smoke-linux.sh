#!/usr/bin/env bash
# Linux daemon end-to-end smoke test. Runs as an unprivileged user and does not
# require a graphical environment or external speed-test nodes.
set -euo pipefail

BIN_INPUT="${1:-${T5D_BIN:-target/release/t5d}}"
WEB_PORT="${SMOKE_WEB_PORT:-10110}"
PROXY_PORT="${SMOKE_PROXY_PORT:-18081}"

for port in "$WEB_PORT" "$PROXY_PORT"; do
  if ! [[ "$port" =~ ^[0-9]+$ ]] || (( port < 1024 || port > 65535 )); then
    echo "::error::端口超出允许范围: $port" >&2
    exit 2
  fi
done
if [[ "$WEB_PORT" == "$PROXY_PORT" ]]; then
  echo "::error::Web 端口与代理端口不能相同: $WEB_PORT" >&2
  exit 2
fi

if [[ ! -f "$BIN_INPUT" ]]; then
  echo "::error::找不到 t5d 二进制: $BIN_INPUT" >&2
  exit 2
fi
BIN="$(cd "$(dirname "$BIN_INPUT")" && pwd)/$(basename "$BIN_INPUT")"
if [[ ! -x "$BIN" ]]; then
  echo "::error::二进制不可执行: $BIN" >&2
  exit 2
fi

if command -v python3 >/dev/null 2>&1; then
  PY=python3
elif command -v python >/dev/null 2>&1; then
  PY=python
else
  echo "::error::需要 Python（仅使用标准库解析 JSON）" >&2
  exit 2
fi

TMP_ROOT="${RUNNER_TEMP:-${TMPDIR:-/tmp}}"
mkdir -p "$TMP_ROOT"
WORK_DIR="$(mktemp -d "$TMP_ROOT/t5d-smoke.XXXXXX")"
CONFIG="$WORK_DIR/config.toml"
STDOUT_LOG="$WORK_DIR/stdout.log"
BASE="http://127.0.0.1:$WEB_PORT"
NEW_PASSWORD="CI-Smoke-Passw0rd-9x7y"
T5_SECRET="ci-local-t5-secret-7f3a9c2e"

PID=""
BH_PID=""
BENCH_PID=""
SSE_TRIGGER_PID=""
CONFLICT_PID=""

process_running() {
  local target_pid="$1" stat_line
  [[ -n "$target_pid" ]] || return 1
  kill -0 "$target_pid" 2>/dev/null || return 1
  if [[ -r "/proc/$target_pid/stat" ]]; then
    stat_line="$(cat "/proc/$target_pid/stat" 2>/dev/null || true)"
    [[ "$stat_line" == *") Z "* ]] && return 1
  fi
  return 0
}

write_redacted_log() {
  if [[ -f "$STDOUT_LOG" ]]; then
    "$PY" - "$STDOUT_LOG" "$WORK_DIR/daemon-redacted.log" <<'PY' >/dev/null 2>&1 || true
import pathlib
import re
import sys

src, dst = sys.argv[1], sys.argv[2]
text = pathlib.Path(src).read_text(encoding="utf-8", errors="replace")
text = re.sub(r"(初始密码\s*[:：]\s*)\S+", r"\g<1><redacted>", text)
text = re.sub(r"((?:initial|random)\s+password\s*[:=]\s*)\S+", r"\g<1><redacted>", text, flags=re.I)
text = re.sub(r"(\bpassword=)\S+", r"\g<1><redacted>", text)
pathlib.Path(dst).write_text(text, encoding="utf-8")
PY
  fi
}

cleanup() {
  local rc=$?
  local target_pid
  trap - EXIT INT TERM
  set +e

  # Stop test client/server helpers first, then the daemon if the test failed early.
  for target_pid in "$CONFLICT_PID" "$SSE_TRIGGER_PID" "$BENCH_PID" "$BH_PID"; do
    if process_running "$target_pid"; then
      kill -TERM "$target_pid" 2>/dev/null || true
    fi
  done

  if process_running "$PID"; then
    kill -TERM "$PID" 2>/dev/null || true
    for _ in $(seq 1 25); do
      process_running "$PID" || break
      sleep 0.2
    done
    if process_running "$PID"; then
      kill -KILL "$PID" 2>/dev/null || true
    fi
    wait "$PID" 2>/dev/null || true
  fi

  for target_pid in "$CONFLICT_PID" "$SSE_TRIGGER_PID" "$BENCH_PID" "$BH_PID"; do
    if process_running "$target_pid"; then
      kill -KILL "$target_pid" 2>/dev/null || true
    fi
    if [[ -n "$target_pid" ]]; then
      wait "$target_pid" 2>/dev/null || true
    fi
  done

  write_redacted_log
  if (( rc != 0 )) && [[ -f "$WORK_DIR/daemon-redacted.log" ]]; then
    echo "----------- daemon 日志尾部（已脱敏）-----------" >&2
    tail -n 80 "$WORK_DIR/daemon-redacted.log" >&2 || true
  fi
  rm -rf "$WORK_DIR" 2>/dev/null || true
  exit "$rc"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

fail() {
  echo "::error::$*" >&2
  exit 1
}

# Perform an HTTP request and save body + response headers without aborting on 4xx.
# Usage: request METHOD PATH BODY_FILE_OR_EMPTY TOKEN_OR_EMPTY OUTPUT_FILE
request() {
  local method="$1" path="$2" body_file="$3" token="$4" out="$5"
  local -a args=(
    --silent --show-error --connect-timeout 3 --max-time 20
    -X "$method" -D "${out}.headers" -o "$out" -w '%{http_code}'
  )
  if [[ -n "$token" ]]; then
    args+=(-H "Authorization: Bearer $token")
  fi
  if [[ -n "$body_file" ]]; then
    args+=(-H 'Content-Type: application/json' --data-binary "@$body_file")
  fi
  args+=("$BASE$path")
  curl "${args[@]}"
}

expect_http() {
  local actual="$1" expected="$2" label="$3"
  if [[ "$actual" != "$expected" ]]; then
    fail "$label：HTTP $actual，期望 $expected"
  fi
}

assert_problem() {
  local file="$1" expected_status="$2" expected_code="${3:-}"
  if ! grep -aiEq '^content-type:[[:space:]]*application/problem\+json([;[:space:]]|$)' "${file}.headers"; then
    fail "$file 不是 application/problem+json"
  fi
  "$PY" - "$file" "$expected_status" "$expected_code" <<'PY' || fail "Problem Details 校验失败: $1"
import json
import sys

body = json.load(open(sys.argv[1], encoding="utf-8"))
expected_status = int(sys.argv[2])
expected_code = sys.argv[3]
if not isinstance(body, dict):
    raise SystemExit("problem body is not an object")
if body.get("status") != expected_status:
    raise SystemExit(f"problem status {body.get('status')} != {expected_status}")
if not isinstance(body.get("code"), str) or not body["code"]:
    raise SystemExit("problem code missing")
if expected_code and body["code"] != expected_code:
    raise SystemExit(f"problem code {body['code']} != {expected_code}")
PY
}

# A local TCP blackhole keeps benchmark CONNECT attempts busy for connect_timeout_ms.
# No external node or external speed-test download is needed to test 409 conflicts.
cat > "$WORK_DIR/blackhole.py" <<'PY'
import pathlib
import socket
import sys
import threading

port_file = pathlib.Path(sys.argv[1])
server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
server.bind(("127.0.0.1", 0))
server.listen(64)
port_file.write_text(str(server.getsockname()[1]), encoding="ascii")

def hold(conn):
    try:
        while conn.recv(4096):
            pass
    except OSError:
        pass
    finally:
        conn.close()

while True:
    conn, _ = server.accept()
    threading.Thread(target=hold, args=(conn,), daemon=True).start()
PY

"$PY" --version >/dev/null 2>&1 || true
"$PY" "$WORK_DIR/blackhole.py" "$WORK_DIR/bh.port" > "$WORK_DIR/blackhole.log" 2>&1 &
BH_PID=$!
BH_PORT=""
for _ in $(seq 1 50); do
  process_running "$BH_PID" || fail "本地 blackhole 服务提前退出"
  if [[ -s "$WORK_DIR/bh.port" ]]; then
    BH_PORT="$(cat "$WORK_DIR/bh.port")"
    break
  fi
  sleep 0.1
done
[[ -n "$BH_PORT" ]] || fail "未能取得 blackhole 端口"

cat > "$CONFIG" <<EOF
listen_host = "127.0.0.1"
listen_port = $PROXY_PORT
allow_lan = false
resolve_domain = ""
upstream = "127.0.0.1:$BH_PORT"
current_node = "127.0.0.1:$BH_PORT"
fake_host = "cloudnproxy.baidu.com"
t5_auth = "$T5_SECRET"
auto_start = true
egress_interface = "system"
connect_timeout_ms = 1500
tcp_nodelay = true
tunnel_pool = false
auto_reconnect = false
auto_switch = false
chain_enabled = false
chain_addr = ""
log_level = "info"
log_file = ""

[web]
enabled = true
listen = "127.0.0.1:$WEB_PORT"
username = "admin"
password_hash = ""
jwt_secret = ""
serve_static = true

[[nodes]]
ip = "127.0.0.1"
port = $BH_PORT
EOF

chmod 600 "$CONFIG" || true
echo "工作目录: $WORK_DIR"
"$BIN" -f "$CONFIG" -log info > "$STDOUT_LOG" 2>&1 &
PID=$!
echo "t5d 已启动，PID=$PID"

# 1. Process must listen on both control and proxy ports; probes need no token.
READY=0
for _ in $(seq 1 60); do
  if ! process_running "$PID"; then
    fail "t5d 在监听就绪前退出"
  fi
  probe_code="$(curl --silent --connect-timeout 1 --max-time 2 -o "$WORK_DIR/ready-probe.json" -w '%{http_code}' "$BASE/readyz" 2>/dev/null || true)"
  if [[ "$probe_code" == "200" ]] && (exec 3<>/dev/tcp/127.0.0.1/"$PROXY_PORT") 2>/dev/null; then
    READY=1
    break
  fi
  sleep 0.5
done
[[ "$READY" == "1" ]] || fail "30 秒内未在 $WEB_PORT / $PROXY_PORT 就绪"

code="$(request GET /healthz "" "" "$WORK_DIR/healthz.json")"
expect_http "$code" 200 "GET /healthz"
code="$(request GET /readyz "" "" "$WORK_DIR/readyz.json")"
expect_http "$code" 200 "GET /readyz"
"$PY" - "$WORK_DIR/healthz.json" "$WORK_DIR/readyz.json" <<'PY'
import json
import sys
assert json.load(open(sys.argv[1], encoding="utf-8")).get("status") == "ok"
assert json.load(open(sys.argv[2], encoding="utf-8")).get("status") == "ready"
PY
echo "✓ /healthz 与 /readyz 无认证 200，代理端口已监听"

# 2. Static resources.
code="$(request GET / "" "" "$WORK_DIR/index.html")"
expect_http "$code" 200 "GET /"
[[ -s "$WORK_DIR/index.html" ]] || fail "静态首页为空"
code="$(request GET /runtime-config.js "" "" "$WORK_DIR/runtime-config.js")"
expect_http "$code" 200 "GET /runtime-config.js"
[[ -s "$WORK_DIR/runtime-config.js" ]] || fail "runtime-config.js 为空"
echo "✓ 静态 / 与 /runtime-config.js 返回 200"

# 3. Unauthenticated API rejection.
code="$(request GET /api/v1/status "" "" "$WORK_DIR/unauth.json")"
expect_http "$code" 401 "未认证 GET /api/v1/status"
assert_problem "$WORK_DIR/unauth.json" 401
echo "✓ 未认证 status 返回 401 application/problem+json"

# 4. Parse the initial random password without printing it.
extract_password() {
  "$PY" - "$STDOUT_LOG" <<'PY'
import pathlib
import re
import sys

text = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8", errors="replace")
for pattern in (
    r"初始密码\s*[:：]\s*(\S+)",
    r"(?i)(?:initial|random)\s+password\s*[:=]\s*(\S+)",
    r"password=(\S+)",
):
    match = re.search(pattern, text)
    if match:
        sys.stdout.write(match.group(1))
        raise SystemExit(0)
raise SystemExit(1)
PY
}

INIT_PWD=""
for _ in $(seq 1 30); do
  INIT_PWD="$(extract_password || true)"
  [[ -n "$INIT_PWD" ]] && break
  sleep 0.2
done
[[ -n "$INIT_PWD" ]] || fail "未能从启动日志解析初始密码"

"$PY" -c 'import json,sys; json.dump({"username":"admin","password":sys.argv[1]}, open(sys.argv[2], "w", encoding="utf-8"))' \
  "$INIT_PWD" "$WORK_DIR/login.json"
code="$(request POST /api/v1/auth/login "$WORK_DIR/login.json" "" "$WORK_DIR/login-resp.json")"
expect_http "$code" 200 "POST /api/v1/auth/login"
TOKEN="$("$PY" - "$WORK_DIR/login-resp.json" <<'PY'
import json
import sys
d = json.load(open(sys.argv[1], encoding="utf-8"))
if not isinstance(d.get("token"), str) or not d["token"]:
    raise SystemExit("login token missing")
if d.get("must_change_password") is not True:
    raise SystemExit("must_change_password must be true on initial login")
sys.stdout.write(d["token"])
PY
)" || fail "登录响应缺少 token 或 must_change_password != true"
echo "✓ 初始密码登录成功，must_change_password=true"

# 5. Pending-password token is blocked from business APIs.
code="$(request GET /api/v1/status "" "$TOKEN" "$WORK_DIR/pending-status.json")"
expect_http "$code" 403 "未改密 GET /api/v1/status"
assert_problem "$WORK_DIR/pending-status.json" 403 password_change_required
echo "✓ 未改密访问 status 返回 403 password_change_required"

# 6. Change password; old token must be rejected and new token accepted.
"$PY" -c 'import json,sys; json.dump({"new_password":sys.argv[1]}, open(sys.argv[2], "w", encoding="utf-8"))' \
  "$NEW_PASSWORD" "$WORK_DIR/password.json"
code="$(request PUT /api/v1/auth/password "$WORK_DIR/password.json" "$TOKEN" "$WORK_DIR/password-resp.json")"
expect_http "$code" 200 "PUT /api/v1/auth/password"
TOKEN2="$("$PY" - "$WORK_DIR/password-resp.json" <<'PY'
import json
import sys
d = json.load(open(sys.argv[1], encoding="utf-8"))
if not isinstance(d.get("token"), str) or not d["token"]:
    raise SystemExit("password change token missing")
if d.get("must_change_password") is not False:
    raise SystemExit("must_change_password must be false after password change")
sys.stdout.write(d["token"])
PY
)" || fail "改密响应无效"
[[ "$TOKEN2" != "$TOKEN" ]] || fail "改密后未签发新 token"

code="$(request GET /api/v1/status "" "$TOKEN" "$WORK_DIR/old-token.json")"
expect_http "$code" 401 "改密后旧 token 访问 status"
assert_problem "$WORK_DIR/old-token.json" 401
code="$(request GET /api/v1/status "" "$TOKEN2" "$WORK_DIR/status.json")"
expect_http "$code" 200 "改密后新 token 访问 status"
"$PY" - "$WORK_DIR/status.json" <<'PY'
import json
import sys
d = json.load(open(sys.argv[1], encoding="utf-8"))
assert isinstance(d, dict) and isinstance(d.get("engine"), dict), "status payload missing engine"
PY
echo "✓ 改密成功，旧 token 401，新 token 200"

# 7. Config is redacted by key AND by known secret value.
code="$(request GET /api/v1/config "" "$TOKEN2" "$WORK_DIR/config.json")"
expect_http "$code" 200 "GET /api/v1/config"
"$PY" - "$WORK_DIR/config.json" "$CONFIG" "$INIT_PWD" "$NEW_PASSWORD" "$T5_SECRET" <<'PY'
import json
import pathlib
import re
import sys

raw = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
data = json.loads(raw)
config_toml = pathlib.Path(sys.argv[2]).read_text(encoding="utf-8")
initial_password, new_password, t5_secret = sys.argv[3:6]

forbidden_keys = {"password_hash", "jwt_secret", "t5_auth"}
def walk(node):
    if isinstance(node, dict):
        for key, value in node.items():
            if key in forbidden_keys:
                raise SystemExit(f"forbidden key leaked: {key}")
            walk(value)
    elif isinstance(node, list):
        for item in node:
            walk(item)

walk(data)
if not isinstance(data.get("t5_auth_configured"), bool):
    raise SystemExit("t5_auth_configured must be present as boolean")
if not isinstance(data.get("revision"), int):
    raise SystemExit("revision must be an integer")

secret_values = [initial_password, new_password, t5_secret]
for key in ("password_hash", "jwt_secret", "t5_auth"):
    match = re.search(rf'^{key}\s*=\s*"([^"\r\n]+)"\s*$', config_toml, re.M)
    if match:
        secret_values.append(match.group(1))
for value in secret_values:
    if value and value in raw:
        raise SystemExit("a secret value leaked into GET /api/v1/config")
PY
echo "✓ GET /api/v1/config 不含敏感键或秘密值（t5_auth_configured 正常保留）"

# 8. Proxy stop/start are idempotent; stopping proxy keeps readiness up.
for expected_running in false false true true; do
  action="start"
  [[ "$expected_running" == "false" ]] && action="stop"
  code="$(request POST "/api/v1/proxy/$action" "" "$TOKEN2" "$WORK_DIR/proxy-$action.json")"
  expect_http "$code" 200 "POST /api/v1/proxy/$action"
  "$PY" - "$WORK_DIR/proxy-$action.json" "$expected_running" <<'PY'
import json
import sys
d = json.load(open(sys.argv[1], encoding="utf-8"))
expected = sys.argv[2] == "true"
if not isinstance(d, dict) or d.get("running") is not expected:
    raise SystemExit(f"engine running={d.get('running')} expected {expected}")
PY
  if [[ "$action" == "stop" ]]; then
    code="$(request GET /readyz "" "" "$WORK_DIR/ready-after-stop.json")"
    expect_http "$code" 200 "代理停止后的 /readyz"
  fi
done
echo "✓ proxy stop/start 幂等，停止代理不影响 readiness"

# 9. PATCH then PUT succeed with monotonic revision; stale base_revision conflicts.
code="$(request GET /api/v1/config "" "$TOKEN2" "$WORK_DIR/config-before-patch.json")"
expect_http "$code" 200 "PATCH 前 GET config"
REV0="$("$PY" -c 'import json,sys; print(json.load(open(sys.argv[1], encoding="utf-8"))["revision"])' "$WORK_DIR/config-before-patch.json")"
"$PY" - "$WORK_DIR/config-before-patch.json" "$WORK_DIR/patch.json" <<'PY'
import json
import sys
cur = json.load(open(sys.argv[1], encoding="utf-8"))
next_level = "debug" if cur["log_level"] != "debug" else "info"
json.dump({"base_revision": cur["revision"], "config": {"log_level": next_level, "egress_interface": "system"}},
          open(sys.argv[2], "w", encoding="utf-8"))
PY
code="$(request PATCH /api/v1/config "$WORK_DIR/patch.json" "$TOKEN2" "$WORK_DIR/config-after-patch.json")"
expect_http "$code" 200 "PATCH /api/v1/config"
"$PY" - "$WORK_DIR/config-before-patch.json" "$WORK_DIR/config-after-patch.json" <<'PY'
import json
import sys
before = json.load(open(sys.argv[1], encoding="utf-8"))
after = json.load(open(sys.argv[2], encoding="utf-8"))
if after["revision"] <= before["revision"]:
    raise SystemExit(f"PATCH did not advance revision: {before['revision']} -> {after['revision']}")
PY

# PUT requires all 17 ordinary writable fields (write-only t5_auth may be omitted).
"$PY" - "$WORK_DIR/config-after-patch.json" "$WORK_DIR/put.json" <<'PY'
import json
import sys
cur = json.load(open(sys.argv[1], encoding="utf-8"))
fields = [
    "listen_host", "listen_port", "allow_lan", "resolve_domain", "auto_start", "fake_host",
    "max_conns", "chain_enabled", "chain_addr", "egress_interface", "connect_timeout_ms",
    "tcp_nodelay", "tunnel_pool", "auto_reconnect", "auto_switch", "log_level", "log_file",
]
patch = {key: cur[key] for key in fields}
patch["egress_interface"] = "system"
patch["log_level"] = "info"
json.dump({"base_revision": cur["revision"], "config": patch}, open(sys.argv[2], "w", encoding="utf-8"))
PY
code="$(request PUT /api/v1/config "$WORK_DIR/put.json" "$TOKEN2" "$WORK_DIR/config-after-put.json")"
expect_http "$code" 200 "PUT /api/v1/config"
"$PY" - "$WORK_DIR/config-after-patch.json" "$WORK_DIR/config-after-put.json" <<'PY'
import json
import sys
before = json.load(open(sys.argv[1], encoding="utf-8"))
after = json.load(open(sys.argv[2], encoding="utf-8"))
if after["revision"] <= before["revision"]:
    raise SystemExit(f"PUT did not advance revision: {before['revision']} -> {after['revision']}")
PY

# REV0 and the revision after PUT are both stale now.
"$PY" - "$WORK_DIR/config-after-put.json" "$WORK_DIR/stale-patch.json" <<'PY'
import json
import sys
cur = json.load(open(sys.argv[1], encoding="utf-8"))
json.dump({"base_revision": max(0, cur["revision"] - 1), "config": {"log_level": "warn"}},
          open(sys.argv[2], "w", encoding="utf-8"))
PY
code="$(request PATCH /api/v1/config "$WORK_DIR/stale-patch.json" "$TOKEN2" "$WORK_DIR/stale-patch-resp.json")"
expect_http "$code" 409 "过期 base_revision PATCH"
assert_problem "$WORK_DIR/stale-patch-resp.json" 409 config_conflict
echo "✓ config PATCH/PUT revision 递增，过期 revision 返回 409 config_conflict"

# 10. Benchmark mutual exclusion using only loopback blackhole connections.
"$PY" - "$BH_PORT" "$WORK_DIR/bench-target.json" <<'PY'
import json
import sys
json.dump({"ip": "127.0.0.1", "port": int(sys.argv[1])}, open(sys.argv[2], "w", encoding="utf-8"))
PY
curl --silent --show-error --connect-timeout 3 --max-time 60 -X POST \
  -H "Authorization: Bearer $TOKEN2" -H 'Content-Type: application/json' \
  -D "$WORK_DIR/bench-first.headers" -o "$WORK_DIR/bench-first.json" \
  --data-binary "@$WORK_DIR/bench-target.json" \
  -w '%{http_code}' "$BASE/api/v1/nodes/benchmark" \
  > "$WORK_DIR/bench-first.code" 2> "$WORK_DIR/bench-first.err" &
BENCH_PID=$!

BENCH_ACTIVE=0
for _ in $(seq 1 40); do
  process_running "$BENCH_PID" || break
  probe_status="$(request GET /api/v1/status "" "$TOKEN2" "$WORK_DIR/status-bench.json" || true)"
  if [[ "$probe_status" == "200" ]] && "$PY" -c 'import json,sys; d=json.load(open(sys.argv[1], encoding="utf-8")); raise SystemExit(0 if d.get("active_benchmark_id") else 1)' "$WORK_DIR/status-bench.json" 2>/dev/null; then
    BENCH_ACTIVE=1
    break
  fi
  sleep 0.05
done
[[ "$BENCH_ACTIVE" == "1" ]] || fail "单节点测速任务未进入可观测的运行态，无法验证互斥"

code="$(request POST /api/v1/nodes/benchmark "$WORK_DIR/bench-target.json" "$TOKEN2" "$WORK_DIR/bench-conflict.json")"
expect_http "$code" 409 "并发单节点测速"
assert_problem "$WORK_DIR/bench-conflict.json" 409 benchmark_running
echo "✓ 本地测速运行期间并发 benchmark 返回 409 benchmark_running（无外网依赖）"

# 11. SSE with Bearer auth: keepalive comment or data frame is enough; timeouts are expected.
# Server keepalive interval is 15s, so allow curl up to 20s and also trigger local proxy events.
(
  sleep 1
  curl --silent --connect-timeout 3 --max-time 8 -o /dev/null -X POST \
    -H "Authorization: Bearer $TOKEN2" "$BASE/api/v1/proxy/stop" || true
  sleep 1
  curl --silent --connect-timeout 3 --max-time 8 -o /dev/null -X POST \
    -H "Authorization: Bearer $TOKEN2" "$BASE/api/v1/proxy/start" || true
) &
SSE_TRIGGER_PID=$!

set +e
timeout 25s curl --silent --show-error -N --connect-timeout 3 --max-time 20 \
  -H "Authorization: Bearer $TOKEN2" -H 'Accept: text/event-stream' \
  -D "$WORK_DIR/sse.headers" -o "$WORK_DIR/sse.out" \
  "$BASE/api/v1/events" 2> "$WORK_DIR/sse.err"
SSE_RC=$?
set -e
wait "$SSE_TRIGGER_PID" 2>/dev/null || true
SSE_TRIGGER_PID=""
if ! grep -aq ' 200' "$WORK_DIR/sse.headers" || ! grep -aiq 'content-type:.*text/event-stream' "$WORK_DIR/sse.headers"; then
  fail "SSE 响应头不是 200 text/event-stream（curl rc=$SSE_RC）"
fi
if ! grep -aqE '^(:[[:space:]]*keepalive|data:)' "$WORK_DIR/sse.out"; then
  echo "----------- SSE stderr -----------" >&2
  cat "$WORK_DIR/sse.err" >&2 || true
  echo "----------- SSE 已收到的内容（前 400 字节）-----------" >&2
  head -c 400 "$WORK_DIR/sse.out" >&2 || true
  echo >&2
  fail "SSE 流未收到 keepalive 或 data 帧（curl rc=$SSE_RC）"
fi
echo "✓ SSE 收到事件帧/keepalive（curl 结束码 $SSE_RC，超时不判失败）"

# 12. Web port conflict: a second instance with a distinct SOCKS5 port must exit non-zero fast.
CONFLICT_DIR="$WORK_DIR/web-port-conflict"
mkdir -p "$CONFLICT_DIR"
CONFLICT_PROXY_PORT="$("$PY" -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"
cat > "$CONFLICT_DIR/config.toml" <<EOF
listen_host = "127.0.0.1"
listen_port = $CONFLICT_PROXY_PORT
allow_lan = false
resolve_domain = ""
upstream = "127.0.0.1:$BH_PORT"
fake_host = "cloudnproxy.baidu.com"
t5_auth = "$T5_SECRET"
auto_start = true
egress_interface = "system"
connect_timeout_ms = 1500
log_level = "info"
log_file = ""

[web]
enabled = true
listen = "127.0.0.1:$WEB_PORT"
username = "admin"
password_hash = ""
jwt_secret = ""
serve_static = true

[[nodes]]
ip = "127.0.0.1"
port = $BH_PORT
EOF
chmod 600 "$CONFLICT_DIR/config.toml" || true
"$BIN" -f "$CONFLICT_DIR/config.toml" -log info > "$CONFLICT_DIR/stdout.log" 2>&1 &
CONFLICT_PID=$!
CONFLICT_EXITED=0
for _ in $(seq 1 50); do
  if ! process_running "$CONFLICT_PID"; then
    CONFLICT_EXITED=1
    break
  fi
  sleep 0.2
done
if [[ "$CONFLICT_EXITED" != "1" ]]; then
  fail "Web 端口 $WEB_PORT 被占用时，第二实例未在 10 秒内退出（仍在运行）"
fi
set +e
wait "$CONFLICT_PID"
CONFLICT_RC=$?
set -e
CONFLICT_PID=""
[[ "$CONFLICT_RC" != "0" ]] || fail "Web 端口冲突时第二实例退出码为 0（期望非零）"
echo "✓ Web 端口冲突时第二实例在启动阶段快速非零退出（exit=$CONFLICT_RC）"

code="$(request GET /readyz "" "" "$WORK_DIR/ready-after-conflict.json")"
expect_http "$code" 200 "端口冲突后原实例 GET /readyz"
echo "✓ 端口冲突后原实例保持就绪"

# 13. Graceful SIGTERM shutdown (also stops any benchmark still finishing).
kill -TERM "$PID" || fail "无法向 t5d 发送 SIGTERM"
STOPPED=0
for _ in $(seq 1 60); do
  if ! process_running "$PID"; then
    STOPPED=1
    break
  fi
  sleep 0.25
done
[[ "$STOPPED" == "1" ]] || fail "t5d 收到 SIGTERM 后 15 秒内未退出"

set +e
wait "$PID"
EXIT_CODE=$?
set -e
PID=""
[[ "$EXIT_CODE" == "0" ]] || fail "t5d SIGTERM 退出码为 $EXIT_CODE（期望 0）"
echo "✓ SIGTERM 优雅退出（exit=0）"
echo "Linux smoke 全部通过"
