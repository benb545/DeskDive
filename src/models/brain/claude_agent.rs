//! Claude through the Claude Agent SDK. A Node sidecar (`sidecar/claude`) owns the
//! conversation and the agent loop; DeskDive owns the desktop. Each desktop tool
//! call arrives from the sidecar, passes the same validation, envelope and
//! admission gate as every other brain, and is answered with the result and a
//! fresh screenshot. The sidecar uses whatever credentials Claude Code resolves
//! on this machine: `ANTHROPIC_API_KEY` when set, otherwise the local login.
//!
//! One sidecar is one conversation. It belongs to the DeskDive session, not to
//! a command: it outlives each opened stream, so a pause, an interrupted command
//! or the end of a turn keep what Claude has seen and done. A new conversation
//! starts when the user stops or resets the session, the tool set changes, the
//! sidecar stops, two turns in a row fail, or no command came for
//! [`CONVERSATION_IDLE_LIMIT`].
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use futures::{FutureExt, StreamExt};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
    sync::{Mutex, mpsc},
    time::Instant,
};

use super::{
    MotorMode, Usage, UsageMeter, Vision, anthropic,
    history::{HttpEpoch, declarations_for_mode, tool_allowed},
    media,
    tools::{self, Scene},
    transport::{Events, output},
};
use crate::{
    control::ExecutionMode,
    desktop::Observation,
    models::{
        Brain, BrainEvent, BrainInput, CompactTrigger, Compaction, CompactionEvent, Ctx, Input,
        ModelError, Output, ProfileConfig,
    },
};

pub(crate) const DEFAULT_MODEL: &str = "claude-haiku-5-5";
/// Claude reads images up to this edge at full detail. A multi-monitor desktop
/// at DeskDive's usual 1024 leaves each monitor a few hundred pixels wide.
const DEFAULT_VISION_EDGE: u32 = 1568;
const SEMANTIC_INTENTS: [&str; 4] = ["launch_app", "focus_window", "open_url", "clipboard_paste"];
const DEFAULT_EFFORT: &str = "low";
const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
/// A conversation that heard no command for this long starts over with the
/// next one. `DESKDIVE_CLAUDE_IDLE_MINUTES` overrides it; 0 never expires.
pub(crate) const CONVERSATION_IDLE_LIMIT: Duration = Duration::from_secs(10 * 60);
/// The version of the sidecar protocol in `sidecar/claude/agent.mjs`.
/// 4: `init` takes `cards`, which loads the on-screen skill, and `ready`
/// lists the skills that loaded.
const SIDECAR_PROTOCOL: u64 = 4;
/// A call Claude made before it read the words the owner steered with.
const NOT_RUN: &str = "Not run: you planned this before the user finished speaking. Read their final words and do it again if it is still needed.";
const OUTDATED_SIDECAR: &str = "The Claude agent sidecar is out of date. Run scripts/install-claude-agent.sh again.";

const SYSTEM: &str = "\
You are DeskDive, a voice-driven assistant that operates the user's computer \
through the desktop tools. The user speaks a request; you carry it out on screen.

- The request reaches you through speech recognition, in Hebrew, English or \
both in one sentence, so app names, product names and technical words are \
often misspelled or replaced by a word that sounds alike (\"item\" for iTerm). \
Read the request by sound and by context: what is on screen, which apps \
exist, what was said earlier in the conversation. Act on the most plausible \
reading; ask only when two readings would lead to different actions that matter.
- Each user message and each tool result carries the newest screenshot. It can \
span several monitors side by side; black areas are gaps between monitors, \
never click them. Points are fractions of that screenshot: (0,0) top left, \
(1,1) bottom right. Drawing uses the same fractions, never pixels: a box's x, \
y, width and height are fractions of the screenshot, and a circle's radius is \
a fraction of the screenshot width.
- Prefer reliable routes over hunting for small targets: keyboard shortcuts, \
typing, and semantic_action, whose intent is exactly one of launch_app (start \
or bring forward an app by name, e.g. \"Google Chrome\"), focus_window (a \
window title), open_url (an http or https URL in the default browser) and \
clipboard_paste (paste the target text).
- To open a page in a particular browser: launch_app that browser, press Cmd+T \
for a new tab, type the address, press Return.
- Finish the task on screen. When asked to find or look up something, open the \
best result and leave it showing. Do not stop at a list of results, and do not \
describe what you would do instead of doing it.
- Before clicking a small or crowded target you are unsure of, call inspect \
with that target. The next screenshot marks where it was found; click only \
when the mark is on the right control.
- After every action, check the new screenshot before the next step. If an \
action did not do what you expected, try a different way, up to twice, before \
you report that it failed: click the item's own text, use the keyboard, or \
hover a menu that opens on hover. Do not repeat the same action.
- If the control you need is not visible or is ambiguous, say so instead of \
guessing a position.
- Every message continues the same conversation. Follow-ups such as \"delete \
it\", \"the second one\" or \"undo that\" refer to what you just did or showed.
- The user is at the computer and can take over at any time, so do not ask \
for permission for ordinary steps. Ask only when the request itself is unclear.";
/// How a turn ends when replies are not shown as cards.
const PLAIN_REPLY: &str = "- When done, answer in one short plain sentence, no markdown.";
const NO_STOP: &str = "- Never call stop to finish a task; just reply.";
/// The skill the sidecar loads when cards are on, as `plugin:skill`.
const SCREEN_SKILL: &str = "deskdive-screen:on-screen";

/// Optional spoken replies through macOS `say`, played by DeskDive's own audio
/// device so the microphone ignores them. Off unless `DESKDIVE_CLAUDE_SPEAK=1`;
/// `DESKDIVE_CLAUDE_VOICE` picks a voice. Hebrew replies use Carmit by default.
#[derive(Clone, Debug)]
struct Voice {
    say: PathBuf,
    voice: Option<String>,
}

impl Voice {
    fn resolve() -> Option<Self> {
        if !std::env::var("DESKDIVE_CLAUDE_SPEAK")
            .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "on" | "yes"))
        {
            return None;
        }
        let say = PathBuf::from("/usr/bin/say");
        executable(&say).then(|| Self {
            say,
            voice: std::env::var("DESKDIVE_CLAUDE_VOICE")
                .ok()
                .filter(|v| !v.trim().is_empty()),
        })
    }

    /// 24 kHz mono PCM, the rate the owner plays brain audio at.
    async fn speak(&self, text: &str) -> Result<Vec<i16>, ModelError> {
        let dir =
            std::env::temp_dir().join(format!("deskdive-say-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).map_err(|e| ModelError::Unavailable(e.to_string()))?;
        let file = dir.join("reply.wav");
        let mut command = Command::new(&self.say);
        let hebrew = text.chars().any(|c| ('\u{0590}'..='\u{05FF}').contains(&c));
        match (&self.voice, hebrew) {
            (Some(voice), _) => {
                command.arg("-v").arg(voice);
            }
            (None, true) => {
                command.arg("-v").arg("Carmit");
            }
            (None, false) => {}
        }
        let status = command
            .arg("-o")
            .arg(&file)
            .arg("--data-format=LEI16@24000")
            .arg("--")
            .arg(text)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status()
            .await;
        let bytes = std::fs::read(&file);
        let _ = std::fs::remove_dir_all(&dir);
        match status {
            Ok(status) if status.success() => {
                wav_pcm(&bytes.map_err(|e| ModelError::Unavailable(e.to_string()))?)
            }
            _ => Err(ModelError::Unavailable("say failed".into())),
        }
    }
}

/// The samples of the `data` chunk of a 16-bit PCM WAV file.
fn wav_pcm(bytes: &[u8]) -> Result<Vec<i16>, ModelError> {
    let bad = || ModelError::Protocol("Unexpected WAV from say".into());
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(bad());
    }
    let mut at = 12;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        let body = at + 8;
        if id == b"data" {
            let end = body.saturating_add(size).min(bytes.len());
            return Ok(bytes[body..end]
                .chunks_exact(2)
                .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
                .collect());
        }
        at = body + size + (size & 1);
    }
    Err(bad())
}

/// Where the sidecar and the Node binary live. Both can be overridden with
/// `DESKDIVE_CLAUDE_AGENT` (path to agent.mjs) and `DESKDIVE_NODE`.
#[derive(Clone, Debug)]
struct Launch {
    node: Option<PathBuf>,
    script: Option<PathBuf>,
}

