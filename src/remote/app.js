import { icon } from '../icons.js';
import { formatDroppedPaths } from '../shell-paths.js';
import { Connection } from './connection.js';
import { applyPageTheme, loadDisplay, saveDisplay, spacings, terminalDisplay, textSizes, themes, widths } from './display.js';
import { groupOf, matchSessions, relativeTime, sessionItems, sessionKey, toolLabel } from './sessions.js';
import { TerminalView } from './term-view.js';

// Not a secret: only picks the first screen's wording. The passkey is the device's identity.
const registeredKey = 'cmdn-remote-registered';
const enterKey = 'cmdn-remote-enter';
// The list shows folders or sessions; the wide layout may show the text box under the terminal.
const viewKey = 'cmdn-remote-view';
const wideInputKey = 'cmdn-remote-wide-input';
const sessionPollMs = 30 * 1000;
const sessionLoadingDelay = 300;
const resumingText = 'セッションを開いています…';
const shellLabels = { cmd: 'cmd', powershell: 'PowerShell', wsl: 'WSL' };
const activityLabels = { working: '処理中', blocked: '応答待ち', ready: '入力待ち' };
const uploadTypes = ['image/png', 'image/jpeg', 'image/gif', 'image/webp', 'image/heic'];
const maxIdleMs = 15 * 60 * 1000;
const optionsMaxAge = 90 * 1000;
const versionPollMs = 60 * 1000;
// The web app version this page was built as, and the one it last reloaded into on its own.
const webVersion = document.querySelector('meta[name="cmdn-web-version"]')?.content || '';
const packageVersion = document.querySelector('meta[name="cmdn-package-version"]')?.content || '';
const reloadedKey = 'cmdn-remote-reloaded';
// The screen to come back to after a reload into a newer web app.
const resumeKey = 'cmdn-remote-resume';
const lockReasons = {
  idle: 'しばらく使われていなかったためロックしました',
  session: 'もう一度ロックを解除してください',
  revoked: 'このデバイスの登録が解除されたか、期限が切れました',
};
const extraShapes = {
  back: '<path d="m15 6-6 6 6 6"/>',
  bell: '<path d="M6 8a6 6 0 0 1 12 0c0 7 3 9 3 9H3s3-2 3-9"/><path d="M10.3 21a1.94 1.94 0 0 0 3.4 0"/>',
  image: '<rect x="3" y="3" width="18" height="18" rx="2"/><circle cx="9" cy="9" r="2"/><path d="m21 15-3.1-3.1a2 2 0 0 0-2.8 0L6 21"/>',
  enter: '<path d="m9 10-5 5 5 5"/><path d="M20 4v7a4 4 0 0 1-4 4H4"/>',
  send: '<path d="M12 19V5m-6 6 6-6 6 6"/>',
  keyboard: '<rect x="2" y="5" width="20" height="14" rx="2"/><path d="M6 9h.01M10 9h.01M14 9h.01M18 9h.01M6 13h.01M18 13h.01M8 16h8"/>',
  display: '<path d="m3 17 4.5-10 4.5 10M4.6 13.5h5.8"/><path d="M15 17v-3.6a2.6 2.6 0 0 1 5.2 0V17m0-2.2h-5"/>',
  check: '<path d="M20 6 9 17l-5-5"/>',
  textbox: '<rect x="3" y="6" width="18" height="12" rx="2"/><path d="M7.5 9.5v5"/>',
};

function svg(name) {
  if (!extraShapes[name]) return icon(name);
  const element = icon('plus');
  element.innerHTML = extraShapes[name];
  return element;
}

function el(tag, props = {}, ...children) {
  const element = document.createElement(tag);
  for (const [key, value] of Object.entries(props)) {
    if (key === 'class') element.className = value;
    else if (key.startsWith('on')) element.addEventListener(key.slice(2), value);
    else if (key in element && typeof value !== 'string') element[key] = value;
    else element.setAttribute(key, value);
  }
  element.append(...children.filter(child => child !== null && child !== undefined && child !== false));
  return element;
}

function button(props, ...children) {
  return el('button', { type: 'button', ...props }, ...children);
}

const app = {
  // Authorizes registering this device's passkey right after pairing. Memory only.
  ticket: '',
  // Proof of a passkey unlock. Memory only: a reload or a long absence has to unlock again.
  session: '',
  idleMs: maxIdleMs,
  hiddenAt: 0,
  screen: '',
  lockReason: '',
  // A newer web app version the PC serves.
  update: '',
  // Passkey options fetched ahead of the tap: { kind, publicKey, at }.
  options: null,
  optionsTimer: 0,
  screenGen: 0,
  passkeyUi: null,
  state: null,
  connection: null,
  status: 'offline',
  statusError: '',
  paneId: null,
  attachedPane: null,
  receivingPane: null,
  starting: new Map(),
  pendingOpen: null,
  pairCode: '',
  ctrl: false,
  pushOn: false,
  enter: localStorage.getItem(enterKey) !== 'off',
  natural: null,
  sentNatural: '',
  // Panes the user brought on screen (opened, started, returned to): take their width once attached.
  claimOnAttach: new Set(),
  // The PC lets a client take a pane's width (state.width, protocol 4).
  widthSupported: false,
  drafts: new Map(),
  // Text size, line spacing and theme on this device (display.js).
  display: loadDisplay(),
  // The PC lists its sessions (state.sessions); a cmdn without the session list sends no flag.
  sessionsSupported: false,
  view: localStorage.getItem(viewKey) === 'sessions' ? 'sessions' : 'folders',
  // The last list the PC sent, undefined until the first one.
  sessions: undefined,
  sessionsAsked: 0,
  sessionsShown: false,
  sessionTimer: 0,
  // A session the user picked, until its pane shows in a state: { key, known, until }.
  pendingResume: null,
  wideInput: localStorage.getItem(wideInputKey) === 'on',
};
applyPageTheme(app.display);

// --- layout -------------------------------------------------------------------

// A PC's browser, or a tablet held sideways: the list and the terminal side by side.
const wideQuery = window.matchMedia('(min-width: 900px)');
const coarseQuery = window.matchMedia('(pointer: coarse)');
const isWide = () => wideQuery.matches;
const listVisible = () => isWide() || !app.paneId;
for (const query of [wideQuery, coarseQuery]) {
  query.addEventListener('change', () => { if (app.session && app.screen === 'main') render(); });
}

const root = document.getElementById('app');
const toastElement = el('div', { class: 'toast', role: 'status', hidden: true });
document.body.append(toastElement);
let toastTimer = 0;
const updateBar = el('div', { class: 'update-bar', role: 'status', hidden: true },
  el('span', { class: 'truncate' }, '更新があります'),
  button({ class: 'update-button', onclick: () => reloadInto(app.update) }, '再読み込み'));

function toast(text, kind = '') {
  toastElement.textContent = text;
  toastElement.dataset.kind = kind;
  toastElement.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { toastElement.hidden = true; }, 3200);
}

// --- viewport ---------------------------------------------------------------

function updateViewport() {
  const viewport = window.visualViewport;
  const height = viewport ? viewport.height : window.innerHeight;
  document.documentElement.style.setProperty('--app-height', `${Math.round(height)}px`);
  document.documentElement.style.setProperty('--app-top', `${Math.round(viewport ? viewport.offsetTop : 0)}px`);
  document.body.classList.toggle('keyboard-open', window.innerHeight - height > 120);
}
window.visualViewport?.addEventListener('resize', updateViewport);
window.visualViewport?.addEventListener('scroll', updateViewport);
window.addEventListener('resize', updateViewport);
updateViewport();

// --- state helpers ----------------------------------------------------------

function* allPanes() {
  for (const workspace of app.state?.workspaces || []) {
    for (const tab of workspace.tabs || []) {
      for (const pane of tab.panes || []) yield { workspace, tab, pane };
    }
  }
}

function findPane(id) {
  for (const entry of allPanes()) if (entry.pane.id === id) return entry;
  return null;
}

// The user's name for the tab, else its program's title. An older cmdn sends no title.
function tabName(tab) {
  return tab.name || (typeof tab.title === 'string' ? tab.title : '');
}

function paneTitle({ tab, pane }) {
  const name = tabName(tab) || pane.label || shellLabels[pane.shell] || 'cmd';
  return tab.panes.length > 1 ? `${name} · ${pane.label || shellLabels[pane.shell]} ${pane.number}` : name;
}

function activityBadge(activity) {
  if (!activityLabels[activity]) return null;
  return el('span', { class: 'activity', 'data-activity': activity },
    el('span', { class: 'activity-icon', 'data-activity': activity }),
    el('span', { class: 'activity-label' }, activityLabels[activity]));
}

function shellIcon(shell) {
  const element = svg(shellLabels[shell] ? shell : 'cmd');
  element.classList.add('shell-icon');
  element.dataset.shell = shell;
  return element;
}

// --- connection -------------------------------------------------------------

