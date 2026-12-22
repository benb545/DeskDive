#!/usr/bin/env node
// DeskDive Claude agent sidecar.
//
// DeskDive's `claude-agent` brain spawns this process and talks to it with one
// JSON object per line on stdin/stdout. The Claude Agent SDK owns the
// conversation and the agent loop; DeskDive owns the desktop. Every desktop tool
// call is forwarded to DeskDive, which runs it through its own safety gate and
// answers with the result and a fresh screenshot. One process is one
// conversation: it lives across DeskDive's commands until DeskDive closes it.
//
// Protocol version 4.
//
// DeskDive -> sidecar
//   {"type":"init","model":"claude-haiku-5-5","effort":"low","system":"...","tools":[{name,description,parameters}],"compact_window":200000?,"cards":true?}
//       "cards": DeskDive shows Claude's replies as on-screen cards and
//       declares the `card` tool; load the bundled deskdive-screen plugin
//       and its on-screen skill (deskdive-screen/ next to this file).
//   {"type":"user","text":"...","image":"<base64 jpeg>"?}
//       A message that arrives while a turn runs waits for that turn to end
//       and then runs as its own turn.
//   {"type":"tool_result","id":"call_1","result":{...},"image":"<base64 jpeg>"?,"is_error":false}
//   {"type":"set_model","model":"claude-sonnet-5-5"}
//   {"type":"interrupt"}
//       Stop the running turn. Always answered by exactly one "interrupted",
//       after the last line of that turn. User messages sent before it and not
//       yet started are dropped.
//   {"type":"compact","instructions":"..."?}
//       Compact the conversation now. Always answered by "compact_start" and
//       then "compact_end". Refused (ok false) while a turn is running.
//   {"type":"steer","text":"..."}
//       Words for the running turn (early start: the user's final words after
//       Claude began on the interim ones). Held here, not in the SDK's queue,
//       which an interrupt does not clear; Claude reads it together with the
//       next tool result. A tool call Claude makes while it is held is
//       answered as not run, without reaching DeskDive, since Claude planned
//       it without these words. If the turn ends first, the words run as a
//       continuation of it: that turn_end carries "continues":true and
//       DeskDive keeps waiting. An interrupt drops it. With no turn running
//       it starts one.
//
// sidecar -> DeskDive
//   {"type":"ready","protocol":4,"model":"...","auth":"...","session":"...","skills":["deskdive-screen:on-screen"]}  once, when the conversation starts
//   {"type":"text","text":"..."}
//   {"type":"tool_call","id":"call_1","name":"click","args":{...}}
//   {"type":"turn_end","ok":true,"model":"...","cost_usd":0.001,"session_cost_usd":0.004,"usage":{...},"error":null}
//       "continues":true when held "steer" words run next as part of the same turn
//   {"type":"interrupted","cost_usd":0.001|null,"usage":{...}|null}
//   {"type":"steered"}  Claude has read the words of a "steer"
//   {"type":"compact_start","trigger":"manual"|"auto"}
//   {"type":"compact_end","trigger":"manual"|"auto","ok":true,"summary":"...","pre_tokens":N|null,
//    "post_tokens":N|null,"duration_ms":N|null,"cost_usd":N|null,"usage":{...}|null,"error":null}
//   {"type":"error","message":"..."}
//
// The SDK compacts on its own when the context fills ("auto"); that produces
// the same compact_start/compact_end pair in the middle of a turn. Idle
// compaction between turns is turned off.
//
// Credentials are whatever Claude Code itself resolves on this machine:
// ANTHROPIC_API_KEY when set, otherwise the local Claude Code login.
// DESKDIVE_CLAUDE_CWD overrides the working directory, DESKDIVE_CLAUDE_TRACE=1
// logs every SDK message type to stderr.
import { createInterface } from "node:readline";
import { existsSync, mkdirSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { randomUUID } from "node:crypto";
import { fileURLToPath } from "node:url";
import { query, tool, createSdkMcpServer } from "@anthropic-ai/claude-agent-sdk";
import { z } from "zod";

const SERVER = "desktop";
const PROTOCOL = 4;
// The on-screen skill: how to talk through cards. Loaded only with "cards".
const SCREEN_PLUGIN = fileURLToPath(new URL("./deskdive-screen", import.meta.url));
const SCREEN_SKILL = "deskdive-screen:on-screen";
const NOT_RUN =
  "Not run: you planned this before the user finished speaking. Read their final words and do it again if it is still needed.";
const TRACE = /^(1|true|on|yes)$/i.test(process.env.DESKDIVE_CLAUDE_TRACE ?? "");

function send(message) {
  process.stdout.write(JSON.stringify(message) + "\n");
}

function log(...parts) {
  process.stderr.write(`[claude-agent] ${parts.join(" ")}\n`);
}

/** A single-consumer async queue that feeds the SDK's streaming input. */
class Inbox {
  #items = [];
  #waiting = null;
  #closed = false;

  push(item) {
    if (this.#waiting) {
      const resolve = this.#waiting;
      this.#waiting = null;
      resolve({ value: item, done: false });
    } else {
      this.#items.push(item);
    }
  }

  close() {
    this.#closed = true;
    if (this.#waiting) {
      const resolve = this.#waiting;
      this.#waiting = null;
      resolve({ value: undefined, done: true });
    }
  }

  [Symbol.asyncIterator]() {
    return {
      next: () => {
        if (this.#items.length) return Promise.resolve({ value: this.#items.shift(), done: false });
        if (this.#closed) return Promise.resolve({ value: undefined, done: true });
        return new Promise((resolve) => {
          this.#waiting = resolve;
        });
      },
    };
  }
}

function userMessage(text, image) {
  const content = [];
  if (image) {
    content.push({ type: "image", source: { type: "base64", media_type: "image/jpeg", data: image } });
  }
  content.push({ type: "text", text });
  return { type: "user", message: { role: "user", content }, parent_tool_use_id: null, uuid: randomUUID() };
}

const inbox = new Inbox();
const pending = new Map();
let seq = 0;
let session = null;
let announced = false;

// The SDK works on one thing at a time: a user turn or a manual compaction.
// Anything that arrives meanwhile waits in `held`, so the SDK never folds two
// of DeskDive's messages into one turn.
let running = null; // "user" | "compact" | null
// Interrupts received for the running turn. Each one is answered once it ends.
let interrupting = 0;
const held = [];
let compaction = null;
// A "steer" waiting for Claude's next step, and one handed to the SDK that
// Claude has not read yet (its uuid). The SDK reports each queued message as
// "queued" and then "started" in command_lifecycle messages.
let steering = null;
let steerUuid = null;
const queued = new Map();
// A steer the SDK had queued when DeskDive interrupted: the SDK keeps it and
// starts it as a turn of its own, which is stopped at once, unseen.
let staleSteer = null;
let silentInterrupt = false;
// Cumulative totals of the previous result, to report what one turn cost.
let lastCost = 0;
let lastTokens = null;

function toolResult(message) {
  const content = [{ type: "text", text: JSON.stringify(message.result ?? null) }];
  if (message.image) content.push({ type: "image", data: message.image, mimeType: "image/jpeg" });
  return { content, isError: message.is_error === true };
}

function cancelled(reason) {
  return { content: [{ type: "text", text: JSON.stringify({ status: "cancelled", reason }) }], isError: true };
}

function notRun() {
  return { content: [{ type: "text", text: JSON.stringify({ status: "not_run", reason: NOT_RUN }) }], isError: true };
}

/**
 * Hands a held steer to the SDK and waits, briefly, until the SDK has taken
 * it into its queue, so the model call that follows reads it.
 */
async function fold() {
  if (!steering) return;
  const message = steering;
  steering = null;
  steerUuid = message.uuid;
  const taken = new Promise((resolve) => queued.set(message.uuid, resolve));
  inbox.push(message);
  await Promise.race([taken, new Promise((resolve) => setTimeout(resolve, 250))]);
  queued.delete(message.uuid);
}

function steered(uuid) {
  if (uuid && uuid === steerUuid) {
    steerUuid = null;
    send({ type: "steered" });
  }
}

function cancelPending(reason) {
  for (const [id, resolve] of pending) {
    resolve(cancelled(reason));
    pending.delete(id);
  }
}

function desktopTools(declarations) {
  const tools = [];
  for (const declaration of declarations) {
    let shape;
    try {
      shape = z.fromJSONSchema(declaration.parameters ?? { type: "object", properties: {} }).shape;
    } catch (error) {
      log(`skipping tool ${declaration.name}: ${error.message}`);
      continue;
    }
    if (!shape) {
      log(`skipping tool ${declaration.name}: parameters are not an object schema`);
      continue;
    }
    const name = declaration.name;
    tools.push(
      tool(name, declaration.description ?? name, shape, async (args) => {
        // A call from a turn DeskDive has stopped never reaches the desktop.
        if (running !== "user" || interrupting) return cancelled("interrupted");
        // Planned without the words DeskDive is holding for Claude.
        if (steering) {
          log(`not running ${name}: planned before the final words`);
          await fold();
          return notRun();
        }
        const id = `call_${++seq}`;
        const answer = new Promise((resolve) => pending.set(id, resolve));
        send({ type: "tool_call", id, name, args });
        return answer;
      }),
    );
  }
  return tools;
}

function submit(item) {
  if (running) held.push(item);
  else start(item);
}

function start(item) {
  if (item.kind === "compact") {
    running = "compact";
    beginCompaction("manual");
    const text = item.instructions ? `/compact ${item.instructions}` : "/compact";
    inbox.push({ type: "user", message: { role: "user", content: text }, parent_tool_use_id: null });
  } else {
    running = "user";
    inbox.push(item.message);
    if (item.steer) steerUuid = item.message.uuid;
  }
}

function startNext() {
  while (!running && held.length) start(held.shift());
}

function beginCompaction(trigger) {
  if (compaction) return;
  compaction = { trigger, summary: null, pre: null, post: null, duration: null, ok: null, error: null, boundary: false };
  send({ type: "compact_start", trigger });
}

/**
 * Ends an automatic compaction once the SDK has reported its result, boundary
 * and summary. A manual one ends with the result of its /compact turn, which
 * comes last and carries the cost.
 */
function maybeEndCompaction() {
  const c = compaction;
  if (!c || running === "compact") return;
  if (c.ok === false || (c.ok === true && c.boundary && c.summary !== null)) endCompaction();
}

function endCompaction(extra = {}) {
  const c = compaction;
  if (!c) return;
  compaction = null;
  const ok = c.ok ?? c.boundary;
  send({
    type: "compact_end",
    trigger: c.trigger,
    ok,
    summary: c.summary ?? "",
    pre_tokens: c.pre,
    post_tokens: c.post,
    duration_ms: c.duration,
    cost_usd: extra.cost_usd ?? null,
    usage: extra.usage ?? null,
    error: ok ? null : (c.error ?? extra.error ?? "The conversation was not compacted"),
  });
}

/** Summed model usage of the whole conversation, in the Messages API shape. */
function tokens(modelUsage) {
  const total = { input_tokens: 0, output_tokens: 0, cache_read_input_tokens: 0, cache_creation_input_tokens: 0 };
  for (const u of Object.values(modelUsage ?? {})) {
    total.input_tokens += u.inputTokens ?? 0;
    total.output_tokens += u.outputTokens ?? 0;
    total.cache_read_input_tokens += u.cacheReadInputTokens ?? 0;
    total.cache_creation_input_tokens += u.cacheCreationInputTokens ?? 0;
  }
  return total;
}

function onResult(message) {
  const total = message.total_cost_usd ?? lastCost;
  const cost = Math.max(0, total - lastCost);
  lastCost = total;
  const now = tokens(message.modelUsage);
  const before = lastTokens ?? { input_tokens: 0, output_tokens: 0, cache_read_input_tokens: 0, cache_creation_input_tokens: 0 };
  lastTokens = now;
  if (!running) {
    log(`ignoring a result outside a turn: ${message.subtype}`);
    return;
  }
  const failed = message.subtype !== "success" || message.is_error;
  if (running === "compact") {
    const usage = Object.fromEntries(Object.keys(now).map((k) => [k, Math.max(0, now[k] - before[k])]));
    const reason = failed ? (message.errors?.join("; ") || message.subtype) : null;
    if (compaction && compaction.ok === null && !compaction.boundary && message.result) {
      compaction.error = String(message.result).trim() || reason;
    }
    endCompaction({ cost_usd: cost, usage, error: reason });
  } else {
    cancelPending("turn ended");
    endCompaction();
    if (interrupting && silentInterrupt) {
      log("stopped the words DeskDive had steered with before it interrupted");
    } else if (interrupting) {
      send({ type: "interrupted", cost_usd: cost, usage: message.usage ?? null });
      for (let i = 1; i < interrupting; i++) send({ type: "interrupted", cost_usd: null, usage: null });
    } else {
      // Words DeskDive steered with that Claude has not read yet: they run
      // next, as a continuation of this turn.
      const continues = steering !== null || steerUuid !== null;
      send({
        type: "turn_end",
        ok: !failed,
        model: Object.keys(message.modelUsage ?? {})[0] ?? null,
        cost_usd: cost,
        session_cost_usd: message.total_cost_usd ?? null,
        usage: message.usage ?? null,
        error: failed ? message.subtype : null,
        continues,
      });
      if (continues) {
        interrupting = 0;
        if (steering) {
          const message = steering;
          steering = null;
          start({ kind: "user", message, steer: true });
        }
        // Otherwise the SDK already holds them and starts them itself.
        running = "user";
        return;
      }
    }
  }
  running = null;
  interrupting = 0;
  silentInterrupt = false;
  startNext();
}

function trace(message) {
  if (!TRACE) return;
  const detail = [];
  if (message.subtype) detail.push(message.subtype);
  if (message.type === "system" && message.subtype === "status") {
    detail.push(`status=${message.status} result=${message.compact_result ?? ""} error=${message.compact_error ?? ""}`);
  }
  if (message.type === "system" && message.subtype === "compact_boundary") detail.push(JSON.stringify(message.compact_metadata));
  if (message.type === "system" && message.subtype === "local_command_output") detail.push(JSON.stringify(message.content));
  if (message.type === "user") detail.push(`synthetic=${message.isSynthetic ?? false} replay=${message.isReplay ?? false}`);
  if (message.type === "result") detail.push(`cost=${message.total_cost_usd} result=${JSON.stringify(message.result ?? null)}`);
  log(`trace ${message.type} ${detail.join(" ")}`);
}

/** The Skill tool and the bundled plugin, when DeskDive shows cards. */
function screenSkill(init) {
  if (init.cards !== true) return { tools: [], skills: [] };
  if (!existsSync(SCREEN_PLUGIN)) {
    log(`no on-screen skill at ${SCREEN_PLUGIN}; run scripts/install-claude-agent.sh again`);
    return { tools: [], skills: [] };
  }
  return {
    // The Skill tool only: still no shell, files or web.
    tools: ["Skill"],
    plugins: [{ type: "local", path: SCREEN_PLUGIN, skipMcpDiscovery: true }],
    skills: [SCREEN_SKILL],
  };
}

async function run(init) {
  const tools = desktopTools(init.tools ?? []);
  const screen = screenSkill(init);
  const cwd = process.env.DESKDIVE_CLAUDE_CWD || join(homedir(), ".config", "deskdive", "claude-agent");
  mkdirSync(cwd, { recursive: true });
  const options = {
    model: init.model || "claude-haiku-5-5",
    systemPrompt: init.system || "You operate the user's desktop through the desktop tools.",
    // No Claude Code built-ins: no shell, files or web. Only DeskDive's
    // tools, and the Skill tool for the on-screen skill when cards are on.
    tools: screen.tools,
    mcpServers: { [SERVER]: createSdkMcpServer({ name: SERVER, version: "0.1.0", tools }) },
    allowedTools: tools.map((t) => `mcp__${SERVER}__${t.name}`),
    permissionMode: "dontAsk",
    // Ignore ~/.claude and project settings, hooks, skills and CLAUDE.md.
    settingSources: [],
    // Only the desktop server: no user, plugin or claude.ai connector MCP
    // servers. Connectors otherwise load mid-turn and add tens of thousands of
    // tokens of tool listings to every call. Compaction happens only on
    // request or when a turn fills the context, never while DeskDive is idle.
    strictMcpConfig: true,
    settings: { disableClaudeAiConnectors: true, idleCompaction: false },
    skills: screen.skills,
    // Screenshots stay out of ~/.claude/projects.
    persistSession: false,
    hooks: {
      PreCompact: [
        {
          hooks: [
            async (input) => {
              beginCompaction(input.trigger);
              return {};
            },
          ],
        },
      ],
      PostCompact: [
        {
          hooks: [
            async (input) => {
              if (compaction) {
                compaction.summary = input.compact_summary ?? "";
                maybeEndCompaction();
              }
              return {};
            },
          ],
        },
      ],
    },
    cwd,
    stderr: (data) => log(data.trimEnd()),
  };
  if (screen.plugins) options.plugins = screen.plugins;
  if (init.effort) options.effort = init.effort;
  // Haiku's default window lets a conversation grow to almost a million tokens
  // before the SDK compacts it. A smaller window (at least 100000) compacts sooner.
  if (Number.isInteger(init.compact_window) && init.compact_window >= 100000) {
    options.settings.autoCompactWindow = init.compact_window;
  }
  session = query({ prompt: inbox, options });
  for await (const message of session) {
    trace(message);
    switch (message.type) {
      case "system":
        if (message.subtype === "init" && !announced) {
          announced = true;
          send({
            type: "ready",
            protocol: PROTOCOL,
            model: message.model,
            auth: message.apiKeySource ?? "unknown",
            session: message.session_id ?? null,
            skills: message.skills ?? [],
          });
        } else if (message.subtype === "status") {
          if (message.status === "compacting") {
            beginCompaction(running === "compact" ? "manual" : "auto");
          } else if (compaction && message.compact_result) {
            compaction.ok = message.compact_result === "success";
            compaction.error = message.compact_error ?? null;
            maybeEndCompaction();
          }
        } else if (message.subtype === "compact_boundary") {
          const meta = message.compact_metadata ?? {};
          beginCompaction(meta.trigger ?? (running === "compact" ? "manual" : "auto"));
          compaction.boundary = true;
          compaction.pre = meta.pre_tokens ?? null;
          compaction.post = meta.post_tokens ?? null;
          compaction.duration = meta.duration_ms ?? null;
          maybeEndCompaction();
        } else if (message.subtype === "local_command_output" && compaction && running === "compact") {
          // /compact refusals ("not enough messages") come back as command output.
          compaction.error = String(message.content ?? "").trim() || null;
        }
        break;
      case "assistant": {
        const u = message.message.usage ?? {};
        log(
          `call model=${message.message.model} in=${u.input_tokens ?? 0} write=${u.cache_creation_input_tokens ?? 0}`,
          `read=${u.cache_read_input_tokens ?? 0} out=${u.output_tokens ?? 0} stop=${message.message.stop_reason ?? ""}`,
        );
        // Built-in tools (the Skill tool) run inside the SDK; DeskDive never sees them.
        for (const block of message.message.content ?? []) {
          if (block.type === "tool_use" && !String(block.name).startsWith("mcp__")) {
            log(`builtin ${block.name} ${JSON.stringify(block.input ?? {}).slice(0, 120)}`);
          }
        }
        if (running !== "user" || interrupting) break;
        // Claude answers again only once an automatic compaction is over.
        endCompaction();
        // Written before Claude read the words DeskDive is holding for it.
        if (steering) break;
        for (const block of message.message.content ?? []) {
          if (block.type === "text" && block.text.trim()) send({ type: "text", text: block.text });
        }
        break;
      }
      case "command_lifecycle":
        if (message.state === "queued") queued.get(message.command_uuid)?.();
        if (message.state === "started" && message.command_uuid === staleSteer) {
          staleSteer = null;
          running = "user";
          interrupting = 1;
          silentInterrupt = true;
          session?.interrupt().catch((error) => log(`interrupt failed: ${error.message}`));
        } else if (message.state === "started") {
          steered(message.command_uuid);
        }
        break;
      case "result":
        onResult(message);
        if (TRACE) {
          session
            .getContextUsage({ detail: "summary" })
            .then((u) =>
              log(`trace context tokens=${u.total_tokens}/${u.raw_max_tokens} auto_compact=${u.isAutoCompactEnabled} threshold=${u.autoCompactThreshold ?? ""}`),
            )
            .catch((error) => log(`trace context unavailable: ${error.message}`));
        }
        break;
      default:
        break;
    }
  }
}

let started = false;
const lines = createInterface({ input: process.stdin, crlfDelay: Infinity });
lines.on("line", (line) => {
  if (!line.trim()) return;
  let message;
  try {
    message = JSON.parse(line);
  } catch {
    send({ type: "error", message: "Invalid JSON from DeskDive" });
    return;
  }
  switch (message.type) {
    case "init":
      if (started) return;
      started = true;
      run(message)
        .catch((error) => {
          send({ type: "error", message: String(error?.message ?? error) });
          process.exitCode = 1;
        })
        .finally(() => process.exit());
      break;
    case "user":
      submit({ kind: "user", message: userMessage(String(message.text ?? ""), message.image) });
      break;
    case "tool_result": {
      const resolve = pending.get(message.id);
      if (resolve) {
        pending.delete(message.id);
        // Claude reads held words together with this result.
        fold().then(() => resolve(toolResult(message)));
      }
      break;
    }
    case "steer": {
      const steer = userMessage(String(message.text ?? ""));
      if (running === "user" && !interrupting) {
        steering = steer;
      } else if (!interrupting) {
        // No turn to steer: the words start one.
        submit({ kind: "user", message: steer, steer: true });
      }
      break;
    }
    case "set_model":
      session?.setModel(message.model).catch((error) => log(`set_model failed: ${error.message}`));
      break;
    case "interrupt": {
      // Messages of the stopped turn that have not started never will.
      for (let i = held.length - 1; i >= 0; i--) if (held[i].kind === "user") held.splice(i, 1);
      steering = null;
      if (steerUuid) {
        staleSteer = steerUuid;
        steerUuid = null;
      }
      if (running === "user") {
        if (!interrupting++) {
          cancelPending("interrupted");
          session?.interrupt().catch((error) => log(`interrupt failed: ${error.message}`));
        }
      } else {
        // Nothing of DeskDive's is running; a compaction carries on.
        send({ type: "interrupted", cost_usd: null, usage: null });
      }
      break;
    }
    case "compact":
      if (running === "user" || held.length) {
        send({ type: "compact_start", trigger: "manual" });
        send({
          type: "compact_end",
          trigger: "manual",
          ok: false,
          summary: "",
          pre_tokens: null,
          post_tokens: null,
          duration_ms: null,
          cost_usd: null,
          usage: null,
          error: "Claude is busy with a command",
        });
      } else {
        submit({ kind: "compact", instructions: typeof message.instructions === "string" ? message.instructions.trim() : "" });
      }
      break;
    default:
      send({ type: "error", message: `Unknown message type ${message.type}` });
  }
});
lines.on("close", () => {
  cancelPending("deskdive closed");
  inbox.close();
});
