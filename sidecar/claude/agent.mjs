#!/usr/bin/env node
// DeskDive Claude agent sidecar.
//
// DeskDive's `claude-agent` brain spawns this process and talks to it with one
// JSON object per line on stdin/stdout. The Claude Agent SDK owns the
// conversation and the agent loop; DeskDive owns the desktop. Every desktop tool
// call is forwarded to DeskDive, which runs it through its own safety gate and
// answers with the result and a fresh screenshot.
//
// DeskDive -> sidecar
//   {"type":"init","model":"claude-haiku-5-5","effort":"low","system":"...","tools":[{name,description,parameters}]}
//   {"type":"user","text":"...","image":"<base64 jpeg>"?}
//   {"type":"tool_result","id":"call_1","result":{...},"image":"<base64 jpeg>"?,"is_error":false}
//   {"type":"set_model","model":"claude-sonnet-5-5"}
//   {"type":"interrupt"}
//
// sidecar -> DeskDive
//   {"type":"ready","model":"...","auth":"..."}
//   {"type":"text","text":"..."}
//   {"type":"tool_call","id":"call_1","name":"click","args":{...}}
//   {"type":"turn_end","ok":true,"model":"...","cost_usd":0.001,"usage":{...}}
//   {"type":"error","message":"..."}
//
// Credentials are whatever Claude Code itself resolves on this machine:
// ANTHROPIC_API_KEY when set, otherwise the local Claude Code login.
import { createInterface } from "node:readline";
import { mkdirSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { query, tool, createSdkMcpServer } from "@anthropic-ai/claude-agent-sdk";
import { z } from "zod";

const SERVER = "desktop";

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
  return { type: "user", message: { role: "user", content }, parent_tool_use_id: null };
}

const inbox = new Inbox();
const pending = new Map();
let seq = 0;
let session = null;

function toolResult(message) {
  const content = [{ type: "text", text: JSON.stringify(message.result ?? null) }];
  if (message.image) content.push({ type: "image", data: message.image, mimeType: "image/jpeg" });
  return { content, isError: message.is_error === true };
}

function cancelPending(reason) {
  for (const [id, resolve] of pending) {
    resolve({ content: [{ type: "text", text: JSON.stringify({ status: "cancelled", reason }) }], isError: true });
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
        const id = `call_${++seq}`;
        const answer = new Promise((resolve) => pending.set(id, resolve));
        send({ type: "tool_call", id, name, args });
        return answer;
      }),
    );
  }
  return tools;
}

async function run(init) {
  const tools = desktopTools(init.tools ?? []);
  const cwd = join(homedir(), ".config", "deskdive", "claude-agent");
  mkdirSync(cwd, { recursive: true });
  const options = {
    model: init.model || "claude-haiku-5-5",
    systemPrompt: init.system || "You operate the user's desktop through the desktop tools.",
    // No Claude Code built-ins: no shell, files or web. Only DeskDive's tools.
    tools: [],
    mcpServers: { [SERVER]: createSdkMcpServer({ name: SERVER, version: "0.1.0", tools }) },
    allowedTools: tools.map((t) => `mcp__${SERVER}__${t.name}`),
    permissionMode: "dontAsk",
    // Ignore ~/.claude and project settings, hooks, skills and CLAUDE.md.
    settingSources: [],
    // Only the desktop server: no user, plugin or claude.ai connector MCP
    // servers. Connectors otherwise load mid-turn and add tens of thousands of
    // tokens of tool listings to every call.
    strictMcpConfig: true,
    settings: { disableClaudeAiConnectors: true },
    skills: [],
    // Screenshots stay out of ~/.claude/projects.
    persistSession: false,
    cwd,
    stderr: (data) => log(data.trimEnd()),
  };
  if (init.effort) options.effort = init.effort;
  session = query({ prompt: inbox, options });
  for await (const message of session) {
    switch (message.type) {
      case "system":
        if (message.subtype === "init") {
          send({ type: "ready", model: message.model, auth: message.apiKeySource ?? "unknown" });
        }
        break;
      case "assistant": {
        const u = message.message.usage ?? {};
        log(
          `call model=${message.message.model} in=${u.input_tokens ?? 0} write=${u.cache_creation_input_tokens ?? 0}`,
          `read=${u.cache_read_input_tokens ?? 0} out=${u.output_tokens ?? 0} stop=${message.message.stop_reason ?? ""}`,
        );
        for (const block of message.message.content ?? []) {
          if (block.type === "text" && block.text.trim()) send({ type: "text", text: block.text });
        }
        break;
      }
      case "result":
        cancelPending("turn ended");
        send({
          type: "turn_end",
          ok: message.subtype === "success" && !message.is_error,
          model: Object.keys(message.modelUsage ?? {})[0] ?? null,
          cost_usd: message.total_cost_usd ?? null,
          usage: message.usage ?? null,
          error: message.subtype === "success" ? null : message.subtype,
        });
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
      inbox.push(userMessage(String(message.text ?? ""), message.image));
      break;
    case "tool_result": {
      const resolve = pending.get(message.id);
      if (resolve) {
        pending.delete(message.id);
        resolve(toolResult(message));
      }
      break;
    }
    case "set_model":
      session?.setModel(message.model).catch((error) => log(`set_model failed: ${error.message}`));
      break;
    case "interrupt":
      cancelPending("interrupted");
      session?.interrupt().catch((error) => log(`interrupt failed: ${error.message}`));
      break;
    default:
      send({ type: "error", message: `Unknown message type ${message.type}` });
  }
});
lines.on("close", () => {
  cancelPending("deskdive closed");
  inbox.close();
});
