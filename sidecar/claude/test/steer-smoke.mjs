#!/usr/bin/env node
// Live smoke test of the sidecar's "steer" message (protocol 3) against the
// real Claude Agent SDK and model. Nothing touches the desktop: every tool
// call gets a canned answer.
//
//   DESKDIVE_CLAUDE_CWD=/some/scratch/dir node test/steer-smoke.mjs [agent.mjs]
//
// Run it from a copy of the sidecar that has its node_modules. It spends a
// few cents with claude-haiku-5-5 and prints the cost of each case.
//
// 1. folded:    a steer sent while a tool call waits is read with its result.
// 2. continued: a steer that arrives after Claude stopped calling tools runs
//               as the continuation of the same turn ("continues":true).
// 3. dropped:   an interrupt drops a held steer; the next command is clean.
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const agent = process.argv[2] ?? join(dirname(fileURLToPath(import.meta.url)), "..", "agent.mjs");
if (!process.env.DESKDIVE_CLAUDE_CWD) {
  console.error("Set DESKDIVE_CLAUDE_CWD to a scratch directory.");
  process.exit(2);
}

const SYSTEM =
  "You drive a desktop for the user through the tools. Use a tool for every action; never claim an action you did not take. Be brief.";
const TOOLS = [
  {
    name: "open_app",
    description: "Open or focus an application by name",
    parameters: { type: "object", properties: { name: { type: "string" } }, required: ["name"] },
  },
  {
    name: "open_url",
    description: "Open a URL in the frontmost browser",
    parameters: { type: "object", properties: { url: { type: "string" } }, required: ["url"] },
  },
  {
    name: "type_text",
    description: "Type text at the keyboard focus",
    parameters: { type: "object", properties: { text: { type: "string" } }, required: ["text"] },
  },
];

const interim = (words) =>
  `(interim) The user is still speaking; their words so far: "${words}". Start on it now. Your desktop actions wait until the user has finished; then each one runs if it still fits their request, or comes back as not run. If their final words differ, they come in a message that starts with "(final)"; follow that over these words.`;
const final = (words) =>
  `(final) The user finished speaking. Their full request: "${words}". Follow it over the words so far; actions of yours that no longer fit came back as not run.`;

/** One sidecar process with a line reader and a wait-for-line helper. */
function sidecar() {
  const child = spawn(process.execPath, [agent], { stdio: ["pipe", "pipe", "inherit"], env: process.env });
  const lines = [];
  const waiters = [];
  createInterface({ input: child.stdout }).on("line", (line) => {
    const message = JSON.parse(line);
    lines.push(message);
    console.log("  <-", line.length > 220 ? line.slice(0, 220) + "…" : line);
    for (const waiter of [...waiters]) waiter();
  });
  const send = (message) => {
    console.log("  ->", JSON.stringify(message).slice(0, 160));
    child.stdin.write(JSON.stringify(message) + "\n");
  };
  /** The first line from index `from` on that matches, within `ms`. */
  const next = (test, from = 0, ms = 60_000) =>
    new Promise((resolve, reject) => {
      const check = () => {
        const index = lines.findIndex((m, i) => i >= from && test(m));
        if (index >= 0) {
          waiters.splice(waiters.indexOf(check), 1);
          clearTimeout(timer);
          resolve({ message: lines[index], index });
        }
      };
      const timer = setTimeout(() => {
        waiters.splice(waiters.indexOf(check), 1);
        reject(new Error(`timed out waiting after line ${from}: ${test}`));
      }, ms);
      waiters.push(check);
      check();
    });
  send({ type: "init", model: "claude-haiku-5-5", effort: "low", system: SYSTEM, tools: TOOLS });
  return { child, lines, send, next };
}

const ok = (id) => ({ type: "tool_result", id, result: { status: "verified" }, is_error: false });
const failures = [];
const check = (name, condition, detail = "") => {
  console.log(`  ${condition ? "ok  " : "FAIL"} ${name}${detail ? ` (${detail})` : ""}`);
  if (!condition) failures.push(name);
};
let spent = 0;
const cost = (lines) => {
  const ends = lines.filter((m) => m.type === "turn_end" || m.type === "interrupted");
  const session = Math.max(0, ...ends.map((m) => m.session_cost_usd ?? 0));
  const sum = ends.reduce((s, m) => s + (m.cost_usd ?? 0), 0);
  return Math.max(session, sum);
};

