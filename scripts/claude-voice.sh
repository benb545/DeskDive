#!/usr/bin/env bash
# Starts voice control with Claude: a local whisper.cpp server for speech to
# text, then the DeskDive daemon, which listens for the wake word and hands each
# command to the `claude-agent` brain.
#
#   scripts/claude-voice.sh          start (idempotent)
#   scripts/claude-voice.sh stop     stop the daemon and the whisper server
#   scripts/claude-voice.sh status
#
# Overrides: WHISPER_MODEL (ggml model path), WHISPER_PORT (default 8178, must
# match the endpoint of the speech provider in deskdive.toml), DESKDIVE.
set -euo pipefail

deskdive="${DESKDIVE:-$HOME/.local/bin/deskdive}"
model="${WHISPER_MODEL:-$HOME/models/whisper/ggml-large-v3-turbo.bin}"
port="${WHISPER_PORT:-8178}"
state="$HOME/.local/state/deskdive"
pidfile="$state/whisper-server.pid"
mkdir -p "$state"

whisper_up() { curl -fsS -o /dev/null "http://127.0.0.1:$port/" 2>/dev/null; }

case "${1:-start}" in
  start)
    if ! whisper_up; then
      server="$(command -v whisper-server || echo /opt/homebrew/bin/whisper-server)"
      [ -x "$server" ] || { echo "whisper-server not found. brew install whisper-cpp" >&2; exit 1; }
      [ -f "$model" ] || { echo "Whisper model not found at $model. Set WHISPER_MODEL." >&2; exit 1; }
      nohup "$server" -m "$model" --host 127.0.0.1 --port "$port" \
        --inference-path /v1/audio/transcriptions -l auto \
        >"$state/whisper-server.log" 2>&1 &
      echo $! >"$pidfile"
      for _ in $(seq 1 60); do whisper_up && break; sleep 0.5; done
      whisper_up || { echo "whisper-server did not start, see $state/whisper-server.log" >&2; exit 1; }
    fi
    echo "Speech to text ready on 127.0.0.1:$port"
    "$deskdive" daemon start
    ;;
  stop)
    "$deskdive" daemon stop || true
    if [ -f "$pidfile" ]; then
      kill "$(cat "$pidfile")" 2>/dev/null || true
      rm -f "$pidfile"
    fi
    ;;
  status)
    whisper_up && echo "whisper-server: up on $port" || echo "whisper-server: down"
    "$deskdive" daemon status || true
    ;;
  *)
    echo "usage: $0 [start|stop|status]" >&2
    exit 2
    ;;
esac
