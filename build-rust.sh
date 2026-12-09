#!/bin/bash
#
# Compila el backend Rust y copia el binario a ~/deskdeck-bridge/deskdeck.
#
set -euo pipefail

export PATH="$HOME/.cargo/bin:/opt/local/bin:/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin"

DIR="$(cd "$(dirname "$0")" && pwd)"

if ! command -v cargo >/dev/null 2>&1; then
  echo "ERROR: cargo no encontrado." >&2
  echo "Instala Rust con: curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh" >&2
  exit 1
fi

echo "Compilando DeskDeck (Rust, release)…"
cargo build --release --manifest-path "$DIR/backend/Cargo.toml"

cp "$DIR/backend/target/release/deskdeck" "$DIR/deskdeck"
chmod +x "$DIR/deskdeck"

SIZE="$(ls -lh "$DIR/deskdeck" | awk '{print $5}')"
echo "Listo: $DIR/deskdeck ($SIZE)"
