import { invoke } from "@tauri-apps/api/core";

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;

// ------------------------------------------------------------------ state
interface Tab {
  id: number;
  name: string;
  method: string;
  url: string;
  status: string; // status-line HTML
  lines: number;
}
const tabs: Tab[] = [];
let active = -1;
let nextId = 1;

// ------------------------------------------------------------------ virtual viewer
const LH = 18; // line height px
const CH = 256; // lines per IPC chunk
const MAXPX = 10_000_000; // spacer cap (browsers cap element height); scrollbar is scaled above this
const dec = new TextDecoder();

class Viewer {
  el = $("viewer");
  pane = $("pane");
  spacer = $("spacer");
  tab = -1;
  total = 0;
  cache = new Map<number, string[]>();
  inflight = new Set<number>();
  rowsN = 0;
  lnNodes: Text[] = [];
  txNodes: Text[] = [];
  scale = 1;
  lastSet = 0;
  fillMs: number[] = [];
  raf = 0;

  constructor() {
    this.el.addEventListener("scroll", () => this.schedule(), { passive: true });
    new ResizeObserver(() => this.layout()).observe(this.el);
  }

  setDoc(tab: number, total: number) {
    this.tab = tab;
    this.total = total;
    this.cache.clear();
    this.inflight.clear();
    this.el.scrollTop = 0;
    this.layout();
  }

  layout() {
    const h = this.el.clientHeight;
    const rows = Math.ceil(h / LH) + 1;
    if (rows !== this.rowsN) {
      this.pane.textContent = "";
      this.lnNodes = [];
      this.txNodes = [];
      const frag = document.createDocumentFragment();
      for (let i = 0; i < rows; i++) {
        const r = document.createElement("div");
        r.className = "row";
        const ln = document.createElement("span");
        ln.className = "ln";
        const tx = document.createElement("span");
        tx.className = "tx";
        const a = document.createTextNode("");
        const b = document.createTextNode("");
        ln.appendChild(a);
        tx.appendChild(b);
        r.append(ln, tx);
        frag.appendChild(r);
        this.lnNodes.push(a);
        this.txNodes.push(b);
      }
      this.pane.appendChild(frag);
      this.rowsN = rows;
    }
    const full = this.total * LH;
    const sp = Math.min(full, MAXPX) + h;
    this.scale = full > MAXPX ? full / MAXPX : 1;
    this.spacer.style.height = sp + "px";
    this.render();
  }

  firstLine(): number {
    const maxScroll = this.el.scrollHeight - this.el.clientHeight;
    if (this.total <= this.rowsN) return 0;
    const t = this.el.scrollTop;
    if (this.scale <= 1) return Math.min(Math.floor(t / LH), this.total - 1);
    const frac = maxScroll > 0 ? t / maxScroll : 0;
    return Math.min(Math.floor(frac * (this.total - this.rowsN + 1)), this.total - 1);
  }

  schedule() {
    if (this.raf) return;
    this.raf = requestAnimationFrame(() => {
      this.raf = 0;
      this.render();
    });
  }

  /** Call right after programmatically setting scrollTop. */
  jumped() {
    this.lastSet = performance.now();
    this.render();
  }

  render() {
    if (this.tab < 0) return;
    const first = this.firstLine();
    const lastLine = Math.min(first + this.rowsN, this.total);
    let missing = false;
    for (let i = 0; i < this.rowsN; i++) {
      const line = first + i;
      let t = "";
      let n = "";
      if (line < lastLine) {
        n = String(line + 1);
        const c = this.cache.get(Math.floor(line / CH));
        if (c) t = c[line % CH] ?? "";
        else missing = true;
      }
      this.lnNodes[i].data = n;
      this.txNodes[i].data = t;
    }
    const c0 = Math.floor(first / CH);
    const c1 = Math.floor((lastLine - 1) / CH);
    for (let c = c0; c <= c1 + 1; c++) if (c * CH < this.total) this.fetch(c);
    if (!missing && this.lastSet) {
      this.fillMs.push(performance.now() - this.lastSet);
      this.lastSet = 0;
    }
  }

  fetch(c: number) {
    if (this.cache.has(c) || this.inflight.has(c)) return;
    this.inflight.add(c);
    const tab = this.tab;
    invoke<ArrayBuffer>("get_lines", { tab, start: c * CH, count: CH }).then((buf) => {
      if (tab !== this.tab) return;
      this.inflight.delete(c);
      this.cache.set(c, dec.decode(buf).split("\n"));
      if (this.cache.size > 96) {
        const k = this.cache.keys().next().value as number;
        this.cache.delete(k);
      }
      this.render();
    });
  }
}
const viewer = new Viewer();