impl Launch {
    fn resolve() -> Self {
        Self {
            node: node_binary(),
            script: sidecar_script(),
        }
    }
}

fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn node_binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("DESKDIVE_NODE").map(PathBuf::from) {
        return Some(path);
    }
    if let Some(found) = std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join("node"))
            .find(|candidate| executable(candidate))
    }) {
        return Some(found);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    // nvm installs are not on a non-interactive PATH. Take the newest one.
    let mut nvm: Vec<(Vec<u64>, PathBuf)> = std::fs::read_dir(home.join(".nvm/versions/node"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let version = name
                .trim_start_matches('v')
                .split('.')
                .map(|part| part.parse().ok())
                .collect::<Option<Vec<u64>>>()?;
            let bin = entry.path().join("bin/node");
            executable(&bin).then_some((version, bin))
        })
        .collect();
    nvm.sort();
    nvm.pop().map(|(_, bin)| bin).or_else(|| {
        ["/opt/homebrew/bin/node", "/usr/local/bin/node"]
            .into_iter()
            .map(PathBuf::from)
            .find(|candidate| executable(candidate))
    })
}

fn sidecar_script() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("DESKDIVE_CLAUDE_AGENT").map(PathBuf::from) {
        return Some(path);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let installed = home.join(".local/share/deskdive/claude-agent/agent.mjs");
    installed.is_file().then_some(installed)
}

/// Optional standing instructions from the user, next to the config file. Read
/// once per conversation. `DESKDIVE_CLAUDE_INSTRUCTIONS` names another file.
fn instructions_file() -> Option<PathBuf> {
    std::env::var_os("DESKDIVE_CLAUDE_INSTRUCTIONS")
        .map(PathBuf::from)
        .or_else(|| crate::config::default_config_dir().map(|dir| dir.join("instructions.md")))
}

/// A missing or empty file adds nothing. Anything else is the user's own text.
fn read_instructions(path: Option<&Path>) -> Option<String> {
    let path = path?;
    match std::fs::read_to_string(path) {
        Ok(text) if !text.trim().is_empty() => Some(text.trim().to_owned()),
        Ok(_) => None,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "Cannot read the Claude instructions");
            None
        }
    }
}

fn idle_limit() -> Option<Duration> {
    match std::env::var("DESKDIVE_CLAUDE_IDLE_MINUTES")
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok())
    {
        Some(minutes) if minutes <= 0. || !minutes.is_finite() => None,
        Some(minutes) => Some(Duration::from_secs_f64(minutes * 60.)),
        None => Some(CONVERSATION_IDLE_LIMIT),
    }
}

struct Settings {
    model: String,
    effort: String,
    motor: MotorMode,
    vision: Vision,
    blocks: bool,
    launch: Launch,
    voice: Option<Voice>,
    usage: UsageMeter,
    /// None keeps a conversation until the session stops.
    idle_limit: Option<Duration>,
    instructions: Option<PathBuf>,
    /// Tokens at which the SDK compacts on its own, when not its default.
    compact_window: Option<u64>,
    /// Fork: replies become on-screen cards, the `card` tool is declared
    /// and the sidecar loads the on-screen skill (`[control] reply_cards`).
    cards: bool,
}

struct Sidecar {
    _child: Child,
    stdin: ChildStdin,
    lines: mpsc::Receiver<Value>,
    mode: ExecutionMode,
}

impl Sidecar {
    async fn send(&mut self, message: Value) -> Result<(), ModelError> {
        let mut line = serde_json::to_vec(&message).map_err(|_| invalid())?;
        line.push(b'\n');
        self.stdin
            .write_all(&line)
            .await
            .map_err(|e| ModelError::Unavailable(format!("Claude agent stopped: {e}")))
    }
}

/// One DeskDive session's conversation with Claude. It outlives the streams
/// the owner opens on it; each stream holds the lock while it runs.
#[derive(Default)]
struct Session {
    epoch: HttpEpoch,
    sidecar: Option<Sidecar>,
    scene: Scene,
    seq: u64,
    generation: Option<u64>,
    /// Tool calls handed to the owner and not yet answered, in order.
    outstanding: VecDeque<String>,
    /// A turn is running in the sidecar.
    busy: bool,
    /// Interrupts sent and not yet answered. Until the last answer every line
    /// belongs to a stopped turn.
    interrupts: u32,
    user: Option<String>,
    answer: String,
    /// The latest assistant message, the one spoken when the turn ends.
    last: String,
    /// When the conversation last heard a command or finished one.
    active_at: Option<Instant>,
    /// Turns in a row that failed.
    failures: u32,
    /// Fork: words steered into the running turn that Claude has not read
    /// yet. Its calls until then were planned without them.
    steering: bool,
}

impl Session {
    fn quiet(&self) -> bool {
        !self.busy && self.outstanding.is_empty() && self.interrupts == 0
    }

    fn expired(&self, limit: Option<Duration>) -> bool {
        self.sidecar.is_some()
            && self.quiet()
            && limit.zip(self.active_at).is_some_and(|(limit, at)| at.elapsed() >= limit)
    }

    /// The next message starts a new conversation. Dropping the sidecar kills it.
    fn end_conversation(&mut self) {
        self.sidecar = None;
        self.busy = false;
        self.outstanding.clear();
        self.interrupts = 0;
        self.user = None;
        self.answer.clear();
        self.last.clear();
        self.active_at = None;
        self.failures = 0;
        self.steering = false;
    }
}

#[derive(Clone)]
pub(crate) struct ClaudeAgent {
    settings: Arc<Settings>,
    sessions: Arc<Mutex<HashMap<String, Arc<Mutex<Session>>>>>,
}

fn invalid() -> ModelError {
    ModelError::Protocol("Invalid Claude agent message".into())
}

/// The first line of a conversation. It comes once per sidecar, so a second
/// "Claude agent ready" in the log means Claude started afresh.
fn ready(session: &mut Session, line: &Value, cards: bool) -> Result<(), ModelError> {
    if line["protocol"].as_u64() != Some(SIDECAR_PROTOCOL) {
        session.end_conversation();
        return Err(ModelError::Unavailable(OUTDATED_SIDECAR.into()));
    }
    let skills: Vec<&str> = line["skills"]
        .as_array()
        .map(|s| s.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    tracing::info!(
        model = line["model"].as_str().unwrap_or_default(),
        conversation = line["session"].as_str().unwrap_or_default(),
        skills = %skills.join(","),
        "Claude agent ready"
    );
    if cards && !skills.contains(&SCREEN_SKILL) {
        // Replies and the card tool still work; only the longer guidance is missing.
        tracing::warn!("The on-screen skill did not load. Run scripts/install-claude-agent.sh again.");
    }
    Ok(())
}

fn compact_trigger(line: &Value) -> CompactTrigger {
    if line["trigger"] == "auto" {
        CompactTrigger::Auto
    } else {
        CompactTrigger::Manual
    }
}

fn compaction(line: &Value) -> Result<Compaction, String> {
    if line["ok"] != true {
        return Err(line["error"]
            .as_str()
            .filter(|e| !e.trim().is_empty())
            .unwrap_or("The conversation was not compacted")
            .to_owned());
    }
    Ok(Compaction {
        trigger: compact_trigger(line),
        summary: line["summary"].as_str().unwrap_or_default().trim().to_owned(),
        pre_tokens: line["pre_tokens"].as_u64(),
        post_tokens: line["post_tokens"].as_u64(),
    })
}

fn log_compaction(result: &Result<Compaction, String>) {
    match result {
        Ok(c) => tracing::info!(
            trigger = ?c.trigger,
            pre_tokens = c.pre_tokens.unwrap_or_default(),
            post_tokens = c.post_tokens.unwrap_or_default(),
            summary = %c.summary,
            "Claude compacted the conversation"
        ),
        Err(error) => tracing::warn!(%error, "Claude could not compact the conversation"),
    }
}

/// How long a requested compaction may take, from the request to the summary.
const COMPACT_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const NOTHING_TO_COMPACT: &str = "There is no conversation with Claude to compact yet";

enum Next {
    Input(Option<BrainInput>),
    Line(Option<Value>),
}

/// Stops the running turn when the owner drops a stream in the middle of it,
/// for a pause or an interruption, so Claude does not keep working unseen.
struct Release {
    agent: ClaudeAgent,
    session: Arc<Mutex<Session>>,
}

impl Drop for Release {
    fn drop(&mut self) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let agent = self.agent.clone();
        let session = self.session.clone();
        runtime.spawn(async move {
            let mut guard = session.lock().await;
            agent.halt(&mut guard).await;
        });
    }
}

