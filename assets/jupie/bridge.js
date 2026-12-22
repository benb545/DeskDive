/* Jupie page bridge. The native overlay drives the prototype's Jupie class
   (character.js, unchanged) through jupieBridge.send(message). Nothing here
   draws: it sets the class's public fields and calls its public methods.

   Loaded after character.js. It creates the character before it touches
   Math.random, so a seeded run matches the prototype frame for frame.

   Messages, every field optional:
     mood   {s, auto, blinks, follow, hold, dim, level, rest}  what to show
            s      'idle' | 'listening' | 'thinking' | 'speaking'
            auto   the prototype's idle behaviours (blink, faces, spin, laugh)
            blinks blink now and then while auto is off
            follow eyes follow the pointer (idle only, as in the prototype)
            hold   a face held until released: a prototype face or one of FACES
            dim    opacity of the whole character, 0..1
            level  what moves the mouth and aura: 'voice', 'reply' or 'none'
            rest   nothing is going on: draw at the rest rate
     level  0..1   microphone level
     look   [x, y] pointer direction, -1..1 (the prototype's lookAt)
     lock   [x, y] | null  gaze locked toward the open menu
     reply  n      n characters of a reply were just shown: moves the mouth
     cue    name | [names]  one-shots, see cue()
     calm   bool   Reduce motion
     run    bool   false pauses the loop (overlay hidden)
     fps    {idle, rest}   frame rates when nothing moves
   The prototype's own hooks, postMessage({jupie: 'state'|'level'|'menu'|
   'blink'|'spin'|'laugh', value}), are accepted too. */
