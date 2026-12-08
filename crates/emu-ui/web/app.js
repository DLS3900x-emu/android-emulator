/* emu UI — BlueStacks-style shell + game-controls editor */
"use strict";

const $ = (id) => document.getElementById(id);
const frameCv = $("frame"), ovCv = $("overlay");
const fctx = frameCv.getContext("2d"), octx = ovCv.getContext("2d");

let W = 640, H = 360, frameVersion = 0;
let scheme = { name: "Default", controls: [], mouse_sensitivity: 1, opacity: 0.8, tap_passthrough: true };
let selected = -1;
let capturing = false;
let editMode = true;
let drag = null; // {idx, dx, dy}
let ripples = []; // {x, y, t, down}
let keysDown = new Set();
let macroRecording = false, macroEvents = [];

/* ---------------- API helpers ---------------- */
async function api(path, opts) {
  const r = await fetch(path, opts);
  return r.json().catch(() => ({}));
}
function post(path, obj) {
  return api(path, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(obj),
  });
}

/* ---------------- frame polling ---------------- */
async function pollFrame() {
  try {
    const r = await fetch(`/api/frame?v=${frameVersion}`, { cache: "no-store" });
    const ct = r.headers.get("Content-Type") || "";
    if (ct.includes("octet-stream")) {
      const buf = await r.arrayBuffer();
      const hv = r.headers.get("X-Frame") || "640 360 1";
      const [w, h, v] = hv.split(" ").map(Number);
      if (w !== W || h !== H) {
        W = w; H = h;
        frameCv.width = W; frameCv.height = H;
        ovCv.width = W; ovCv.height = H;
        $("screen-res").textContent = `${W}×${H} · XRGB8888`;
      }
      frameVersion = v;
      const img = new ImageData(new Uint8ClampedArray(buf), W, H);
      // server stores B,G,R,X — canvas wants R,G,B,A
      const d = img.data;
      for (let i = 0; i < d.length; i += 4) { const b = d[i]; d[i] = d[i + 2]; d[i + 2] = b; d[i + 3] = 255; }
      fctx.putImageData(img, 0, 0);
    }
  } catch (e) { /* server restarting */ }
}

