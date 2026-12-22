
/* ════════════════════════════════════════════════════════════════════
   Jupie character. Self-contained: give it an element, it draws itself.
   Aura = canvas behind, character = SVG on top, one requestAnimationFrame loop.
   ════════════════════════════════════════════════════════════════════ */
(() => {
const NS = 'http://www.w3.org/2000/svg';
const ell = (rx, ry) => `M${-rx} 0A${rx} ${ry} 0 1 0 ${rx} 0A${rx} ${ry} 0 1 0 ${-rx} 0Z`;
const lerp = (a, b, k) => a + (b - a) * k;
const clamp = (v, a, b) => Math.min(b, Math.max(a, v));
const ease = u => u < .5 ? 4 * u * u * u : 1 - Math.pow(-2 * u + 2, 3) / 2;
const rand = (a, b) => a + Math.random() * (b - a);

/* Per-state targets. Everything eases toward these, so any state can cut to any other. */
const STATES = {
  idle:      { R:.15, a:.50, c:[[255,214,160],[255,190,140],[255,238,208]], wob:.05, speed:.22, react:0,   breath:.06, ripple:0, dots:0, swirl:.04, tint:.05,
               mouth:{w:15,c:3.6,o:0,x:0}, bl:0, br:0, eye:1,    tilt:0, sparkle:.35 },
  listening: { R:.38, a:.95, c:[[ 70,170,255],[150,120,255],[150,240,235]], wob:.15, speed:.85, react:.20, breath:.05, ripple:1, dots:0, swirl:.10, tint:.55,
               mouth:{w:9, c:2.6,o:1,x:0}, bl:4, br:4, eye:1.08, tilt:3, sparkle:.9 },
  thinking:  { R:.21, a:1.0, c:[[255,128, 30],[255, 86, 40],[255,206,110]], wob:.09, speed:1.25, react:0,  breath:.10, ripple:0, dots:1, swirl:1.5, tint:.6,
               mouth:{w:7, c:.4,o:0,x:5}, bl:-1.5, br:6, eye:.96,  tilt:-5, sparkle:2.6 },
  speaking:  { R:.28, a:.85, c:[[255,196,104],[255,150,120],[255,236,190]], wob:.11, speed:.65, react:.18, breath:.04, ripple:0, dots:0, swirl:.08, tint:.3,
               mouth:{w:10,c:3,o:1,x:0}, bl:1.5, br:1.5, eye:1.02, tilt:0, sparkle:.7 },
};

/* Aura fragment shader: a corona hugging the planet's limb. Fractal noise displaces the outer edge and
   pulls it into wisps; a thin rim light sits on the body; listening adds travelling wavefronts,
   thinking adds an orbiting comet. Output is premultiplied so it sits on any backdrop. */
const FRAG = `
precision highp float;
uniform vec2 uC; uniform float uR0,uT,uFlow,uRot,uExt,uA,uAmp,uLv,uRipple,uDots; uniform vec3 uC1,uC2,uC3;
float hash(vec3 p){p=fract(p*.3183099+.1);p*=17.;return fract(p.x*p.y*p.z*(p.x+p.y+p.z));}
float noise(vec3 x){vec3 i=floor(x),f=fract(x);f=f*f*(3.-2.*f);
  return mix(mix(mix(hash(i),hash(i+vec3(1,0,0)),f.x),mix(hash(i+vec3(0,1,0)),hash(i+vec3(1,1,0)),f.x),f.y),
             mix(mix(hash(i+vec3(0,0,1)),hash(i+vec3(1,0,1)),f.x),mix(hash(i+vec3(0,1,1)),hash(i+vec3(1,1,1)),f.x),f.y),f.z);}
float fbm(vec3 p){float a=.5,s=0.;for(int i=0;i<4;i++){s+=a*noise(p);p=p*2.03+vec3(1.7,9.2,3.1);a*=.5;}return s;}
void main(){
  vec2 p=(gl_FragCoord.xy-uC)/uR0; float r=length(p);
  if(r<.8||r>2.4){gl_FragColor=vec4(0.);return;}
  vec2 dir=p/r; float cs=cos(uRot),sn=sin(uRot); vec2 q=mat2(cs,-sn,sn,cs)*dir;
  float d=max(r-1.,0.);
  float n1=fbm(vec3(q*1.5,uFlow*.6));                 /* broad lobes */
  float n2=fbm(vec3(q*3.3+4.,uFlow+r*1.4));           /* finer flicker */
  float ext=max(.03,uExt*(.55+.95*n1)+uAmp*(n2-.45));
  float x=clamp(d/ext,0.,1.);
  float halo=pow(1.-x,2.4);
  float w=fbm(vec3(q*5.+n1*2.2,r*2.4-uFlow*1.3));     /* radial wisps */
  halo*=.5+1.0*w;
  float rim=exp(-d*30.)*.6;
  float bloom=exp(-d*8.)*.10;
  float wave=uRipple*pow(.5+.5*sin(d*36.-uT*6.5),8.)*exp(-d*6.)*(.18+.6*uLv);
  float ang=atan(p.y,p.x), da=mod(ang+uT*3.,6.2831853);
  float comet=uDots*exp(-pow((r-1.2)/.03,2.))*(exp(-da*1.5)*.8+2.*exp(-da*da*70.));
  float I=(halo+rim+bloom)*uA+wave+comet;
  vec3 col=mix(uC1,uC2,smoothstep(.32,.68,n2));
  col=mix(col,uC3,clamp(rim*1.6+w*.3+comet,0.,1.));
  float al=clamp(I,0.,1.);
  al=max(0.,al+(hash(vec3(gl_FragCoord.xy,uT))-.5)/200.)*smoothstep(2.4,2.1,r);
  gl_FragColor=vec4(col*al,al);
}`;

/* Idle face expressions: offsets layered on top of the state's base face, eased in and out.
   bl/br brow raise, ba brow angle (+ = sterner), eye size, lid closure, gx/gy gaze, m* mouth tweaks. */
const EXPR = {
  curious: { bl:7,  br:7,  ba:-13, eye:.10, mw:-6, mc:-1.5, mo:3,   dur:2.0 },
  skeptic: { bl:-2, br:8,  ba:2,   lid:.12, mw:-2, mc:-2.6, mx:4,   dur:2.4 },
  smug:    { bl:3,  br:3,  ba:-4,  lid:.38, mw:1,  mc:1.6,  mx:4,   dur:2.6 },
  glance:  { bl:3,  br:3,  ba:-6,  gx:2.0, gy:-.2, mw:-3, mc:-1.5,  dur:2.0 },
  focused: { bl:-4, br:-4, ba:9,   lid:.18, mw:-5, mc:-3.2,         dur:2.4 },
  grin:    { bl:5,  br:5,  ba:-10, lid:.10, mw:1,  mc:2.4,  mo:5,   dur:2.0 },
  sleepy:  { bl:-1, br:-1, ba:-8,  lid:.58, mw:-5, mc:-2.4, gy:.5,  dur:3.0 },
};
const EXPR_KEYS = ['bl','br','ba','eye','lid','gx','gy','mw','mc','mo','mx'];

const SVG = `
<svg viewBox="0 0 520 520" aria-hidden="true">
<defs>
  <radialGradient id="jBody" cx="38%" cy="30%" r="75%">
    <stop offset="0" stop-color="#ffe8c2"/><stop offset=".45" stop-color="#f2c48c"/><stop offset=".8" stop-color="#dc9c66"/><stop offset="1" stop-color="#b87648"/>
  </radialGradient>
  <radialGradient id="jShade" cx="34%" cy="28%" r="80%">
    <stop offset=".55" stop-color="#b9643c" stop-opacity="0"/><stop offset="1" stop-color="#b9643c" stop-opacity=".38"/>
  </radialGradient>
  <radialGradient id="jLimb" cx="40%" cy="30%" r="75%">
    <stop offset="0" stop-color="#f6cc9c"/><stop offset="1" stop-color="#cf8a5a"/>
  </radialGradient>
  <linearGradient id="jRing" x1="0" x2="1">
    <stop offset="0" stop-color="#fff4e0" stop-opacity=".22"/><stop offset=".5" stop-color="#ffe9cc" stop-opacity=".5"/><stop offset="1" stop-color="#fff4e0" stop-opacity=".22"/>
  </linearGradient>
  <clipPath id="jClipBody"><circle cx="260" cy="260" r="100"/></clipPath>
  <clipPath id="jClipBack"><rect x="-260" y="-260" width="520" height="260"/></clipPath>
  <clipPath id="jClipFront"><rect x="-260" y="0" width="520" height="260"/></clipPath>
  <filter id="jSoft" x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="5"/></filter>
  <filter id="jSoft2" x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="9"/></filter>
</defs>
<g data-j="char">
  <g data-j="ringBackW"><g clip-path="url(#jClipBack)" data-j="ringBack"></g></g>
  <g data-j="body">
    <ellipse cx="225" cy="352" rx="23" ry="15" fill="url(#jLimb)"/>
    <ellipse cx="295" cy="352" rx="23" ry="15" fill="url(#jLimb)"/>
    <circle cx="260" cy="260" r="100" fill="url(#jBody)"/>
    <g clip-path="url(#jClipBody)">
      <path d="M150 188C190 172 232 196 276 184S350 172 372 180L372 200C340 194 300 208 262 202S190 196 150 208Z" fill="#fff6e2" opacity=".55"/>
      <path d="M150 214C196 204 236 226 284 214S346 206 372 212L372 232C338 228 300 242 258 236S186 230 150 240Z" fill="#c97d4e" opacity=".42"/>
      <path d="M150 300C192 292 240 312 286 302S348 294 372 300L372 318C336 314 296 328 254 322S188 316 150 326Z" fill="#fff0d6" opacity=".42"/>
      <path d="M150 328C196 320 238 340 288 330S350 322 372 328L372 352C338 346 300 360 256 354S188 346 150 356Z" fill="#b96c40" opacity=".42"/>
      <path d="M150 160C200 150 250 166 300 156S350 152 372 156L372 170C340 166 300 178 258 172S190 168 150 176Z" fill="#c97d4e" opacity=".34"/>
      <ellipse cx="312" cy="222" rx="17" ry="7" fill="#e79c70" opacity=".4" transform="rotate(-8 312 222)"/>
      <circle cx="260" cy="260" r="100" fill="url(#jShade)"/>
      <ellipse cx="222" cy="198" rx="44" ry="24" fill="#fff" opacity=".42" filter="url(#jSoft2)" transform="rotate(-28 222 198)"/>
    </g>
    <circle cx="206" cy="196" r="4" fill="#fff" opacity=".8"/>
    <g data-j="cheeks" opacity=".18" filter="url(#jSoft)">
      <ellipse cx="200" cy="274" rx="16" ry="10" fill="#e3845f"/><ellipse cx="320" cy="274" rx="16" ry="10" fill="#e3845f"/>
    </g>
    <g data-j="face">
      <g data-j="eyeL"><g data-j="open"><circle r="12.5" fill="#1d1310"/><circle cx="-4" cy="-4.5" r="3.6" fill="#fff"/></g>
        <path data-j="happy" d="M-13 4Q0 -13 13 4" fill="none" stroke="#1d1310" stroke-width="5.5" stroke-linecap="round" opacity="0"/></g>
      <g data-j="eyeR"><g data-j="open"><circle r="12.5" fill="#1d1310"/><circle cx="-4" cy="-4.5" r="3.6" fill="#fff"/></g>
        <path data-j="happy" d="M-13 4Q0 -13 13 4" fill="none" stroke="#1d1310" stroke-width="5.5" stroke-linecap="round" opacity="0"/></g>
      <path data-j="browL" d="M-12 -1.5L11 3" fill="none" stroke="#5a3320" stroke-width="5.6" stroke-linecap="round"/>
      <path data-j="browR" d="M12 -1.5L-11 3" fill="none" stroke="#5a3320" stroke-width="5.6" stroke-linecap="round"/>
      <path data-j="mouth" fill="#5a2a22" stroke="#2a1712" stroke-width="4.6" stroke-linejoin="round" stroke-linecap="round"/>
    </g>
  </g>
  <g data-j="ringFrontW"><g clip-path="url(#jClipFront)" data-j="ringFront"></g></g>
  <ellipse data-j="handL" cx="212" cy="318" rx="15" ry="18" fill="url(#jLimb)"/>
  <ellipse data-j="handR" cx="310" cy="296" rx="15" ry="18" fill="url(#jLimb)"/>
</g>
</svg>`;

const N_SPARK = 9;
function ringMarkup() {
  let s = `<path fill-rule="evenodd" d="${ell(170,60)}${ell(122,38)}" fill="url(#jRing)" stroke="#c98d62" stroke-opacity=".38" stroke-width="1.2"/>
    <ellipse data-l rx="159" ry="55" fill="none" stroke-width="2.6" stroke-opacity=".9"/>
    <ellipse data-l rx="146" ry="49" fill="none" stroke-width="1.6" stroke-opacity=".6"/>
    <ellipse data-l rx="133" ry="43" fill="none" stroke-width="1.2" stroke-opacity=".5"/>`;
  for (let i = 0; i < N_SPARK; i++) s += `<circle data-s r="2" fill="#fff"/>`;
  return s;
}

class Jupie {
  constructor(root) {
    this.root = root;
    this.canvas = document.createElement('canvas');
    root.prepend(this.canvas);
    this.canvas.insertAdjacentHTML('afterend', SVG);
    this.initAura();
    const q = n => root.querySelector(`[data-j="${n}"]`);
    this.el = { char:q('char'), body:q('body'), rbw:q('ringBackW'), rfw:q('ringFrontW'), rb:q('ringBack'), rf:q('ringFront'),
                eyeL:q('eyeL'), eyeR:q('eyeR'), mouth:q('mouth'), browL:q('browL'), browR:q('browR'), cheeks:q('cheeks'), handL:q('handL'), handR:q('handR') };
    this.el.rb.innerHTML = ringMarkup(); this.el.rf.innerHTML = ringMarkup();
    this.lines = [...root.querySelectorAll('[data-l]')];
    this.sparksB = [...this.el.rb.querySelectorAll('[data-s]')];
    this.sparksF = [...this.el.rf.querySelectorAll('[data-s]')];
    this.sparks = Array.from({length:N_SPARK}, (_, i) => ({ th: i / N_SPARK * Math.PI * 2 + rand(0, .5), rx: rand(128, 164), sp: rand(.7, 1.3), ph: rand(0, 6), r: rand(1.4, 3) }));

    this.state = 'idle'; this.auto = true; this.follow = true; this.onGiggle = null; this.onChange = null;
    this.level = 0; this.lv = 0;
    this.cur = JSON.parse(JSON.stringify(STATES.idle));
    this.gaze = {x:0, y:0, tx:0, ty:0};
    this.t = 0; this.last = performance.now();
    this.blinkAt = -1; this.blinkQueue = []; this.nextBlink = rand(1.5, 3.5);
    this.spinAt = -1; this.spinLaugh = false; this.laughAt = -1; this.nextAct = rand(5, 9);
    this.sparkBoost = 0; this.flow = 0; this.rotA = 0;
    this.expr = {}; EXPR_KEYS.forEach(k => this.expr[k] = 0); this.exprT = {}; this.exprEnd = 0; this.exprName = ''; this.nextExpr = rand(2.5, 4.5);
    this.calm = matchMedia('(prefers-reduced-motion: reduce)').matches;
    this.resize();
    new ResizeObserver(() => this.resize()).observe(root);
    requestAnimationFrame(n => this.frame(n));
  }

  /* ── public API ── */
  setState(s) {
    if (!STATES[s] || s === this.state) return;
    this.state = s; this.nextAct = this.t + rand(6, 11); this.exprT = {}; this.exprEnd = 0;
    this.onChange && this.onChange(s);
  }
  /* play a face for a moment; no name (or an unknown one) picks a random face */
  express(name, dur) {
    if (!EXPR[name]) { const pool = Object.keys(EXPR).filter(n => n !== this.exprName); name = pool[Math.floor(Math.random() * pool.length)]; }
    const e = { ...EXPR[name] }; if (name === 'glance' && Math.random() < .5) e.gx = -e.gx; if (name === 'skeptic' && Math.random() < .5) { [e.bl, e.br] = [e.br, e.bl]; e.mx = -e.mx; }
    this.exprT = e; this.exprName = name; this.exprEnd = this.t + (dur || e.dur); this.nextExpr = this.exprEnd + rand(2.5, 6);
    return name;
  }
  setLevel(v) { this.level = clamp(+v || 0, 0, 1); }
  lookAt(x, y) { this.gaze.tx = clamp(x, -1, 1); this.gaze.ty = clamp(y, -1, 1); }
  blink(double) { this.blinkAt = this.t; if (double) this.blinkQueue.push(this.t + .26); }
  spin(opts = {}) { if (this.spinAt >= 0) return; this.spinAt = this.t; this.spinLaugh = !!opts.laugh; }
  laugh() { this.laughAt = this.t; this.onGiggle && this.onGiggle(); }

  resize() {
    const w = this.root.clientWidth, dpr = Math.min(3, devicePixelRatio || 1);
    if (!w) return;
    this.canvas.width = this.canvas.height = Math.round(w * dpr);
    if (this.gl) this.gl.viewport(0, 0, this.canvas.width, this.canvas.height);
  }

  frame(now) {
    const dt = Math.min(.05, (now - this.last) / 1000); this.last = now; this.t += dt;
    const t = this.t, S = STATES[this.state], c = this.cur, k = 1 - Math.exp(-dt * 5.5);

    /* ease numeric params + colours */
    for (const p of ['R','a','wob','speed','react','breath','ripple','dots','swirl','tint','bl','br','eye','tilt','sparkle']) c[p] = lerp(c[p], S[p], k);
    for (let i = 0; i < 3; i++) for (let j = 0; j < 3; j++) c.c[i][j] = lerp(c.c[i][j], S.c[i][j], k);
    this.lv = lerp(this.lv, this.level, 1 - Math.exp(-dt * 14));
    const lv = this.lv;
    if (this.exprEnd && t > this.exprEnd) { this.exprT = {}; this.exprEnd = 0; }
    const X = this.expr, ke = 1 - Math.exp(-dt * 8);
    for (const p of EXPR_KEYS) X[p] = lerp(X[p], this.exprT[p] || 0, ke);

    /* ── autonomous behaviours ── */
    if (this.auto && !this.calm) {
      if (t > this.nextBlink) { this.blink(Math.random() < .2); this.nextBlink = t + rand(2.2, 5.5); }
      if (this.state === 'idle' && t > this.nextExpr && this.spinAt < 0 && this.laughAt < 0) this.express();
      if (this.state === 'idle' && t > this.nextAct && this.spinAt < 0 && this.laughAt < 0) {
        const r = Math.random();
        if (r < .6) this.spin({laugh:true}); else if (r < .82) this.laugh(); else this.spin();
        this.nextAct = t + rand(8, 16);
      }
    }
    if (this.blinkQueue.length && t > this.blinkQueue[0]) { this.blinkAt = this.blinkQueue.shift(); }

    /* blink 0..1 */
    let blink = 0;
    if (this.blinkAt >= 0) { const u = (t - this.blinkAt) / .17; if (u >= 1) this.blinkAt = -1; else blink = Math.sin(Math.PI * u); }

    /* ring spin: the hoop precesses like a hula hoop, two turns */
    let tilt = -16, rys = 1, lift = 0;
    if (this.spinAt >= 0) {
      const u = (t - this.spinAt) / 1.7;
      if (u >= 1) { this.spinAt = -1; this.sparkBoost = 0; if (this.spinLaugh) this.laugh(); }
      else { const p = ease(u) * Math.PI * 4, env = Math.sin(Math.PI * u);
        tilt = -16 * Math.cos(p); rys = 1 + .42 * Math.sin(p) * env; lift = Math.min(1, env * 1.6); this.sparkBoost = env * 11; }
    }

    /* laugh envelope */
    let lk = 0;
    if (this.laughAt >= 0) { const u = (t - this.laughAt) / 1.35; if (u >= 1) this.laughAt = -1; else lk = Math.min(1, Math.sin(Math.PI * u) * 1.8); }

    /* ── body motion ── */
    const calm = this.calm ? 0 : 1;
    const floatY = Math.sin(t * 1.3) * 5 * calm - Math.abs(Math.sin(t * 17)) * 9 * lk - lift * 4;
    const rot = (Math.sin(t * .9) * 1.4 * calm + c.tilt + Math.sin(t * 17) * 2 * lk);
    const sq = Math.sin(t * 34) * .035 * lk + lv * c.react * .05;
    this.el.char.setAttribute('transform', `translate(0 ${floatY.toFixed(2)}) rotate(${rot.toFixed(2)} 260 300)`);
    this.el.body.setAttribute('transform', `translate(260 362) scale(${(1 + sq * .6).toFixed(4)} ${(1 - sq).toFixed(4)}) translate(-260 -362)`);

    /* ── ring ── */
    const rty = 262 + Math.sin(t * 1.3 + .9) * 2.5 * calm;
    const rtf = `translate(260 ${rty.toFixed(2)}) rotate(${tilt.toFixed(2)}) scale(1 ${rys.toFixed(3)})`;
    this.el.rbw.setAttribute('transform', rtf); this.el.rfw.setAttribute('transform', rtf);
    const glow = c.tint * (.75 + .25 * Math.sin(t * 3) + lv * c.react);
    const col = c.c[2].map(v => Math.round(lerp(255, v, clamp(glow, 0, 1))));
    const stroke = `rgb(${col})`;
    for (const l of this.lines) l.setAttribute('stroke', stroke);
    const sv = (c.sparkle + this.sparkBoost) * dt;
    this.sparks.forEach((s, i) => {
      s.th += sv * s.sp;
      const ry = 38 + (s.rx - 122) * (22 / 48) - 3;
      const x = (Math.cos(s.th) * s.rx).toFixed(1), y = (Math.sin(s.th) * ry).toFixed(1);
      const o = (.35 + .65 * Math.abs(Math.sin(t * 2.2 + s.ph))).toFixed(2);
      for (const e of [this.sparksB[i], this.sparksF[i]]) { e.setAttribute('cx', x); e.setAttribute('cy', y); e.setAttribute('r', s.r); e.setAttribute('opacity', o); }
    });

    /* hands let go and fly up during the spin */
    this.el.handL.setAttribute('transform', `translate(${(-22 * lift).toFixed(1)} ${(-96 * lift).toFixed(1)}) rotate(${(-25 * lift).toFixed(1)} 212 318)`);
    this.el.handR.setAttribute('transform', `translate(${(20 * lift).toFixed(1)} ${(-84 * lift).toFixed(1)}) rotate(${(25 * lift).toFixed(1)} 310 296)`);

    /* ── face ── */
    const g = this.gaze;
    let gx = 0, gy = 0;
    if (this.gazeLock) { gx = this.gazeLock.x * 4.5; gy = this.gazeLock.y * 4; }
    else if (this.state === 'thinking') { gx = Math.sin(t * .8) * 5; gy = -6.5; }
    else if (this.state === 'idle' && this.follow) { gx = g.tx * 4.5; gy = g.ty * 3.5; }
    gx += X.gx * 5; gy += X.gy * 4;
    g.x = lerp(g.x, gx, 1 - Math.exp(-dt * 7)); g.y = lerp(g.y, gy, 1 - Math.exp(-dt * 7));
    const es = c.eye * (1 + X.eye) * (1 + lv * c.react * .12), ey = Math.max(.06, (1 - X.lid) * (1 - .94 * blink));
    const happy = lk > .25 ? 1 : 0;
    for (const [e, x] of [[this.el.eyeL, 222], [this.el.eyeR, 298]]) {
      e.setAttribute('transform', `translate(${(x + g.x).toFixed(2)} ${(252 + g.y).toFixed(2)})`);
      e.firstElementChild.setAttribute('transform', `scale(${es.toFixed(3)} ${(es * ey).toFixed(3)})`);
      e.firstElementChild.setAttribute('opacity', 1 - happy); e.lastElementChild.setAttribute('opacity', happy);
    }
    const bang = 1 - lk;
    this.el.browL.setAttribute('transform', `translate(${(222 + g.x * .6).toFixed(2)} ${(231 + g.y * .6 - c.bl - X.bl * bang - 5 * lk + 2 * blink + 3 * X.lid).toFixed(2)}) rotate(${(X.ba * bang).toFixed(1)}) scale(1 ${bang.toFixed(2)})`);
    this.el.browR.setAttribute('transform', `translate(${(298 + g.x * .6).toFixed(2)} ${(231 + g.y * .6 - c.br - X.br * bang - 5 * lk + 2 * blink + 3 * X.lid).toFixed(2)}) rotate(${(-X.ba * bang).toFixed(1)}) scale(1 ${bang.toFixed(2)})`);
    const m = c.mouth, M = S.mouth;
    for (const p in M) m[p] = lerp(m[p], M[p], k);
    let w = Math.max(4, m.w + X.mw), cu = m.c + X.mc, o = Math.max(0, m.o + X.mo);
    if (this.state === 'speaking') { o = 1 + lv * 15; w = 9 + lv * 3; }
    if (this.state === 'listening') o = m.o + lv * 2;
    if (lk > 0) { w = lerp(w, 15, lk); cu = lerp(cu, 6.5, lk); o = lerp(o, 9 + Math.sin(t * 17) * 3, lk); }
    this.el.mouth.setAttribute('d', `M${(-w).toFixed(1)} 0Q0 ${(2 * cu - o).toFixed(1)} ${w.toFixed(1)} 0Q0 ${(2 * cu + o * 1.6).toFixed(1)} ${(-w).toFixed(1)} 0Z`);
    this.el.mouth.setAttribute('transform', `translate(${(260 + m.x + X.mx * (1 - lk) + g.x * .5).toFixed(2)} ${(268 + g.y * .4).toFixed(2)})`);
    this.el.cheeks.setAttribute('opacity', (.18 + .3 * lk + .1 * lv * c.react).toFixed(2));

    this.drawAura(t, dt, lv, floatY);
    requestAnimationFrame(n => this.frame(n));
  }

  initAura() {
    const gl = this.canvas.getContext('webgl', { alpha:true, premultipliedAlpha:true, antialias:false });
    if (!gl) { this.ctx = this.canvas.getContext('2d'); return; }
    const sh = (type, src) => { const o = gl.createShader(type); gl.shaderSource(o, src); gl.compileShader(o); return o; };
    const pr = gl.createProgram();
    gl.attachShader(pr, sh(gl.VERTEX_SHADER, 'attribute vec2 a;void main(){gl_Position=vec4(a,0.,1.);}'));
    gl.attachShader(pr, sh(gl.FRAGMENT_SHADER, FRAG));
    gl.linkProgram(pr);
    if (!gl.getProgramParameter(pr, gl.LINK_STATUS)) { console.warn('Jupie aura shader failed', gl.getProgramInfoLog(pr)); return; }
    gl.useProgram(pr);
    gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1,-1, 3,-1, -1,3]), gl.STATIC_DRAW);
    gl.enableVertexAttribArray(0); gl.bindAttribLocation(pr, 0, 'a'); gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
    this.gl = gl; this.U = {};
    for (const n of ['uC','uR0','uT','uFlow','uRot','uExt','uA','uAmp','uLv','uRipple','uDots','uC1','uC2','uC3']) this.U[n] = gl.getUniformLocation(pr, n);
  }

  drawAura(t, dt, lv, floatY) {
    const cv = this.canvas, W = cv.width, u = W / 520, c = this.cur;
    this.flow += c.speed * dt; this.rotA += c.swirl * dt;
    const ext = c.R * (1 + c.breath * Math.sin(t * 2.1)) + c.react * lv;
    const cx = 260 * u, cyTop = (260 + floatY) * u, R0 = 100 * u;
    const gl = this.gl;
    if (gl) {
      const U = this.U;
      gl.uniform2f(U.uC, cx, W - cyTop); gl.uniform1f(U.uR0, R0); gl.uniform1f(U.uT, t % 1000);
      gl.uniform1f(U.uFlow, this.flow); gl.uniform1f(U.uRot, this.rotA); gl.uniform1f(U.uExt, ext);
      gl.uniform1f(U.uA, c.a); gl.uniform1f(U.uAmp, c.wob); gl.uniform1f(U.uLv, lv);
      gl.uniform1f(U.uRipple, c.ripple); gl.uniform1f(U.uDots, c.dots);
      c.c.forEach((k, i) => gl.uniform3f(U['uC' + (i + 1)], k[0] / 255, k[1] / 255, k[2] / 255));
      gl.clearColor(0, 0, 0, 0); gl.clear(gl.COLOR_BUFFER_BIT); gl.drawArrays(gl.TRIANGLES, 0, 3);
    } else if (this.ctx) {          /* no WebGL: plain soft halo so the states still read */
      const ctx = this.ctx, col = c.c[0].map(Math.round), r = R0 * (1 + ext * 1.6);
      ctx.clearRect(0, 0, W, W);
      const gr = ctx.createRadialGradient(cx, cyTop, R0 * .9, cx, cyTop, r);
      gr.addColorStop(0, `rgba(${col},${(c.a * .8).toFixed(3)})`); gr.addColorStop(1, `rgba(${col},0)`);
      ctx.fillStyle = gr; ctx.beginPath(); ctx.arc(cx, cyTop, r, 0, 7); ctx.fill();
    }
  }
}
window.Jupie = Jupie;
})();
