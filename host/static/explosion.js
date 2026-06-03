// LightGate — explosion (string-cut) experiment

const wsProto = location.protocol === 'https:' ? 'wss:' : 'ws:';
const wsUrl = `${wsProto}//${location.host}/ws`;

let ws = null;
let reconnectTimer = null;
let reconnectAttempts = 0;
const MAX_RECONNECT_DELAY = 30000;

function connectWS() {
  if (ws && ws.readyState === WebSocket.OPEN) return;
  ws = new WebSocket(wsUrl);
  ws.onopen = () => { reconnectAttempts = 0; setMqttStatus('connected'); };
  ws.onclose = () => {
    setMqttStatus('disconnected');
    if (reconnectTimer) clearTimeout(reconnectTimer);
    const delay = Math.min(1000 * Math.pow(2, reconnectAttempts), MAX_RECONNECT_DELAY);
    reconnectAttempts++;
    reconnectTimer = setTimeout(connectWS, delay);
  };
  ws.onerror = () => {};
  ws.onmessage = (e) => {
    try { handleMessage(JSON.parse(e.data)); }
    catch (_) {}
  };
}

function cleanupWS() {
  if (reconnectTimer) clearTimeout(reconnectTimer);
  if (ws) { ws.onclose = null; ws.close(); ws = null; }
}

function api(path, body) {
  return fetch(path, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: body ? JSON.stringify(body) : undefined,
  }).then(async r => {
    if (!r.ok) {
      const text = await r.text().catch(() => '');
      let msg;
      try { msg = JSON.parse(text).msg || r.statusText; } catch (_) { msg = text || r.statusText; }
      throw new Error(msg);
    }
    return r.json();
  }).catch(e => ({ ok: false, msg: String(e.message || e) }));
}

let feedbackTimeout = null;
function setFeedback(text, isError) {
  const fb = document.getElementById('feedback');
  if (!fb) return;
  fb.textContent = text;
  fb.style.color = isError ? 'var(--color-error)' : 'var(--fg-muted)';
  if (feedbackTimeout) clearTimeout(feedbackTimeout);
  feedbackTimeout = setTimeout(() => { fb.textContent = ''; }, 3000);
}

function handleMessage(msg) {
  if (!msg || typeof msg !== 'object' || !msg.type) return;
  if (msg.type === 'init') return;
  if (msg.type === 'explosion_state') updateUI(msg);
}

function updateUI(s) {
  const phaseEl = document.getElementById('phase-indicator');
  if (phaseEl) {
    phaseEl.className = 'phase-badge';
    if (s.phase === 'idle') { phaseEl.classList.add('phase-idle'); phaseEl.textContent = '未开始'; }
    else if (s.phase === 'running') { phaseEl.classList.add('phase-running'); phaseEl.textContent = `${s.paired_count}/2`; }
    else { phaseEl.classList.add('phase-complete'); phaseEl.textContent = '完成'; }
  }

  const btnStart = document.getElementById('btn-start');
  const btnReset = document.getElementById('btn-reset');
  if (btnStart) btnStart.disabled = (s.phase !== 'idle');
  if (btnReset) btnReset.disabled = (s.phase === 'idle');

  const ml1 = document.getElementById('mass-label-1');
  const ml2 = document.getElementById('mass-label-2');
  if (ml1) ml1.textContent = `${(s.m1_kg * 1000).toFixed(0)}g`;
  if (ml2) ml2.textContent = `${(s.m2_kg * 1000).toFixed(0)}g`;

  updateSpeedSlot('v1', s.v1, s.signs[0]);
  updateSpeedSlot('v2', s.v2, s.signs[1]);

  ['v1','v2'].forEach(w => {
    const btn = document.getElementById(`sign-${w}`);
    if (btn) btn.disabled = (s.phase === 'idle');
    const ovrBtn = document.getElementById(`ovrbtn-${w}`);
    if (ovrBtn) ovrBtn.disabled = (s.phase === 'idle');
  });

  const summary = document.getElementById('data-summary');
  if (summary) {
    const filled = [s.v1, s.v2].filter(v => v != null).length;
    summary.textContent = `${filled}/2`;
  }

  updateVerification(s);
  updateLog(s.log);
}

