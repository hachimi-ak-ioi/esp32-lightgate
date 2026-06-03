// LightGate — momentum conservation experiment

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
  if (msg.type === 'momentum_state') updateUI(msg);
}

function updateUI(s) {
  const phaseEl = document.getElementById('phase-indicator');
  if (phaseEl) {
    phaseEl.className = 'phase-badge';
    if (s.phase === 'idle') { phaseEl.classList.add('phase-idle'); phaseEl.textContent = '未开始'; }
    else if (s.phase === 'running') { phaseEl.classList.add('phase-running'); phaseEl.textContent = `${s.paired_count}/4`; }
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
  updateSpeedSlot('v1p', s.v1p, s.signs[1]);
  updateSpeedSlot('v2', s.v2, s.signs[2]);
  updateSpeedSlot('v2p', s.v2p, s.signs[3]);

  ['v1','v1p','v2','v2p'].forEach(w => {
    const btn = document.getElementById(`sign-${w}`);
    if (btn) btn.disabled = (s.phase === 'idle');
    const ovrBtn = document.getElementById(`ovrbtn-${w}`);
    if (ovrBtn) ovrBtn.disabled = (s.phase === 'idle');
  });

  const summary = document.getElementById('data-summary');
  if (summary) {
    const filled = [s.v1, s.v1p, s.v2, s.v2p].filter(v => v != null).length;
    summary.textContent = `${filled}/4`;
  }

  updateMomentum(s);
  updateEnergy(s);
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

function updateMomentum(s) {
  const elDetailBefore = document.getElementById('detail-before');
  const elPBefore = document.getElementById('p-before');
  const elDetailAfter = document.getElementById('detail-after');
  const elPAfter = document.getElementById('p-after');

  const m1 = s.m1_kg;
  const m2 = s.m2_kg;

  const sv1 = s.v1 != null ? s.v1 * s.signs[0] : null;
  const sv2 = s.v2 != null ? s.v2 * s.signs[2] : null;
  if (sv1 != null && sv2 != null) {
    if (typeof katex !== 'undefined') {
      const tex = `${m1.toFixed(3)} \\times ${sv1.toFixed(3)} + ${m2.toFixed(3)} \\times ${sv2.toFixed(3)}`;
      if (elDetailBefore) katex.render(tex, elDetailBefore, { displayMode: false, throwOnError: false });
    } else {
      if (elDetailBefore) elDetailBefore.textContent = `${m1.toFixed(3)} x ${sv1.toFixed(3)} + ${m2.toFixed(3)} x ${sv2.toFixed(3)}`;
    }
  } else {
    if (elDetailBefore) elDetailBefore.textContent = '--';
  }
  if (s.p_before != null) {
    if (elPBefore) elPBefore.textContent = s.p_before.toFixed(4);
  } else {
    if (elPBefore) elPBefore.textContent = '--';
  }

  const sv1p = s.v1p != null ? s.v1p * s.signs[1] : null;
  const sv2p = s.v2p != null ? s.v2p * s.signs[3] : null;
  if (sv1p != null && sv2p != null) {
    if (typeof katex !== 'undefined') {
      const tex = `${m1.toFixed(3)} \\times ${sv1p.toFixed(3)} + ${m2.toFixed(3)} \\times ${sv2p.toFixed(3)}`;
      if (elDetailAfter) katex.render(tex, elDetailAfter, { displayMode: false, throwOnError: false });
    } else {
      if (elDetailAfter) elDetailAfter.textContent = `${m1.toFixed(3)} x ${sv1p.toFixed(3)} + ${m2.toFixed(3)} x ${sv2p.toFixed(3)}`;
    }
  } else {
    if (elDetailAfter) elDetailAfter.textContent = '--';
  }
  if (s.p_after != null) {
    if (elPAfter) elPAfter.textContent = s.p_after.toFixed(4);
  } else {
    if (elPAfter) elPAfter.textContent = '--';
  }

  const card = document.getElementById('error-display');
  const msgEl = document.getElementById('error-msg');
  if (s.error_pct != null && s.p_before != null && s.p_after != null) {
    if (card) card.style.display = 'block';
    const err = s.error_pct;
    const pb = s.p_before;
    const pa = s.p_after;
    const maxP = Math.max(Math.abs(pb), Math.abs(pa), 0.001);

    const bvBefore = document.getElementById('bar-val-before');
    const bvAfter = document.getElementById('bar-val-after');
    if (bvBefore) bvBefore.textContent = pb.toFixed(3);
    if (bvAfter) bvAfter.textContent = pa.toFixed(3);

    const barBefore = document.getElementById('bar-before');
    const barAfter = document.getElementById('bar-after');
    if (barBefore) barBefore.style.width = `${(Math.abs(pb) / maxP * 100).toFixed(1)}%`;
    if (barAfter) barAfter.style.width = `${(Math.abs(pa) / maxP * 100).toFixed(1)}%`;

    let levelClass, barColor;
    if (err <= 5) {
      levelClass = 'msg-ok';
      barColor = 'var(--color-ok)';
    } else if (err <= 10) {
      levelClass = 'msg-warn';
      barColor = 'var(--color-warn)';
    } else {
      levelClass = 'msg-err';
      barColor = 'var(--color-error)';
    }

    if (msgEl) {
      msgEl.textContent = `|p前 - p后| / |p前| = ${err.toFixed(1)}%`;
      msgEl.className = `result-msg ${levelClass}`;
    }
    if (barBefore) barBefore.style.background = barColor;
    if (barAfter) barAfter.style.background = barColor;
  } else {
    if (card) card.style.display = 'none';
    if (msgEl) msgEl.textContent = '';
  }
}

function updateEnergy(s) {
  const elKeBefore = document.getElementById('ke-before');
  const elKeAfter = document.getElementById('ke-after');
  const elElasticityVal = document.getElementById('elasticity');
  const elElasticityTag = document.getElementById('elasticity-tag');
  const barKeBefore = document.getElementById('bar-ke-before');
  const barKeAfter = document.getElementById('bar-ke-after');

  if (s.ke_before != null && s.ke_before >= 0) {
    if (elKeBefore) elKeBefore.textContent = s.ke_before.toFixed(4) + ' J';
  } else {
    const hasV1 = s.v1 != null;
    const hasV2 = s.v2 != null;
    if (elKeBefore) elKeBefore.textContent = (hasV1 || hasV2) ? '等待配对' : '--';
  }

  if (s.ke_after != null && s.ke_after >= 0) {
    if (elKeAfter) elKeAfter.textContent = s.ke_after.toFixed(4) + ' J';
  } else {
    const hasV1p = s.v1p != null;
    const hasV2p = s.v2p != null;
    if (elKeAfter) elKeAfter.textContent = (hasV1p || hasV2p) ? '等待配对' : '--';
  }

  if (s.elasticity != null && s.elasticity >= 0) {
    const e = s.elasticity;
    if (elElasticityVal) elElasticityVal.textContent = e.toFixed(4);
    if (elElasticityTag) {
      if (e > 0.99) { elElasticityTag.textContent = '弹性'; elElasticityTag.style.color = 'var(--color-ok)'; }
      else if (e > 0.85) { elElasticityTag.textContent = '近似弹性'; elElasticityTag.style.color = 'var(--color-warn)'; }
      else { elElasticityTag.textContent = '非弹性'; elElasticityTag.style.color = 'var(--color-error)'; }
      elElasticityTag.style.background = 'var(--bg-elevated)';
    }
  } else {
    if (elElasticityVal) elElasticityVal.textContent = '--';
    if (elElasticityTag) {
      elElasticityTag.textContent = (s.ke_before != null || s.ke_after != null) ? '等待配对' : '--';
      elElasticityTag.style.color = 'var(--fg-muted)';
      elElasticityTag.style.background = 'var(--bg-elevated)';
    }
  }

  const maxKe = Math.max((s.ke_before || 0), (s.ke_after || 0), 0.001);
  const keColor = 'var(--color-ke)';
  if (barKeBefore) { barKeBefore.style.width = `${((s.ke_before || 0) / maxKe * 100).toFixed(1)}%`; barKeBefore.style.background = keColor; }
  if (barKeAfter) { barKeAfter.style.width = `${((s.ke_after || 0) / maxKe * 100).toFixed(1)}%`; barKeAfter.style.background = keColor; }

  const barKeBeforeVal = document.getElementById('bar-ke-before-val');
  const barKeAfterVal = document.getElementById('bar-ke-after-val');
  if (barKeBeforeVal) barKeBeforeVal.textContent = (s.ke_before != null) ? s.ke_before.toFixed(4) : '';
  if (barKeAfterVal) barKeAfterVal.textContent = (s.ke_after != null) ? s.ke_after.toFixed(4) : '';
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
  const r = await api('/api/momentum/start', { m1_g: m1, m2_g: m2 });
  if (r.ok) {
    document.getElementById('m1-input').disabled = true;
    document.getElementById('m2-input').disabled = true;
    if (r.state) updateUI(r.state);
    setFeedback(`m1=${m1}g, m2=${m2}g`);
  } else { setFeedback(r.msg || '失败', true); }
}

async function resetExperiment() {
  const r = await api('/api/momentum/reset');
  if (r.ok) {
    document.getElementById('m1-input').disabled = false;
    document.getElementById('m2-input').disabled = false;
    if (r.state) updateUI(r.state);
    setFeedback('已重置');
  } else { setFeedback(r.msg || '失败', true); }
}

async function toggleSign(which) {
  const r = await api('/api/momentum/sign', { which });
  if (r.ok && r.state) updateUI(r.state);
  else setFeedback(r.msg || '失败', true);
}

async function setOverride(which) {
  const input = document.getElementById(`ovr-${which}`);
  if (!input) return;
  const val = parseFloat(input.value);
  if (!val || val <= 0 || !isFinite(val)) { setFeedback('输入有效速度', true); return; }
  const r = await api('/api/momentum/set_speed', { which, speed_ms: val });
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

// ── KaTeX ─────────────────────────────────────────────────────────────

function renderStaticFormulas() {
  const formulas = [
    { id: 'eqn-before',       tex: 'm_1 v_1 + m_2 v_2' },
    { id: 'eqn-after',        tex: "m_1 v_1' + m_2 v_2'" },
    { id: 'eqn-ke-before',    tex: '\\frac{1}{2} m_1 v_1^2 + \\frac{1}{2} m_2 v_2^2' },
    { id: 'eqn-ke-after',     tex: "\\frac{1}{2} m_1 {v_1'}^2 + \\frac{1}{2} m_2 {v_2'}^2" },
    { id: 'eqn-elasticity-label', tex: '\\eta = KE_{\\text{后}} / KE_{\\text{前}} =' },
    { id: 'bar-label-before',     tex: 'p_{\\text{前}}' },
    { id: 'bar-label-after',      tex: 'p_{\\text{后}}' },
    { id: 'bar-label-ke-before',  tex: 'KE_{\\text{前}}' },
    { id: 'bar-label-ke-after',   tex: 'KE_{\\text{后}}' },
  ];
  if (typeof katex === 'undefined') {
    const fb = {
      'eqn-before': 'm1v1 + m2v2',
      'eqn-after': "m1v1' + m2v2'",
      'eqn-ke-before': '1/2 m1v1^2 + 1/2 m2v2^2',
      'eqn-ke-after': "1/2 m1v1'^2 + 1/2 m2v2'^2",
      'eqn-elasticity-label': 'n = KEafter / KEbefore =',
      'bar-label-before': 'p前',
      'bar-label-after': 'p后',
      'bar-label-ke-before': 'KE前',
      'bar-label-ke-after': 'KE后',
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
