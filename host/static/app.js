// LightGate 前端逻辑
// WebSocket（server → client 推送）+ HTTP（client → server RPC）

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

async function readySample() {
  if (selectedGate === null || selectedGate === undefined) {
    showToast('请先选择光电门', true); return;
  }
  const h = parseFloat(document.getElementById('h-input').value);
  if (!h || h < 10) { showToast('请输入有效高度 (≥10mm)', true); return; }
  const gate = selectedGate;
  const r = await api('/api/cal/ready_sample', { gate, h_mm: h });
  if (r.ok) {
    document.getElementById('btn-ready').disabled = true;
    document.getElementById('btn-ready').textContent = '⏳ 等待物体通过...';
    showToast(`Gate ${gate} 就绪 h=${h}mm`);
  } else {
    showToast(r.msg || '请求失败', true);
  }
}

async function confirmSample() {
  const r = await api('/api/cal/confirm');
  if (r.ok) {
    hideLiveSample();
    addPendingRow();
    document.getElementById('point-count').textContent = r.count;
  } else {
    showToast(r.msg || '确认失败', true);
  }
}

async function discardSample() {
  const r = await api('/api/cal/discard');
  if (r.ok) {
    hideLiveSample();
    document.getElementById('point-count').textContent = r.count;
  } else {
    showToast(r.msg || '丢弃失败', true);
  }
}

async function runFit() {
  const r = await api('/api/cal/fit');
  if (r.ok) {
    showFitResult(r);
  } else {
    showToast(r.msg || '拟合失败', true);
  }
}

async function pushToESP32() {
  if (selectedGate === null) { showToast('请先选择要校准的门', true); return; }
  const r = await api('/api/cal/push', { gate: selectedGate });
  showToast(r.ok ? r.msg : (r.msg || '推送失败'), !r.ok);
}

async function saveLocal() {
  const r = await api('/api/cal/save_local');
  showToast(r.ok ? r.msg : (r.msg || '保存失败'), !r.ok);
}

async function exportRun() {
  const r = await api('/api/cal/export');
  if (r.ok) {
    showToast(`已导出 ${r.msg}`);
  } else {
    showToast(r.msg || '导出失败', true);
  }
}

function queryESP32() {
  api('/api/cal/query', { gate: null }).then(r => {
    if (r.ok) {
      showToast(`ESP32 校准: ${JSON.stringify(r.calibration)}`);
      for (const cal of r.calibration) {
        updateCalState(cal.gate, cal.l_eff_um, cal.tau_offset_ns);
      }
    } else {
      showToast(r.msg || '查询失败', true);
    }
  });
}

function loadRun(filename) {
  api('/api/cal/load_run', { path: filename }).then(r => {
    if (r.ok) {
      pendingCaptured = null;
      document.getElementById('step-gate').style.display = 'none';
      document.getElementById('step-collect').style.display = 'block';
      selectedGate = r.gate;
      document.getElementById('active-gate-label').textContent = `Gate ${r.gate}`;
      document.getElementById('point-count').textContent = r.points.length;

      const tbody = document.getElementById('points-body');
      tbody.innerHTML = '';
      for (const p of r.points) {
        const row = tbody.insertRow();
        const dtVal = p.dt_meas_us != null ? p.dt_meas_us : p.dt_us;
        const vMeas = p.v_meas_ms != null ? p.v_meas_ms.toFixed(3) : '--';
        const vTrue = p.v_true_ms != null ? p.v_true_ms.toFixed(3) : '--';
        const cells = [
          tbody.rows.length, p.h_mm,
          vMeas, vTrue,
          (dtVal != null ? dtVal.toFixed(1) : '--'), '--',
        ];
        cells.forEach(c => { const td = row.insertCell(); td.textContent = c; });
      }
      if (r.result) {
        showFitResult(r.result);
      } else {
        document.getElementById('step-results').style.display = 'none';
      }
      document.getElementById('btn-fit').disabled = (r.points.length < 2);
    } else {
      showToast(r.msg || '加载失败', true);
    }
  });
}

// ── 消息处理（仅来自 WebSocket 推送） ──────────────────────────────────
function handleMessage(msg) {
  if (!msg || typeof msg !== 'object' || !msg.type) {
    console.warn('WS received invalid message', msg);
    return;
  }
  switch (msg.type) {
    case 'init':
      handleInit(msg);
      break;
    case 'live_speed':
      updateSpeed(msg.gate, msg.speed_ms, msg.dt_us);
      break;
    case 'sample_captured':
      showCapturedSample(msg);
      break;
    case 'temp':
      updateTemp(msg.c);
      break;
    case 'rh':
      updateRh(msg.pct);
      break;
    case 'esp32_ack':
      updateCalState(msg.gate, msg.l_eff_um, msg.tau_offset_ns);
      break;
    default:
      console.log('unhandled msg:', msg);
  }
}

