import { readAppearancePreferences, readTerminalAppearance } from './terminal-settings.js';

const { core: { Channel, invoke }, event: { listen } } = window.__TAURI__;
const sessions = new Map();
const subscriptions = [];
let onTerminalData;
let onTerminalExit;
let revision = 0;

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
  if (Number.isSafeInteger(value) && value > 0 && !panes.has(value)) {
    panes.add(value);
    return value;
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
    tabs.push({ number: tab.number, layout, activePane: panes.has(tab.activePane) ? tab.activePane : null });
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
    appearancePreferences: readAppearancePreferences(value?.appearancePreferences),
  };
}

function createTerminal(id, directory, cols, rows) {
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
  session.ready = call('terminal_create', { id, directory, cols, rows, output }).catch(error => {
    if (sessions.get(id) === session) sessions.delete(id);
    throw error;
  });
  session.input = session.ready.catch(() => {});
  sessions.set(id, session);
  return session.ready;
}

function terminalInput(id, command, args) {
  const session = sessions.get(id);
  if (!session) return;
  session.input = session.input.then(() => {
    if (sessions.get(id) === session) return call(command, { id, ...args });
  }).catch(console.error);
}

window.cmdn = {
  async initialize() {
    await Promise.all(subscriptions);
    const { saved, appearance, ...launch } = await call('initialize');
    return { ...launch, saved: readWorkspace(saved), terminalAppearance: readTerminalAppearance(appearance) };
  },
  roots: () => call('folder_roots'),
  async folders(directory) {
    const folders = await call('folder_list', { directory });
    return folders.sort((a, b) => a.name.localeCompare(b.name, 'ja', { numeric: true, sensitivity: 'base' }));
  },
  resolve: (directory, base) => call('folder_resolve', { directory, base }),
  externalFolders: () => call('external_folders'),
  showAppMenu: () => send('show_menu', { kind: 'app' }),
  showFolderMenu: directory => send('show_menu', { kind: 'folder', target: directory }),
  showWorkspaceMenu: (target, path) => send('show_menu', { kind: 'workspace', target, path }),
  showTabMenu: target => send('show_menu', { kind: 'tab', target }),
  onOpenFolder: callback => subscribe('open-folder', ({ directory, preset }) => callback(directory, preset)),
  onCloseWorkspace: callback => subscribe('close-workspace', callback),
  onCloseTab: callback => subscribe('close-tab', callback),
  onImportFolders: callback => subscribe('import-folders', callback),
  onRefreshFolders: callback => subscribe('refresh-folders', callback),
  onTerminalAppearance: callback => subscribe('terminal-appearance', callback),
  onShutdownStatus: callback => subscribe('shutdown-status', callback),
  saveWorkspaces: snapshot => send('save_workspaces', { snapshot, revision: ++revision }),
  createTerminal,
  writeTerminal: (id, data) => terminalInput(id, 'terminal_write', { data }),
  resizeTerminal: (id, cols, rows) => terminalInput(id, 'terminal_resize', { cols, rows }),
  closeTerminal(id) {
    const session = sessions.get(id);
    sessions.delete(id);
    void session?.ready.then(() => send('terminal_close', { id }), () => {});
  },
  onTerminalData: callback => { onTerminalData = callback; },
  onTerminalExit: callback => { onTerminalExit = callback; },
  readClipboard: () => call('read_clipboard'),
  writeClipboard: text => send('write_clipboard', { text }),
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