// ------------------------------------------------------------------ tabs / ui
function renderTabs() {
  const strip = $("tabs");
  let h = "";
  for (let i = 0; i < tabs.length; i++) {
    const t = tabs[i];
    h += `<div class="tab${i === active ? " active" : ""}" data-i="${i}">${esc(t.method)} ${esc(t.name)}<span class="x" data-x="${i}">×</span></div>`;
  }
  strip.innerHTML = h;
}

function esc(s: string) {
  return s.replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]!);
}

function show() {
  const t = tabs[active];
  if (!t) {
    $("status").innerHTML = "Response";
    viewer.setDoc(-1, 0);
    return;
  }
  ($("method") as HTMLSelectElement).value = t.method;
  ($("url") as HTMLInputElement).value = t.url;
  $("status").innerHTML = t.status;
  viewer.setDoc(t.id, t.lines);
  renderTabs();
}

function openTab(name: string, method: string, url: string, focus = true): number {
  const ex = tabs.findIndex((t) => t.name === name && t.url === url);
  if (ex >= 0 && focus) {
    active = ex;
    show();
    return ex;
  }
  tabs.push({ id: nextId++, name, method, url, status: "Response", lines: 0 });
  if (focus) {
    active = tabs.length - 1;
    show();
  } else renderTabs();
  return tabs.length - 1;
}

function closeTab(i: number) {
  tabs.splice(i, 1);
  if (active >= tabs.length) active = tabs.length - 1;
  else if (i < active) active--;
  show();
  renderTabs();
}

$("tabs").addEventListener("click", (e) => {
  const x = (e.target as HTMLElement).closest("[data-x]") as HTMLElement | null;
  if (x) return closeTab(+x.dataset.x!);
  const t = (e.target as HTMLElement).closest("[data-i]") as HTMLElement | null;
  if (t) {
    active = +t.dataset.i!;
    show();
  }
});

interface Node_ {
  kind: string;
  name: string;
  method: string;
  url: string;
  children: Node_[];
}
function renderTree(nodes: Node_[], depth: number): string {
  let h = "";
  for (const n of nodes) {
    const pad = `style="padding-left:${12 + depth * 14}px"`;
    if (n.kind === "folder") {
      h += `<div class="node folder" ${pad}>▸ ${esc(n.name)}</div>` + renderTree(n.children, depth + 1);
    } else {
      h += `<div class="node req" ${pad} data-name="${esc(n.name)}" data-method="${esc(n.method)}" data-url="${esc(n.url)}"><span class="m">${esc(n.method)}</span>${esc(n.name)}</div>`;
    }
  }
  return h;
}
$("tree").addEventListener("click", (e) => {
  const n = (e.target as HTMLElement).closest(".req") as HTMLElement | null;
  if (n) openTab(n.dataset.name!, n.dataset.method!, n.dataset.url!);
});

function fmtSize(n: number) {
  return n > 1048576 ? (n / 1048576).toFixed(1) + " MB" : n > 1024 ? (n / 1024).toFixed(1) + " KB" : n + " B";
}

async function send() {
  const t = tabs[active];
  if (!t) return;
  t.method = ($("method") as HTMLSelectElement).value;
  t.url = ($("url") as HTMLInputElement).value;
  $("status").innerHTML = "Sending…";
  const r = await invoke<{ status: number; status_text: string; size: number; time_ms: number; lines: number; error: string | null }>(
    "send_request",
    { tab: t.id, method: t.method, url: t.url },
  );
  t.status = r.error
    ? `<b class="err">Error</b> · ${esc(r.error)}`
    : `<b${r.status >= 400 ? ' class="err"' : ""}>${r.status} ${esc(r.status_text)}</b> · ${fmtSize(r.size)} · ${r.time_ms} ms`;
  t.lines = r.lines;
  if (tabs[active] === t) show();
}
$("send").addEventListener("click", send);
$("url").addEventListener("keydown", (e) => e.key === "Enter" && send());

const L = (m: string) => void invoke("log", { msg: m });
const raf = () => new Promise<number>((r) => requestAnimationFrame(r));
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

// ------------------------------------------------------------------ benchmark
const pct = (a: number[], p: number) => {
  const s = [...a].sort((x, y) => x - y);
  return s[Math.min(s.length - 1, Math.floor(p * s.length))] ?? 0;
};
const r2 = (n: number) => Math.round(n * 100) / 100;

