#!/usr/bin/env bash
# Starts voice control with Claude: a local whisper.cpp server for speech to
# text, then the DeskDive daemon, which listens for the wake word and hands each
# command to the `claude-agent` brain.
#
#   scripts/claude-voice.sh          start (idempotent)
#   scripts/claude-voice.sh restart  reload the daemon after a rebuild or config change
#   scripts/claude-voice.sh stop     stop the daemon and the whisper server
#   scripts/claude-voice.sh status
#
# Overrides: WHISPER_MODEL (ggml model path), WHISPER_PORT (default 8178, must
# match the endpoint of the speech provider in deskdive.toml), DESKDIVE, and
# the recognizer settings measured in tools/voice-eval/README.md:
#   WHISPER_LANG    he (default) | auto | en. Forcing Hebrew transcribed this
#                   corpus's Hebrew, English and mixed commands as well as auto
#                   and twice as fast (about 0.6 s instead of 1.2 s).
#   WHISPER_PROMPT  a list of names, not a sentence. A Hebrew sentence makes a
#                   forced-Hebrew whisper translate English speech; the word
#                   "Glossary:" leaks into transcripts; a bare "Claude" makes
#                   whisper drop it.
#   WHISPER_VAD_MODEL  Silero model for whisper's own voice check, which stops
#                   coughs and clicks from becoming "Thank you." or "תודה".
#                   Skipped when the file is missing; WHISPER_VAD_MODEL=none
#                   turns it off.
# These flags apply when the whisper server starts: run `stop`, then `start`.
# `restart` reloads only the daemon.
#
# DESKDIVE_CLAUDE_COMPACT_WINDOW (default 200000 here) is the context size at
# which Claude's conversation compacts itself; without it a conversation only
# compacts near the model's full window.
#
# DESKDIVE_SAVE_CLIPS=<dir> saves each utterance the daemon cut as a WAV file
# with its transcript next to it (off by default; for tuning only).
set -euo pipefail

deskdive="${DESKDIVE:-$HOME/.local/bin/deskdive}"
model="${WHISPER_MODEL:-$HOME/models/whisper/ggml-large-v3-turbo.bin}"
language="${WHISPER_LANG:-he}"
prompt="${WHISPER_PROMPT:-קלוד, Claude. Chrome, Gmail, Slack, GitHub, Google, KELA, ke-la.com, VS Code.}"
vad_model="${WHISPER_VAD_MODEL:-$HOME/models/vad/ggml-silero-v6.2.0.bin}"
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
      vad=()
      if [ -f "$vad_model" ]; then
        vad=(--vad -vm "$vad_model" -vp 200)
      elif [ "$vad_model" != none ]; then
        echo "No Silero model at $vad_model; whisper runs without its voice check. Download it with:" >&2
        echo "  curl -L -o $vad_model --create-dirs https://huggingface.co/ggml-org/whisper-vad/resolve/main/ggml-silero-v6.2.0.bin" >&2
      fi
      nohup "$server" -m "$model" --host 127.0.0.1 --port "$port" \
        --inference-path /v1/audio/transcriptions -l "$language" \
        --prompt "$prompt" --suppress-nst ${vad[@]+"${vad[@]}"} \
        >"$state/whisper-server.log" 2>&1 &
      echo $! >"$pidfile"
      for _ in $(seq 1 60); do whisper_up && break; sleep 0.5; done
      whisper_up || { echo "whisper-server did not start, see $state/whisper-server.log" >&2; exit 1; }
    fi
    echo "Speech to text ready on 127.0.0.1:$port"
    if "$deskdive" daemon status >/dev/null 2>&1; then
      echo "DeskDive daemon already running. Use '$0 restart' to reload it."
    else
      # Each transcript and whether it carried the wake word goes to the daemon
      # log (~/.config/deskdive/run/daemon.log), with every speech segment, every
      # dropped transcript and the cause of every stop. Override with DESKDIVE_LOG.
      RUST_LOG="${DESKDIVE_LOG:-warn,deskdive::control::owner=info,deskdive::control::owner::dialogue=debug,deskdive::early=info,deskdive::models::brain::claude_agent=info,deskdive::desktop::macos::monitor=info,deskdive::models::speech=info}" \
        DESKDIVE_CLAUDE_COMPACT_WINDOW="${DESKDIVE_CLAUDE_COMPACT_WINDOW:-200000}" \
        "$deskdive" daemon start
    fi
    ;;
  restart)
    "$deskdive" daemon stop >/dev/null 2>&1 || true
    for _ in $(seq 1 40); do "$deskdive" daemon status >/dev/null 2>&1 || break; sleep 0.25; done
    exec "$0" start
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
    echo "usage: $0 [start|restart|stop|status]" >&2
    exit 2
    ;;
esac
