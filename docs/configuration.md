# Configuration Guide (`deskdive.toml` v1)

DeskDive stores configuration in `~/.config/deskdive/deskdive.toml` (or pass `--config <FILE>` on any command). Secrets never belong in `deskdive.toml`.

See the full annotated template in [`deskdive.example.toml`](../deskdive.example.toml).

## Why five roles (and why you only need one model)

DeskDive separates desktop automation into five independent roles under `[routing]`:

| Role | What it does | Built-in default (no model needed) |
| --- | --- | --- |
| `speech` | Turns voice into text or forwards realtime audio | `"disabled"` (or `"passthrough"` for realtime voice+screen models) |
| `brain` | Reads the goal and screenshot, plans the next step | **Required for standalone `deskdive run`** |
| `decide` | Fast yes/no/choice guardrails (addressability, risk checks) | `"local"` (built-in deterministic rules) |
| `motor` | Translates a target into pointer coordinates | `"direct"` (direct coordinates, zero CUDA) |
| `verify` | Checks whether an action changed the expected screen/window state | `"os"` (instant OS predicate checks, zero CUDA) |

You can reuse one provider across multiple roles and override `model` per role, just like the default template in `deskdive.example.toml`:

```toml
version = 1

[providers.shared]
kind = "deepseek-chat"
endpoint = "https://api.deepseek.com"
api_key_env = "DEEPSEEK_API_KEY"
credential_name = "work"
thinking = false

[routing]
speech = "disabled"
brain = { provider = "shared", model = "deepseek-chat" }
decide = "local"
motor = "direct"
verify = { provider = "shared", model = "deepseek-reasoner" }

[control]
model_timeout_secs = 60
action_block_enabled = false

[ui]
locale = "en"
hud_scale = 1.0
```

## Explicit model IDs (no hidden stale defaults)

Starting in `v0.4.0`, generic and local provider kinds do **not** silently inject hardcoded legacy model IDs. Set `model = "<your-model-id>"` explicitly (either on `[providers.<name>]` or per role inside `[routing]`) for:

- `openai`, `openai-compat`, `openai-compatible`, `openai-responses`
- `anthropic`
- `gemini-http`
- `ollama`
- `openai-transcribe`
- `cerebras`
- `sglang-omni`, `openai-grounding`

If `model` is omitted on these kinds, DeskDive returns a configuration error. Official single-protocol endpoints keep aligned defaults: `deepseek-chat` -> `deepseek-chat`, `gemini-live` -> `gemini-4-live`, and `qwen-omni-realtime` -> `qwen3.8-omni-flash-realtime`.

## Storing API keys privately

Use either standard environment variables (`DEEPSEEK_API_KEY`, `GEMINI_API_KEY`, `DASHSCOPE_API_KEY`, `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`) or DeskDive's owner-only credentials store (`~/.config/deskdive/env`, `chmod 600`):

```sh
# Preferred: reads one secret from stdin (never appears in process argv)
printf '%s\n' "$DEEPSEEK_API_KEY" | deskdive credential set work

# Inspect stored key names (values are never printed)
deskdive credential list
```

Local loopback endpoints (`127.0.0.1`, `localhost`) skip API keys unless you explicitly set `api_key_env` or `credential_name`.

## Claude through the Claude Agent SDK (fork addition)