impl ClaudeAgent {
    pub(crate) fn new(
        profile: &ProfileConfig,
        motor: MotorMode,
        vision: Vision,
        blocks: bool,
    ) -> Result<Self, ModelError> {
        Self::with_launch(profile, motor, vision, blocks, Launch::resolve())
    }

    fn with_launch(
        profile: &ProfileConfig,
        motor: MotorMode,
        vision: Vision,
        blocks: bool,
        launch: Launch,
    ) -> Result<Self, ModelError> {
        let effort = profile
            .reasoning_effort
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .unwrap_or(DEFAULT_EFFORT)
            .to_ascii_lowercase();
        if !EFFORTS.contains(&effort.as_str()) {
            return Err(ModelError::Config(
                "Claude agent reasoning_effort must be one of low, medium, high, xhigh, max".into(),
            ));
        }
        let mut vision = vision;
        vision.vision_max_edge = profile.vision_max_edge.unwrap_or(DEFAULT_VISION_EDGE);
        Ok(Self {
            settings: Arc::new(Settings {
                model: profile
                    .model
                    .clone()
                    .filter(|m| !m.trim().is_empty())
                    .unwrap_or_else(|| DEFAULT_MODEL.into()),
                effort,
                motor,
                vision,
                blocks,
                launch,
                voice: Voice::resolve(),
                usage: UsageMeter::default(),
                idle_limit: idle_limit(),
                instructions: instructions_file(),
                compact_window: std::env::var("DESKDIVE_CLAUDE_COMPACT_WINDOW")
                    .ok()
                    .and_then(|v| v.trim().parse().ok())
                    .filter(|tokens| *tokens >= 100_000),
                cards: false,
            }),
            sessions: Arc::default(),
        })
    }

    /// Fork: show replies as cards, declare the `card` tool and load the
    /// on-screen skill. Call before the agent is shared.
    pub(crate) fn with_cards(mut self, on: bool) -> Self {
        if let Some(settings) = Arc::get_mut(&mut self.settings) {
            settings.cards = on;
        }
        self
    }

    /// The standing instructions of a new conversation: DeskDive's rules, the
    /// user's own file, then the session's reference data.
    fn system_prompt(&self, prefix: &str) -> String {
        let mut system = SYSTEM.to_owned();
        system.push('\n');
        system.push_str(if self.settings.cards {
            crate::overlay::cards::api::SYSTEM_LINES
        } else {
            PLAIN_REPLY
        });
        system.push('\n');
        system.push_str(NO_STOP);
        if let Some(own) = read_instructions(self.settings.instructions.as_deref()) {
            system.push_str("\n\nThe user's own standing instructions:\n");
            system.push_str(&own);
        }
        if !prefix.trim().is_empty() {
            system.push_str("\n\n");
            system.push_str(prefix);
        }
        system
    }

