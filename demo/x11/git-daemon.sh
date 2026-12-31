#!/bin/bash
# 起 git daemon（9418）与限速代理（19418 -> 9418）。
# 注意：两个方向都要限速 —— fetch 的 pack 走 server->client，只限 client->server 等于没限。
set -e
BASE=${1:-/tmp/gitg-net}
mkdir -p "$BASE"
pgrep -f "git daemon --reuseaddr --export-all --base-path=$BASE" >/dev/null ||
  setsid nohup git daemon --reuseaddr --export-all --base-path="$BASE" --port=9418 "$BASE" \
    >/tmp/git-daemon.log 2>&1 </dev/null &
DIR=$(cd "$(dirname "$0")" && pwd)
pgrep -f "throttle.py" >/dev/null ||
  setsid nohup python3 "$DIR/throttle.py" >/tmp/gitg-throttle.log 2>&1 </dev/null &
sleep 2
ss -ltn | grep -E ":(9418|19418)" || { echo "daemon 或代理没起来"; exit 1; }
echo "git daemon :9418，限速代理 :19418（1.5MB/s，双向）"
