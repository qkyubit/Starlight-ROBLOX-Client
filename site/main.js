// Starlight website effects: a 3D star field that warps with scrolling, the tilting hero scene, tilt cards, the
// exploded layer stack, the screenshot coverflow, copy buttons. Plain JS, no libraries.
'use strict';
const root = document.documentElement;
root.classList.add('js');
const calm = matchMedia('(prefers-reduced-motion: reduce)').matches;
const fine = matchMedia('(pointer: fine)').matches;
const clamp = (v, a, b) => Math.min(b, Math.max(a, v));

// ---- star field: points in 3D flying toward the viewer; scroll speed turns them into streaks ----------------------
const canvas = document.getElementById('stars');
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
  if (!calm) requestAnimationFrame(frame);
}
resize();
addEventListener('resize', resize);
requestAnimationFrame(frame);

// ---- hero scene: straightens while scrolling, follows the pointer ------------------------------------------------
const scene = document.querySelector('.scene');
function sceneScroll() { scene.style.setProperty('--p', clamp((scrollY + innerHeight - scene.offsetTop - scene.offsetHeight * 0.5) / (innerHeight * 0.6), 0, 1).toFixed(3)); }
if (!calm) {
  addEventListener('scroll', sceneScroll, { passive: true });
  sceneScroll();
  addEventListener('pointermove', e => {
    mouseX = e.clientX / innerWidth * 2 - 1;
    mouseY = e.clientY / innerHeight * 2 - 1;
    scene.style.setProperty('--mx', mouseX.toFixed(3));
    scene.style.setProperty('--my', mouseY.toFixed(3));
  }, { passive: true });
  // The overlay panel's numbers move like a live game.
  const fps = document.querySelector('[data-fps]'), ft = document.querySelector('[data-ft]');
  setInterval(() => {
    const v = 141 + Math.round(Math.random() * 6);
    fps.textContent = v;
    ft.textContent = (1000 / v).toFixed(1) + ' ms';
  }, 500);
}

// ---- tilt cards with a glare that follows the pointer ------------------------------------------------------------
if (fine && !calm) {
  for (const card of document.querySelectorAll('.tilt')) {
    card.addEventListener('pointermove', e => {
      const r = card.getBoundingClientRect();
      const px = (e.clientX - r.left) / r.width, py = (e.clientY - r.top) / r.height;
      card.style.setProperty('--ry', ((px - 0.5) * 12).toFixed(2) + 'deg');
      card.style.setProperty('--rx', ((0.5 - py) * 12).toFixed(2) + 'deg');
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
const seen = new IntersectionObserver(entries => {
  for (const en of entries) {
    if (!en.isIntersecting) continue;
    en.target.classList.add('in');
    if (!calm) en.target.querySelectorAll('[data-count]').forEach(countUp);
    seen.unobserve(en.target);
  }
}, { threshold: 0.18 });
document.querySelectorAll('.reveal, .stack').forEach((el, i) => {
  el.style.transitionDelay = el.classList.contains('card') ? `${(i % 4) * 70}ms` : '';
  seen.observe(el);
});

// ---- screenshot coverflow ----------------------------------------------------------------------------------------
const slides = [...document.querySelectorAll('.slide')];
const tabs = [...document.querySelectorAll('.flow-tabs button')];
let current = 0, timer = 0;
function show(n) {
  current = (n + slides.length) % slides.length;
  slides.forEach((s, i) => {
    let o = i - current;
    if (o > slides.length / 2) o -= slides.length;
    if (o < -slides.length / 2) o += slides.length;
    const a = Math.abs(o);
    s.style.transform = `translateX(${o * 46}%) translateZ(${-a * 260}px) rotateY(${-o * 38}deg)`;
    s.style.opacity = a > 1 ? 0 : 1 - a * 0.35;
    s.style.filter = a ? 'brightness(.55) saturate(.8)' : 'none';
    s.style.zIndex = 10 - a;
    s.classList.toggle('on', !a);
  });
  tabs.forEach((t, i) => t.setAttribute('aria-selected', i === current));
}
function autoplay() { clearInterval(timer); if (!calm) timer = setInterval(() => show(current + 1), 4500); }
slides.forEach((s, i) => s.addEventListener('click', () => { show(i); autoplay(); }));
tabs.forEach((t, i) => t.addEventListener('click', () => { show(i); autoplay(); }));
document.querySelector('.flow').addEventListener('pointerenter', () => clearInterval(timer));
document.querySelector('.flow').addEventListener('pointerleave', autoplay);
show(0);
autoplay();

// ---- copy buttons ------------------------------------------------------------------------------------------------
for (const box of document.querySelectorAll('[data-copy]')) {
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