    async fn spawn(&self, epoch: &HttpEpoch, mode: ExecutionMode) -> Result<Sidecar, ModelError> {
        let settings = &self.settings;
        let node = settings.launch.node.clone().ok_or_else(|| {
            ModelError::Unavailable(
                "Node.js was not found for the Claude agent. Set DESKDIVE_NODE.".into(),
            )
        })?;
        let script = settings.launch.script.clone().ok_or_else(|| {
            ModelError::Unavailable(
                "The Claude agent sidecar is not installed. Run scripts/install-claude-agent.sh or set DESKDIVE_CLAUDE_AGENT."
                    .into(),
            )
        })?;
        let mut child = Command::new(&node)
            .arg(&script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                ModelError::Unavailable(format!(
                    "Cannot start the Claude agent with {}: {e}",
                    node.display()
                ))
            })?;
        let stdin = child.stdin.take().ok_or_else(invalid)?;
        let stdout = child.stdout.take().ok_or_else(invalid)?;
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!(target: "deskdive::claude_agent", "{line}");
                }
            });
        }
        let (tx, lines) = mpsc::channel(64);
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                match serde_json::from_str::<Value>(&line) {
                    Ok(value) => {
                        if tx.send(value).await.is_err() {
                            break;
                        }
                    }
                    Err(_) => tracing::warn!("Ignoring a malformed Claude agent line"),
                }
            }
        });
        let mut tools: Vec<Value> = declarations_for_mode(settings.motor, mode, settings.blocks)
            .into_iter()
            .map(|d| {
                let mut parameters = d["parameters"].clone();
                // The shared schema leaves intent free text, and models fill it with prose.
                if d["name"] == "semantic_action"
                    && let Some(intent) = parameters.pointer_mut("/properties/intent")
                {
                    *intent = json!({"type":"string","enum":SEMANTIC_INTENTS});
                }
                json!({"name":d["name"],"description":d["description"],"parameters":parameters})
            })
            .collect();
        if settings.cards {
            tools.push(crate::overlay::cards::api::declaration());
        }
        let mut sidecar = Sidecar {
            _child: child,
            stdin,
            lines,
            mode,
        };
        let mut init = json!({
            "type":"init",
            "model":settings.model,
            "effort":settings.effort,
            "system":self.system_prompt(&epoch.prefix),
            "tools":tools,
        });
        if let Some(tokens) = settings.compact_window {
            init["compact_window"] = json!(tokens);
        }
        if settings.cards {
            init["cards"] = json!(true);
        }
        sidecar.send(init).await?;
        Ok(sidecar)
    }

    async fn sidecar<'a>(
        &self,
        session: &'a mut Session,
        mode: ExecutionMode,
    ) -> Result<&'a mut Sidecar, ModelError> {
        if session.sidecar.as_ref().is_some_and(|s| s.mode != mode) {
            // The tool set depends on the mode. Start over with the new one.
            tracing::info!("Claude conversation restarts for a different tool set");
            session.end_conversation();
        }
        if session.sidecar.is_none() {
            session.sidecar = Some(self.spawn(&session.epoch, mode).await?);
        }
        Ok(session.sidecar.as_mut().unwrap())
    }

    /// Stops a turn that no stream follows any more. The conversation stays;
    /// what the stopped turn still sends is dropped until the sidecar confirms.
    async fn halt(&self, session: &mut Session) {
        if session.busy || !session.outstanding.is_empty() {
            if let Some(sidecar) = session.sidecar.as_mut() {
                match sidecar.send(json!({"type":"interrupt"})).await {
                    Ok(()) => session.interrupts += 1,
                    Err(_) => session.end_conversation(),
                }
            }
            tracing::info!("Claude turn stopped; the conversation stays");
            session.busy = false;
            session.outstanding.clear();
            session.user = None;
            session.answer.clear();
            session.last.clear();
            session.epoch.abort_staged();
        }
        session.steering = false;
    }

    /// Ends the conversation after the idle limit if nothing else did. The next
    /// command checks too; this only frees the process sooner.
    fn expire_later(&self, session: &Arc<Mutex<Session>>) {
        let Some(limit) = self.settings.idle_limit else {
            return;
        };
        let session = Arc::downgrade(session);
        tokio::spawn(async move {
            tokio::time::sleep(limit).await;
            let Some(session) = session.upgrade() else {
                return;
            };
            // A stream that holds the lock checks on its next command.
            if let Ok(mut session) = session.try_lock()
                && session.expired(Some(limit))
            {
                tracing::info!(
                    idle_minutes = limit.as_secs() / 60,
                    "Claude conversation ended after a quiet spell"
                );
                session.end_conversation();
            }
        });
    }

    /// Newer generations supersede older work. Stop whatever the sidecar was doing.
    async fn enter(&self, session: &mut Session, ctx: &Ctx) -> Result<(), ModelError> {
        if session
            .generation
            .is_some_and(|last| last > ctx.generation_id)
        {
            return Err(ModelError::Cancelled);
        }
        if session.generation != Some(ctx.generation_id) {
            self.halt(session).await;
            session.scene = Scene::default();
            session.user = None;
            session.answer.clear();
            session.last.clear();
            session.epoch.abort_staged();
            session.generation = Some(ctx.generation_id);
        }
        Ok(())
    }

    /// Attach the newest screenshot, if any, and credit it to this prompt epoch.
    async fn frame(
        &self,
        session: &mut Session,
        screen: &mut Option<(Observation, u64)>,
    ) -> Result<Option<String>, ModelError> {
        let Some((observation, revision)) = screen.take() else {
            return Ok(None);
        };
        session
            .epoch
            .offer(&observation, revision, &mut session.scene);
        let b = observation.bounds;
        tracing::info!(
            screen = %format!("{}x{} at {},{}", b.width, b.height, b.x, b.y),
            window = observation
                .active_window
                .as_ref()
                .and_then(|w| w.app.as_deref())
                .unwrap_or_default(),
            "Claude sees"
        );
        let image = media::jpeg(observation.frame, self.settings.vision.vision_max_edge).await?;
        self.settings.usage.record_image();
        Ok(Some(image))
    }

    async fn on_input(
        &self,
        ctx: &Ctx,
        session: &mut Session,
        item: BrainInput,
        screen: &mut Option<(Observation, u64)>,
        input: &mut std::pin::Pin<Box<futures::stream::Peekable<Input<BrainInput>>>>,
        events: &Events<BrainEvent>,
    ) -> Result<(), ModelError> {
        let idle = !session.busy && session.outstanding.is_empty();
        if session
            .epoch
            .prepare(ctx, &item, idle, &self.settings.usage, events)
            .await?
        {
            // A new prompt epoch. The sidecar keeps its own context, so only a
            // mode change (a different tool set) needs a fresh conversation.
            session.scene = Scene::default();
        }
        // Screenshots that arrive together with this item belong to it.
        let mut drain = |screen: &mut Option<(Observation, u64)>| {
            for _ in 0..64 {
                let Some(Some(BrainInput::Observation { .. })) =
                    input.as_mut().peek().now_or_never()
                else {
                    break;
                };
                if let Some(Some(BrainInput::Observation {
                    observation,
                    scene_revision,
                })) = input.next().now_or_never()
                {
                    *screen = Some((observation, scene_revision));
                }
            }
        };
        match item {
            BrainInput::FlushEpoch { .. } | BrainInput::RotateEpoch(_) => {}
            BrainInput::Observation {
                observation,
                scene_revision,
            } => *screen = Some((observation, scene_revision)),
            BrainInput::Text(text) => {
                drain(screen);
                if session.expired(self.settings.idle_limit) {
                    tracing::info!("Claude conversation was quiet too long; starting a new one");
                    session.end_conversation();
                }
                let mode = session.epoch.mode();
                let image = self.frame(session, screen).await?;
                self.sidecar(session, mode)
                    .await?
                    .send(json!({"type":"user","text":text,"image":image}))
                    .await?;
                session.epoch.accepted(events).await?;
                session.busy = true;
                session.active_at = Some(Instant::now());
                session.user = Some(text);
                session.answer.clear();
                session.last.clear();
            }
            BrainInput::ToolResult { command_id, result } => {
                let Some(index) = session.outstanding.iter().position(|id| *id == command_id)
                else {
                    return Err(ModelError::Protocol("Unexpected tool result".into()));
                };
                session.outstanding.remove(index);
                let payload = result.wire_payload().to_string();
                tracing::info!(
                    %command_id,
                    result = %payload.chars().take(300).collect::<String>(),
                    "Claude step result"
                );
                let image = if session.outstanding.is_empty() {
                    drain(screen);
                    self.frame(session, screen).await?
                } else {
                    None
                };
                let Some(sidecar) = session.sidecar.as_mut() else {
                    return Err(ModelError::Unavailable("Claude agent stopped".into()));
                };
                sidecar
                    .send(json!({
                        "type":"tool_result",
                        "id":command_id,
                        "result":result.wire_payload(),
                        "image":image,
                    }))
                    .await?;
                session.epoch.accepted(events).await?;
            }
            BrainInput::Audio(_) => {
                return Err(ModelError::Config(
                    "Transcribe audio before sending it to the Claude agent".into(),
                ));
            }
            BrainInput::CardResult {
                command_id,
                result,
                is_error,
            } => {
                let Some(index) = session.outstanding.iter().position(|id| *id == command_id)
                else {
                    return Err(ModelError::Protocol("Unexpected card result".into()));
                };
                session.outstanding.remove(index);
                tracing::info!(%command_id, %result, "Claude card result");
                // A card changes nothing on the desktop; a screenshot goes
                // along only when the owner took a new one (after the user
                // answered a question it waited on).
                let image = if session.outstanding.is_empty() {
                    drain(screen);
                    self.frame(session, screen).await?
                } else {
                    None
                };
                let Some(sidecar) = session.sidecar.as_mut() else {
                    return Err(ModelError::Unavailable("Claude agent stopped".into()));
                };
                sidecar
                    .send(json!({
                        "type":"tool_result",
                        "id":command_id,
                        "result":result,
                        "image":image,
                        "is_error":is_error,
                    }))
                    .await?;
                session.epoch.accepted(events).await?;
            }
            BrainInput::Steer(text) => {
                let Some(sidecar) = session.sidecar.as_mut() else {
                    return Err(ModelError::Unavailable("Claude agent stopped".into()));
                };
                tracing::info!(%text, "Claude steered");
                sidecar.send(json!({"type":"steer","text":text})).await?;
                session.steering = true;
                session.busy = true;
                session.active_at = Some(Instant::now());
                if let Some(user) = &mut session.user {
                    user.push('\n');
                    user.push_str(&text);
                } else {
                    session.user = Some(text);
                }
            }
        }
        Ok(())
    }

    /// Asks the sidecar to compact and waits for its summary. Lines of a turn
    /// that was stopped earlier are settled first.
    async fn compact_session(&self, session: &mut Session) -> Result<Compaction, ModelError> {
        if session.expired(self.settings.idle_limit) {
            session.end_conversation();
        }
        if session.sidecar.is_none() {
            return Err(ModelError::Unavailable(NOTHING_TO_COMPACT.into()));
        }
        self.halt(session).await;
        let deadline = Instant::now() + COMPACT_TIMEOUT;
        let mut asked = false;
        loop {
            let Some(sidecar) = session.sidecar.as_mut() else {
                return Err(ModelError::Unavailable("Claude agent stopped".into()));
            };
            if !asked && session.interrupts == 0 {
                tracing::info!("Asking Claude to compact the conversation");
                if let Err(error) = sidecar.send(json!({"type":"compact"})).await {
                    session.end_conversation();
                    return Err(error);
                }
                asked = true;
            }
            let line = match tokio::time::timeout_at(deadline, sidecar.lines.recv()).await {
                Err(_) => return Err(ModelError::DeadlineExceeded),
                Ok(None) => {
                    session.end_conversation();
                    return Err(ModelError::Unavailable("Claude agent exited".into()));
                }
                Ok(Some(line)) => line,
            };
            match line["type"].as_str() {
                Some("ready") => ready(session, &line, self.settings.cards)?,
                Some("interrupted") => {
                    self.record_usage(&line);
                    session.interrupts = session.interrupts.saturating_sub(1);
                }
                Some("turn_end") => self.record_usage(&line),
                Some("tool_call") => {
                    let id = line["id"].as_str().unwrap_or_default();
                    let feedback = tools::feedback::<()>(&Err(ModelError::Cancelled.into()));
                    sidecar
                        .send(json!({"type":"tool_result","id":id,"result":feedback,"is_error":true}))
                        .await?;
                }
                Some("compact_end") => {
                    self.record_usage(&line);
                    let result = compaction(&line);
                    log_compaction(&result);
                    if asked && compact_trigger(&line) == CompactTrigger::Manual {
                        session.active_at = Some(Instant::now());
                        return result.map_err(ModelError::Unavailable);
                    }
                }
                Some("error") => {
                    session.end_conversation();
                    return Err(ModelError::Unavailable(format!(
                        "Claude agent: {}",
                        line["message"].as_str().unwrap_or("unknown error")
                    )));
                }
                _ => {}
            }
        }
    }

    fn record_usage(&self, line: &Value) {
        if let Some(usage) = line.get("usage").filter(|u| u.is_object()) {
            let mut usage = usage.clone();
            anthropic::usage(&mut usage);
            self.settings.usage.record(&usage);
        }
    }

    async fn on_line(
        &self,
        ctx: &Ctx,
        session: &mut Session,
        line: Value,
        events: &Events<BrainEvent>,
    ) -> Result<(), ModelError> {
        let stale = session.interrupts > 0;
        match line["type"].as_str() {
            Some("ready") => ready(session, &line, self.settings.cards)?,
            Some("text") if !stale => {
                let text = line["text"].as_str().ok_or_else(invalid)?;
                let delta = if session.answer.is_empty() {
                    text.to_owned()
                } else {
                    format!(" {text}")
                };
                tracing::info!(%text, "Claude said");
                session.answer.push_str(&delta);
                session.last = text.to_owned();
                events.emit(BrainEvent::TextDelta(delta)).await?;
            }
            Some("text") => {}
            Some("tool_call") => {
                let id = line["id"].as_str().ok_or_else(invalid)?.to_owned();
                let name = line["name"].as_str().ok_or_else(invalid)?.to_owned();
                let args = line["args"].clone();
                tracing::info!(%id, %name, %args, "Claude step");
                if !stale && session.steering {
                    // Sent before the sidecar had the steered words; it answers
                    // later calls like this itself.
                    tracing::info!(%id, %name, "Claude step not run: planned before the final words");
                    let feedback = json!({"status":"not_run","reason":NOT_RUN});
                    if let Some(sidecar) = session.sidecar.as_mut() {
                        sidecar
                            .send(json!({"type":"tool_result","id":id,"result":feedback,"is_error":true}))
                            .await?;
                    }
                    return Ok(());
                }
                if !stale && self.settings.cards && name == crate::overlay::cards::api::TOOL {
                    // Not a desktop action: the owner shows the card and
                    // answers, at once or when the user picks an option.
                    session.outstanding.push_back(id.clone());
                    events
                        .emit(BrainEvent::Card {
                            command_id: id,
                            call: args,
                        })
                        .await?;
                    return Ok(());
                }
                let checked = if stale {
                    Err(ModelError::Cancelled.into())
                } else if !tool_allowed(&name, session.epoch.mode(), self.settings.blocks) {
                    Err(
                        ModelError::Protocol(format!("{name} is not available in this mode"))
                            .into(),
                    )
                } else {
                    tools::checked(self.settings.motor, &name, args, true, session.scene.frame)
                };
                match checked {
                    Ok((update, _)) => {
                        session.outstanding.push_back(id.clone());
                        let event = session.scene.event(ctx, &mut session.seq, id, update);
                        events.emit(event).await?;
                    }
                    Err(failure) => {
                        let feedback = tools::feedback::<()>(&Err(failure));
                        tracing::info!(%id, %feedback, "Claude step rejected");
                        if let Some(sidecar) = session.sidecar.as_mut() {
                            sidecar
                                .send(json!({"type":"tool_result","id":id,"result":feedback,"is_error":true}))
                                .await?;
                        }
                    }
                }
            }
            Some("interrupted") => {
                self.record_usage(&line);
                session.interrupts = session.interrupts.saturating_sub(1);
                tracing::debug!("Claude agent confirmed the interrupt");
            }
            Some("steered") => {
                if !stale {
                    session.steering = false;
                    tracing::info!("Claude read the steered words");
                }
            }
            Some("turn_end") => {
                self.record_usage(&line);
                if stale {
                    // It ended before the interrupt arrived. The answer to the
                    // interrupt still follows.
                    return Ok(());
                }
                if session.steering || line["continues"] == true {
                    // The steered words run next, as part of this turn.
                    tracing::info!(
                        cost_usd = line["cost_usd"].as_f64().unwrap_or_default(),
                        "Claude turn continues with the steered words"
                    );
                    return Ok(());
                }
                tracing::info!(
                    cost_usd = line["cost_usd"].as_f64().unwrap_or_default(),
                    conversation_usd = line["session_cost_usd"].as_f64().unwrap_or_default(),
                    "Claude turn ended"
                );
                tracing::debug!(%line, "Claude agent turn end");
                session.busy = false;
                session.outstanding.clear();
                session.active_at = Some(Instant::now());
                if line["ok"] != true {
                    session.epoch.abort_staged();
                    session.user = None;
                    session.failures += 1;
                    // One failure, such as the API being down, leaves the
                    // conversation usable. A second in a row starts afresh.
                    if session.failures >= 2 {
                        tracing::info!("Claude turns keep failing; starting a new conversation");
                        session.end_conversation();
                    }
                    return Err(ModelError::Unavailable(format!(
                        "Claude agent turn failed: {}",
                        line["error"].as_str().unwrap_or("unknown error")
                    )));
                }
                session.failures = 0;
                let answer = std::mem::take(&mut session.answer);
                let last = std::mem::take(&mut session.last);
                if let Some(user) = session.user.take() {
                    session.epoch.stage(&BrainInput::Text(user), &answer);
                    session.epoch.commit_staged();
                }
                if let Some(voice) = &self.settings.voice
                    && !last.trim().is_empty()
                {
                    match voice.speak(last.trim()).await {
                        // A tenth of a second per chunk keeps the owner's queue limits far away.
                        Ok(pcm) => {
                            for chunk in pcm.chunks(2_400) {
                                events.emit(BrainEvent::Audio(chunk.to_vec())).await?;
                            }
                        }
                        Err(error) => {
                            tracing::warn!(%error, "Claude agent could not speak the reply")
                        }
                    }
                }
                session.epoch.finished(events).await?;
            }
            Some("compact_start") => {
                let trigger = compact_trigger(&line);
                tracing::info!(?trigger, "Claude is compacting the conversation");
                // A manual one here was asked for by a compact call that gave up.
                if trigger == CompactTrigger::Auto && !stale {
                    events
                        .emit(BrainEvent::Compaction(CompactionEvent::Started(trigger)))
                        .await?;
                }
            }
            Some("compact_end") => {
                self.record_usage(&line);
                let result = compaction(&line);
                log_compaction(&result);
                if compact_trigger(&line) == CompactTrigger::Auto {
                    events
                        .emit(BrainEvent::Compaction(CompactionEvent::Finished(result)))
                        .await?;
                }
            }
            Some("error") => {
                session.end_conversation();
                return Err(ModelError::Unavailable(format!(
                    "Claude agent: {}",
                    line["message"].as_str().unwrap_or("unknown error")
                )));
            }
            _ => return Err(invalid()),
        }
        Ok(())
    }
}

