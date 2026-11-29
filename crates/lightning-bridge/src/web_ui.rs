pub const LAN_WEB_HTML: &str = r#"<!doctype html>
<html lang="zh-CN">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width,initial-scale=1" />
  <title>Lightning LAN Bridge</title>
  <style>
    :root { color-scheme: light dark; font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif; }
    body { margin: 0; padding: 20px; max-width: 560px; margin-inline: auto; background: #0f1115; color: #f1f5f9; }
    @media (prefers-color-scheme: light) { body { background: #f8fafc; color: #0f172a; } .card { background: #ffffff !important; border-color: #e2e8f0 !important; } }
    .card { background: #181c24; border: 1px solid #2a3140; border-radius: 14px; padding: 16px; margin-bottom: 14px; }
    h1 { font-size: 20px; margin: 0 0 12px; display: flex; align-items: center; gap: 8px; }
    h2 { font-size: 14px; opacity: .8; margin: 0 0 10px; }
    input, textarea { width: 100%; box-sizing: border-box; padding: 10px 12px; border-radius: 10px; border: 1px solid #334155; background: transparent; color: inherit; font-size: 14px; }
    textarea { min-height: 92px; resize: vertical; }
    .row { display: flex; gap: 8px; margin-top: 10px; }
    button { flex: 1; padding: 10px 14px; border-radius: 10px; border: none; background: #3b82f6; color: #fff; font-weight: 600; cursor: pointer; font-size: 14px; }
    button.secondary { background: #334155; }
    .status { font-size: 13px; margin-top: 10px; min-height: 18px; opacity: .85; }
  </style>
</head>
<body>
  <h1>⚡ Lightning LAN Bridge</h1>
  <div class="card">
    <h2>Pairing Token / 配对令牌</h2>
    <input id="token" type="password" placeholder="粘贴桌面端配对 Token（自动保存）" />
  </div>
  <div class="card">
    <h2>Clipboard / 剪贴板互通</h2>
    <textarea id="clip" placeholder="输入或粘贴文本..."></textarea>
    <div class="row">
      <button onclick="pushClip()">发送到电脑</button>
      <button class="secondary" onclick="pullClip()">拉取电脑剪贴板</button>
    </div>
  </div>
  <div class="card">
    <h2>Send Files / 上传文件到电脑</h2>
    <input id="files" type="file" multiple />
    <div class="row"><button onclick="uploadFiles()">上传文件</button></div>
  </div>
  <div id="status" class="status"></div>
<script>
const tokenEl = document.getElementById('token');
tokenEl.value = localStorage.getItem('lightning_token') || new URLSearchParams(location.search).get('token') || '';
tokenEl.addEventListener('input', () => localStorage.setItem('lightning_token', tokenEl.value.trim()));
const setStatus = (m) => document.getElementById('status').textContent = m;
const headers = () => ({ 'Authorization': 'Bearer ' + tokenEl.value.trim() });

async function pushClip() {
  const text = document.getElementById('clip').value;
  const r = await fetch('/api/v1/clipboard', { method: 'POST', headers: { ...headers(), 'Content-Type': 'text/plain; charset=utf-8' }, body: text });
  setStatus(r.ok ? '✅ 已推送到电脑剪贴板' : '❌ 推送失败: ' + r.status);
}
async function pullClip() {
  const r = await fetch('/api/v1/clipboard?format=raw', { headers: headers() });
  if (!r.ok) return setStatus('❌ 拉取失败: ' + r.status);
  const text = await r.text();
  document.getElementById('clip').value = text;
  if (navigator.clipboard) { try { await navigator.clipboard.writeText(text); } catch {} }
  setStatus('✅ 已拉取电脑剪贴板');
}
async function uploadFiles() {
  const input = document.getElementById('files');
  if (!input.files.length) return setStatus('请先选择文件');
  const fd = new FormData();
  for (const f of input.files) fd.append('file', f, f.name);
  setStatus('⏳ 正在上传...');
  const r = await fetch('/api/v1/files', { method: 'POST', headers: headers(), body: fd });
  setStatus(r.ok ? '✅ 文件已发送到电脑' : '❌ 上传失败: ' + r.status);
}
</script>
</body>
</html>
"#;
