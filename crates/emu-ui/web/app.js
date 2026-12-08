/* BlueStacks-5-style shell + controls editor client. */
'use strict';

const $ = (id) => document.getElementById(id);
const cFrame = $('frame'), cOver = $('overlay');
const fx = cFrame.getContext('2d'), ox = cOver.getContext('2d');

let state = null;          // last /api/state
let ver = -1;
let editMode = true;       // edit controls vs play
let selected = null;       // index into state.scheme.controls
let capturing = false;     // next key binds to selected
let saveTimer = null;
const logLines = [];

// ---------- API ----------
async function api(path, opts) {
  const r = await fetch(path, opts);
  if (!r.ok) throw new Error(await r.text());
  const ct = r.headers.get('content-type') || '';
  return ct.includes('json') ? r.json() : r;
}
async function refresh() {
  state = await api('/api/state');
  render();
}
function _sendEvents(list) {
  if (!list.length) return;
  api('/api/input', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ events: list }),
  }).catch(() => {});
}
let sendEvents = _sendEvents;
function scheduleSave() {
  clearTimeout(saveTimer);
  saveTimer = setTimeout(() => {
    api('/api/scheme', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(state.scheme),
    }).then(() => { addLog('scheme saved'); }).catch((e) => addLog('save failed: ' + e));
  }, 400);
}

function addLog(msg) {
  logLines.unshift('[' + new Date().toLocaleTimeString() + '] ' + msg);
  if (logLines.length > 60) logLines.pop();
  $('event-log').textContent = logLines.slice(0, 24).join('\n');
}

// ---------- frame polling ----------
async function frameLoop() {
  try {
    const r = await fetch('/api/frame?v=' + ver);
    const type = r.headers.get('content-type') || '';
    if (type.includes('json')) {
      const j = await r.json();
      if (ver < 0) { ver = -1; setTimeout(frameLoop, 500); return; }
      setTimeout(frameLoop, 120);
    } else {
      const hdr = r.headers.get('x-frame') || '';
      const [w, h, v] = hdr.split(' ').map(Number);
      const bmp = await createImageBitmap(await r.blob());
      if (cFrame.width !== w || cFrame.height !== h) {
        cFrame.width = w; cFrame.height = h; cOver.width = w; cOver.height = h;
        $('screen-res').textContent = `${w} × ${h}`;
        $('badge').style.display = 'none';
      }
      fx.drawImage(bmp, 0, 0);
      ver = v;
      render();
      setTimeout(frameLoop, 120);
    }
  } catch (e) {
    setTimeout(frameLoop, 900);
  }
}

// ---------- widget rendering (BlueStacks style) ----------
function wpx() { return cOver.width; }
function hpx() { return cOver.height; }
function X(n) { return n * wpx(); }
function Y(n) { return n * hpx(); }

