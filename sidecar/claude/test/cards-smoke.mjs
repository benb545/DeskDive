#!/usr/bin/env node
// Live smoke test of reply cards (protocol 4) against the real Claude Agent
// SDK and model, with DeskDive's own system prompt and tools. Nothing touches
// the desktop: every desktop call gets a canned answer.
//
//   mkdir -p "$OUT" && DESKDIVE_CARDS_SMOKE_OUT="$OUT" \
//     cargo test --lib -- --ignored init_lines_for_the_cards_smoke_test
//   DESKDIVE_CLAUDE_CWD=/some/scratch/dir node test/cards-smoke.mjs "$OUT" [agent.mjs]
//
// Run it from a copy of the sidecar that has its node_modules and the
// deskdive-screen plugin next to agent.mjs. It spends a few cents with
// claude-haiku-5-5 and prints the cost and the tokens of every model call.
//
// 1. plain, cards off: the reference for the token overhead.
// 2. plain, cards on:  the skill loads; a plain task ends without a card
//                      (just "Done." or one short sentence).
// 3. choice:           a choice question ends as a prompt: the question and
//                      lines A) B), or a card call with options.
// 4. card ask:         Claude asks through the card tool, gets the pick as
//                      the tool result, and acts on it.
import { spawn } from "node:child_process";
import { readFileSync } from "node:fs";
import { createInterface } from "node:readline";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const inputs = process.argv[2];
const agent = process.argv[3] ?? join(dirname(fileURLToPath(import.meta.url)), "..", "agent.mjs");
if (!process.env.DESKDIVE_CLAUDE_CWD || !inputs) {
  console.error("Usage: DESKDIVE_CLAUDE_CWD=<scratch dir> node test/cards-smoke.mjs <dir with init-*.json> [agent.mjs]");
  process.exit(2);
}
const init = (name) => JSON.parse(readFileSync(join(inputs, name), "utf8"));
const PLAIN = init("init-plain.json");
const CARDS = init("init-cards.json");
const SKILL = "deskdive-screen:on-screen";
const MAX_USD = 0.05;

/** One sidecar process; stderr is kept for the per-call token lines. */
function sidecar(initLine) {
  const child = spawn(process.execPath, [agent], { stdio: ["pipe", "pipe", "pipe"], env: process.env });
  const lines = [];
  const calls = [];
  const notes = [];
  const waiters = [];
  createInterface({ input: child.stdout }).on("line", (line) => {
    lines.push(JSON.parse(line));
    console.log("  <-", line.length > 200 ? line.slice(0, 200) + "…" : line);
    for (const waiter of [...waiters]) waiter();
  });
  createInterface({ input: child.stderr }).on("line", (line) => {
    const call = /call model=(\S+) in=(\d+) write=(\d+) read=(\d+) out=(\d+)/.exec(line);
    if (call) {
      const [, model, fresh, write, read, out] = call;
      calls.push({ model, fresh: +fresh, write: +write, read: +read, out: +out });
      console.log(`  .. call in=${fresh} write=${write} read=${read} out=${out}`);
    } else if (/skill|Skill/.test(line)) {
      notes.push(line);
      console.log("  ..", line.slice(0, 200));
    }
  });
  const send = (message) => {
    console.log("  ->", JSON.stringify(message).slice(0, 160));
    child.stdin.write(JSON.stringify(message) + "\n");
  };
  const next = (test, from = 0, ms = 90_000) =>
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
  send(initLine);
  return { child, lines, calls, notes, send, next };
}

const verified = (id) => ({ type: "tool_result", id, result: { status: "verified" }, is_error: false });
const failures = [];
const check = (name, condition, detail = "") => {
  console.log(`  ${condition ? "ok  " : "FAIL"} ${name}${detail ? ` (${detail})` : ""}`);
  if (!condition) failures.push(name);
};
const cost = (lines) => {
  const ends = lines.filter((m) => m.type === "turn_end");
  return Math.max(0, ...ends.map((m) => m.session_cost_usd ?? 0), ends.reduce((s, m) => s + (m.cost_usd ?? 0), 0));
};
const reply = (s, from, to) =>
  s.lines
    .slice(from, to)
    .filter((m) => m.type === "text")
    .map((m) => m.text)
    .join(" ")
    .trim();
/** What DeskDive shows for a reply, as `parse_reply` decides it. */
const prompt = (text) => /^\s*A[).:]\s*\S/m.test(text) && /^\s*B[).:]\s*\S/m.test(text);
const acknowledgment = (text) => /^(all )?done[.!]*$/i.test(text.trim());

/**
 * Answers desktop calls with "verified" and card calls with `onCard` until
 * the turn ends. Returns the index of turn_end and the card calls seen.
 */
async function finish(s, from, onCard = () => ({ id: "c1" })) {
  const cards = [];
  for (let at = from; ; ) {
    const { message, index } = await s.next((m) => m.type === "tool_call" || (m.type === "turn_end" && !m.continues), at);
    if (message.type === "turn_end") return { end: index, cards };
    if (message.name === "card") {
      cards.push(message.args);
      s.send({ type: "tool_result", id: message.id, result: onCard(message.args), is_error: false });
    } else {
      s.send(verified(message.id));
    }
    at = index + 1;
  }
}

