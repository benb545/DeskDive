// A minimal Chrome DevTools Protocol client over the browser websocket, for
// the headless checks in this folder. Node 22 or newer (global WebSocket).
import { spawn } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

export const CHROME = '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';

/** Start headless Chrome with a throwaway profile and no network. */
export async function launch({ gpu = 'swiftshader', extra = [] } = {}) {
  const profile = mkdtempSync(join(tmpdir(), 'jupie-chrome-'));
  const flags = [
    '--headless=new',
    '--remote-debugging-port=0',
    `--user-data-dir=${profile}`,
    '--no-first-run',
    '--no-default-browser-check',
    '--disable-background-networking',
    '--disable-component-update',
    '--disable-sync',
    '--mute-audio',
    '--hide-scrollbars',
    // No page in these checks may reach the network (the prototype links a web font).
    '--host-resolver-rules=MAP * ~NOTFOUND',
    '--allow-file-access-from-files',
    ...(gpu === 'swiftshader'
      ? ['--use-angle=swiftshader', '--enable-unsafe-swiftshader']
      : gpu === 'metal' ? ['--use-angle=metal', '--enable-gpu'] : []),
    ...extra,
    'about:blank',
  ];
  const proc = spawn(CHROME, flags, { stdio: ['ignore', 'ignore', 'pipe'] });
  const url = await new Promise((resolve, reject) => {
    let buf = '';
    const t = setTimeout(() => reject(new Error('Chrome did not start')), 20000);
    proc.stderr.on('data', d => {
      buf += d;
      const m = buf.match(/DevTools listening on (ws:\/\/\S+)/);
      if (m) { clearTimeout(t); resolve(m[1]); }
    });
    proc.on('exit', c => reject(new Error(`Chrome exited ${c}: ${buf}`)));
  });
  const ws = new WebSocket(url);
  await new Promise((r, j) => { ws.onopen = r; ws.onerror = j; });
  let id = 0;
  const waiting = new Map();
  const listeners = [];
  ws.onmessage = e => {
    const msg = JSON.parse(e.data);
    if (msg.id && waiting.has(msg.id)) {
      const { resolve, reject } = waiting.get(msg.id);
      waiting.delete(msg.id);
      msg.error ? reject(new Error(JSON.stringify(msg.error))) : resolve(msg.result);
    } else if (msg.method) {
      for (const l of listeners) l(msg);
    }
  };
  const send = (method, params = {}, sessionId) => new Promise((resolve, reject) => {
    const n = ++id;
    waiting.set(n, { resolve, reject });
    ws.send(JSON.stringify({ id: n, method, params, ...(sessionId ? { sessionId } : {}) }));
  });
  const browser = {
    proc, send, listeners,
    async page({ width, height, scale = 2, background = null }) {
      const { targetId } = await send('Target.createTarget', { url: 'about:blank' });
      const { sessionId } = await send('Target.attachToTarget', { targetId, flatten: true });
      const s = (m, p) => send(m, p, sessionId);
      await s('Page.enable');
      await s('Runtime.enable');
      await s('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: scale, mobile: false });
      if (background) await s('Emulation.setDefaultBackgroundColorOverride', { color: background });
      const page = {
        targetId, sessionId, send: s,
        async eval(expression) {
          const r = await s('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
          if (r.exceptionDetails) throw new Error(`${expression.slice(0, 80)}: ${JSON.stringify(r.exceptionDetails)}`);
          return r.result.value;
        },
        async goto(url, preload) {
          if (preload) await s('Page.addScriptToEvaluateOnNewDocument', { source: preload });
          const loaded = new Promise(r => {
            const l = m => { if (m.sessionId === sessionId && m.method === 'Page.loadEventFired') { listeners.splice(listeners.indexOf(l), 1); r(); } };
            listeners.push(l);
          });
          await s('Page.navigate', { url });
          await loaded;
        },
        async shot(clip, path) {
          const r = await s('Page.captureScreenshot', { format: 'png', clip: { ...clip, scale: 1 }, captureBeyondViewport: false, fromSurface: true });
          const { writeFileSync } = await import('node:fs');
          writeFileSync(path, Buffer.from(r.data, 'base64'));
        },
        close: () => send('Target.closeTarget', { targetId }),
      };
      return page;
    },
    async close() {
      const exited = new Promise(r => proc.exitCode !== null ? r() : proc.once('exit', r));
      try { await send('Browser.close'); } catch {}
      await Promise.race([exited, new Promise(r => setTimeout(r, 5000))]);
      proc.kill();
      rmSync(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
    },
  };
  return browser;
}

/** Pins time and randomness: a seeded Math.random, a virtual clock for
 * performance.now, and a requestAnimationFrame queue that only advances
 * when __step(frames) is called. Same seed, same calls: same frames. */
export const PIN = seed => `(() => {
  let s = ${seed >>> 0};
  Math.random = () => { s = s + 0x6D2B79F5 | 0; let t = Math.imul(s ^ s >>> 15, 1 | s);
    t = t + Math.imul(t ^ t >>> 7, 61 | t) ^ t; return ((t ^ t >>> 14) >>> 0) / 4294967296; };
  let now = 0; const queue = [];
  performance.now = () => now;
  window.requestAnimationFrame = cb => { queue.push(cb); return queue.length; };
  window.__step = (frames, ms) => { ms = ms || 1000 / 60;
    for (let i = 0; i < frames; i++) { now += ms; const due = queue.splice(0); for (const cb of due) cb(now); } return now; };
})();`;