function pill(ctx, text, x, y, alpha, big) {
  ctx.font = `${big ? 15 : 13}px "Segoe UI", sans-serif`;
  const w = Math.max(ctx.measureText(text).width + 18, 34);
  const h = big ? 28 : 24;
  ctx.globalAlpha = alpha;
  ctx.fillStyle = '#fff';
  ctx.strokeStyle = 'rgba(20,30,55,.35)';
  ctx.lineWidth = 1.5;
  roundRect(ctx, x - w / 2, y - h / 2, w, h, 12);
  ctx.fill(); ctx.stroke();
  // bottom nub (BlueStacks key-cap pointer)
  ctx.beginPath();
  ctx.moveTo(x - 5, y + h / 2 - 1); ctx.lineTo(x, y + h / 2 + 6); ctx.lineTo(x + 5, y + h / 2 - 1);
  ctx.closePath(); ctx.fill();
  ctx.fillStyle = '#222c42';
  ctx.textAlign = 'center'; ctx.textBaseline = 'middle';
  ctx.fillText(text, x, y + 1);
  ctx.globalAlpha = 1;
}
function roundRect(ctx, x, y, w, h, r) {
  ctx.beginPath();
  ctx.moveTo(x + r, y);
  ctx.arcTo(x + w, y, x + w, y + h, r);
  ctx.arcTo(x + w, y + h, x, y + h, r);
  ctx.arcTo(x, y + h, x, y, r);
  ctx.arcTo(x, y, x + w, y, r);
  ctx.closePath();
}
function blueCircle(cx, cy, rpx, alpha) {
  ox.globalAlpha = alpha;
  ox.strokeStyle = '#39a0ff';
  ox.lineWidth = Math.max(2, rpx * 0.07);
  ox.beginPath(); ox.arc(cx, cy, rpx, 0, Math.PI * 2); ox.stroke();
  ox.globalAlpha = 1;
}
function crosshair(cx, cy, rpx, color, alpha) {
  ox.globalAlpha = alpha;
  ox.strokeStyle = color; ox.lineWidth = 2;
  ox.beginPath(); ox.arc(cx, cy, rpx, 0, Math.PI * 2); ox.stroke();
  ox.beginPath();
  ox.moveTo(cx - rpx * 1.35, cy); ox.lineTo(cx - rpx * 0.45, cy);
  ox.moveTo(cx + rpx * 0.45, cy); ox.lineTo(cx + rpx * 1.35, cy);
  ox.moveTo(cx, cy - rpx * 1.35); ox.lineTo(cx, cy - rpx * 0.45);
  ox.moveTo(cx, cy + rpx * 0.45); ox.lineTo(cx, cy + rpx * 1.35);
  ox.stroke();
  ox.globalAlpha = 1;
}
function sensChip(x, y, value, idx, field) {
  ox.fillStyle = 'rgba(28,38,64,.92)';
  roundRect(ox, x, y, 86, 22, 6); ox.fill();
  ox.fillStyle = '#dfe6f3'; ox.font = '12px sans-serif';
  ox.textAlign = 'center'; ox.textBaseline = 'middle';
  ox.fillText('◀  × ' + Number(value).toFixed(2) + '  ▶', x + 43, y + 12);
  sensChips.push({ x, y, w: 86, h: 22, idx, field });
}
function controlsLabel(text, cx, cy, alpha) {
  ox.globalAlpha = alpha * 0.85;
  ox.fillStyle = '#e6edfa'; ox.font = '12px sans-serif';
  ox.textAlign = 'center'; ox.textBaseline = 'middle';
  ox.fillText(text, cx, cy);
  ox.globalAlpha = 1;
}
function xMark(cx, cy) {
  ox.strokeStyle = 'rgba(224,85,85,.95)'; ox.lineWidth = 3;
  ox.beginPath();
  ox.moveTo(cx - 8, cy - 8); ox.lineTo(cx + 8, cy + 8);
  ox.moveTo(cx + 8, cy - 8); ox.lineTo(cx - 8, cy + 8);
  ox.stroke();
  ox.fillStyle = 'rgba(224,85,85,.95)';
  ox.beginPath(); ox.arc(cx, cy, 11, 0, Math.PI * 2); ox.fill();
  ox.strokeStyle = '#fff'; ox.lineWidth = 2.2;
  ox.beginPath();
  ox.moveTo(cx - 5, cy - 5); ox.lineTo(cx + 5, cy + 5);
  ox.moveTo(cx + 5, cy - 5); ox.lineTo(cx - 5, cy + 5);
  ox.stroke();
}
function gear(cx, cy) {
  ox.fillStyle = 'rgba(74,144,217,.95)';
  ox.beginPath(); ox.arc(cx, cy, 11, 0, Math.PI * 2); ox.fill();
  ox.strokeStyle = '#fff'; ox.lineWidth = 2;
  ox.beginPath(); ox.arc(cx, cy, 4.2, 0, Math.PI * 2); ox.stroke();
  for (let i = 0; i < 8; i++) {
    const a = i * Math.PI / 4;
    ox.beginPath();
    ox.moveTo(cx + Math.cos(a) * 5.5, cy + Math.sin(a) * 5.5);
    ox.lineTo(cx + Math.cos(a) * 8.6, cy + Math.sin(a) * 8.6);
    ox.stroke();
  }
}

