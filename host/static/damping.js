// LightGate — damping decay experiment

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

// ── Chart.js ────────────────────────────────────────────────────────

let chart = null;

function initChart() {
  const ctx = document.getElementById('speed-chart');
  if (!ctx) return;
  if (chart) chart.destroy();
  chart = new Chart(ctx, {
    type: 'scatter',
    data: {
      datasets: [{
        label: 'Gate 0',
        data: [],
        borderColor: '#4a9eff',
        backgroundColor: '#4a9eff',
        showLine: false,
        pointRadius: 5,
        pointHoverRadius: 7,
      }, {
        label: 'Gate 1',
        data: [],
        borderColor: '#ff6b6b',
        backgroundColor: '#ff6b6b',
        showLine: false,
        pointRadius: 5,
        pointHoverRadius: 7,
      }, {
        label: '',
        data: [],
        borderColor: 'var(--fg-muted)',
        borderWidth: 1,
        showLine: true,
        pointRadius: 0,
        order: 1,
      }],
    },
    options: {
      responsive: true,
      maintainAspectRatio: false,
      animation: { duration: 150 },
      scales: {
        x: {
          title: { display: true, text: 'pass #' },
          type: 'linear',
          ticks: { stepSize: 1 },
        },
        y: {
          title: { display: true, text: '速度 (m/s)' },
          beginAtZero: true,
        },
      },
      plugins: {
        legend: { display: true, position: 'top' },
        tooltip: {
          callbacks: {
            label: (ctx) => {
              const p = ctx.raw;
              return `${p.datasetLabel}: ${p.y.toFixed(3)} m/s (pass #${p.x})`;
            },
          },
        },
      },
    },
  });
}

function updateChart(passes) {
  if (!passes || passes.length === 0) return;
  if (!chart) initChart();

  const g0 = [];
  const g1 = [];
  const all = [];

  for (let i = 0; i < passes.length; i++) {
    const p = passes[i];
    const signedSpeed = p.speed * p.dir;
    const pt = { x: i, y: signedSpeed, datasetLabel: '' };
    if (p.gate === 0) {
      pt.datasetLabel = 'Gate 0';
      g0.push(pt);
    } else {
      pt.datasetLabel = 'Gate 1';
      g1.push(pt);
    }
    all.push(pt);
  }

  chart.data.datasets[0].data = g0;
  chart.data.datasets[1].data = g1;
  chart.data.datasets[2].data = all;
  chart.update('none');
}

// ── UI updates ──────────────────────────────────────────────────────

function handleMessage(msg) {
  if (!msg || typeof msg !== 'object' || !msg.type) return;
  if (msg.type === 'init') return;
  if (msg.type === 'damping_state') updateUI(msg);
}

function updateUI(s) {
  // Phase badge
  const phaseEl = document.getElementById('phase-indicator');
  if (phaseEl) {
    phaseEl.className = 'phase-badge';
    if (s.phase === 'idle') { phaseEl.classList.add('phase-idle'); phaseEl.textContent = '未开始'; }
    else if (s.phase === 'running') { phaseEl.classList.add('phase-running'); phaseEl.textContent = s.paired_count + ' 次'; }
    else { phaseEl.classList.add('phase-complete'); phaseEl.textContent = '已停止 (' + s.paired_count + ' 次)'; }
  }

  // Buttons
  const btnStart = document.getElementById('btn-start');
  const btnStop = document.getElementById('btn-stop');
  const btnReset = document.getElementById('btn-reset');
  const btnFlip = document.getElementById('btn-flip');
  if (btnStart) btnStart.disabled = (s.phase !== 'idle');
  if (btnStop) btnStop.disabled = (s.phase !== 'running');
  if (btnReset) btnReset.disabled = (s.phase === 'idle');
  if (btnFlip) btnFlip.disabled = (s.phase === 'idle');

  // Mass input
  const m1Input = document.getElementById('m1-input');
  if (m1Input) m1Input.disabled = (s.phase !== 'idle');

  // Chart
  if (s.passes && s.passes.length > 0) {
    document.getElementById('chart-card').style.display = '';
    document.getElementById('bounce-card').style.display = '';
    document.getElementById('pass-card').style.display = '';
    document.getElementById('data-summary').textContent = s.passes.length + ' 次通过';
    updateChart(s.passes);
  }

  // Restitution
  const elLeft = document.getElementById('e-left');
  const elRight = document.getElementById('e-right');
  const elOverall = document.getElementById('e-overall');
  if (elLeft) elLeft.textContent = (s.restitution_left != null) ? s.restitution_left.toFixed(4) : '--';
  if (elRight) elRight.textContent = (s.restitution_right != null) ? s.restitution_right.toFixed(4) : '--';
  if (elOverall) elOverall.textContent = (s.restitution_overall != null) ? s.restitution_overall.toFixed(4) : '--';

  // Bounce table
  updateBounceTable(s);

  // Pass table
  updatePassTable(s);

  // Log
  updateLog(s.log);
}

