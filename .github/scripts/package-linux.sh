#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 2 ]]; then
  echo "用法: $0 <t5d-binary> <linux-x64|linux-arm64|linux-x64-musl>" >&2
  exit 2
fi

binary=$1
name=$2
case "$name" in
  linux-x64|linux-arm64|linux-x64-musl) ;;
  *) echo "不支持的平台包名称: $name" >&2; exit 2 ;;
esac

[[ -s "$binary" ]] || { echo "后端二进制不存在或为空: $binary" >&2; exit 1; }
for file in web/index.html web/runtime-config.js web/css/style.css web/js/main.js web/js/connection.js; do
  [[ -s "$file" ]] || { echo "Web 文件不存在或为空: $file" >&2; exit 1; }
done

out="dist/bundle-${name}"
rm -rf "$out"
mkdir -p "$out"
install -m 0755 "$binary" "$out/t5d"
cp -a web "$out/web"
rm -rf "$out/web/tests"

for file in t5d web/index.html web/runtime-config.js web/css/style.css web/js/main.js web/js/connection.js; do
  [[ -s "$out/$file" ]] || { echo "包目录缺少: $file" >&2; exit 1; }
done
if [[ -e "$out/web/tests" ]]; then
  echo "包目录不应包含前端测试文件" >&2
  exit 1
fi

echo "已准备并验证 $out（t5d + Web，$(du -sb "$out" | cut -f1) bytes）"