function updateSpeedSlot(which, val, sign) {
  const valEl = document.getElementById(`val-${which}`);
  const signBtn = document.getElementById(`sign-${which}`);
  const row = document.getElementById(`row-${which}`);

  if (valEl) {
    if (val != null) {
      valEl.textContent = (val * sign).toFixed(3);
      valEl.style.color = 'var(--color-speed)';
      valEl.classList.remove('muted');
      row?.classList.add('filled');
    } else {
      valEl.textContent = '--';
      valEl.style.color = '';
      row?.classList.remove('filled');
    }
  }
  if (signBtn) {
    signBtn.textContent = (sign > 0) ? '+' : '−';
    signBtn.className = `btn btn-sm sign-btn ${sign > 0 ? 'sign-pos' : 'sign-neg'}`;
  }
}

function updateVerification(s) {
  // p_total
  const elPTotal = document.getElementById('p-total');
  const elPFormula = document.getElementById('eqn-p-total');
  if (s.p_total != null) {
    if (elPTotal) {
      elPTotal.textContent = s.p_total.toFixed(4);
      const abs = Math.abs(s.p_total);
      if (abs < 0.01) elPTotal.style.color = 'var(--color-ok)';
      else if (abs < 0.05) elPTotal.style.color = 'var(--color-warn)';
      else elPTotal.style.color = 'var(--color-error)';
    }
    if (elPFormula && typeof katex !== 'undefined') {
      katex.render('m_1 v_1 + m_2 v_2', elPFormula, { displayMode: false, throwOnError: false });
    }
  } else {
    if (elPTotal) { elPTotal.textContent = '--'; elPTotal.style.color = ''; }
    if (elPFormula) elPFormula.textContent = '...';
  }

  // KE values
  const elKeM1 = document.getElementById('ke-m1');
  const elKeM2 = document.getElementById('ke-m2');
  if (s.ke_m1 != null) {
    if (elKeM1) elKeM1.textContent = s.ke_m1.toFixed(4) + ' J';
  } else {
    if (elKeM1) elKeM1.textContent = s.v1 != null ? '等待配对' : '--';
  }
  if (s.ke_m2 != null) {
    if (elKeM2) elKeM2.textContent = s.ke_m2.toFixed(4) + ' J';
  } else {
    if (elKeM2) elKeM2.textContent = s.v2 != null ? '等待配对' : '--';
  }

  // KE bars
  const maxKe = Math.max((s.ke_m1 || 0), (s.ke_m2 || 0), 0.001);
  const barM1 = document.getElementById('bar-ke-m1');
  const barM2 = document.getElementById('bar-ke-m2');
  if (barM1) { barM1.style.width = `${((s.ke_m1 || 0) / maxKe * 100).toFixed(1)}%`; barM1.style.background = 'var(--color-ke)'; }
  if (barM2) { barM2.style.width = `${((s.ke_m2 || 0) / maxKe * 100).toFixed(1)}%`; barM2.style.background = 'var(--color-ke)'; }

  const barKeM1Val = document.getElementById('bar-ke-m1-val');
  const barKeM2Val = document.getElementById('bar-ke-m2-val');
  if (barKeM1Val) barKeM1Val.textContent = (s.ke_m1 != null) ? s.ke_m1.toFixed(4) : '';
  if (barKeM2Val) barKeM2Val.textContent = (s.ke_m2 != null) ? s.ke_m2.toFixed(4) : '';

  // Ratio comparison
  const ratioRow = document.getElementById('ratio-row');
  const elVR = document.getElementById('velocity-ratio');
  const elMR = document.getElementById('mass-ratio');
  const elRatioTag = document.getElementById('ratio-tag');

  if (s.velocity_ratio != null && s.mass_ratio != null) {
    if (ratioRow) ratioRow.style.display = 'flex';
    if (elVR) elVR.textContent = s.velocity_ratio.toFixed(3);
    if (elMR) elMR.textContent = s.mass_ratio.toFixed(3);
    if (elRatioTag) {
      const err = s.ratio_error_pct;
      if (err != null) {
        if (err <= 5) { elRatioTag.textContent = `偏差 ${err.toFixed(1)}%`; elRatioTag.style.color = 'var(--color-ok)'; }
        else if (err <= 10) { elRatioTag.textContent = `偏差 ${err.toFixed(1)}%`; elRatioTag.style.color = 'var(--color-warn)'; }
        else { elRatioTag.textContent = `偏差 ${err.toFixed(1)}%`; elRatioTag.style.color = 'var(--color-error)'; }
      } else {
        elRatioTag.textContent = '--';
        elRatioTag.style.color = 'var(--fg-muted)';
      }
      elRatioTag.style.background = 'var(--bg-elevated)';
    }
  } else {
    if (ratioRow) ratioRow.style.display = 'none';
  }
}

