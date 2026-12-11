#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DIST_DIR="$ROOT_DIR/dist-desktop"

echo "==> [1/4] Building React Desktop/Web Frontend..."
npm --prefix "$ROOT_DIR/frontend" run build

echo "==> [2/4] Building Rust CLI & Backend (release)..."
cargo build --manifest-path "$ROOT_DIR/Cargo.toml" --release -p ai-studio-cli -p ai-studio-server

echo "==> [3/4] Building Native Tauri Desktop App (release)..."
cargo build --manifest-path "$ROOT_DIR/tauri-desktop/Cargo.toml" --release

echo "==> [4/4] Packaging Desktop Bundle in $DIST_DIR..."
mkdir -p "$DIST_DIR"
cp --remove-destination "$ROOT_DIR/tauri-desktop/target/release/ai-studio-desktop" "$DIST_DIR/ai-studio-desktop"
cp --remove-destination "$ROOT_DIR/target/release/ai-studio" "$DIST_DIR/ai-studio"
cp --remove-destination "$ROOT_DIR/tauri-desktop/icons/icon.png" "$DIST_DIR/ai-studio-v2.png"
chmod +x "$DIST_DIR/ai-studio-desktop" "$DIST_DIR/ai-studio"

cat > "$DIST_DIR/ai-studio-v2.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=AI Studio v2
Comment=Clean-Room Rust Coding Agent (Qwen Code + Gemini CLI Desktop)
Exec=$DIST_DIR/ai-studio-desktop
Icon=$DIST_DIR/ai-studio-v2.png
Terminal=false
Categories=Development;IDE;
StartupNotify=true
EOF

if [[ "${1:-}" == "--install" || "${1:-}" == "--install-only" ]]; then
  mkdir -p "$HOME/.local/bin" "$HOME/.local/share/applications" "$HOME/.local/share/icons/hicolor/128x128/apps"
  cp --remove-destination "$DIST_DIR/ai-studio-desktop" "$HOME/.local/bin/ai-studio-desktop"
  cp --remove-destination "$DIST_DIR/ai-studio" "$HOME/.local/bin/ai-studio"
  cp --remove-destination "$DIST_DIR/ai-studio-v2.png" "$HOME/.local/share/icons/hicolor/128x128/apps/ai-studio-v2.png"
  sed "s|$DIST_DIR/ai-studio-desktop|$HOME/.local/bin/ai-studio-desktop|g; s|$DIST_DIR/ai-studio-v2.png|ai-studio-v2|g" \
    "$DIST_DIR/ai-studio-v2.desktop" > "$HOME/.local/share/applications/ai-studio-v2.desktop"
  echo "==> Installed to $HOME/.local/bin and Linux Application Menu (AI Studio v2)!"
fi

echo "==> Done! Launch Desktop App with:"
echo "    $DIST_DIR/ai-studio-desktop"
