// LightGate — pendulum g-measurement experiment

// ── Chart.js ───────────────────────────────────────────────────────────

let chart = null;

function drawChart(points, fit) {
  const canvas = document.getElementById('pendulum-chart');
  if (!canvas) return;
  const ctx = canvas.getContext('2d');

  if (chart) chart.destroy();

  const yVals = points.map(p => p.y);
  const yMin = Math.min(...yVals) * 0.9;
  const yMax = Math.max(...yVals) * 1.1;
  const fyMin = fit.slope * yMin + fit.intercept;
  const fyMax = fit.slope * yMax + fit.intercept;

  chart = new Chart(ctx, {
    type: 'scatter',
    data: {
      datasets: [
        {
          label: '数据点',
          data: points.map(p => ({ x: p.y, y: p.x })),
          backgroundColor: 'var(--accent)',
          pointRadius: 5,
        },
        {
          label: `拟合 X=${fit.slope.toExponential(2)}Y+${fit.intercept.toExponential(2)}`,
          data: [{ x: yMin, y: fyMin }, { x: yMax, y: fyMax }],
          type: 'line',
          borderColor: 'var(--color-speed)',
          borderWidth: 1.5,
          pointRadius: 0,
          fill: false,
        },
      ],
    },
    options: {
      responsive: true,
      maintainAspectRatio: false,
      scales: {
        x: { title: { display: true, text: 'Y' }, grid: { color: 'rgba(255,255,255,0.05)' } },
        y: { title: { display: true, text: 'X' }, grid: { color: 'rgba(255,255,255,0.05)' } },
      },
      plugins: { legend: { labels: { color: 'var(--fg-muted)' } } },
    },
  });
}

// ── WS message handler ─────────────────────────────────────────────────

function handleMessage(msg) {
  if (!msg || typeof msg !== 'object' || !msg.type) return;
  if (msg.type === 'init') return;
  if (msg.type === 'pendulum_state') updateUI(msg);
}

// ── UI update ──────────────────────────────────────────────────────────

function updateUI(s) {
  // Phase indicator
  const pi = document.getElementById('phase-indicator');
  if (pi) {
    const labels = { idle: '未开始', ready: '就绪', captured: '已捕获' };
    pi.textContent = labels[s.phase] || s.phase;
    pi.className = 'phase-badge';
    if (s.phase === 'ready') pi.classList.add('phase-running');
    else if (s.phase === 'captured') pi.classList.add('phase-complete');
    else pi.classList.add('phase-idle');
  }

  // Capture preview
  const preview = document.getElementById('capture-preview');
  const btnReady = document.getElementById('btn-ready');
  const btnConfirm = document.getElementById('btn-confirm');
  const btnDiscard = document.getElementById('btn-discard');

  if (s.phase === 'captured' && s.pending_point) {
    if (preview) preview.style.display = 'block';
    if (btnReady) btnReady.disabled = true;
    if (btnConfirm) btnConfirm.disabled = false;
    if (btnDiscard) btnDiscard.disabled = false;
    const p = s.pending_point;
    const info = document.getElementById('preview-info');
    if (info) {
      info.textContent = `θ=${p.theta_deg.toFixed(1)}deg, v=${p.v_meas_ms.toFixed(3)}m/s, corr=${p.v_corrected_ms.toFixed(3)}m/s, X=${p.x.toExponential(3)}, Y=${p.y.toExponential(3)}`;
    }
  } else {
    if (preview) preview.style.display = 'none';
    if (btnReady) btnReady.disabled = (s.phase !== 'idle');
    if (btnConfirm) btnConfirm.disabled = true;
    if (btnDiscard) btnDiscard.disabled = true;
  }

  // Data table
  const tbody = document.getElementById('data-table');
  if (tbody && s.points) {
    const residuals = s.last_fit?.residuals || [];
    tbody.innerHTML = s.points.map((p, i) => {
      const r = residuals[i];
      let rCell;
      if (r !== undefined) {
        const outlier = Math.abs(r) > 3 * stdDev(residuals);
        rCell = `<td class="${outlier ? 'outlier' : ''}">${r.toExponential(2)}</td>`;
      } else {
        rCell = '<td>--</td>';
      }
      return `<tr>
        <td>${i + 1}</td>
        <td>${p.theta_deg.toFixed(1)}</td>
        <td>${p.v_meas_ms.toFixed(3)}</td>
        <td>${p.v_corrected_ms.toFixed(3)}</td>
        <td>${p.x.toExponential(4)}</td>
        <td>${p.y.toExponential(4)}</td>
        ${rCell}
      </tr>`;
    }).join('');
  }

  // Fit button
  const btnFit = document.getElementById('btn-fit');
  if (btnFit) {
    const n = s.points ? s.points.length : 0;
    btnFit.disabled = (n < 2);
    btnFit.textContent = n >= 2 ? `拟合计算 g (${n} 点)` : '拟合计算 g';
  }

  // Fit result
  if (s.last_fit) {
    const section = document.getElementById('fit-section');
    if (section) section.style.display = 'block';
    const f = s.last_fit;
    const grid = document.getElementById('fit-grid');
    if (grid) {
      grid.innerHTML = `
      <div class="result-item">
        <span class="result-label">斜率 k/m</span>
        <span class="result-value">${f.slope.toExponential(4)}</span>
      </div>
      <div class="result-item">
        <span class="result-label">截距 1/g</span>
        <span class="result-value">${f.intercept.toExponential(4)}</span>
      </div>
      <div class="result-item">
        <span class="result-label">g (m/s²)</span>
        <span class="result-value">${f.g_ms2.toFixed(5)}</span>
      </div>
      <div class="result-item">
        <span class="result-label">vs 9.80665</span>
        <span class="result-value">${f.g_error_pct.toFixed(4)}%</span>
        <span class="result-unit">相对误差</span>
      </div>
      <div class="result-item">
        <span class="result-label">R²</span>
        <span class="result-value">${f.r_squared.toFixed(6)}</span>
      </div>
      <div class="result-item">
        <span class="result-label">异常值</span>
        <span class="result-value">${f.outlier_indices.length || 0}</span>
        <span class="result-unit">个 (3σ)</span>
      </div>
    `;
    }
    const diag = document.getElementById('fit-diagnostics');
    if (diag) {
      diag.textContent = '';
      if (f.warning) diag.textContent += '⚠ ' + f.warning + ' ';
      if (f.diagnostics) diag.textContent += f.diagnostics;
    }

    drawChart(s.points, f);
  }

  // Log
  if (s.log) updateLog(s.log);
}

