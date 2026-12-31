import '@xterm/xterm/css/xterm.css';
import './style.css';
import './tauri.js';
import { setupPC } from './pc.js';
import { FolderTree, folderKey, folderName } from './folder-tree.js';
import { icon } from './icons.js';
import { cleanText, titleLength } from './osc-requests.js';
import { TerminalPane, shellLabels } from './terminal-pane.js';
import { readAppearancePreferences, resolveTerminalAppearance, terminalSchemes } from './terminal-settings.js';
import { SessionList, isSessionId, sessionKey, sessionTools } from './session-list.js';

const api = window.cmdn;
const get = id => document.getElementById(id);
const address = get('address');
const notice = get('notice');
const explorer = get('explorer');
const explorerToggle = get('toggle-explorer');
const appearanceDialog = get('terminal-appearance');
const appearanceForm = get('terminal-appearance-form');
const terminalArea = get('terminal-area');
const tabList = get('cmd-tabs');
const workspaceList = get('workspace-list');
const closePaneButton = get('close-pane');
const newTabSplit = get('new-tab-split');
const newTabMenu = get('new-tab-menu');
const newTabMenuButton = get('new-tab-menu-button');
const sidebarTabs = { folders: get('show-folders'), sessions: get('show-sessions') };
const remoteDialog = get('remote-settings');
const remoteSwitch = get('remote-enabled');
const workspaces = new Map();
const terminals = new Map();
let current;
let openQueue = Promise.resolve();
let workspaceDrag;
let dragScrollFrame;
let dropGuide;
let windowsAppearance;
let appearancePreferences;
let restoring = true;
let importing = false;
let refreshing = false;
// The shells in the new-tab menu, in the order of their Ctrl+Shift+number keys.
let newTabEntries = [];
let publishTimer;
let remoteStatus;
let remoteBusy = false;
let remoteSwitchTarget;
let remoteActionError;
// Counts pushed `remote-status` events, so that a command's result never
// replaces a status pushed while the command ran.
let remoteStatusPushes = 0;
let pairing;
let sidebarView = 'folders';
// Sessions whose tab is being opened, so a second click does not start another.
const resuming = new Set();

const tree = new FolderTree(get('folder-tree'), showError, clearError);

for (const [id, glyph] of Object.entries({
  'address-icon': 'folder', 'address-go': 'arrow',
  'toggle-explorer': 'sidebar', 'app-menu': 'menu', 'empty-icon': 'terminal',
  'split-right': 'right', 'split-bottom': 'bottom', 'close-pane': 'removePane', 'add-cmd-tab': 'plus',
  'new-tab-menu-button': 'chevronDown', 'session-search-icon': 'search', 'session-search-clear': 'close',
})) {
  get(id).prepend(icon(glyph));
}

for (const scheme of terminalSchemes) {
  appearanceForm.elements.scheme.add(new Option(scheme, scheme));
}

function setExplorerVisible(visible) {
  const label = visible ? 'エクスプローラーを隠す' : 'エクスプローラーを表示';
  explorer.hidden = !visible;
  explorerToggle.setAttribute('aria-expanded', String(visible));
  explorerToggle.setAttribute('aria-label', label);
  explorerToggle.title = label;
}

const sessionList = new SessionList({
  list: get('session-list'),
  search: get('session-search'),
  clear: get('session-search-clear'),
  load: () => api.sessions(),
  open: session => void resumeSession(session),
});

function setSidebarView(view, save = true) {
  sidebarView = view === 'sessions' ? 'sessions' : 'folders';
  const sessions = sidebarView === 'sessions';
  for (const [name, tab] of Object.entries(sidebarTabs)) {
    const selected = name === sidebarView;
    tab.setAttribute('aria-selected', String(selected));
    tab.tabIndex = selected ? 0 : -1;
  }
  workspaceList.hidden = sessions;
  get('session-view').hidden = !sessions;
  get('workspaces').setAttribute('aria-label', sessions ? 'セッション' : '開いているフォルダー');
  if (sessions) sessionList.show();
  else sessionList.hide();
  if (save) saveWorkspaceLayout();
}

// The pane of a tab this list opened for the session, while the session still runs in it.
function resumedPane(session) {
  const key = sessionKey(session);
  for (const workspace of workspaces.values()) {
    for (const tab of workspace.tabs) {
      for (const pane of tab.panes) {
        const { resume } = pane;
        if (resume && !resume.done && pane.running && sessionKey(resume) === key) return { tab, pane };
      }
    }
  }
  return undefined;
}

// Opens the session's folder like any other and resumes the session in a new cmd tab there. Asked from the
// phone or the Android app (`background`), the tab opens as one they open does: the PC keeps its folder and focus.
async function resumeSession(session, { background = false } = {}) {
  if (!Object.hasOwn(sessionTools, session.tool) || !isSessionId(session.tool, session.id)) return;
  const key = sessionKey(session);
  const running = resumedPane(session);
  if (running) {
    if (background) return;
    activate(running.tab.workspace, false);
    activateTab(running.tab, false);
    running.pane.focus();
    return;
  }
  if (resuming.has(key)) return;
  resuming.add(key);
  try {
    const program = session.tool;
    if (!await api.sessionToolAvailable(program).catch(() => false)) {
      showError(`${program} コマンドが見つかりません`);
      return;
    }
    await enqueueFolder(session.cwd, { resume: { tool: session.tool, id: session.id }, background });
  } finally {
    resuming.delete(key);
  }
}

function openTerminalAppearance() {
  if (appearanceDialog.open) return;
  for (const [name, value] of Object.entries(appearancePreferences)) {
    appearanceForm.elements.namedItem(name).value = value ?? '';
  }
  appearanceDialog.showModal();
}

