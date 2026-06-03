// LightGate — perfectly inelastic collision experiment

function handleMessage(msg) {
  if (!msg || typeof msg !== 'object' || !msg.type) return;
  if (msg.type === 'init') return;
  if (msg.type === 'inelastic_state') updateUI(msg);
}

function updateUI(s) {
  const phaseEl = document.getElementById('phase-indicator');
  if (phaseEl) {
    phaseEl.className = 'phase-badge';
    if (s.phase === 'idle') { phaseEl.classList.add('phase-idle'); phaseEl.textContent = '未开始'; }
    else if (s.phase === 'running') { phaseEl.classList.add('phase-running'); phaseEl.textContent = `${s.paired_count}/3`; }
    else { phaseEl.classList.add('phase-complete'); phaseEl.textContent = '完成'; }
  }

  const btnStart = document.getElementById('btn-start');
  const btnReset = document.getElementById('btn-reset');
  if (btnStart) btnStart.disabled = (s.phase !== 'idle');
  if (btnReset) btnReset.disabled = (s.phase === 'idle');

  const ml1 = document.getElementById('mass-label-1');
  const mlSum = document.getElementById('mass-label-total');
  if (ml1) ml1.textContent = `${(s.m1_kg * 1000).toFixed(0)}g`;
  if (mlSum) mlSum.textContent = `${((s.m1_kg + s.m2_kg) * 1000).toFixed(0)}g`;

  updateSpeedSlot('v1', s.v1, s.signs[0]);
  updateSpeedSlot('va', s.v_after_a, s.signs[1]);
  updateSpeedSlot('vb', s.v_after_b, s.signs[2]);

  ['v1','va','vb'].forEach(w => {
    const btn = document.getElementById(`sign-${w}`);
    if (btn) btn.disabled = (s.phase === 'idle');
    const ovrBtn = document.getElementById(`ovrbtn-${w}`);
    if (ovrBtn) ovrBtn.disabled = (s.phase === 'idle');
  });

  const summary = document.getElementById('data-summary');
  if (summary) {
    const filled = [s.v1, s.v_after_a, s.v_after_b].filter(v => v != null).length;
    summary.textContent = `${filled}/3`;
  }

  updateVerification(s);
  updateLog(s.log);
}

function updateVerification(s) {
  // Momentum
  const elPBefore = document.getElementById('p-before');
  const elPAfter = document.getElementById('p-after');
  if (elPBefore) elPBefore.textContent = (s.p_before != null) ? s.p_before.toFixed(4) : '--';
  if (elPAfter) elPAfter.textContent = (s.p_after != null) ? s.p_after.toFixed(4) : '--';

  const card = document.getElementById('error-display');
  const msgEl = document.getElementById('error-msg');
  if (s.error_pct != null && s.p_before != null && s.p_after != null) {
    if (card) card.style.display = 'block';

    const pb = s.p_before;
    const pa = s.p_after;
    const maxP = Math.max(Math.abs(pb), Math.abs(pa), 0.001);

    const bvBefore = document.getElementById('bar-val-pb');
    const bvAfter = document.getElementById('bar-val-pa');
    if (bvBefore) bvBefore.textContent = pb.toFixed(3);
    if (bvAfter) bvAfter.textContent = pa.toFixed(3);

    const barBefore = document.getElementById('bar-pb');
    const barAfter = document.getElementById('bar-pa');
    if (barBefore) barBefore.style.width = `${(Math.abs(pb) / maxP * 100).toFixed(1)}%`;
    if (barAfter) barAfter.style.width = `${(Math.abs(pa) / maxP * 100).toFixed(1)}%`;

    let levelClass, barColor;
    if (s.error_pct <= 5) {
      levelClass = 'msg-ok'; barColor = 'var(--color-ok)';
    } else if (s.error_pct <= 10) {
      levelClass = 'msg-warn'; barColor = 'var(--color-warn)';
    } else {
      levelClass = 'msg-err'; barColor = 'var(--color-error)';
    }

    if (msgEl) {
      msgEl.textContent = `|p前 - p后| / |p前| = ${s.error_pct.toFixed(1)}%`;
      msgEl.className = `result-msg ${levelClass}`;
    }
    if (barBefore) barBefore.style.background = barColor;
    if (barAfter) barAfter.style.background = barColor;
  } else {
    if (card) card.style.display = 'none';
    if (msgEl) msgEl.textContent = '';
  }

  // KE
  const elKeBefore = document.getElementById('ke-before');
  const elKeAfter = document.getElementById('ke-after');
  if (elKeBefore) elKeBefore.textContent = (s.ke_before != null) ? s.ke_before.toFixed(4) + ' J' : '--';
  if (elKeAfter) elKeAfter.textContent = (s.ke_after != null) ? s.ke_after.toFixed(4) + ' J' : '--';

  // KE loss
  const keLossRow = document.getElementById('ke-loss-row');
  const elKeLoss = document.getElementById('ke-loss');
  const elKeLossTag = document.getElementById('ke-loss-tag');
  if (s.ke_loss_pct != null) {
    if (keLossRow) keLossRow.style.display = 'flex';
    if (elKeLoss) elKeLoss.textContent = s.ke_loss_pct.toFixed(1) + '%';
    if (elKeLossTag) {
      if (s.ke_loss_pct < 5) { elKeLossTag.textContent = '近似弹性'; elKeLossTag.style.color = 'var(--color-warn)'; }
      else { elKeLossTag.textContent = '非弹性'; elKeLossTag.style.color = 'var(--color-error)'; }
      elKeLossTag.style.background = 'var(--bg-elevated)';
    }
  } else {
    if (keLossRow) keLossRow.style.display = 'none';
  }

  // Consistency
  const consRow = document.getElementById('consistency-row');
  const elCons = document.getElementById('consistency');
  const elConsTag = document.getElementById('consistency-tag');
  if (s.consistency_pct != null) {
    if (consRow) consRow.style.display = 'flex';
    if (elCons) elCons.textContent = s.consistency_pct.toFixed(2) + '%';
    if (elConsTag) {
      if (s.consistency_pct < 2) { elConsTag.textContent = '一致'; elConsTag.style.color = 'var(--color-ok)'; }
      else if (s.consistency_pct < 5) { elConsTag.textContent = '可接受'; elConsTag.style.color = 'var(--color-warn)'; }
      else { elConsTag.textContent = '偏差较大'; elConsTag.style.color = 'var(--color-error)'; }
      elConsTag.style.background = 'var(--bg-elevated)';
    }
  } else {
    if (consRow) consRow.style.display = 'none';
  }
}