let sensChips = [];
function render() {
  ox.clearRect(0, 0, wpx(), hpx());
  sensChips = [];
  if (!state || !state.scheme) return;
  const alpha = Number(state.scheme.opacity ?? 0.8);
  const showKeys = state.scheme.show_keys !== false;
  const ctrls = state.scheme.controls || [];

  ctrls.forEach((c, i) => {
    const cx = X(c.x ?? 0.5), cy = Y(c.y ?? 0.5);
    const sel = i === selected;
    switch (c.type) {
      case 'dpad': {
        const r = X(c.radius || 0.09);
        blueCircle(cx, cy, r, alpha);
        for (const [dx, dy] of [[0, -1], [0, 1], [-1, 0], [1, 0]]) {
          ox.fillStyle = `rgba(57,160,255,${alpha * 0.8})`;
          ox.beginPath(); ox.arc(cx + dx * r, cy + dy * r, r * 0.14, 0, Math.PI * 2); ox.fill();
        }
        // white hand glyph
        ox.fillStyle = `rgba(255,255,255,${alpha * 0.9})`;
        ox.beginPath(); ox.arc(cx, cy, r * 0.24, 0, Math.PI * 2); ox.fill();
        controlsLabel((c.keys || []).join(' · '), cx, cy + r + 14, alpha);
        break;
      }
      case 'moba-dpad': {
        const r = X(c.radius || 0.11);
        blueCircle(cx, cy, r, alpha);
        blueCircle(cx, cy, r * 0.45, alpha * 0.7);
        ox.fillStyle = `rgba(255,255,255,${alpha * 0.9})`;
        ox.beginPath(); ox.arc(cx, cy, r * 0.2, 0, Math.PI * 2); ox.fill();
        controlsLabel(c.key + ' (drag to steer)', cx, cy + r + 15, alpha);
        break;
      }
      case 'skill-pad': {
        const r = X(0.06);
        crosshair(cx, cy, r, '#39a0ff', alpha);
        controlsLabel(`${c.key} · ${c.cast || 'quick'} cast`, cx, cy + r + 22, alpha);
        if (c.dead_zone) {
          ox.strokeStyle = `rgba(255,255,255,${alpha * 0.5})`;
          ox.setLineDash([4, 4]); ox.lineWidth = 1;
          ox.beginPath(); ox.arc(cx, cy, X(c.dead_zone), 0, Math.PI * 2); ox.stroke();
          ox.setLineDash([]);
        }
        break;
      }
      case 'pan-aim': {
        crosshair(cx, cy, X(0.055), '#39a0ff', alpha);
        if (showKeys) pill(ox, c.key, cx, cy - X(0.055) - 16, alpha);
        if (c.fire) {
          const fxx = X(c.fire[0]), fxy = Y(c.fire[1]);
          ox.strokeStyle = `rgba(255,120,80,${alpha})`; ox.lineWidth = 2.5;
          ox.beginPath(); ox.arc(fxx, fxy, 15, 0, Math.PI * 2); ox.stroke();
          controlsLabel('fire', fxx, fxy + 26, alpha);
        }
        if (sel) sensChip(cx + X(0.055) + 10, cy - 11, c.sens_x, i, 'sens_x');
        break;
      }
      case 'free-look': {
        const r = 18;
        ox.fillStyle = `rgba(57,160,255,${alpha * 0.25})`;
        ox.beginPath(); ox.arc(cx, cy, r, 0, Math.PI * 2); ox.fill();
        ox.strokeStyle = `rgba(57,160,255,${alpha})`; ox.lineWidth = 2;
        ox.beginPath(); ox.arc(cx, cy, r, 0, Math.PI * 2); ox.stroke();
        ox.beginPath(); ox.ellipse(cx, cy, r * 0.62, r * 0.38, 0, 0, Math.PI * 2); ox.stroke();
        ox.beginPath(); ox.arc(cx, cy, r * 0.18, 0, Math.PI * 2); ox.fill();
        if (showKeys) pill(ox, c.key, cx, cy - r - 14, alpha);
        if (sel) sensChip(cx + r + 10, cy - 11, c.sensitivity, i, 'sensitivity');
        break;
      }
      case 'tap':
      case 'repeated-tap': {
        if (showKeys) {
          pill(ox, keyLabel(c), cx, cy, alpha);
        } else {
          ox.fillStyle = `rgba(57,160,255,${alpha * 0.6})`;
          ox.beginPath(); ox.arc(cx, cy, 7, 0, Math.PI * 2); ox.fill();
        }
        if (c.type === 'repeated-tap') {
          controlsLabel(`× ${c.tap_count ? c.tap_count : '∞'} @ ${c.rate_hz || 5} Hz`, cx, cy + 28, alpha);
        }
        break;
      }
      case 'swipe': {
        const x1 = X(c.x1), y1 = Y(c.y1), x2 = X(c.x2), y2 = Y(c.y2);
        ox.strokeStyle = `rgba(57,160,255,${alpha})`; ox.lineWidth = 2.5;
        ox.beginPath(); ox.moveTo(x1, y1); ox.lineTo(x2, y2); ox.stroke();
        const a = Math.atan2(y2 - y1, x2 - x1);
        ox.beginPath();
        ox.moveTo(x2, y2);
        ox.lineTo(x2 - 10 * Math.cos(a - 0.45), y2 - 10 * Math.sin(a - 0.45));
        ox.lineTo(x2 - 10 * Math.cos(a + 0.45), y2 - 10 * Math.sin(a + 0.45));
        ox.closePath(); ox.fillStyle = `rgba(57,160,255,${alpha})`; ox.fill();
        if (showKeys) pill(ox, c.key, (x1 + x2) / 2, (y1 + y2) / 2, alpha);
        break;
      }
      case 'zoom': {
        const d = X(c.distance || 0.12) * 0.6;
        ox.strokeStyle = `rgba(57,160,255,${alpha})`; ox.lineWidth = 2.5;
        ox.beginPath(); ox.arc(cx - d * 0.7, cy, d, 0, Math.PI * 2); ox.stroke();
        ox.beginPath(); ox.arc(cx + d * 0.7, cy, d, 0, Math.PI * 2); ox.stroke();
        if (showKeys) pill(ox, 'Wheel', cx, cy - d - 16, alpha);
        break;
      }
      case 'tilt': {
        const dx = X(c.dx), dy = Y(c.dy);
        ox.strokeStyle = `rgba(57,160,255,${alpha})`; ox.lineWidth = 3;
        ox.beginPath(); ox.moveTo(cx - dx * 0.5, cy - dy * 0.5);
        ox.lineTo(cx + dx * 0.5, cy + dy * 0.5); ox.stroke();
        if (showKeys) pill(ox, c.key, cx, cy - 22, alpha);
        break;
      }
      case 'rotate': {
        const r = X(c.radius || 0.1);
        ox.strokeStyle = `rgba(57,160,255,${alpha})`; ox.lineWidth = 2.5;
        ox.beginPath(); ox.arc(cx, cy, r, 0.3, Math.PI * 1.8); ox.stroke();
        ox.beginPath();
        ox.moveTo(cx + r * Math.cos(0.3), cy + r * Math.sin(0.3));
        ox.lineTo(cx + r * 1.2 * Math.cos(0.3), cy + r * 1.2 * Math.sin(0.3));
        ox.lineTo(cx + r * 0.9 * Math.cos(0.85), cy + r * 0.9 * Math.sin(0.85));
        ox.closePath(); ox.fill();
        if (showKeys) pill(ox, c.key, cx, cy, alpha);
        break;
      }
      case 'script': {
        const n = (c.steps || []).length;
        if (showKeys) pill(ox, keyLabel(c), cx, cy, alpha);
        controlsLabel(`script · ${n} taps`, cx, cy + 28, alpha);
        (c.steps || []).forEach((s, k) => {
          ox.fillStyle = `rgba(255,210,90,${alpha})`;
          ox.beginPath(); ox.arc(X(s.x), Y(s.y), 6, 0, Math.PI * 2); ox.fill();
          ox.fillStyle = '#222c42'; ox.font = '10px sans-serif';
          ox.textAlign = 'center'; ox.textBaseline = 'middle';
          ox.fillText(String(k + 1), X(s.x), Y(s.y) + 1);
        });
        break;
      }
    }
    if (sel) {
      // delete + gear handles (BlueStacks style)
      const hx = cx + 26, hy = cy - 26;
      xMark(hx, hy);
      gear(hx, hy + 28);
      hitAreas = hitAreas || {};
      hitAreas.del = { x: hx, y: hy };
      hitAreas.gear = { x: hx, y: hy + 28 };
      hitAreas.sel = { x: cx, y: cy, i };
    }
  });

  // show-keys off still shows widget geometry above; pills skipped per flag
}
let hitAreas = null;

