// Measures what the character page costs in headless Chrome at the size the
// overlay shows it (box 166 CSS px at 2x), with real timers: the CPU time of
// every Chrome process over a window, and the frames the page actually drew.
// WKWebView is not Chrome; these numbers compare the page's modes with each
// other, they do not predict the overlay's absolute cost.
//
//   node assets/jupie/check/cost.mjs --page <page.html> [--gpu metal|swiftshader] [--seconds 12]
//
// <page.html>: `DESKDIVE_JUPIE_PAGE=<file> cargo test --lib jupie::page::tests::dump -- --ignored`.
import { execFileSync } from 'node:child_process';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { launch } from './cdp.mjs';

const args = Object.fromEntries(process.argv.slice(2).reduce((a, v, i, all) => (v.startsWith('--') ? [...a, [v.slice(2), all[i + 1]]] : a), []));
if (!args.page) { console.error('usage: cost.mjs --page <page.html> [--gpu metal|swiftshader] [--seconds n]'); process.exit(2); }
const seconds = +(args.seconds || 12);
const gpu = args.gpu || 'metal';
const sleep = ms => new Promise(r => setTimeout(r, ms));

/** CPU seconds of a process and each of its descendants, by Chrome process
 * type (browser, gpu-process, renderer, utility). */
function cpu(root) {
  const rows = execFileSync('ps', ['-A', '-o', 'pid=,ppid=,time=,args='], { encoding: 'utf8' }).trim().split('\n')
    .map(l => l.trim().match(/^(\d+)\s+(\d+)\s+(\S+)\s+(.*)$/)).filter(Boolean)
    .map(([, pid, ppid, time, args]) => ({ pid: +pid, ppid: +ppid, time, kind: (args.match(/--type=([\w-]+)/) || [, 'browser'])[1] }));
  const kids = new Map();
  for (const r of rows) kids.set(r.ppid, [...(kids.get(r.ppid) || []), r]);
  const parse = t => { const [a, b] = t.includes('-') ? t.split('-') : [0, t];
    const p = b.split(':').map(Number); while (p.length < 3) p.unshift(0); return +a * 86400 + p[0] * 3600 + p[1] * 60 + p[2]; };
  const by = { total: 0 };
  const walk = r => { const s = parse(r.time); by[r.kind] = (by[r.kind] || 0) + s; by.total += s; for (const k of kids.get(r.pid) || []) walk(k); };
  const self = rows.find(r => r.pid === root);
  if (self) walk(self);
  return by;
}
const rate = (a, b, dt) => Object.fromEntries(Object.keys(b).map(k => [k, +((100 * (b[k] - (a[k] || 0))) / dt).toFixed(1)]));
const show = r => `${r.total}% CPU (renderer ${r.renderer ?? 0}, gpu ${r['gpu-process'] ?? 0}, browser ${r.browser ?? 0})`;

// Counts the frames the page draws: the bridge's own requestAnimationFrame
// calls go through this wrapper.
const COUNT = `(() => { const raf = window.requestAnimationFrame.bind(window); window.__frames = 0;
  window.requestAnimationFrame = cb => raf(t => { window.__frames++; cb(t); }); })();`;

const scenarios = [
  ['idle: waiting for the wake word (governor 30 fps)', { mood: { s: 'idle', auto: true, blinks: false, follow: true, hold: null, dim: 1, level: 'none', rest: false } }],
  ['idle without the governor (every frame)', { fps: { idle: 60, rest: 60 } }, true],
  ['idle at 20 fps', { fps: { idle: 20, rest: 20 } }],
  ['idle with Reduce motion (governor 30 fps)', { fps: { idle: 30, rest: 20 } }, false, false, true],
  ['stopped: resting, dimmed (governor 20 fps)', { fps: { idle: 30, rest: 20 }, mood: { s: 'idle', auto: false, blinks: false, follow: false, hold: 'resting', dim: 0.55, level: 'none', rest: true } }],
  ['paused: sleepy, blinks only', { mood: { s: 'idle', auto: false, blinks: true, follow: false, hold: 'sleepy', dim: 1, level: 'none', rest: false } }],
  ['thinking (running a command)', { mood: { s: 'thinking', auto: false, blinks: false, follow: false, hold: null, dim: 1, level: 'none', rest: false } }],
  ['listening with a voice level at 15 Hz', { mood: { s: 'listening', auto: false, blinks: false, follow: false, hold: null, dim: 1, level: 'voice', rest: false } }, false, true],
  ['hidden (run: false)', { mood: { s: 'idle', auto: true, blinks: false, follow: true, hold: null, dim: 1, level: 'none', rest: false }, run: false }],
];

const browser = await launch({ gpu });
const results = [];
try {
  const page = await browser.page({ width: 166, height: 166, scale: 2, background: { r: 0, g: 0, b: 0, a: 0 } });
  await page.goto(pathToFileURL(resolve(args.page)).href, COUNT);
  await sleep(2000);
  // One tab only: a second one would hide this page and stop its frames.
  if (!(await page.eval('!document.hidden'))) throw new Error('the page is hidden');
  for (const [name, message, , voice, calm] of scenarios) {
    await page.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: calm ? 'reduce' : 'no-preference' }] });
    await page.eval(`jupieBridge.send(${JSON.stringify({ run: true, level: 0, ...message })}), true`);
    let level = null;
    if (voice) {
      let t = 0;
      level = setInterval(() => { t += 1 / 15; page.eval(`jupieBridge.send({ level: ${(0.35 + 0.3 * Math.sin(t * 7) * Math.sin(t * 2.3)).toFixed(3)} }), true`).catch(() => {}); }, 1000 / 15);
    }
    await sleep(2500);       // easing settles
    const [c0, f0] = [cpu(browser.proc.pid), await page.eval('__frames')];
    const t0 = Date.now();
    await sleep(seconds * 1000);
    const [c1, f1] = [cpu(browser.proc.pid), await page.eval('__frames')];
    const dt = (Date.now() - t0) / 1000;
    if (level) clearInterval(level);
    const r = rate(c0, c1, dt);
    results.push({ name, cpu: r, fps: +((f1 - f0) / dt).toFixed(1) });
    console.log(`${name}: ${show(r)}, ${((f1 - f0) / dt).toFixed(1)} frames/s`);
  }
  // Nothing on screen: the browser's own floor.
  await page.eval(`jupieBridge.send({ run: false }), true`);
  await page.goto('about:blank');
  await sleep(2500);
  const c0 = cpu(browser.proc.pid); const t0 = Date.now();
  await sleep(seconds * 1000);
  const floor = rate(c0, cpu(browser.proc.pid), (Date.now() - t0) / 1000);
  console.log(`Chrome with blank pages only: ${show(floor)}`);
  results.push({ name: 'blank pages (floor)', cpu: floor, fps: 0 });
} finally {
  await browser.close();
}
console.log(JSON.stringify({ gpu, seconds, results }, null, 1));
