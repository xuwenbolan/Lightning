//! The page a phone opens in its browser to reach this desktop over the LAN bridge.
//! Self-contained (no external assets) because the phone may have no internet access.

pub const LAN_WEB_HTML: &str = r##"<!doctype html>
<html lang="zh-CN">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover" />
  <meta name="referrer" content="no-referrer" />
  <meta name="theme-color" content="#f5f5f7" media="(prefers-color-scheme: light)" />
  <meta name="theme-color" content="#000000" media="(prefers-color-scheme: dark)" />
  <title>Lightning</title>
  <style>
    :root {
      color-scheme: light dark;
      --bg: #f5f5f7; --card: #ffffff; --text: #1d1d1f; --secondary: #6e6e73;
      --separator: rgba(60, 60, 67, .14); --fill: rgba(120, 120, 128, .12);
      --accent: #0a84ff; --danger: #ff3b30; --ok: #34c759;
      font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", "Segoe UI", Roboto, "PingFang SC", "Noto Sans SC", sans-serif;
      -webkit-text-size-adjust: 100%;
    }
    @media (prefers-color-scheme: dark) {
      :root { --bg: #000000; --card: #1c1c1e; --text: #f5f5f7; --secondary: #98989d;
        --separator: rgba(84, 84, 88, .5); --fill: rgba(120, 120, 128, .24); }
    }
    * { box-sizing: border-box; -webkit-tap-highlight-color: transparent; }
    body { margin: 0; background: var(--bg); color: var(--text); font-size: 16px; line-height: 1.4;
      padding: max(20px, env(safe-area-inset-top)) 16px max(32px, env(safe-area-inset-bottom)); }
    main { max-width: 560px; margin: 0 auto; }
    header { display: flex; align-items: baseline; justify-content: space-between; gap: 12px; margin: 4px 4px 20px; }
    h1 { font-size: 28px; font-weight: 700; letter-spacing: -.02em; margin: 0; }
    .peer { font-size: 13px; color: var(--secondary); display: flex; align-items: center; gap: 6px; min-width: 0; }
    .peer span:last-child { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
    .dot { width: 8px; height: 8px; border-radius: 50%; background: var(--secondary); flex: none; }
    .dot.on { background: var(--ok); } .dot.off { background: var(--danger); }
    h2 { font-size: 13px; font-weight: 400; text-transform: uppercase; letter-spacing: .02em; color: var(--secondary); margin: 24px 16px 8px; }
    .card { background: var(--card); border-radius: 12px; padding: 14px 16px; }
    .note { font-size: 13px; color: var(--secondary); margin: 8px 16px 0; }
    textarea, input[type=password], input[type=text] { width: 100%; font: inherit; color: inherit; background: var(--fill);
      border: 0; border-radius: 10px; padding: 10px 12px; outline: none; }
    textarea { min-height: 96px; resize: vertical; }
    textarea:focus, input:focus { box-shadow: 0 0 0 3px color-mix(in srgb, var(--accent) 35%, transparent); }
    .row { display: flex; gap: 8px; margin-top: 10px; }
    button { flex: 1; font: inherit; font-weight: 600; font-size: 15px; border: 0; border-radius: 10px; padding: 11px 14px;
      background: var(--accent); color: #fff; cursor: pointer; touch-action: manipulation; user-select: none; -webkit-user-select: none; }
    button.plain { background: var(--fill); color: var(--accent); }
    button.small { flex: none; padding: 7px 14px; font-size: 14px; border-radius: 999px; }
    button:disabled { opacity: .45; }
    button:active:not(:disabled) { opacity: .7; }
    ul { list-style: none; margin: 0; padding: 0; }
    li { display: flex; align-items: center; gap: 12px; padding: 10px 0; }
    li + li { border-top: .5px solid var(--separator); }
    .meta { flex: 1; min-width: 0; }
    .name { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
    .sub { font-size: 13px; color: var(--secondary); }
    .empty { color: var(--secondary); font-size: 15px; padding: 6px 0; }
    .pick { display: flex; align-items: center; justify-content: center; min-height: 56px; border-radius: 10px;
      border: 1.5px dashed var(--separator); color: var(--accent); font-weight: 600; cursor: pointer; text-align: center; padding: 10px; }
    .pick input { display: none; }
    progress { width: 100%; height: 6px; margin-top: 10px; accent-color: var(--accent); }
    #toast { position: fixed; left: 50%; bottom: max(24px, env(safe-area-inset-bottom)); transform: translate(-50%, 20px);
      background: rgba(30, 30, 32, .92); color: #fff; padding: 10px 16px; border-radius: 999px; font-size: 14px;
      opacity: 0; pointer-events: none; transition: opacity .2s, transform .2s; max-width: calc(100% - 32px); text-align: center; }
    #toast.show { opacity: 1; transform: translate(-50%, 0); }
    details summary { color: var(--accent); font-size: 15px; cursor: pointer; list-style: none; }
    details summary::-webkit-details-marker { display: none; }
    details[open] summary { margin-bottom: 10px; }
    [hidden] { display: none !important; }
  </style>
</head>
<body>
<main>
  <header>
    <h1>Lightning</h1>
    <div class="peer"><span id="dot" class="dot"></span><span id="peer">正在连接…</span></div>
  </header>

  <section id="pairing" hidden>
    <h2>配对</h2>
    <div class="card">
      <div>在电脑上打开 Lightning →「设备」→「添加手机」，用手机相机扫描二维码即可完成配对。</div>
    </div>
  </section>

  <section id="app" hidden>
    <h2>电脑发来的文件</h2>
    <div class="card">
      <ul id="outbox"><li class="empty">暂无文件</li></ul>
    </div>
    <p class="note">在电脑上选择「发送到手机」后，文件会出现在这里，点「下载」即可保存。</p>

    <h2>剪贴板</h2>
    <div class="card">
      <textarea id="clip" placeholder="输入或粘贴要发送到电脑的文字"></textarea>
      <div class="row">
        <button id="push">发送到电脑</button>
        <button id="pull" class="plain">获取电脑剪贴板</button>
      </div>
      <div class="row" id="copyRow" hidden>
        <button id="copy" class="plain">复制到手机剪贴板</button>
      </div>
    </div>

    <h2>发文件到电脑</h2>
    <div class="card">
      <label class="pick"><input id="files" type="file" multiple /><span id="pickLabel">选择文件</span></label>
      <progress id="progress" max="1" value="0" hidden></progress>
      <div class="row"><button id="upload" disabled>上传</button></div>
    </div>
  </section>

  <h2>设置</h2>
  <div class="card">
    <details id="tokenBox">
      <summary>手动输入配对令牌</summary>
      <input id="token" type="password" autocomplete="off" placeholder="粘贴电脑上显示的令牌" />
      <div class="row"><button id="saveToken" class="plain">保存</button></div>
    </details>
  </div>
</main>
<div id="toast" role="status" aria-live="polite"></div>

<script>
(() => {
  const $ = (id) => document.getElementById(id);
  const KEY = 'lightning_token';

  // A pairing QR opens this page as /#token=...; the fragment never reaches the server or its logs.
  const fromHash = new URLSearchParams(location.hash.slice(1)).get('token');
  const fromQuery = new URLSearchParams(location.search).get('token');
  if (fromHash || fromQuery) {
    localStorage.setItem(KEY, (fromHash || fromQuery).trim());
    history.replaceState(null, '', location.pathname);
  }
  let token = localStorage.getItem(KEY) || '';

  let toastTimer;
  const toast = (msg) => {
    const el = $('toast');
    el.textContent = msg;
    el.classList.add('show');
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => el.classList.remove('show'), 2400);
  };
  const auth = () => ({ Authorization: 'Bearer ' + token });
  const explain = (status) => ({
    401: '配对已失效，请在电脑上重新添加手机',
    403: '电脑端关闭了这台手机的剪贴板同步',
    404: '文件已被电脑移除',
    410: '电脑上的原文件已不存在',
  })[status] || ('出错了（' + status + '）');

  const fmtSize = (n) => {
    if (n < 1024) return n + ' B';
    const u = ['KB', 'MB', 'GB', 'TB'];
    let i = -1;
    do { n /= 1024; i++; } while (n >= 1024 && i < u.length - 1);
    return n.toFixed(n < 10 ? 1 : 0) + ' ' + u[i];
  };
  const fmtTime = (iso) => {
    const d = new Date(iso);
    const sameDay = d.toDateString() === new Date().toDateString();
    return sameDay ? d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })
                   : d.toLocaleDateString([], { month: 'numeric', day: 'numeric' });
  };

  function setPeer(state, text) {
    $('dot').className = 'dot' + (state ? ' ' + state : '');
    $('peer').textContent = text;
  }

  function render() {
    $('pairing').hidden = !!token;
    $('app').hidden = !token;
    $('token').value = token;
    if (!token) $('tokenBox').open = false;
  }

  async function health() {
    try {
      const r = await fetch('/api/v1/health', { cache: 'no-store' });
      const h = await r.json();
      setPeer('on', h.device_name);
    } catch {
      setPeer('off', '连不上电脑');
    }
  }

  // --- Desktop -> phone files ---
  let lastOutbox = '';
  async function loadOutbox() {
    if (!token) return;
    let items;
    try {
      const r = await fetch('/api/v1/outbox', { headers: auth(), cache: 'no-store' });
      if (r.status === 401) { setPeer('off', explain(401)); return; }
      if (!r.ok) return;
      items = await r.json();
    } catch { return; }
    const sig = JSON.stringify(items);
    if (sig === lastOutbox) return;
    lastOutbox = sig;
    const list = $('outbox');
    list.replaceChildren();
    if (!items.length) {
      const li = document.createElement('li');
      li.className = 'empty';
      li.textContent = '暂无文件';
      list.append(li);
      return;
    }
    for (const it of items) {
      const li = document.createElement('li');
      const meta = document.createElement('div');
      meta.className = 'meta';
      const name = document.createElement('div');
      name.className = 'name';
      name.textContent = it.name;
      const sub = document.createElement('div');
      sub.className = 'sub';
      sub.textContent = fmtSize(it.size_bytes) + ' · ' + fmtTime(it.created_at) + (it.downloads ? ' · 已下载' : '');
      meta.append(name, sub);
      const btn = document.createElement('button');
      btn.className = 'small' + (it.downloads ? ' plain' : '');
      btn.textContent = '下载';
      btn.onclick = () => download(it.id, btn);
      li.append(meta, btn);
      list.append(li);
    }
  }

  async function download(id, btn) {
    btn.disabled = true;
    try {
      // Browser downloads can't send headers, so trade the token for a one-time link.
      const r = await fetch('/api/v1/outbox/' + id + '/link', { method: 'POST', headers: auth() });
      if (!r.ok) { toast(explain(r.status)); return; }
      const { url } = await r.json();
      const a = document.createElement('a');
      a.href = url;
      a.download = '';
      document.body.append(a);
      a.click();
      a.remove();
      toast('开始下载');
      setTimeout(loadOutbox, 1500);
    } catch {
      toast('连不上电脑');
    } finally {
      btn.disabled = false;
    }
  }

  // --- Clipboard ---
  $('push').onclick = async () => {
    const text = $('clip').value;
    if (!text) { toast('先输入要发送的文字'); return; }
    try {
      const r = await fetch('/api/v1/clipboard', {
        method: 'POST',
        headers: { ...auth(), 'Content-Type': 'text/plain; charset=utf-8' },
        body: text,
      });
      toast(r.ok ? '已发送到电脑剪贴板' : explain(r.status));
    } catch { toast('连不上电脑'); }
  };

  $('pull').onclick = async () => {
    try {
      const r = await fetch('/api/v1/clipboard?format=raw', { headers: auth(), cache: 'no-store' });
      if (r.status === 204) { toast('电脑剪贴板是空的'); return; }
      if (!r.ok) { toast(explain(r.status)); return; }
      $('clip').value = await r.text();
      $('copyRow').hidden = false;
      toast('已获取，点「复制」放进手机剪贴板');
    } catch { toast('连不上电脑'); }
  };

  $('copy').onclick = async () => {
    const text = $('clip').value;
    let ok = false;
    if (navigator.clipboard && window.isSecureContext) {
      try { await navigator.clipboard.writeText(text); ok = true; } catch {}
    }
    if (!ok) {
      // Fallback for when the async clipboard API is unavailable or refused.
      const ta = $('clip');
      ta.focus();
      ta.select();
      ta.setSelectionRange(0, text.length);
      try { ok = document.execCommand('copy'); } catch {}
      ta.blur();
    }
    toast(ok ? '已复制' : '复制失败，请长按文字手动复制');
  };

  // --- Phone -> desktop files ---
  $('files').onchange = () => {
    const files = $('files').files;
    $('pickLabel').textContent = files.length
      ? (files.length === 1 ? files[0].name : '已选 ' + files.length + ' 个文件')
      : '选择文件';
    $('upload').disabled = !files.length;
  };

  $('upload').onclick = () => {
    const files = $('files').files;
    if (!files.length) return;
    const fd = new FormData();
    for (const f of files) fd.append('file', f, f.name);
    const xhr = new XMLHttpRequest();
    const bar = $('progress');
    xhr.open('POST', '/api/v1/files');
    xhr.setRequestHeader('Authorization', 'Bearer ' + token);
    xhr.upload.onprogress = (e) => { if (e.lengthComputable) bar.value = e.loaded / e.total; };
    xhr.onload = () => {
      bar.hidden = true;
      $('upload').disabled = false;
      if (xhr.status >= 200 && xhr.status < 300) {
        toast('已发送到电脑');
        $('files').value = '';
        $('files').onchange();
      } else {
        toast(explain(xhr.status));
      }
    };
    xhr.onerror = () => { bar.hidden = true; $('upload').disabled = false; toast('上传中断，请检查网络'); };
    bar.value = 0;
    bar.hidden = false;
    $('upload').disabled = true;
    xhr.send(fd);
  };

  // --- Token ---
  $('saveToken').onclick = () => {
    token = $('token').value.trim();
    if (token) localStorage.setItem(KEY, token); else localStorage.removeItem(KEY);
    lastOutbox = '';
    render();
    loadOutbox();
    toast(token ? '已保存' : '已清除');
  };

  render();
  health();
  loadOutbox();
  setInterval(() => {
    if (document.visibilityState === 'visible') { health(); loadOutbox(); }
  }, 5000);
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'visible') { health(); loadOutbox(); }
  });
})();
</script>
</body>
</html>
"##;