function keyLabel(c) {
  const fmt = (k) => String(k).split('+').join(' + ');
  if (c.keys) return c.keys.map(fmt).join('  ·  ');
  return fmt(c.key || '?');
}

// ---------- input forwarding ----------
function canvasPos(ev) {
  const r = cOver.getBoundingClientRect();
  return {
    x: Math.min(1, Math.max(0, (ev.clientX - r.left) / r.width)),
    y: Math.min(1, Math.max(0, (ev.clientY - r.top) / r.height)),
  };
}
function hitControl(p) {
  if (!state || !state.scheme) return null;
  const ctrls = state.scheme.controls || [];
  for (let i = ctrls.length - 1; i >= 0; i--) {
    const c = ctrls[i];
    const cx = c.x ?? (c.x1 + c.x2) / 2 ?? 0.5;
    const cy = c.y ?? (c.y1 + c.y2) / 2 ?? 0.5;
    if (Math.hypot(p.x - cx, p.y - cy) < 0.06) return i;
  }
  return null;
}

cOver.addEventListener('contextmenu', (e) => e.preventDefault());

cOver.addEventListener('mousedown', (e) => {
  const p = canvasPos(e);
  if (e.button === 2 && !editMode) {
    // shooting mode: grab the cursor, aim deltas stream as "look"
    cOver.requestPointerLock && cOver.requestPointerLock();
    sendEvents([{ type: 'key', key: 'MouseRight', down: true }]);
    addLog('aim mode ON (right-click)');
    return;
  }
  if (editMode) {
    // sensitivity chips (BlueStacks inline x N.NN with chevrons)
    for (const chip of sensChips) {
      if (p.x * wpx() >= chip.x && p.x * wpx() <= chip.x + chip.w &&
          p.y * hpx() >= chip.y && p.y * hpx() <= chip.y + chip.h) {
        const c = state.scheme.controls[chip.idx];
        const at = (p.x * wpx() - chip.x) / chip.w;
        const delta = at < 0.35 ? -0.1 : at > 0.65 ? 0.1 : 0;
        if (delta && c[chip.field] != null) {
          c[chip.field] = Math.max(0.1, Math.round((c[chip.field] + delta) * 100) / 100);
          render(); scheduleSave();
          addLog(chip.field + ' = ' + c[chip.field].toFixed(2));
        }
        return;
      }
    }
    // selection handles
    if (selected != null && hitAreas) {
      const d = Math.hypot(p.x - hitAreas.del.x / wpx(), p.y - hitAreas.del.y / hpx());
      const g = Math.hypot(p.x - hitAreas.gear.x / wpx(), p.y - hitAreas.gear.y / hpx());
      if (d < 0.035) {
        state.scheme.controls.splice(selected, 1);
        selected = null; render(); scheduleSave(); addLog('control removed');
        return;
      }
      if (g < 0.035) { openAdvanced(selected); return; }
    }
    const i = hitControl(p);
    if (i != null) {
      selected = i; capturing = true; render();
      addLog('press a key to bind: ' + keyLabel(state.scheme.controls[i]));
    } else {
      selected = null; capturing = false; render();
    }
  } else {
    const btn = e.button === 1 ? 'MouseMiddle' : 'MouseLeft';
    sendEvents([{ type: 'key', key: btn, down: true }]);
  }
});

window.addEventListener('mouseup', (e) => {
  if (editMode) return;
  const btn = e.button === 1 ? 'MouseMiddle' : e.button === 2 ? 'MouseRight' : 'MouseLeft';
  if (btn === 'MouseRight') {
    if (document.pointerLockElement) document.exitPointerLock();
  }
  sendEvents([{ type: 'key', key: btn, down: false }]);
});

document.addEventListener('mousemove', (e) => {
  if (document.pointerLockElement === cOver) {
    // captured cursor: stream aim deltas
    sendEvents([{ type: 'look', dx: e.movementX, dy: e.movementY }]);
    return;
  }
  if (editMode && selected != null && e.buttons === 1) {
    // drag the selected widget
    const p = canvasPos(e);
    const c = state.scheme.controls[selected];
    if (c.x !== undefined && c.type !== 'swipe') {
      c.x = +p.x.toFixed(4); c.y = +p.y.toFixed(4);
      render(); scheduleSave();
    }
    return;
  }
  if (!editMode) {
    const p = canvasPos(e);
    sendEvents([{ type: 'pointer', x: p.x, y: p.y }]);
    if (e.buttons === 1) {
      sendEvents([{ type: 'pointer', x: p.x, y: p.y }]);
    }
  }
});

cOver.addEventListener('wheel', (e) => {
  e.preventDefault();
  sendEvents([{ type: 'scroll', dy: e.deltaY > 0 ? -1 : 1 }]);
}, { passive: false });