const tailscaleMessages = {
  missing: 'Tailscaleが見つかりません',
  stopped: 'Tailscaleが停止しています',
  nohttps: 'TailscaleのHTTPS証明書が有効になっていません',
};
const remoteTimeFormat = new Intl.DateTimeFormat('ja-JP', { month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit' });

// Accepts epoch milliseconds, epoch seconds or an ISO string.
function remoteTime(value) {
  if (typeof value === 'number' && Number.isFinite(value)) return value >= 1e12 ? value : value * 1000;
  if (typeof value === 'string' && value) {
    const time = /^\d+$/.test(value) ? remoteTime(Number(value)) : Date.parse(value);
    return Number.isNaN(time) ? undefined : time;
  }
  return undefined;
}

function formatRemoteTime(value) {
  const time = remoteTime(value);
  return time === undefined ? '' : remoteTimeFormat.format(time);
}

function remoteDevices() {
  return Array.isArray(remoteStatus?.devices) ? remoteStatus.devices.filter(device => typeof device?.id === 'string') : [];
}

function clearPairing() {
  clearInterval(pairing?.timer);
  pairing = undefined;
  get('remote-qr').removeAttribute('src');
}

function renderPairingCountdown() {
  if (!pairing) return;
  const left = Math.ceil((pairing.expiresAt - Date.now()) / 1000);
  if (left <= 0) {
    clearPairing();
    renderRemote();
    return;
  }
  get('remote-expiry').textContent = `残り ${Math.floor(left / 60)}:${String(left % 60).padStart(2, '0')}`;
}

function renderRemoteIndicator() {
  const names = remoteDevices().filter(device => device.connected === true).map(device => device.name || '名前のない端末');
  const indicator = get('remote-indicator');
  indicator.hidden = !names.length;
  indicator.title = names.join('、');
  if (names.length && !indicator.querySelector('svg')) indicator.prepend(icon('phone'));
}

function deviceRow(device) {
  const row = document.createElement('li');
  row.className = 'remote-device';
  const details = document.createElement('span');
  details.className = 'remote-device-details';
  const name = document.createElement('span');
  name.className = 'remote-device-name truncate';
  name.textContent = device.name || '名前のない端末';
  const meta = document.createElement('span');
  meta.className = 'remote-device-meta truncate';
  const lastSeen = formatRemoteTime(device.lastSeen);
  const created = formatRemoteTime(device.created);
  const parts = [];
  if (device.pending === true) {
    parts.push(['登録待ち', 'remote-device-warn']);
  } else {
    if (device.passkey === false) parts.push(['パスキー未登録', 'remote-device-warn']);
    parts.push(device.connected === true ? ['接続中', 'remote-device-state']
      : [lastSeen ? `最終接続 ${lastSeen}` : created ? `登録 ${created}` : '']);
    if (device.push) parts.push(['通知オン']);
  }
  meta.append(...parts.filter(([text]) => text).flatMap(([text, className], index) => {
    const part = document.createElement('span');
    part.textContent = text;
    if (className) part.className = className;
    return index ? [' · ', part] : [part];
  }));
  details.append(name, meta);
  const remove = document.createElement('button');
  remove.className = 'toolbar-button';
  remove.type = 'button';
  remove.textContent = '登録解除';
  remove.setAttribute('aria-label', `${name.textContent} の登録を解除`);
  remove.disabled = remoteBusy;
  remove.addEventListener('click', () => void remoteAction(() => api.revokeRemoteDevice(device.id)));
  row.append(details, remove);
  return row;
}

function renderRemote() {
  renderRemoteIndicator();
  if (!remoteDialog.open) return;
  const status = remoteStatus || {};
  const devices = remoteDevices();
  // A pairing code is single use, so a new device ends it.
  if (pairing && (!status.running || devices.some(device => !pairing.devices.has(device.id)))) clearPairing();

  // Controls stay enabled while busy so they keep keyboard focus; their
  // handlers ignore input until the call finishes.
  remoteDialog.setAttribute('aria-busy', String(remoteBusy));
  remoteSwitch.checked = remoteSwitchTarget ?? Boolean(status.enabled);
  const starting = Boolean(status.enabled && !status.running);
  const state = get('remote-state');
  state.hidden = !starting;
  state.textContent = !starting ? '' : status.error ? '停止中' : tailscaleMessages[status.tailscale] || '開始しています…';
  const error = get('remote-error');
  error.textContent = remoteActionError || (typeof status.error === 'string' ? status.error : '');
  error.hidden = !error.textContent;

  const url = status.running && typeof status.url === 'string' ? status.url : '';
  get('remote-url-row').hidden = !url;
  get('remote-url').value = url;

  get('remote-pairing').hidden = !status.running;
  get('remote-pair').hidden = Boolean(pairing);
  get('remote-pair').disabled = remoteBusy;
  get('remote-code-view').hidden = !pairing;
  get('remote-code').textContent = pairing?.code ?? '';
  renderPairingCountdown();

  get('remote-expiry-row').hidden = !status.running;
  const days = status.expiryDays === undefined ? 30 : status.expiryDays;
  get('remote-expiry-days').value = days === null ? 'none' : String(days);
  get('remote-devices-section').hidden = !devices.length;
  get('remote-devices').replaceChildren(...devices.map(deviceRow));
}

// Runs one native call; its error goes to the dialog instead of being thrown.
async function remoteAction(action) {
  if (remoteBusy) return;
  remoteBusy = true;
  remoteActionError = undefined;
  renderRemote();
  const pushes = remoteStatusPushes;
  try {
    const status = await action();
    if (status && typeof status === 'object' && pushes === remoteStatusPushes) remoteStatus = status;
  } catch (error) {
    remoteActionError = error.message || String(error);
  } finally {
    remoteBusy = false;
    remoteSwitchTarget = undefined;
    renderRemote();
  }
}

function openRemoteSettings() {
  if (remoteDialog.open) return;
  remoteActionError = undefined;
  remoteDialog.showModal();
  void remoteAction(() => api.remoteStatus());
}

async function showPairingCode() {
  await remoteAction(async () => {
    const result = await api.remotePairingCode();
    if (typeof result?.code !== 'string' || typeof result.qrSvg !== 'string') {
      throw new Error('ペアリングコードを表示できませんでした。');
    }
    clearPairing();
    pairing = {
      code: result.code,
      expiresAt: remoteTime(result.expiresAt) ?? Date.now() + 5 * 60_000,
      devices: new Set(remoteDevices().map(device => device.id)),
    };
    pairing.timer = setInterval(renderPairingCountdown, 1000);
    get('remote-qr').src = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(result.qrSvg)}`;
  });
}

function newTabMenuItems() {
  return [...newTabMenu.querySelectorAll('[role=menuitem]')];
}

function closeNewTabMenu(focusButton = false) {
  if (newTabMenu.hidden) return;
  newTabMenu.hidden = true;
  newTabMenuButton.setAttribute('aria-expanded', 'false');
  if (focusButton) newTabMenuButton.focus();
}

// Opened by the mouse, the menu itself takes focus so that no row is highlighted.
function openNewTabMenu(focus = 'menu') {
  if (!current || newTabMenuButton.disabled) return;
  newTabMenu.hidden = false;
  newTabMenuButton.setAttribute('aria-expanded', 'true');
  // Align with the split button and keep the whole menu inside the window.
  const anchor = newTabSplit.getBoundingClientRect();
  newTabMenu.style.left = '0px';
  const left = Math.min(anchor.left, window.innerWidth - newTabMenu.offsetWidth - 8);
  newTabMenu.style.left = `${Math.max(8, left)}px`;
  newTabMenu.style.top = `${anchor.bottom + 4}px`;
  const items = newTabMenuItems();
  ({ first: items[0], last: items.at(-1) }[focus] || newTabMenu).focus();
}

function toggleNewTabMenu(event) {
  if (newTabMenu.hidden) openNewTabMenu(event.detail === 0 ? 'first' : 'menu');
  else closeNewTabMenu(true);
}

function newTabMenuItem(glyph, label, shortcut, keys, run, elevated = false) {
  const item = document.createElement('button');
  item.className = 'new-tab-menu-item';
  item.type = 'button';
  item.tabIndex = -1;
  item.setAttribute('role', 'menuitem');
  item.setAttribute('aria-keyshortcuts', keys);
  const mark = icon(glyph);
  mark.classList.add('new-tab-menu-icon');
  mark.dataset.shell = glyph;
  const name = document.createElement('span');
  name.className = 'new-tab-menu-label truncate';
  name.textContent = label;
  const keyText = document.createElement('span');
  keyText.className = 'new-tab-menu-shortcut';
  keyText.setAttribute('aria-hidden', 'true');
  keyText.textContent = shortcut;
  let leading = mark;
  const trailing = [];
  if (elevated) {
    leading = document.createElement('span');
    leading.className = 'new-tab-menu-icon-wrap';
    const badge = icon('shield');
    badge.classList.add('new-tab-menu-badge');
    leading.append(mark, badge);
    item.title = '別ウィンドウで開きます';
    item.setAttribute('aria-label', `${label}（別ウィンドウ）`);
    const out = icon('externalLink');
    out.classList.add('new-tab-menu-external');
    trailing.push(out);
  }
  item.append(leading, name, ...trailing, keyText);
  item.addEventListener('click', run);
  item.addEventListener('pointermove', () => {
    if (document.activeElement !== item) item.focus();
  });
  item.addEventListener('pointerleave', () => {
    if (document.activeElement === item) newTabMenu.focus();
  });
  return item;
}

function openShellTab({ shell, elevated }) {
  if (!current) return;
  if (elevated) {
    // An elevated shell cannot live in a tab, so it opens in its own window after UAC.
    api.openElevated(shell, current.path).catch(error => showError(error.message));
  } else {
    openTab(current, 'single', shell, true, current.activeTab?.activePane?.cwd);
  }
}

function renderNewTabMenu({ powershell, wsl }) {
  const names = { cmd: 'コマンド プロンプト', powershell, wsl: 'WSL' };
  const entry = (shell, elevated = false) => ({
    shell, elevated, label: elevated ? `${names[shell]} (管理者)` : names[shell],
  });
  const normal = ['cmd', 'powershell', ...(wsl ? ['wsl'] : [])].map(shell => entry(shell));
  const elevated = ['cmd', 'powershell'].map(shell => entry(shell, true));
  // Ctrl+Shift+N follows the menu order, so number the rows once from this list.
  newTabEntries = [...normal, ...elevated];
  const row = item => {
    const number = newTabEntries.indexOf(item) + 1;
    return newTabMenuItem(item.shell, item.label, `Ctrl+Shift+${number}`, `Control+Shift+${number}`, () => {
      closeNewTabMenu();
      openShellTab(item);
    }, item.elevated);
  };
  const separator = () => {
    const line = document.createElement('div');
    line.className = 'new-tab-menu-separator';
    line.setAttribute('role', 'separator');
    return line;
  };
  newTabMenu.replaceChildren(
    ...normal.map(row),
    separator(),
    ...elevated.map(row),
    separator(),
    newTabMenuItem('settings', '表示設定', 'Ctrl+,', 'Control+Comma', () => {
      // The dialog returns focus to the menu button when it closes.
      closeNewTabMenu(true);
      openTerminalAppearance();
    }),
  );
  const label = `シェルを選んでタブを追加 (Ctrl+Shift+1～${newTabEntries.length})`;
  newTabMenuButton.title = label;
  newTabMenuButton.setAttribute('aria-label', label);
  newTabMenuButton.disabled = false;
}

function setNotice(message, kind = '') {
  notice.textContent = message;
  notice.title = message;
  notice.dataset.kind = kind;
}

function showError(message, path) {
  setNotice(path ? `${message} ${path}` : message, 'error');
}

function clearError() {
  setNotice('');
  address.removeAttribute('aria-invalid');
}

function focusAddress() {
  address.focus();
  address.select();
}

function updateStatus() {
  const tab = current?.activeTab;
  const pane = tab?.activePane;
  const size = pane?.terminal;
  const amount = tab?.panes.size;
  const labels = new Set([...tab?.panes ?? []].map(pane => pane.label));
  const label = labels.size === 1 ? [...labels][0] : '端末';
  get('terminal-status').textContent = size ? `${amount} 個の ${label}　·　${size.cols} × ${size.rows}` : '';
  closePaneButton.hidden = !(amount > 1);
}

function setActivePane(tab, pane) {
  if (tab.activePane === pane) return;
  const title = tab.activePane?.title || '';
  tab.activePane?.element.classList.remove('is-active');
  tab.activePane = pane;
  pane?.element.classList.add('is-active');
  if ((pane?.title || '') !== title) paneTitleChanged(tab, pane);
  if (current?.activeTab === tab) {
    updateStatus();
    saveWorkspaceLayout();
  }
}

// The label follows the active pane's program title unless the user named the tab.
function paneTitleChanged(tab, pane) {
  if (pane !== tab.activePane || tab.name) return;
  const button = get(`${tab.layoutElement.id}-tab`);
  if (button) showTabLabel(button, tab);
  schedulePublish();
}

const activityLabels = { working: '処理中', blocked: '応答待ち', ready: '入力待ち' };

function activityIndicator() {
  const indicator = document.createElement('span');
  indicator.className = 'activity-indicator';
  indicator.setAttribute('aria-hidden', 'true');
  indicator.hidden = true;
  for (const [activity, label] of Object.entries(activityLabels)) {
    const icon = document.createElement('span');
    icon.className = 'activity-icon';
    icon.dataset.activity = activity;
    icon.title = label;
    icon.hidden = true;
    indicator.append(icon);
  }
  return indicator;
}

function showActivity(button, panes) {
  const active = new Set(panes.map(pane => pane.activity));
  const indicator = button.querySelector('.activity-indicator');
  const labels = [];
  for (const icon of button.querySelectorAll('.activity-icon')) {
    const { activity } = icon.dataset;
    icon.hidden = !active.has(activity) || (activity === 'ready' && (active.has('working') || active.has('blocked')));
    if (!icon.hidden) labels.push(icon.title);
  }
  indicator.hidden = !indicator.querySelector(':not([hidden])');
  if (labels.length) button.setAttribute('aria-description', labels.join('、'));
  else button.removeAttribute('aria-description');
}

function updateActivity(tab) {
  const { workspace } = tab;
  const button = get(`${tab.layoutElement.id}-tab`);
  if (button) showActivity(button, [...tab.panes]);
  showActivity(workspace.button, workspace.tabs.flatMap(tab => [...tab.panes]));
}

function tabShells(tab) {
  const used = new Set([...tab.panes].map(pane => pane.shell));
  return Object.keys(shellLabels).filter(shell => used.has(shell));
}

function showTabLabel(button, tab) {
  const name = tab.name || tab.activePane?.title;
  const shellNames = tabShells(tab).map(shell => shellLabels[shell]).join('・');
  button.querySelector('.cmd-tab-label').textContent = name || `タブ ${tab.number}`;
  button.title = name ? `${name} (${shellNames})` : shellNames;
}

function renderTabs(workspace) {
  tabList.replaceChildren();
  for (const tab of workspace?.tabs || []) {
    const active = workspace.activeTab === tab;
    // The close button cannot sit inside the tab button, so both share a wrapper.
    const item = document.createElement('div');
    item.className = active ? 'cmd-tab is-current' : 'cmd-tab';
    item.setAttribute('role', 'presentation');
    const select = document.createElement('button');
    select.className = 'cmd-tab-select';
    select.id = `${tab.layoutElement.id}-tab`;
    select.type = 'button';
    select.tabIndex = active ? 0 : -1;
    select.setAttribute('role', 'tab');
    select.setAttribute('aria-selected', String(active));
    select.setAttribute('aria-controls', tab.layoutElement.id);
    const label = document.createElement('span');
    label.className = 'cmd-tab-label';
    const shellIcons = document.createElement('span');
    shellIcons.className = 'cmd-tab-shells';
    for (const shell of tabShells(tab)) {
      const mark = icon(shell);
      mark.classList.add('cmd-tab-shell');
      mark.dataset.shell = shell;
      shellIcons.append(mark);
    }
    select.append(shellIcons, label, activityIndicator());
    showTabLabel(select, tab);
    showActivity(select, [...tab.panes]);
    // Keep the current tab's button so that a double click reaches it.
    select.addEventListener('click', () => active ? tab.activePane?.focus() : activateTab(tab));
    select.addEventListener('dblclick', () => renameTab(tab));
    const close = document.createElement('button');
    close.className = 'cmd-tab-close';
    close.type = 'button';
    // Keyboard users close tabs with Ctrl+Shift+W or the tab's context menu.
    close.tabIndex = -1;
    close.title = 'タブを閉じる';
    close.setAttribute('aria-label', 'タブを閉じる');
    close.append(icon('close'));
    close.addEventListener('click', () => closeTab(tab));
    item.append(select, close);
    item.addEventListener('contextmenu', event => {
      event.preventDefault();
      api.showTabMenu(tab.layoutElement.id);
    });
    // Stop the middle button from starting autoscroll, and close the tab on its click.
    item.addEventListener('mousedown', event => {
      if (event.button === 1) event.preventDefault();
    });
    item.addEventListener('auxclick', event => {
      if (event.button !== 1) return;
      event.preventDefault();
      closeTab(tab);
    });
    tabList.append(item);
  }
  tabList.querySelector('[aria-selected=true]')?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
}

function renameTab(tab) {
  if (tab.workspace !== current) return;
  if (current.activeTab !== tab) activateTab(tab, false);
  const button = get(`${tab.layoutElement.id}-tab`);
  const item = button?.closest('.cmd-tab');
  if (!item || item.hidden) return;
  const input = document.createElement('input');
  input.className = 'cmd-tab-name';
  input.value = tab.name || '';
  input.placeholder = `タブ ${tab.number}`;
  input.maxLength = api.tabNameLength;
  input.autocomplete = 'off';
  input.spellcheck = false;
  input.setAttribute('aria-label', 'タブ名');
  let finished = false;
  const finish = (commit, focus) => {
    if (finished) return;
    finished = true;
    if (commit) {
      tab.name = Array.from(input.value.trim()).slice(0, api.tabNameLength).join('');
      showTabLabel(button, tab);
      saveWorkspaceLayout();
    }
    item.hidden = false;
    input.remove();
    if (focus && current?.activeTab === tab) tab.activePane?.focus();
  };
  input.addEventListener('keydown', event => {
    if (event.isComposing || (event.key !== 'Enter' && event.key !== 'Escape')) return;
    event.preventDefault();
    finish(event.key === 'Enter', true);
  });
  input.addEventListener('blur', () => finish(true, false));
  item.hidden = true;
  item.after(input);
  input.focus();
  input.select();
}

// Starts the tab's shells. A hidden tab is laid out invisibly, so they start at the window's size.
function mountTab(tab) {
  if (tab.mounted) return;
  tab.mounted = true;
  const { layoutElement } = tab;
  const hidden = layoutElement.hidden;
  if (hidden) {
    layoutElement.classList.add('is-background');
    layoutElement.hidden = false;
  }
  for (const pane of tab.panes) pane.mount();
  if (hidden) {
    layoutElement.hidden = true;
    layoutElement.classList.remove('is-background');
  }
}

function activateTab(tab, focus = true) {
  const workspace = tab.workspace;
  if (workspace.activeTab) workspace.activeTab.layoutElement.hidden = true;
  workspace.activeTab = tab;
  tab.layoutElement.hidden = false;
  renderTabs(workspace);
  mountTab(tab);
  if (focus) tab.activePane?.focus();
  updateStatus();
  saveWorkspaceLayout();
}

function mountWorkspaceRow(workspace) {
  const row = document.createElement('div');
  row.className = 'workspace-row';
  const button = document.createElement('button');
  button.className = 'workspace-select';
  button.type = 'button';
  button.title = workspace.path;
  button.setAttribute('aria-haspopup', 'menu');
  const details = document.createElement('span');
  details.className = 'workspace-details';
  const name = document.createElement('span');
  const directory = document.createElement('span');
  name.className = 'workspace-name truncate';
  name.textContent = workspace.name;
  directory.className = 'workspace-path truncate';
  directory.textContent = workspace.path;
  details.append(name, directory);
  const count = document.createElement('span');
  count.className = 'tab-count';
  const indicator = activityIndicator();
  const folderIcon = document.createElement('span');
  folderIcon.className = 'workspace-folder-icon';
  folderIcon.setAttribute('aria-hidden', 'true');
  folderIcon.append(icon('folder'), indicator.querySelector('[data-activity=working]'));
  button.append(folderIcon, details, indicator, count);
  button.addEventListener('click', () => activate(workspace));
  button.addEventListener('pointerdown', event => {
    if (event.button !== 0 || !event.isPrimary) return;
    workspaceDrag = { workspace, pointerId: event.pointerId, x: event.clientX, y: event.clientY, active: false };
  });
  row.addEventListener('contextmenu', event => {
    event.preventDefault();
    api.showWorkspaceMenu(workspace.key, workspace.path);
  });
  row.append(button);
  workspaceList.append(row);
  Object.assign(workspace, { row, button, count });
}

function workspaceAtDrop(y) {
  for (const workspace of workspaces.values()) {
    if (workspace === workspaceDrag.workspace) continue;
    const bounds = workspace.row.getBoundingClientRect();
    if (y < bounds.top + bounds.height / 2) return workspace;
  }
  return undefined;
}

function clearDropGuide() {
  dropGuide?.removeAttribute('data-drop-position');
  dropGuide = undefined;
}

function endWorkspaceDrag() {
  cancelAnimationFrame(dragScrollFrame);
  dragScrollFrame = undefined;
  clearDropGuide();
  workspaceDrag?.workspace.row.classList.remove('is-dragging');
  workspaceDrag = undefined;
}

function insideWorkspaceList(x, y, bounds) {
  return x >= bounds.left && x <= bounds.right && y >= bounds.top && y <= bounds.bottom;
}

function updateWorkspaceDrag() {
  const { workspace, x, y } = workspaceDrag;
  const bounds = workspaceList.getBoundingClientRect();
  if (!insideWorkspaceList(x, y, bounds)) {
    clearDropGuide();
    return;
  }

  const before = workspaceAtDrop(y);
  const row = before?.row || [...workspaces.values()].findLast(item => item !== workspace)?.row;
  const position = before ? 'before' : 'after';
  if (row !== dropGuide || row?.dataset.dropPosition !== position) {
    clearDropGuide();
    if (row) {
      row.dataset.dropPosition = position;
      dropGuide = row;
    }
  }

  const step = y < bounds.top + 24 ? -8 : y > bounds.bottom - 24 ? 8 : 0;
  if (!step) return;
  dragScrollFrame = requestAnimationFrame(() => {
    const previous = workspaceList.scrollTop;
    workspaceList.scrollTop += step;
    if (workspaceList.scrollTop !== previous) updateWorkspaceDrag();
  });
}

function moveWorkspaceBefore(workspace, before) {
  const nextRow = before?.row || null;
  if (workspace.row.nextElementSibling === nextRow) return;

  const ordered = [...workspaces.values()].filter(item => item !== workspace);
  const index = before ? ordered.indexOf(before) : ordered.length;
  ordered.splice(index, 0, workspace);
  workspaces.clear();
  for (const item of ordered) workspaces.set(item.key, item);
  workspaceList.insertBefore(workspace.row, nextRow);
  saveWorkspaceLayout();
}

function serializeLayout(node) {
  if (node instanceof TerminalPane) return node.shell === 'cmd' ? node.number : { pane: node.number, shell: node.shell };
  return {
    direction: node.direction,
    ratio: node.ratio,
    first: serializeLayout(node.first),
    second: serializeLayout(node.second),
  };
}

function paneOrder(node) {
  if (!node) return [];
  if (node instanceof TerminalPane) return [node];
  return [...paneOrder(node.first), ...paneOrder(node.second)];
}

// The phone lists folders by this, newest first. Output does not move it, only changes and input.
function workspaceUpdatedAt(workspace) {
  return Math.max(0, ...workspace.tabs.flatMap(tab => paneOrder(tab.root).map(pane => pane.changedAt)));
}

// Publishes only when the phone's order can change: not while this folder is already the newest.
function paneChanged(pane) {
  const workspace = pane.workspace;
  const before = workspaceUpdatedAt(workspace);
  const others = [...workspaces.values()].filter(other => other !== workspace);
  if (!(before > Math.max(0, ...others.map(workspaceUpdatedAt)))) schedulePublish();
}

function remoteState() {
  return {
    activeWorkspace: current?.path ?? null,
    workspaces: [...workspaces.values()].map(workspace => ({
      path: workspace.path,
      name: workspace.name,
      updatedAt: workspaceUpdatedAt(workspace),
      tabs: workspace.tabs.map(tab => ({
        key: String(tab.number),
        number: tab.number,
        name: tab.name || '',
        // The active pane's program title, cleaned as the tab shows it. Older phone pages ignore it.
        title: tab.activePane?.title || '',
        active: workspace.activeTab === tab,
        panes: paneOrder(tab.root).map(pane => ({
          id: pane.id,
          number: pane.number,
          shell: pane.shell,
          label: pane.label,
          activity: pane.activity,
          running: pane.running && pane.connected,
          // The session this pane resumes, while it runs there: the phone lands on it.
          ...(pane.resume && !pane.resume.done ? { session: { tool: pane.resume.tool, id: pane.resume.id } } : {}),
        })),
      })),
    })),
  };
}

// A program's notification becomes a toast titled with its folder, unless the user can already see the pane.
function showPaneNotification(pane, title, body) {
  const { workspace } = pane;
  if (document.hasFocus() && current === workspace && workspace.activeTab?.panes.has(pane)) return false;
  // A notification with only one text shows it as the message, under the folder's name.
  if (!body) [title, body] = ['', title];
  const folder = cleanText(workspace.name, 40);
  const head = title && cleanText(title, titleLength - folder.length - 3);
  api.showNotification(head ? `${head} · ${folder}` : folder, body);
  return true;
}

// A plain timer, because animation frames stop while the window is hidden in the tray.
function schedulePublish() {
  if (publishTimer) return;
  publishTimer = setTimeout(() => {
    publishTimer = undefined;
    api.publishRemote(remoteState());
  }, 150);
}

// Every layout change also changes what the phone lists.
function saveWorkspaceLayout() {
  schedulePublish();
  if (restoring) return;
  const folders = [...workspaces.values()].map(workspace => ({
    path: workspace.path,
    activeTab: workspace.activeTab?.number,
    tabs: workspace.tabs.map(tab => ({
      number: tab.number,
      name: tab.name || undefined,
      activePane: tab.activePane?.number,
      layout: serializeLayout(tab.root),
    })),
  }));
  api.saveWorkspaces({
    folders, active: current?.path, explorerVisible: !explorer.hidden, sidebarView, appearancePreferences,
  });
}

function activate(workspace, focus = true, reveal = true) {
  closeNewTabMenu();
  if (current && current !== workspace) {
    if (current.activeTab) current.activeTab.layoutElement.hidden = true;
    current.row.classList.remove('is-current');
    current.button.removeAttribute('aria-current');
  }
  current = workspace;
  clearError();
  address.value = workspace?.path || '';
  get('empty-state').hidden = Boolean(workspace);
  get('cmd-tab-bar').hidden = !workspace;
  get('split-right').disabled = !workspace;
  get('split-bottom').disabled = !workspace;
  if (reveal) void tree.select(workspace?.path || '');

  if (workspace) {
    workspace.row.classList.add('is-current');
    workspace.button.setAttribute('aria-current', 'true');
  }
  if (workspace?.activeTab) {
    activateTab(workspace.activeTab, focus);
  } else {
    renderTabs(workspace);
    updateStatus();
    if (!workspace) saveWorkspaceLayout();
  }
}

function enqueueFolder(directory, options = {}) {
  openQueue = openQueue.then(async () => {
    let resolved;
    try {
      resolved = await api.resolve(directory, options.relative ? current?.path : undefined);
    } catch {
      if (options.silent) return;
      showError('フォルダーを開けませんでした。', directory);
      if (options.relative) {
        address.setAttribute('aria-invalid', 'true');
        focusAddress();
      }
      return;
    }

    const key = folderKey(resolved);
    const existing = workspaces.get(key);
    if (existing) {
      if (options.background) openTab(existing, 'single', 'cmd', false, undefined, options.resume);
      else if (!options.bulk) {
        activate(existing);
        if (options.resume) openTab(existing, 'single', 'cmd', true, undefined, options.resume);
        else if (options.preset) openTab(existing, options.preset, options.shell);
      }
      return;
    }

    const workspace = { key, path: resolved, name: folderName(resolved), tabs: [], nextTab: 1 };
    workspaces.set(key, workspace);
    mountWorkspaceRow(workspace);
    if (options.saved?.tabs.length) restoreTabs(workspace, options.saved);
    // From the phone, a new folder opens behind the one the PC shows.
    if (!options.background || !current) activate(workspace, false, !options.bulk && !options.background);
    if (options.resume) openTab(workspace, 'single', 'cmd', !options.background, undefined, options.resume);
    else if (!workspace.activeTab) openTab(workspace, options.preset || 'single', options.shell);
    return true;
  }).catch(error => {
    console.error(error);
    showError('フォルダーを開けませんでした。', directory);
  });
  return openQueue;
}

async function importCmdFolders() {
  if (importing) return;
  importing = true;
  setNotice('外部cmdのフォルダーを検出中…');
  try {
    const folders = await api.externalFolders();
    const previous = current;
    let opened = 0;
    for (const directory of folders) {
      if (await enqueueFolder(directory, { silent: true, bulk: true })) opened++;
    }
    if (opened) {
      activate(workspaces.get(previous?.key) || current);
      setNotice(`${opened} 件の作業フォルダーを追加しました。`);
    } else if (folders.length && folders.every(directory => workspaces.has(folderKey(directory)))) {
      setNotice('検出した作業フォルダーはすでに開いています。');
    } else {
      setNotice('追加できる作業フォルダーが見つかりませんでした。');
    }
  } catch (error) {
    console.error(error);
    showError('外部cmdの作業フォルダーを読み込めませんでした。');
  } finally {
    importing = false;
  }
}

function updateLayout(node, pane, replacement) {
  if (node === pane) return replacement;
  if (node instanceof TerminalPane) return node;
  node.first = updateLayout(node.first, pane, replacement);
  node.second = updateLayout(node.second, pane, replacement);
  return node.first && node.second ? node : node.first || node.second;
}

function layout(node) {
  if (node instanceof TerminalPane) return node.element;

  const split = document.createElement('div');
  split.className = `split split-${node.direction}`;
  const first = layout(node.first);
  const second = layout(node.second);
  const divider = document.createElement('div');
  const across = node.direction === 'right';
  divider.className = 'divider';
  divider.setAttribute('role', 'separator');
  divider.setAttribute('aria-label', across ? '左右のペイン幅' : '上下のペイン高さ');
  divider.setAttribute('aria-orientation', across ? 'vertical' : 'horizontal');
  divider.setAttribute('aria-valuemin', '0');
  divider.setAttribute('aria-valuemax', '100');
  divider.tabIndex = 0;

  function setRatio(ratio) {
    node.ratio = ratio;
    first.style.flexGrow = ratio;
    second.style.flexGrow = 1 - ratio;
    divider.setAttribute('aria-valuenow', String(Math.round(ratio * 100)));
  }

  function resize(ratio, dimension) {
    const limit = Math.min(0.45, (across ? 140 : 82) / dimension);
    setRatio(Math.min(1 - limit, Math.max(limit, ratio)));
  }

  divider.addEventListener('pointerdown', event => {
    if (event.button !== 0) return;
    divider.setPointerCapture(event.pointerId);
    event.preventDefault();
  });
  divider.addEventListener('pointermove', event => {
    if (!divider.hasPointerCapture(event.pointerId)) return;
    const bounds = split.getBoundingClientRect();
    const dimension = across ? bounds.width : bounds.height;
    const offset = across ? event.clientX - bounds.left : event.clientY - bounds.top;
    resize(offset / dimension, dimension);
  });
  divider.addEventListener('lostpointercapture', saveWorkspaceLayout);
  divider.addEventListener('keydown', event => {
    const negative = across ? 'ArrowLeft' : 'ArrowUp';
    const positive = across ? 'ArrowRight' : 'ArrowDown';
    if (event.key !== negative && event.key !== positive) return;
    event.preventDefault();
    resize(node.ratio + (event.key === negative ? -0.04 : 0.04), across ? split.clientWidth : split.clientHeight);
    saveWorkspaceLayout();
  });

  setRatio(node.ratio);
  split.append(first, divider, second);
  return split;
}

function redrawLayout(tab) {
  tab.layoutElement.replaceChildren(layout(tab.root));
  updateStatus();
}

// `directory` is where the shell starts instead of the workspace folder, while it still exists.
// `resume` ({ tool, id }) makes a cmd pane resume that session first.
function createPane(tab, number = tab.nextPane, shell = 'cmd', directory = undefined, resume = undefined) {
  tab.nextPane = Math.max(tab.nextPane, number + 1);
  const pane = new TerminalPane(tab.workspace, number,
    () => setActivePane(tab, pane),
    updateStatus, () => {
      updateActivity(tab);
      schedulePublish();
    },
    resolveTerminalAppearance(windowsAppearance, appearancePreferences), shell);
  pane.directory = directory;
  if (resume) pane.resume = { tool: resume.tool, id: resume.id, started: false, done: false };
  pane.onTitle = () => paneTitleChanged(tab, pane);
  pane.onRunningChange = schedulePublish;
  pane.onChanged = paneChanged;
  pane.onNotification = showPaneNotification;
  // Panes created while restoring at startup stay at 0, so anything after startup ranks above them.
  if (!restoring) pane.changedAt = Date.now();
  terminals.set(pane.id, pane);
  tab.panes.add(pane);
  schedulePublish();
  return pane;
}

function splitLayout(direction, first, second, ratio = 0.5) {
  return { direction, ratio, first, second };
}

function createTab(workspace, number = workspace.nextTab) {
  const layoutElement = document.createElement('div');
  layoutElement.className = 'workspace-layout';
  layoutElement.id = `tab-panel-${crypto.randomUUID()}`;
  layoutElement.hidden = true;
  layoutElement.setAttribute('role', 'tabpanel');
  layoutElement.setAttribute('aria-labelledby', `${layoutElement.id}-tab`);
  terminalArea.append(layoutElement);
  workspace.nextTab = Math.max(workspace.nextTab, number + 1);
  const tab = { workspace, layoutElement, number, nextPane: 1, panes: new Set(), mounted: false };
  workspace.tabs.push(tab);
  return tab;
}

function restoreLayout(tab, node) {
  if (typeof node === 'number') return createPane(tab, node);
  if (typeof node.pane === 'number') return createPane(tab, node.pane, node.shell);
  return splitLayout(node.direction, restoreLayout(tab, node.first), restoreLayout(tab, node.second), node.ratio);
}

function restoreTabs(workspace, saved) {
  for (const entry of saved.tabs) {
    const tab = createTab(workspace, entry.number);
    tab.name = entry.name;
    tab.root = restoreLayout(tab, entry.layout);
    redrawLayout(tab);
    setActivePane(tab, [...tab.panes].find(pane => pane.number === entry.activePane) || tab.panes.values().next().value);
  }
  workspace.activeTab = workspace.tabs.find(tab => tab.number === saved.activeTab) || workspace.tabs[0];
  setTabCount(workspace);
}

function openTab(workspace, preset, shell = 'cmd', focus = true, directory = undefined, resume = undefined) {
  const tab = createTab(workspace);
  const count = { single: 1, right: 2, bottom: 2, grid: 4 }[preset];
  const [first, second, third, fourth] = Array.from({ length: count },
    (_, index) => createPane(tab, undefined, shell, directory, index === 0 ? resume : undefined));
  switch (preset) {
    case 'single':
      tab.root = first;
      break;
    case 'grid':
      tab.root = splitLayout('bottom',
        splitLayout('right', first, second),
        splitLayout('right', third, fourth));
      break;
    default:
      tab.root = splitLayout(preset, first, second);
  }
  redrawLayout(tab);
  setActivePane(tab, first);
  setTabCount(workspace);
  if (workspace === current) {
    activateTab(tab, focus);
  } else {
    // Opened from the phone in a workspace that is not shown.
    workspace.activeTab = tab;
    mountTab(tab);
    saveWorkspaceLayout();
  }
}

function addPane(tab, direction) {
  const active = tab.activePane;
  const pane = createPane(tab, undefined, active?.shell, active?.cwd);
  tab.root = updateLayout(tab.root, active, splitLayout(direction, active, pane));
  redrawLayout(tab);
  setActivePane(tab, pane);
  renderTabs(tab.workspace);
  pane.mount();
  pane.focus();
}

function disposePane(tab, pane) {
  terminals.delete(pane.id);
  tab.panes.delete(pane);
  pane.dispose();
  schedulePublish();
}

function closeActivePane(tab) {
  if (!tab || tab.panes.size < 2) return;
  const pane = tab.activePane;
  disposePane(tab, pane);
  tab.root = updateLayout(tab.root, pane, null);
  redrawLayout(tab);
  setActivePane(tab, [...tab.panes].at(-1));
  renderTabs(tab.workspace);
  tab.activePane.focus();
}

function closePaneOrTab(tab) {
  if (tab.panes.size > 1) closeActivePane(tab);
  else closeTab(tab);
}

function paneInDirection(tab, key) {
  const from = tab.activePane.element.getBoundingClientRect();
  const across = key === 'ArrowLeft' || key === 'ArrowRight';
  let best;
  for (const pane of tab.panes) {
    if (pane === tab.activePane) continue;
    const to = pane.element.getBoundingClientRect();
    const gap = {
      ArrowLeft: from.left - to.right,
      ArrowRight: to.left - from.right,
      ArrowUp: from.top - to.bottom,
      ArrowDown: to.top - from.bottom,
    }[key];
    const overlap = across
      ? Math.min(from.bottom, to.bottom) - Math.max(from.top, to.top)
      : Math.min(from.right, to.right) - Math.max(from.left, to.left);
    if (gap < -1 || overlap <= 0) continue;
    if (!best || gap < best.gap - 1 || (gap <= best.gap + 1 && overlap > best.overlap)) best = { pane, gap, overlap };
  }
  return best?.pane;
}

// Shift turns digits into symbols, so input without a code needs these.
const shiftedDigits = { '!': '1', '"': '2', '@': '2', '#': '3' };

function handleShortcut(event) {
  if (!get('pc-view').hidden) return;
  if (event.isComposing || document.querySelector('dialog[open]')) return;
  const { target } = event;
  if (target instanceof Element && !target.classList.contains('xterm-helper-textarea')
    && target.matches('input, textarea, select, [contenteditable]:not([contenteditable=false])')) return;
  if (terminalArea.closest('.app-columns').inert) return;

  const ctrl = event.ctrlKey && !event.altKey && !event.metaKey;
  if (ctrl && !event.shiftKey && (event.code ? event.code === 'Comma' : event.key === ',')) {
    event.preventDefault();
    event.stopPropagation();
    closeNewTabMenu();
    void initialized.then(openTerminalAppearance);
    return;
  }
  if (!current) return;

  const tab = current.activeTab;
  const tabs = current.tabs;
  // Prefer the physical key, but synthesized input may have no code.
  const key = /^(Key|Digit)/.test(event.code) ? event.code.replace(/^(Key|Digit)/, '')
    : (event.shiftKey && shiftedDigits[event.key]) || event.key.toUpperCase();
  let action;
  if (ctrl && event.shiftKey && /^[1-9]$/.test(key) && newTabEntries[key - 1]) {
    const entry = newTabEntries[key - 1];
    action = event.repeat ? () => {} : () => {
      closeNewTabMenu();
      openShellTab(entry);
    };
  } else if (ctrl && event.shiftKey && ['T', 'W', 'D', 'E'].includes(key)) {
    const command = {
      T: () => openTab(current, 'single', tab?.activePane?.shell, true, tab?.activePane?.cwd),
      W: () => tab && closePaneOrTab(tab),
      D: () => tab && addPane(tab, 'right'),
      E: () => tab && addPane(tab, 'bottom'),
    }[key];
    action = event.repeat ? () => {} : command;
  } else if (ctrl && event.key === 'Tab' && tab) {
    const index = tabs.indexOf(tab) + (event.shiftKey ? -1 : 1);
    action = () => activateTab(tabs[(index + tabs.length) % tabs.length]);
  } else if (ctrl && !event.shiftKey && /^[1-9]$/.test(key) && tab) {
    const number = Number(key);
    action = () => {
      const next = number === 9 ? tabs.at(-1) : tabs[number - 1];
      if (next) activateTab(next);
    };
  } else if (event.altKey && !event.ctrlKey && !event.shiftKey && !event.metaKey
    && ['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown'].includes(event.key) && tab?.panes.size > 1) {
    action = () => paneInDirection(tab, event.key)?.focus();
  }
  if (!action) return;
  event.preventDefault();
  event.stopPropagation();
  action();
}

function setTabCount(workspace) {
  workspace.count.textContent = String(workspace.tabs.length);
  workspace.count.title = `${workspace.tabs.length} 個のタブ`;
}

function disposeTab(tab) {
  for (const pane of tab.panes) disposePane(tab, pane);
  tab.layoutElement.remove();
}

function closeTab(tab) {
  const workspace = tab.workspace;
  if (workspace.tabs.length === 1) {
    closeWorkspace(workspace);
    return;
  }
  const index = workspace.tabs.indexOf(tab);
  workspace.tabs.splice(index, 1);
  disposeTab(tab);
  setTabCount(workspace);
  const next = workspace.activeTab === tab
    ? workspace.tabs[index] || workspace.tabs[index - 1]
    : workspace.activeTab;
  if (workspace === current) {
    activateTab(next);
  } else {
    workspace.activeTab = next;
    saveWorkspaceLayout();
  }
}

function closeWorkspace(workspace) {
  if (workspace === workspaceDrag?.workspace) endWorkspaceDrag();
  const order = [...workspaces.values()];
  const index = order.indexOf(workspace);
  workspaces.delete(workspace.key);
  for (const tab of workspace.tabs) disposeTab(tab);
  workspace.row.remove();
  if (current === workspace) activate(order[index + 1] || order[index - 1]);
  else saveWorkspaceLayout();
}

async function refreshTree() {
  if (refreshing) return;
  refreshing = true;
  try {
    await tree.refresh();
    await tree.select(current?.path || '');
  } catch {
    showError('フォルダーツリーを読み込めませんでした。');
  } finally {
    refreshing = false;
  }
}

api.onOpenFolder((directory, preset, shell) => void initialized.then(() => enqueueFolder(directory, { preset, shell })));
api.onRenameTab(id => {
  const tab = current?.tabs.find(tab => tab.layoutElement.id === id);
  if (tab) renameTab(tab);
});
api.onImportFolders(() => void initialized.then(importCmdFolders));
api.onRefreshFolders(refreshTree);
api.onNewFolder(path => void tree.startNewFolder(path));
api.onTerminalAppearance(() => void initialized.then(openTerminalAppearance));
api.onShutdownStatus(shuttingDown => {
  terminalArea.closest('.app-columns').inert = shuttingDown;
  get('address-form').inert = shuttingDown;
  if (shuttingDown) setNotice('端末の終了を待っています…', 'shutdown');
  else if (notice.dataset.kind === 'shutdown') setNotice('');
});
api.onCloseWorkspace(key => {
  const workspace = workspaces.get(key);
  if (workspace) closeWorkspace(workspace);
});
api.onCloseTab(id => {
  for (const workspace of workspaces.values()) {
    const tab = workspace.tabs.find(tab => tab.layoutElement.id === id);
    if (tab) {
      closeTab(tab);
      break;
    }
  }
});
api.onTerminalData((id, data) => terminals.get(id)?.terminal.write(data));
api.onTerminalExit((id, code) => terminals.get(id)?.stop(`終了 (${code})`));
api.onTerminalSize((id, cols, rows, owner, device) => terminals.get(id)?.followSize(owner, cols, rows, device));
api.onRemoteOpenTab((path, shell) => void initialized.then(() => {
  const workspace = workspaces.get(folderKey(path));
  if (!workspace || !newTabEntries.some(entry => entry.shell === shell && !entry.elevated)) return;
  openTab(workspace, 'single', shell, false);
}));
api.onRemoteStartPane(id => void initialized.then(() => {
  const pane = terminals.get(id);
  const tab = pane && [...workspaces.values()].flatMap(workspace => workspace.tabs).find(tab => tab.panes.has(pane));
  if (!tab) return;
  if (!tab.mounted) mountTab(tab);
  else if (!pane.running && !pane.disposed) void pane.start();
}));
api.onRemoteResumeSession(session => void initialized.then(() => resumeSession(session, { background: true })));
api.onRemoteInput(id => terminals.get(id)?.markChanged());
api.onRemoteSettings(() => void initialized.then(openRemoteSettings));
api.onRemoteStatus(status => {
  if (!status || typeof status !== 'object') return;
  remoteStatus = status;
  remoteStatusPushes++;
  // The native side may have dropped earlier trees while it was off.
  schedulePublish();
  renderRemote();
});
api.remoteStatus().then(status => {
  if (status && typeof status === 'object' && !remoteStatus) {
    remoteStatus = status;
    renderRemote();
  }
}, () => {});
get('remote-indicator').addEventListener('click', openRemoteSettings);

get('address-form').addEventListener('submit', event => {
  event.preventDefault();
  if (address.value.trim()) enqueueFolder(address.value, { relative: true });
});
address.addEventListener('input', clearError);
explorerToggle.addEventListener('click', () => {
  setExplorerVisible(explorer.hidden);
  saveWorkspaceLayout();
});
get('app-menu').addEventListener('click', api.showAppMenu);
get('cancel-terminal-appearance').addEventListener('click', () => appearanceDialog.close());
get('close-remote-settings').addEventListener('click', () => remoteDialog.close());
remoteDialog.addEventListener('close', () => {
  clearPairing();
  remoteActionError = undefined;
});
remoteSwitch.addEventListener('change', () => {
  if (remoteBusy) {
    renderRemote();
    return;
  }
  const enabled = remoteSwitch.checked;
  remoteSwitchTarget = enabled;
  if (!enabled) clearPairing();
  void remoteAction(() => api.setRemoteEnabled(enabled)).then(schedulePublish);
});
get('remote-expiry-days').addEventListener('change', event => {
  if (remoteBusy) {
    renderRemote();
    return;
  }
  const value = event.target.value;
  void remoteAction(() => api.setRemoteExpiry(value === 'none' ? null : Number(value)));
});
get('remote-pair').addEventListener('click', () => void showPairingCode());
get('remote-copy-url').addEventListener('click', () => {
  const url = get('remote-url').value;
  if (url) api.writeClipboard(url);
});
appearanceForm.addEventListener('submit', event => {
  event.preventDefault();
  const fields = appearanceForm.elements;
  appearancePreferences = readAppearancePreferences({
    fontFace: fields.fontFace.value,
    fontSize: fields.fontSize.valueAsNumber,
    scheme: fields.scheme.value,
    cursorStyle: fields.cursorStyle.value,
  });
  const appearance = resolveTerminalAppearance(windowsAppearance, appearancePreferences);
  for (const pane of terminals.values()) pane.applyAppearance(appearance);
  saveWorkspaceLayout();
  appearanceDialog.close();
});
get('split-right').addEventListener('click', () => addPane(current.activeTab, 'right'));
get('split-bottom').addEventListener('click', () => addPane(current.activeTab, 'bottom'));
closePaneButton.addEventListener('click', () => closeActivePane(current?.activeTab));
get('add-cmd-tab').addEventListener('click', () => {
  closeNewTabMenu();
  openShellTab({ shell: 'cmd' });
});
get('add-cmd-tab').addEventListener('contextmenu', event => {
  event.preventDefault();
  if (newTabMenu.hidden) openNewTabMenu();
});
newTabMenuButton.addEventListener('click', toggleNewTabMenu);
newTabMenuButton.addEventListener('keydown', event => {
  if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
  event.preventDefault();
  if (newTabMenu.hidden) openNewTabMenu(event.key === 'ArrowUp' ? 'last' : 'first');
  else (event.key === 'ArrowUp' ? newTabMenuItems().at(-1) : newTabMenuItems()[0])?.focus();
});
newTabMenu.addEventListener('keydown', event => {
  const items = newTabMenuItems();
  const index = items.indexOf(document.activeElement);
  const next = {
    ArrowDown: items[(index + 1) % items.length],
    ArrowUp: index < 0 ? items.at(-1) : items[(index - 1 + items.length) % items.length],
    Home: items[0],
    End: items.at(-1),
  }[event.key];
  if (next) {
    event.preventDefault();
    next.focus();
  } else if (event.key === 'Escape' || event.key === 'Tab') {
    event.preventDefault();
    closeNewTabMenu(true);
  }
});
newTabMenu.addEventListener('focusout', event => {
  const next = event.relatedTarget;
  if (next && !newTabMenu.contains(next) && !newTabSplit.contains(next)) closeNewTabMenu();
});
document.addEventListener('pointerdown', event => {
  if (!newTabMenu.contains(event.target) && !newTabSplit.contains(event.target)) closeNewTabMenu();
}, true);
window.addEventListener('blur', () => closeNewTabMenu());
window.addEventListener('resize', () => closeNewTabMenu());
window.addEventListener('keydown', handleShortcut, true);
workspaceList.addEventListener('pointermove', event => {
  if (workspaceDrag?.pointerId !== event.pointerId) return;
  if (!workspaceDrag.active) {
    if (Math.hypot(event.clientX - workspaceDrag.x, event.clientY - workspaceDrag.y) < 6) return;
    workspaceDrag.active = true;
    workspaceList.setPointerCapture(event.pointerId);
    workspaceDrag.workspace.row.classList.add('is-dragging');
  }
  workspaceDrag.x = event.clientX;
  workspaceDrag.y = event.clientY;
  cancelAnimationFrame(dragScrollFrame);
  updateWorkspaceDrag();
});
workspaceList.addEventListener('pointerup', event => {
  if (workspaceDrag?.pointerId !== event.pointerId) return;
  const bounds = workspaceList.getBoundingClientRect();
  if (workspaceDrag.active && insideWorkspaceList(event.clientX, event.clientY, bounds)) {
    moveWorkspaceBefore(workspaceDrag.workspace, workspaceAtDrop(event.clientY));
  }
  endWorkspaceDrag();
});
workspaceList.addEventListener('pointercancel', endWorkspaceDrag);
workspaceList.addEventListener('lostpointercapture', endWorkspaceDrag);
workspaceList.addEventListener('pointerleave', () => {
  if (!workspaceDrag?.active) endWorkspaceDrag();
});
tabList.addEventListener('keydown', event => {
  if (!event.target.matches('[role=tab]')) return;
  const tabs = current.tabs;
  const index = tabs.indexOf(current.activeTab);
  const next = {
    ArrowLeft: tabs[(index - 1 + tabs.length) % tabs.length],
    ArrowRight: tabs[(index + 1) % tabs.length],
    Home: tabs[0],
    End: tabs.at(-1),
  }[event.key];
  if (!next) return;
  event.preventDefault();
  activateTab(next, false);
  get(`${next.layoutElement.id}-tab`).focus();
});
get('choose-folder').addEventListener('click', focusAddress);
for (const [view, tab] of Object.entries(sidebarTabs)) {
  tab.addEventListener('click', () => {
    if (view !== sidebarView) setSidebarView(view);
  });
}
get('sidebar-views').addEventListener('keydown', event => {
  if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) return;
  event.preventDefault();
  const view = { ArrowLeft: 'folders', Home: 'folders', ArrowRight: 'sessions', End: 'sessions' }[event.key];
  if (view !== sidebarView) setSidebarView(view);
  sidebarTabs[view].focus();
});

let zoomDelta = 0;
document.addEventListener('wheel', event => {
  if (!event.ctrlKey) return;
  event.preventDefault();
  if (!event.target.closest?.('.terminal-host')) return;
  event.stopPropagation();
  zoomDelta += event.deltaY;
  if (Math.abs(zoomDelta) < 40) return;
  const step = zoomDelta < 0 ? 1 : -1;
  zoomDelta = 0;
  const base = Math.round(resolveTerminalAppearance(windowsAppearance, appearancePreferences).fontSize || 14);
  const fontSize = Math.min(48, Math.max(8, base + step));
  if (fontSize === base) return;
  appearancePreferences = { ...appearancePreferences, fontSize };
  const appearance = resolveTerminalAppearance(windowsAppearance, appearancePreferences);
  for (const pane of terminals.values()) pane.applyAppearance(appearance);
  saveWorkspaceLayout();
}, { capture: true, passive: false });

let dropTarget;
function paneAt(position) {
  const ratio = window.devicePixelRatio || 1;
  const element = document.elementFromPoint(position.x / ratio, position.y / ratio)?.closest('.terminal-pane');
  return element && [...terminals.values()].find(pane => pane.element === element);
}
function highlightDropTarget(pane) {
  if (dropTarget === pane) return;
  dropTarget?.element.classList.remove('is-drop-target');
  dropTarget = pane;
  dropTarget?.element.classList.add('is-drop-target');
}
api.onFileDrag({
  over: ({ position }) => highlightDropTarget(position && paneAt(position)),
  drop: ({ paths, position }) => {
    const pane = position && paneAt(position);
    highlightDropTarget(undefined);
    if (!pane || !Array.isArray(paths)) return;
    pane.insertPaths(paths);
    pane.focus();
  },
  leave: () => highlightDropTarget(undefined),
});
setupPC(() => resolveTerminalAppearance(windowsAppearance, appearancePreferences), () => {
  current?.activeTab?.activePane?.focus();
});
activate(undefined);
void refreshTree();
const initialized = api.initialize().then(async ({ folders, home, importFolders, saved, terminalAppearance, shells }) => {
  renderNewTabMenu(shells);
  setExplorerVisible(saved.explorerVisible);
  setSidebarView(saved.sidebarView, false);
  explorerToggle.disabled = false;
  windowsAppearance = terminalAppearance;
  appearancePreferences = saved.appearancePreferences;
  for (const folder of saved.folders) await enqueueFolder(folder.path, { silent: true, bulk: true, saved: folder });
  if (current) activate(workspaces.get(folderKey(saved.active || '')) || current);
  for (const directory of folders) await enqueueFolder(directory, { silent: true });
  if (importFolders) await importCmdFolders();
  else if (!current) await enqueueFolder(home);
}).finally(() => {
  restoring = false;
  saveWorkspaceLayout();
});
