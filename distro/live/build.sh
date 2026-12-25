#!/usr/bin/env bash
# 骨架：从 ubuntu.yaml 装配可启动 ISO（M1 实现）。
# 计划依赖：live-build + casper；叠加强 ais 覆盖层与预置模型。
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
cfg="$here/../config/ubuntu.yaml"
profile="${AIS_PROFILE:-desktop}"
out="${AIS_OUT:-$here/../../build}"

echo "[ais-live] skeleton only; not implemented yet"
echo "[ais-live] would read: $cfg  profile=$profile  out=$out"
exit 1
