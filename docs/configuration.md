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

- Install the sidecar once with `scripts/install-claude-agent.sh`, and again after updating DeskDive: a sidecar older than the daemon is refused with a message saying so. It goes to `~/.local/share/deskdive/claude-agent`, or set `DESKDIVE_CLAUDE_AGENT` to another `agent.mjs`. Node 18 or newer is found on `PATH`, in nvm, or through `DESKDIVE_NODE`.
- Claude keeps one conversation for the whole session, so a follow-up such as "great, delete it" refers to what it just did. A pause, an interrupted command or the end of a command keep the conversation. A new one starts when you stop or reset the session, change the execution mode (the tools differ), when the sidecar stops or two turns in a row fail, or after 10 minutes without a command. `DESKDIVE_CLAUDE_IDLE_MINUTES` changes that limit; `0` keeps the conversation until the session stops. The daemon log says `Claude agent ready` once per conversation, with the SDK's conversation id.
- Put standing instructions of your own in `~/.config/deskdive/instructions.md`, next to `deskdive.toml`, for example the browser you use or how to address you. Its text is added after DeskDive's own rules at the start of every conversation; edits apply to the next one. `DESKDIVE_CLAUDE_INSTRUCTIONS` names another file.
- Compacting replaces the conversation with a summary of itself, so a long session stays fast and cheap. Ask for it by saying or typing "compact" or "compact the conversation", or choose Compact conversation in the Pill's quick panel; clients can send the `CompactConversation` panel action or call `ControlHandle::compact_conversation`. It runs only between commands. The SDK also compacts by itself when a conversation fills the model's context; `DESKDIVE_CLAUDE_COMPACT_WINDOW` (at least `100000` tokens) makes that happen sooner. Either way the pill shows `Compacting`, no command starts until it is done, and then the pill shows the start of the summary for a few seconds. The full summary is in the daemon log. A pause or stop stops waiting for it.
- `DESKDIVE_CLAUDE_TRACE=1` logs every SDK message type to the daemon log. `DESKDIVE_CLAUDE_CWD` changes the sidecar's working directory, `~/.config/deskdive/claude-agent` by default.
- Credentials are whatever Claude Code resolves on the machine: `ANTHROPIC_API_KEY` when set, otherwise the local Claude Code login. Anthropic's terms allow the claude.ai login for your own use; a product offered to other people must use an API key.
- The sidecar loads no Claude Code settings, hooks, skills, plugins, built-in tools or MCP servers other than the desktop tools, and keeps no transcripts on disk. With reply cards on (below) it also loads its own `deskdive-screen` plugin with the Skill tool, limited to that plugin's one skill.
- Reply cards (fork), `reply_cards` under `[control]`, on by default: Claude's replies and questions appear as cards next to the Pill, so you see what Claude said and can answer it. Claude is told to keep replies to one sentence of at most 20 words unless you ask for detail.
  - The text a command ends with becomes a card, without what Claude wrote before its last action. "Done." on its own shows nothing: the screen already shows the result. A detailed answer you asked for shows on wider reading cards, split between sentences over up to five cards; if even that is not enough, the last card ends with "…", and clients and the log still get the whole text.
  - A reply that ends with a question and lettered options (`A) …`, `B) …`) shows as a question card. Answer it by clicking an option, or by saying it. Without the wake word, words answer only within 90 s of the card appearing, and only when they are short (four words at most, fillers aside) and name exactly one option clearly: its letter ("B", "בי"), its place ("the second one", "השני") or words only that option has ("April"). Anything else said in the room is ignored, as before. With the wake word, words that clearly name an option answer it ("Claude, April"); other words run as an ordinary command, which Claude reads right after its question. The answer runs as the next command, "B) April, Globex (answer to: Which invoice?)".
  - While it works Claude can also use the `card` tool: to keep a progress card up, to point at a spot on the screen, or to ask a question and wait for the answer. While it waits, up to 90 s, the mouse and keyboard are yours and do not pause the command (Escape and "stop" still do), speech answers as above, and wake-word words that name no option go to Claude as your answer. A click or spoken answer goes back with a new screenshot. Without an answer in 90 s, Claude is told nobody answered.
  - Cards leave with a short fade when the next command starts (an answer included), on Stop, on New conversation, on Escape and on any pause; muting leaves them. They never appear in Claude's screenshots, and a click on a card is not a takeover. A card planned on interim words (`speculate` below) shows only once the final words keep the request.
  - Cost, measured on Claude Haiku 5.5: about 1,300 more input tokens per model call (the card tool, the reply rules and the Skill tool), all in the cached prefix. Claude reads the skill (about 750 tokens and one more model call) only when it uses the card tool.
  - Run `scripts/install-claude-agent.sh` again after updating: it copies the skill next to the sidecar. Without it, replies and the card tool still work, and the daemon log warns that the skill did not load.
  - `reply_cards = false` turns all of this off: no cards, no card tool, no skill, and Claude's plain one-sentence reply rule.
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
- Daemon log lines start with the local date and time to the millisecond. Each voice command adds one `Voice command timeline` line when it finishes (target `deskdive::control::owner::timeline`), with milliseconds from the start of speech to its first interim transcript, first addressed interim, end of speech, final transcript, the brain's turn, its first tool call and the first action on the desktop, then `end_to_action` and how the command ended. With `neural` the start and end of speech are the detector's: about 0.1 s after the first sound and 0.35 s after the last.
- Early start (fork), off by default, begins work on a spoken command before the utterance has ended:

  ```toml
  [control.early_start]
  mode = "prepare"   # off (default) | prepare | speculate
  ```

  `prepare` changes nothing you can see: at the first interim transcript that starts with the wake word it takes the screenshot the command will need and starts the Claude sidecar if none runs. The command uses that screenshot when it is under 2 s old and nothing was clicked, typed, scrolled or done on the desktop since; otherwise it takes a new one. Nothing happens for speech without the wake word, while a task runs, while paused, muted, editing or compacting.

  `interim_ms` (`0`, off, by default; `200` to `10000`, and only with `speech_sensitivity = "neural"`) also transcribes the utterance so far every `interim_ms` of speech while the user is still talking, up to 8 s into it. One request runs at a time and only the newest snapshot waits for it; each snapshot ends between words, and none is taken after the last word, while the detector still scores the fading voice. The Pill's caption then follows the speech, and `prepare` takes its screenshot at the first addressed interim, about 2.1 s before the end of speech instead of about 1.4 s after it. `speculate` starts Claude's turn once two interims in a row agree on at least two words of the command; with `500` that happened in 24 of 42 recorded commands, a median 0.2 s after the end of speech and 1.2 s before the final transcript. The cost is recognizer time, and only while you speak: about 6 requests per command, the recognizer busy 72% of the time. whisper-server serves one request at a time and finishes requests the daemon has dropped, so an interim still running when you stop can delay the final transcript; with `500` that happened in 12 of 42 commands, by at most 0.23 s, and the median final transcript arrived no later than without interims (measured in `tools/voice-eval/README.md`). `500` is the suggested value; `700` loads the recognizer less (5 requests per command) and starts Claude's turn later (a median 0.6 s after the end of speech).

  `speculate` (the `claude-agent` brain only) also starts Claude's turn on the interim words. Nothing it asks for reaches the desktop or the HUD until the final transcript, and its text and speech wait too. Then:
  - the same words: the held actions run in order and the turn goes on;
  - more words after the interim ones: the final words are sent into the running turn; opening or focusing an app, looking, waiting and drawing run, and typing, clicks, keys and stop are answered as not run, for Claude to redo if they still fit;
  - other words: they are sent into the turn and only looking and waiting run.

  It starts at most once per utterance, on at least two words of command (with `interim_ms`, words two interims in a row agree on), only while nothing runs and once the early screenshot is taken, and never for stop, cancel, remember, dictation, compaction or instant commands. A speculative turn that gets no command is stopped unseen: speech that turns out unaddressed or turned down, a click, key or scroll, an utterance that ends without a transcript, 20 s without a final one, an error or a compaction. The conversation keeps its interim message. After three of those in ten minutes speculation waits until the oldest is ten minutes old. Log target `deskdive::early` records each start, held action and outcome, and the timeline line adds `speculative=+ms speculation=confirmed|extended|superseded|abandoned held=N`. Suggested lines:

  ```toml
  [control]
  speech_sensitivity = "neural"
  min_silence_ms = 1000
  early_asr_ms = 300

  [control.early_start]
  mode = "speculate"   # or "prepare" to only take the screenshot early
  interim_ms = 500
  ```