async function startExperiment() {
  const m1 = parseFloat(document.getElementById('m1-input').value);
  const m2 = parseFloat(document.getElementById('m2-input').value);
  if (!m1 || m1 <= 0 || !m2 || m2 <= 0) { setFeedback('质量需为正数', true); return; }
  const r = await api('/api/inelastic/start', { m1_g: m1, m2_g: m2 });
  if (r.ok) {
    document.getElementById('m1-input').disabled = true;
    document.getElementById('m2-input').disabled = true;
    if (r.state) updateUI(r.state);
    setFeedback(`m₁=${m1}g, m₂=${m2}g`);
  } else { setFeedback(r.msg || '失败', true); }
}

async function resetExperiment() {
  const r = await api('/api/inelastic/reset');
  if (r.ok) {
    document.getElementById('m1-input').disabled = false;
    document.getElementById('m2-input').disabled = false;
    if (r.state) updateUI(r.state);
    setFeedback('已重置');
  } else { setFeedback(r.msg || '失败', true); }
}

async function toggleSign(which) {
  const r = await api('/api/inelastic/sign', { which });
  if (r.ok && r.state) updateUI(r.state);
  else setFeedback(r.msg || '失败', true);
}

async function setOverride(which) {
  const input = document.getElementById(`ovr-${which}`);
  if (!input) return;
  const val = parseFloat(input.value);
  if (!val || val <= 0 || !isFinite(val)) { setFeedback('输入有效速度', true); return; }
  const r = await api('/api/inelastic/set_speed', { which, speed_ms: val });
  if (r.ok && r.state) {
    input.value = '';
    updateUI(r.state);
    setFeedback(`${which}=${val.toFixed(3)} m/s`);
  } else { setFeedback(r.msg || '失败', true); }
}

// ── KaTeX ────────────────────────────────────────────────────────

function renderStaticFormulas() {
  const formulas = [
    { id: 'eqn-before',       tex: 'm_1 v_1' },
    { id: 'eqn-after',        tex: '(m_1 + m_2) v\'' },
    { id: 'eqn-ke-before',    tex: '\\frac{1}{2} m_1 v_1^2' },
    { id: 'eqn-ke-after',     tex: '\\frac{1}{2} (m_1 + m_2) v\'^2' },
    { id: 'bar-label-pb',     tex: 'p_{\\text{前}}' },
    { id: 'bar-label-pa',     tex: 'p_{\\text{后}}' },
  ];
  if (typeof katex === 'undefined') {
    const fb = {
      'eqn-before': 'm1 v1',
      'eqn-after': '(m1+m2) v\'',
      'eqn-ke-before': '1/2 m1 v1^2',
      'eqn-ke-after': '1/2 (m1+m2) v\'^2',
      'bar-label-pb': 'p前',
      'bar-label-pa': 'p后',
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
  setWsMessageHandler(handleMessage);
  connectWS();
  document.getElementById('btn-start').addEventListener('click', startExperiment);
  document.getElementById('btn-reset').addEventListener('click', resetExperiment);
  document.querySelectorAll('[id^="sign-"]').forEach(btn => {
    const which = btn.id.replace('sign-', '');
    btn.addEventListener('click', () => toggleSign(which));
  });
  document.querySelectorAll('[id^="ovrbtn-"]').forEach(btn => {
    const which = btn.id.replace('ovrbtn-', '');
    btn.addEventListener('click', () => setOverride(which));
  });
});
window.addEventListener('beforeunload', cleanupWS);