function updateLog(logLines) {
  const container = document.getElementById('log-container');
  if (!container) return;
  if (!logLines || logLines.length === 0) {
    container.innerHTML = '<div class="log-empty">--</div>';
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

async function startExperiment() {
  const m1 = parseFloat(document.getElementById('m1-input').value);
  const m2 = parseFloat(document.getElementById('m2-input').value);
  if (!m1 || m1 <= 0 || !m2 || m2 <= 0) { setFeedback('质量需为正数', true); return; }
  const r = await api('/api/explosion/start', { m1_g: m1, m2_g: m2 });
  if (r.ok) {
    document.getElementById('m1-input').disabled = true;
    document.getElementById('m2-input').disabled = true;
    if (r.state) updateUI(r.state);
    setFeedback(`m1=${m1}g, m2=${m2}g`);
  } else { setFeedback(r.msg || '失败', true); }
}

async function resetExperiment() {
  const r = await api('/api/explosion/reset');
  if (r.ok) {
    document.getElementById('m1-input').disabled = false;
    document.getElementById('m2-input').disabled = false;
    if (r.state) updateUI(r.state);
    setFeedback('已重置');
  } else { setFeedback(r.msg || '失败', true); }
}

async function toggleSign(which) {
  const r = await api('/api/explosion/sign', { which });
  if (r.ok && r.state) updateUI(r.state);
  else setFeedback(r.msg || '失败', true);
}

async function setOverride(which) {
  const input = document.getElementById(`ovr-${which}`);
  if (!input) return;
  const val = parseFloat(input.value);
  if (!val || val <= 0 || !isFinite(val)) { setFeedback('输入有效速度', true); return; }
  const r = await api('/api/explosion/set_speed', { which, speed_ms: val });
  if (r.ok && r.state) {
    input.value = '';
    updateUI(r.state);
    setFeedback(`${which}=${val.toFixed(3)} m/s`);
  } else { setFeedback(r.msg || '失败', true); }
}

function setMqttStatus(status) {
  const el = document.getElementById('mqtt-status');
  if (!el) return;
  el.className = 'status-dot';
  if (status === 'connected') { el.classList.add('status-connected'); el.textContent = '已连接'; }
  else if (status === 'disconnected') { el.classList.add('status-disconnected'); el.textContent = '断开'; }
  else { el.classList.add('status-unknown'); el.textContent = '连接中'; }
}

// ── KaTeX ────────────────────────────────────────────────────────

function renderStaticFormulas() {
  const formulas = [
    { id: 'eqn-p-total',        tex: 'm_1 v_1 + m_2 v_2' },
    { id: 'eqn-ke-m1',          tex: '\\frac{1}{2} m_1 v_1^2' },
    { id: 'eqn-ke-m2',          tex: '\\frac{1}{2} m_2 v_2^2' },
    { id: 'eqn-ratio-label',    tex: '\\frac{|v_1|}{|v_2|} \\; \\text{vs} \\; \\frac{m_2}{m_1}' },
    { id: 'bar-label-ke-m1',    tex: '\\text{KE}_1' },
    { id: 'bar-label-ke-m2',    tex: '\\text{KE}_2' },
  ];
  if (typeof katex === 'undefined') {
    const fb = {
      'eqn-p-total': 'm1v1 + m2v2',
      'eqn-ke-m1': '1/2 m1 v1^2',
      'eqn-ke-m2': '1/2 m2 v2^2',
      'eqn-ratio-label': '|v1|/|v2| vs m2/m1',
      'bar-label-ke-m1': 'KE1',
      'bar-label-ke-m2': 'KE2',
    };
    for (const { id } of formulas) {
      const el = document.getElementById(id);
      if (el) el.textContent = fb[id] || '';
    }
    return;
  }
  for (const { id, tex } of formulas) {
    const el = document.getElementById(id);
    if (el) katex.render(tex, el, { displayMode: false, throwOnError: false });
  }
}

window.addEventListener('DOMContentLoaded', () => {
  renderStaticFormulas();
  connectWS();
});
window.addEventListener('beforeunload', cleanupWS);
