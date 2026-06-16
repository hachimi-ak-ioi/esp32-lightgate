// 单摆测 g — Δt 直接计算法

const LS_KEY = 'gravity-dt';

const API = {
  async request(url, opts) {
    const r = await fetch(url, opts);
    if (!r.ok) throw new Error(await r.text());
    return r.json();
  },
  state:  ()    => API.request('/api/state'),
  config: (l, lm) => API.request('/api/config', {
    method: 'POST', headers: {'Content-Type':'application/json'}, body: JSON.stringify({l, lm})
  }),
  add:    (theta_deg, dt_s) => API.request('/api/add', {
    method: 'POST', headers: {'Content-Type':'application/json'}, body: JSON.stringify({theta_deg, dt_s})
  }),
  remove: (idx) => API.request(`/api/delete/${idx}`, {method:'DELETE'}),
  fit:    ()    => API.request('/api/fit', {method:'POST'}),
  reset:  ()    => API.request('/api/reset', {method:'POST'}),
};

const $ = id => document.getElementById(id);

function saveState(s) {
  const d = { l: s.l, lm: s.lm, points: s.points.map(p => ({theta_deg: p.theta_deg, dt_s: p.dt_s})) };
  try { localStorage.setItem(LS_KEY, JSON.stringify(d)); } catch {}
}

async function restoreState() {
  let raw, data;
  try { raw = localStorage.getItem(LS_KEY); } catch {}
  if (!raw) return;
  try { data = JSON.parse(raw); } catch {}
  if (!data || (!data.lm && !data.points?.length)) return;
  try { await API.reset(); } catch {}
  if (data.l && data.lm) { try { await API.config(data.l, data.lm); } catch {} }
  for (const p of data.points) { try { await API.add(p.theta_deg, p.dt_s); } catch {} }
}

document.addEventListener('DOMContentLoaded', async () => {
  await restoreState();
  let s = await API.state();
  render(s);

  $('config-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const lm = parseFloat($('lm').value);
    const l = parseFloat($('l').value);
    if (isNaN(lm) || lm <= 0 || isNaN(l) || l <= 0) { showStatus('请输入有效正数', 'err'); return; }
    try { s = await API.config(l, lm); saveState(s); render(s); } catch (err) { showStatus(err.message, 'err'); }
  });

  $('add-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const theta = parseFloat($('theta').value);
    const dt = parseFloat($('dt').value);
    if (isNaN(theta) || theta <= 0 || theta >= 180) { showStatus('释放角必须在 (0,180) 度', 'err'); return; }
    if (isNaN(dt) || dt <= 0) { showStatus('Δt 必须为正数', 'err'); return; }
    try {
      s = await API.add(theta, dt);
      saveState(s);
      $('theta').value = ''; $('dt').value = ''; $('theta').focus();
      render(s);
    } catch (err) { showStatus(err.message, 'err'); }
  });

  $('btn-fit').addEventListener('click', async () => { try { s = await API.fit(); render(s); } catch (err) { showStatus(err.message, 'err'); } });
  $('btn-reset').addEventListener('click', async () => { s = await API.reset(); saveState(s); render(s); });
});

function render(s) {
  const badge = $('config-status');
  if (s.lm != null && s.l != null) {
    badge.textContent = `✓ L=${s.lm.toFixed(3)}m, l=${s.l.toFixed(3)}m, ℓ=${(s.lm - s.l).toFixed(3)}m`;
    badge.className = 'config-badge set';
    $('lm').value = s.lm; $('l').value = s.l;
  } else {
    badge.textContent = '未配置';
    badge.className = 'config-badge unset';
  }

  const tbody = $('data-table').querySelector('tbody');
  tbody.innerHTML = s.points.map((p, i) => {
    const out = s.summary?.outlier_indices?.includes(i);
    return `<tr class="${out ? 'outlier' : ''}">
      <td>${p.index}</td><td>${p.theta_deg.toFixed(1)}</td><td>${p.dt_s.toFixed(4)}</td>
      <td>${p.theta_right_deg.toFixed(1)}</td>
      <td><button class="btn-delete" data-idx="${p.index}" title="删除">✕</button></td></tr>`;
  }).join('');
  tbody.querySelectorAll('.btn-delete').forEach(b => b.addEventListener('click', async () => {
    s = await API.remove(parseInt(b.dataset.idx)); saveState(s); render(s);
  }));

  $('point-count').textContent = s.points.length;
  $('btn-fit').disabled = s.points.length < 1;

  const fs = $('fit-section');
  if (s.summary) {
    fs.classList.remove('hidden'); renderSummary(s);
  } else {
    fs.classList.add('hidden');
  }

  if (s.status) showStatus(s.status, s.status_is_error ? 'err' : (s.status.startsWith('✓') ? 'ok' : 'info'));
}

function renderSummary(s) {
  const r = s.summary;
  const corrMean = r.g_corrected.reduce((a,b) => a+b, 0) / r.g_corrected.length;
  $('fit-summary').innerHTML = `
    <div class="fit-item"><div class="label">数据点数</div><div class="value">${r.n}</div></div>
    <div class="fit-item"><div class="label">ḡ</div><div class="value g">${corrMean.toFixed(5)} m/s²</div></div>`;
}

function drawChart(s) {
  const r = s.summary;
  const canvas = $('fit-chart');
  if (!canvas) return;
  if (fitChart) { fitChart.destroy(); fitChart = null; }

}

function showStatus(msg, cls) {
  const bar = $('status-bar');
  bar.textContent = msg;
  bar.className = 'status-bar ' + (cls || 'info');
}
