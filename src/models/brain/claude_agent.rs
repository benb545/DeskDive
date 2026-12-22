//! Claude through the Claude Agent SDK. A Node sidecar (`sidecar/claude`) owns the
//! conversation and the agent loop; DeskDive owns the desktop. Each desktop tool
//! call arrives from the sidecar, passes the same validation, envelope and
//! admission gate as every other brain, and is answered with the result and a
//! fresh screenshot. The sidecar uses whatever credentials Claude Code resolves
//! on this machine: `ANTHROPIC_API_KEY` when set, otherwise the local login.
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
};

use futures::{FutureExt, StreamExt};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
    sync::{Mutex, mpsc},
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
    models::{Brain, BrainEvent, BrainInput, Ctx, Input, ModelError, Output, ProfileConfig},
};

pub(crate) const DEFAULT_MODEL: &str = "claude-haiku-5-5";
/// Claude reads images up to this edge at full detail. A multi-monitor desktop
/// at DeskDive's usual 1024 leaves each monitor a few hundred pixels wide.
const DEFAULT_VISION_EDGE: u32 = 1568;
const SEMANTIC_INTENTS: [&str; 4] = ["launch_app", "focus_window", "open_url", "clipboard_paste"];
const DEFAULT_EFFORT: &str = "low";
const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

const SYSTEM: &str = "\
You are DeskDive, a voice-driven assistant that operates the user's computer \
through the desktop tools. The user speaks a request; you carry it out on screen.

- Each user message and each tool result carries the newest screenshot. It can \
span several monitors side by side; black areas are gaps between monitors, \
never click them. Points are fractions of that screenshot: (0,0) top left, \
(1,1) bottom right.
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
for permission for ordinary steps. Ask only when the request itself is unclear.
- When done, answer in one short plain sentence, no markdown.
- Never call stop to finish a task; just reply.";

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

struct Settings {
    model: String,
    effort: String,
    motor: MotorMode,
    vision: Vision,
    blocks: bool,
    launch: Launch,
    voice: Option<Voice>,
    usage: UsageMeter,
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
    /// The next turn_end belongs to an interrupted turn and must not finish this one.
    interrupted: bool,
    user: Option<String>,
    answer: String,
    /// The latest assistant message, the one spoken when the turn ends.
    last: String,
}

#[derive(Clone)]
pub(crate) struct ClaudeAgent {
    settings: Arc<Settings>,
    sessions: Arc<Mutex<HashMap<String, Arc<Mutex<Session>>>>>,
}

fn invalid() -> ModelError {
    ModelError::Protocol("Invalid Claude agent message".into())
}

enum Next {
    Input(Option<BrainInput>),
    Line(Option<Value>),
}

impl ClaudeAgent {
    pub(crate) fn new(
        profile: &ProfileConfig,
        motor: MotorMode,
        vision: Vision,
        blocks: bool,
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
                launch: Launch::resolve(),
                voice: Voice::resolve(),
                usage: UsageMeter::default(),
            }),
            sessions: Arc::default(),
        })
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
        let tools: Vec<Value> = declarations_for_mode(settings.motor, mode, settings.blocks)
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
        let system = if epoch.prefix.trim().is_empty() {
            SYSTEM.to_owned()
        } else {
            format!("{SYSTEM}\n\n{}", epoch.prefix)
        };
        let mut sidecar = Sidecar {
            _child: child,
            stdin,
            lines,
            mode,
        };
        sidecar
            .send(json!({
                "type":"init",
                "model":settings.model,
                "effort":settings.effort,
                "system":system,
                "tools":tools,
            }))
            .await?;
        Ok(sidecar)
    }

    async fn sidecar<'a>(
        &self,
        session: &'a mut Session,
        mode: ExecutionMode,
    ) -> Result<&'a mut Sidecar, ModelError> {
        if session.sidecar.as_ref().is_some_and(|s| s.mode != mode) {
            // The tool set depends on the mode. Start over with the new one.
            session.sidecar = None;
        }
        if session.sidecar.is_none() {
            session.sidecar = Some(self.spawn(&session.epoch, mode).await?);
        }
        Ok(session.sidecar.as_mut().unwrap())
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
            if session.busy || !session.outstanding.is_empty() {
                if let Some(sidecar) = session.sidecar.as_mut() {
                    sidecar.send(json!({"type":"interrupt"})).await?;
                    session.interrupted = true;
                }
            }
            session.busy = false;
            session.outstanding.clear();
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
                let mode = session.epoch.mode();
                let image = self.frame(session, screen).await?;
                self.sidecar(session, mode)
                    .await?
                    .send(json!({"type":"user","text":text,"image":image}))
                    .await?;
                session.epoch.accepted(events).await?;
                session.busy = true;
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
        }
        Ok(())
    }

    async fn on_line(
        &self,
        ctx: &Ctx,
        session: &mut Session,
        line: Value,
        events: &Events<BrainEvent>,
    ) -> Result<(), ModelError> {
        match line["type"].as_str() {
            Some("ready") => {
                tracing::info!(
                    model = line["model"].as_str().unwrap_or_default(),
                    "Claude agent ready"
                );
            }
            Some("text") if !session.interrupted => {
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
                let checked = if session.interrupted {
                    Err(ModelError::Cancelled.into())
                } else if !tool_allowed(&name, session.epoch.mode(), self.settings.blocks) {
                    Err(
                        ModelError::Protocol(format!("{name} is not available in this mode"))
                            .into(),
                    )
                } else {
                    tools::checked(self.settings.motor, &name, args, true)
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
            Some("turn_end") => {
                tracing::info!(
                    cost_usd = line["cost_usd"].as_f64().unwrap_or_default(),
                    "Claude turn ended"
                );
                tracing::debug!(%line, "Claude agent turn end");
                if let Some(usage) = line.get("usage").filter(|u| u.is_object()) {
                    let mut usage = usage.clone();
                    anthropic::usage(&mut usage);
                    self.settings.usage.record(&usage);
                }
                if std::mem::take(&mut session.interrupted) {
                    return Ok(());
                }
                session.busy = false;
                session.outstanding.clear();
                if line["ok"] != true {
                    session.epoch.abort_staged();
                    return Err(ModelError::Unavailable(format!(
                        "Claude agent turn failed: {}",
                        line["error"].as_str().unwrap_or("unknown error")
                    )));
                }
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
            Some("error") => {
                session.sidecar = None;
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

    fn usage(&self) -> Usage {
        self.settings.usage.snapshot()
    }

    fn open(&self, ctx: Ctx, input: Input<BrainInput>) -> Output<BrainEvent> {
        let agent = self.clone();
        output(ctx.clone(), move |events| async move {
            let session = agent
                .sessions
                .lock()
                .await
                .entry(ctx.session_id.clone())
                .or_default()
                .clone();
            let mut session = session.lock_owned().await;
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
                        session.sidecar = None;
                        session.busy = false;
                        session.outstanding.clear();
                        return Err(ModelError::Unavailable("Claude agent exited".into()));
                    }
                    Next::Line(Some(line)) => {
                        agent.on_line(&ctx, &mut session, line, &events).await?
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
