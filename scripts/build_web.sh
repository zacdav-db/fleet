#!/usr/bin/env bash
# Bundle prebuild hook: build app/web/dist (synced to the app) when the frontend sources changed.
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
web="$root/app/web"
hash=$(cd "$web" && find src public index.html package.json package-lock.json vite.config.ts tsconfig*.json -type f -print0 \
  | sort -z | xargs -0 shasum -a 256 | shasum -a 256 | cut -d' ' -f1)
if [[ -f "$web/dist/.source-hash" && "$(cat "$web/dist/.source-hash")" == "$hash" ]]; then
  echo "app/web/dist is up to date"
  exit 0
fi
(cd "$web" && npm ci --no-audit --no-fund --loglevel=error && npm run build)
echo "$hash" > "$web/dist/.source-hash"
