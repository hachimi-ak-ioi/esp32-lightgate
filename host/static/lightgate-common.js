// LightGate — shared utilities for all experiment pages
// This file must be loaded before the experiment-specific JS.

const wsProto = location.protocol === 'https:' ? 'wss:' : 'ws:';
const wsUrl = `${wsProto}//${location.host}/ws`;

let ws = null;
let reconnectTimer = null;
let reconnectAttempts = 0;
const MAX_RECONNECT_DELAY = 30000;
let heartbeatTimer = null;
let pendingPong = false;
let wsMessageHandler = null;
let feedbackTimeout = null;

// ── WebSocket ──────────────────────────────────────────────────────────

function setWsMessageHandler(handler) {
  wsMessageHandler = handler;
}

function connectWS() {
  if (ws && ws.readyState === WebSocket.OPEN) return;
  ws = new WebSocket(wsUrl);
  ws.onopen = () => {
    reconnectAttempts = 0;
    setMqttStatus('connected');
    startHeartbeat();
  };
  ws.onclose = () => {
    setMqttStatus('disconnected');
    stopHeartbeat();
    if (reconnectTimer) clearTimeout(reconnectTimer);
    const delay = Math.min(1000 * Math.pow(2, reconnectAttempts), MAX_RECONNECT_DELAY);
    reconnectAttempts++;
    reconnectTimer = setTimeout(connectWS, delay);
  };
  ws.onerror = () => {};
  ws.onmessage = (e) => {
    try {
      const msg = JSON.parse(e.data);
      if (msg && msg.type === 'pong') {
        pendingPong = false;
        return;
      }
      if (wsMessageHandler) wsMessageHandler(msg);
    } catch (_) {}
  };
}

function startHeartbeat() {
  stopHeartbeat();
  pendingPong = false;
  heartbeatTimer = setInterval(() => {
    if (!ws || ws.readyState !== WebSocket.OPEN) return;
    const currentWs = ws;
    pendingPong = true;
    ws.send(JSON.stringify({ type: 'ping' }));
    setTimeout(() => {
      if (pendingPong && ws === currentWs) {
        ws.close();
      }
    }, 5000);
  }, 30000);
}

function stopHeartbeat() {
  if (heartbeatTimer) {
    clearInterval(heartbeatTimer);
    heartbeatTimer = null;
  }
  pendingPong = false;
}

function cleanupWS() {
  stopHeartbeat();
  if (reconnectTimer) { clearTimeout(reconnectTimer); reconnectTimer = null; }
  if (ws) { ws.onclose = null; ws.close(); ws = null; }
}

// ── HTTP API ───────────────────────────────────────────────────────────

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

// ── UI helpers ─────────────────────────────────────────────────────────

function setMqttStatus(status) {
  const el = document.getElementById('mqtt-status');
  if (!el) return;
  el.className = 'status-dot';
  if (status === 'connected') { el.classList.add('status-connected'); el.textContent = '已连接'; }
  else if (status === 'disconnected') { el.classList.add('status-disconnected'); el.textContent = '断开'; }
  else { el.classList.add('status-unknown'); el.textContent = '连接中'; }
}

function setFeedback(text, isError) {
  const fb = document.getElementById('feedback');
  if (!fb) return;
  fb.textContent = text;
  fb.style.color = isError ? 'var(--color-error)' : 'var(--fg-muted)';
  if (feedbackTimeout) clearTimeout(feedbackTimeout);
  feedbackTimeout = setTimeout(() => { fb.textContent = ''; }, 3000);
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