// ── 仪表盘 ─────────────────────────────────────────────────────────────
function setMqttStatus(status) {
  const el = document.getElementById('mqtt-status');
  if (!el) return;
  el.className = 'status-dot';
  if (status === 'connected') { el.classList.add('status-connected'); el.textContent = '已连接'; }
  else if (status === 'disconnected') { el.classList.add('status-disconnected'); el.textContent = '断开'; }
  else { el.classList.add('status-unknown'); el.textContent = '未知'; }
}

function updateSpeed(gate, speed_ms, dt_us) {
  const speedEl = document.getElementById(`speed-${gate}`);
  const dtEl = document.getElementById(`dt-${gate}`);
  if (speedEl) speedEl.textContent = speed_ms > 0 ? speed_ms.toFixed(2) : '--.--';
  if (dtEl) dtEl.textContent = dt_us;
}

function updateTemp(c) { const el = document.getElementById('temp'); if (el) el.textContent = c.toFixed(1); }
function updateRh(pct) { const el = document.getElementById('rh'); if (el) el.textContent = pct.toFixed(1); }

function updateCalState(gate, lEff, tau) {
  const lEl = document.getElementById(`cal-l-${gate}`);
  const tauEl = document.getElementById(`cal-tau-${gate}`);
  if (lEl) lEl.textContent = (lEff / 1000).toFixed(2);
  if (tauEl) tauEl.textContent = tau;
  // 显示两个门的校准状态（仅在具备 cal-status 元素的页面生效）
  const calStatus = document.getElementById('cal-status');
  if (!calStatus) return;
  const g0l = (document.getElementById('cal-l-0')?.textContent || '10.00');
  const g0t = (document.getElementById('cal-tau-0')?.textContent || '0');
  const g1l = (document.getElementById('cal-l-1')?.textContent || '10.00');
  const g1t = (document.getElementById('cal-tau-1')?.textContent || '0');
  calStatus.textContent =
    `Gate0: L=${g0l}mm τ=${g0t}ns  Gate1: L=${g1l}mm τ=${g1t}ns`;
}

function handleInit(msg) {
  if (msg.esp32_cal) {
    for (const [g, cal] of Object.entries(msg.esp32_cal)) {
      updateCalState(parseInt(g), cal.l_eff_um, cal.tau_offset_ns);
    }
  }
  const runList = document.getElementById('run-list');
  if (runList && msg.runs) {
    runList.innerHTML = '';
    for (const r of msg.runs) {
      const btn = document.createElement('button');
      btn.className = 'btn btn-sm';
      btn.textContent = r.replace('.json', '');
      btn.onclick = () => loadRun(r);
      runList.appendChild(btn);
    }
  }
}

// ── 校准页面 ──────────────────────────────────────────────────────────
let selectedGate = null;
let pendingCaptured = null;

function selectGate(gate) {
  selectedGate = gate;
  pendingCaptured = null;
  document.getElementById('active-gate-label').textContent = `Gate ${gate}`;
  document.getElementById('step-gate').style.display = 'none';
  document.getElementById('step-collect').style.display = 'block';
  // 重置数据收集 UI
  document.getElementById('points-body').innerHTML = '';
  document.getElementById('point-count').textContent = '0';
  document.getElementById('step-results').style.display = 'none';
  document.getElementById('live-sample').style.display = 'none';
  document.getElementById('btn-fit').disabled = true;
}

function showCapturedSample(msg) {
  const btnReady = document.getElementById('btn-ready');
  const liveSample = document.getElementById('live-sample');
  // 仅在 calibrate.html 页面有效，仪表盘安全跳过
  if (!btnReady || !liveSample) return;

  btnReady.disabled = false;
  btnReady.textContent = '🎯 就绪 - 等待物体通过';

  liveSample.style.display = 'block';
  const svMeas = document.getElementById('sv-meas');
  const svTrue = document.getElementById('sv-true');
  const svDt = document.getElementById('sv-dt');
  if (svMeas) svMeas.textContent = msg.v_meas_ms.toFixed(3);
  if (svTrue) svTrue.textContent = msg.v_true_ms.toFixed(3);
  if (svDt) svDt.textContent = msg.dt_us.toFixed(1);

  const dev = ((msg.v_meas_ms - msg.v_true_ms) / msg.v_true_ms * 100);
  const devEl = document.getElementById('sv-deviation');
  if (devEl) {
    devEl.textContent = `${dev >= 0 ? '+' : ''}${dev.toFixed(2)}%`;
    devEl.style.color = Math.abs(dev) < 5 ? '#7ee787' : '#f85149';
  }

  // 更新点计数（非确认提交前预览）
  const pointCount = document.getElementById('point-count');
  if (pointCount && msg.count) pointCount.textContent = msg.count;

  pendingCaptured = msg;
}