/* ---------------- overlay: widgets + touch indicators ---------------- */
function drawOverlay() {
  octx.clearRect(0, 0, W, H);
  const alpha = scheme.opacity ?? 0.8;

  scheme.controls.forEach((c, i) => {
    const sel = i === selected;
    octx.globalAlpha = alpha;
    octx.lineWidth = sel ? 3 : 2;
    octx.strokeStyle = sel ? "#58c1ff" : "#2f81f7";
    octx.fillStyle = sel ? "rgba(88,193,255,.22)" : "rgba(47,129,247,.16)";
    const keyLabel = (c.key || c.keys?.[0] || "?").replace("Mouse", "M-").replace("Arrow", "");

    if (c.type === "dpad") {
      const r = (c.radius || 0.08) * W;
      const x = c.x * W, y = c.y * H;
      octx.beginPath(); octx.arc(x, y, r, 0, Math.PI * 2); octx.fill(); octx.stroke();
      octx.beginPath(); octx.moveTo(x - r, y); octx.lineTo(x + r, y);
      octx.moveTo(x, y - r); octx.lineTo(x, y + r); octx.stroke();
      label(x, y - r - 8, (c.keys || []).join(" "), sel);
    } else if (c.type === "swipe") {
      const x1 = c.x1 * W, y1 = c.y1 * H, x2 = c.x2 * W, y2 = c.y2 * H;
      octx.beginPath(); octx.moveTo(x1, y1); octx.lineTo(x2, y2); octx.stroke();
      dot(x1, y1, 9, octx.fillStyle); dot(x2, y2, 9, octx.fillStyle);
      label((x1 + x2) / 2, (y1 + y2) / 2 - 12, keyLabel, sel);
    } else if (c.type === "zoom") {
      const x = c.x * W, y = c.y * H, d = (c.distance || 0.1) * W;
      octx.beginPath(); octx.arc(x, y, d, 0, Math.PI * 2); octx.stroke();
      dot(x - d, y, 8, octx.fillStyle); dot(x + d, y, 8, octx.fillStyle);
      label(x, y - d - 8, `${c.key_in}/${c.key_out}`, sel);
    } else {
      // tap / repeated-tap / pan-aim / skill-pad
      const x = c.x * W, y = c.y * H;
      const r = c.type === "skill-pad" ? 34 : 24;
      octx.beginPath(); octx.arc(x, y, r, 0, Math.PI * 2); octx.fill(); octx.stroke();
      if (c.type === "pan-aim") {
        octx.beginPath();
        octx.moveTo(x - 14, y); octx.lineTo(x + 14, y);
        octx.moveTo(x, y - 14); octx.lineTo(x, y + 14); octx.stroke();
      }
      if (c.type === "repeated-tap") {
        octx.beginPath();
        for (let a = 0; a < 3; a++) {
          octx.moveTo(x + 8, y - 4 + a * 5);
          octx.lineTo(x + 18, y - 4 + a * 5);
        }
        octx.stroke();
      }
      const name = c.type === "skill-pad" ? `${keyLabel} ▸ aim` : keyLabel;
      label(x, y - r - 8, name, sel);
    }
    octx.globalAlpha = 1;
  });

  // touch ripples
  const now = performance.now();
  ripples = ripples.filter((rp) => now - rp.t < 650);
  for (const rp of ripples) {
    const k = (now - rp.t) / 650;
    octx.beginPath();
    octx.arc(rp.x * W, rp.y * H, 10 + k * 42, 0, Math.PI * 2);
    octx.strokeStyle = `rgba(120,220,255,${(1 - k) * (rp.down ? 0.9 : 0.5)})`;
    octx.lineWidth = 2.5;
    octx.stroke();
    if (rp.down) { dot(rp.x * W, rp.y * H, 7, "rgba(120,220,255,.85)"); }
  }

  if (capturing) {
    octx.fillStyle = "rgba(12,22,44,.55)";
    octx.fillRect(0, 0, W, 34);
    octx.fillStyle = "#58c1ff";
    octx.font = "bold 15px Segoe UI, sans-serif";
    octx.fillText("Press any key to bind it to the selected control…", 14, 22);
  }
  requestAnimationFrame(drawOverlay);
}
function dot(x, y, r, color) {
  octx.beginPath(); octx.arc(x, y, r, 0, Math.PI * 2);
  octx.fillStyle = color; octx.fill();
}
function label(x, y, text, sel) {
  octx.font = "bold 12px Segoe UI, sans-serif";
  octx.textAlign = "center";
  octx.fillStyle = sel ? "#bfe8ff" : "#d7e3f4";
  octx.strokeStyle = "rgba(5,10,20,.85)";
  octx.lineWidth = 3;
  octx.strokeText(text, x, y);
  octx.fillText(text, x, y);
  octx.textAlign = "left";
}

/* ---------------- input plumbing ---------------- */
async function send(events) {
  if (macroRecording) macroEvents.push(...events);
  const res = await post("/api/input", { events });
  for (const t of res.touches || []) {
    if (t.t !== "up") ripples.push({ x: t.x, y: t.y, t: performance.now(), down: t.t === "down" });
    logLine(`${t.t} #${t.id} (${(t.x ?? 0).toFixed(2)}, ${(t.y ?? 0).toFixed(2)})`);
  }
}
function logLine(s) {
  const el = $("event-log");
  el.textContent = `${new Date().toLocaleTimeString()}  ${s}\n` + el.textContent.slice(0, 2000);
}

function normX(e) { const r = ovCv.getBoundingClientRect(); return Math.min(1, Math.max(0, (e.clientX - r.left) / r.width)); }
function normY(e) { const r = ovCv.getBoundingClientRect(); return Math.min(1, Math.max(0, (e.clientY - r.top) / r.height)); }

ovCv.addEventListener("pointermove", (e) => {
  const x = normX(e), y = normY(e);
  if (drag) {
    const c = scheme.controls[drag.idx];
    if (c.type === "swipe") { c.x2 = x; c.y2 = y; } else { c.x = x; c.y = y; }
    refreshEditor();
    return;
  }
  send([{ type: "pointer", x, y }]);
  if (e.buttons & 2 && keymapHas("MouseRight")) {
    send([{ type: "look", dx: e.movementX, dy: e.movementY }]);
  }
});

