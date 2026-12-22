// Renders the prototype and the overlay's character page side by side in
// headless Chrome, at the same virtual times with the same seeded randomness,
// and writes the character region of each frame as PNG for compare.py.
//
//   node assets/jupie/check/render.mjs --prototype "<prototype.html>" --out <dir> [--page <page.html>]
//
// --page is the page as the overlay loads it (see README: dump it with
// `DESKDIVE_JUPIE_PAGE=<file> cargo test --lib jupie::page::tests::dump -- --ignored`);
// without it the page is assembled here from page.html, character.js and bridge.js.
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { launch, PIN } from './cdp.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const args = Object.fromEntries(process.argv.slice(2).reduce((a, v, i, all) => (v.startsWith('--') ? [...a, [v.slice(2), all[i + 1]]] : a), []));
if (!args.prototype || !args.out) { console.error('usage: render.mjs --prototype <file> --out <dir> [--page <file>] [--seed n] [--gpu swiftshader|metal]'); process.exit(2); }
const out = resolve(args.out);
const seed = +(args.seed || 20261222);
const SIZE = 65;                 // orb size in CSS px; 2.6 x 65 = 169, a whole number
const BOX = Math.round(SIZE * 2.6);
const DPR = 2;
const AT = { x: 200, y: 160 };   // where the prototype's character box sits
for (const d of ['proto', 'page', 'alpha']) mkdirSync(join(out, d), { recursive: true });

/** The page with the harness settings: every frame at 60 fps (the governor
 * would otherwise sleep on real timers), the prototype's defaults. */
export function assemble(init) {
  const nonce = 'harness';
  const tpl = readFileSync(join(here, '..', 'page.html'), 'utf8');
  return tpl.replaceAll('{{NONCE}}', nonce).replace('{{INIT}}', JSON.stringify(init))
    .replace('/*{{CHARACTER}}*/', () => readFileSync(join(here, '..', 'character.js'), 'utf8'))
    .replace('/*{{BRIDGE}}*/', () => readFileSync(join(here, '..', 'bridge.js'), 'utf8'));
}
const INIT = { fps: { idle: 60, rest: 60 }, message: { mood: { s: 'idle', auto: true, follow: true, level: 'voice' } } };
let pageUrl;
if (args.page) {
  // The dumped page carries the overlay's own init; harness settings are sent after load.
  pageUrl = pathToFileURL(resolve(args.page)).href;
} else {
  const f = join(tmpdir(), `jupie-page-${process.pid}.html`);
  writeFileSync(f, assemble(INIT));
  pageUrl = pathToFileURL(f).href;
}
const protoUrl = pathToFileURL(resolve(args.prototype)).href;

const browser = await launch({ gpu: args.gpu || 'swiftshader' });
const proto = await browser.page({ width: 900, height: 600, scale: DPR });
// The page gets the same viewport with its box at the same place, so both are
// rasterised on the same tile grid (SVG filters otherwise differ by a few levels).
const page = await browser.page({ width: 900, height: 600, scale: DPR, background: { r: 0, g: 0, b: 0, a: 1 } });
const sleep = ms => new Promise(r => setTimeout(r, ms));

async function fresh() {
  await Promise.all([proto.goto(protoUrl, PIN(seed)), page.goto(pageUrl, PIN(seed) + CSP_WATCH)]);
  await proto.eval(`(() => {
    const st = document.createElement('style');
    st.textContent = '.stage{background:#000!important}.menubar,.win,.hint,.cap,.menu,.relaunch,.showbtn,.panel{display:none!important}.app{grid-template-columns:minmax(0,1fr)!important}.jupie{transition:none!important}#jupie{left:${AT.x}px!important;top:${AT.y}px!important}';
    document.getElementById('jupie').classList.remove('gone');
    document.head.append(st);
    const size = document.getElementById('size'); size.value = ${SIZE}; size.dispatchEvent(new Event('input', { bubbles: true }));
    jupie.setLevel = () => {};   // the bench simulates a voice; the level is set below, the same on both pages
    return true; })()`);
  if (args.page) await page.eval(`jupieBridge.send(${JSON.stringify({ fps: INIT.fps, ...INIT.message })}), true`);
  await sleep(250);              // resize observers settle the canvas size
  // What the character's own ResizeObserver does once the box has its size.
  const placed = await proto.eval(`(() => { const j = document.getElementById('jupie'); j.style.left = '${AT.x}px'; j.style.top = '${AT.y}px';
    jupie.resize(); return [j.getBoundingClientRect().width, jupie.canvas.width]; })()`);
  const mine = await page.eval(`document.getElementById('jupie').style.cssText = 'inset:auto;left:${AT.x}px;top:${AT.y}px;width:${BOX}px;height:${BOX}px',
    jupie.resize(), [document.getElementById('jupie').getBoundingClientRect().width, jupie.canvas.width]`);
  if (placed[0] !== BOX || mine[0] !== BOX || placed[1] !== mine[1]) throw new Error(`box mismatch: prototype ${placed}, page ${mine}`);
}
const both = (protoJs, pageJs = protoJs) => Promise.all([proto.eval(protoJs), page.eval(pageJs)]);
const step = seconds => both(`__step(${Math.round(seconds * 60)})`);
const shots = [];
// Anything the page's Content-Security-Policy blocks is recorded and fails the run.
const CSP_WATCH = `;window.__csp = []; document.addEventListener('securitypolicyviolation', e => __csp.push(e.violatedDirective + ' ' + e.blockedURI));`;
const violations = [];
async function shot(name) {
  await proto.eval(`document.getElementById('jupie').style.left = '${AT.x}px', document.getElementById('jupie').style.top = '${AT.y}px'`);
  await Promise.all([
    proto.shot({ x: AT.x, y: AT.y, width: BOX, height: BOX }, join(out, 'proto', `${name}.png`)),
    page.shot({ x: AT.x, y: AT.y, width: BOX, height: BOX }, join(out, 'page', `${name}.png`)),
  ]);
  await page.send('Emulation.setDefaultBackgroundColorOverride', { color: { r: 0, g: 0, b: 0, a: 0 } });
  await page.shot({ x: AT.x, y: AT.y, width: BOX, height: BOX }, join(out, 'alpha', `${name}.png`));
  await page.send('Emulation.setDefaultBackgroundColorOverride', { color: { r: 0, g: 0, b: 0, a: 1 } });
  violations.push(...(await page.eval('__csp.splice(0)')));
  shots.push(name);
}