// ---------- keyboard ----------
const keyName = (e) => {
  const k = e.key;
  if (k === ' ') return 'Space';
  if (k === 'Control') return 'Ctrl';
  if (k.length === 1) return k.toUpperCase();
  return k;
};
// "Ctrl + 8"-style combo name for binding capture
const comboName = (e) => {
  const base = keyName(e);
  if (['Ctrl', 'Alt', 'Shift', 'Meta'].includes(base)) return base;
  let n = '';
  if (e.ctrlKey) n += 'Ctrl+';
  if (e.altKey) n += 'Alt+';
  if (e.shiftKey) n += 'Shift+';
  if (e.metaKey) n += 'Meta+';
  return n + base;
};
window.addEventListener('keydown', (e) => {
  const t = document.activeElement;
  if (t && ['INPUT', 'SELECT', 'TEXTAREA'].includes(t.tagName)) return;
  if (capturing && selected != null) {
    e.preventDefault();
    const name = comboName(e);
    const c = state.scheme.controls[selected];
    if (c.keys) c.keys[0] = name; else c.key = name;
    capturing = false;
    render(); scheduleSave();
    addLog('bound ' + keyLabel(c) + ' → ' + name);
    return;
  }
  if (!e.repeat) sendEvents([{ type: 'key', key: keyName(e), down: true }]);
});
window.addEventListener('keyup', (e) => {
  const t = document.activeElement;
  if (t && ['INPUT', 'SELECT', 'TEXTAREA'].includes(t.tagName)) return;
  if (capturing) return;
  sendEvents([{ type: 'key', key: keyName(e), down: false }]);
});

// ---------- palette: click + drag-drop ----------
function defaultControl(type, x, y) {
  x = x ?? 0.5 + (Math.random() * 0.12 - 0.06);
  y = y ?? 0.5 + (Math.random() * 0.12 - 0.06);
  x = +x.toFixed(4); y = +y.toFixed(4);
  switch (type) {
    case 'tap': return { type: 'tap', key: 'F1', x, y };
    case 'repeated-tap': return { type: 'repeated-tap', key: 'F2', x, y, rate_hz: 5, tap_count: 0 };
    case 'dpad': return { type: 'dpad', keys: ['W', 'S', 'A', 'D'], x, y, radius: 0.09 };
    case 'pan-aim': return { type: 'pan-aim', key: 'MouseRight', x, y, sens_x: 1, sens_y: 1, fire: null, suspend_key: 'LeftAlt' };
    case 'free-look': return { type: 'free-look', key: 'V', x, y, sensitivity: 1 };
    case 'script': return { type: 'script', key: 'G', x, y, steps: [{ x: +Math.min(0.95, x + 0.1).toFixed(4), y, delay_ms: 150 }] };
    case 'swipe': return { type: 'swipe', key: '1', x: x, y: y, x1: x, y1: y, x2: +Math.min(0.95, x + 0.18).toFixed(4), y2: y };
    case 'zoom': return { type: 'zoom', key_in: 'WheelUp', key_out: 'WheelDown', x, y, distance: 0.12 };
    case 'tilt': return { type: 'tilt', key: 'Q', x, y, dx: 0.12, dy: 0 };
    case 'moba-dpad': return { type: 'moba-dpad', key: 'MouseRight', x, y, radius: 0.11 };
    case 'skill-pad': return { type: 'skill-pad', key: 'E', x, y, sensitivity: 1, cast: 'quick', cancel_key: 'X', stop_movement: true, dead_zone: 0.02 };
    case 'rotate': return { type: 'rotate', key: 'R', x, y, radius: 0.1, degrees: 90 };
  }
}
function addControl(type, x, y) {
  const c = defaultControl(type, x, y);
  state.scheme.controls.push(c);
  selected = state.scheme.controls.length - 1;
  capturing = true;
  render(); scheduleSave();
  addLog('added ' + c.type + ' — press a key to bind');
}
document.querySelectorAll('#palette button').forEach((b) => {
  b.addEventListener('click', () => addControl(b.dataset.add));
  b.addEventListener('dragstart', (e) => {
    e.dataTransfer.setData('text/control', b.dataset.add);
    e.dataTransfer.effectAllowed = 'copy';
  });
  b.setAttribute('draggable', 'true');
});
cOver.addEventListener('dragover', (e) => { e.preventDefault(); e.dataTransfer.dropEffect = 'copy'; });
cOver.addEventListener('drop', (e) => {
  e.preventDefault();
  const type = e.dataTransfer.getData('text/control');
  if (!type) return;
  const p = canvasPos(e);
  addControl(type, p.x, p.y);
});