ovCv.addEventListener("pointerdown", (e) => {
  ovCv.setPointerCapture(e.pointerId);
  const x = normX(e), y = normY(e);
  if (editMode) {
    // hit-test widgets (topmost first)
    for (let i = scheme.controls.length - 1; i >= 0; i--) {
      const c = scheme.controls[i];
      const cx = (c.x ?? c.x1 ?? 0.5), cy = (c.y ?? c.y1 ?? 0.5);
      const hitR = c.type === "dpad" ? (c.radius || 0.08) + 0.03 : 0.055;
      const dd = Math.hypot(x - cx, y - cy);
      if (dd < hitR) {
        selected = i;
        drag = { idx: i, dx: 0, dy: 0 };
        refreshEditor();
        return;
      }
    }
    selected = -1;
    refreshEditor();
    return;
  }
  const btn = ["MouseLeft", "MouseMiddle", "MouseRight"][e.button] || "MouseLeft";
  send([{ type: "key", key: btn, down: true }]);
});
ovCv.addEventListener("pointerup", (e) => {
  if (drag) { drag = null; saveLocal(); return; }
  const btn = ["MouseLeft", "MouseMiddle", "MouseRight"][e.button] || "MouseLeft";
  send([{ type: "key", key: btn, down: false }]);
});
ovCv.addEventListener("contextmenu", (e) => e.preventDefault());
ovCv.addEventListener("wheel", (e) => {
  e.preventDefault();
  send([{ type: "scroll", dy: e.deltaY > 0 ? -1 : 1 }]);
}, { passive: false });

function keyName(e) {
  if (e.key === " ") return "Space";
  if (e.key.length === 1) return e.key.toUpperCase();
  return e.key; // Shift, Control, Alt, ArrowUp, F1...
}

window.addEventListener("keydown", (e) => {
  if (capturing && selected >= 0) {
    e.preventDefault();
    const c = scheme.controls[selected];
    const name = keyName(e);
    if (c.type === "dpad") {
      // bind to the first free direction slot, cycling
      const slot = ["up", "down", "left", "right"];
      const i = slot.indexOf(c._nextSlot || "up");
      c.keys[i] = name;
      c._nextSlot = slot[(i + 1) % 4];
      logLine(`bound ${name} → d-pad ${slot[i]}`);
    } else if (c.type === "zoom") {
      if (c._nextZoom === "in") { c.key_in = name; c._nextZoom = "out"; }
      else { c.key_out = name; c._nextZoom = "in"; }
    } else {
      c.key = name;
    }
    capturing = false;
    refreshEditor();
    saveLocal();
    return;
  }
  if (e.repeat) return;
  if (["Space", "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Tab"].includes(e.key)) e.preventDefault();
  const name = keyName(e);
  if (!keysDown.has(name)) {
    keysDown.add(name);
    send([{ type: "key", key: name, down: true }]);
  }
});
window.addEventListener("keyup", (e) => {
  const name = keyName(e);
  keysDown.delete(name);
  send([{ type: "key", key: name, down: false }]);
});
window.addEventListener("blur", () => {
  for (const k of keysDown) send([{ type: "key", key: k, down: false }]);
  keysDown.clear();
});

function keymapHas(k) {
  return scheme.controls.some((c) => c.key === k || (c.keys || []).includes(k));
}

/* ---------------- panel / editor ---------------- */
function refreshEditor() {
  // panel selection state
  const has = selected >= 0;
  $("sel-empty").style.display = has ? "none" : "";
  $("sel-body").style.display = has ? "" : "none";
  if (has) {
    const c = scheme.controls[selected];
    $("sel-type").textContent = c.type;
    if (c.type === "dpad") {
      $("sel-bind").textContent = (c.keys || []).join(" / ");
      $("sel-x").value = c.x; $("sel-y").value = c.y;
      $("sel-param-name").textContent = "Radius";
      $("sel-param").value = c.radius ?? 0.08;
    } else if (c.type === "swipe") {
      $("sel-bind").textContent = c.key ?? "…";
      $("sel-x").value = c.x1; $("sel-y").value = c.y1;
      $("sel-param-row").style.display = "none";
    } else if (c.type === "zoom") {
      $("sel-bind").textContent = `${c.key_in} / ${c.key_out}`;
      $("sel-x").value = c.x; $("sel-y").value = c.y;
      $("sel-param-name").textContent = "Distance";
      $("sel-param").value = c.distance ?? 0.1;
    } else {
      $("sel-bind").textContent = c.key ?? "…";
      $("sel-x").value = c.x; $("sel-y").value = c.y;
      const named = { "repeated-tap": ["Rate (Hz)", c.rate_hz ?? 8, 20], "pan-aim": ["Sensitivity", c.sensitivity ?? 1, 3], "skill-pad": ["Sensitivity", c.sensitivity ?? 1, 3] }[c.type];
      if (named) {
        $("sel-param-row").style.display = "";
        $("sel-param-name").textContent = named[0];
        $("sel-param").value = named[1];
        $("sel-param").max = named[2];
      } else {
        $("sel-param-row").style.display = "none";
      }
    }
    $("sel-param-row").style.display = (c.type === "swipe" || c.type === "tap") ? "none" : "";
    $("sel-bind").classList.toggle("capturing", capturing);
    $("sel-bind").textContent = capturing ? "press a key…" : ($("sel-bind").textContent || "…");
  }
  $("set-sens").value = scheme.mouse_sensitivity ?? 1;
  $("set-opacity").value = scheme.opacity ?? 0.8;
  $("set-passthrough").checked = !!scheme.tap_passthrough;
}