// ── API calls ──────────────────────────────────────────────────────────

async function configure() {
  const gate = parseInt(document.getElementById('gate-select').value);
  const lFlag = parseFloat(document.getElementById('l-flag').value);
  const l = parseFloat(document.getElementById('l-m').value);
  const rsp = await api('/api/pendulum/configure', { gate, l_flag: lFlag, l_m: l });
  if (rsp.ok) {
    setFeedback('配置已应用');
    if (rsp.state) updateUI(rsp.state);
  } else {
    setFeedback(rsp.msg || '失败', true);
  }
}

async function readySample() {
  const theta = parseFloat(document.getElementById('theta-deg').value);
  if (isNaN(theta) || theta <= 0 || theta > 90) {
    setFeedback('角度应在 (0, 90] 度范围内', true);
    return;
  }
  const rsp = await api('/api/pendulum/ready_sample', { theta_deg: theta });
  if (rsp.ok) {
    setFeedback(`就绪: 等待摆球通过 Gate (θ=${theta}deg)`);
    if (rsp.state) updateUI(rsp.state);
    const btn = document.getElementById('btn-ready');
    if (btn) btn.disabled = true;
  } else {
    setFeedback(rsp.msg || '失败', true);
  }
}

async function confirmSample() {
  const rsp = await api('/api/pendulum/confirm', null);
  if (rsp.ok) {
    setFeedback('已确认');
    if (rsp.state) updateUI(rsp.state);
    const btn = document.getElementById('btn-ready');
    if (btn) btn.disabled = false;
  } else {
    setFeedback(rsp.msg || '失败', true);
  }
}

async function discardSample() {
  const rsp = await api('/api/pendulum/discard', null);
  if (rsp.ok) {
    setFeedback('已丢弃');
    if (rsp.state) updateUI(rsp.state);
    const btn = document.getElementById('btn-ready');
    if (btn) btn.disabled = false;
  } else {
    setFeedback(rsp.msg || '失败', true);
  }
}

async function runFit() {
  const rsp = await api('/api/pendulum/fit', null);
  if (rsp.ok) {
    if (rsp.state) updateUI(rsp.state);
  } else {
    setFeedback(rsp.msg || '失败', true);
  }
}

async function resetExperiment() {
  const rsp = await api('/api/pendulum/reset', null);
  if (rsp.ok) {
    if (chart) { chart.destroy(); chart = null; }
    const section = document.getElementById('fit-section');
    if (section) section.style.display = 'none';
    const btn = document.getElementById('btn-ready');
    if (btn) btn.disabled = false;
    if (rsp.state) updateUI(rsp.state);
    setFeedback('已重置');
  } else {
    setFeedback(rsp.msg || '失败', true);
  }
}

// ── KaTeX ──────────────────────────────────────────────────────────────

function renderStaticFormulas() {
  const el = document.getElementById('equation-katex');
  if (el && window.katex) {
    try {
      katex.render('X = \\frac{k}{m} Y + \\frac{1}{g}', el, { throwOnError: false });
    } catch (_) { el.textContent = 'X = (k/m)Y + 1/g'; }
  }
}

// ── Helpers ────────────────────────────────────────────────────────────

function stdDev(arr) {
  if (arr.length < 2) return 0;
  const m = arr.reduce((a, b) => a + b, 0) / arr.length;
  return Math.sqrt(arr.reduce((a, b) => a + (b - m) ** 2, 0) / (arr.length - 1));
}

// ── Init ───────────────────────────────────────────────────────────────

window.addEventListener('DOMContentLoaded', () => {
  setWsMessageHandler(handleMessage);
  connectWS();

  const btnConfigure = document.getElementById('btn-configure');
  if (btnConfigure) btnConfigure.addEventListener('click', configure);
  const btnReady = document.getElementById('btn-ready');
  if (btnReady) btnReady.addEventListener('click', readySample);
  const btnConfirm = document.getElementById('btn-confirm');
  if (btnConfirm) btnConfirm.addEventListener('click', confirmSample);
  const btnDiscard = document.getElementById('btn-discard');
  if (btnDiscard) btnDiscard.addEventListener('click', discardSample);
  const btnFit = document.getElementById('btn-fit');
  if (btnFit) btnFit.addEventListener('click', runFit);
  const btnReset = document.getElementById('btn-reset');
  if (btnReset) btnReset.addEventListener('click', resetExperiment);

  renderStaticFormulas();
});

window.addEventListener('beforeunload', cleanupWS);