#!/usr/bin/env bash
set -euo pipefail

DATA_DIR="${GESANG_DATA_DIR:-/var/lib/gesang}"
CONFIG_PATH="${DATA_DIR}/gesang.toml"
BIND_ADDR="${GESANG_BIND_ADDR:-0.0.0.0:8080}"

if [[ ! -f "${CONFIG_PATH}" ]]; then
  gesang init --data-dir "${DATA_DIR}" --driver local
fi

exec gesang serve --config "${CONFIG_PATH}" --bind "${BIND_ADDR}"
