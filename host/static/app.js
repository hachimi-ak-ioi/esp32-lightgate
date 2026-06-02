// LightGate — app (dashboard + calibration)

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

let currentGate = 0;
let pendingCaptured = null;
let capturedOnce = false;
let calFeedbackTimer = null;
let fitChart = null;
let dataMode = 'calibrate';

function handleMessage(msg) {
  if (!msg || typeof msg !== 'object' || !msg.type) return;
  if (msg.type === 'init') {
    // 用缓存值初始化校准显示
    const cal = msg.esp32_cal;
    if (cal) {
      for (const g of ['0', '1']) {
        const c = cal[g];
        if (!c) continue;
        const elL = document.getElementById(`cal-l-${g}`);
        const elTau = document.getElementById(`cal-tau-${g}`);
        if (elL) elL.textContent = (c.l_eff_um / 1000).toFixed(2);
        if (elTau) elTau.textContent = c.tau_offset_ns;
      }
      const cs = document.getElementById('cal-status');
      if (cs) {
        const l0 = document.getElementById('cal-l-0')?.textContent || '10.00';
        const t0 = document.getElementById('cal-tau-0')?.textContent || '0';
        const l1 = document.getElementById('cal-l-1')?.textContent || '10.00';
        const t1 = document.getElementById('cal-tau-1')?.textContent || '0';
        cs.textContent = `G0 L=${l0} τ=${t0}  G1 L=${l1} τ=${t1}`;
      }
    }
    return;
  }
  if (msg.type === 'sample_captured') {
    if (dataMode === 'calibrate' && pendingCaptured && !capturedOnce) {
      pendingCaptured.v_meas_ms = msg.v_meas_ms;
      pendingCaptured.dt_meas_us = msg.dt_us;
      capturedOnce = true;
      document.getElementById('sv-meas').textContent = msg.v_meas_ms.toFixed(3);
      document.getElementById('sv-dt').textContent = msg.dt_us?.toFixed(1) ?? '--';
      const dev = ((msg.v_meas_ms - msg.v_true_ms) / msg.v_true_ms * 100);
      document.getElementById('sv-deviation').textContent = dev.toFixed(1) + '%';
    }
    return;
  }
  if (msg.type === 'live_speed') {
    updateDashboard(msg);
    if (dataMode === 'calibrate' && currentGate != null &&
        msg.gate === currentGate && pendingCaptured && !capturedOnce) {
      pendingCaptured.v_meas_ms = msg.speed_ms;
      pendingCaptured.dt_meas_us = msg.dt_us;
      capturedOnce = true;
      document.getElementById('sv-meas').textContent = msg.speed_ms.toFixed(3);
      document.getElementById('sv-dt').textContent = msg.dt_us?.toFixed(1) ?? '--';
      const dev = ((msg.speed_ms - pendingCaptured.v_true_ms) / pendingCaptured.v_true_ms * 100);
      document.getElementById('sv-deviation').textContent = dev.toFixed(1) + '%';
    }
    return;
  }
  if (msg.type === 'temp' || msg.type === 'rh') {
    updateDashboard(msg);
    return;
  }
  if (msg.type === 'esp32_ack' || msg.type === 'cal_state') {
    updateCalStatus(msg);
    return;
  }
}

function setMqttStatus(status) {
  const el = document.getElementById('mqtt-status');
  if (!el) return;
  el.className = 'status-dot';
  if (status === 'connected') { el.classList.add('status-connected'); el.textContent = '已连接'; }
  else if (status === 'disconnected') { el.classList.add('status-disconnected'); el.textContent = '断开'; }
  else { el.classList.add('status-unknown'); el.textContent = '连接中'; }
}

function updateDashboard(msg) {
  if (msg.type === 'live_speed') {
    const g = msg.gate;
    const speedEl = document.getElementById(`speed-${g}`);
    const dtEl = document.getElementById(`dt-${g}`);
    if (speedEl) speedEl.textContent = msg.speed_ms?.toFixed(2) ?? '--';
    if (dtEl) dtEl.textContent = msg.dt_us?.toFixed(0) ?? '--';
  } else if (msg.type === 'temp') {
    const tempEl = document.getElementById('temp');
    if (tempEl) tempEl.textContent = msg.c?.toFixed(1) ?? '--';
  } else if (msg.type === 'rh') {
    const rhEl = document.getElementById('rh');
    if (rhEl) rhEl.textContent = msg.pct?.toFixed(1) ?? '--';
  }
}