(() => {
'use strict';
const init = window.__jupieInit || {};
const root = document.getElementById('jupie');
const nativeRaf = window.requestAnimationFrame.bind(window);
const clamp = (v, a, b) => Math.min(b, Math.max(a, v));
const now = () => performance.now();
const STATES = new Set(['idle', 'listening', 'thinking', 'speaking']);

/* Faces the prototype does not have, proposed for DeskDive's extra states.
   Same units as the prototype's EXPR table: brow raise (bl, br), brow angle
   (ba, + is sterner), lid closure, gaze (gx, gy), mouth width, curve, open. */
const FACES = {
  resting: { bl: -2, br: -2, ba: -6, lid: .86, mw: -6, mc: -1.4, gy: .7 },
  unhappy: { bl: -3, br: -3, ba: 12, lid: .2, mw: -4, mc: -5, gy: .35 },
};

let jupie = null;
let mood = { s: 'idle', auto: true, blinks: false, follow: true, hold: null, dim: 1, level: 'none', rest: false };
let held = null, voice = 0, energy = 0, burst = 0, calmPinned = false;
let lastT = 0, nextBlink = 0, busyUntil = 0;

/* ── Frame governor ──────────────────────────────────────────────────
   The class asks for every frame with requestAnimationFrame. While it is
   moving (any state but idle, a voice, a blink, spin, laugh, a face easing,
   a state change settling) it gets every display frame, exactly as in the
   prototype. While it only floats and breathes it gets fps.idle, and with
   mood.rest fps.rest. Its clock caps a step at 50 ms, so 20 fps and up keep
   the same timeline. Hidden or paused, it gets none. */
const fps = { idle: 30, rest: 20, ...(init.fps || {}) };
let queue = [], armed = false, timer = 0, lastFrame = -1e9, running = init.run !== false;
window.requestAnimationFrame = cb => { queue.push(cb); arm(); return queue.length; };

function faceMoving(j) {
  for (const k in j.expr) if (Math.abs(j.expr[k] - (j.exprT[k] || 0)) > .02) return true;
  return false;
}
function wanted() {
  const j = jupie;
  if (!j) return 60;
  if (j.state !== 'idle' || j.level > 0 || j.lv > .004 || j.blinkAt >= 0 || j.blinkQueue.length
      || j.spinAt >= 0 || j.laughAt >= 0 || j.sparkBoost > .05 || now() < busyUntil || faceMoving(j)) return 60;
  return mood.rest ? fps.rest : fps.idle;
}
function arm() {
  if (armed || !running || document.hidden || !queue.length) return;
  armed = true;
  const rate = wanted();
  const wait = rate >= 60 ? 0 : lastFrame + 1000 / rate - now() - 8;
  if (wait > 0) timer = setTimeout(() => { timer = 0; nativeRaf(tick); }, wait);
  else nativeRaf(tick);
}
function kick() {
  if (timer) { clearTimeout(timer); timer = 0; armed = false; }
  arm();
}
function tick(t) {
  armed = false;
  if (!running || document.hidden) return;
  /* When this frame ran, not the frame's start time t: callbacks can run
     most of a display frame after t, and a pace counted from t would ask
     for the very next frame. */
  lastFrame = now();
  beforeFrame(t);
  const due = queue; queue = [];
  for (const cb of due) cb(t);
}
document.addEventListener('visibilitychange', () => { if (!document.hidden) kick(); });

/* ── Per frame, before the character draws ─────────────────────────── */
function beforeFrame(t) {
  const dt = Math.min(.05, Math.max(0, (t - lastT) / 1000)); lastT = t;
  const j = jupie, s = t / 1000;
  /* acknowledgement: the sparkles race round the ring and settle */
  if (burst > 0 && j.spinAt < 0) { burst = Math.max(0, burst - dt / .9); j.sparkBoost = 12 * burst * burst; }
  /* a streamed reply moves the mouth in syllable-like bursts that fade
     when the text stops arriving */
  energy *= Math.exp(-dt / .35);
  const syllable = Math.min(1, 1.5 * Math.abs(Math.sin(s * 9.1) * .5 + Math.sin(s * 5.3 + 1) * .3 + Math.sin(s * 14.7 + 2) * .2));
  j.setLevel(mood.level === 'voice' ? voice : mood.level === 'reply' ? energy * syllable : 0);
  /* a held face survives the one-shot faces played over it */
  if (held && !j.exprEnd) hold(held);
  /* blinks without the rest of the idle behaviours */
  if (mood.blinks && !j.auto && !j.calm && s > nextBlink) {
    if (nextBlink) j.blink();
    nextBlink = s + 3 + Math.random() * 3.5;
  }
}

function hold(name) {
  held = name;
  const j = jupie;
  if (FACES[name]) {
    j.exprT = { ...FACES[name] }; j.exprName = name; j.exprEnd = j.t + 1e6; j.nextExpr = j.exprEnd + 3;
  } else {
    j.express(name, 1e6);
  }
}
function release() {
  if (held) { jupie.exprT = {}; jupie.exprEnd = 0; jupie.nextExpr = jupie.t + 2.5; }
  held = null;
}
function face(name, dur) {
  const j = jupie;
  j.exprT = { ...FACES[name] }; j.exprName = name; j.exprEnd = j.t + dur; j.nextExpr = j.exprEnd + 3;
}

function applyMood(m) {
  mood = { ...mood, ...m };
  const j = jupie;
  if (STATES.has(mood.s) && mood.s !== j.state) {
    j.setState(mood.s);            /* also clears any face */
    busyUntil = now() + 1600;      /* the state's parameters ease for about a second */
    held = null;
  }
  j.auto = !!mood.auto;
  j.follow = !!mood.follow;
  if (mood.hold !== held) mood.hold ? hold(mood.hold) : release();
  const dim = clamp(+mood.dim, 0, 1);
  root.style.opacity = dim < 1 ? String(dim) : '';
}

/* One-shot reactions. ack: the wake word was recognised. unhappy: a command
   failed. menu: the menu opened (the prototype blinks then too). */
function cue(name) {
  const j = jupie;
  busyUntil = Math.max(busyUntil, now() + 1200);
  switch (name) {
    case 'blink': j.blink(); break;
    case 'double-blink': j.blink(true); break;
    case 'ack': j.blink(true); burst = 1; if (!held) j.express('curious', .9); break;
    case 'unhappy': face('unhappy', 1.5); j.blinkQueue.push(j.t + .6); break;
    case 'menu': j.blink(); break;
    case 'spin': j.spin(); break;
    case 'spin-laugh': j.spin({ laugh: true }); break;
    case 'laugh': j.laugh(); break;
  }
}

function setRunning(on) {
  running = on;
  if (!on && timer) { clearTimeout(timer); timer = 0; armed = false; }
}

function send(m) {
  if (!m || typeof m !== 'object' || !jupie) return;
  let visual = false;
  if (m.fps) Object.assign(fps, m.fps);
  if ('calm' in m) { calmPinned = true; jupie.calm = !!m.calm; visual = true; }
  if (m.mood) { applyMood(m.mood); visual = true; }
  if ('level' in m) voice = clamp(+m.level || 0, 0, 1);
  if (Array.isArray(m.look)) jupie.lookAt(+m.look[0] || 0, +m.look[1] || 0);
  if ('lock' in m) {
    jupie.gazeLock = Array.isArray(m.lock) ? { x: clamp(+m.lock[0] || 0, -1, 1), y: clamp(+m.lock[1] || 0, -1, 1) } : null;
    busyUntil = Math.max(busyUntil, now() + 900); visual = true;
  }
  if (m.reply > 0) { energy = Math.min(1, energy + .3 + Math.min(+m.reply, 60) * .01); visual = true; }
  if (m.cue) { [].concat(m.cue).forEach(cue); visual = true; }
  if ('run' in m) setRunning(!!m.run);
  if (visual || 'run' in m) kick();
}

/* The prototype's documented hooks for a native shell. */
addEventListener('message', e => {
  const d = e.data;
  if (!d || typeof d !== 'object' || !d.jupie) return;
  const v = d.value;
  switch (d.jupie) {
    case 'state': send({ mood: { s: v, level: v === 'listening' || v === 'speaking' ? 'voice' : 'none' } }); break;
    case 'level': send({ level: v }); break;
    case 'menu': send({ lock: v ? [0, 1] : null, cue: v ? 'menu' : [] }); break;
    case 'blink': send({ cue: 'blink' }); break;
    case 'spin': send({ cue: v ? 'spin-laugh' : 'spin' }); break;
    case 'laugh': send({ cue: 'laugh' }); break;
  }
});
addEventListener('contextmenu', e => e.preventDefault(), true);

jupie = new window.Jupie(root);
window.jupie = jupie;

/* Reduce motion can change while the overlay runs; native says so too. */
matchMedia('(prefers-reduced-motion: reduce)').addEventListener('change', e => { if (!calmPinned) jupie.calm = e.matches; });
/* A display with another scale factor: redraw the aura at its resolution. */
(function watchScale() {
  matchMedia(`(resolution: ${devicePixelRatio}dppx)`).addEventListener('change', () => { jupie.resize(); watchScale(); kick(); }, { once: true });
})();

window.jupieBridge = Object.freeze({ send, version: 1 });
send(init.message || {});
})();