The `claude-agent` provider kind runs Claude as the brain through the [Claude Agent SDK](https://code.claude.com/docs/en/agent-sdk). DeskDive starts a small Node sidecar (`sidecar/claude/agent.mjs`). The SDK owns the conversation and the agent loop. Every desktop tool call comes back to DeskDive and passes the same validation and admission gate as any other brain, and each result is answered with a fresh screenshot.

```toml
[routing]
speech = "whisper"
brain = "claude"

[providers.claude]
kind = "claude-agent"
model = "claude-haiku-5-5"   # default; any Claude model id
reasoning_effort = "low"     # default; low | medium | high | xhigh | max
# vision_max_edge = 1568     # default for this kind
# timeout_secs = 300         # default for this kind: one turn spans several calls

[providers.whisper]
kind = "openai-transcribe"
endpoint = "http://127.0.0.1:8178/v1"   # local whisper.cpp server, no key
model = "whisper-1"
```

- Install the sidecar once with `scripts/install-claude-agent.sh`. It goes to `~/.local/share/deskdive/claude-agent`, or set `DESKDIVE_CLAUDE_AGENT` to another `agent.mjs`. Node 18 or newer is found on `PATH`, in nvm, or through `DESKDIVE_NODE`.
- Credentials are whatever Claude Code resolves on the machine: `ANTHROPIC_API_KEY` when set, otherwise the local Claude Code login. Anthropic's terms allow the claude.ai login for your own use; a product offered to other people must use an API key.
- The sidecar loads no Claude Code settings, hooks, skills, plugins, built-in tools or MCP servers other than the desktop tools, and keeps no transcripts on disk.
- Replies are not spoken by default. `DESKDIVE_CLAUDE_SPEAK=1` speaks them with macOS `say` through DeskDive's own audio output, so the microphone ignores them; `DESKDIVE_CLAUDE_VOICE` picks a voice, and Hebrew replies use Carmit.
- `scripts/claude-voice.sh` starts the whisper.cpp server and the daemon (`stop` and `status` too). It runs whisper with Hebrew forced, a list of names as the prompt, non-speech tokens suppressed and Silero's voice check when `~/models/vad/ggml-silero-v6.2.0.bin` exists; `WHISPER_LANG`, `WHISPER_PROMPT` and `WHISPER_VAD_MODEL` override them (see the script header). With an always-on microphone and the `yolo` mode, keep `wake_enabled = true` so that only speech starting with a wake word is acted on.
- With wake words on, the microphone stays open while the session is paused or stopped. A command that starts with a wake word resumes the session and runs as a new turn; other speech leaves it paused. The daemon log names the cause of every pause.
- In a quiet room where speech at normal volume is missed or its first word is clipped, `speech_sensitivity = "high"` under `[control]` lowers the energy gate's onset to twice the learned floor, lets speech raise that floor more slowly and keeps 400 ms of audio from before the onset. The default `standard` keeps the upstream tuning, which also suits noisy microphones. The daemon log shows each onset's level and floor.
- `speech_sensitivity = "neural"` (fork) replaces the energy gate with a small neural voice detector built into DeskDive (Earshot, no download). It tells speech from a fan, a cough or a click by its sound rather than its loudness, so the macOS input volume no longer decides what is heard, and it keeps 600 ms of audio from before the onset. An utterance ends after `min_silence_ms` without voice; when the interim transcript at that pause stops mid-phrase ("open Chrome and", "תפתח את"), it waits that long once more. Less than 350 ms of voice (or `min_speech_ms`, if longer) is dropped as a sound, and so are transcripts that are only a sound annotation ("*cough*", "[Music]") or a phrase whisper invents for noise ("Thank you.", "תודה") on under 2 s of voice. Suggested lines, measured in `tools/voice-eval/README.md`:

  ```toml
  [control]
  speech_sensitivity = "neural"
  min_silence_ms = 1000
  early_asr_ms = 300
  ```
- At each pause of `early_asr_ms` the daemon transcribes the utterance so far and offers it as a preview (`Partial`); the final transcript reuses it when no speech followed. Speech that resumes retracts the preview (an empty `Partial`); in `neural` mode the transcript of that pause is still offered when it arrives, as the utterance so far, and is not reused. The neural detector counts a pause from about 350 ms after the last sound, so `early_asr_ms = 300` previews pauses of about 650 ms and `100` pauses of about 450 ms.
- The last word of a wake word that has at least four letters also matches spellings that sound like it, at the start of a transcript only: "Claude" matches "Clod", "Cloud", "Clawed", "Klaud", "Clause", "קלאוד", "כלוד", "ל-קלוד" and "לוד" (its first consonant clipped), but not "Cloudy", "Closed", "Cold" or "כלומר". A sentence that starts with "Cloud" is therefore addressed. Other wake words keep their exact spelling.
- The daemon log explains every lost command: each speech segment with its outcome (`committed`, `discarded` and why, `rolled` at 30 s), each dropped transcript with its reason, each transcript ignored for lacking a wake word, and the source of every stop or pause (spoken stop, three claps with their peaks and gaps, overlay button, panel, CLI or MCP request, closed channel).
- `DESKDIVE_SAVE_CLIPS=<dir>` in the daemon's environment saves each utterance it cut as a WAV file with its transcript in a `.txt` file next to it, including discarded ones and why. Off by default; the files hold your voice, so delete them after tuning.
- On several monitors, `follow_active_monitor = true` under `[control]` shows the Brain only the monitor holding the active window, checked again on every screenshot, instead of all displays squeezed into one image. `monitor_id`, when set, takes precedence.

## Execution modes, pacing, and HUD settings

Under `[control]`:
- `execution_mode`:
  - `"yolo"` (fork addition, alias `"no_confirm"`): runs every action directly, including the ones `standard` always confirms (Enter, Delete, Cmd+Q, "send", "delete", shell words). No `Confirm` card appears. Physical takeover, double `Escape`, `Stop` and the repeat guard still interrupt. It can only be chosen locally (settings file, `deskdive ui`, HUD panel); MCP clients and models cannot switch into it.
  - `"standard"` (default): runs routine actions directly and pauses risky actions at the local `Confirm` card.
  - `"confirm_all"`: asks for local confirmation before every action.
  - `"dry_run"`: plans and reports actions without touching the desktop (`executed = false`).
- `pacing`:
  - `"quick"`: minimal pause before clicking.
  - `"standard"` (default): balanced human-readable motion.
  - `"calm"`: adds a `300 ms` pre-click guard; any user pointer movement past the guard threshold (`3 px` observed on 2x macOS M4) cancels the click cleanly.

Under `[ui]`:
- `locale`: `"en"`, `"zh-cn"`, `"ja"`, `"ko"`, `"es"`, `"pt-br"`, `"ru"`
- `hud_style`: `"pill"`, `"companion"`, `"tray_only"`
- `hud_anchor`: `"top_left"`, `"top_right"`, `"middle_left"`, `"middle_right"`, `"bottom_left"`, `"bottom_right"`
- `hud_scale`: `0.5` to `3.0`

These preferences can be changed persistently in `deskdive ui` (`4 System`) or by editing `deskdive.toml`, and temporarily overridden per command via `--locale`, `--hud-style`, `--hud-anchor`, `--hud-scale`, and `--skin`.

## Optional local recording, watch, EOT, and provider timeouts

- `[recording]` (human-initiated only via CLI/TUI/popover; never exposed to AI models or MCP):
  - `output_dir`: target directory for finalized MP4 files (defaults to `~/.config/deskdive/recordings`).
  - `include_hud`: `true` by default; `false` omits DeskDive's HUD when supported by the OS recorder (on Windows without capture exclusion support, returns a clean unsupported error).
  - `max_disk_mb`: optional positive cap; old recordings are never auto-deleted (stops cleanly when full).
- `[watch]` (optional passive local-first monitor; holds zero desktop control authority):
  - `enabled`: `false` by default; `interval_ms` (default `2000`), `allow_remote` (`false`), optional `max_calls`, optional `condition`.
- `[control.speech_eot]` (optional external HTTP end-of-turn sidecar):
  - `enabled`: `false` by default; optional `endpoint`, `timeout_ms`, and `threshold` (`0.0` to `1.0`).
- Per-provider `[providers.<name>]` fields: optional `timeout_secs` (must be `>= 1`), `vision_max_edge` and `vision_detail` (`auto`, `low`, `high` or `original`; Gemini Live maps `low`/`high` to `mediaResolution`, which trades image tokens for detail).

## Network proxies

Model HTTP requests honor `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` (and lowercase variants) plus `NO_PROXY`, including `http://`, `https://` and `socks5://` / `socks5h://` proxies. WebSocket model connections connect directly without env proxies. Connectivity probes used by `doctor` and `provider test` stay direct.

## Upgrading from v0.3

Existing `v0.3` configs (`[profiles.*]` + string `[routing]`) continue to load automatically in `v0.4.1`. To convert your file to `version = 1` cleanly:

```sh
# Preview the exact unified diff without modifying anything
deskdive config migrate

# Apply the migration after saving a private backup
deskdive config migrate --apply
```

Run `deskdive config show --json` afterwards to verify the resolved providers and role bindings.