function updateCalStatus(msg) {
  const gate = msg.gate;
  if (gate == null) return;
  const l = msg.l_eff_um / 1000;
  const tau = msg.tau_offset_ns;
  const elL = document.getElementById(`cal-l-${gate}`);
  const elTau = document.getElementById(`cal-tau-${gate}`);
  if (elL) elL.textContent = l.toFixed(2);
  if (elTau) elTau.textContent = tau;

  const calStatus = document.getElementById('cal-status');
  if (calStatus) {
    const l0 = (document.getElementById('cal-l-0')?.textContent) || '10.00';
    const t0 = (document.getElementById('cal-tau-0')?.textContent) || '0';
    const l1 = (document.getElementById('cal-l-1')?.textContent) || '10.00';
    const t1 = (document.getElementById('cal-tau-1')?.textContent) || '0';
    calStatus.textContent = `G0 L=${l0} τ=${t0}  G1 L=${l1} τ=${t1}`;
  }
}

function queryESP32() {
  api('/api/cal/query', {}).then(r => {
    if (r.ok && r.calibration) {
      r.calibration.forEach(c => {
        const elL = document.getElementById(`cal-l-${c.gate}`);
        const elTau = document.getElementById(`cal-tau-${c.gate}`);
        if (elL) elL.textContent = (c.l_eff_um / 1000).toFixed(2);
        if (elTau) elTau.textContent = c.tau_offset_ns;
      });
      setCalFeedback(`已查询 (${r.calibration.length} 门)`);
    } else {
      setCalFeedback('查询失败', true);
    }
  });
  setCalFeedback('查询中...');
}
function setCalFeedback(text, isError) {
  const el = document.getElementById('cal-status');
  if (!el) return;
  if (calFeedbackTimer) clearTimeout(calFeedbackTimer);
  el.textContent = text;
  if (isError) el.style.color = 'var(--color-error)';
  else el.style.color = 'var(--fg-primary)';
  calFeedbackTimer = setTimeout(() => {
    el.style.color = '';
    const l0 = document.getElementById('cal-l-0');
    const l1 = document.getElementById('cal-l-1');
    if (l0 && l1) {
      el.textContent = `G0 L=${l0.textContent} τ=${document.getElementById('cal-tau-0').textContent}  G1 L=${l1.textContent} τ=${document.getElementById('cal-tau-1').textContent}`;
    } else {
      el.textContent = text;
    }
  }, 3000);
}

// ── Calibration UI ────────────────────────────────────────────────────

function selectGate(g) {
  currentGate = g;
  document.getElementById('step-gate').style.display = 'none';
  document.getElementById('step-collect').style.display = 'block';
  document.getElementById('active-gate-label').textContent = `Gate ${g}`;
}

async function readySample() {
  const h = parseFloat(document.getElementById('h-input').value);
  if (!h || h <= 0) return;
  const r = await api('/api/cal/ready_sample', { gate: currentGate, h_mm: h });
  if (!r.ok) { setCalFeedback(r.msg || '失败', true); return; }
  const g = 9.80665;
  const vTrue = Math.sqrt(2 * g * h / 1000);
  pendingCaptured = { h_mm: h, v_true_ms: vTrue, v_meas_ms: null, dt_meas_us: null };
  capturedOnce = false;
  document.getElementById('sv-true').textContent = vTrue.toFixed(3);
  document.getElementById('sv-meas').textContent = '等待...';
  document.getElementById('sv-dt').textContent = '--';
  document.getElementById('sv-deviation').textContent = '--';
  document.getElementById('live-sample').style.display = 'block';
}