function defaultControl(type, x, y) {
  const base = { type, x, y };
  switch (type) {
    case "tap": return { ...base, key: "1" };
    case "repeated-tap": return { ...base, key: "2", rate_hz: 8 };
    case "dpad": return { ...base, keys: ["W", "S", "A", "D"], radius: 0.08, _nextSlot: "up" };
    case "pan-aim": return { ...base, key: "MouseRight", sensitivity: 1 };
    case "swipe": return { type, x1: x - 0.1, y1: y, x2: x + 0.1, y2: y, key: "3" };
    case "zoom": return { ...base, key_in: "WheelUp", key_out: "WheelDown", distance: 0.1, _nextZoom: "in" };
    case "skill-pad": return { ...base, key: "Q", sensitivity: 1 };
  }
  return base;
}

document.querySelectorAll("[data-add]").forEach((b) => {
  b.addEventListener("click", () => {
    const c = defaultControl(b.dataset.add, 0.5, 0.5);
    scheme.controls.push(c);
    selected = scheme.controls.length - 1;
    capturing = true;
    refreshEditor();
  });
});

$("sel-bind").addEventListener("click", () => {
  capturing = !capturing;
  refreshEditor();
});
$("sel-x").addEventListener("input", (e) => {
  const c = scheme.controls[selected];
  if (!c) return;
  const v = parseFloat(e.target.value);
  if (c.type === "swipe") { c.x1 = v; } else { c.x = v; }
});
$("sel-y").addEventListener("input", (e) => {
  const c = scheme.controls[selected];
  if (!c) return;
  const v = parseFloat(e.target.value);
  if (c.type === "swipe") { c.y1 = v; } else { c.y = v; }
});
$("sel-param").addEventListener("input", (e) => {
  const c = scheme.controls[selected];
  if (!c) return;
  const v = parseFloat(e.target.value);
  if (c.type === "dpad") c.radius = v;
  else if (c.type === "zoom") c.distance = v;
  else if (c.type === "repeated-tap") c.rate_hz = v;
  else c.sensitivity = v;
});
$("sel-delete").addEventListener("click", () => {
  if (selected >= 0) {
    scheme.controls.splice(selected, 1);
    selected = -1;
    capturing = false;
    refreshEditor();
    saveLocal();
  }
});

$("set-sens").addEventListener("input", (e) => { scheme.mouse_sensitivity = parseFloat(e.target.value); saveLocal(); });
$("set-opacity").addEventListener("input", (e) => { scheme.opacity = parseFloat(e.target.value); saveLocal(); });
$("set-passthrough").addEventListener("change", (e) => { scheme.tap_passthrough = e.target.checked; saveLocal(); });

/* ---------------- schemes: presets, save/load ---------------- */
function fillPresets(list) {
  const sel = $("scheme-select");
  sel.innerHTML = "";
  list.forEach((s, i) => {
    const o = document.createElement("option");
    o.value = i; o.textContent = s.name;
    sel.appendChild(o);
  });
  const o = document.createElement("option");
  o.value = "current"; o.textContent = "★ Current (custom)";
  sel.appendChild(o);
}
let presetsCache = [];