// ---------- advanced settings modal ----------
function openAdvanced(i) {
  const c = state.scheme.controls[i];
  $('adv-title').textContent = 'Advanced settings — ' + c.type;
  const rows = [];
  const numRow = (label, key, val, step) =>
    `<div class="row"><span class="k">${label}</span><input type="number" data-k="${key}" step="${step || 0.01}" value="${val ?? ''}"></div>`;
  const txtRow = (label, key, val) =>
    `<div class="row"><span class="k">${label}</span><input type="text" data-k="${key}" value="${val ?? ''}"></div>`;
  const chkRow = (label, key, val) =>
    `<div class="row"><span class="k">${label}</span><input type="checkbox" data-k="${key}" ${val ? 'checked' : ''}></div>`;
  const selRow = (label, key, val, opts) =>
    `<div class="row"><span class="k">${label}</span><select data-k="${key}">${opts.map((o) => `<option ${o === val ? 'selected' : ''}>${o}</option>`).join('')}</select></div>`;

  rows.push(numRow('Position X', 'x', c.x, 0.01));
  rows.push(numRow('Position Y', 'y', c.y, 0.01));
  switch (c.type) {
    case 'tap': rows.push(txtRow('Key', 'key', c.key)); break;
    case 'repeated-tap':
      rows.push(txtRow('Key', 'key', c.key));
      rows.push(numRow('Rate (Hz)', 'rate_hz', c.rate_hz, 1));
      rows.push(numRow('Tap count (0 = until released)', 'tap_count', c.tap_count, 1));
      break;
    case 'dpad': rows.push(txtRow('Keys (up,down,left,right)', 'keys', c.keys.join(','))); break;
    case 'pan-aim':
      rows.push(txtRow('Aim toggle key', 'key', c.key));
      rows.push(numRow('Mouse sensitivity X', 'sens_x', c.sens_x, 0.05));
      rows.push(numRow('Mouse sensitivity Y', 'sens_y', c.sens_y, 0.05));
      rows.push(chkRow('Fire with left click', 'fire_enabled', !!c.fire));
      rows.push(numRow('Fire point X', 'fire_x', c.fire ? c.fire[0] : 0.88));
      rows.push(numRow('Fire point Y', 'fire_y', c.fire ? c.fire[1] : 0.72));
      rows.push(txtRow('Suspend key (show cursor)', 'suspend_key', c.suspend_key || ''));
      break;
    case 'free-look':
      rows.push(txtRow('Free look key', 'key', c.key));
      rows.push(numRow('Sensitivity', 'sensitivity', c.sensitivity, 0.05));
      break;
    case 'skill-pad':
      rows.push(txtRow('Activate key', 'key', c.key));
      rows.push(selRow('Cast mode', 'cast', c.cast, ['quick', 'auto', 'manual']));
      rows.push(txtRow('Cancel key', 'cancel_key', c.cancel_key || ''));
      rows.push(chkRow('Stop movement on cast', 'stop_movement', c.stop_movement));
      rows.push(numRow('Dead zone radius', 'dead_zone', c.dead_zone, 0.005));
      rows.push(numRow('Sensitivity', 'sensitivity', c.sensitivity, 0.05));
      break;
    case 'moba-dpad':
      rows.push(txtRow('Steer key (hold)', 'key', c.key));
      rows.push(numRow('Radius', 'radius', c.radius, 0.01));
      break;
    case 'swipe': rows.push(txtRow('Key', 'key', c.key)); rows.push(numRow('Start X', 'x1', c.x1)); rows.push(numRow('Start Y', 'y1', c.y1)); rows.push(numRow('End X', 'x2', c.x2)); rows.push(numRow('End Y', 'y2', c.y2)); break;
    case 'zoom': rows.push(numRow('Pinch distance', 'distance', c.distance, 0.01)); break;
    case 'tilt': rows.push(txtRow('Key', 'key', c.key)); rows.push(numRow('Delta X', 'dx', c.dx)); rows.push(numRow('Delta Y', 'dy', c.dy)); break;
    case 'rotate': rows.push(txtRow('Key', 'key', c.key)); rows.push(numRow('Radius', 'radius', c.radius, 0.01)); rows.push(numRow('Degrees', 'degrees', c.degrees, 5)); break;
    case 'script': {
      rows.push(txtRow('Key', 'key', c.key));
      rows.push('<fieldset><legend>Script steps (x, y, delay ms)</legend><div id="script-steps"></div>' +
        '<button class="mini" id="add-step">+ Add step</button></fieldset>');
      break;
    }
  }
  $('adv-body').innerHTML = '<fieldset><legend>General</legend>' + rows.join('') + '</fieldset>';
  if (c.type === 'script') {
    const box = $('script-steps');
    const drawSteps = () => {
      box.innerHTML = (c.steps || []).map((s, k) =>
        `<div class="row"><span class="k">Step ${k + 1}</span>
         <input type="number" data-sx="${k}" step="0.01" value="${s.x}" style="width:60px">
         <input type="number" data-sy="${k}" step="0.01" value="${s.y}" style="width:60px">
         <input type="number" data-sd="${k}" step="10" value="${s.delay_ms}" style="width:70px">
         <button class="mini" data-del-step="${k}">✕</button></div>`).join('');
      box.querySelectorAll('[data-del-step]').forEach((b) => b.addEventListener('click', () => {
        c.steps.splice(+b.dataset.delStep, 1); drawSteps();
      }));
    };
    drawSteps();
    $('add-step').addEventListener('click', () => {
      c.steps = c.steps || [];
      c.steps.push({ x: 0.5, y: 0.5, delay_ms: 150 });
      drawSteps();
    });
  }
  $('adv-backdrop').style.display = 'flex';
  $('adv-save').onclick = () => {
    $('adv-body').querySelectorAll('input,select').forEach((el) => {
      const k = el.dataset.k;
      if (!k) return;
      if (k === 'fire_enabled') {
        if (el.checked && !c.fire) c.fire = [0.88, 0.72];
        if (!el.checked) c.fire = null;
      } else if (k === 'fire_x' || k === 'fire_y') {
        if (c.fire) c.fire[k === 'fire_x' ? 0 : 1] = +el.value;
      } else if (k === 'keys') {
        c.keys = el.value.split(',').map((s) => s.trim());
      } else if (el.type === 'number') {
        c[k] = +el.value;
      } else if (el.type === 'checkbox') {
        c[k] = el.checked;
      } else {
        c[k] = el.value === '' ? null : el.value;
      }
    });
    // script steps from their inputs
    if (c.type === 'script') {
      const steps = [];
      $('adv-body').querySelectorAll('[data-sx]').forEach((el) => {
        const k = el.dataset.sx;
        steps.push({
          x: +document.querySelector(`[data-sx="${k}"]`).value,
          y: +document.querySelector(`[data-sy="${k}"]`).value,
          delay_ms: +document.querySelector(`[data-sd="${k}"]`).value,
        });
      });
      c.steps = steps;
    }
    $('adv-backdrop').style.display = 'none';
    render(); scheduleSave();
    addLog('advanced settings saved for ' + c.type);
  };
  $('adv-cancel').onclick = () => { $('adv-backdrop').style.display = 'none'; refresh(); };
  $('adv-close').onclick = $('adv-cancel').onclick;
}

