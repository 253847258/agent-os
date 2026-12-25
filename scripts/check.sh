#!/usr/bin/env bash
# 骨架静态自检：目录/文件齐全、JSON 可解析、shell 语法正确。
set -euo pipefail
cd "$(dirname "$0")/.."
fail=0
need=(README.md docs/ROADMAP.md docs/RISK_REGISTER.md docs/OPEN_QUESTIONS.md docs/THIRD_PARTY.md docs/DEVELOPMENT.md docs/ADR-0001-pi-core.md docs/ADR-0002-ubuntu-base.md docs/ADR-0003-host-governance.md docs/ADR-0004-local-first.md docs/ADR-0005-rust-desktop.md docs/ADR-0006-sandbox-consoled.md docs/ADR-0007-license.md docs/ADR-0008-ota-atomic.md distro/config/ubuntu.yaml distro/live/build.sh distro/ota/upgrade.sh distro/ota/rollback.sh contracts/VERSION_BASELINE.md contracts/plan.schema.json contracts/approval.schema.json contracts/approval-request.schema.json contracts/evidence.schema.json contracts/event.schema.json contracts/agentd.yaml config/policies/default-policy.yaml config/roles/assistant.yaml config/roles/changer.yaml config/workflows/organize-downloads.yaml config/workflows/install-app.yaml resources/skills/organize-downloads/SKILL.md services/ais-agentd/src/lib.rs services/ais-policyd/src/lib.rs services/ais-served/src/lib.rs services/ais-consoled/src/lib.rs services/ais-snapd/src/lib.rs services/ais-otad/src/lib.rs console/src/lib.rs console/src/main.rs core/Cargo.toml core/src/lib.rs services/ais-agentd/src/main.rs pi-packages/pek/package.json .github/workflows/ci.yml ISSUES.md)
for f in "${need[@]}"; do [ -f "$f" ] || { echo "MISSING $f"; fail=1; }; done
python_bin=""
for c in python3 /opt/homebrew/bin/python3; do command -v "$c" >/dev/null 2>&1 && "$c" -c 'import json' >/dev/null 2>&1 && { python_bin="$c"; break; }; done
if [ -n "$python_bin" ]; then
  "$python_bin" - "$PWD" <<'PY' || fail=1
import glob, json, os, sys
root = sys.argv[1]; ok = True
for p in glob.glob(os.path.join(root,'contracts','*.json')) + glob.glob(os.path.join(root,'pi-packages','pek','package.json')):
    try: json.load(open(p,encoding='utf-8'))
    except Exception as e: print('BAD JSON',p,e); ok=False
skill = open(os.path.join(root,'resources/skills/organize-downloads/SKILL.md'),encoding='utf-8').read()
if not skill.startswith('---\nname: organize-downloads'): print('BAD SKILL frontmatter'); ok=False
sys.exit(0 if ok else 1)
PY
fi
for sh in distro/live/build.sh distro/ota/upgrade.sh distro/ota/rollback.sh scripts/*.sh; do bash -n "$sh" || fail=1; done
[ "$fail" -eq 0 ] && echo "skeleton self-check: OK" || { echo "FAILED"; exit 1; }