async function loadScheme() {
  scheme = await api("/api/scheme");
  selected = -1;
  refreshEditor();
}
function saveLocal() {
  post("/api/scheme", scheme).then((r) => { if (r.error) logLine("scheme error: " + r.error); });
  try { localStorage.setItem("emu.scheme", JSON.stringify(scheme)); } catch (e) {}
}
$("scheme-apply").addEventListener("click", async () => {
  const v = $("scheme-select").value;
  if (v === "current") return;
  const p = presetsCache[parseInt(v)];
  if (p) {
    scheme = JSON.parse(JSON.stringify(p));
    selected = -1;
    refreshEditor();
    saveLocal();
    logLine(`applied preset: ${p.name}`);
  }
});
$("scheme-save").addEventListener("click", () => { saveLocal(); logLine("scheme saved"); });
$("scheme-export").addEventListener("click", () => {
  const blob = new Blob([JSON.stringify(scheme, null, 2)], { type: "application/json" });
  const a = document.createElement("a");
  a.href = URL.createObjectURL(blob);
  a.download = `${scheme.name.replace(/\s+/g, "-").toLowerCase()}.controls.json`;
  a.click();
});
$("scheme-import").addEventListener("click", () => {
  const inp = document.createElement("input");
  inp.type = "file"; inp.accept = ".json";
  inp.onchange = async () => {
    const text = await inp.files[0].text();
    const r = await fetch("/api/scheme", { method: "POST", body: text });
    const j = await r.json();
    if (j.ok) { await loadScheme(); logLine("scheme imported: " + j.name); }
    else logLine("import error: " + j.error);
  };
  inp.click();
});

/* ---------------- rail buttons & popups ---------------- */
function popup(id) {
  const el = $(id);
  const open = el.style.display !== "none";
  document.querySelectorAll(".popup").forEach((p) => (p.style.display = "none"));
  el.style.display = open ? "none" : "";
}
$("rb-controls").addEventListener("click", () => {
  $("panel").style.display = $("panel").style.display === "none" ? "" : "none";
});
$("panel-close").addEventListener("click", () => ($("panel").style.display = "none"));
$("rb-volume").addEventListener("click", () => popup("pop-volume"));
$("rb-macro").addEventListener("click", () => popup("pop-macro"));
$("rb-settings").addEventListener("click", () => popup("pop-settings"));
$("rb-multi").addEventListener("click", () => popup("pop-multi"));

$("rb-shot").addEventListener("click", () => {
  frameCv.toBlob((b) => {
    const a = document.createElement("a");
    a.href = URL.createObjectURL(b);
    a.download = `emu-screenshot-${Date.now()}.png`;
    a.click();
    logLine("screenshot saved");
  });
});
$("rb-rotate").addEventListener("click", async () => {
  await post("/api/rotate", {});
  await pollFrame();
  logLine("display rotated");
});
$("btn-full").addEventListener("click", () => {
  if (document.fullscreenElement) document.exitFullscreen();
  else document.documentElement.requestFullscreen();
});
$("btn-min").addEventListener("click", () => logLine("window controls are decorative in the web shell"));
$("btn-focus").addEventListener("click", () => ovCv.focus());

$("volume-slider").addEventListener("input", (e) => {
  $("volume-val").textContent = e.target.value + "%";
  post("/api/settings", { volume: parseInt(e.target.value) });
});
$("macro-rec").addEventListener("click", () => {
  macroRecording = !macroRecording;
  $("macro-status").textContent = macroRecording ? "Recording…" : `Recorded ${macroEvents.length} events`;
  $("macro-rec").textContent = macroRecording ? "⏹ Stop" : "⏺ Record";
});
$("macro-play").addEventListener("click", () => {
  $("macro-status").textContent = `Replaying ${macroEvents.length} events…`;
  const evs = [...macroEvents];
  let i = 0;
  const t = setInterval(() => {
    if (i >= evs.length) { clearInterval(t); $("macro-status").textContent = "Replay done"; return; }
    send([evs[i++]]);
  }, 30);
});
$("macro-save").addEventListener("click", () => {
  const blob = new Blob([JSON.stringify(macroEvents)], { type: "application/json" });
  const a = document.createElement("a");
  a.href = URL.createObjectURL(blob);
  a.download = "emu-macro.json";
  a.click();
});

$("edit-mode").addEventListener("change", (e) => {
  editMode = e.target.checked;
  if (!editMode) { selected = -1; capturing = false; refreshEditor(); }
});

/* ---------------- boot ---------------- */
async function boot() {
  try {
    const presets = await api("/api/presets");
    presetsCache = presets;
    fillPresets(presets);
  } catch (e) {}
  await loadScheme();
  await pollFrame();
  setInterval(pollFrame, 500);
  setInterval(async () => {
    const st = await api("/api/state").catch(() => null);
    if (st) {
      $("fps").textContent = `${st.version} frames`;
    }
    const log = await api("/api/log").catch(() => []);
    if (log.length && !$("event-log").textContent) {
      $("event-log").textContent = log.slice(0, 8).join("\n");
    }
  }, 2000);
  requestAnimationFrame(drawOverlay);
}
boot();
