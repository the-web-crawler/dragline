// The line at the top of the page: five routes in order of preference, as in the app.
// Switching off the one in use moves the knot to the next; the thread is a spring.
(() => {
  const box = document.getElementById("line"), svg = box.querySelector("svg"), say = box.querySelector(".say");
  const buttons = [...box.querySelectorAll("button")];
  const el = (s) => svg.querySelector(s);
  const still = matchMedia("(prefers-reduced-motion: reduce)");
  const on = (b) => b.getAttribute("aria-pressed") === "true";
  const name = (b) => b.textContent.trim();
  const now = () => buttons.find(on);
  const TOP = 60;
  let x = 0, vx = 0, sag = 40, vs = 0, last = 0, running = false;

  function target() {
    const b = now();
    if (!b) return { x: svg.clientWidth / 2, sag: 96 };
    const r = b.getBoundingClientRect(), s = svg.getBoundingClientRect();
    return { x: r.left + r.width / 2 - s.left, sag: 44 };
  }
  function draw() {
    const w = svg.clientWidth, a = w < 600 ? 62 : 88, b = w - (w < 600 ? 34 : 50);
    // Two curves that meet at the knot, which hangs lowest.
    const kx = Math.min(Math.max(x, a + 12), b - 12), ky = TOP + sag;
    const d = `M${a} ${TOP} Q${(a + kx) / 2} ${ky} ${kx} ${ky} Q${(b + kx) / 2} ${ky} ${b} ${TOP}`;
    el(".thread").setAttribute("d", d); el(".slack").setAttribute("d", d);
    const at = (s, px, py, k = 1) => el(s).setAttribute("transform", `translate(${px} ${py}) scale(${k})`);
    const k = w < 600 ? .72 : 1.1;
    at(".desk", a, TOP + 24 * k, k); at(".phone", b, TOP + 6 * k, k);
    at(".a", a, TOP); at(".b", b, TOP); at(".knot", kx, ky);
  }
  function step(t) {
    const dt = Math.min((t - last) / 1000, .032); last = t;
    const g = target();
    vx += ((g.x - x) * 90 - vx * 15) * dt; x += vx * dt;
    vs += ((g.sag - sag) * 150 - vs * 7) * dt; sag += vs * dt;
    draw();
    if (Math.abs(g.x - x) + Math.abs(g.sag - sag) + Math.abs(vx) + Math.abs(vs) > .5) requestAnimationFrame(step);
    else running = false;
  }
  function settle() { const g = target(); x = g.x; sag = g.sag; vx = vs = 0; draw(); }
  function move(kick) {
    if (still.matches) return settle();
    vs += kick;
    if (!running) { running = true; last = performance.now(); requestAnimationFrame(step); }
  }
  function mark() {
    const b = now();
    buttons.forEach((o) => o.classList.toggle("on", o === b));
    box.classList.toggle("down", !b);
  }

  buttons.forEach((b) => b.addEventListener("click", () => {
    const before = now();
    b.setAttribute("aria-pressed", String(!on(b)));
    const after = now();
    mark();
    if (!after) say.textContent = "No route left. Messages wait until one comes back.";
    else if (!before) say.textContent = `Back, over ${name(after)}. Everything that was waiting has arrived.`;
    else if (after === before) say.textContent = on(b) ? `${name(b)} is ready if ${name(after)} fails.` : `${name(b)} is off. Still connected over ${name(after)}.`;
    else say.textContent = on(b) ? `${name(after)} is better, so the line moved there.` : `${name(before)} dropped. The line moved to ${name(after)}, and nothing was lost.`;
    move(after !== before ? 420 : 90);
  }));
  mark(); settle();
  new ResizeObserver(settle).observe(box);
  document.fonts?.ready.then(settle);
})();
