import { readAppearancePreferences, readTerminalAppearance } from './terminal-settings.js';

const { core: { Channel, invoke }, event: { listen } } = window.__TAURI__;
const sessions = new Map();
const subscriptions = [];
let onTerminalData;
let onTerminalExit;
let revision = 0;
const shells = ['cmd', 'powershell', 'wsl'];
const tabNameLength = 40;
const powershellNames = ['PowerShell', 'Windows PowerShell'];

async function call(command, args) {
  try {
    return await invoke(command, args);
  } catch (error) {
    throw new Error(String(error));
  }
}

function send(command, args) {
  void call(command, args).catch(console.error);
}

function subscribe(name, callback) {
  subscriptions.push(listen(name, ({ payload }) => callback(payload)));
}

function savedLayout(value, panes) {
  // A bare number is a cmd pane; other shells are stored as { pane, shell }.
  const pane = Number.isSafeInteger(value) ? value : value?.pane;
  if (Number.isSafeInteger(pane) && pane > 0 && !panes.has(pane)) {
    panes.add(pane);
    return shells.includes(value?.shell) && value.shell !== 'cmd' ? { pane, shell: value.shell } : pane;
  }
  if (value?.direction !== 'right' && value?.direction !== 'bottom') return null;
  const first = savedLayout(value.first, panes);
  const second = savedLayout(value.second, panes);
  if (!first || !second) return first || second;
  const ratio = Number.isFinite(value.ratio) && value.ratio > 0 && value.ratio < 1 ? value.ratio : 0.5;
  return { direction: value.direction, ratio, first, second };
}

function savedTabs(value) {
  const tabs = [];
  const numbers = new Set();
  for (const tab of Array.isArray(value) ? value : []) {
    if (!Number.isSafeInteger(tab?.number) || tab.number < 1 || numbers.has(tab.number)) continue;
    const panes = new Set();
    const layout = savedLayout(tab.layout, panes);
    if (!layout) continue;
    numbers.add(tab.number);
    const name = typeof tab.name === 'string' ? Array.from(tab.name.trim()).slice(0, tabNameLength).join('') : '';
    tabs.push({ number: tab.number, name, layout, activePane: panes.has(tab.activePane) ? tab.activePane : null });
  }
  return tabs;
}

function readWorkspace(value) {
  const folders = [];
  for (const entry of Array.isArray(value?.folders) ? value.folders : []) {
    const directory = typeof entry === 'string' ? entry : entry?.path;
    if (typeof directory !== 'string' || !/^(?:[a-z]:[\\/]|[\\/])/i.test(directory)) continue;
    const tabs = savedTabs(entry.tabs);
    const activeTab = tabs.some(tab => tab.number === entry.activeTab) ? entry.activeTab : null;
    folders.push({ path: directory, tabs, activeTab });
  }
  return {
    folders,
    active: folders.some(folder => folder.path === value.active) ? value.active : null,
    explorerVisible: value?.explorerVisible !== false,
    sidebarView: value?.sidebarView === 'sessions' ? 'sessions' : 'folders',
    appearancePreferences: readAppearancePreferences(value?.appearancePreferences),
  };
}

// The shell starts in `cwd` while that is still a folder, otherwise in `directory`.
// With `resume` ({ tool, id }), cmd first resumes that agent session.
// Resolves to { distro }, a WSL shell's distro or null.
function createTerminal(id, directory, cols, rows, shell, cwd, resume) {
  const session = {};
  const decoder = new TextDecoder();
  const output = new Channel(buffer => {
    if (sessions.get(id) !== session) return;
    const bytes = new Uint8Array(buffer);
    if (bytes[0] === 0) {
      onTerminalData(id, decoder.decode(bytes.subarray(1), { stream: true }));
    } else {
      const remaining = decoder.decode();
      if (remaining) onTerminalData(id, remaining);
      sessions.delete(id);
      onTerminalExit(id, new DataView(bytes.buffer).getUint32(1, true));
    }
  });
  session.ready = call('terminal_create', {
    id, directory, cwd: cwd ?? null, shell, resume: resume ?? null, cols, rows, output,
  }).catch(error => {
    if (sessions.get(id) === session) sessions.delete(id);
    throw error;
  });
  session.input = session.ready.catch(() => {});
  sessions.set(id, session);
  return session.ready;
}

// Resolves to true once the command ran, in order with the other input of the session.
function terminalInput(id, command, args) {
  const session = sessions.get(id);
  if (!session) return Promise.resolve(false);
  session.input = session.input.then(async () => {
    if (sessions.get(id) !== session) return false;
    await call(command, { id, ...args });
    return true;
  }).catch(error => {
    console.error(error);
    return false;
  });
  return session.input;
}