function connect() {
  app.connection?.close();
  app.connection = new Connection({
    session: app.session,
    onMessage: handleMessage,
    onBinary: bytes => {
      if (app.receivingPane && app.receivingPane === app.attachedPane && app.receivingPane === app.paneId) {
        terminalView.write(bytes);
      }
    },
    onStatus: (status, error = '') => {
      // Disconnecting gave the width back; attaching again on screen takes it again.
      if (status === 'online' && app.status !== 'online' && app.paneId && document.visibilityState === 'visible') {
        app.claimOnAttach.add(app.paneId);
      }
      app.status = status;
      app.statusError = error;
      if (status === 'online') void checkVersion();
      if (status === 'online' && app.sessionsShown) requestSessions();
      if (status !== 'online') {
        app.attachedPane = null;
        app.receivingPane = null;
      }
      renderStatus();
    },
    onAuthFailed: kind => lock(kind),
  });
  app.connection.connect();
}

// fetch with the session. A 401 means it is no longer accepted: lock.
async function authFetch(path, options = {}) {
  const { session } = app;
  const response = await fetch(path, {
    cache: 'no-store',
    ...options,
    headers: { 'X-Cmdn-Session': session, ...options.headers },
  });
  if (response.status === 401) {
    // An answer to an older session must not lock a newer one.
    if (session === app.session) lock('session');
    throw Object.assign(new Error('unauthorized'), { auth: true });
  }
  return response;
}

function send(message) {
  return app.connection?.send(message) || false;
}

function handleMessage(message) {
  switch (message.type) {
    case 'state':
      app.state = message.state || { workspaces: [] };
      app.sessionsSupported = message.sessions === true;
      app.widthSupported = message.width === true;
      handleState();
      break;
    case 'sessions':
      app.sessions = sessionItems(message.items);
      if (listScreen && listVisible() && listTouchHeld()) listTouch.pending = true;
      else if (app.screen === 'main') render();
      break;
    case 'attached':
      app.receivingPane = message.pane;
      if (message.pane !== app.paneId || message.pane !== app.attachedPane) break;
      terminalView.reset(message.cols, message.rows);
      app.sentNatural = '';
      scheduleNaturalSize();
      renderTerminalOverlay();
      break;
    case 'size':
      if (message.pane === app.receivingPane && message.pane === app.paneId) terminalView.setSize(message.cols, message.rows);
      break;
    case 'exit':
      if (message.pane === app.attachedPane) {
        terminalView.writeNotice(`プロセスが終了しました (コード ${message.code ?? '?'})`);
        app.attachedPane = null;
        app.receivingPane = null;
      }
      app.claimOnAttach.delete(message.pane);
      break;
    case 'error':
      // A session that cannot be resumed is answered with an error; nothing will open for it.
      app.pendingResume = null;
      if (!message.reauth) toast(message.message || 'エラーが発生しました', 'error');
      break;
  }
}

// The session a pane resumes, as the PC marks it while the session runs there.
function paneSession(pane) {
  const session = pane.session;
  return typeof session?.tool === 'string' && typeof session.id === 'string' ? sessionKey(session) : '';
}

function handleState() {
  for (const [id, since] of app.starting) {
    const entry = findPane(id);
    if (!entry || entry.pane.running || Date.now() - since > 15000) app.starting.delete(id);
  }
  for (const id of app.claimOnAttach) if (!findPane(id)) app.claimOnAttach.delete(id);
  if (app.pendingOpen) {
    const { workspace, known, until } = app.pendingOpen;
    const created = [...allPanes()].find(entry => entry.workspace.path === workspace && !known.has(entry.pane.id));
    if (created) {
      app.pendingOpen = null;
      app.claimOnAttach.add(created.pane.id);
      openPane(created.pane.id);
      return;
    }
    if (Date.now() > until) app.pendingOpen = null;
  }
  if (app.pendingResume) {
    // The session's running pane, which the PC brought forward, or the one it opened for it.
    const { key, known, until } = app.pendingResume;
    const found = [...allPanes()].find(({ pane }) => paneSession(pane) === key && (pane.running || !known.has(pane.id)));
    if (found) {
      app.pendingResume = null;
      if (toastElement.textContent === resumingText) toastElement.hidden = true;
      if (app.paneId !== found.pane.id) {
        openPane(found.pane.id, true);
        return;
      }
    } else if (Date.now() > until) {
      app.pendingResume = null;
    }
  }
  if (listVisible() && listTouchHeld()) {
    listTouch.pending = true;
    return;
  }
  render();
}

// --- routing ----------------------------------------------------------------

function parseHash() {
  const params = new URLSearchParams(location.hash.slice(1));
  return { pair: params.get('pair') || '', pane: params.get('pane') || '' };
}

function route() {
  const { pair, pane } = parseHash();
  if (pair) {
    app.pairCode = pair.toUpperCase();
    history.replaceState(null, '', pane ? `#pane=${encodeURIComponent(pane)}` : location.pathname);
  }
  // Locked: the #pane link stays and opens after unlocking.
  if (!app.session) {
    if (pair) showPairing();
    else if (!['lock', 'pair', 'passkey'].includes(app.screen)) showLock();
    return;
  }
  if (!app.connection) connect();
  setPane(pane || null);
}

// focus: the user picked it, so on a PC's keyboard typing goes to it.
function openPane(id, focus = false) {
  const focusTerminal = () => { if (focus && isWide() && !coarseQuery.matches) terminalView.focus(); };
  if (app.paneId === id) {
    focusTerminal();
    return;
  }
  app.claimOnAttach.add(id);
  // Side by side, the list stays in view: moving between panes is not a step back.
  if (isWide()) history.replaceState(null, '', `#pane=${encodeURIComponent(id)}`);
  else history.pushState({ fromList: true }, '', `#pane=${encodeURIComponent(id)}`);
  setPane(id);
  focusTerminal();
}

function goBack() {
  if (history.state?.fromList) history.back();
  else {
    history.replaceState(null, '', location.pathname);
    setPane(null);
  }
}

window.addEventListener('popstate', route);
window.addEventListener('hashchange', route);
navigator.serviceWorker?.addEventListener('message', event => {
  const pane = event.data?.type === 'open-pane' && event.data.pane;
  if (!pane) return;
  if (app.session) openPane(pane);
  else history.replaceState(null, '', `#pane=${encodeURIComponent(pane)}`);
});

function setPane(id) {
  if (app.paneId !== id && app.paneId) app.claimOnAttach.delete(app.paneId);
  if (app.paneId !== id && app.attachedPane) {
    send({ type: 'detach' });
    app.attachedPane = null;
    app.receivingPane = null;
  }
  // Each pane keeps its own unsent text; an image path is formatted for that pane's shell.
  if (app.paneId !== id && termScreen) {
    if (app.paneId) app.drafts.set(app.paneId, termScreen.input.value);
    termScreen.input.value = (id && app.drafts.get(id)) || '';
    autosize(termScreen.input);
  }
  app.paneId = id;
  app.ctrl = false;
  render();
}

function syncAttach() {
  if (!app.paneId || app.attachedPane === app.paneId || app.status !== 'online') return;
  const entry = findPane(app.paneId);
  if (!entry?.pane.running) return;
  if (!send({ type: 'attach', pane: app.paneId })) return;
  app.attachedPane = app.paneId;
  // The server may refuse (pane not registered yet after start): let a later state retry.
  clearTimeout(attachTimer);
  attachTimer = setTimeout(() => {
    if (app.attachedPane && app.receivingPane !== app.attachedPane) app.attachedPane = null;
  }, 3000);
}
let attachTimer = 0;

// cmdの幅 is スマホに合わせる and the PC can hand the width over.
function takesWidth() {
  return app.display.width === 'phone' && app.widthSupported;
}

// The pane's PTY takes this screen's size: a queued claim takes the pane, otherwise a new size goes out, which the
// PC applies only while this device has the pane. A claim goes out even when the size is unchanged: the PC may have
// taken the pane back since.
function sendNaturalSize() {
  clearTimeout(naturalTimer);
  naturalTimer = 0;
  const pane = app.attachedPane;
  if (!app.natural || !pane || !takesWidth()) return;
  const key = `${pane}:${app.natural.cols}x${app.natural.rows}`;
  if (app.claimOnAttach.has(pane) && document.visibilityState === 'visible') {
    if (!send({ type: 'claim', pane, ...app.natural })) return;
    app.claimOnAttach.delete(pane);
    app.sentNatural = key;
    return;
  }
  if (key === app.sentNatural || !send({ type: 'resize', pane, ...app.natural })) return;
  app.sentNatural = key;
}

// In the background the PC gets the width back, until this screen is used again.
function releaseWidth() {
  if (app.attachedPane && takesWidth()) send({ type: 'release', pane: app.attachedPane });
}

// --- pairing ----------------------------------------------------------------

function defaultDeviceName() {
  const agent = navigator.userAgent;
  if (/iPhone/.test(agent)) return 'iPhone';
  if (/iPad|Macintosh.*Mobile/.test(agent) || (/Macintosh/.test(agent) && navigator.maxTouchPoints > 1)) return 'iPad';
  if (/Android/.test(agent)) return 'Android';
  if (/Windows/.test(agent)) return 'Windows PC';
  if (/Macintosh/.test(agent)) return 'Mac';
  if (/CrOS/.test(agent)) return 'Chromebook';
  if (/Linux/.test(agent)) return 'Linux PC';
  return 'ブラウザー';
}