// States, as the overlay sets them (through the bridge on the page).
for (const s of ['idle', 'listening', 'thinking', 'speaking']) {
  await fresh();
  const level = s === 'listening' || s === 'speaking' ? .7 : 0;
  await both(`jupie.setState('${s}'), jupie.level = ${level}`,
    `jupieBridge.send({ mood: { s: '${s}', level: 'voice' }, level: ${level} })`);
  let t = 0;
  for (const at of [.3, 1, 2.5]) { await step(at - t); t = at; await shot(`state-${s}-${at}s`); }
}
// Faces, behaviours off so nothing else moves.
for (const f of ['curious', 'skeptic', 'smug', 'glance', 'focused', 'grin', 'sleepy']) {
  await fresh();
  await both(`jupie.auto = false`, `jupieBridge.send({ mood: { auto: false } })`);
  await step(.3);
  await both(`jupie.express('${f}')`);
  await step(.7);
  await shot(`face-${f}`);
}
// Ring spin with the laugh after it.
await fresh();
await both(`jupie.auto = false`, `jupieBridge.send({ mood: { auto: false } })`);
await step(.3);
await both(`jupie.spin({ laugh: true })`, `jupieBridge.send({ cue: 'spin-laugh' })`);
{ let t = 0; for (const at of [.1, .3, .5, .7, .9, 1.1, 1.3, 1.5, 1.8, 2.05, 2.3, 2.7]) { await step(at - t); t = at; await shot(`spin-${String(at.toFixed(2)).replace('.', '_')}`); } }
// Laugh alone.
await fresh();
await both(`jupie.auto = false`, `jupieBridge.send({ mood: { auto: false } })`);
await step(.3);
await both(`jupie.laugh()`, `jupieBridge.send({ cue: 'laugh' })`);
{ let t = 0; for (const at of [.12, .3, .5, .7, .95, 1.2]) { await step(at - t); t = at; await shot(`laugh-${String(at.toFixed(2)).replace('.', '_')}`); } }
// Eyes on the pointer, and on the open menu.
await fresh();
await both(`jupie.lookAt(.8, -.45)`, `jupieBridge.send({ look: [.8, -.45] })`);
await step(.8); await shot('look-pointer');
await both(`jupie.gazeLock = { x: -.6, y: 1 }`, `jupieBridge.send({ lock: [-.6, 1] })`);
await step(.8); await shot('look-menu-below');
await both(`jupie.gazeLock = { x: .4, y: -1 }`, `jupieBridge.send({ lock: [.4, -1] })`);
await step(.8); await shot('look-menu-above');
// Reduce motion: the prototype's calm mode.
await fresh();
await both(`jupie.calm = true`, `jupieBridge.send({ calm: true })`);
await step(1.2); await shot('calm-idle');
// Twenty seconds of idle with the behaviours on: blinks, faces, spins and laughs
// all come from the seeded randomness, so both pages must agree on every one.
await fresh();
for (let i = 1; i <= 24; i++) { await step(.75); await shot(`auto-${String(i).padStart(2, '0')}`); }

writeFileSync(join(out, 'shots.json'), JSON.stringify({ seed, size: SIZE, box: BOX, dpr: DPR, gpu: args.gpu || 'swiftshader', page: args.page || 'assembled', shots }, null, 1));
await browser.close();
console.log(`${shots.length} frames in ${out}`);
if (violations.length) { console.error('CSP violations:', [...new Set(violations)]); process.exit(1); }
console.log('no CSP violations');
