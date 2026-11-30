(() => {
  'use strict';
  const $ = (id) => document.getElementById(id);
  const KEY = 'lightning_token';
  const LANG_KEY = 'lightning_lang';
  const NAME_KEY = 'lightning_desktop';
  const TIP_KEY = 'lightning_install_tip';

  // A pairing QR opens this page as /#pair=<one-time code>&id=...&fp=...; the fragment never
  // reaches the server or its logs, and it is wiped from the address bar (and so from the
  // history) before anything else happens. The code is traded for this phone's token below.
  function takeLink() {
    const fragment = new URLSearchParams(location.hash.slice(1));
    const pairCode = (fragment.get('pair') || '').trim();
    const relink = fragment.get('relink') === '1';
    if (location.hash) history.replaceState(null, '', location.pathname);
    return { pairCode, relink };
  }
  const { pairCode, relink } = takeLink();

  const store = {
    get: (k) => { try { return localStorage.getItem(k) || ''; } catch { return ''; } },
    set: (k, v) => { try { if (v) localStorage.setItem(k, v); else localStorage.removeItem(k); } catch {} },
  };
  let token = store.get(KEY);
  let desktopName = store.get(NAME_KEY);
  // The computer's `<label>.local` name, from the session; see "Moving to the .local name".
  let localHost = '';
  const IP_HOST = /^(\d{1,3}(\.\d{1,3}){3}|\[[0-9a-f:.]+\])$/i;

  // ---------------------------------------------------------------------------------------
  // Words
  // ---------------------------------------------------------------------------------------

  const STRINGS = {
    en: {
      connecting: 'Connecting…',
      connected: (n) => 'Connected to ' + n,
      notPaired: 'Not paired',
      pairingNow: 'Pairing…',
      unreachableShort: 'Can’t reach computer',
      pairingEnded: 'Pairing ended',
      insecureShort: 'Connection not encrypted',
      offlineTitle: (n) => n ? 'Can’t reach ' + n : 'Can’t reach your computer',
      offlineBody: 'The computer may be asleep, Lightning may be closed, or this phone may be on another network. Trying again automatically.',
      offlineHint: 'If the computer’s network address changed: open Lightning on the computer, select this phone under Devices and choose Show QR again, then scan it.',
      tryAgain: 'Try again',
      revokedTitle: 'This phone is no longer paired',
      revokedBody: 'The computer removed this phone or replaced its pairing. Scan a new QR code from the computer to use this page again.',
      insecureTitle: 'This connection isn’t encrypted',
      insecureBody: 'The computer only talks to this page over HTTPS. Turn HTTPS back on in Lightning’s settings on the computer, then scan a new pairing code.',
      forgetPairing: 'Forget this computer',
      forgetConfirm: 'Forget the pairing with this computer? To connect again you will need to scan a new QR code.',
      forgotten: 'This phone forgot the pairing',
      pairTitle: 'Pair with your computer',
      pairStep1: 'On your computer, open Lightning → Devices → Add phone.',
      pairStep2: 'Scan the QR code with this phone’s camera. Each code works once, for 10 minutes.',
      pairCertNote: 'The first time, your browser warns that the connection is not private. The computer uses a certificate it made itself, which the browser cannot check for you. Continue only on your own network.',
      tokenSummary: 'Connect with a token instead',
      tokenLabel: 'Token from the computer',
      tokenSave: 'Connect',
      tokenSaved: 'Token saved',
      paired: (n) => 'Paired with ' + n,
      relinked: (n) => 'Reconnected to ' + n,
      confirmRepair: 'This browser is already paired with a computer. Pair it again as another phone?',
      pairInvalid: 'This QR code has expired or was already used. Show a new one on the computer.',
      pairTooMany: 'Too many attempts. Wait a minute, then scan again.',
      pairUnreachable: 'Can’t reach the computer. Make sure this phone and the computer are on the same network.',
      moveTitle: (h) => 'Open with ' + h + ' instead',
      moveBody: 'No certificate warning, and it is the same page as the Home Screen icon. This page, opened by address, then shows Not paired.',
      moveNow: 'Switch',
      moveFailed: 'Could not switch. Try again, or keep using this page.',
      installTitle: 'Add Lightning to your Home screen',
      installAndroid: 'Open it like an app next time: in the browser menu (⋮), choose Add to Home screen.',
      installIos: 'Open it like an app next time: tap Share, then Add to Home Screen.',
      installOther: 'Open it like an app next time: use the browser menu to add this page to your Home screen.',
      installNow: 'Add',
      installDismiss: 'Not now',
      sendingTitle: 'To your computer',
      clearDone: 'Clear finished',
      totalSending: (i, n, p) => n > 1 ? 'Sending ' + i + ' of ' + n + ' · ' + p + '%' : 'Sending · ' + p + '%',
      totalDone: (n, f) => (n === 1 ? '1 file sent' : n + ' files sent') + (f ? ' · ' + f + ' not sent' : ''),
      totalFailed: (f) => f === 1 ? '1 file not sent' : f + ' files not sent',
      keepOpen: 'Keep this page open until sending finishes. If the connection drops, it carries on where it stopped.',
      waiting: 'Waiting',
      starting: 'Starting…',
      progress: (p, a, b, s) => p + '% · ' + a + ' of ' + b + (s ? ' · ' + s + '/s' : ''),
      resuming: (p) => 'Connection lost · resuming at ' + p + '%',
      sent: 'Sent',
      savedAs: (n) => 'Sent · saved as ' + n,
      cancelled: 'Cancelled',
      cancelUpload: (n) => 'Cancel sending ' + n,
      retryUpload: (n) => 'Send ' + n + ' again',
      outboxTitle: 'From your computer',
      emptyTitle: 'Nothing here yet',
      emptyBody: 'Files you send to this phone from Lightning on your computer appear here.',
      download: 'Download',
      downloadAria: (n) => 'Download ' + n,
      downloadStarted: 'Download started. Find it in your browser’s downloads.',
      downloaded: 'Downloaded',
      removeAria: (n) => 'Remove ' + n + ' from this list',
      showAll: (n) => 'Show all ' + n,
      showFewer: 'Show fewer',
      clipTitle: 'Clipboard',
      clipLabel: 'Text to send to the computer',
      clipPlaceholder: 'Type or paste text',
      clipSend: 'Send to computer',
      clipSending: 'Sending…',
      clipSent: 'Sent to the computer’s clipboard',
      pullTitle: 'Computer’s clipboard',
      pullBody: 'Copy the text the computer copied last.',
      pullCopy: 'Copy',
      pullBusy: 'Copying…',
      copied: 'Copied to this phone',
      copyAgain: 'Copy',
      copyFailed: 'Couldn’t copy automatically. Press and hold the text to copy it.',
      clipEmpty: 'The computer’s clipboard is empty',
      clipNotText: 'The computer’s clipboard holds an image or a file, not text',
      pasteSend: 'Paste & send',
      pasteEmpty: 'This phone’s clipboard has no text',
      pasteDenied: 'Paste into the box, then tap Send to computer',
      tooLong: 'The text is too long (1 MB at most)',
      sendFiles: 'Send files',
      actions: 'Actions',
      settingsTitle: 'This phone',
      language: 'Language',
      langAuto: 'Auto',
      err: {
        network: 'Can’t reach the computer',
        timeout: 'The computer didn’t answer in time',
        clipboard_sync_off: 'Clipboard sync for this phone is off on the computer',
        not_found: 'The computer removed this file',
        source_gone: 'The original file is no longer on the computer',
        cancelled_by_desktop: 'Cancelled on the computer',
        too_large: 'Too large for the computer to accept',
        no_space: 'The computer’s disk is full',
        busy: 'The computer is busy. Try again in a moment.',
        unauthorized: 'This phone is no longer paired',
        tls_required: 'The computer refused an unencrypted connection',
        upload_lost: 'The computer dropped this upload. Send it again.',
        other: (c) => 'Something went wrong (' + c + ')',
      },
    },
    zh: {
      connecting: '正在连接…',
      connected: (n) => '已连接 ' + n,
      notPaired: '未配对',
      pairingNow: '正在配对…',
      unreachableShort: '连不上电脑',
      pairingEnded: '配对已失效',
      insecureShort: '连接未加密',
      offlineTitle: (n) => n ? '连不上 ' + n : '连不上电脑',
      offlineBody: '电脑可能已休眠、Lightning 没有运行，或者手机和电脑不在同一个网络。会自动重试。',
      offlineHint: '如果电脑的网络地址变了：在电脑上打开 Lightning →「设备」→ 选中这台手机 →「重新显示二维码」，再扫一次。',
      tryAgain: '重试',
      revokedTitle: '这台手机已不再与电脑配对',
      revokedBody: '电脑移除了这台手机，或者换了新的配对。在电脑上重新显示二维码并扫码后即可继续使用。',
      insecureTitle: '此连接未加密',
      insecureBody: '电脑只通过 HTTPS 与此页面通信。请在电脑上的 Lightning 设置里重新开启 HTTPS，然后扫描新的配对二维码。',
      forgetPairing: '忘记这台电脑',
      forgetConfirm: '要删除与这台电脑的配对吗？之后需要重新扫码才能连接。',
      forgotten: '已删除这台手机上的配对',
      pairTitle: '与电脑配对',
      pairStep1: '在电脑上打开 Lightning →「设备」→「添加手机」。',
      pairStep2: '用这台手机的相机扫描二维码。每个二维码只能用一次，10 分钟内有效。',
      pairCertNote: '第一次打开时浏览器会提示“连接不是私密连接”：电脑使用的是自己签发的证书，浏览器无法替你核对。请只在自己的网络里继续访问。',
      tokenSummary: '改用令牌连接',
      tokenLabel: '电脑上显示的令牌',
      tokenSave: '连接',
      tokenSaved: '令牌已保存',
      paired: (n) => '已与 ' + n + ' 配对',
      relinked: (n) => '已重新连接到 ' + n,
      confirmRepair: '这个浏览器已经和电脑配对过。要作为另一台新手机再配对一次吗？',
      pairInvalid: '二维码已过期或已用过，请在电脑上重新显示二维码。',
      pairTooMany: '尝试次数过多，请一分钟后再扫。',
      pairUnreachable: '连不上电脑，请确认手机和电脑在同一个网络。',
      moveTitle: (h) => '改用 ' + h + ' 打开',
      moveBody: '没有证书警告，和主屏幕图标是同一个页面。改用后，这个按 IP 地址打开的页面会显示「未配对」。',
      moveNow: '改用',
      moveFailed: '没能改用，请重试，或继续使用这个页面。',
      installTitle: '把 Lightning 添加到主屏幕',
      installAndroid: '下次像 App 一样直接打开：在浏览器菜单（⋮）里选择“添加到主屏幕”。',
      installIos: '下次像 App 一样直接打开：点“分享”，再选“添加到主屏幕”。',
      installOther: '下次像 App 一样直接打开：用浏览器菜单把此页面添加到主屏幕。',
      installNow: '添加',
      installDismiss: '以后再说',
      sendingTitle: '发往电脑',
      clearDone: '清除已完成',
      totalSending: (i, n, p) => n > 1 ? '正在发送第 ' + i + '/' + n + ' 个 · ' + p + '%' : '正在发送 · ' + p + '%',
      totalDone: (n, f) => '已发送 ' + n + ' 个文件' + (f ? ' · ' + f + ' 个未发送' : ''),
      totalFailed: (f) => f + ' 个文件未发送',
      keepOpen: '发送完成前请保持此页面打开。连接中断后会从断点继续。',
      waiting: '等待中',
      starting: '正在开始…',
      progress: (p, a, b, s) => p + '% · ' + a + ' / ' + b + (s ? ' · ' + s + '/s' : ''),
      resuming: (p) => '连接中断 · 将从 ' + p + '% 处继续',
      sent: '已发送',
      savedAs: (n) => '已发送 · 存为 ' + n,
      cancelled: '已取消',
      cancelUpload: (n) => '取消发送 ' + n,
      retryUpload: (n) => '重新发送 ' + n,
      outboxTitle: '电脑发来的文件',
      emptyTitle: '暂时没有文件',
      emptyBody: '在电脑上的 Lightning 里把文件发送到这台手机，文件会出现在这里。',
      download: '下载',
      downloadAria: (n) => '下载 ' + n,
      downloadStarted: '已开始下载，可在浏览器的下载列表中查看。',
      downloaded: '已下载',
      removeAria: (n) => '从列表中移除 ' + n,
      showAll: (n) => '显示全部 ' + n + ' 个',
      showFewer: '收起',
      clipTitle: '剪贴板',
      clipLabel: '要发送到电脑的文字',
      clipPlaceholder: '输入或粘贴文字',
      clipSend: '发送到电脑',
      clipSending: '正在发送…',
      clipSent: '已发送到电脑剪贴板',
      pullTitle: '电脑剪贴板',
      pullBody: '把电脑上最近复制的文字复制到这台手机。',
      pullCopy: '复制',
      pullBusy: '正在复制…',
      copied: '已复制到手机',
      copyAgain: '复制',
      copyFailed: '无法自动复制，请长按文字手动复制。',
      clipEmpty: '电脑剪贴板是空的',
      clipNotText: '电脑剪贴板里是图片或文件，不是文字',
      pasteSend: '粘贴并发送',
      pasteEmpty: '手机剪贴板里没有文字',
      pasteDenied: '请把文字粘贴到输入框，再点“发送到电脑”',
      tooLong: '文字太长（最多 1 MB）',
      sendFiles: '发送文件',
      actions: '操作',
      settingsTitle: '这台手机',
      language: '语言',
      langAuto: '自动',
      err: {
        network: '连不上电脑',
        timeout: '电脑没有及时响应',
        clipboard_sync_off: '电脑上关闭了这台手机的剪贴板同步',
        not_found: '电脑已移除这个文件',
        source_gone: '电脑上的原文件已不存在',
        cancelled_by_desktop: '电脑端已取消',
        too_large: '内容太大，电脑无法接收',
        no_space: '电脑磁盘空间不足',
        busy: '电脑正忙，请稍后再试',
        unauthorized: '这台手机已不再与电脑配对',
        tls_required: '电脑拒绝了未加密的连接',
        upload_lost: '电脑中止了这次接收，请重新发送。',
        other: (c) => '出错了（' + c + '）',
      },
    },
  };

  let langSetting = store.get(LANG_KEY) || 'auto';
  let lang = 'en';
  let S = STRINGS.en;
  const browserLang = () => {
    const langs = navigator.languages && navigator.languages.length ? navigator.languages : [navigator.language || ''];
    for (const l of langs) {
      const x = (l || '').toLowerCase();
      if (x.startsWith('zh')) return 'zh';
      if (x.startsWith('en')) return 'en';
    }
    return 'en';
  };
  const locale = () => (lang === 'zh' ? 'zh-CN' : 'en');
  function applyLanguage() {
    lang = langSetting === 'zh' || langSetting === 'en' ? langSetting : browserLang();
    S = STRINGS[lang];
    document.documentElement.lang = locale();
    for (const el of document.querySelectorAll('[data-i18n]')) el.textContent = S[el.dataset.i18n];
    for (const el of document.querySelectorAll('[data-i18n-label]')) el.setAttribute('aria-label', S[el.dataset.i18nLabel]);
    $('clip').placeholder = S.clipPlaceholder;
    for (const b of document.querySelectorAll('.segmented [data-lang]')) {
      const checked = b.dataset.lang === langSetting;
      b.setAttribute('aria-checked', String(checked));
      // A radio group is one stop for Tab; the arrow keys move within it.
      b.tabIndex = checked ? 0 : -1;
    }
    renderMoveTip();
    renderConn();
    renderOutbox(true);
    renderQueue();
  }

  // ---------------------------------------------------------------------------------------
  // Small helpers
  // ---------------------------------------------------------------------------------------

  let toastTimer;
  function toast(msg) {
    const el = $('toast');
    el.textContent = msg;
    el.classList.add('show');
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => el.classList.remove('show'), Math.min(6000, 2200 + msg.length * 40));
  }

  const fmtSize = (n) => {
    const nf = (v, d) => v.toLocaleString(locale(), { maximumFractionDigits: d, minimumFractionDigits: d });
    if (n < 1000) return n + ' B';
    const u = ['KB', 'MB', 'GB', 'TB'];
    let i = -1;
    do { n /= 1024; i++; } while (n >= 1000 && i < u.length - 1);
    return nf(n, n < 10 ? 1 : 0) + ' ' + u[i];
  };
  const fmtTime = (iso) => {
    const d = new Date(iso);
    const sameDay = d.toDateString() === new Date().toDateString();
    return sameDay
      ? d.toLocaleTimeString(locale(), { hour: 'numeric', minute: '2-digit' })
      : d.toLocaleDateString(locale(), { month: 'short', day: 'numeric' });
  };
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

  // A button that is busy stays disabled whatever the connection does meanwhile.
  function enable(btn, on) {
    if (!btn.hasAttribute('aria-busy')) btn.disabled = !on;
  }

  function setBusy(btn, busy, label) {
    btn.disabled = busy;
    if (busy) {
      btn.setAttribute('aria-busy', 'true');
      if (label) { btn.dataset.idle = btn.textContent; btn.textContent = label; }
    } else {
      btn.removeAttribute('aria-busy');
      if (btn.dataset.idle) { btn.textContent = btn.dataset.idle; delete btn.dataset.idle; }
    }
  }

  const SVG_NS = 'http://www.w3.org/2000/svg';
  const ICONS = {
    close: 'M6 6l12 12M18 6L6 18',
    retry: 'M4 12a8 8 0 1 0 2.4-5.7M4 4v4.5h4.5',
  };
  function icon(name) {
    const svg = document.createElementNS(SVG_NS, 'svg');
    svg.setAttribute('viewBox', '0 0 24 24');
    svg.setAttribute('aria-hidden', 'true');
    const path = document.createElementNS(SVG_NS, 'path');
    path.setAttribute('d', ICONS[name]);
    path.setAttribute('fill', 'none');
    path.setAttribute('stroke', 'currentColor');
    path.setAttribute('stroke-width', '2.2');
    path.setAttribute('stroke-linecap', 'round');
    path.setAttribute('stroke-linejoin', 'round');
    svg.append(path);
    return svg;
  }
  const el = (tag, cls, text) => {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined) e.textContent = text;
    return e;
  };

  // ---------------------------------------------------------------------------------------
  // Requests. Every one has a deadline: a computer that went to sleep with a connection
  // open would otherwise leave a tap hanging for minutes.
  // ---------------------------------------------------------------------------------------

  class Failure extends Error {
    constructor(kind) { super(kind); this.kind = kind; }
  }

  // The answer, read in full within the deadline: { status, ok, headers, data, error }.
  async function api(path, { method = 'GET', json, body, headers = {}, timeout = 10000, auth = true, read = 'json' } = {}) {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), timeout);
    const h = { ...headers };
    if (auth) h.Authorization = 'Bearer ' + token;
    if (json !== undefined) { h['Content-Type'] = 'application/json'; body = JSON.stringify(json); }
    try {
      const r = await fetch(path, { method, body, headers: h, cache: 'no-store', signal: controller.signal });
      const text = await r.text();
      let data = text;
      let error = '';
      if ((r.headers.get('Content-Type') || '').includes('json') && text) {
        try { data = JSON.parse(text); } catch { data = null; }
        if (!r.ok && data && typeof data.error === 'string') error = data.error;
      } else if (read === 'json') {
        data = null;
      }
      const answer = { status: r.status, ok: r.ok, headers: r.headers, data, error };
      if (auth) noteAuth(r.status);
      return answer;
    } catch {
      throw new Failure(controller.signal.aborted ? 'timeout' : 'network');
    } finally {
      clearTimeout(timer);
    }
  }

  // What to tell the user about a refusal or a failure.
  function explain(x) {
    if (x instanceof Failure) return S.err[x.kind] || S.err.network;
    if (x && x.error && S.err[x.error]) return S.err[x.error];
    const byStatus = { 401: 'unauthorized', 403: 'clipboard_sync_off', 404: 'not_found', 408: 'timeout', 410: 'source_gone', 413: 'too_large', 426: 'tls_required', 503: 'busy', 507: 'no_space' };
    const key = x && byStatus[x.status];
    return key ? S.err[key] : S.err.other(x ? x.status : '?');
  }

  // ---------------------------------------------------------------------------------------
  // Connection state. One place decides what the header says: the session check below.
  // ---------------------------------------------------------------------------------------

  // unpaired | pairing | connecting | ok | offline | revoked | insecure
  let conn = token ? 'connecting' : 'unpaired';
  let failures = 0;
  let authRefusals = 0;
  let pollTimer;
  let checking = false;

  // A single 401 can be a passing database error on the computer, so it takes two in a row
  // to call the pairing gone. The token is kept until the user pairs again or forgets it.
  function noteAuth(status) {
    if (status === 401) {
      authRefusals++;
      if (authRefusals >= 2) setConn('revoked');
      else schedule(800);
    } else if (status === 426) {
      setConn('insecure');
    } else if (status && status < 500) {
      authRefusals = 0;
    }
  }

  function setConn(next) {
    if (conn === next) return;
    const was = conn;
    conn = next;
    renderConn();
    if (next === 'ok' && was !== 'ok') {
      // Back: whatever stopped for want of a connection carries on.
      for (const item of queue) if (item.state === 'failed' && item.transient) requeue(item);
      pump();
    }
  }

  function renderConn() {
    const paired = !!token && conn !== 'unpaired';
    const dot = $('dot');
    const text = $('peerText');
    const states = {
      unpaired: ['', S.notPaired],
      pairing: ['busy', S.pairingNow],
      connecting: ['busy', S.connecting],
      ok: ['ok', S.connected(desktopName || '')],
      offline: ['warn', S.unreachableShort],
      revoked: ['bad', S.pairingEnded],
      insecure: ['bad', S.insecureShort],
    };
    const [cls, label] = states[conn];
    dot.className = 'dot' + (cls ? ' ' + cls : '');
    text.textContent = label;

    const notice = $('notice');
    const showNotice = conn === 'offline' || conn === 'revoked' || conn === 'insecure';
    notice.hidden = !showNotice;
    notice.classList.toggle('bad', conn !== 'offline');
    $('noticeRetry').hidden = conn !== 'offline';
    $('noticeForget').hidden = conn !== 'revoked';
    $('noticeHint').hidden = !(conn === 'offline' && failures >= 3);
    if (conn === 'offline') {
      $('noticeTitle').textContent = S.offlineTitle(desktopName);
      $('noticeBody').textContent = S.offlineBody;
      $('noticeHint').textContent = S.offlineHint;
    } else if (conn === 'revoked') {
      $('noticeTitle').textContent = S.revokedTitle;
      $('noticeBody').textContent = S.revokedBody;
    } else if (conn === 'insecure') {
      $('noticeTitle').textContent = S.insecureTitle;
      $('noticeBody').textContent = S.insecureBody;
    }

    const usable = paired && conn !== 'revoked' && conn !== 'insecure';
    $('pairing').hidden = usable || conn === 'insecure';
    $('app').hidden = !usable;
    $('dock').hidden = !usable;
    document.body.classList.toggle('unpaired', !usable);
    document.body.classList.toggle('offline', conn === 'offline');
    enable($('pasteSend'), conn === 'ok');
    enable($('push'), conn === 'ok' && !!$('clip').value.trim());
    enable($('pull'), conn === 'ok');
    // A file cannot be fetched or removed from a computer that does not answer.
    for (const b of document.querySelectorAll('#outbox button')) enable(b, conn === 'ok');
  }

  function schedule(ms) {
    clearTimeout(pollTimer);
    pollTimer = setTimeout(check, ms);
  }

  // Ask the computer who it is (and so whether this phone is still paired), then refresh
  // the list of files. Runs again by itself: every 5 s while connected, backing off to
  // 30 s while the computer cannot be reached, never while the page is hidden.
  async function check() {
    clearTimeout(pollTimer);
    if (!token || conn === 'revoked' || conn === 'insecure' || conn === 'pairing') return;
    if (document.visibilityState === 'hidden' || checking) return;
    checking = true;
    try {
      const r = await api('/api/v1/session', { timeout: 6000 });
      if (r.ok && r.data) {
        failures = 0;
        if (r.data.desktop_name && r.data.desktop_name !== desktopName) {
          desktopName = r.data.desktop_name;
          store.set(NAME_KEY, desktopName);
        }
        if ((r.data.local_host || '') !== localHost) {
          localHost = r.data.local_host || '';
          renderMoveTip();
        }
        setConn('ok');
        renderConn();
        await loadOutbox();
      } else if (r.status !== 401 && r.status !== 426) {
        // Any other answer (a 5xx, or a 4xx this page does not expect) leaves the page
        // unable to work: say so and keep checking, instead of waiting in "connecting".
        failures++;
        setConn('offline');
        renderConn();
      }
    } catch {
      failures++;
      setConn('offline');
      renderConn();
    } finally {
      checking = false;
    }
    if (authRefusals === 1) schedule(800);
    else if (conn === 'ok') schedule(5000);
    else if (conn === 'offline') schedule(Math.min(30000, 5000 * 2 ** Math.min(failures - 1, 3)));
  }

  // ---------------------------------------------------------------------------------------
  // Files from the computer
  // ---------------------------------------------------------------------------------------

  const OUTBOX_PREVIEW = 3;
  let outboxItems = null;
  let outboxSig = '';
  let outboxExpanded = false;
  // Items whose cancelled download the page has already told the user about.
  const toldCancelled = new Set();

  async function loadOutbox() {
    let r;
    try { r = await api('/api/v1/outbox', { timeout: 8000 }); } catch { return; }
    if (!r.ok || !Array.isArray(r.data)) return;
    outboxItems = r.data;
    for (const it of outboxItems) {
      if (it.cancelled_by_desktop && !toldCancelled.has(it.id)) {
        toldCancelled.add(it.id);
        toast(it.name + ': ' + S.err.cancelled_by_desktop);
      } else if (!it.cancelled_by_desktop) {
        toldCancelled.delete(it.id);
      }
    }
    renderOutbox();
  }

  function renderOutbox(force) {
    if (!outboxItems) return;
    const sig = JSON.stringify(outboxItems) + outboxExpanded;
    if (!force && sig === outboxSig) return;
    outboxSig = sig;
    const list = $('outbox');
    list.replaceChildren();
    const more = $('showAll');
    if (!outboxItems.length) {
      const li = el('li', 'row empty');
      const meta = el('div', 'meta');
      meta.append(el('p', 'row-title', S.emptyTitle), el('p', 'fine', S.emptyBody));
      li.append(meta);
      list.append(li);
      more.hidden = true;
      return;
    }
    const shown = outboxExpanded ? outboxItems : outboxItems.slice(0, OUTBOX_PREVIEW);
    for (const it of shown) {
      const li = el('li', 'row');
      const meta = el('div', 'meta');
      // "Downloaded" first: on a narrow phone the end of the line is what gets cut.
      const parts = [fmtSize(it.size_bytes), fmtTime(it.created_at)];
      if (it.downloads) parts.unshift(S.downloaded);
      // The browser only shows "failed" for a download the computer stopped; this says why.
      if (it.cancelled_by_desktop) parts.unshift(S.err.cancelled_by_desktop);
      meta.append(el('p', 'name', it.name), el('p', 'sub' + (it.cancelled_by_desktop ? ' bad' : ''), parts.join(' · ')));
      // Tinted, not filled: the filled accent is kept for the one main action in the dock.
      const btn = el('button', 'btn small secondary', S.download);
      btn.type = 'button';
      btn.setAttribute('aria-label', S.downloadAria(it.name));
      btn.addEventListener('click', () => download(it, btn));
      const del = el('button', 'icon-btn');
      del.type = 'button';
      del.setAttribute('aria-label', S.removeAria(it.name));
      del.append(icon('close'));
      del.addEventListener('click', () => dismiss(it, del));
      btn.disabled = del.disabled = conn !== 'ok';
      li.append(meta, btn, del);
      list.append(li);
    }
    more.hidden = outboxItems.length <= OUTBOX_PREVIEW;
    more.textContent = outboxExpanded ? S.showFewer : S.showAll(outboxItems.length);
    more.setAttribute('aria-expanded', String(outboxExpanded));
  }
  $('showAll').addEventListener('click', () => { outboxExpanded = !outboxExpanded; renderOutbox(); });

  async function download(item, btn) {
    setBusy(btn, true);
    try {
      // A browser download cannot send headers, so the token is traded for a link to this
      // one file. The link stays good for the browser's own retries and resumes.
      const r = await api('/api/v1/outbox/' + item.id + '/link', { method: 'POST' });
      if (!r.ok || !r.data) { if (r.status !== 401) toast(explain(r)); return; }
      const a = document.createElement('a');
      a.href = r.data.url;
      a.download = item.name;
      document.body.append(a);
      a.click();
      a.remove();
      toast(S.downloadStarted);
      setTimeout(check, 2500);
    } catch (e) {
      toast(explain(e));
    } finally {
      setBusy(btn, false);
    }
  }

  // Takes the file off this phone's list. The original stays on the computer.
  async function dismiss(item, btn) {
    setBusy(btn, true);
    try {
      const r = await api('/api/v1/outbox/' + item.id, { method: 'DELETE' });
      if (!r.ok && r.status !== 404) { if (r.status !== 401) toast(explain(r)); return; }
      outboxItems = outboxItems.filter((i) => i.id !== item.id);
      renderOutbox();
    } catch (e) {
      toast(explain(e));
    } finally {
      if (btn.isConnected) setBusy(btn, false);
    }
  }

  // ---------------------------------------------------------------------------------------
  // Clipboard
  // ---------------------------------------------------------------------------------------

  // Longest text the computer accepts for its clipboard.
  const MAX_TEXT_BYTES = 1024 * 1024;

  async function sendText(text, btn) {
    // Checked here too: when a body is over the limit the computer may close the connection
    // before its answer can be read, which would look like a network failure.
    if (new Blob([text]).size > MAX_TEXT_BYTES) { toast(S.tooLong); return false; }
    setBusy(btn, true, S.clipSending);
    try {
      const r = await api('/api/v1/clipboard', {
        method: 'POST',
        headers: { 'Content-Type': 'text/plain; charset=utf-8' },
        body: text,
        timeout: 30000,
      });
      if (r.ok) { toast(S.clipSent); return true; }
      if (r.status !== 401) toast(explain(r));
    } catch (e) {
      toast(explain(e));
    } finally {
      setBusy(btn, false);
      renderConn();
    }
    return false;
  }

  const compose = $('clip');
  compose.addEventListener('input', () => enable($('push'), conn === 'ok' && !!compose.value.trim()));
  $('push').addEventListener('click', async () => {
    const text = compose.value;
    if (!text.trim()) return;
    // Cleared only if what was sent is still what the box holds.
    if (await sendText(text, $('push')) && compose.value === text) {
      compose.value = '';
      renderConn();
    }
  });

  // One tap: read this phone's clipboard and send it. The draft in the box is left alone.
  $('pasteSend').addEventListener('click', async () => {
    const btn = $('pasteSend');
    let text;
    try {
      if (!navigator.clipboard || !navigator.clipboard.readText) throw new Error();
      text = await navigator.clipboard.readText();
    } catch {
      // Refused or unsupported: the manual way still works.
      compose.focus();
      toast(S.pasteDenied);
      return;
    }
    if (!text || !text.trim()) { toast(S.pasteEmpty); return; }
    await sendText(text, btn);
  });

  // Writes `text` to this phone's clipboard the old way, for when the async API refuses.
  function copyByCommand(text) {
    const ta = document.createElement('textarea');
    ta.value = text;
    ta.setAttribute('readonly', '');
    ta.className = 'visually-hidden';
    document.body.append(ta);
    ta.select();
    ta.setSelectionRange(0, text.length);
    let ok = false;
    try { ok = document.execCommand('copy'); } catch {}
    ta.remove();
    return ok;
  }

  // One tap: fetch the computer's clipboard and put it on this phone's. Safari allows the
  // write only within the tap, so the write starts at once with the text still on its way
  // (ClipboardItem takes a promise); elsewhere it happens when the text has arrived.
  $('pull').addEventListener('click', async () => {
    const btn = $('pull');
    setBusy(btn, true, S.pullBusy);
    let fetched = null;
    let refusal = null;
    const textPromise = (async () => {
      const r = await api('/api/v1/clipboard?format=raw', { read: 'text', timeout: 15000 });
      if (r.status === 204) {
        refusal = r.headers.get('X-Lightning-Clipboard-Kind') ? S.clipNotText : S.clipEmpty;
        throw new Error('nothing');
      }
      if (!r.ok) { refusal = r.status === 401 ? '' : explain(r); throw new Error('refused'); }
      fetched = String(r.data);
      return fetched;
    })();
    let copied = false;
    try {
      if (window.ClipboardItem && navigator.clipboard && navigator.clipboard.write) {
        const blob = textPromise.then((t) => new Blob([t], { type: 'text/plain' }));
        await navigator.clipboard.write([new ClipboardItem({ 'text/plain': blob })]);
        copied = true;
      }
    } catch {}
    let failure = null;
    try { await textPromise; } catch (e) { failure = e instanceof Failure ? e : null; }
    try {
      if (fetched === null) {
        if (refusal) toast(refusal);
        else if (failure) toast(explain(failure));
        return;
      }
      if (!copied && navigator.clipboard && navigator.clipboard.writeText) {
        try { await navigator.clipboard.writeText(fetched); copied = true; } catch {}
      }
      if (!copied) copied = copyByCommand(fetched);
      $('pulled').hidden = false;
      $('pulledText').textContent = fetched;
      $('copyAgain').hidden = copied;
      toast(copied ? S.copied : S.copyFailed);
    } finally {
      setBusy(btn, false);
      renderConn();
    }
  });
  $('copyAgain').addEventListener('click', async () => {
    const text = $('pulledText').textContent;
    let ok = false;
    try { await navigator.clipboard.writeText(text); ok = true; } catch { ok = copyByCommand(text); }
    if (ok) $('copyAgain').hidden = true;
    toast(ok ? S.copied : S.copyFailed);
  });

  // ---------------------------------------------------------------------------------------
  // Files to the computer: a queue, one file at a time, each sent in pieces that resume
  // where they stopped when the connection drops.
  // ---------------------------------------------------------------------------------------

  const PIECE = 8 * 1024 * 1024;
  // No byte moved for this long: the connection is dead even if the browser has not noticed.
  const STALL_MS = 30000;
  // Automatic attempts before a file waits for the user (or for the computer to come back).
  const AUTO_RETRIES = 6;

  const queue = [];
  let nextKey = 1;
  let pumping = false;

  class Stop extends Error {
    constructor(kind, transient) { super(kind); this.kind = kind; this.transient = transient; }
  }

  $('files').addEventListener('change', () => {
    const input = $('files');
    for (const file of input.files) {
      queue.push({ key: nextKey++, file, name: file.name, size: file.size, sent: 0, state: 'queued' });
    }
    // Picking the same file again is a new pick.
    input.value = '';
    renderQueue();
    pump();
  });

  async function pump() {
    if (pumping) return;
    pumping = true;
    guard();
    try {
      let item;
      while (conn !== 'revoked' && conn !== 'insecure' && (item = queue.find((i) => i.state === 'queued'))) {
        await send(item);
      }
    } finally {
      pumping = false;
      guard();
      renderQueue();
    }
  }

  async function send(item) {
    item.state = 'sending';
    item.attempts = 0;
    item.restarts = 0;
    item.error = '';
    item.transient = false;
    renderQueue();
    while (item.state === 'sending') {
      try {
        if (!item.uploadId) {
          const r = await api('/api/v1/uploads', { method: 'POST', json: { name: item.name, size: item.size }, timeout: 15000 });
          if (r.status !== 201 || !r.data) throw refusal(r);
          if (item.state !== 'sending') {
            // Cancelled (or cancelled and picked again) while the computer was opening it:
            // nothing may be sent into it, and it must not wait on the computer for its
            // time to live.
            dropUpload(r.data.id);
            return;
          }
          item.uploadId = r.data.id;
          item.sent = 0;
        }
        const end = Math.min(item.sent + PIECE, item.size);
        const res = await putPiece(item, item.sent, end);
        if (res.status === 200 && res.data) {
          item.sent = res.data.offset;
          item.attempts = 0;
          item.resuming = false;
          if (res.data.complete) {
            item.state = 'done';
            item.savedName = res.data.saved_name || item.name;
          }
        } else if (res.status === 409 && res.offset !== null) {
          // Somewhere else than this phone thought: go on from where the computer is.
          item.sent = res.offset;
          if (++item.attempts > AUTO_RETRIES) throw new Stop('409', true);
        } else if (res.status === 404) {
          // The computer dropped the upload (it was away too long): start the file again.
          item.uploadId = null;
          item.sent = 0;
          if (++item.restarts > 1) throw new Stop('upload_lost', false);
        } else {
          throw refusal(res);
        }
      } catch (err) {
        if (item.state !== 'sending') return;
        const stop = err instanceof Stop ? err : new Stop(err instanceof Failure ? err.kind : 'network', true);
        if (stop.kind === CANCELLED_BY_DESKTOP) {
          stoppedByDesktop(item);
          break;
        }
        if (!stop.transient || ++item.attempts > AUTO_RETRIES || conn === 'revoked' || conn === 'insecure') {
          item.state = 'failed';
          item.error = stop.kind;
          item.transient = stop.transient;
          item.resuming = false;
          break;
        }
        item.resuming = true;
        renderQueue();
        await sleep(Math.min(1000 * 2 ** (item.attempts - 1), 15000));
        if (item.state !== 'sending') return;
        await syncOffset(item);
      }
      renderQueue();
    }
    renderQueue();
  }

  // The computer's user pressed Stop for this file (410 `cancelled_by_desktop`, on a piece or
  // when asking where the upload stands). Not a network failure: it is never retried by
  // itself, not even when the connection comes back, and the computer has forgotten the
  // upload, so "Send again" starts the file anew. The queue goes on with the next file, as
  // it does after any file that failed: the user stopped this one, not the rest.
  const CANCELLED_BY_DESKTOP = 'cancelled_by_desktop';
  function stoppedByDesktop(item) {
    item.state = 'failed';
    item.error = CANCELLED_BY_DESKTOP;
    item.transient = false;
    item.resuming = false;
    item.uploadId = null;
    item.sent = 0;
  }

  function refusal(r) {
    const code = r.error || ({ 401: 'unauthorized', 413: 'too_large', 426: 'tls_required', 503: 'busy', 507: 'no_space' })[r.status] || String(r.status);
    // Worth trying again by itself: the computer is busy or briefly unable to answer.
    const transient = r.status === 503 || r.status === 408 || r.status === 502 || r.status === 504;
    return new Stop(code, transient);
  }

  async function syncOffset(item) {
    if (!item.uploadId) return;
    try {
      const r = await api('/api/v1/uploads/' + item.uploadId, { timeout: 8000 });
      if (r.ok && r.data) {
        item.sent = r.data.offset;
        if (r.data.complete) { item.state = 'done'; item.savedName = r.data.saved_name || item.name; }
      } else if (r.error === CANCELLED_BY_DESKTOP) {
        // The piece broke off as a network error; this is why.
        if (item.state === 'sending') stoppedByDesktop(item);
      } else if (r.status === 404) {
        item.uploadId = null;
        item.sent = 0;
      }
    } catch {}
  }

  // One piece, by XHR for its upload progress. Resolves with the answer; rejects with a
  // Failure when the connection fails or stalls, and with a Stop('cancelled') on cancel.
  function putPiece(item, start, end) {
    return new Promise((resolve, reject) => {
      const xhr = new XMLHttpRequest();
      item.xhr = xhr;
      let stalled = false;
      let stallTimer;
      const arm = () => {
        clearTimeout(stallTimer);
        stallTimer = setTimeout(() => { stalled = true; xhr.abort(); }, STALL_MS);
      };
      const done = () => { clearTimeout(stallTimer); item.xhr = null; };
      xhr.open('PUT', '/api/v1/uploads/' + item.uploadId);
      xhr.setRequestHeader('Authorization', 'Bearer ' + token);
      xhr.setRequestHeader('Upload-Offset', String(start));
      xhr.setRequestHeader('Content-Type', 'application/octet-stream');
      xhr.upload.onprogress = (e) => { arm(); progress(item, start + e.loaded); };
      xhr.onprogress = arm;
      xhr.onload = () => {
        done();
        noteAuth(xhr.status);
        let data = null;
        try { data = JSON.parse(xhr.responseText); } catch {}
        const header = xhr.getResponseHeader('Upload-Offset');
        resolve({
          status: xhr.status,
          data: xhr.status === 200 ? data : null,
          error: data && data.error ? data.error : '',
          offset: header !== null && header !== '' ? Number(header) : null,
        });
      };
      xhr.onerror = () => { done(); reject(new Failure('network')); };
      xhr.onabort = () => { done(); reject(stalled ? new Failure('timeout') : new Stop('cancelled', false)); };
      arm();
      xhr.send(item.file.slice(start, end));
    });
  }

  function progress(item, sent) {
    const now = performance.now();
    if (item.sampleAt && now - item.sampleAt >= 400) {
      const rate = ((sent - item.sampleBytes) * 1000) / (now - item.sampleAt);
      item.speed = item.speed ? item.speed * 0.7 + rate * 0.3 : rate;
      item.sampleAt = now;
      item.sampleBytes = sent;
    } else if (!item.sampleAt) {
      item.sampleAt = now;
      item.sampleBytes = sent;
    }
    item.sent = sent;
    renderQueueSoon();
  }

  function cancel(item) {
    const id = item.uploadId;
    const wasSending = item.state === 'sending';
    item.state = 'cancelled';
    item.uploadId = null;
    item.sent = 0;
    if (item.xhr) item.xhr.abort();
    if (id) dropUpload(id);
    if (!wasSending) {
      const at = queue.indexOf(item);
      if (at >= 0) queue.splice(at, 1);
    }
    renderQueue();
    guard();
  }

  // Nothing of a cancelled upload stays on the computer.
  function dropUpload(id) {
    api('/api/v1/uploads/' + id, { method: 'DELETE', timeout: 8000 }).catch(() => {});
  }

  function requeue(item) {
    item.state = 'queued';
    item.error = '';
    item.transient = false;
    item.speed = 0;
    item.sampleAt = 0;
  }

  $('clearDone').addEventListener('click', () => {
    for (let i = queue.length - 1; i >= 0; i--) {
      if (queue[i].state === 'done' || queue[i].state === 'cancelled') queue.splice(i, 1);
    }
    renderQueue();
  });

  let renderPending = false;
  function renderQueueSoon() {
    if (renderPending) return;
    renderPending = true;
    requestAnimationFrame(() => { renderPending = false; renderQueue(); });
  }

  // Rows are kept and updated in place: a row rebuilt under a finger would swallow the tap
  // on its Cancel button.
  function renderQueue() {
    const list = $('queue');
    $('sending').hidden = !queue.length;
    for (const node of [...list.children]) {
      if (!queue.some((i) => i.row === node)) node.remove();
    }
    let total = 0;
    let sent = 0;
    let doneCount = 0;
    let failedCount = 0;
    for (const item of queue) {
      if (!item.row) buildRow(item);
      list.append(item.row);
      updateRow(item);
      if (item.state === 'cancelled') continue;
      total += item.size;
      sent += item.state === 'done' ? item.size : item.sent;
      if (item.state === 'done') doneCount++;
      if (item.state === 'failed') failedCount++;
    }
    const active = queue.filter((i) => i.state === 'sending' || i.state === 'queued');
    const counted = queue.filter((i) => i.state !== 'cancelled').length;
    const pct = total ? Math.floor((sent / total) * 100) : 100;
    const current = queue.filter((i) => i.state !== 'cancelled').findIndex((i) => i.state === 'sending');
    let label;
    if (active.length) label = S.totalSending(current >= 0 ? current + 1 : doneCount + 1, counted, pct);
    else if (doneCount) label = S.totalDone(doneCount, failedCount);
    else if (failedCount) label = S.totalFailed(failedCount);
    else label = S.cancelled;
    $('totalText').textContent = label;
    const bar = $('totalBar');
    bar.firstElementChild.style.transform = 'scaleX(' + (total ? sent / total : 1) + ')';
    bar.setAttribute('aria-valuenow', String(pct));
    bar.classList.toggle('done', !active.length && doneCount > 0 && !failedCount);
    $('keepOpen').hidden = !active.length;
    $('clearDone').hidden = !queue.some((i) => i.state === 'done' || i.state === 'cancelled');
  }

  function buildRow(item) {
    const li = el('li', 'row');
    const meta = el('div', 'meta');
    const name = el('p', 'name', item.name);
    const sub = el('p', 'sub');
    const bar = el('div', 'bar');
    bar.setAttribute('role', 'progressbar');
    bar.setAttribute('aria-valuemin', '0');
    bar.setAttribute('aria-valuemax', '100');
    bar.append(el('span'));
    meta.append(name, sub, bar);
    const action = el('button', 'icon-btn');
    action.type = 'button';
    action.addEventListener('click', () => {
      if (item.state === 'sending' || item.state === 'queued') cancel(item);
      else if (item.state === 'failed' || item.state === 'cancelled') { requeue(item); renderQueue(); pump(); }
    });
    li.append(meta, action);
    item.row = li;
    item.parts = { sub, bar, action };
  }

  function updateRow(item) {
    const { sub, bar, action } = item.parts;
    const pct = item.size ? Math.floor((item.sent / item.size) * 100) : (item.state === 'done' ? 100 : 0);
    let text;
    let tone = '';
    switch (item.state) {
      case 'queued': text = S.waiting; break;
      case 'sending':
        if (item.resuming) text = S.resuming(pct);
        else if (!item.uploadId) text = S.starting;
        else text = S.progress(pct, fmtSize(item.sent), fmtSize(item.size), item.speed > 0 ? fmtSize(Math.round(item.speed)) : '');
        break;
      case 'done':
        text = item.savedName && item.savedName !== item.name ? S.savedAs(item.savedName) : S.sent;
        tone = 'ok';
        break;
      case 'failed': text = explain({ error: item.error, status: Number(item.error) || item.error }); tone = 'bad'; break;
      default: text = S.cancelled;
    }
    sub.textContent = text;
    sub.className = 'sub' + (tone ? ' ' + tone : '');
    const shown = item.state === 'done' ? 1 : item.size ? item.sent / item.size : 0;
    bar.firstElementChild.style.transform = 'scaleX(' + shown + ')';
    // Only a file on its way has a bar; the others say what they are in words.
    bar.hidden = item.state !== 'sending' && item.state !== 'failed';
    bar.classList.toggle('done', item.state === 'done');
    bar.classList.toggle('failed', item.state === 'failed');
    bar.setAttribute('aria-valuenow', String(item.state === 'done' ? 100 : pct));
    bar.setAttribute('aria-label', item.name);
    const kind = item.state === 'sending' || item.state === 'queued' ? 'close'
      : item.state === 'failed' || item.state === 'cancelled' ? 'retry' : '';
    action.hidden = !kind;
    if (kind && action.dataset.kind !== kind) {
      action.replaceChildren(icon(kind));
      action.dataset.kind = kind;
    }
    action.setAttribute('aria-label', kind === 'close' ? S.cancelUpload(item.name) : S.retryUpload(item.name));
  }

  // While anything is on its way: ask before leaving the page (reload, back, closing the
  // tab) and keep the screen on, because a phone that locks freezes the browser.
  const busy = () => queue.some((i) => i.state === 'sending' || i.state === 'queued');
  window.addEventListener('beforeunload', (e) => {
    if (!busy()) return;
    e.preventDefault();
    e.returnValue = '';
  });
  let wakeLock = null;
  async function guard() {
    if (busy()) {
      if (wakeLock || !navigator.wakeLock || document.visibilityState !== 'visible') return;
      try {
        wakeLock = await navigator.wakeLock.request('screen');
        wakeLock.addEventListener('release', () => { wakeLock = null; });
        // Finished while the request was pending.
        if (!busy()) guard();
      } catch {
        // Refused (battery saver): the hint asks to keep the page open instead.
      }
    } else if (wakeLock) {
      const lock = wakeLock;
      wakeLock = null;
      lock.release().catch(() => {});
    }
  }

  // ---------------------------------------------------------------------------------------
  // Add to Home screen
  // ---------------------------------------------------------------------------------------

  let installPrompt = null;
  const standalone = () => matchMedia('(display-mode: standalone)').matches || navigator.standalone === true;
  window.addEventListener('beforeinstallprompt', (e) => {
    e.preventDefault();
    installPrompt = e;
    renderInstallTip();
  });
  function renderInstallTip() {
    // Opened by address: adding this origin to the Home screen would keep the warning.
    const show = !!token && store.get(TIP_KEY) !== 'dismissed' && !standalone() && !moveOffered();
    $('installTip').hidden = !show;
    if (!show) return;
    const ua = navigator.userAgent;
    $('installBody').textContent = /iphone|ipad|ipod/i.test(ua) ? S.installIos
      : /android/i.test(ua) ? S.installAndroid : S.installOther;
    $('installNow').hidden = !installPrompt;
  }
  $('installDismiss').addEventListener('click', () => { store.set(TIP_KEY, 'dismissed'); renderInstallTip(); });
  $('installNow').addEventListener('click', async () => {
    if (!installPrompt) return;
    installPrompt.prompt();
    try { await installPrompt.userChoice; } catch {}
    installPrompt = null;
    store.set(TIP_KEY, 'dismissed');
    renderInstallTip();
  });

  // Moving to the .local name. Opened by address (a pairing QR's fallback link) while the computer has a `.local` name:
  // offer to move there. That origin is the one the iPhone's Home Screen icon opens and the
  // one its root certificate vouches for, but it keeps its own storage, so the pairing is
  // carried over with a one-time code that re-links this same phone (asked for signed in;
  // no token goes into the link). The new page claims it as it claims any pairing link.
  function moveOffered() {
    return !!token && !!localHost && location.protocol === 'https:' && IP_HOST.test(location.hostname);
  }
  function renderMoveTip() {
    const show = moveOffered();
    $('moveTip').hidden = !show;
    if (show) $('moveTitle').textContent = S.moveTitle(localHost);
    renderInstallTip();
  }
  $('moveNow').addEventListener('click', async () => {
    const btn = $('moveNow');
    btn.disabled = true;
    try {
      const r = await api('/api/v1/session/relink', { method: 'POST' });
      const url = r.ok && r.data && typeof r.data.url === 'string' ? r.data.url : '';
      if (url.startsWith(location.protocol + '//' + localHost + ':')) {
        location.assign(url);
        return;
      }
      toast(r.status === 429 ? S.pairTooMany : S.moveFailed);
    } catch {
      toast(S.moveFailed);
    }
    btn.disabled = false;
  });

  // ---------------------------------------------------------------------------------------
  // Pairing
  // ---------------------------------------------------------------------------------------

  const platform = /android/i.test(navigator.userAgent) ? 'android'
    : /iphone|ipad|ipod/i.test(navigator.userAgent) ? 'ios' : undefined;

  function adoptToken(next) {
    token = next;
    store.set(KEY, token);
    authRefusals = 0;
    failures = 0;
    outboxItems = null;
    outboxSig = '';
    conn = token ? 'connecting' : 'unpaired';
    renderConn();
    renderInstallTip();
  }

  // The code works once: if the answer is lost, only a new QR helps.
  async function claim(code, relinking) {
    // A pairing that is known to be gone is simply replaced.
    if (token && !relinking && conn !== 'revoked' && !confirm(S.confirmRepair)) {
      // Declined: the page carries on with the pairing it has.
      check();
      return;
    }
    const before = conn;
    conn = 'pairing';
    renderConn();
    try {
      const r = await api('/api/v1/pair', { method: 'POST', json: { code, platform }, auth: false, timeout: 15000 });
      if (!r.ok || !r.data) {
        conn = before;
        renderConn();
        toast(r.status === 403 || r.status === 404 ? S.pairInvalid
          : r.status === 429 ? S.pairTooMany
          : r.status === 426 ? S.insecureBody : explain(r));
        check();
        return;
      }
      desktopName = r.data.desktop_name;
      store.set(NAME_KEY, desktopName);
      adoptToken(r.data.token);
      toast(r.data.relinked ? S.relinked(desktopName) : S.paired(desktopName));
      check();
    } catch {
      conn = before;
      renderConn();
      toast(S.pairUnreachable);
      check();
    }
  }

  $('saveToken').addEventListener('click', () => {
    const value = $('token').value.trim();
    if (!value) return;
    $('token').value = '';
    $('tokenBox').open = false;
    adoptToken(value);
    toast(S.tokenSaved);
    check();
  });

  function forget() {
    if (!confirm(S.forgetConfirm)) return;
    for (const item of queue.slice()) if (item.state === 'sending' || item.state === 'queued') cancel(item);
    queue.length = 0;
    renderQueue();
    clearTimeout(pollTimer);
    desktopName = '';
    store.set(NAME_KEY, '');
    adoptToken('');
    toast(S.forgotten);
  }
  $('forget').addEventListener('click', forget);
  $('noticeForget').addEventListener('click', forget);
  $('noticeRetry').addEventListener('click', async () => {
    const btn = $('noticeRetry');
    setBusy(btn, true);
    await check();
    setBusy(btn, false);
  });

  const langButtons = [...document.querySelectorAll('.segmented [data-lang]')];
  function chooseLanguage(b) {
    langSetting = b.dataset.lang;
    store.set(LANG_KEY, langSetting === 'auto' ? '' : langSetting);
    applyLanguage();
  }
  for (const b of langButtons) {
    b.addEventListener('click', () => chooseLanguage(b));
    b.addEventListener('keydown', (e) => {
      const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[e.key];
      if (!step) return;
      e.preventDefault();
      const next = langButtons[(langButtons.indexOf(b) + step + langButtons.length) % langButtons.length];
      chooseLanguage(next);
      next.focus();
    });
  }
  window.addEventListener('languagechange', () => { if (langSetting === 'auto') applyLanguage(); });

  // Back in view, or back on a network: look again at once instead of at the next tick.
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState !== 'visible') return;
    guard();
    check();
  });
  window.addEventListener('online', () => check());

  applyLanguage();
  if (pairCode) claim(pairCode, relink); else check();
  // A QR opened in a tab that already shows this page changes only the fragment.
  window.addEventListener('hashchange', () => {
    const link = takeLink();
    if (link.pairCode) claim(link.pairCode, link.relink);
  });
})();