- The Pill captions what the microphone hears while the session is listening, the wake word included: neutral for speech without it, so you can see it was heard and ignored, lit once the wake word is heard, and still lit after a lone wake word until the command that follows. Words that two transcripts in a row agree on count as settled. The caption clears when the words are turned down as not a command or the utterance ends without a transcript. Speech while a task runs is not captioned.
- `pointer_takeover` under `[control]` (fork) sets what moving the mouse does while a command runs: `any` (the default) pauses at any motion past 6 px, as upstream does; `deliberate` pauses only when the pointer travels 150 px or more within half a second, so resting a hand on the mouse or bumping it does not count; `never` lets it move freely. A click, a key, a scroll and Escape pause in every mode. Dragging DeskDive's own windows (the Pill, Jupie, the quick panel or a card) is not a takeover in any mode: motion counts again once the button is released. The Pill then says why next to "Paused", without the error look, for example "You moved the mouse. Say “Claude, continue”" (with the first wake word; without wake words, "Press Resume to go on"), and the command is kept: Resume, or the wake word followed by "continue" ("Claude, continue", "קלוד, תמשיך"), carries it on. Claude starts it again if it had not read it yet, and otherwise continues with a note that the screen may have changed. Any other command replaces it.
- `DESKDIVE_SAVE_CLIPS=<dir>` in the daemon's environment saves each utterance it cut as a WAV file with its transcript in a `.txt` file next to it, including discarded ones and why. Off by default; the files hold your voice, so delete them after tuning.
- On several monitors, `follow_active_monitor = true` under `[control]` shows the Brain only the monitor holding the active window, checked again on every screenshot, instead of all displays squeezed into one image. `monitor_id`, when set, takes precedence.