impl Brain for ClaudeAgent {
    fn retire_session<'a>(&'a self, session_id: &'a str) -> futures::future::BoxFuture<'a, ()> {
        Box::pin(async move {
            // Dropping the session drops the child, which kills the sidecar.
            self.sessions.lock().await.remove(session_id);
        })
    }

    fn end_conversation<'a>(&'a self, session_id: &'a str) -> futures::future::BoxFuture<'a, ()> {
        Box::pin(async move {
            let Some(shared) = self.sessions.lock().await.get(session_id).cloned() else {
                return;
            };
            // The owner has dropped its streams, so the lock is free or about to be.
            match tokio::time::timeout(Duration::from_secs(2), shared.lock()).await {
                Ok(mut session) => {
                    if session.sidecar.is_some() {
                        tracing::info!("Claude conversation ended by the user");
                    }
                    session.end_conversation();
                }
                Err(_) => {
                    // Something still holds it. Forget the session instead; its
                    // sidecar dies when the last holder lets go.
                    tracing::warn!("Claude conversation ended while busy; dropping the session");
                    self.sessions.lock().await.remove(session_id);
                }
            }
        })
    }

    fn compact<'a>(
        &'a self,
        session_id: &'a str,
    ) -> futures::future::BoxFuture<'a, Result<Compaction, ModelError>> {
        Box::pin(async move {
            let shared = self
                .sessions
                .lock()
                .await
                .get(session_id)
                .cloned()
                .ok_or_else(|| ModelError::Unavailable(NOTHING_TO_COMPACT.into()))?;
            // The owner compacts only between commands, so nothing should hold it.
            let mut session = tokio::time::timeout(Duration::from_secs(2), shared.lock())
                .await
                .map_err(|_| ModelError::Unavailable("Claude is busy with a command".into()))?;
            self.compact_session(&mut session).await
        })
    }

    fn usage(&self) -> Usage {
        self.settings.usage.snapshot()
    }

    /// Starts the session's sidecar when none runs, so the first command of a
    /// conversation does not wait for Node and the SDK to start.
    fn supports_steer(&self) -> bool {
        true
    }

    fn replies_as_cards(&self) -> bool {
        self.settings.cards
    }

    fn prewarm(&self, ctx: Ctx) -> futures::future::BoxFuture<'static, ()> {
        let agent = self.clone();
        Box::pin(async move {
            let shared = agent
                .sessions
                .lock()
                .await
                .entry(ctx.session_id.clone())
                .or_default()
                .clone();
            // A stream follows the conversation: its process is already running.
            let Ok(mut session) = shared.try_lock() else {
                return;
            };
            if session.expired(agent.settings.idle_limit) {
                session.end_conversation();
            }
            if session.sidecar.is_some() {
                return;
            }
            let started = async {
                session.epoch.initial(&ctx).await?;
                let mode = session.epoch.mode();
                agent.sidecar(&mut session, mode).await.map(|_| ())
            };
            match started.await {
                Ok(()) => {
                    tracing::info!("Claude agent started early, at the wake word");
                    // Unused, it ends after the quiet spell like any other.
                    session.active_at = Some(Instant::now());
                    drop(session);
                    agent.expire_later(&shared);
                }
                Err(error) => tracing::debug!(%error, "Claude agent could not start early"),
            }
        })
    }

    fn open(&self, ctx: Ctx, input: Input<BrainInput>) -> Output<BrainEvent> {
        let agent = self.clone();
        output(ctx.clone(), move |events| async move {
            let shared = agent
                .sessions
                .lock()
                .await
                .entry(ctx.session_id.clone())
                .or_default()
                .clone();
            // Declared before the guard, so it runs after the lock is released.
            let _release = Release {
                agent: agent.clone(),
                session: shared.clone(),
            };
            let mut session = shared.clone().lock_owned().await;
            // Holding the lock means no other stream follows the conversation,
            // so a turn still running belongs to a stream that was dropped.
            agent.halt(&mut session).await;
            agent.enter(&mut session, &ctx).await?;
            let mut input = Box::pin(input.peekable());
            let mut screen = None;
            loop {
                let next = {
                    let lines = session.sidecar.as_mut().map(|s| &mut s.lines);
                    tokio::select! {
                        item = input.next() => Next::Input(item),
                        line = async move {
                            match lines {
                                Some(lines) => lines.recv().await,
                                None => std::future::pending().await,
                            }
                        } => Next::Line(line),
                    }
                };
                match next {
                    Next::Input(None) => break,
                    Next::Input(Some(item)) => {
                        agent
                            .on_input(&ctx, &mut session, item, &mut screen, &mut input, &events)
                            .await?
                    }
                    Next::Line(None) => {
                        session.end_conversation();
                        return Err(ModelError::Unavailable("Claude agent exited".into()));
                    }
                    Next::Line(Some(line)) => {
                        let finished = line["type"] == "turn_end";
                        agent.on_line(&ctx, &mut session, line, &events).await?;
                        if finished && session.quiet() {
                            agent.expire_later(&shared);
                        }
                    }
                }
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(model: Option<&str>, effort: Option<&str>) -> ProfileConfig {
        ProfileConfig {
            cache: None,
            adapter: "claude-agent".into(),
            model: model.map(Into::into),
            endpoint: None,
            api_key_env: None,
            thinking: None,
            reasoning_effort: effort.map(Into::into),
            timeout_secs: None,
            vision_max_edge: None,
        }
    }

    #[test]
    fn defaults_to_haiku_at_low_effort_and_keeps_a_configured_model() {
        let agent = ClaudeAgent::new(
            &profile(None, None),
            MotorMode::Direct,
            Vision::default(),
            false,
        )
        .unwrap();
        assert_eq!(agent.settings.model, "claude-haiku-5-5");
        assert_eq!(agent.settings.effort, "low");
        let agent = ClaudeAgent::new(
            &profile(Some("claude-sonnet-5-5"), Some("High")),
            MotorMode::Direct,
            Vision::default(),
            false,
        )
        .unwrap();
        assert_eq!(agent.settings.model, "claude-sonnet-5-5");
        assert_eq!(agent.settings.effort, "high");
    }

    #[test]
    fn reads_the_samples_of_a_wav_data_chunk() {
        let mut wav = b"RIFF\0\0\0\0WAVE".to_vec();
        wav.extend(b"fmt \x10\0\0\0");
        wav.extend([0u8; 16]);
        wav.extend(b"data\x04\0\0\0");
        wav.extend([1, 0, 0xff, 0xff]);
        assert_eq!(wav_pcm(&wav).unwrap(), vec![1, -1]);
        assert!(wav_pcm(b"nope").is_err());
    }

    /// A stand-in for agent.mjs that answers with canned protocol lines and
    /// counts how many times it was started.
    #[cfg(unix)]
    const FAKE_SIDECAR: &str = r#"
echo spawn >> "$0.spawns"
ready=0
while IFS= read -r line; do
  case "$line" in
    *'"type":"init"'*) printf '%s\n' "$line" > "$0.init" ;;
    *'"type":"user"'*)
      if [ $ready = 0 ]; then
        ready=1
        printf '%s\n' '{"type":"ready","protocol":PROTOCOL,"model":"fake","session":"conversation-1"}'
      fi
      case "$line" in
        *race*) mode=race; printf '%s\n' '{"type":"tool_call","id":"call_1","name":"wait","args":{"ms":10}}' ;;
        *invoice*) printf '%s\n' '{"type":"text","text":"Let me check."}' \
          '{"type":"tool_call","id":"card_1","name":"card","args":{"text":"Which one?","options":["March","April"]}}' ;;
        *slow*) ;;
        *fail*) printf '%s\n' '{"type":"turn_end","ok":false,"cost_usd":0,"usage":null,"error":"error_during_execution"}' ;;
        *long*) printf '%s\n' \
          '{"type":"compact_start","trigger":"auto"}' \
          '{"type":"compact_end","trigger":"auto","ok":true,"summary":"Earlier work.","pre_tokens":5000,"post_tokens":300,"error":null}' \
          '{"type":"text","text":"done"}' \
          '{"type":"turn_end","ok":true,"cost_usd":0,"usage":null,"error":null}' ;;
        *) printf '%s\n' \
          '{"type":"text","text":"done"}' \
          '{"type":"turn_end","ok":true,"cost_usd":0,"usage":null,"error":null}' ;;
      esac ;;
    *'"type":"interrupt"'*) echo interrupt >> "$0.interrupts"; printf '%s\n' \
      '{"type":"text","text":"stale"}' \
      '{"type":"interrupted","cost_usd":null,"usage":null}' ;;
    *'"type":"steer"'*) printf '%s\n' "$line" >> "$0.steers"
      if [ "$mode" = race ]; then
        printf '%s\n' '{"type":"tool_call","id":"call_2","name":"wait","args":{"ms":10}}'
      else printf '%s\n' \
        '{"type":"text","text":"unread"}' \
        '{"type":"turn_end","ok":true,"cost_usd":0,"usage":null,"error":null,"continues":true}' \
        '{"type":"steered"}' \
        '{"type":"text","text":"steered"}' \
        '{"type":"turn_end","ok":true,"cost_usd":0,"usage":null,"error":null}'
      fi ;;
    *'"type":"tool_result"'*) printf '%s\n' "$line" >> "$0.results"
      case "$line" in
        *card_1*) printf '%s\n' '{"type":"text","text":"Sent April."}' \
          '{"type":"turn_end","ok":true,"cost_usd":0,"usage":null,"error":null}' ;;
        *call_2*) printf '%s\n' '{"type":"steered"}' ;;
        *call_1*) printf '%s\n' '{"type":"text","text":"after"}' \
          '{"type":"turn_end","ok":true,"cost_usd":0,"usage":null,"error":null}' ;;
      esac ;;
    *'"type":"compact"'*) printf '%s\n' \
      '{"type":"compact_start","trigger":"manual"}' \
      '{"type":"compact_end","trigger":"manual","ok":true,"summary":"We drew a circle.","pre_tokens":900,"post_tokens":100,"error":null}' ;;
  esac
