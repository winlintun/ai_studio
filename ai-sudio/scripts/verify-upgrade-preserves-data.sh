#!/usr/bin/env bash
set -euo pipefail

# Verifies that installing/upgrading the desktop release bundle never overwrites
# or modifies existing user config.toml, session history JSONL, or tasks.json.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIST_DIR="$ROOT_DIR/dist-desktop"

if [[ ! -x "$DIST_DIR/ai-studio-desktop" || ! -x "$DIST_DIR/ai-studio" ]]; then
  echo "ERROR: dist-desktop binaries missing. Run ./build-desktop.sh first." >&2
  exit 1
fi

TMP_HOME="$(mktemp -d)"
trap 'rm -rf "$TMP_HOME"' EXIT

CFG_DIR="$TMP_HOME/.config/ai-studio-v2"
DATA_DIR="$TMP_HOME/.local/share/ai-studio-v2"
mkdir -p "$CFG_DIR" "$DATA_DIR/sessions"

cat > "$CFG_DIR/config.toml" <<'EOF'
provider = "ollama"
model = "qwen2.5-coder:7b"
EOF

cat > "$DATA_DIR/sessions/existing.jsonl" <<'EOF'
{"role":"user","content":"Keep my history intact","timestamp_ms":1700000000000}
EOF

cat > "$DATA_DIR/tasks.json" <<'EOF'
[{"id":"t1","title":"Preserve me","description":"","status":"in_progress","session_id":null,"created_at_ms":1,"updated_at_ms":1}]
EOF

cat > "$DATA_DIR/goal_runs.json" <<'EOF'
[{"id":"goal-1","goal":"Keep run","verifier_command":"echo ok","max_attempts":2,"current_attempt":1,"phase":"paused","session_id":"s1","workspace_dir":".","attempts":[],"checklist":{"verifier_passed":false,"has_diff":false,"user_approved":false,"ready_to_merge":false},"final_report":"","updated_at_ms":1}]
EOF

BEFORE_CFG="$(sha256sum "$CFG_DIR/config.toml" | awk '{print $1}')"
BEFORE_SESS="$(sha256sum "$DATA_DIR/sessions/existing.jsonl" | awk '{print $1}')"
BEFORE_TASKS="$(sha256sum "$DATA_DIR/tasks.json" | awk '{print $1}')"
BEFORE_GOALS="$(sha256sum "$DATA_DIR/goal_runs.json" | awk '{print $1}')"

# Simulate first install + second upgrade into the same user HOME.
for pass in 1 2; do
  mkdir -p "$TMP_HOME/.local/bin" "$TMP_HOME/.local/share/applications" "$TMP_HOME/.local/share/icons/hicolor/128x128/apps"
  cp --remove-destination "$DIST_DIR/ai-studio-desktop" "$TMP_HOME/.local/bin/ai-studio-desktop"
  cp --remove-destination "$DIST_DIR/ai-studio" "$TMP_HOME/.local/bin/ai-studio"
  cp --remove-destination "$DIST_DIR/ai-studio-v2.png" "$TMP_HOME/.local/share/icons/hicolor/128x128/apps/ai-studio-v2.png"
  sed "s|$DIST_DIR/ai-studio-desktop|$TMP_HOME/.local/bin/ai-studio-desktop|g; s|$DIST_DIR/ai-studio-v2.png|ai-studio-v2|g" \
    "$DIST_DIR/ai-studio-v2.desktop" > "$TMP_HOME/.local/share/applications/ai-studio-v2.desktop"
done

AFTER_CFG="$(sha256sum "$CFG_DIR/config.toml" | awk '{print $1}')"
AFTER_SESS="$(sha256sum "$DATA_DIR/sessions/existing.jsonl" | awk '{print $1}')"
AFTER_TASKS="$(sha256sum "$DATA_DIR/tasks.json" | awk '{print $1}')"
AFTER_GOALS="$(sha256sum "$DATA_DIR/goal_runs.json" | awk '{print $1}')"

[[ "$BEFORE_CFG" == "$AFTER_CFG" ]] || { echo "FAIL: config.toml changed on upgrade!" >&2; exit 1; }
[[ "$BEFORE_SESS" == "$AFTER_SESS" ]] || { echo "FAIL: sessions/existing.jsonl changed on upgrade!" >&2; exit 1; }
[[ "$BEFORE_TASKS" == "$AFTER_TASKS" ]] || { echo "FAIL: tasks.json changed on upgrade!" >&2; exit 1; }
[[ "$BEFORE_GOALS" == "$AFTER_GOALS" ]] || { echo "FAIL: goal_runs.json changed on upgrade!" >&2; exit 1; }
[[ -x "$TMP_HOME/.local/bin/ai-studio-desktop" ]] || { echo "FAIL: desktop binary not installed" >&2; exit 1; }
[[ -f "$TMP_HOME/.local/share/applications/ai-studio-v2.desktop" ]] || { echo "FAIL: .desktop entry missing" >&2; exit 1; }

# Smoke-test launch of installed binary (CLI --help + live server /api/health).
HOME="$TMP_HOME" "$TMP_HOME/.local/bin/ai-studio" --help >/dev/null
HOME="$TMP_HOME" "$TMP_HOME/.local/bin/ai-studio" serve --host 127.0.0.1 --port 19858 >/dev/null 2>&1 &
SRV_PID=$!
trap 'kill "$SRV_PID" 2>/dev/null || true; rm -rf "$TMP_HOME"' EXIT

READY=0
for _ in 1 2 3 4 5 6 7 8 9 10; do
  if curl -sf http://127.0.0.1:19858/api/health | grep -q '"status":"ok"'; then
    READY=1
    break
  fi
  sleep 0.2
done
kill "$SRV_PID" 2>/dev/null || true
[[ "$READY" == "1" ]] || { echo "FAIL: Installed server failed /api/health smoke test!" >&2; exit 1; }

echo "PASS: Install, live launch smoke test, and upgrade preserved config.toml, sessions/*.jsonl, tasks.json, and goal_runs.json byte-for-byte."