## Execution modes, pacing, and HUD settings

Under `[control]`:
- `execution_mode`:
  - `"yolo"` (fork addition, alias `"no_confirm"`): runs every action directly, including the ones `standard` always confirms (Enter, Delete, Cmd+Q, "send", "delete", shell words). No `Confirm` card appears. Physical takeover, double `Escape`, `Stop` and the repeat guard still interrupt. It can only be chosen locally (settings file or `deskdive ui`); MCP clients and models cannot switch into it.
  - `"standard"` (default): runs routine actions directly and pauses risky actions at the local `Confirm` card.
  - `"confirm_all"`: asks for local confirmation before every action.
  - `"dry_run"`: plans and reports actions without touching the desktop (`executed = false`).
- `pacing`:
  - `"quick"`: minimal pause before clicking.
  - `"standard"` (default): balanced human-readable motion.
  - `"calm"`: adds a `300 ms` pre-click guard; any user pointer movement past the guard threshold (`3 px` observed on 2x macOS M4) cancels the click cleanly.

Under `[ui]`:
- `locale`: `"en"`, `"zh-cn"`, `"ja"`, `"ko"`, `"es"`, `"pt-br"`, `"ru"`
- `hud_style`: `"pill"`, `"companion"`, `"tray_only"`, `"jupie"`
  - `"jupie"` shows Jupie, an animated orb character, in place of the Pill. Its face and aura follow what DeskDive is doing and the microphone level, captions appear in a glass pill beside it, clicking it opens the quick panel, and Claude's cards stack from it.
  - Jupie is available on macOS only. Elsewhere this setting shows the Pill.
- `hud_anchor`: `"top_left"`, `"top_right"`, `"middle_left"`, `"middle_right"`, `"bottom_left"`, `"bottom_right"`. Places the `companion` style; the `pill` style uses `hud_position`.
- `hud_position`: where the Pill was last dropped, for example `{ monitor = "69733382", x = 0.5, y = 0.0 }`. On macOS, drag the Pill by its body to move it; DeskDive daemon sessions save the drop here. `x` and `y` are fractions (`0.0` to `1.0`) of the free room on that monitor's work area. If the monitor is gone, the same fractions apply on `monitor_id` or the primary monitor. Remove the line to put the Pill back at the top center.
- `hud_scale`: `0.5` to `3.0`

These preferences can be changed persistently in `deskdive ui` (`4 System`) or by editing `deskdive.toml`, and temporarily overridden per command via `--locale`, `--hud-style`, `--hud-anchor`, `--hud-scale`, and `--skin`.

The Pill's quick panel (click the Pill's body) shows the session status and model route, Pause or Resume, Mic on or off, Stop or Start, New conversation, Compact conversation, and Quit. Compact conversation is dimmed while a command runs, while a compaction is under way, and when the session is stopped. A stopped Pill shows Start, which brings the session back to listening.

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