done
"#;

    #[cfg(unix)]
    fn fake(dir: &Path, protocol: u64) -> ClaudeAgent {
        let script = dir.join("agent.sh");
        std::fs::write(&script, FAKE_SIDECAR.replace("PROTOCOL", &protocol.to_string())).unwrap();
        let mut agent = ClaudeAgent::with_launch(
            &profile(None, None),
            MotorMode::Direct,
            Vision::default(),
            false,
            Launch {
                node: Some("/bin/sh".into()),
                script: Some(script),
            },
        )
        .unwrap();
        let settings = Arc::get_mut(&mut agent.settings).unwrap();
        // Never the user's own file or voice.
        settings.instructions = None;
        settings.voice = None;
        settings.idle_limit = Some(CONVERSATION_IDLE_LIMIT);
        agent
    }

    #[cfg(unix)]
    fn spawns(dir: &Path) -> usize {
        std::fs::read_to_string(dir.join("agent.sh.spawns")).map_or(0, |s| s.lines().count())
    }

    fn ctx(generation_id: u64) -> Ctx {
        Ctx {
            budget: None,
            memory: Default::default(),
            execution_mode: ExecutionMode::default(),
            command_origin: None,
            session_id: "session".into(),
            generation_id,
            deadline: Instant::now() + Duration::from_secs(20),
            cancellation_token: Default::default(),
        }
    }

    /// One command: its events up to Finished, or the error that ended it.
    async fn command(
        agent: &ClaudeAgent,
        generation_id: u64,
        text: &str,
    ) -> Result<Vec<BrainEvent>, ModelError> {
        let (tx, rx) = futures::channel::mpsc::unbounded();
        tx.unbounded_send(BrainInput::Text(text.into())).unwrap();
        let mut output = agent.open(ctx(generation_id), rx.boxed());
        let mut events = Vec::new();
        loop {
            let event = tokio::time::timeout(Duration::from_secs(10), output.next())
                .await
                .expect("the fake sidecar answers")
                .expect("the stream ends with Finished")?;
            let finished = event == BrainEvent::Finished;
            events.push(event);
            if finished {
                return Ok(events);
            }
        }
    }

    fn said(events: &[BrainEvent], text: &str) -> bool {
        events.contains(&BrainEvent::TextDelta(text.into()))
    }

    async fn next(output: &mut Output<BrainEvent>) -> BrainEvent {
        tokio::time::timeout(Duration::from_secs(10), output.next())
            .await
            .expect("the fake sidecar answers")
            .expect("the stream goes on")
            .unwrap()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn steered_words_continue_a_turn_that_ended_before_reading_them() {
        let dir = tempfile::tempdir().unwrap();
        let agent = fake(dir.path(), SIDECAR_PROTOCOL);
        assert!(agent.supports_steer());
        let (tx, rx) = futures::channel::mpsc::unbounded();
        tx.unbounded_send(BrainInput::Text("slow".into())).unwrap();
        let mut output = agent.open(ctx(1), rx.boxed());
        tx.unbounded_send(BrainInput::Steer("(final) and save it".into())).unwrap();
        // The turn_end that continues is not the end; text written before
        // the words were read reaches the owner as any other text does.
        let mut events = Vec::new();
        loop {
            let event = next(&mut output).await;
            let finished = event == BrainEvent::Finished;
            events.push(event);
            if finished {
                break;
            }
        }
        assert_eq!(
            events,
            [BrainEvent::TextDelta("unread".into()), BrainEvent::TextDelta(" steered".into()), BrainEvent::Finished]
        );
        let steers = std::fs::read_to_string(dir.path().join("agent.sh.steers")).unwrap();
        assert!(steers.contains(r#""text":"(final) and save it""#) && steers.contains(r#""type":"steer""#), "{steers}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_call_sent_before_the_sidecar_had_the_steered_words_is_not_run() {
        let dir = tempfile::tempdir().unwrap();
        let agent = fake(dir.path(), SIDECAR_PROTOCOL);
        let (tx, rx) = futures::channel::mpsc::unbounded();
        tx.unbounded_send(BrainInput::Text("race".into())).unwrap();
        let mut output = agent.open(ctx(1), rx.boxed());
        let BrainEvent::Update { envelope, .. } = next(&mut output).await else {
            panic!("expected the first call");
        };
        assert_eq!(envelope.command_id, "call_1");
        tx.unbounded_send(BrainInput::Steer("(final) more".into())).unwrap();
        // call_2 crossed the steer: answered here, never reaching the owner.
        // (The stream runs only while polled.)
        if let Ok(event) = tokio::time::timeout(Duration::from_millis(500), output.next()).await {
            panic!("the owner got {event:?}");
        }
        let answered = std::fs::read_to_string(dir.path().join("agent.sh.results")).unwrap();
        assert!(answered.contains(r#""id":"call_2""#) && answered.contains("not_run"), "{answered}");
        tx.unbounded_send(BrainInput::ToolResult {
            command_id: "call_1".into(),
            result: crate::control::ResultMsg::Failed("nothing".into()),
        })
        .unwrap();
        assert_eq!(next(&mut output).await, BrainEvent::TextDelta("after".into()));
        assert_eq!(next(&mut output).await, BrainEvent::Finished);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn with_cards_the_card_tool_is_declared_and_its_calls_wait_for_the_owner() {
        let dir = tempfile::tempdir().unwrap();
        let agent = fake(dir.path(), SIDECAR_PROTOCOL).with_cards(true);
        assert!(agent.replies_as_cards());
        let (tx, rx) = futures::channel::mpsc::unbounded();
        tx.unbounded_send(BrainInput::Text("ask which invoice".into())).unwrap();
        let mut output = agent.open(ctx(1), rx.boxed());
        assert_eq!(next(&mut output).await, BrainEvent::TextDelta("Let me check.".into()));
        // Not a desktop action: no Update, no gate, straight to the owner.
        assert_eq!(
            next(&mut output).await,
            BrainEvent::Card {
                command_id: "card_1".into(),
                call: json!({"text":"Which one?","options":["March","April"]}),
            }
        );
        let init: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join("agent.sh.init")).unwrap())
                .unwrap();
        assert_eq!(init["cards"], json!(true));
        let names: Vec<&str> = init["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(names.contains(&"card"), "{names:?}");
        let system = init["system"].as_str().unwrap();
        assert!(system.contains(crate::overlay::cards::api::SYSTEM_LINES));
        assert!(!system.contains(PLAIN_REPLY));
        assert!(system.ends_with(NO_STOP));
        tx.unbounded_send(BrainInput::CardResult {
            command_id: "card_1".into(),
            result: crate::overlay::cards::api::result::answered('B', "April"),
            is_error: false,
        })
        .unwrap();
        assert_eq!(next(&mut output).await, BrainEvent::TextDelta(" Sent April.".into()));
        assert_eq!(next(&mut output).await, BrainEvent::Finished);
        let answered = std::fs::read_to_string(dir.path().join("agent.sh.results")).unwrap();
        assert!(
            answered.contains(r#""id":"card_1""#)
                && answered.contains(r#""result":{"answer":"B","option":"April"}"#)
                && answered.contains(r#""is_error":false"#),
            "{answered}"
        );
        // A result for a call it never made ends the stream as a protocol error.
        tx.unbounded_send(BrainInput::CardResult {
            command_id: "card_9".into(),
            result: json!({}),
            is_error: false,
        })
        .unwrap();
        let error = tokio::time::timeout(Duration::from_secs(10), output.next())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(error, Err(ModelError::Protocol(_))), "{error:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn without_cards_a_card_call_is_an_unknown_tool_and_nothing_mentions_cards() {
        let dir = tempfile::tempdir().unwrap();
        let agent = fake(dir.path(), SIDECAR_PROTOCOL);
        assert!(!agent.replies_as_cards());
        let (tx, rx) = futures::channel::mpsc::unbounded();
        tx.unbounded_send(BrainInput::Text("ask which invoice".into())).unwrap();
        let mut output = agent.open(ctx(1), rx.boxed());
        assert_eq!(next(&mut output).await, BrainEvent::TextDelta("Let me check.".into()));
        // Refused in the adapter like any undeclared tool; the owner sees no card.
        let after = tokio::time::timeout(Duration::from_millis(800), output.next()).await;
        assert!(
            !matches!(after, Ok(Some(Ok(BrainEvent::Card { .. })))),
            "{after:?}"
        );
        let init: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join("agent.sh.init")).unwrap())
                .unwrap();
        assert!(init.get("cards").is_none());
        let system = init["system"].as_str().unwrap();
        assert!(system.contains(PLAIN_REPLY) && !system.contains("card"), "{system}");
    }

    /// Writes the exact init lines the sidecar gets with cards off and on,
    /// for the live `sidecar/claude/test/cards-smoke.mjs`:
    /// `DESKDIVE_CARDS_SMOKE_OUT=<dir> cargo test --lib -- --ignored init_lines_for_the_cards_smoke_test`
    #[cfg(unix)]
    #[ignore = "writes files for a live smoke test"]
    #[tokio::test]
    async fn init_lines_for_the_cards_smoke_test() {
        let out = PathBuf::from(
            std::env::var("DESKDIVE_CARDS_SMOKE_OUT").expect("set DESKDIVE_CARDS_SMOKE_OUT"),
        );
        for (cards, name) in [(false, "init-plain.json"), (true, "init-cards.json")] {
            let dir = tempfile::tempdir().unwrap();
            let agent = fake(dir.path(), SIDECAR_PROTOCOL).with_cards(cards);
            command(&agent, 1, "hello").await.unwrap();
            std::fs::copy(dir.path().join("agent.sh.init"), out.join(name)).unwrap();
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn commands_of_one_session_share_one_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let agent = fake(dir.path(), SIDECAR_PROTOCOL);
        assert!(said(&command(&agent, 1, "draw a circle").await.unwrap(), "done"));
        assert!(said(&command(&agent, 2, "great, delete it").await.unwrap(), "done"));
        assert!(said(&command(&agent, 3, "and again").await.unwrap(), "done"));
        assert_eq!(spawns(dir.path()), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_prewarmed_sidecar_serves_the_first_command() {
        let dir = tempfile::tempdir().unwrap();
        let agent = fake(dir.path(), SIDECAR_PROTOCOL);
        agent.prewarm(ctx(1)).await;
        agent.prewarm(ctx(1)).await;
        let init = dir.path().join("agent.sh.init");
        tokio::time::timeout(Duration::from_secs(5), async {
            while !std::fs::read_to_string(&init).is_ok_and(|line| line.contains("\"type\":\"init\"")) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the sidecar started before any command");
        assert_eq!(spawns(dir.path()), 1);
        assert!(said(&command(&agent, 1, "draw a circle").await.unwrap(), "done"));
        agent.prewarm(ctx(2)).await;
        assert!(said(&command(&agent, 2, "and again").await.unwrap(), "done"));
        assert_eq!(spawns(dir.path()), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stopping_the_session_starts_a_new_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let agent = fake(dir.path(), SIDECAR_PROTOCOL);
        command(&agent, 1, "draw a circle").await.unwrap();
        agent.end_conversation("session").await;
        command(&agent, 2, "draw a square").await.unwrap();
        assert_eq!(spawns(dir.path()), 2);
        // Another session's stop leaves this conversation alone.
        agent.end_conversation("other").await;
        command(&agent, 3, "and again").await.unwrap();
        assert_eq!(spawns(dir.path()), 2);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn one_failed_turn_keeps_the_conversation_and_two_in_a_row_end_it() {
        let dir = tempfile::tempdir().unwrap();
        let agent = fake(dir.path(), SIDECAR_PROTOCOL);
        command(&agent, 1, "draw a circle").await.unwrap();
        assert!(command(&agent, 2, "fail once").await.is_err());
        command(&agent, 3, "delete it").await.unwrap();
        assert_eq!(spawns(dir.path()), 1);
        assert!(command(&agent, 4, "fail").await.is_err());
        assert!(command(&agent, 5, "fail again").await.is_err());
        command(&agent, 6, "draw a square").await.unwrap();
        assert_eq!(spawns(dir.path()), 2);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_quiet_spell_starts_a_new_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let mut agent = fake(dir.path(), SIDECAR_PROTOCOL);
        Arc::get_mut(&mut agent.settings).unwrap().idle_limit = Some(Duration::ZERO);
        command(&agent, 1, "draw a circle").await.unwrap();
        command(&agent, 2, "delete it").await.unwrap();
        assert_eq!(spawns(dir.path()), 2);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_dropped_turn_is_stopped_and_its_lines_never_reach_the_next_command() {
        let dir = tempfile::tempdir().unwrap();
        let agent = fake(dir.path(), SIDECAR_PROTOCOL);
        let (tx, rx) = futures::channel::mpsc::unbounded();
        tx.unbounded_send(BrainInput::Text("a slow task".into()))
            .unwrap();
        let mut output = agent.open(ctx(1), rx.boxed());
        // The turn starts and keeps running; nothing comes back.
        assert!(
            tokio::time::timeout(Duration::from_millis(300), output.next())
                .await
                .is_err()
        );
        drop(output);
        let events = command(&agent, 2, "delete it").await.unwrap();
        assert!(said(&events, "done") && !said(&events, "stale"), "{events:?}");
        let interrupts = std::fs::read_to_string(dir.path().join("agent.sh.interrupts")).unwrap();
        assert_eq!(interrupts.lines().count(), 1);
        assert_eq!(spawns(dir.path()), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn compacts_between_commands_and_keeps_the_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let agent = fake(dir.path(), SIDECAR_PROTOCOL);
        assert!(agent.compact("session").await.is_err());
        command(&agent, 1, "draw a circle").await.unwrap();
        let compaction = agent.compact("session").await.unwrap();
        assert_eq!(
            compaction,
            Compaction {
                trigger: CompactTrigger::Manual,
                summary: "We drew a circle.".into(),
                pre_tokens: Some(900),
                post_tokens: Some(100),
            }
        );
        assert!(said(&command(&agent, 2, "delete it").await.unwrap(), "done"));
        assert_eq!(spawns(dir.path()), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reports_compaction_in_the_middle_of_a_turn() {
        let dir = tempfile::tempdir().unwrap();
        let agent = fake(dir.path(), SIDECAR_PROTOCOL);
        let events = command(&agent, 1, "a long task").await.unwrap();
        let started = BrainEvent::Compaction(CompactionEvent::Started(CompactTrigger::Auto));
        let finished = BrainEvent::Compaction(CompactionEvent::Finished(Ok(Compaction {
            trigger: CompactTrigger::Auto,
            summary: "Earlier work.".into(),
            pre_tokens: Some(5000),
            post_tokens: Some(300),
        })));
        let at = |wanted: &BrainEvent| events.iter().position(|e| e == wanted);
        assert!(at(&started) < at(&finished) && at(&finished).is_some(), "{events:?}");
        assert!(at(&finished) < at(&BrainEvent::TextDelta("done".into())));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_outdated_sidecar_says_how_to_update_it() {
        let dir = tempfile::tempdir().unwrap();
        let agent = fake(dir.path(), 1);
        let error = command(&agent, 1, "draw a circle").await.unwrap_err();
        assert!(error.to_string().contains("out of date"), "{error}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_users_instructions_follow_the_system_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let mut agent = fake(dir.path(), SIDECAR_PROTOCOL);
        let own = dir.path().join("instructions.md");
        std::fs::write(&own, "Always answer in French.\n").unwrap();
        Arc::get_mut(&mut agent.settings).unwrap().instructions = Some(own);
        command(&agent, 1, "hello").await.unwrap();
        let init: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join("agent.sh.init")).unwrap())
                .unwrap();
        let system = init["system"].as_str().unwrap();
        assert!(system.starts_with(SYSTEM));
        assert!(system.ends_with("The user's own standing instructions:\nAlways answer in French."));
    }

    #[test]
    fn the_system_prompt_says_requests_come_through_speech_recognition() {
        let agent = ClaudeAgent::new(
            &profile(None, None),
            MotorMode::Direct,
            Vision::default(),
            false,
        )
        .unwrap();
        let system = agent.system_prompt("");
        for part in [
            "through speech recognition, in Hebrew, English or both in one sentence",
            "replaced by a word that sounds alike (\"item\" for iTerm)",
            "Read the request by sound and by context",
            "Act on the most plausible reading; ask only when two readings would lead to different actions that matter.",
        ] {
            assert!(system.contains(part), "{part:?} missing from the system prompt");
        }
    }

    #[test]
    fn missing_or_empty_instructions_add_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("instructions.md");
        assert_eq!(read_instructions(Some(&path)), None);
        std::fs::write(&path, "  \n").unwrap();
        assert_eq!(read_instructions(Some(&path)), None);
        assert_eq!(read_instructions(None), None);
    }

    #[test]
    fn rejects_an_unknown_effort() {
        assert!(
            ClaudeAgent::new(
                &profile(None, Some("turbo")),
                MotorMode::Direct,
                Vision::default(),
                false
            )
            .is_err()
        );
    }
}