window.cmdn = {
  async initialize() {
    await Promise.all(subscriptions);
    const { saved, appearance, shells, ...launch } = await call('initialize');
    return {
      ...launch,
      saved: readWorkspace(saved),
      terminalAppearance: readTerminalAppearance(appearance),
      shells: {
        powershell: powershellNames.includes(shells?.powershell) ? shells.powershell : powershellNames[0],
        wsl: shells?.wsl === true,
      },
    };
  },
  roots: () => call('folder_roots'),
  async folders(directory) {
    const folders = await call('folder_list', { directory });
    return folders.sort((a, b) => a.name.localeCompare(b.name, 'ja', { numeric: true, sensitivity: 'base' }));
  },
  resolve: (directory, base) => call('folder_resolve', { directory, base }),
  createFolder: (parent, name) => call('create_folder', { parent, name }),
  externalFolders: () => call('external_folders'),
  sessions: () => call('session_list'),
  sessionToolAvailable: tool => call('session_tool_available', { tool }),
  showAppMenu: () => send('show_menu', { kind: 'app' }),
  showFolderMenu: directory => send('show_menu', { kind: 'folder', target: directory }),
  showWorkspaceMenu: (target, path) => send('show_menu', { kind: 'workspace', target, path }),
  showTabMenu: target => send('show_menu', { kind: 'tab', target }),
  tabNameLength,
  onOpenFolder: callback => subscribe('open-folder', ({ directory, preset, shell }) => {
    callback(directory, preset, shells.includes(shell) ? shell : undefined);
  }),
  onCloseWorkspace: callback => subscribe('close-workspace', callback),
  onCloseTab: callback => subscribe('close-tab', callback),
  onRenameTab: callback => subscribe('rename-tab', callback),
  onImportFolders: callback => subscribe('import-folders', callback),
  onRefreshFolders: callback => subscribe('refresh-folders', callback),
  onNewFolder: callback => subscribe('new-folder', callback),
  onTerminalAppearance: callback => subscribe('terminal-appearance', callback),
  onShutdownStatus: callback => subscribe('shutdown-status', callback),
  onPcSettings: callback => subscribe('pc-settings', callback),
  onRemoteSettings: callback => subscribe('remote-settings', callback),
  onRemoteStatus: callback => subscribe('remote-status', callback),
  onRemoteOpenTab: callback => subscribe('remote-open-tab', ({ workspace, shell } = {}) => {
    if (typeof workspace === 'string' && shells.includes(shell)) callback(workspace, shell);
  }),
  onRemoteStartPane: callback => subscribe('remote-start-pane', ({ pane } = {}) => {
    if (typeof pane === 'string') callback(pane);
  }),
  onRemoteResumeSession: callback => subscribe('remote-resume-session', ({ tool, id, cwd } = {}) => {
    if (typeof tool === 'string' && typeof id === 'string' && typeof cwd === 'string') callback({ tool, id, cwd });
  }),
  onRemoteInput: callback => subscribe('remote-input', ({ pane } = {}) => {
    if (typeof pane === 'string') callback(pane);
  }),
  // device: the name of the phone, browser or app that owns the size, when owner is 'remote'.
  onTerminalSize: callback => subscribe('terminal-size', ({ id, cols, rows, owner, device } = {}) => {
    if (typeof id === 'string' && Number.isSafeInteger(cols) && Number.isSafeInteger(rows) && cols > 0 && rows > 0
      && (owner === 'desktop' || owner === 'remote')) callback(id, cols, rows, owner, typeof device === 'string' ? device : '');
  }),
  pcAddresses: () => call('pc_addresses'),
  pcDevices: () => call('pc_devices'),
  pcForget: id => call('pc_forget', { id }),
  pcShare: (address, mode) => call('pc_share', { address, mode }),
  pcSetExpiry: days => call('pc_set_expiry', { days }),
  pcEmergency: () => call('pc_emergency'),
  pcQr: invitation => call('pc_qr', { invitation }),
  onApprovalEnded: callback => subscribe('approval-ended', callback),
  pcCopy: invitation => call('pc_copy', { invitation }),
  pcHistory: () => call('pc_history'),
  onPcApproval: callback => subscribe('pc-approval', callback),
  pcApprove: (id, allow) => call('pc_approve', { id, allow }),
  pcConnect: (invitation, receive, saved = null) => call('pc_connect', { invitation, saved, output: new Channel(receive) }),
  pcSend: message => call('pc_send', { message: JSON.stringify(message) }),
  pcDisconnect: () => send('pc_disconnect'),
  pcStop: () => send('pc_stop'),
  onPcStatus: callback => subscribe('pc-status', callback),
  remoteStatus: () => call('remote_status'),
  setRemoteEnabled: enabled => call('remote_set_enabled', { enabled }),
  remotePairingCode: () => call('remote_pairing_code'),
  setRemoteExpiry: days => call('remote_set_expiry', { days }),
  revokeRemoteDevice: id => call('remote_revoke_device', { id }),
  publishRemote: state => send('remote_publish', { state }),
  saveWorkspaces: snapshot => send('save_workspaces', { snapshot, revision: ++revision }),
  createTerminal,
  writeTerminal: (id, data) => void terminalInput(id, 'terminal_write', { data }),
  resizeTerminal: (id, cols, rows) => void terminalInput(id, 'terminal_resize', { cols, rows }),
  claimTerminal: id => terminalInput(id, 'terminal_claim', {}),
  closeTerminal(id) {
    const session = sessions.get(id);
    sessions.delete(id);
    void session?.ready.then(() => send('terminal_close', { id }), () => {});
  },
  onTerminalData: callback => { onTerminalData = callback; },
  onTerminalExit: callback => { onTerminalExit = callback; },
  pasteClipboard: () => call('paste_clipboard'),
  writeClipboard: text => send('write_clipboard', { text }),
  showNotification: (title, body) => send('show_notification', { title, body }),
  openElevated: (shell, directory) => call('open_elevated', { shell, directory }),
  openUrl: url => send('open_url', { url }),
  onFileDrag: ({ over, drop, leave }) => {
    subscribe('tauri://drag-enter', over);
    subscribe('tauri://drag-over', over);
    subscribe('tauri://drag-drop', drop);
    subscribe('tauri://drag-leave', leave);
  },
};

document.addEventListener('contextmenu', event => event.preventDefault());
for (const button of document.querySelectorAll('[data-window-action]')) {
  button.addEventListener('click', () => send('window_action', { action: button.dataset.windowAction }));
}
