// LightGate 动量守恒实验 — 前端逻辑

// ── WebSocket ──────────────────────────────────────────────────────────
const wsProto = location.protocol === 'https:' ? 'wss:' : 'ws:';
const wsUrl = `${wsProto}//${location.host}/ws`;

let ws = null;
let reconnectTimer = null;

function connectWS() {
  if (ws && ws.readyState === WebSocket.OPEN) return;
  ws = new WebSocket(wsUrl);
  ws.onopen = () => { console.log('WS connected'); setMqttStatus('connected'); };
  ws.onclose = () => {
    console.log('WS closed');
    setMqttStatus('disconnected');
    if (reconnectTimer) clearTimeout(reconnectTimer);
    reconnectTimer = setTimeout(connectWS, 3000);
  };
  ws.onerror = (e) => console.error('WS error', e);
  ws.onmessage = (e) => {
    try { handleMessage(JSON.parse(e.data)); }
    catch (err) { console.error('WS parse error', err); }
  };
}

// ── HTTP RPC ───────────────────────────────────────────────────────────
async function api(path, body) {
  try {
    const r = await fetch(path, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: body ? JSON.stringify(body) : undefined,
    });
    if (!r.ok) {
      const text = await r.text().catch(() => '');
      throw new Error(`HTTP ${r.status}: ${text}`);
    }
    return await r.json();
  } catch (e) {
    console.error('api error', path, e);
    return { ok: false, msg: String(e.message || e) };
  }
}

// ── 消息处理 ───────────────────────────────────────────────────────────
function handleMessage(msg) {
  if (!msg || typeof msg !== 'object' || !msg.type) return;

  switch (msg.type) {
    case 'init':
      break;
    case 'momentum_state':
      updateUI(msg);
      break;
    case 'live_speed':
      // 仅用于仪表盘，动量页面不直接使用 live_speed
      break;
  }
}

// ── UI 更新 ────────────────────────────────────────────────────────────
function updateUI(s) {
  // ── 阶段指示 ──
  const phaseEl = document.getElementById('phase-indicator');
  if (phaseEl) {
    phaseEl.className = 'phase-badge';
    if (s.phase === 'idle') {
      phaseEl.classList.add('phase-idle');
      phaseEl.textContent = '⚪ 未开始';
    } else if (s.phase === 'running') {
      phaseEl.classList.add('phase-running');
      phaseEl.textContent = `🟢 运行中 · ${s.paired_count}/4 配对`;
    } else {
      phaseEl.classList.add('phase-complete');
      phaseEl.textContent = '✅ 采集完成';
    }
  }

  // ── 按钮状态 ──
  const btnStart = document.getElementById('btn-start');
  const btnReset = document.getElementById('btn-reset');
  if (btnStart) btnStart.disabled = (s.phase !== 'idle');
  if (btnReset) btnReset.disabled = (s.phase === 'idle');

  // ── 质量显示 ──
  const ml1 = document.getElementById('mass-label-1');
  const ml2 = document.getElementById('mass-label-2');
  if (ml1) ml1.textContent = `m₁=${(s.m1_kg * 1000).toFixed(0)}g`;
  if (ml2) ml2.textContent = `m₂=${(s.m2_kg * 1000).toFixed(0)}g`;

  // ── 速度值 ──
  updateSpeedSlot('v1', s.v1, s.signs[0]);
  updateSpeedSlot('v1p', s.v1p, s.signs[1]);
  updateSpeedSlot('v2', s.v2, s.signs[2]);
  updateSpeedSlot('v2p', s.v2p, s.signs[3]);

  // 启用/禁用符号按钮 + 覆盖控件
  ['v1','v1p','v2','v2p'].forEach(w => {
    const btn = document.getElementById(`sign-${w}`);
    if (btn) btn.disabled = (s.phase === 'idle');
    const ovrBtn = document.getElementById(`ovrbtn-${w}`);
    if (ovrBtn) ovrBtn.disabled = (s.phase === 'idle');
  });

  // ── 数据摘要 ──
  const summary = document.getElementById('data-summary');
  if (summary) {
    const filled = [s.v1, s.v1p, s.v2, s.v2p].filter(v => v !== null && v !== undefined).length;
    summary.textContent = `已填写 ${filled}/4 个速度值`;
  }

  // ── 动量验证 ──
  updateMomentum(s);

  // ── 日志 ──
  updateLog(s.log);
}

