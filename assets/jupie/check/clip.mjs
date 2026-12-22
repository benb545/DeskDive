// Renders the character for each frame of the Jupie clip: the page the
// overlay loads, told what the overlay told it frame by frame, at 30 frames
// a second of pinned virtual time. See record_jupie_clip in
// src/overlay/native/character/gallery.rs.
//
//   node assets/jupie/check/clip.mjs <dir>
import { mkdirSync, readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { launch, PIN } from './cdp.mjs';

const dir = resolve(process.argv[2] || '');
if (!process.argv[2]) { console.error('usage: clip.mjs <dir>'); process.exit(2); }
const t = JSON.parse(readFileSync(join(dir, 'timeline.json'), 'utf8'));
mkdirSync(join(dir, 'orbs'), { recursive: true });
const browser = await launch({ gpu: 'swiftshader' });
try {
  const page = await browser.page({ width: t.box, height: t.box, scale: t.dpr, background: { r: 0, g: 0, b: 0, a: 0 } });
  await page.goto(pathToFileURL(join(dir, t.html)).href, PIN(20261222) +
    `;window.__csp = []; document.addEventListener('securitypolicyviolation', e => __csp.push(e.violatedDirective));`);
  await page.eval('jupieBridge.send({ fps: { idle: 60, rest: 60 } }), __step(30), true');
  for (let i = 0; i < t.frames.length; i++) {
    // The overlay's own scripts, as WKWebView would evaluate them.
    for (const s of t.frames[i]) await page.eval(`${s}; true`);
    await page.eval('__step(2), true');
    await page.shot({ x: 0, y: 0, width: t.box, height: t.box }, join(dir, 'orbs', `${String(i).padStart(4, '0')}.png`));
  }
  const csp = await page.eval('__csp');
  if (csp.length) { console.error('CSP violations: ' + csp.join(', ')); process.exitCode = 1; }
  console.log(`${t.frames.length} frames in ${join(dir, 'orbs')}${csp.length ? '' : ', no CSP violations'}`);
} finally {
  await browser.close();
}
