// Starlight website effects: a 3D star field that warps with scrolling, the tilting hero scene, tilt cards, the
// exploded layer stack, the feature demos, the screenshot coverflow, copy buttons. Plain JS, no libraries.
'use strict';
const root = document.documentElement;
root.classList.add('js');
const calm = matchMedia('(prefers-reduced-motion: reduce)').matches;
const fine = matchMedia('(pointer: fine)').matches;
const clamp = (v, a, b) => Math.min(b, Math.max(a, v));
const $ = (s, r = document) => r.querySelector(s);
const $$ = (s, r = document) => [...r.querySelectorAll(s)];

// ---- the frame: the middle column. Stars are drawn only beside it; a grid spotlight inside it follows the pointer --
const frameEl = $('.frame'), gridEl = $('.grid'), glow = $('.grid-glow');
let frameL = 0, frameR = 0, gridL = 0, gridW = 0;
function measureFrame() {
  const r = frameEl.getBoundingClientRect();
  frameL = r.left; frameR = r.right;
  gridL = gridEl.getBoundingClientRect().left; gridW = gridEl.clientWidth;
}
measureFrame();
addEventListener('resize', measureFrame);
if (fine) {
  const G = 56, R = 280; // grid cell (style.css), spotlight radius
  let px = 0, py = 0;
  const light = () => { // the grid scrolls with the page, the pointer does not
    const gx = px - gridL - R, gy = py + scrollY - R;
    const ox = (gridW - G) / 2 - gx; // the grid is centred (background-position: 50% 0)
    glow.style.transform = `translate(${gx}px, ${gy}px)`;
    glow.style.backgroundPosition = `${ox}px ${-gy}px, ${ox}px ${-gy}px, 0 0`;
  };
  addEventListener('pointermove', e => {
    px = e.clientX; py = e.clientY;
    light();
    gridEl.classList.add('lit');
  }, { passive: true });
  addEventListener('scroll', light, { passive: true });
  addEventListener('mouseout', e => { if (!e.relatedTarget) gridEl.classList.remove('lit'); });
}

// ---- star field: points in 3D flying toward the viewer; scroll speed turns them into streaks ----------------------
const canvas = $('#stars');
const ctx = canvas.getContext('2d');
let W = 0, H = 0, dpr = 1, speed = 0.15, lastScroll = scrollY, mouseX = 0, mouseY = 0, camX = 0, camY = 0;
const stars = Array.from({ length: 700 }, () => spawn({}, false));
function spawn(s, far) {
  s.x = (Math.random() * 2 - 1) * 1.6;
  s.y = (Math.random() * 2 - 1) * 1.6;
  s.z = far ? 1 + Math.random() * 0.2 : Math.random() * 1.2 + 0.05;
  s.pz = s.z;
  s.c = Math.random() < 0.5 ? '201,184,255' : '140,196,255';
  return s;
}
function resize() {
  dpr = Math.min(devicePixelRatio || 1, 2);
  W = canvas.width = innerWidth * dpr;
  H = canvas.height = innerHeight * dpr;
}
function project(s, z) {
  const f = Math.min(W, H) * 0.5;
  return [W / 2 + (s.x - camX) / z * f, H / 2 + (s.y - camY) / z * f];
}
let last = performance.now();
function frame(now) {
  const dt = Math.min((now - last) / 16.67, 3);
  last = now;
  const moved = Math.abs(scrollY - lastScroll);
  lastScroll = scrollY;
  speed += ((0.15 + Math.min(moved * 0.06, 6)) - speed) * 0.06 * dt;
  camX += (mouseX * 0.08 - camX) * 0.04 * dt;
  camY += (mouseY * 0.08 - camY) * 0.04 * dt;
  ctx.clearRect(0, 0, W, H);
  ctx.lineCap = 'round';
  if (frameL < 1) { if (!calm) requestAnimationFrame(frame); return; } // the frame fills the screen: no sides to draw
  ctx.save();
  ctx.beginPath();
  ctx.rect(0, 0, frameL * dpr, H);
  ctx.rect(frameR * dpr, 0, W - frameR * dpr, H);
  ctx.clip();
  for (const s of stars) {
    s.pz = s.z;
    s.z -= 0.0025 * speed * dt;
    if (s.z < 0.04) { spawn(s, true); continue; }
    const [x, y] = project(s, s.z);
    if (x < -50 || x > W + 50 || y < -50 || y > H + 50) { spawn(s, true); continue; }
    const [px, py] = project(s, s.pz + 0.0025 * speed * 3);
    const near = 1 - Math.min(s.z, 1);
    ctx.strokeStyle = `rgba(${s.c},${0.15 + near * 0.85})`;
    ctx.lineWidth = (0.6 + near * 2.2) * dpr;
    ctx.beginPath();
    ctx.moveTo(px, py);
    ctx.lineTo(x + 0.01, y);
    ctx.stroke();
  }
  ctx.restore();
  if (!calm) requestAnimationFrame(frame);
}
resize();
addEventListener('resize', resize);
requestAnimationFrame(frame);