function updateBounceTable(s) {
  const body = document.getElementById('bounce-body');
  if (!body) return;
  body.innerHTML = '';
  if (!s.bounces || s.bounces.length === 0) {
    body.innerHTML = '<tr><td colspan="5" class="muted">尚无反弹数据</td></tr>';
    return;
  }
  for (const b of s.bounces) {
    const tr = document.createElement('tr');
    const passBefore = (s.passes && s.passes[b.pass_before]) ? s.passes[b.pass_before] : null;
    const passAfter = (s.passes && s.passes[b.pass_after]) ? s.passes[b.pass_after] : null;
    const vBefore = passBefore ? passBefore.speed.toFixed(3) : '--';
    const vAfter = passAfter ? passAfter.speed.toFixed(3) : '--';
    tr.innerHTML = `<td>${b.label}</td><td>${b.label}</td><td>${vBefore}</td><td>${vAfter}</td><td>${b.restitution.toFixed(4)}</td>`;
    body.appendChild(tr);
  }
}

function updatePassTable(s) {
  const body = document.getElementById('pass-body');
  if (!body) return;
  body.innerHTML = '';
  if (!s.passes || s.passes.length === 0) {
    body.innerHTML = '<tr><td colspan="4" class="muted">无通过记录</td></tr>';
    return;
  }
  for (let i = 0; i < s.passes.length; i++) {
    const p = s.passes[i];
    const tr = document.createElement('tr');
    const dirStr = p.dir > 0 ? '→' : '←';
    const dirColor = p.dir > 0 ? 'var(--color-ok)' : 'var(--color-warn)';
    tr.innerHTML = `<td>${i}</td><td>${p.gate}</td><td>${p.speed.toFixed(3)}</td><td style="color:${dirColor}">${dirStr}</td>`;
    body.appendChild(tr);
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

// ── API calls ───────────────────────────────────────────────────────

async function startExperiment() {
  const m1 = parseFloat(document.getElementById('m1-input').value);
  if (!m1 || m1 <= 0) { setFeedback('质量需为正数', true); return; }
  const r = await api('/api/damping/start', { m1_g: m1 });
  if (r.ok) {
    document.getElementById('m1-input').disabled = true;
    initChart();
    if (r.state) updateUI(r.state);
    setFeedback(`m₁=${m1}g`);
  } else { setFeedback(r.msg || '失败', true); }
}

async function stopExperiment() {
  const r = await api('/api/damping/stop');
  if (r.ok) {
    document.getElementById('m1-input').disabled = false;
    if (r.state) updateUI(r.state);
    setFeedback('已停止');
  } else { setFeedback(r.msg || '失败', true); }
}

async function resetExperiment() {
  const r = await api('/api/damping/reset');
  if (r.ok) {
    document.getElementById('m1-input').disabled = false;
    if (chart) { chart.destroy(); chart = null; }
    document.getElementById('chart-card').style.display = 'none';
    document.getElementById('bounce-card').style.display = 'none';
    document.getElementById('pass-card').style.display = 'none';
    if (r.state) updateUI(r.state);
    setFeedback('已重置');
  } else { setFeedback(r.msg || '失败', true); }
}

async function flipSign() {
  const r = await api('/api/damping/flip_sign');
  if (r.ok && r.state) {
    updateUI(r.state);
    setFeedback(r.state.sign_flipped ? '方向已翻转' : '方向已恢复');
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

window.addEventListener('DOMContentLoaded', connectWS);
window.addEventListener('beforeunload', cleanupWS);
