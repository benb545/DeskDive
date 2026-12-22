// Renders the character of each Jupie gallery case with headless Chrome, at
// the size and pixel density the overlay shows it, from the exact page the
// overlay would load for that moment (written by the gallery test).
//
//   DESKDIVE_JUPIE_GALLERY=<dir> cargo test --lib native::character::gallery -- --ignored
//   node assets/jupie/check/orbs.mjs <dir>
//   DESKDIVE_JUPIE_GALLERY=<dir> cargo test --lib native::character::gallery -- --ignored
//
// Time and randomness are pinned (cdp.mjs PIN), so every run gives the same
// pixels. Each case: load, settle for `settle` seconds, send `after`
// messages to the bridge, run `hold` seconds more, take the box.
import { mkdirSync, readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { launch, PIN } from './cdp.mjs';

const dir = resolve(process.argv[2] || '');
if (!process.argv[2]) { console.error('usage: orbs.mjs <gallery dir>'); process.exit(2); }
const cases = JSON.parse(readFileSync(join(dir, 'orbs.json'), 'utf8'));
mkdirSync(join(dir, 'orbs'), { recursive: true });
const browser = await launch({ gpu: 'swiftshader' });
const violations = [];
try {
  for (const c of cases) {
    const page = await browser.page({ width: c.box, height: c.box, scale: c.dpr, background: { r: 0, g: 0, b: 0, a: 0 } });
    await page.goto(pathToFileURL(join(dir, c.html)).href, PIN(20261222) +
      `;window.__csp = []; document.addEventListener('securitypolicyviolation', e => __csp.push(e.violatedDirective));`);
    // Every frame at 60 fps: the governor would otherwise wait on real timers.
    await page.eval(`jupieBridge.send({ fps: { idle: 60, rest: 60 } }), __step(${Math.round(c.settle * 60)}), true`);
    for (const m of c.after) await page.eval(`jupieBridge.send(${JSON.stringify(m)}), __step(1), true`);
    await page.eval(`__step(${Math.round(c.hold * 60)}), true`);
    const csp = await page.eval('__csp');
    if (csp.length) violations.push(`${c.name}: ${csp.join(', ')}`);
    await page.shot({ x: 0, y: 0, width: c.box, height: c.box }, join(dir, 'orbs', `${c.name}.png`));
    await page.close();
    console.log(c.name);
  }
} finally {
  await browser.close();
}
if (violations.length) { console.error('CSP violations:\n' + violations.join('\n')); process.exit(1); }
console.log(`${cases.length} characters in ${join(dir, 'orbs')}, no CSP violations`);