// ---------- scheme management (profile library) ----------
const NEW_PROFILE = '\uFF0B Create a new profile…';
async function fillSchemeSelect() {
  const sel = $('scheme-select');
  const lib = await api('/api/schemes').catch(() => ({ active: '', names: [] }));
  sel.innerHTML = '';
  lib.names.forEach((n) => {
    const o = document.createElement('option');
    o.value = n; o.textContent = n;
    o.selected = n === lib.active;
    sel.appendChild(o);
  });
  const o = document.createElement('option');
  o.value = NEW_PROFILE; o.textContent = NEW_PROFILE;
  sel.appendChild(o);
}
$('scheme-select').addEventListener('change', async () => {
  const name = $('scheme-select').value;
  if (name === NEW_PROFILE) {
    // BlueStacks "Create a new profile": copies the current controls
    const fresh = prompt('New control scheme name:', (state.scheme.name || 'Profile') + ' copy');
    $('scheme-select').value = state.scheme.name;
    if (!fresh) return;
    const scheme = JSON.parse(JSON.stringify(state.scheme));
    scheme.name = fresh.trim();
    await api('/api/scheme', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(scheme),
    });
    state.scheme = scheme;
    await fillSchemeSelect();
    render();
    addLog('profile created: ' + scheme.name);
    toast('Control scheme "' + scheme.name + '" created');
    return;
  }
  const r = await api('/api/scheme/activate', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ name }),
  }).catch(() => null);
  if (r && r.ok) {
    state = await api('/api/state');
    selected = null;
    render();
    addLog('switched scheme: ' + name);
    toast('Control scheme "' + name + '" loaded');
  }
  await fillSchemeSelect();
});

// BlueStacks in-game hotkey: Ctrl+Shift+Q cycles control schemes
window.addEventListener('keydown', (e) => {
  if (e.ctrlKey && e.shiftKey && (e.key === 'Q' || e.key === 'q')) {
    e.preventDefault();
    (async () => {
      const r = await api('/api/scheme/cycle', { method: 'POST' });
      state = await api('/api/state');
      await fillSchemeSelect();
      render();
      addLog('scheme cycled → ' + r.name);
      toast('Control scheme "' + r.name + '"');
    })();
  }
});
$('scheme-save').addEventListener('click', async () => {
  await api('/api/scheme', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(state.scheme),
  });
  await fillSchemeSelect();
  toast('Scheme saved');
  addLog('scheme saved: ' + state.scheme.name);
});
$('scheme-export').addEventListener('click', () => {
  const blob = new Blob([JSON.stringify(state.scheme, null, 2)], { type: 'application/json' });
  const a = document.createElement('a');
  a.href = URL.createObjectURL(blob);
  a.download = (state.scheme.name || 'scheme').replace(/\s+/g, '_') + '.json';
  a.click();
  addLog('scheme exported');
});
$('scheme-import').addEventListener('click', () => {
  const inp = document.createElement('input');
  inp.type = 'file'; inp.accept = '.json';
  inp.onchange = async () => {
    const text = await inp.files[0].text();
    try {
      const s = JSON.parse(text);
      state.scheme = s; selected = null;
      await api('/api/scheme', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(s),
      });
      render(); toast('Scheme imported: ' + (s.name || 'custom'));
    } catch (e) { toast('Import failed: ' + e.message); }
  };
  inp.click();
});
$('scheme-folder').addEventListener('click', () => toast('Schemes live in the emulator config dir (coming soon)'));

// ---------- toggles / settings ----------
$('set-showkeys').addEventListener('change', (e) => {
  state.scheme.show_keys = e.target.checked; render(); scheduleSave();
});
$('set-opacity').addEventListener('input', (e) => {
  state.scheme.opacity = +e.target.value; render(); scheduleSave();
});
$('set-sens').addEventListener('input', (e) => {
  state.scheme.mouse_sensitivity = +e.target.value; scheduleSave();
});
$('set-passthrough').addEventListener('change', (e) => {
  state.scheme.tap_passthrough = e.target.checked; scheduleSave();
});
$('edit-mode').addEventListener('change', (e) => {
  editMode = e.target.checked;
  if (!editMode) { selected = null; capturing = false; }
  render();
  addLog(editMode ? 'edit mode ON' : 'play mode ON');
});
$('btn-focus').addEventListener('click', () => {
  cOver.focus();
  toast('Keys are captured while this page has focus');
});