async function confirmSample() {
  if (!pendingCaptured) return;
  const r = await api('/api/cal/confirm', {});
  document.getElementById('live-sample').style.display = 'none';
  if (r.ok) {
    addPointToTable({
      h_mm: pendingCaptured.h_mm,
      v_true_ms: pendingCaptured.v_true_ms,
      v_meas_ms: pendingCaptured.v_meas_ms || 0,
      dt_meas_us: pendingCaptured.dt_meas_us || 0,
    });
  }
  pendingCaptured = null;
  const count = document.querySelectorAll('#points-body tr').length;
  document.getElementById('btn-fit').disabled = count < 2;
}

function addPointToTable(p) {
  const tbody = document.getElementById('points-body');
  const row = tbody.insertRow();
  const idx = tbody.rows.length;
  row.innerHTML = `<td>${idx}</td><td>${p.h_mm.toFixed(0)}</td><td>${p.v_meas_ms.toFixed(3)}</td><td>${p.v_true_ms.toFixed(3)}</td><td>${p.dt_meas_us.toFixed(1)}</td><td>--</td>`;
  document.getElementById('point-count').textContent = idx;
}

function discardSample() {
  document.getElementById('live-sample').style.display = 'none';
  pendingCaptured = null;
}

async function runFit() {
  const r = await api('/api/cal/fit', {});
  if (!r.ok) { setCalFeedback(r.msg || '拟合失败', true); return; }

  document.getElementById('step-collect').style.display = 'none';
  document.getElementById('step-results').style.display = 'block';

  document.getElementById('r-leff').textContent = (r.l_eff_um / 1000).toFixed(3);
  document.getElementById('r-tau').textContent = r.tau_offset_ns.toFixed(1);
  document.getElementById('r-rsq').textContent = r.r_squared.toFixed(5);

  // 更新表格中的残差
  const residuals = r.residuals_us || [];
  const rows = document.querySelectorAll('#points-body tr');
  rows.forEach((row, i) => {
    const cells = row.querySelectorAll('td');
    if (cells.length >= 6 && i < residuals.length) {
      cells[5].textContent = residuals[i].toFixed(2);
    }
  });

  // 重绘图表 — 读取表格中 v_true_ms, dt_meas_us
  const chartData = [];
  rows.forEach(row => {
    const c = row.querySelectorAll('td');
    if (c.length >= 5) chartData.push({
      v_true_ms: parseFloat(c[3].textContent),
      dt_meas_us: parseFloat(c[4].textContent),
    });
  });
  drawFitChart(chartData, r);
}

function drawFitChart(points, result) {
  if (fitChart) fitChart.destroy();
  const ctx = document.getElementById('fit-chart')?.getContext('2d');
  if (!ctx || points.length < 2) return;

  const pts = points.map(p => ({
    x: 1 / p.v_true_ms,
    y: p.dt_meas_us,
  }));

  const xs = pts.map(p => p.x);
  const xMin = Math.min(...xs);
  const xMax = Math.max(...xs);
  const lEff = result.l_eff_um;
  const tauUs = (result.tau_offset_ns || 0) / 1000;
  const lineData = [
    { x: xMin, y: lEff * xMin + tauUs },
    { x: xMax, y: lEff * xMax + tauUs },
  ];

  fitChart = new Chart(ctx, {
    type: 'scatter',
    data: {
      datasets: [
        {
          label: '数据点',
          data: pts,
          backgroundColor: '#6e95c4',
          pointRadius: 5,
        },
        {
          label: '拟合',
          data: lineData,
          type: 'line',
          borderColor: '#c4704a',
          borderWidth: 2,
          pointRadius: 0,
          fill: false,
          showLine: true,
        },
      ],
    },
    options: {
      responsive: true,
      plugins: { legend: { display: false } },
      scales: {
        x: { title: { display: true, text: '1 / v_true (s/m)', color: '#9ba0ab' },
             grid: { color: '#292c33' }, ticks: { color: '#616671' } },
        y: { title: { display: true, text: 'dt (μs)', color: '#9ba0ab' },
             grid: { color: '#292c33' }, ticks: { color: '#616671' } },
      },
    },
  });
}