// ---- hero scene: straightens while scrolling (from where it first sits in view), follows the pointer ---------------
const scene = $('.scene');
function sceneScroll() {
  const start = Math.max(0, scene.offsetTop + scene.offsetHeight * 0.5 - innerHeight);
  scene.style.setProperty('--p', clamp((scrollY - start) / (innerHeight * 0.5), 0, 1).toFixed(3));
}
if (!calm) {
  addEventListener('scroll', sceneScroll, { passive: true });
  addEventListener('resize', sceneScroll);
  sceneScroll();
  addEventListener('pointermove', e => {
    mouseX = e.clientX / innerWidth * 2 - 1;
    mouseY = e.clientY / innerHeight * 2 - 1;
    scene.style.setProperty('--mx', mouseX.toFixed(3));
    scene.style.setProperty('--my', mouseY.toFixed(3));
  }, { passive: true });
}

// Live-looking numbers in the hero panel and the overlay demo.
function fpsTicker(fpsEl, ftEl, base, spread) {
  setInterval(() => {
    const v = base + Math.round(Math.random() * spread);
    fpsEl.textContent = v;
    ftEl.textContent = (1000 / v).toFixed(1) + ' ms';
  }, 500);
}
if (!calm) {
  fpsTicker($('[data-fps]'), $('[data-ft]'), 141, 6);
  fpsTicker($('[data-demo-fps]'), $('[data-demo-ft]'), 236, 9);
}

// ---- tilt cards with a glare that follows the pointer ------------------------------------------------------------
if (fine && !calm) {
  for (const card of $$('.tilt')) {
    const strength = card.offsetWidth > 500 ? 5 : 12; // big demo cards tilt less
    card.addEventListener('pointermove', e => {
      const r = card.getBoundingClientRect();
      const px = (e.clientX - r.left) / r.width, py = (e.clientY - r.top) / r.height;
      card.style.setProperty('--ry', ((px - 0.5) * strength).toFixed(2) + 'deg');
      card.style.setProperty('--rx', ((0.5 - py) * strength).toFixed(2) + 'deg');
      card.style.setProperty('--gx', (px * 100).toFixed(1) + '%');
      card.style.setProperty('--gy', (py * 100).toFixed(1) + '%');
    });
    card.addEventListener('pointerleave', () => {
      card.style.setProperty('--rx', '0deg');
      card.style.setProperty('--ry', '0deg');
    });
  }
}

// ---- reveal on scroll, count-up numbers, the exploding stack ------------------------------------------------------
function countUp(el) {
  const to = +el.dataset.count, t0 = performance.now();
  const step = now => {
    const k = clamp((now - t0) / 1400, 0, 1), e = 1 - Math.pow(1 - k, 3);
    el.textContent = Math.round(to * e).toLocaleString('en');
    if (k < 1) requestAnimationFrame(step);
  };
  requestAnimationFrame(step);
}
// Everything below the hero fades and rises in as it enters, staggered in reading order; sections draw their divider.
const revealSel = '.numbers > div, .section-head > *, .stack, .layers > li, .bento > *, .spec-grid > *, .flow, .flow-nav, ' +
  '.install-main > .cmd, .steps > li, .small-print, .req > *, .plan-row > *, .qa > *, .final > *, footer > *';
const seen = new IntersectionObserver(entries => {
  let n = 0;
  entries
    .filter(en => en.isIntersecting || en.boundingClientRect.bottom < 0) // above the view (reload mid-page): no wait
    .sort((a, b) => a.boundingClientRect.top - b.boundingClientRect.top || a.boundingClientRect.left - b.boundingClientRect.left)
    .forEach(en => {
      const el = en.target;
      const delay = en.isIntersecting && el.classList.contains('reveal') ? Math.min(n++, 6) * 80 : 0;
      seen.unobserve(el);
      el.style.transitionDelay = `${delay}ms`;
      el.classList.add('in');
      if (!calm) el.querySelectorAll('[data-count]').forEach(countUp);
      // once settled, drop .reveal so the element's own transitions (tilt, hover) apply again
      setTimeout(() => { el.classList.remove('reveal'); el.style.transitionDelay = ''; }, delay + 1200);
    });
}, { rootMargin: '0px 0px -8% 0px' });
if (!calm) $$(revealSel).forEach(el => el.classList.add('reveal'));
$$(`${revealSel}, main > section`).forEach(el => seen.observe(el));

