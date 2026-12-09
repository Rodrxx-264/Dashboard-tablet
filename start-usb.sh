#!/bin/bash
#
# DeskDeck USB bridge
# Verifica la tablet Android, activa adb reverse y asegura que Node esté vivo.
#
# Uso:
#   ./start-usb.sh            # arranca servidor si hace falta y abre la tablet
#   ./start-usb.sh --no-open  # no abre el navegador de la tablet
#

export PATH="/opt/local/bin:/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin"

DIR="$(cd "$(dirname "$0")" && pwd)"
PORT=8765
LOG="$DIR/deskdeck.log"
BIN="$DIR/deskdeck"
OPEN_TABLET=1

if [ "${1:-}" = "--no-open" ]; then
  OPEN_TABLET=0
fi

find_node() {
  local candidate
  for candidate in /opt/local/bin/node /usr/local/bin/node /opt/homebrew/bin/node; do
    if [ -x "$candidate" ]; then
      echo "$candidate"
      return 0
    fi
  done
  if command -v node >/dev/null 2>&1; then
    command -v node
    return 0
  fi
  return 1
}

find_adb() {
  local candidate
  if command -v adb >/dev/null 2>&1; then
    command -v adb
    return 0
  fi
  for candidate in \
    "$HOME/Library/Android/sdk/platform-tools/adb" \
    "/opt/local/bin/adb" \
    "/usr/local/bin/adb" \
    "/opt/homebrew/bin/adb"; do
    if [ -x "$candidate" ]; then
      echo "$candidate"
      return 0
    fi
  done
  return 1
}

ADB="$(find_adb)" || {
  echo "ERROR: adb no encontrado. Instala Android Platform Tools." >&2
  exit 1
}

BACKEND=""
if [ -x "$BIN" ]; then
  BACKEND="rust"
else
  NODE="$(find_node)" || {
    echo "ERROR: no hay binario Rust ($BIN) ni Node.js disponible." >&2
    echo "Compila el backend con ./build-rust.sh" >&2
    exit 1
  }
  BACKEND="node"
fi

echo "DeskDeck"
if [ "$BACKEND" = "rust" ]; then
  echo "  Backend: Rust ($BIN)"
else
  echo "  Backend: Node ($NODE) — modo heredado"
fi
echo "  ADB:  $ADB"

DEVICE="$("$ADB" devices | awk 'NR > 1 && $2 == "device" { print $1; exit }')"

if [ -z "$DEVICE" ]; then
  echo "ERROR: no hay ninguna tablet Android conectada por USB." >&2
  echo "Conecta la tablet, activa Depuración USB y acepta la huella RSA." >&2
  "$ADB" devices
  exit 1
fi

echo "  Tablet: $DEVICE"

# 1. Redirigir el puerto del Mac al localhost de la tablet.
if ! "$ADB" -s "$DEVICE" reverse tcp:"$PORT" tcp:"$PORT"; then
  echo "ERROR: no se pudo activar adb reverse." >&2
  exit 1
fi

echo "  adb reverse tcp:$PORT tcp:$PORT activo"

# 2. Comprobar el servidor; arrancarlo si no responde.
if /usr/bin/curl -fsS --max-time 2 "http://127.0.0.1:$PORT/health" >/dev/null 2>&1; then
  echo "  Servidor ya está activo en 127.0.0.1:$PORT"
else
  echo "  Servidor no responde. Arrancando..."
  if [ "$BACKEND" = "rust" ]; then
    nohup "$BIN" >>"$LOG" 2>&1 &
  else
    nohup "$NODE" "$DIR/server.js" >>"$LOG" 2>&1 &
  fi
  SERVER_PID=$!
  sleep 0.5

  if /usr/bin/curl -fsS --max-time 2 "http://127.0.0.1:$PORT/health" >/dev/null 2>&1; then
    echo "  Servidor iniciado (PID $SERVER_PID). Log: $LOG"
  else
    echo "ERROR: el servidor no arrancó. Revisa $LOG" >&2
    exit 1
  fi
fi

# 3. Abrir DeskDeck en el navegador de la tablet.
if [ "$OPEN_TABLET" -eq 1 ]; then
  "$ADB" -s "$DEVICE" shell am start \
    -a android.intent.action.VIEW \
    -d "http://localhost:$PORT" >/dev/null 2>&1 || true
  echo "  Abriendo http://localhost:$PORT en la tablet"
fi

echo "Listo. Mantén la tablet conectada; si se desconecta, vuelve a ejecutar este script."