/** Answers every tool call from line `from` on until a turn_end that does not continue. */
async function finish(s, from) {
  for (let at = from; ; ) {
    const { message, index } = await s.next((m) => m.type === "tool_call" || (m.type === "turn_end" && !m.continues), at);
    if (message.type === "turn_end") return index;
    s.send(ok(message.id));
    at = index + 1;
  }
}

async function folded() {
  console.log("1. folded: the final words arrive while a tool call waits");
  const s = sidecar();
  s.send({ type: "user", text: interim("open Safari") });
  const { message: call, index } = await s.next((m) => m.type === "tool_call");
  // Hold the result, as DeskDive holds the call until the final transcript.
  s.send({ type: "steer", text: final("open Safari and go to example.com") });
  s.send(ok(call.id));
  const { index: steered } = await s.next((m) => m.type === "steered", index);
  const end = await finish(s, index + 1);
  const after = s.lines.slice(steered, end);
  check("the steer was read", steered > index);
  check(
    "Claude acted on the final words",
    after.some((m) => m.type === "tool_call" && JSON.stringify(m.args).includes("example.com")),
  );
  check("one turn_end, not continued", s.lines.filter((m) => m.type === "turn_end").length === 1);
  s.child.stdin.end();
  return cost(s.lines);
}

async function continued() {
  console.log("2. continued: the turn ends before Claude reads the final words");
  const s = sidecar();
  s.send({ type: "user", text: "Reply with just the word ready. Do not use any tool." });
  // As soon as Claude speaks it has no tool call left to fold the words into.
  const { index } = await s.next((m) => m.type === "text");
  s.send({ type: "steer", text: final("open Safari") });
  const end = await finish(s, index);
  const ends = s.lines.filter((m) => m.type === "turn_end");
  const steered = s.lines.findIndex((m) => m.type === "steered");
  check("a continuing turn_end, then the last one", ends.length === 2 && ends[0].continues === true, `${ends.length} turn_end`);
  check("the steer was read", steered > 0 && steered < end);
  check(
    "Claude acted on the steered words",
    s.lines.slice(steered).some((m) => m.type === "tool_call" && /safari/i.test(JSON.stringify(m.args))),
  );
  s.child.stdin.end();
  return cost(s.lines);
}

async function dropped() {
  console.log("3. dropped: an interrupt drops a held steer");
  const s = sidecar();
  s.send({ type: "user", text: interim("type hello") });
  const { message: call, index } = await s.next((m) => m.type === "tool_call");
  s.send({ type: "steer", text: final("type goodbye") });
  s.send({ type: "interrupt" });
  const { index: stopped } = await s.next((m) => m.type === "interrupted", index);
  // The late result of the stopped call is ignored.
  s.send(ok(call.id));
  s.send({ type: "user", text: "Open the app named Notes." });
  const end = await finish(s, stopped + 1);
  const later = s.lines.slice(stopped + 1, end + 1);
  check("exactly one interrupted", s.lines.filter((m) => m.type === "interrupted").length === 1);
  check("the dropped words were never read", !s.lines.some((m) => m.type === "steered"));
  check("the next command runs on its own", later.some((m) => m.type === "tool_call" && /notes/i.test(JSON.stringify(m.args))));
  check("nothing typed goodbye", !s.lines.some((m) => m.type === "tool_call" && /goodbye/i.test(JSON.stringify(m.args))));
  s.child.stdin.end();
  return cost(s.lines);
}

for (const run of [folded, continued, dropped]) {
  try {
    const usd = await run();
    spent += usd;
    console.log(`  cost $${usd.toFixed(4)}\n`);
  } catch (error) {
    failures.push(`${run.name}: ${error.message}`);
    console.log(`  FAIL ${error.message}\n`);
  }
}
console.log(`total cost $${spent.toFixed(4)}`);
if (failures.length) {
  console.log(`failed: ${failures.join("; ")}`);
  process.exit(1);
}
console.log("all passed");
process.exit(0);