const PLAIN_TASK = "Open Safari.";
const usage = {};

async function plainOff() {
  console.log("1. plain task, cards off (reference)");
  const s = sidecar(PLAIN);
  s.send({ type: "user", text: PLAIN_TASK });
  const { end } = await finish(s, 0);
  // "skills" lists what the SDK found; with cards off the plugin is not among them.
  check("the on-screen skill is not loaded", !(s.lines.find((m) => m.type === "ready")?.skills ?? []).includes(SKILL));
  usage.off = s.calls;
  console.log(`  reply: ${JSON.stringify(reply(s, 0, end))}`);
  s.child.stdin.end();
  return cost(s.lines);
}

async function plainOn() {
  console.log("2. plain task, cards on: no redundant card");
  const s = sidecar(CARDS);
  s.send({ type: "user", text: PLAIN_TASK });
  const { end, cards } = await finish(s, 0);
  const ready = s.lines.find((m) => m.type === "ready");
  check("the on-screen skill loaded", (ready?.skills ?? []).includes(SKILL), JSON.stringify(ready?.skills));
  const text = reply(s, 0, end);
  const words = text.split(/\s+/).filter(Boolean).length;
  check("no card call for a plain task", cards.length === 0, JSON.stringify(cards));
  check('the reply is "Done." or one short sentence', acknowledgment(text) || (words <= 20 && !prompt(text)), JSON.stringify(text));
  console.log(`  shows: ${acknowledgment(text) ? "nothing" : JSON.stringify(text)}`);
  usage.on = s.calls;
  s.child.stdin.end();
  return cost(s.lines);
}

async function choice() {
  console.log("3. a choice question ends as a prompt");
  const s = sidecar(CARDS);
  s.send({ type: "user", text: "I want to listen to music. Ask me whether to open Spotify or Apple Music." });
  const { end, cards } = await finish(s, 0, () => ({ answer: "B", option: "Apple Music" }));
  const text = reply(s, 0, end);
  const asked = prompt(text) || cards.some((c) => Array.isArray(c.options) && c.options.length >= 2);
  check("the question came with options", asked, JSON.stringify(text || cards));
  check("nothing was opened before the answer", !s.lines.some((m) => m.type === "tool_call" && m.name !== "card"));
  console.log(`  skill reads: ${s.notes.filter((n) => n.includes("builtin Skill")).length} (none needed for a reply question)`);
  s.child.stdin.end();
  return cost(s.lines);
}

async function cardAsk() {
  console.log("4. a question asked with the card tool, answered as its result");
  const s = sidecar(CARDS);
  s.send({
    type: "user",
    text: "Use an on-screen card to ask me whether to open Spotify or Apple Music, then open the one I pick.",
  });
  const { end, cards } = await finish(s, 0, (args) =>
    Array.isArray(args.options) ? { answer: "B", option: args.options[1] } : { id: "c1" },
  );
  const asked = cards.find((c) => Array.isArray(c.options));
  check("a card call with options", Boolean(asked), JSON.stringify(cards));
  const opened = s.lines.filter((m) => m.type === "tool_call" && m.name !== "card").map((m) => JSON.stringify(m.args));
  check(
    "Claude acted on the pick",
    asked && opened.some((a) => a.toLowerCase().includes(String(asked.options[1]).toLowerCase().split(" ")[0])),
    opened.join(" "),
  );
  console.log(`  reply: ${JSON.stringify(reply(s, 0, end))}; skill lines: ${s.notes.length}`);
  s.child.stdin.end();
  return cost(s.lines);
}

let spent = 0;
for (const run of [plainOff, plainOn, choice, cardAsk]) {
  if (spent > MAX_USD - 0.012) {
    console.log(`skipped ${run.name}: $${spent.toFixed(4)} spent of $${MAX_USD}`);
    continue;
  }
  try {
    const usd = await run();
    spent += usd;
    console.log(`  cost $${usd.toFixed(4)}\n`);
  } catch (error) {
    failures.push(`${run.name}: ${error.message}`);
    console.log(`  FAIL ${error.message}\n`);
  }
}

// The overhead of cards: the first model call of the same plain task.
const first = (calls) => calls?.[0];
const total = (c) => c.fresh + c.write + c.read;
if (first(usage.off) && first(usage.on)) {
  const [off, on] = [first(usage.off), first(usage.on)];
  console.log("token overhead, first call of the same task (fresh + cache write + cache read):");
  console.log(`  off: ${off.fresh} + ${off.write} + ${off.read} = ${total(off)}`);
  console.log(`  on:  ${on.fresh} + ${on.write} + ${on.read} = ${total(on)}`);
  console.log(`  cards add ${total(on) - total(off)} input tokens per call`);
  const later = (calls) => calls.slice(1).map((c) => `${c.fresh}/${c.write}/${c.read}`).join(", ");
  console.log(`  later calls fresh/write/read: off [${later(usage.off)}], on [${later(usage.on)}]`);
}
console.log(`total cost $${spent.toFixed(4)}`);
if (failures.length) {
  console.log(`failed: ${failures.join("; ")}`);
  process.exit(1);
}
console.log("all passed");
process.exit(0);