function addPendingRow() {
  if (!pendingCaptured) return;
  const tbody = document.getElementById('points-body');
  const row = tbody.insertRow();
  const cells = [
    tbody.rows.length,
    pendingCaptured.h_mm,
    pendingCaptured.v_meas_ms.toFixed(3),
    pendingCaptured.v_true_ms.toFixed(3),
    pendingCaptured.dt_us.toFixed(1),
    '--',
  ];
  cells.forEach(c => { const td = row.insertCell(); td.textContent = c; });
  document.getElementById('point-count').textContent = tbody.rows.length;
  // 启用拟合按钮
  document.getElementById('btn-fit').disabled = (tbody.rows.length < 2);
  pendingCaptured = null;
}

function hideLiveSample() {
  document.getElementById('live-sample').style.display = 'none';
}

// ── Chart（校准拟合残差图） ──────────────────────────────────────────
let fitChart = null;

function initFitChart() {
  const ctx = document.getElementById('fit-chart');
  if (!ctx) return;
  fitChart = new Chart(ctx, {
    type: 'scatter',
    data: {
      datasets: [
        { label: '数据点 (1/v_true, dt)', data: [], backgroundColor: '#58a6ff', pointRadius: 6 },
        { label: '拟合直线', data: [], borderColor: '#f0883e', type: 'line', fill: false, pointRadius: 0, borderWidth: 2 },
      ],
    },
    options: {
      responsive: true, maintainAspectRatio: false,
      scales: {
        x: { title: { display: true, text: '1 / v_true (s/m)' }, grid: { color: '#21262d' } },
        y: { title: { display: true, text: 'dt (μs)' }, grid: { color: '#21262d' } },
      },
      plugins: { legend: { labels: { color: '#c9d1d9' } } },
    },
  });
}

function showFitResult(r) {
  document.getElementById('step-results').style.display = 'block';
  document.getElementById('r-leff').textContent = (r.l_eff_um / 1000).toFixed(3);
  document.getElementById('r-tau').textContent = r.tau_offset_ns.toFixed(1);
  document.getElementById('r-rsq').textContent = r.r_squared.toFixed(4);

  // 更新残差
  const tbody = document.getElementById('points-body');
  if (tbody) {
    for (let i = 0; i < r.residuals_us.length && i < tbody.rows.length; i++) {
      const cell = tbody.rows[i].cells[5];
      if (cell) cell.textContent = r.residuals_us[i].toFixed(2);
    }
  }

  // 残差图
  if (fitChart && tbody) {
    const points = [];
    const linePoints = [];
    for (let i = 0; i < tbody.rows.length; i++) {
      const vTrue = parseFloat(tbody.rows[i].cells[3].textContent);
      const dt = parseFloat(tbody.rows[i].cells[4].textContent);
      if (isFinite(vTrue) && isFinite(dt) && vTrue > 0) {
        points.push({ x: 1 / vTrue, y: dt });
      }
    }
    if (points.length >= 2) {
      const xs = points.map(p => p.x);
      const xMin = Math.min(...xs) * 0.9;
      const xMax = Math.max(...xs) * 1.1;
      const T = r.tau_offset_ns / 1000;
      for (let i = 0; i < 20; i++) {
        const x = xMin + (xMax - xMin) * i / 19;
        linePoints.push({ x, y: r.l_eff_um * x + T });
      }
    }
    fitChart.data.datasets[0].data = points;
    fitChart.data.datasets[1].data = linePoints;
    fitChart.update();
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

  // Remove oldest if at cap
  while (container.children.length >= MAX_TOASTS) {
    container.firstChild.remove();
  }

  const el = document.createElement('div');
  el.textContent = msg;
  el.style.cssText = `padding:12px 20px;border-radius:6px;font-size:0.9rem;max-width:400px;
    background:${isError?'#b62324':'#238636'};color:#fff;border:1px solid ${isError?'#da3633':'#2ea043'}`;
  container.appendChild(el);
  setTimeout(() => el.remove(), 4000);
}

// ── 启动 ──────────────────────────────────────────────────────────────
window.addEventListener('DOMContentLoaded', () => {
  try { initFitChart(); } catch (e) { console.error('Chart init failed', e); }
  connectWS();
});