// ---- demo: overlay key and corner ---------------------------------------------------------------------------------
const game = $('.game');
function press(key) { key.classList.add('hit'); setTimeout(() => key.classList.remove('hit'), 120); }
$('[data-toggle-overlay]').addEventListener('click', e => { press(e.currentTarget); game.classList.toggle('off'); });
for (const b of $$('.b-overlay .seg button')) {
  b.addEventListener('click', () => {
    game.dataset.pos = b.dataset.pos;
    game.classList.remove('off');
    $$('.b-overlay .seg button').forEach(x => x.classList.toggle('on', x === b));
  });
}

// ---- demo: render scale ------------------------------------------------------------------------------------------
const rs = $('.rs');
for (const b of $$('[data-rs]')) {
  b.addEventListener('click', () => {
    const r = +b.dataset.rs;
    rs.style.setProperty('--r', r);
    $('[data-rs-in]').textContent = `${Math.round(2560 * r)}×${Math.round(1440 * r)}`;
    $$('[data-rs]').forEach(x => x.classList.toggle('on', x === b));
  });
}

for (const b of $$('[data-up]')) {
  b.addEventListener('click', () => {
    $('[data-up-note]').textContent = b.dataset.up;
    $$('[data-up]').forEach(x => x.classList.toggle('on', x === b));
  });
}

// ---- demo: visual effects. Presets are the launcher's (launcher/src/effects.rs), drawn here with CSS filters --------
const FX = {
  'Off': {},
  'Vivid': { saturation: 12, vibrance: 40, contrast: 20 },
  'Cinematic': { saturation: -12, temperature: 12, contrast: 30, vignette: 35 },
  'Golden hour': { temperature: 45, vibrance: 20 },
  'Cold': { temperature: -45, saturation: -15, contrast: 15 },
  'Old photo': { sepia: 85, contrast: -10, brightness: -8, vignette: 45 },
  'Noir': { black_white: 100, contrast: 65, vignette: 45 },
};
const fx = $('.fx'), fxWorld = $('.fx-world'), fxSeg = $('[data-fx-presets]');
let fxName = 'Off', fxNow = {};
function drawFx() {
  const v = k => (fxNow[k] || 0) / 100;
  fxWorld.style.filter = `sepia(${v('sepia')}) grayscale(${v('black_white')}) saturate(${1 + v('saturation') + v('vibrance') * 0.6}) ` +
    `contrast(${1 + v('contrast') * 0.8}) brightness(${1 + v('brightness')})`;
  fx.style.setProperty('--tint', v('temperature') < 0 ? '#2f7dff' : '#ff9a2f');
  fx.style.setProperty('--tint-o', Math.abs(v('temperature')) * 1.6);
  fx.style.setProperty('--vig', v('vignette') * 1.6);
  $('[data-fx-name]').textContent = fxName;
  for (const b of fxSeg.children) b.classList.toggle('on', b.textContent === fxName);
  for (const s of $$('input[data-fx]')) s.value = fxNow[s.dataset.fx] || 0;
}
function setFx(name) { fxName = name; fxNow = { ...FX[name] }; drawFx(); }
for (const name of Object.keys(FX)) {
  const b = document.createElement('button');
  b.type = 'button';
  b.textContent = name;
  b.addEventListener('click', () => setFx(name));
  fxSeg.append(b);
}
for (const s of $$('input[data-fx]')) s.addEventListener('input', () => { fxNow[s.dataset.fx] = +s.value; fxName = 'Your own'; drawFx(); });
$('[data-fx-next]').addEventListener('click', e => {
  press(e.currentTarget);
  const names = Object.keys(FX);
  setFx(names[(names.indexOf(fxName) + 1) % names.length]);
});
setFx('Off');

// ---- demo: frame generation --------------------------------------------------------------------------------------
for (const b of $$('[data-fg-set]')) {
  b.addEventListener('click', () => {
    $('.b-fg').dataset.fg = b.dataset.fgSet;
    $('[data-fg-fps]').textContent = b.dataset.fgSet === 'on' ? '120 fps' : '60 fps';
    $$('[data-fg-set]').forEach(x => x.classList.toggle('on', x === b));
  });
}