function showPairing(reason = '') {
  app.ticket = '';
  enterScreen('pair');
  terminalView.blur();
  const code = el('input', {
    class: 'field-input code-input', id: 'pair-code', value: app.pairCode,
    autocomplete: 'off', autocapitalize: 'characters', spellcheck: false, inputmode: 'text', required: true,
  });
  const name = el('input', { class: 'field-input', id: 'pair-name', value: defaultDeviceName(), maxlength: '40', autocomplete: 'off', required: true });
  const error = el('p', { class: 'form-error', role: 'alert' }, reason);
  const submit = el('button', { class: 'primary-button', type: 'submit' }, '登録');
  code.addEventListener('input', () => {
    const value = code.value.toUpperCase().replace(/[^A-Z0-9]/g, '').slice(0, 8);
    if (value !== code.value) code.value = value;
  });
  const form = el('form', {
    class: 'pair-form',
    onsubmit: async event => {
      event.preventDefault();
      error.textContent = '';
      submit.disabled = true;
      try {
        submit.textContent = 'PCで登録を承認してください…';
        const response = await fetch('/api/pair', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ code: code.value.trim(), name: name.value.trim() || defaultDeviceName() }),
        });
        const body = await response.json().catch(() => ({}));
        if (!response.ok || !body.ticket) {
          error.textContent = typeof body.error === 'string' ? body.error
            : response.status === 403 ? 'このPCと同じTailscaleアカウントで接続してください'
              : 'コードが違うか、有効期限が切れています';
          return;
        }
        app.pairCode = '';
        showCreatePasskey(body.ticket);
      } catch {
        error.textContent = 'PCに接続できません';
      } finally {
        submit.disabled = false;
        submit.textContent = '登録';
      }
    },
  },
  el('label', { class: 'field-label', for: 'pair-code' }, 'ペアリングコード'),
  code,
  el('label', { class: 'field-label', for: 'pair-name' }, 'このデバイスの名前'),
  name,
  error,
  submit);
  root.replaceChildren(el('main', { class: 'pair-screen' },
    el('img', { class: 'pair-logo', src: 'icon-192.png', alt: '' }),
    el('h1', {}, 'cmdn'),
    el('p', { class: 'pair-hint' }, 'PCのcmdnで「ブラウザーから操作」を開き、ペアリングコードを表示してください。'),
    form,
    button({ class: 'text-button forget', onclick: () => showLock() }, '登録済みのパスキーで解除')));
  if (placeUpdateBar(root.firstChild)) return;
  if (!app.pairCode) code.focus();
}

// --- lock and passkeys -------------------------------------------------------

function enterScreen(name) {
  app.screen = name;
  app.screenGen++;
  app.passkeyUi = null;
  app.options = null;
  clearTimeout(app.optionsTimer);
  document.querySelector('.sheet-backdrop')?.remove();
}

// Close everything that used the session and forget what it showed.
function dropSession() {
  toastElement.hidden = true; // the screen that follows says why
  app.connection?.close();
  app.connection = null;
  app.session = '';
  app.hiddenAt = 0;
  setPane(null); // keeps the draft; render() does nothing without a session
  app.state = null;
  app.status = 'offline';
  app.statusError = '';
  app.attachedPane = null;
  app.receivingPane = null;
  app.starting.clear();
  app.pendingOpen = null;
  app.claimOnAttach.clear();
  app.sessionsSupported = false;
  app.sessions = undefined;
  app.sessionsAsked = 0;
  app.pendingResume = null;
  showSessions(false);
  if (listScreen) listScreen.search.value = '';
  terminalView.clear();
}

function lock(reason = '') {
  dropSession();
  showLock(reason);
}

function unlock({ session, idleMs }) {
  app.session = session;
  app.ticket = '';
  localStorage.setItem(registeredKey, '1');
  // The server's idle limit can only shorten the phone's own.
  app.idleMs = Math.min(Number(idleMs) > 0 ? Number(idleMs) : maxIdleMs, maxIdleMs);
  app.hiddenAt = 0;
  // Returning to the pane that was open when the lock came counts as opening it.
  const { pane } = parseHash();
  if (pane) app.claimOnAttach.add(pane);
  route();
  void refreshPushSubscription();
}

function showLock(reason = '') {
  app.lockReason = reason;
  const firstTime = !reason && !localStorage.getItem(registeredKey);
  showPasskeyScreen('get', {
    title: 'cmdn',
    hint: lockReasons[reason] || (firstTime ? '登録済みならそのまま解除。初めてなら「新しく登録する」' : ''),
    label: 'ロックを解除',
    link: '新しく登録する',
  });
}

function showCreatePasskey(ticket) {
  app.ticket = ticket;
  showPasskeyScreen('create', {
    title: 'パスキーを作成',
    hint: '次回からは顔認証・指紋・PINだけで開けます',
    label: 'パスキーを作成',
    link: 'ペアリングをやり直す',
  });
}

function showPasskeyScreen(kind, { title, hint, label, link }) {
  enterScreen(kind === 'create' ? 'passkey' : 'lock');
  terminalView.blur();
  document.title = 'cmdn';
  const ui = {
    kind,
    gen: app.screenGen,
    message: el('p', { class: 'form-error', role: 'alert' }),
    action: el('button', { class: 'primary-button', type: 'button' }, label),
    busy: false,
    loading: null,
  };
  // WebAuthn straight from the tap: iOS refuses it without a user gesture.
  ui.action.addEventListener('click', () => void runCeremony(ui));
  root.replaceChildren(el('main', { class: 'pair-screen passkey-screen' },
    el('img', { class: 'pair-logo', src: 'icon-192.png', alt: '' }),
    el('h1', {}, title),
    el('p', { class: 'pair-hint' }, hint),
    el('div', { class: 'passkey-actions' }, ui.action, ui.message),
    button({ class: 'text-button forget', onclick: () => showPairing() }, link)));
  app.passkeyUi = ui;
  if (placeUpdateBar(root.firstChild)) return;
  void checkPasskeySupport(ui).then(ok => { if (ok) void loadOptions(ui); });
}

const isCurrent = ui => ui.gen === app.screenGen;

function showMessage(ui, text) {
  if (isCurrent(ui)) ui.message.textContent = text;
}

async function checkPasskeySupport(ui) {
  if (!window.PublicKeyCredential || !navigator.credentials) {
    showMessage(ui, 'このブラウザーではパスキーを使えません。iPhoneはSafari、AndroidとPCはChromeかEdgeで開いてください');
    ui.action.disabled = true;
    ui.unsupported = true;
    return false;
  }
  // A PC without Windows Hello or Touch ID can still keep the passkey on a phone, through the QR code it shows.
  if (ui.kind === 'create' && coarseQuery.matches) {
    let available = false;
    try { available = await PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable(); } catch {}
    if (!available) showMessage(ui, 'このデバイスで顔認証・指紋・パスコードのいずれかを設定してください');
  }
  return true;
}

// Registering is authorized by the pairing ticket; logging in needs nothing but the passkey.
async function passkeyPost(ui, path, body) {
  const headers = { 'Content-Type': 'application/json' };
  if (ui.kind === 'create') headers.Authorization = `Bearer ${app.ticket}`;
  const response = await fetch(path, { method: 'POST', cache: 'no-store', headers, body: JSON.stringify(body) });
  return { status: response.status, data: (await response.json().catch(() => null)) || {} };
}

// One request at a time, so the newest challenge is the one kept.
function loadOptions(ui) {
  ui.loading ||= fetchOptions(ui).finally(() => { ui.loading = null; });
  return ui.loading;
}

async function fetchOptions(ui) {
  clearTimeout(app.optionsTimer);
  const path = ui.kind === 'create' ? '/api/passkey/register/options' : '/api/passkey/login/options';
  let result;
  try {
    result = await passkeyPost(ui, path, {});
  } catch {
    showMessage(ui, 'PCに接続できません');
    return null;
  }
  if (!isCurrent(ui)) return null;
  const { status, data } = result;
  if (status === 200 && data.publicKey) {
    app.options = { kind: ui.kind, publicKey: decodeOptions(data.publicKey), at: Date.now() };
    // Keep a fresh challenge ready (it expires after 2 minutes) while the screen is in view.
    app.optionsTimer = setTimeout(() => {
      if (isCurrent(ui) && document.visibilityState === 'visible') void loadOptions(ui);
    }, optionsMaxAge);
    return app.options;
  }
  if (!handlePasskeyStatus(ui, status, data)) showMessage(ui, data.error || `PCがエラーを返しました (${status})`);
  return null;
}

// true when the status moved to another screen or was explained.
function handlePasskeyStatus(ui, status, data) {
  // An expired ticket, or a passkey whose device was removed on the PC: register again.
  if (status === 401 && (ui.kind === 'create' || data.unknownCredential)) {
    showPairing(typeof data.error === 'string' ? data.error
      : ui.kind === 'create' ? 'ペアリングの有効期限が切れました。もう一度コードを入力してください'
        : 'このデバイスの登録は解除されています。PCで新しいペアリングコードを表示してください。');
    return true;
  }
  if (status === 429) {
    showMessage(ui, '失敗が続いたため、しばらく待ってからやり直してください');
    return true;
  }
  return false;
}

function freshOptions(kind) {
  const options = app.options;
  return options?.kind === kind && Date.now() - options.at < optionsMaxAge ? options : null;
}