function updateSpeedSlot(which, val, sign) {
  const valEl = document.getElementById(`val-${which}`);
  const signBtn = document.getElementById(`sign-${which}`);
  const row = document.getElementById(`row-${which}`);

  if (valEl) {
    if (val !== null && val !== undefined) {
      valEl.textContent = (val * sign).toFixed(3);
      valEl.style.color = (sign < 0) ? '#f0883e' : '#58a6ff';
      row?.classList.add('speed-filled');
    } else {
      valEl.textContent = '——';
      valEl.style.color = '#484f58';
      row?.classList.remove('speed-filled');
    }
  }
  if (signBtn) {
    signBtn.textContent = (sign > 0) ? '+' : '−';
    signBtn.className = (sign > 0) ? 'btn btn-sm sign-btn sign-pos' : 'btn btn-sm sign-btn sign-neg';
  }
}

function updateMomentum(s) {
  const card = document.getElementById('card-momentum');
  const errorDisplay = document.getElementById('error-display');
  const msgEl = document.getElementById('error-msg');

  const elDetailBefore = document.getElementById('detail-before');
  const elPBefore = document.getElementById('p-before');
  const elDetailAfter = document.getElementById('detail-after');
  const elPAfter = document.getElementById('p-after');

  if (s.p_before === null || s.p_before === undefined) {
    if (elDetailBefore) elDetailBefore.textContent = '等待 v₁, v₂...';
    if (elPBefore) elPBefore.textContent = '——';
  } else {
    const m1 = s.m1_kg;
    const m2 = s.m2_kg;
    const sv1 = s.v1 != null ? s.v1 * s.signs[0] : null;
    const sv2 = s.v2 != null ? s.v2 * s.signs[2] : null;
    if (sv1 != null && sv2 != null) {
      if (elDetailBefore) elDetailBefore.innerHTML =
        `${m1.toFixed(3)} × ${sv1.toFixed(3)}  +  ${m2.toFixed(3)} × ${sv2.toFixed(3)}`;
    } else {
      if (elDetailBefore) elDetailBefore.textContent = '等待 v₁, v₂...';
    }
    if (elPBefore) elPBefore.textContent = s.p_before.toFixed(4);
  }

  if (s.p_after === null || s.p_after === undefined) {
    if (elDetailAfter) elDetailAfter.textContent = '等待 v₁\', v₂\'...';
    if (elPAfter) elPAfter.textContent = '——';
  } else {
    const m1 = s.m1_kg;
    const m2 = s.m2_kg;
    const sv1p = s.v1p != null ? s.v1p * s.signs[1] : null;
    const sv2p = s.v2p != null ? s.v2p * s.signs[3] : null;
    if (sv1p != null && sv2p != null) {
      if (elDetailAfter) elDetailAfter.innerHTML =
        `${m1.toFixed(3)} × ${sv1p.toFixed(3)}  +  ${m2.toFixed(3)} × ${sv2p.toFixed(3)}`;
    } else {
      if (elDetailAfter) elDetailAfter.textContent = '等待 v₁\', v₂\'...';
    }
    if (elPAfter) elPAfter.textContent = s.p_after.toFixed(4);
  }

  // 误差和条形图
  if (s.error_pct !== null && s.error_pct !== undefined && s.p_before !== null && s.p_after !== null) {
    if (errorDisplay) errorDisplay.style.display = 'block';
    const err = s.error_pct;
    const pb = s.p_before;
    const pa = s.p_after;
    const maxP = Math.max(Math.abs(pb), Math.abs(pa), 0.001);
    const signPb = pb >= 0 ? '' : '−';
    const signPa = pa >= 0 ? '' : '−';

    const bvBefore = document.getElementById('bar-val-before');
    const bvAfter = document.getElementById('bar-val-after');
    if (bvBefore) bvBefore.textContent = `${signPb}${Math.abs(pb).toFixed(3)}`;
    if (bvAfter) bvAfter.textContent = `${signPa}${Math.abs(pa).toFixed(3)}`;

    const barBefore = document.getElementById('bar-before');
    const barAfter = document.getElementById('bar-after');
    if (barBefore) barBefore.style.width = `${(Math.abs(pb) / maxP * 100).toFixed(1)}%`;
    if (barAfter) barAfter.style.width = `${(Math.abs(pa) / maxP * 100).toFixed(1)}%`;

    // 误差等级（三级，对应条形三色）
    let level, levelClass, barColor;
    if (err <= 5) {
      level = '✅ 误差 ≤5%，动量守恒验证良好！';
      levelClass = 'err-good';
      barColor = '#3fb950';
    } else if (err <= 10) {
      level = '⚠️ 误差 5-10%，实验结果可接受但存在一定偏差。';
      levelClass = 'err-warn';
      barColor = '#d29922';
    } else {
      level = '❌ 误差 >10%，请检查实验操作或重新测量。';
      levelClass = 'err-bad';
      barColor = '#f85149';
    }

    if (msgEl) {
      msgEl.textContent = `相对误差: |p前 - p后| / |p前| = |${pb.toFixed(4)} - ${pa.toFixed(4)}| / |${pb.toFixed(4)}| = ${err.toFixed(2)}%  ${level}`;
      msgEl.className = `error-message ${levelClass}`;
    }

    if (barBefore) barBefore.style.background = barColor;
    if (barAfter) barAfter.style.background = barColor;
  } else {
    if (errorDisplay) errorDisplay.style.display = 'none';
    if (msgEl) msgEl.textContent = '';
  }
}

