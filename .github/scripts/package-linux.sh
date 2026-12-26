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

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
install -m 0755 "$binary" "$stage/t5d"
cp -a web "$stage/web"
rm -rf "$stage/web/tests"

mkdir -p dist
archive="dist/t5d-${name}.tar.gz"
tar -czf "$archive" -C "$stage" t5d web

listing=$(tar -tzf "$archive")
for required in t5d web/index.html web/runtime-config.js web/css/style.css web/js/main.js web/js/connection.js; do
  grep -Fqx "$required" <<<"$listing" || { echo "归档缺少: $required" >&2; exit 1; }
done
if grep -q '^web/tests/' <<<"$listing"; then
  echo "归档不应包含前端测试文件" >&2
  exit 1
fi

echo "已生成并验证 $archive（t5d + Web，$(stat -c %s "$archive") bytes）"