async function runCeremony(ui) {
  if (ui.busy || ui.unsupported) return;
  ui.busy = true;
  ui.action.disabled = true;
  showMessage(ui, '');
  try {
    // With options at hand nothing is awaited before the WebAuthn call, so the tap still counts.
    let options = freshOptions(ui.kind);
    if (!options) options = await loadOptions(ui);
    if (!options || !isCurrent(ui)) return;
    // A challenge is good for one try.
    app.options = null;
    clearTimeout(app.optionsTimer);
    let credential;
    try {
      credential = ui.kind === 'create'
        ? await navigator.credentials.create({ publicKey: options.publicKey })
        : await navigator.credentials.get({ publicKey: options.publicKey });
    } catch (error) {
      showMessage(ui, ceremonyErrorText(ui.kind, error));
      void loadOptions(ui);
      return;
    }
    if (!isCurrent(ui)) return;
    let result;
    try {
      result = await passkeyPost(ui, ui.kind === 'create' ? '/api/passkey/register' : '/api/passkey/login', encodeCredential(credential));
    } catch {
      showMessage(ui, 'PCに接続できません');
      void loadOptions(ui);
      return;
    }
    if (!isCurrent(ui)) return;
    const { status, data } = result;
    if (status === 200 && data.session) {
      unlock(data);
      return;
    }
    if (status === 401 && data.unknownCredential) {
      // Lets the phone hide the dead passkey from later pickers, where supported.
      PublicKeyCredential.signalUnknownCredential?.({ rpId: options.publicKey.rpId, credentialId: credential.id }).catch(() => {});
    }
    if (handlePasskeyStatus(ui, status, data)) return;
    showMessage(ui, data.error || (ui.kind === 'create' ? 'パスキーを登録できませんでした' : 'ロックを解除できませんでした'));
    void loadOptions(ui);
  } finally {
    ui.busy = false;
    ui.action.disabled = false;
  }
}

function ceremonyErrorText(kind, error) {
  const failed = kind === 'create' ? 'パスキーを作成できませんでした' : 'ロックを解除できませんでした';
  // Cancelled, timed out, or no matching passkey on this phone.
  if (error?.name === 'NotAllowedError') return `${kind === 'create' ? '作成' : '解除'}できませんでした。もう一度お試しください`;
  if (error?.name === 'SecurityError') return 'このアドレスではパスキーを使えません。PCに表示されたQRコードから開いてください';
  if (error?.name === 'InvalidStateError' && kind === 'create') return 'このデバイスのパスキーは作成済みです';
  return `${failed} (${error?.name || 'Error'})`;
}

function decodeOptions(publicKey) {
  const options = { ...publicKey, challenge: base64UrlToBytes(publicKey.challenge) };
  if (publicKey.user) options.user = { ...publicKey.user, id: base64UrlToBytes(publicKey.user.id) };
  for (const key of ['excludeCredentials', 'allowCredentials']) {
    if (Array.isArray(publicKey[key])) options[key] = publicKey[key].map(item => ({ ...item, id: base64UrlToBytes(item.id) }));
  }
  return options;
}