async function bench(startup_ms: number) {
  const deltas: number[] = [];
  let lastTs = await raf();
  const frame = async () => {
    const ts = await raf();
    const d = ts - lastTs;
    lastTs = ts;
    return d;
  };

  L("bench start");
  // 2. 200 tabs
  for (let i = 0; i < 200; i++) openTab(`Request ${i}`, i % 3 ? "GET" : "POST", `https://api.example.com/v1/items/${i}`);
  await raf();
  await raf();
  await sleep(500);
  const mem200 = await invoke<{ main_mb: number; total_mb: number }>("bench_mem");

  L("tabs done");
  // 3. 50 MB
  active = 199;
  show();
  await invoke("bench_generate");
  await raf();
  const t0 = performance.now();
  const [lines, docBytes] = await invoke<[number, number]>("bench_load", { tab: tabs[active].id });
  tabs[active].lines = lines;
  viewer.setDoc(tabs[active].id, lines);
  // first frame showing it: wait for first chunk to be painted
  while (viewer.cache.size === 0) await sleep(0);
  viewer.render();
  await raf();
  const loadMs = performance.now() - t0;
  await sleep(300);
  const mem50 = await invoke<{ main_mb: number; total_mb: number; procs: [string, number][] }>("bench_mem");

  L("loaded " + loadMs);
  // 4. 600 frames of scrolling
  const maxScroll = () => viewer.el.scrollHeight - viewer.el.clientHeight;
  const step = (LH * 5) / viewer.scale; // ~5 lines per frame
  let seed = 12345;
  const rnd = () => ((seed = (seed * 1664525 + 1013904223) >>> 0) / 4294967296);
  const scrollFrame = (f: number) => {
    const m = maxScroll();
    if (f === 0) viewer.el.scrollTop = 0;
    else if (f === 250) viewer.el.scrollTop = m / 2;
    else if (f === 350) viewer.el.scrollTop = m;
    else if (f >= 400 && f % 5 === 0) viewer.el.scrollTop = rnd() * m;
    else if (f >= 50) viewer.el.scrollTop += f < 350 || f >= 400 ? step : -step;
    viewer.jumped();
  };
  // baseline: empty rAF cadence (display / throttling floor)
  const base: number[] = [];
  for (let i = 0; i < 60; i++) base.push(await frame());
  viewer.fillMs = [];
  await frame();
  const frames: number[] = [];
  const work: number[] = [];
  for (let f = 0; f < 600; f++) {
    const w0 = performance.now();
    scrollFrame(f);
    work.push(performance.now() - w0);
    frames.push(await frame());
  }
  const fills = [...viewer.fillMs];

  L("scrolled");
  // 5. 20 concurrent requests (x rounds) while scrolling
  let done = false;
  const reqP = invoke<number>("bench_requests", { rounds: 15 }).then((n) => {
    done = true;
    return n;
  });
  const during: number[] = [];
  let f = 0;
  await frame();
  while (!done || during.length < 60) {
    scrollFrame(400 + (f++ % 200));
    during.push(await frame());
  }
  const okReqs = await reqP;

  L("requests done");
  // 6. idle 3 s
  await sleep(300);
  await invoke("idle_begin");
  await sleep(3000);
  const [idleMain, idleTree] = await invoke<[number, number]>("idle_end");

  void deltas;
  const out = {
    framework: "tauri",
    startup_ms: r2(startup_ms),
    rss_mb_200_tabs: r2(mem200.total_mb),
    load_50mb_ms: r2(loadMs),
    rss_mb_50mb: r2(mem50.total_mb),
    frame_p50_ms: r2(pct(frames, 0.5)),
    frame_p99_ms: r2(pct(frames, 0.99)),
    frame_max_ms: r2(Math.max(...frames)),
    frame_p99_ms_during_requests: r2(pct(during, 0.99)),
    idle_cpu_pct: r2(idleTree),
    binary_mb: 0,
    // extras
    rss_main_mb_200_tabs: r2(mem200.main_mb),
    rss_main_mb_50mb: r2(mem50.main_mb),
    idle_cpu_main_pct: r2(idleMain),
    content_fill_p99_ms: r2(pct(fills, 0.99)),
    content_fill_max_ms: r2(Math.max(0, ...fills)),
    scroll_work_p99_ms: r2(pct(work, 0.99)),
    raf_baseline_p50_ms: r2(pct(base, 0.5)),
    doc_lines: lines,
    doc_mb: r2(docBytes / 1048576),
    requests_ok: okReqs,
    frames_during_requests: during.length,
    procs_50mb: mem50.procs.map(([n, m]) => `${n}:${Math.round(m)}`).join(","),
  };
  await invoke("bench_finish", { json: JSON.stringify(out) });
}

// ------------------------------------------------------------------ boot
(async () => {
  L("boot");
  const [name, tree] = await invoke<[string, Node_[]]>("load_tree");
  $("tree").innerHTML = `<div class="node folder">${esc(name)}</div>` + renderTree(tree, 1);
  show();
  await raf();
  await raf();
  L("raf ok");
  const startup = await invoke<number>("first_frame");
  if (await invoke<boolean>("is_bench")) await bench(startup);
})();