function updateLog(logLines) {
  const container = document.getElementById('log-container');
  if (!container) return;
  if (!logLines || logLines.length === 0) {
    container.innerHTML = '<div class="log-empty">等待实验开始...</div>';
    return;
  }
  container.innerHTML = '';
  for (const line of logLines) {
    const div = document.createElement('div');
    div.className = 'log-line';
    div.textContent = line;
    container.appendChild(div);
  }
  container.scrollTop = container.scrollHeight;
}

// ── 操作 ──────────────────────────────────────────────────────────────
async function startExperiment() {
  const m1 = parseFloat(document.getElementById('m1-input').value);
  const m2 = parseFloat(document.getElementById('m2-input').value);
  if (!m1 || m1 <= 0 || !m2 || m2 <= 0) {
    showToast('请输入有效的质量 (>0)', true);
    return;
  }
  const r = await api('/api/momentum/start', { m1_g: m1, m2_g: m2 });
  if (r.ok) {
    document.getElementById('m1-input').disabled = true;
    document.getElementById('m2-input').disabled = true;
    if (r.state) updateUI(r.state);
    showToast(`实验开始: m₁=${m1}g, m₂=${m2}g`);
  } else {
    showToast(r.msg || '启动失败', true);
  }
}

async function resetExperiment() {
  const r = await api('/api/momentum/reset');
  if (r.ok) {
    document.getElementById('m1-input').disabled = false;
    document.getElementById('m2-input').disabled = false;
    if (r.state) updateUI(r.state);
    showToast('实验已重置');
  } else {
    showToast(r.msg || '重置失败', true);
  }
}

async function toggleSign(which) {
  const r = await api('/api/momentum/sign', { which });
  if (r.ok && r.state) {
    updateUI(r.state);
  } else {
    showToast(r.msg || '操作失败', true);
  }
}

// ── 手动速度覆盖 (#10) ──────────────────────────────────────────────
async function setOverride(which) {
  const input = document.getElementById(`ovr-${which}`);
  if (!input) return;
  const val = parseFloat(input.value);
  if (!val || val <= 0 || !isFinite(val)) {
    showToast('请输入有效的正数速度', true);
    return;
  }
  const r = await api('/api/momentum/set_speed', { which, speed_ms: val });
  if (r.ok && r.state) {
    input.value = '';
    updateUI(r.state);
    showToast(`已手动设置 ${which} = ${val.toFixed(3)} m/s`);
  } else {
    showToast(r.msg || '设置失败', true);
  }
}

// ── Toast ─────────────────────────────────────────────────────────────
const MAX_TOASTS = 5;

function showToast(msg, isError) {
  const container = document.getElementById('toast-container') || (() => {
    const c = document.createElement('div');
    c.id = 'toast-container';
    c.style.cssText = 'position:fixed;bottom:20px;right:20px;z-index:9999;display:flex;flex-direction:column;gap:8px;';
    document.body.appendChild(c);
    return c;
  })();
  while (container.children.length >= MAX_TOASTS) container.firstChild.remove();
  const el = document.createElement('div');
  el.textContent = msg;
  el.style.cssText = `padding:12px 20px;border-radius:6px;font-size:0.9rem;max-width:400px;
    background:${isError?'#b62324':'#238636'};color:#fff;border:1px solid ${isError?'#da3633':'#2ea043'}`;
  container.appendChild(el);
  setTimeout(() => el.remove(), 4000);
}

// ── MQTT 状态 ─────────────────────────────────────────────────────────
function setMqttStatus(status) {
  const el = document.getElementById('mqtt-status');
  if (!el) return;
  el.className = 'status-dot';
  if (status === 'connected') { el.classList.add('status-connected'); el.textContent = '已连接'; }
  else if (status === 'disconnected') { el.classList.add('status-disconnected'); el.textContent = '断开'; }
  else { el.classList.add('status-unknown'); el.textContent = '未知'; }
}

// ── 启动 ──────────────────────────────────────────────────────────────
window.addEventListener('DOMContentLoaded', () => {
  connectWS();
});