async function pushToESP32() {
  const r = await api('/api/cal/push', { gate: currentGate });
  if (r.ok) { setCalFeedback('已推送'); }
  else { setCalFeedback('推送失败', true); }
}

async function saveLocal() {
  const r = await api('/api/cal/save_local', {});
  if (r.ok) { setCalFeedback('已保存'); }
  else { setCalFeedback('保存失败', true); }
}

async function exportRun() {
  const r = await api('/api/cal/export', {});
  if (r.ok && r.msg) {
    const a = document.createElement('a');
    a.href = `/api/runs/${r.msg}`;
    a.download = r.msg;
    a.click();
  }
}

function initFitChart() {
  // chart is initialized on demand in runFit
}

// ── KaTeX ─────────────────────────────────────────────────────────────

function renderCalFormulas() {
  const formulas = [
    { id: 'sv-true-label',     tex: 'v_{\\text{true}} = \\sqrt{2gh}' },
    { id: 'cal-formula-model', tex: '\\text{dt} = L_{\\text{eff}} / v_{\\text{true}} + \\tau_{\\text{offset}}' },
  ];
  if (typeof katex === 'undefined') {
    for (const { id } of formulas) {
      const el = document.getElementById(id);
      if (el) el.textContent = id === 'sv-true-label' ? 'v_true = √(2gh)' : 'dt = L_eff / v + τ';
    }
    return;
  }
  for (const { id, tex } of formulas) {
    const el = document.getElementById(id);
    if (el) katex.render(tex, el, { displayMode: false, throwOnError: false });
  }
}

// ── Run history ───────────────────────────────────────────────────────

async function loadRunHistory() {
  const container = document.getElementById('run-list');
  if (!container) return;
  try {
    const r = await fetch('/api/runs').then(r => r.json());
    const runs = r.runs || [];
    if (runs.length === 0) {
      container.innerHTML = '<span style="color:var(--fg-muted);font-size:0.82rem">--</span>';
      return;
    }
    container.innerHTML = '';
    for (const run of runs.slice().reverse().slice(0, 20)) {
      const el = document.createElement('button');
      el.className = 'btn btn-sm';
      const label = run.filename || run;
      el.textContent = typeof label === 'string' ? label.replace(/^.*\//, '').replace(/\.json$/, '') : label;
      el.onclick = () => api('/api/cal/load_run', { path: run.filename || run }).then(r => {
        if (!r.ok || !r.result) {
          setCalFeedback(r.msg || '加载失败', true);
          return;
        }
        setCalFeedback('已加载');
        document.getElementById('r-leff').textContent = (r.result.l_eff_um / 1000).toFixed(3);
        document.getElementById('r-tau').textContent = r.result.tau_offset_ns.toFixed(1);
        document.getElementById('r-rsq').textContent = r.result.r_squared.toFixed(5);

        const tbody = document.getElementById('points-body');
        tbody.innerHTML = '';
        const pts = r.points || [];
        const residuals = r.result.residuals_us || [];
        pts.forEach((p, i) => {
          const row = tbody.insertRow();
          row.innerHTML = [
            `<td>${i + 1}</td>`,
            `<td>${p.h_mm.toFixed(0)}</td>`,
            `<td>${(p.v_meas_ms || 0).toFixed(3)}</td>`,
            `<td>${p.v_true_ms.toFixed(3)}</td>`,
            `<td>${(p.dt_meas_us || 0).toFixed(1)}</td>`,
            `<td>${i < residuals.length ? residuals[i].toFixed(2) : '--'}</td>`,
          ].join('');
        });
        document.getElementById('point-count').textContent = pts.length;
        document.getElementById('step-collect').style.display = 'none';
        document.getElementById('step-results').style.display = 'block';

        if (fitChart) fitChart.destroy();
        drawFitChart(pts, r.result);
      });
      container.appendChild(el);
    }
  } catch (_) {
    container.innerHTML = '<span style="color:var(--color-error);font-size:0.82rem">加载失败</span>';
  }
}

window.addEventListener('DOMContentLoaded', () => {
  renderCalFormulas();
  initFitChart();
  loadRunHistory();
  connectWS();
});
window.addEventListener('beforeunload', cleanupWS);