// ---- demo: region toast and one-key rejoin -----------------------------------------------------------------------
const toastBox = $('.toast-demo'), toastText = $('[data-toast-text]');
let rejoinTimers = [];
function offer() {
  toastBox.dataset.state = 'offer';
  toastText.innerHTML = 'Server: Frankfurt, DE, outside GB. Press <b>F8</b> to rejoin';
}
$('[data-rejoin]').addEventListener('click', e => {
  press(e.currentTarget);
  if (toastBox.dataset.state !== 'offer') return;
  rejoinTimers.forEach(clearTimeout);
  toastBox.dataset.state = 'rejoining';
  toastText.textContent = 'Rejoining…';
  rejoinTimers = [
    setTimeout(() => { toastBox.dataset.state = 'rejoined'; toastText.textContent = 'Rejoined: London, GB'; }, 1400),
    setTimeout(offer, 5000),
  ];
});

// ---- demo: Discord presence timer and mod switches ---------------------------------------------------------------
const elapsed = $('[data-elapsed]'), t0 = Date.now() - 754000;
const tick = () => {
  const s = Math.floor((Date.now() - t0) / 1000);
  elapsed.textContent = `${String(Math.floor(s / 60)).padStart(2, '0')}:${String(s % 60).padStart(2, '0')} elapsed`;
};
tick();
setInterval(tick, 1000);
$$('.mod-list li').forEach(li => li.addEventListener('click', () => li.querySelector('.sw').classList.toggle('on')));
$$('[data-play]').forEach(b => b.addEventListener('click', () => {
  const on = b.getAttribute('aria-pressed') !== 'true';
  b.setAttribute('aria-pressed', on);
  b.textContent = on ? 'Running' : 'Play';
}));

// ---- screenshot coverflow ----------------------------------------------------------------------------------------
const slides = $$('.slide');
const dots = $('.flow-dots');
slides.forEach((s, i) => {
  const d = document.createElement('button');
  d.type = 'button';
  d.setAttribute('role', 'tab');
  d.setAttribute('aria-label', s.querySelector('figcaption').textContent);
  d.addEventListener('click', () => { show(i); autoplay(); });
  dots.append(d);
});
let current = 0, timer = 0;
function show(n) {
  current = (n + slides.length) % slides.length;
  const reach = innerWidth >= 1100 ? 2 : 1; // neighbours shown on each side
  slides.forEach((s, i) => {
    let o = i - current;
    if (o > slides.length / 2) o -= slides.length;
    if (o < -slides.length / 2) o += slides.length;
    const a = Math.abs(o);
    s.style.transform = `translateX(${o * 42}%) translateZ(${-a * 240}px) rotateY(${-Math.sign(o) * Math.min(a, 2) * 24}deg)`;
    s.style.opacity = a > reach ? 0 : 1 - a * 0.28;
    s.style.filter = a ? `brightness(${0.62 - a * 0.1}) saturate(.8)` : 'none';
    s.style.zIndex = 10 - a;
    s.style.pointerEvents = a > reach ? 'none' : '';
    s.classList.toggle('on', !a);
  });
  [...dots.children].forEach((d, i) => d.setAttribute('aria-selected', i === current));
}
function autoplay() { clearInterval(timer); if (!calm) timer = setInterval(() => show(current + 1), 4500); }
slides.forEach((s, i) => s.addEventListener('click', () => { show(i); autoplay(); }));
$$('.flow-nav .arrow').forEach(a => a.addEventListener('click', () => { show(current + +a.dataset.step); autoplay(); }));
$('.flow').addEventListener('pointerenter', () => clearInterval(timer));
$('.flow').addEventListener('pointerleave', autoplay);
addEventListener('resize', () => show(current));
show(0);
autoplay();

// ---- copy buttons ------------------------------------------------------------------------------------------------
for (const box of $$('[data-copy]')) {
  const btn = box.querySelector('.copy');
  btn.addEventListener('click', async () => {
    try {
      await navigator.clipboard.writeText(box.dataset.copy);
    } catch {
      const r = document.createRange();
      r.selectNodeContents(box.querySelector('code'));
      getSelection().removeAllRanges();
      getSelection().addRange(r);
      document.execCommand('copy');
    }
    btn.textContent = 'Copied';
    btn.classList.add('done');
    setTimeout(() => { btn.textContent = 'Copy'; btn.classList.remove('done'); }, 1600);
  });
}