// ---------- popups & rail ----------
function closePops() {
  ['pop-volume', 'pop-macro', 'pop-settings', 'pop-multi'].forEach((id) => ($(id).style.display = 'none'));
  document.querySelectorAll('.railbtn').forEach((b) => b.classList.remove('active'));
}
function openPop(id, btn) {
  const open = $(id).style.display !== 'none';
  closePops();
  if (!open) { $(id).style.display = 'flex'; if (btn) btn.classList.add('active'); }
}
$('rb-controls').addEventListener('click', () => {
  $('panel').classList.toggle('hidden');
  $('rb-controls').classList.toggle('active');
});
$('panel-close').addEventListener('click', () => $('panel').classList.add('hidden'));
$('rb-volume').addEventListener('click', (e) => openPop('pop-volume', e.currentTarget));
$('rb-macro').addEventListener('click', (e) => openPop('pop-macro', e.currentTarget));
$('rb-settings').addEventListener('click', (e) => openPop('pop-settings', e.currentTarget));
$('rb-multi').addEventListener('click', (e) => openPop('pop-multi', e.currentTarget));
$('rb-shot').addEventListener('click', async () => {
  const r = await fetch('/api/frame?v=' + ver);
  const type = r.headers.get('content-type') || '';
  if (type.includes('json')) return toast('No frame to capture yet');
  const bmp = await createImageBitmap(await r.blob());
  const out = document.createElement('canvas');
  out.width = bmp.width; out.height = bmp.height;
  out.getContext('2d').drawImage(bmp, 0, 0);
  out.toBlob((b) => {
    const a = document.createElement('a');
    a.href = URL.createObjectURL(b);
    a.download = 'screenshot.png';
    a.click();
  });
  addLog('screenshot saved');
});
$('rb-rotate').addEventListener('click', async () => {
  await api('/api/rotate', { method: 'POST' });
  await refresh();
  addLog('display rotated');
});
$('volume-slider').addEventListener('input', (e) => {
  const v = +e.target.value;
  $('volume-val').textContent = v + '%';
  api('/api/settings', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ volume: v / 100 }),
  }).catch(() => {});
});
$('tab-gamepad').addEventListener('click', () => toast('Gamepad mapping arrives with the input-stack milestone'));

// ---------- macro ----------
let recording = false, macroEvents = [], macroT0 = 0;
const _send = _sendEvents;
sendEvents = (list) => {
  if (recording) {
    const t = Date.now() - macroT0;
    list.forEach((e) => macroEvents.push({ ...e, t }));
  }
  _send(list);
};
$('macro-rec').addEventListener('click', () => {
  if (!recording) {
    recording = true; macroEvents = []; macroT0 = Date.now();
    $('macro-rec').textContent = '⏹ Stop';
    $('macro-status').textContent = 'Recording…';
    addLog('macro recording started');
  } else {
    recording = false;
    $('macro-rec').textContent = '⏺ Record';
    $('macro-status').textContent = `${macroEvents.length} events captured`;
    addLog('macro recording stopped');
  }
});
$('macro-play').addEventListener('click', () => {
  if (!macroEvents.length) return toast('Record a macro first');
  $('macro-status').textContent = 'Replaying…';
  macroEvents.forEach((e) => {
    setTimeout(() => _send([e]), e.t);
  });
  setTimeout(() => { $('macro-status').textContent = 'Replay done'; }, (macroEvents.at(-1)?.t || 0) + 60);
  addLog('macro replaying ' + macroEvents.length + ' events');
});
$('macro-save').addEventListener('click', () => {
  const blob = new Blob([JSON.stringify(macroEvents, null, 2)], { type: 'application/json' });
  const a = document.createElement('a');
  a.href = URL.createObjectURL(blob);
  a.download = 'macro.json';
  a.click();
});

// ---------- misc ----------
function toast(msg) {
  const t = $('toast');
  t.textContent = msg;
  t.style.display = 'block';
  clearTimeout(t._h);
  t._h = setTimeout(() => (t.style.display = 'none'), 2600);
}
$('btn-save2').addEventListener('click', () => { scheduleSave(); toast('Controls saved'); });
$('btn-reset').addEventListener('click', () => { refresh(); toast('Unsaved changes reverted'); });
$('btn-help').addEventListener('click', () => toast('Drag a control onto the screen, press a key to bind it, gear icon for advanced settings'));
$('btn-editor-help').addEventListener('click', () => toast('Drag and drop an action on your game screen to assign a key to it'));
$('btn-menu').addEventListener('click', () => toast('Menu: settings, about, help (wire up next)'));
$('btn-full').addEventListener('click', () => document.documentElement.requestFullscreen?.());
$('btn-min').addEventListener('click', () => toast('Minimize is a window-manager action in the host app'));

// ---------- boot ----------
(async () => {
  await refresh();
  fillSchemeSelect();
  $('set-opacity').value = state.scheme.opacity ?? 0.8;
  $('set-sens').value = state.scheme.mouse_sensitivity ?? 1;
  $('set-showkeys').checked = state.scheme.show_keys !== false;
  $('set-passthrough').checked = state.scheme.tap_passthrough !== false;
  addLog('controls editor ready');
  frameLoop();
  setInterval(refresh, 3000);
})();