function bytesToBase64Url(buffer) {
  let binary = '';
  for (const byte of new Uint8Array(buffer)) binary += String.fromCharCode(byte);
  return btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

function encodeCredential(credential) {
  const source = credential.response;
  const response = { clientDataJSON: bytesToBase64Url(source.clientDataJSON) };
  if (source.attestationObject) response.attestationObject = bytesToBase64Url(source.attestationObject);
  else {
    response.authenticatorData = bytesToBase64Url(source.authenticatorData);
    response.signature = bytesToBase64Url(source.signature);
    response.userHandle = source.userHandle?.byteLength ? bytesToBase64Url(source.userHandle) : null;
  }
  return { id: credential.id, rawId: bytesToBase64Url(credential.rawId), type: credential.type, response };
}

// Hidden for too long (by the wall clock: timers stop in the background) → lock on return.
function noteHidden() {
  if (!app.hiddenAt) app.hiddenAt = Date.now();
}

function noteShown(restored) {
  const since = app.hiddenAt;
  app.hiddenAt = 0;
  if (app.session) {
    const away = Date.now() - since;
    // A page restored from the back/forward cache counts as opening the app; a clock that went back, as too long.
    if (restored) lock();
    else if (since && (away < 0 || away >= app.idleMs)) lock('idle');
    return;
  }
  // Not during a ceremony: a new challenge would void the one being signed (the OS sheet may hide the page).
  const ui = app.passkeyUi;
  if (ui && isCurrent(ui) && !ui.unsupported && !ui.busy && !freshOptions(ui.kind)) void loadOptions(ui);
}

// Registered before any Connection so a stale session is dropped before it tries to reconnect.
document.addEventListener('visibilitychange', () => {
  if (document.visibilityState === 'hidden') {
    noteHidden();
    releaseWidth();
  } else {
    noteShown(false);
    void checkVersion();
    // Coming back to the open terminal takes the size; after a reconnect the claim waits for the re-attach.
    if (app.session && app.paneId) {
      app.claimOnAttach.add(app.paneId);
      scheduleNaturalSize();
    }
    if (app.sessionsShown) requestSessions();
  }
});
window.addEventListener('pagehide', () => {
  noteHidden();
  releaseWidth();
});
window.addEventListener('pageshow', event => {
  if (!event.persisted) return;
  noteShown(true);
  void checkVersion();
});

// --- updates ----------------------------------------------------------------

// Asks which web app the PC serves now. Not a use of the phone: no session, and the idle lock is unaffected.
let checkingVersion = false;
async function checkVersion() {
  if (!webVersion || checkingVersion) return;
  checkingVersion = true;
  try {
    const response = await fetch('/api/web-version', { cache: 'no-store' });
    const version = response.ok ? (await response.json()).version : '';
    if (typeof version === 'string' && version) {
      app.update = version === webVersion ? '' : version;
      offerUpdate();
    }
  } catch {
    // Offline, or a cmdn without updates: the next check tries again.
  } finally {
    checkingVersion = false;
  }
}
setInterval(() => { if (document.visibilityState === 'visible') void checkVersion(); }, versionPollMs);

// Remembered per version, so a reload that does not bring it is not repeated on its own.
function reloadInto(version) {
  sessionStorage.setItem(reloadedKey, version);
  sessionStorage.setItem(resumeKey, JSON.stringify({ screen: app.screen, reason: app.screen === 'lock' ? app.lockReason : '' }));
  location.reload();
}

// Nothing would be lost: the lock screen outside a passkey prompt, or an untouched pairing form. Never the passkey
// step: its ticket lives in memory and the pairing code is spent.
function reloadable() {
  if (app.screen === 'lock') return !app.passkeyUi?.busy;
  if (app.screen !== 'pair') return false;
  const form = document.querySelector('.pair-form');
  return !!form && !form.elements['pair-code'].value && form.elements['pair-name'].value === defaultDeviceName()
    && !form.querySelector('.form-error').textContent && !form.querySelector('[type=submit]').disabled;
}

// true when the page is reloading.
function offerUpdate() {
  if (app.update && reloadable() && sessionStorage.getItem(reloadedKey) !== app.update) {
    reloadInto(app.update);
    return true;
  }
  updateBar.hidden = !app.update || app.screen === 'passkey';
  return false;
}

// Under the top bar, or at the end of the lock and pairing screens. true when the page is reloading.
function placeUpdateBar(screen) {
  const status = screen.querySelector(':scope > .conn-status');
  if (status) {
    if (status.previousSibling !== updateBar) status.before(updateBar);
  } else if (screen.lastChild !== updateBar) {
    screen.append(updateBar);
  }
  return offerUpdate();
}

// --- list -------------------------------------------------------------------

// Folders the user closed on the list, by path. The list is rebuilt on every state update, so this
// lives in storage, not in the DOM.
const collapsedKey = 'cmdn-remote-collapsed';
const collapsedMax = 100;

function loadCollapsed() {
  try {
    const value = JSON.parse(localStorage.getItem(collapsedKey));
    return Array.isArray(value) ? value.filter(item => typeof item === 'string') : [];
  } catch {
    return [];
  }
}

function toggleCollapsed(path) {
  const paths = loadCollapsed();
  const at = paths.indexOf(path);
  if (at >= 0) paths.splice(at, 1);
  else paths.push(path);
  try { localStorage.setItem(collapsedKey, JSON.stringify(paths.slice(-collapsedMax))); } catch { /* storage full or blocked: the state just won't stick */ }
}

function urgentActivity(workspace) {
  const found = new Set((workspace.tabs || []).flatMap(tab => (tab.panes || []).map(pane => pane.activity)));
  return ['blocked', 'ready', 'working'].find(activity => found.has(activity)) || '';
}

let listScreen = null;

// Newest activity first. The sort is stable, so ties, and a PC that sends no updatedAt, keep the PC's order.
function sortedWorkspaces() {
  const time = workspace => (Number.isFinite(workspace.updatedAt) ? workspace.updatedAt : 0);
  return [...(app.state?.workspaces || [])].sort((a, b) => time(b) - time(a));
}

// A re-order under a finger could make a tap land on another folder, so state updates wait
// until the touch is over and its click has been handled.
const listTouch = { fingers: 0, at: 0, timer: 0, pending: false };

function listTouchHeld() {
  // A touch whose end was lost (the list was replaced under it) must not freeze the list.
  return listTouch.timer !== 0 || (listTouch.fingers > 0 && Date.now() - listTouch.at < 10000);
}

function trackListTouch(body) {
  const touch = event => {
    listTouch.at = Date.now();
    listTouch.fingers = event.type === 'touchend' || event.type === 'touchcancel' ? event.touches.length : Math.max(1, event.touches.length);
    if (event.type === 'touchstart') {
      clearTimeout(listTouch.timer);
      listTouch.timer = 0;
    } else if (!listTouch.fingers && event.type !== 'touchmove') {
      listTouch.timer = setTimeout(() => {
        listTouch.timer = 0;
        if (listTouch.pending) {
          listTouch.pending = false;
          render();
        }
      }, 300);
    }
  };
  for (const type of ['touchstart', 'touchmove', 'touchend', 'touchcancel']) body.addEventListener(type, touch, { passive: true });
}

function buildListScreen() {
  const tab = (view, label) => button({
    class: 'segment', role: 'tab', 'aria-controls': 'list-body',
    onclick: () => setView(view),
    onkeydown: event => {
      const next = { ArrowLeft: 'folders', ArrowRight: 'sessions', Home: 'folders', End: 'sessions' }[event.key];
      if (!next) return;
      event.preventDefault();
      setView(next);
      listScreen.tabs[next].focus();
    },
  }, label);
  listScreen = {
    status: el('div', { class: 'conn-status', role: 'status' }),
    body: el('div', { class: 'list-body', id: 'list-body' }),
    bell: button({ class: 'icon-button', 'aria-label': '通知', title: '通知', onclick: togglePush }, svg('bell')),
    newTab: button({ class: 'icon-button', 'aria-label': '新しいタブ', title: '新しいタブ', onclick: () => showNewTab() }, svg('plus')),
    title: el('h1', { class: 'top-title' }, 'cmdn'),
    tabs: { folders: tab('folders', 'フォルダー'), sessions: tab('sessions', 'セッション') },
    search: el('input', {
      class: 'session-search-input', type: 'search', placeholder: '検索', 'aria-label': 'セッションを検索',
      autocomplete: 'off', autocapitalize: 'off', spellcheck: false, enterkeyhint: 'search',
    }),
    clear: button({ class: 'icon-button', 'aria-label': '検索をクリア', title: '検索をクリア', hidden: true }, svg('close')),
    // Each view's own scroll position, kept while the other is shown or the list is hidden.
    scroll: { folders: 0, sessions: 0 },
    reshown: false,
    showing: '',
    rendered: '',
  };
  const { search, clear } = listScreen;
  const clearSearch = () => {
    search.value = '';
    renderList();
    search.focus();
  };
  search.addEventListener('input', () => renderList());
  search.addEventListener('keydown', event => {
    if (event.isComposing) return;
    if (event.key === 'Escape' && search.value) {
      event.preventDefault();
      clearSearch();
    } else if (event.key === 'Enter') {
      // Closes the on-screen keyboard; the results are already on screen.
      event.preventDefault();
      if (coarseQuery.matches) search.blur();
      else listScreen.body.querySelector('.session-row')?.focus();
    }
  });
  clear.addEventListener('click', clearSearch);
  listScreen.switcher = el('div', { class: 'segmented view-switch', role: 'tablist', 'aria-label': '一覧' },
    listScreen.tabs.folders, listScreen.tabs.sessions);
  listScreen.searchBar = el('div', { class: 'session-search' }, svg('search'), search, clear);
  listScreen.element = el('div', { class: 'screen list-screen' },
    el('header', { class: 'top-bar' },
      listScreen.title,
      listScreen.switcher,
      displayButton(),
      listScreen.bell,
      listScreen.newTab),
    listScreen.status,
    listScreen.searchBar,
    listScreen.body);
  trackListTouch(listScreen.body);
  void updateBell();
}

// The view on screen: sessions only when the PC lists them.
function currentView() {
  return app.sessionsSupported && app.view === 'sessions' ? 'sessions' : 'folders';
}

function setView(view) {
  if (app.view === view) return;
  app.view = view;
  try { localStorage.setItem(viewKey, view); } catch { /* storage full or blocked: the choice lasts until reload */ }
  render();
}

function renderList() {
  const view = currentView();
  const { body } = listScreen;
  // A view switched in, or a list shown again, goes back to where it was scrolled.
  let restore = listScreen.reshown;
  listScreen.reshown = false;
  if (listScreen.showing !== view) {
    if (listScreen.showing && !restore) listScreen.scroll[listScreen.showing] = body.scrollTop;
    listScreen.showing = view;
    listScreen.rendered = '';
    restore = true;
  }
  const workspaces = sortedWorkspaces();
  listScreen.newTab.hidden = !workspaces.some(w => w.canAdd !== false);
  listScreen.title.hidden = app.sessionsSupported;
  listScreen.switcher.hidden = !app.sessionsSupported;
  for (const [name, tab] of Object.entries(listScreen.tabs)) {
    tab.setAttribute('aria-selected', String(name === view));
    tab.tabIndex = name === view ? 0 : -1;
  }
  listScreen.searchBar.hidden = view !== 'sessions';
  listScreen.clear.hidden = !listScreen.search.value;
  body.setAttribute('role', app.sessionsSupported ? 'tabpanel' : 'region');
  body.setAttribute('aria-label', view === 'sessions' ? 'セッション' : 'フォルダー');
  if (view === 'sessions') renderSessionRows();
  else renderFolders(workspaces);
  if (restore) body.scrollTop = listScreen.scroll[view];
}

// The lock and the versions end both lists.
function listFooter() {
  return [
    button({ class: 'text-button forget', onclick: () => lock() }, 'ロックする'),
    el('p', { class: 'version-line' }, [`cmdn ${packageVersion}`.trim(), webVersion].filter(Boolean).join(' · ')),
  ];
}

function renderFolders(workspaces) {
  const collapsed = loadCollapsed();
  const groups = workspaces.map((workspace, index) => {
    const closed = collapsed.includes(workspace.path);
    const tabsId = `workspace-tabs-${index}`;
    // A closed folder still surfaces its most urgent pane, so a question waiting there stays visible.
    const urgent = closed ? urgentActivity(workspace) : '';
    return el('section', { class: `workspace${closed ? ' is-collapsed' : ''}` },
      button({
        class: 'workspace-head',
        'aria-expanded': String(!closed),
        'aria-controls': tabsId,
        onclick: () => { toggleCollapsed(workspace.path); renderList(); },
      },
        svg('folder'),
        el('div', { class: 'workspace-text' },
          el('div', { class: 'workspace-name truncate' }, workspace.name || workspace.path),
          el('div', { class: 'workspace-path truncate' }, workspace.path)),
        activityBadge(urgent),
        svg('chevronDown')),
      el('div', { id: tabsId, hidden: closed },
        ...(closed ? [] : (workspace.tabs || []).map((tab, i) => renderTab(workspace, tab, i)))));
  });
  if (!app.state) groups.push(el('p', { class: 'empty' }, '接続しています…'));
  else if (!workspaces.length) groups.push(el('p', { class: 'empty' }, 'PCのcmdnで開いているフォルダーはありません'));
  listScreen.body.replaceChildren(...groups, ...listFooter());
}

function renderTab(workspace, tab, index) {
  const panes = tab.panes || [];
  if (panes.length === 1) {
    return el('div', { class: `tab${tab.active ? ' is-active' : ''}` }, paneRow({ workspace, tab, pane: panes[0] }, tabName(tab) || panes[0].label || shellLabels[panes[0].shell]));
  }
  return el('div', { class: `tab${tab.active ? ' is-active' : ''}` },
    el('div', { class: 'tab-head truncate' }, tabName(tab) || `タブ ${index + 1}`),
    ...panes.map(pane => paneRow({ workspace, tab, pane }, `${pane.label || shellLabels[pane.shell]} ${pane.number}`, true)));
}

function paneRow({ pane }, label, nested = false) {
  const starting = app.starting.has(pane.id);
  const open = () => openPane(pane.id, true);
  // Side by side, the pane in the terminal is marked in the list.
  const current = isWide() && pane.id === app.paneId;
  return el('div', { class: `pane-row${nested ? ' is-nested' : ''}${current ? ' is-current' : ''}` },
    button({ class: 'pane-open', onclick: open, ...(current ? { 'aria-current': 'true' } : {}) },
      shellIcon(pane.shell),
      el('span', { class: 'pane-label truncate' }, label),
      activityBadge(pane.activity)),
    pane.running ? null : button({
      class: 'start-button',
      disabled: starting,
      onclick: () => { startPane(pane.id); open(); },
    }, starting ? '起動中…' : '起動'));
}

// --- sessions -----------------------------------------------------------------

// Asked for when the list comes into view and every 30 s while it stays there.
function showSessions(shown) {
  if (shown === app.sessionsShown) return;
  app.sessionsShown = shown;
  clearInterval(app.sessionTimer);
  app.sessionTimer = 0;
  if (!shown) return;
  requestSessions();
  app.sessionTimer = setInterval(() => {
    if (document.visibilityState === 'visible') requestSessions();
  }, sessionPollMs);
}

function requestSessions() {
  if (!app.sessionsShown || app.status !== 'online' || !send({ type: 'sessions' })) return;
  if (app.sessions !== undefined || app.sessionsAsked) return;
  // Only a slow first answer shows that it is loading.
  app.sessionsAsked = Date.now();
  setTimeout(() => { if (app.sessions === undefined && app.screen === 'main') render(); }, sessionLoadingDelay + 20);
}

function renderSessionRows() {
  const { body } = listScreen;
  const now = Date.now();
  if (app.sessions === undefined) {
    const slow = app.sessionsAsked && now - app.sessionsAsked >= sessionLoadingDelay;
    const text = !app.state ? '接続しています…' : slow ? '読み込み中…' : '';
    const signature = `loading:${text}`;
    if (listScreen.rendered === signature) return;
    listScreen.rendered = signature;
    body.replaceChildren(...(text ? [el('p', { class: 'empty' }, text)] : []));
    return;
  }
  const shown = matchSessions(app.sessions, listScreen.search.value);
  // Skip the work while nothing on screen would change; the times move on each minute.
  const signature = JSON.stringify([Math.floor(now / 60_000), listScreen.search.value, shown]);
  if (signature === listScreen.rendered) return;
  listScreen.rendered = signature;
  const content = [];
  let section = null;
  let group = '';
  for (const item of shown) {
    const name = groupOf(item.updated, now);
    if (name !== group) {
      group = name;
      section = el('section', { class: 'session-group', 'aria-label': name }, el('h2', { class: 'session-group-title' }, name));
      content.push(section);
    }
    section.append(sessionRow(item, now));
  }
  if (!shown.length) content.push(el('p', { class: 'empty' }, 'セッションはありません'));
  body.replaceChildren(...content, ...listFooter());
}

function sessionRow(item, now) {
  const tool = toolLabel(item.tool);
  const time = relativeTime(item.updated, now);
  const folder = item.folder || item.path;
  return button({
    class: 'session-row',
    title: `${item.title}\n${item.path}`,
    'aria-label': `${item.title}、${folder}、${tool}、${time}`,
    onclick: () => resumeSession(item),
  },
    el('span', { class: 'session-title truncate' }, item.title),
    el('span', { class: 'session-meta', 'aria-hidden': 'true' },
      el('span', { class: 'session-folder truncate' }, folder),
      el('span', { class: 'session-tool', 'data-tool': item.tool }, tool),
      el('span', { class: 'session-time' }, time)));
}

// The PC opens the session's folder if needed and resumes it in a new tab, or brings its running tab forward.
function resumeSession(item) {
  if (!send({ type: 'resume-session', tool: item.tool, id: item.id })) {
    toast('PCに接続していません', 'error');
    return;
  }
  // The on-screen keyboard would stay over the terminal.
  if (coarseQuery.matches) document.activeElement?.blur?.();
  const key = sessionKey(item);
  const running = [...allPanes()].find(({ pane }) => paneSession(pane) === key && pane.running);
  if (running) {
    app.pendingResume = null;
    openPane(running.pane.id, true);
    return;
  }
  app.pendingResume = { key, known: new Set([...allPanes()].map(entry => entry.pane.id)), until: Date.now() + 20000 };
  toast(resumingText);
}

function startPane(id) {
  if (!send({ type: 'start', pane: id })) {
    toast('PCに接続していません', 'error');
    return;
  }
  app.starting.set(id, Date.now());
  app.claimOnAttach.add(id);
  render();
}

function renderStatus() {
  const text = app.status === 'online' ? ''
    : app.status === 'connecting' ? '接続しています…'
      : `PCに接続できません${app.statusError ? `: ${app.statusError}` : ''}。再接続します…`;
  for (const target of [listScreen?.status, termScreen?.status]) {
    if (!target) continue;
    target.textContent = text;
    target.hidden = !text;
  }
  if (app.status === 'online') syncAttach();
  renderTerminalOverlay();
}

// --- new tab ----------------------------------------------------------------

function showNewTab() {
  const workspaces = sortedWorkspaces().filter(w => w.canAdd !== false);
  const current = app.paneId && findPane(app.paneId)?.workspace.path;
  let selected = [current, app.state?.activeWorkspace].find(path => workspaces.some(w => w.path === path)) || workspaces[0]?.path;
  const close = () => sheet.remove();
  const list = el('div', { class: 'sheet-list', role: 'radiogroup', 'aria-label': 'フォルダー' });
  const renderChoices = () => list.replaceChildren(...workspaces.map(workspace => button({
    class: 'sheet-choice',
    role: 'radio',
    'aria-checked': String(workspace.path === selected),
    onclick: () => { selected = workspace.path; renderChoices(); },
  }, svg('folder'), el('span', { class: 'sheet-choice-text' },
    el('span', { class: 'truncate' }, workspace.name || workspace.path),
    el('span', { class: 'workspace-path truncate' }, workspace.path)))));
  renderChoices();
  const shells = el('div', { class: 'sheet-shells' }, ...Object.entries(shellLabels).map(([shell, label]) => button({
    class: 'shell-button',
    disabled: !workspaces.length,
    onclick: () => {
      if (!selected) return;
      if (!send({ type: 'open-tab', workspace: selected, shell })) {
        toast('PCに接続していません', 'error');
        return;
      }
      const known = new Set([...allPanes()].map(entry => entry.pane.id));
      app.pendingOpen = { workspace: selected, known, until: Date.now() + 20000 };
      toast('タブを開いています…');
      close();
    },
  }, shellIcon(shell), label)));
  const sheet = el('div', { class: 'sheet-backdrop', onclick: event => { if (event.target === sheet) close(); } },
    el('div', { class: 'sheet', role: 'dialog', 'aria-modal': 'true', 'aria-label': '新しいタブ' },
      el('div', { class: 'sheet-head' },
        el('h2', {}, '新しいタブ'),
        button({ class: 'icon-button', 'aria-label': '閉じる', onclick: close }, svg('close'))),
      workspaces.length ? list : el('p', { class: 'empty' }, 'PCのcmdnでフォルダーを開いてください'),
      shells));
  document.body.append(sheet);
}

// --- display ----------------------------------------------------------------

function displayButton() {
  return button({ class: 'icon-button', 'aria-label': '表示', title: '表示', onclick: showDisplay }, svg('display'));
}

function setDisplay(key, id) {
  if (app.display[key] === id) return;
  if (key === 'width' && id === 'pc') releaseWidth();
  app.display = { ...app.display, [key]: id };
  saveDisplay(app.display);
  applyPageTheme(app.display);
  terminalView.setDisplay(terminalDisplay(app.display));
  if (key === 'width' && id === 'phone' && app.paneId) {
    app.claimOnAttach.add(app.paneId);
    app.sentNatural = '';
    scheduleNaturalSize();
  }
}

// Each choice applies at once; the backdrop stays clear so the screen behind shows it.
function showDisplay() {
  document.querySelector('.sheet-backdrop')?.remove();
  // The on-screen keyboard would cover the sheet.
  document.activeElement?.blur?.();
  const radios = [];
  const sync = () => {
    for (const radio of radios) radio.element.setAttribute('aria-checked', String(app.display[radio.key] === radio.id));
  };
  const group = (key, label, options, kind, content) => el('div', {},
    el('div', { class: 'setting-label', id: `display-${key}` }, label),
    el('div', { class: kind, role: 'radiogroup', 'aria-labelledby': `display-${key}` }, ...options.map(option => {
      const element = button({
        class: kind === 'segmented' ? 'segment' : 'theme-choice',
        role: 'radio',
        onclick: () => { setDisplay(key, option.id); sync(); },
      }, ...content(option));
      radios.push({ key, id: option.id, element });
      return element;
    })));
  const styled = (element, styles) => {
    for (const [name, value] of Object.entries(styles)) element.style.setProperty(name, value);
    return element;
  };
  const close = () => sheet.remove();
  const sheet = el('div', { class: 'sheet-backdrop is-clear', onclick: event => { if (event.target === sheet) close(); } },
    el('div', { class: 'sheet display-sheet', role: 'dialog', 'aria-modal': 'true', 'aria-label': '表示' },
      el('div', { class: 'sheet-head' },
        el('h2', {}, '表示'),
        button({ class: 'icon-button', 'aria-label': '閉じる', onclick: close }, svg('close'))),
      el('div', { class: 'display-settings' },
        group('size', '文字サイズ', textSizes, 'segmented', size => [styled(el('span', {}, size.label), { 'font-size': `${size.font}px` })]),
        group('spacing', '行間', spacings, 'segmented', spacing => [spacing.label]),
        group('width', 'cmdの幅', widths, 'segmented', width => [(isWide() && width.wideLabel) || width.label]),
        // Each choice is drawn in its own colours.
        group('theme', 'テーマ', themes, 'theme-grid', theme => {
          const colors = theme.terminal;
          return [styled(el('span', { class: 'theme-swatch' },
            el('span', { class: 'theme-text' },
              el('span', { class: 'theme-name truncate' }, theme.label),
              el('span', { class: 'theme-dots' }, ...['red', 'yellow', 'green', 'cyan', 'blue', 'magenta']
                .map(name => styled(el('span', { class: 'theme-dot' }), { background: colors[name] })))),
            svg('check')),
          { '--swatch-background': colors.background, '--swatch-text': colors.foreground })];
        }))));
  sync();
  document.body.append(sheet);
}

// --- terminal ---------------------------------------------------------------

let termScreen = null;

const terminalView = new TerminalView({
  onInput: data => {
    if (app.ctrl && data.length === 1) {
      data = controlChar(data) ?? data;
      setCtrl(false);
    }
    sendInput(data);
  },
  onNaturalSize: (cols, rows) => {
    app.natural = { cols, rows };
    scheduleNaturalSize();
  },
  // A text box grown by a long message should not shrink the PTY.
  extraHeight: () => (termScreen ? Math.max(0, termScreen.input.offsetHeight - 40) : 0),
  // A touch screen typing into a text box has its keyboard up.
  keyboardOpen: () => coarseQuery.matches && !!document.activeElement?.matches?.('textarea, input[type=text], input[type=search], input:not([type])'),
  display: terminalDisplay(app.display),
});
let naturalTimer = 0;

// Rotating, unfolding or resizing the window sends one size once it settles, so the program redraws once.
function scheduleNaturalSize() {
  clearTimeout(naturalTimer);
  naturalTimer = setTimeout(sendNaturalSize, 150);
}

function controlChar(char) {
  if (char === '?') return '\x7f';
  const code = char.toUpperCase().charCodeAt(0);
  if (code === 32) return '\x00';
  if (code >= 64 && code <= 95) return String.fromCharCode(code - 64);
  return null;
}

function sendInput(data) {
  if (!data || !app.attachedPane) {
    if (data) toast('PCに接続していません', 'error');
    return false;
  }
  // Typing takes the width, at the size the screen has now.
  const claim = takesWidth();
  if (claim && naturalTimer) sendNaturalSize();
  const sent = send({ type: 'input', pane: app.attachedPane, data, claim });
  if (!sent) toast('PCに接続していません', 'error');
  return sent;
}

function setCtrl(on) {
  app.ctrl = on;
  termScreen?.ctrl.setAttribute('aria-pressed', String(on));
}

function arrow(direction) {
  if (app.ctrl) {
    setCtrl(false);
    return `\x1b[1;5${direction}`;
  }
  return `${terminalView.applicationCursor ? '\x1bO' : '\x1b['}${direction}`;
}

function keyButton(label, ariaLabel, action, extra = {}) {
  return button({
    class: 'key',
    'aria-label': ariaLabel,
    // Keep the text box focused so the on-screen keyboard stays up.
    onmousedown: event => event.preventDefault(),
    onclick: action,
    ...extra,
  }, label);
}

function buildTerminalScreen() {
  const input = el('textarea', {
    class: 'send-input', rows: 1, placeholder: '入力', 'aria-label': '送信するテキスト',
    autocomplete: 'off', autocapitalize: 'off', spellcheck: false, enterkeyhint: 'send',
  });
  let compositionEnd = 0;
  input.addEventListener('compositionend', () => { compositionEnd = performance.now(); });
  input.addEventListener('keydown', event => {
    if (event.key !== 'Enter' || event.shiftKey) return;
    if (event.isComposing || event.keyCode === 229 || performance.now() - compositionEnd < 80) return;
    event.preventDefault();
    submitText();
  });
  input.addEventListener('input', () => autosize(input));

  const fileInput = el('input', { type: 'file', accept: 'image/*', hidden: true, onchange: () => uploadImage(fileInput) });
  const ctrl = keyButton('Ctrl', 'Ctrl', () => setCtrl(!app.ctrl), { 'aria-pressed': 'false' });
  const enter = button({
    class: 'icon-button enter-toggle',
    'aria-label': '送信時にEnterを押す',
    title: '送信時にEnterを押す',
    'aria-pressed': String(app.enter),
    onmousedown: event => event.preventDefault(),
    onclick: () => {
      app.enter = !app.enter;
      localStorage.setItem(enterKey, app.enter ? 'on' : 'off');
      enter.setAttribute('aria-pressed', String(app.enter));
    },
  }, svg('enter'));

  const screen = {
    input,
    ctrl,
    title: el('div', { class: 'term-title truncate' }),
    subtitle: el('div', { class: 'term-subtitle truncate' }),
    shell: el('span', { class: 'term-shell' }),
    activity: el('span', { class: 'term-activity' }),
    status: el('div', { class: 'conn-status', role: 'status' }),
    overlay: el('div', { class: 'term-overlay', hidden: true }),
    area: el('div', { class: 'term-area' }),
    // The wide layout: the folder's panes across the top, as the PC's own tabs.
    tabs: el('div', { class: 'tab-strip', role: 'tablist', 'aria-label': 'タブ' }),
    inputToggle: button({
      class: 'icon-button', 'aria-label': '入力欄', title: '入力欄', 'aria-pressed': String(app.wideInput),
      onclick: () => {
        app.wideInput = !app.wideInput;
        try { localStorage.setItem(wideInputKey, app.wideInput ? 'on' : 'off'); } catch { /* lasts until reload */ }
        screen.inputToggle.setAttribute('aria-pressed', String(app.wideInput));
        screen.element.classList.toggle('has-input', app.wideInput);
        if (app.wideInput) input.focus();
        else terminalView.focus();
      },
    }, svg('textbox')),
  };
  screen.element = el('div', { class: `screen term-screen${app.wideInput ? ' has-input' : ''}` },
    el('header', { class: 'tab-bar' }, screen.tabs, screen.inputToggle),
    el('header', { class: 'top-bar' },
      button({ class: 'icon-button', 'aria-label': '一覧に戻る', onclick: goBack }, svg('back')),
      screen.shell,
      el('div', { class: 'term-heading' }, screen.title, screen.subtitle),
      screen.activity,
      displayButton(),
      button({
        class: 'icon-button', 'aria-label': 'キーボードで直接入力', title: 'キーボードで直接入力',
        onclick: () => terminalView.focus(),
      }, svg('keyboard'))),
    screen.status,
    screen.area,
    el('div', { class: 'key-bar', role: 'toolbar', 'aria-label': '特殊キー' },
      keyButton('Esc', 'Esc', () => sendKey('\x1b')),
      keyButton('Tab', 'Tab', () => sendKey('\t')),
      keyButton('⇧Tab', 'Shift+Tab', () => sendKey('\x1b[Z')),
      keyButton('↑', '上', () => sendInput(arrow('A'))),
      keyButton('↓', '下', () => sendInput(arrow('B'))),
      keyButton('⏎', 'Enter', () => sendKey('\r')),
      ctrl,
      keyButton('^C', 'Ctrl+C', () => sendKey('\x03')),
      keyButton('←', '左', () => sendInput(arrow('D'))),
      keyButton('→', '右', () => sendInput(arrow('C')))),
    el('form', { class: 'send-row', onsubmit: event => { event.preventDefault(); submitText(); } },
      button({
        class: 'icon-button', 'aria-label': '画像を送る', title: '画像を送る',
        onclick: () => fileInput.click(),
      }, svg('image')),
      fileInput,
      input,
      enter,
      el('button', { class: 'send-button', type: 'submit', 'aria-label': '送信', onmousedown: event => event.preventDefault() }, svg('send'))));
  screen.area.append(screen.overlay);
  return screen;
}

function sendKey(data) {
  setCtrl(false);
  sendInput(data);
}

function autosize(input) {
  input.style.height = 'auto';
  input.style.height = `${Math.min(input.scrollHeight, 120)}px`;
}

function submitText() {
  const { input } = termScreen;
  const text = input.value;
  if (app.ctrl && text.length === 1 && controlChar(text)) {
    if (sendInput(controlChar(text))) input.value = '';
    setCtrl(false);
    return;
  }
  if (!text && !app.enter) return;
  let data = text.replace(/\r?\n/g, '\r');
  if (text.includes('\n') && terminalView.bracketedPaste) data = `\x1b[200~${data}\x1b[201~`;
  if (app.enter) data += '\r';
  if (sendInput(data)) {
    input.value = '';
    autosize(input);
  }
}

async function uploadImage(fileInput) {
  const file = fileInput.files?.[0];
  fileInput.value = '';
  if (!file) return;
  const type = file.type || ({ heic: 'image/heic', jpg: 'image/jpeg', jpeg: 'image/jpeg', png: 'image/png' })[file.name.split('.').pop().toLowerCase()];
  if (!uploadTypes.includes(type)) {
    toast('PNG・JPEG・GIF・WebP・HEICの画像を選んでください', 'error');
    return;
  }
  if (file.size > 20 * 1024 * 1024) {
    toast('20MB以下の画像を選んでください', 'error');
    return;
  }
  const entry = findPane(app.paneId);
  toast('画像を送っています…');
  try {
    const response = await authFetch('/api/upload', {
      method: 'POST',
      headers: { 'Content-Type': type },
      body: file,
    });
    const body = await response.json().catch(() => ({}));
    if (!response.ok || !body.path) throw new Error(body.error || '');
    const text = formatDroppedPaths([body.path], entry?.pane.shell || 'cmd');
    const { input } = termScreen;
    const start = input.selectionStart ?? input.value.length;
    const before = input.value.slice(0, start);
    const spacer = before && !/\s$/.test(before) ? ' ' : '';
    input.value = `${before}${spacer}${text}${input.value.slice(input.selectionEnd ?? start)}`;
    autosize(input);
    toast('画像のパスを入力しました');
  } catch (error) {
    if (error.auth) return;
    toast(`画像を送れませんでした${error.message ? `: ${error.message}` : ''}`, 'error');
  }
}

function renderTerminal() {
  const entry = findPane(app.paneId);
  if (entry) {
    termScreen.title.textContent = paneTitle(entry);
    termScreen.subtitle.textContent = entry.workspace.name || entry.workspace.path;
    termScreen.shell.replaceChildren(shellIcon(entry.pane.shell));
    termScreen.activity.replaceChildren(activityBadge(entry.pane.activity) || '');
    document.title = `${paneTitle(entry)} - cmdn`;
  } else if (app.state) {
    termScreen.title.textContent = 'ペインが見つかりません';
    termScreen.subtitle.textContent = '';
    termScreen.shell.replaceChildren();
    termScreen.activity.replaceChildren();
  }
  renderTabStrip(entry);
  renderStatus();
}

// Every pane of the open pane's folder; a split tab's panes are named as on the list.
function renderTabStrip(entry) {
  const strip = termScreen.tabs;
  if (!isWide() || !entry) {
    strip.replaceChildren();
    return;
  }
  const items = (entry.workspace.tabs || []).flatMap(tab => (tab.panes || []).map(pane => ({ workspace: entry.workspace, tab, pane })));
  strip.replaceChildren(...items.map(item => {
    const selected = item.pane.id === app.paneId;
    const activity = activityBadge(item.pane.activity);
    return button({
      class: 'tab-chip',
      role: 'tab',
      'aria-selected': String(selected),
      tabIndex: selected ? 0 : -1,
      title: paneTitle(item),
      onclick: () => openPane(item.pane.id, true),
    }, shellIcon(item.pane.shell), el('span', { class: 'tab-chip-label truncate' }, paneTitle(item)), activity);
  }));
  strip.querySelector('[aria-selected=true]')?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
}

function renderTerminalOverlay() {
  if (!termScreen) return;
  const entry = app.paneId && findPane(app.paneId);
  const { overlay } = termScreen;
  let content = null;
  if (!app.paneId) {
    // Side by side with nothing open: no old output behind.
    if (isWide()) content = app.state ? el('div') : el('p', {}, '接続しています…');
  } else if (!app.state) content = el('p', {}, '接続しています…');
  else if (!entry) content = el('div', { class: 'overlay-box' }, el('p', {}, 'このペインは閉じられました'), button({ class: 'primary-button', onclick: goBack }, '一覧に戻る'));
  else if (!entry.pane.running) {
    const starting = app.starting.has(entry.pane.id);
    content = el('div', { class: 'overlay-box' },
      el('p', {}, starting ? '起動しています…' : 'このペインはまだ起動していません'),
      starting ? null : button({ class: 'primary-button', onclick: () => startPane(entry.pane.id) }, '起動'));
  }
  overlay.classList.toggle('is-blank', !app.paneId);
  overlay.replaceChildren(...(content ? [content] : []));
  overlay.hidden = !content;
}

// --- push -------------------------------------------------------------------

function pushSupported() {
  return 'serviceWorker' in navigator && 'PushManager' in window && 'Notification' in window;
}

async function currentSubscription() {
  if (!pushSupported()) return null;
  const registration = await navigator.serviceWorker.getRegistration('/');
  return registration ? registration.pushManager.getSubscription() : null;
}

async function updateBell() {
  if (!listScreen) return;
  const subscription = await currentSubscription().catch(() => null);
  const on = Boolean(subscription) && Notification.permission === 'granted';
  app.pushOn = on;
  listScreen.bell.setAttribute('aria-pressed', String(on));
  listScreen.bell.title = on ? '通知をオフにする' : '通知を有効にする';
  listScreen.bell.setAttribute('aria-label', listScreen.bell.title);
}

function base64UrlToBytes(text) {
  const base64 = text.replace(/-/g, '+').replace(/_/g, '/').padEnd(Math.ceil(text.length / 4) * 4, '=');
  return Uint8Array.from(atob(base64), char => char.charCodeAt(0));
}

async function api(path, options = {}) {
  const response = await authFetch(path, {
    ...options,
    headers: { ...(options.body ? { 'Content-Type': 'application/json' } : {}), ...options.headers },
  });
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  return response.status === 204 ? null : response.json().catch(() => null);
}

async function togglePush() {
  if (!pushSupported()) {
    const ios = /iPhone|iPad/.test(navigator.userAgent);
    toast(ios && !navigator.standalone ? '通知はホーム画面に追加したcmdnで使えます' : 'このブラウザーは通知に対応していません', 'error');
    return;
  }
  if (app.pushOn) {
    try {
      // A server that misses the DELETE drops the endpoint once the push service rejects it.
      const subscription = await currentSubscription();
      if (subscription) {
        const { endpoint } = subscription;
        await subscription.unsubscribe();
        await api('/api/push', { method: 'DELETE', body: JSON.stringify({ endpoint }) });
      }
      toast('通知をオフにしました');
    } catch (error) {
      if (!error.auth) toast('通知をオフにできませんでした', 'error');
    }
    void updateBell();
    return;
  }
  // Ask first, while the tap still counts as a user gesture.
  const permission = await Notification.requestPermission();
  if (permission !== 'granted') {
    toast('通知が許可されていません', 'error');
    return;
  }
  try {
    await subscribePush();
    toast('通知を有効にしました');
  } catch (error) {
    if (!error.auth) toast('通知を有効にできませんでした', 'error');
  }
  void updateBell();
}

async function subscribePush() {
  const registration = await navigator.serviceWorker.ready;
  const { publicKey } = await api('/api/vapid');
  const options = { userVisibleOnly: true, applicationServerKey: base64UrlToBytes(publicKey) };
  let subscription;
  try {
    subscription = await registration.pushManager.subscribe(options);
  } catch (error) {
    // A subscription made with another key has to go first.
    const old = await registration.pushManager.getSubscription();
    if (!old) throw error;
    await old.unsubscribe();
    subscription = await registration.pushManager.subscribe(options);
  }
  await api('/api/push', { method: 'POST', body: JSON.stringify({ subscription: subscription.toJSON() }) });
}

// After re-pairing the browser still holds a subscription the new device entry does not know.
async function refreshPushSubscription() {
  if (!pushSupported() || Notification.permission !== 'granted' || !app.session) return;
  const subscription = await currentSubscription().catch(() => null);
  if (subscription) {
    await api('/api/push', { method: 'POST', body: JSON.stringify({ subscription: subscription.toJSON() }) }).catch(() => {});
  }
}

// --- render -----------------------------------------------------------------

// The list and the terminal stay in the page; the layout shows one or both, so neither loses its place.
let mainScreen = null;

function mountMain() {
  if (!listScreen) buildListScreen();
  if (!termScreen) termScreen = buildTerminalScreen();
  if (!mainScreen) mainScreen = el('div', { class: 'main-layout' }, listScreen.element, termScreen.element);
  if (root.firstChild !== mainScreen) root.replaceChildren(mainScreen);
  const wide = isWide();
  mainScreen.classList.toggle('is-wide', wide);
  const showList = wide || !app.paneId;
  const showTerm = wide || !!app.paneId;
  if (!showList && !listScreen.element.hidden) {
    // display: none forgets the scroll position.
    listScreen.scroll[listScreen.showing || 'folders'] = listScreen.body.scrollTop;
  }
  if (showList && listScreen.element.hidden) listScreen.reshown = true;
  listScreen.element.hidden = !showList;
  const termWasHidden = termScreen.element.hidden || !terminalView.terminal.element;
  termScreen.element.hidden = !showTerm;
  if (showTerm && termWasHidden) terminalView.mount(termScreen.area);
  return { showList, showTerm };
}

// Side by side, a pane is always open when there is one: the PC's active one, else the newest folder's first.
function defaultPane() {
  const active = (app.state?.workspaces || []).find(workspace => workspace.path === app.state.activeWorkspace);
  for (const workspace of [active, ...sortedWorkspaces()]) {
    const tabs = workspace?.tabs || [];
    const tab = tabs.find(item => item.active && item.panes?.length) || tabs.find(item => item.panes?.length);
    if (tab) return tab.panes[0].id;
  }
  return null;
}

function render() {
  if (!app.session) return;
  if (app.screen !== 'main') enterScreen('main');
  if (isWide() && app.state) {
    // A pane closed on the PC gives way to another; the list stays in view, so nothing needs a way back.
    if (app.paneId && !findPane(app.paneId)) {
      history.replaceState(null, '', location.pathname);
      setPane(null);
      return;
    }
    const pane = !app.paneId && defaultPane();
    if (pane) {
      history.replaceState(null, '', `#pane=${encodeURIComponent(pane)}`);
      setPane(pane);
      return;
    }
  }
  const { showList, showTerm } = mountMain();
  if (showList) renderList();
  if (showTerm) renderTerminal();
  if (!app.paneId) document.title = 'cmdn';
  if (!showTerm) terminalView.blur();
  renderStatus();
  showSessions(showList && currentView() === 'sessions');
  placeUpdateBar(showList ? listScreen.element : termScreen.element);
  syncAttach();
}

if ('serviceWorker' in navigator) {
  navigator.serviceWorker.register('/sw.js', { scope: '/' }).catch(() => {});
}
// Builds before the passkey change kept a bearer token here.
localStorage.removeItem('cmdn-remote-token');
{
  let resume = {};
  try { resume = JSON.parse(sessionStorage.getItem(resumeKey)) || {}; } catch {}
  sessionStorage.removeItem(resumeKey);
  if (!parseHash().pair) {
    if (resume.screen === 'pair') showPairing();
    else if (resume.reason) showLock(resume.reason);
  }
}
route();
