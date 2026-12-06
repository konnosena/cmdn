const { app, BrowserWindow, Menu, Tray, clipboard, dialog, ipcMain, nativeTheme } = require('electron');
const { execFile } = require('node:child_process');
const { mkdirSync, readFileSync, renameSync, writeFileSync } = require('node:fs');
const { readdir, stat } = require('node:fs/promises');
const { release } = require('node:os');
const path = require('node:path');
const { promisify } = require('node:util');
const pty = require('node-pty');
const { readTerminalAppearance } = require('./terminal-settings.cjs');

const exec = promisify(execFile);
const home = app.getPath('home');
const system = path.join(process.env.SystemRoot, 'System32');
const iconPath = path.join(__dirname, 'cmdn.ico');
const terminalProcesses = new Map();
const pendingFolders = [];
let window;
let tray;
let rendererReady = false;
let quitting = false;
let pendingImport = false;
let pendingWorkspaces;
let workspaceSaveTimer;

function folderArgument(args, cwd) {
  return args.find(arg => arg.startsWith('--folder='))?.slice('--folder='.length) || cwd;
}

async function resolveFolder(value, base = home) {
  const input = value.trim().replace(/^"(.*)"$/, '$1');
  if (!input) throw new Error('Folder path is empty');
  const directory = input === '~' ? home : path.resolve(base, input.replace(/^~[/\\]/, `${home}\\`));
  if (!(await stat(directory)).isDirectory()) throw new Error('Path is not a folder');
  return directory === path.parse(directory).root ? directory : directory.replace(/[\\/]+$/, '');
}

async function folderRoots() {
  const special = [['ホーム', home], ['デスクトップ', app.getPath('desktop')],
    ['ドキュメント', app.getPath('documents')], ['ダウンロード', app.getPath('downloads')]];
  const locations = (await Promise.all(special.map(async ([name, directory]) => {
    try {
      return { name, path: await resolveFolder(directory) };
    } catch {
      return null;
    }
  }))).filter(Boolean);

  const { stdout } = await exec(path.join(system, 'WindowsPowerShell', 'v1.0', 'powershell.exe'),
    ['-NoProfile', '-NonInteractive', '-Command', '[Environment]::GetLogicalDrives()'],
    { windowsHide: true, timeout: 3000 }).catch(() => ({ stdout: path.parse(home).root }));
  const drives = stdout.split(/\r?\n/).filter(drive => /^[a-z]:\\$/i.test(drive))
    .map(drive => ({ name: drive.slice(0, 2), path: drive }));
  return { locations, drives };
}

async function listFolders(directory) {
  const entries = await readdir(directory, { withFileTypes: true });
  const folders = await Promise.all(entries.map(async entry => {
    const entryPath = path.join(directory, entry.name);
    if (entry.isDirectory() || (entry.isSymbolicLink() && (await stat(entryPath).catch(() => null))?.isDirectory())) {
      return { name: entry.name, path: entryPath };
    }
    return null;
  }));
  return folders.filter(Boolean).sort((a, b) => a.name.localeCompare(b.name, 'ja', { numeric: true, sensitivity: 'base' }));
}

async function externalFolders() {
  const helper = path.join(__dirname, '..', 'dist', 'cmdn-folders.exe');
  const { stdout } = await exec(helper, { windowsHide: true, timeout: 12000 });
  return JSON.parse(stdout);
}

function workspaceStatePath() {
  return path.join(app.getPath('userData'), 'open-folders.json');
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

function workspaceState(value) {
  const folders = [];
  for (const entry of Array.isArray(value?.folders) ? value.folders : []) {
    const directory = typeof entry === 'string' ? entry : entry?.path;
    if (typeof directory !== 'string' || !path.isAbsolute(directory)) continue;
    const tabs = savedTabs(entry.tabs);
    const activeTab = tabs.some(tab => tab.number === entry.activeTab) ? entry.activeTab : null;
    folders.push({ path: directory, tabs, activeTab });
  }
  return { folders, active: folders.some(folder => folder.path === value.active) ? value.active : null };
}

function readWorkspaceState() {
  try {
    return workspaceState(JSON.parse(readFileSync(workspaceStatePath(), 'utf8')));
  } catch (error) {
    if (error.code !== 'ENOENT') console.warn('Could not read open folders', error);
    return workspaceState();
  }
}

function flushWorkspaceState() {
  clearTimeout(workspaceSaveTimer);
  if (!pendingWorkspaces) return;
  const filename = workspaceStatePath();
  const temporary = `${filename}.tmp`;
  try {
    writeFileSync(temporary, JSON.stringify(pendingWorkspaces), 'utf8');
    renameSync(temporary, filename);
    pendingWorkspaces = undefined;
  } catch (error) {
    console.error('Could not save open folders', error);
  }
}

function saveWorkspaceState(snapshot) {
  pendingWorkspaces = workspaceState(snapshot);
  clearTimeout(workspaceSaveTimer);
  workspaceSaveTimer = setTimeout(flushWorkspaceState, 150);
}

function send(channel, ...args) {
  if (window && !window.isDestroyed() && !window.webContents.isDestroyed()) {
    window.webContents.send(channel, ...args);
  }
}

function createTerminal(id, directory, cols, rows) {
  if (terminalProcesses.has(id)) throw new Error('Terminal already exists');
  const network = directory.startsWith('\\\\');
  const env = { ...process.env, TERM: 'xterm-256color', COLORTERM: 'truecolor' };
  if (network) env.CMDN_START_DIRECTORY = directory;
  const terminal = pty.spawn(path.join(system, 'cmd.exe'), network
    ? '/D /V:OFF /K pushd "%CMDN_START_DIRECTORY%"'
    : [], {
    cwd: network ? system : directory,
    env,
    cols,
    rows,
    useConpty: true,
  });

  terminalProcesses.set(id, terminal);
  terminal.onData(data => {
    if (terminalProcesses.get(id) === terminal) send('terminal:data', id, data);
  });
  terminal.onExit(({ exitCode }) => {
    if (terminalProcesses.get(id) !== terminal) return;
    terminalProcesses.delete(id);
    send('terminal:exit', id, exitCode);
  });
}

function closeTerminal(id) {
  const terminal = terminalProcesses.get(id);
  terminalProcesses.delete(id);
  terminal?.kill();
}

function closeTerminals() {
  for (const id of terminalProcesses.keys()) closeTerminal(id);
}

function fromWindow(event) {
  return window && !window.isDestroyed() && event.sender === window.webContents
    && event.senderFrame === window.webContents.mainFrame;
}

function handle(channel, action) {
  ipcMain.handle(channel, (event, ...args) => {
    if (!fromWindow(event)) throw new Error('Unexpected window');
    return action(...args);
  });
}

function listen(channel, action) {
  ipcMain.on(channel, (event, ...args) => {
    if (fromWindow(event)) action(...args);
  });
}

function showWindow() {
  if (!window || window.isDestroyed()) return;
  if (window.isMinimized()) window.restore();
  window.show();
  window.focus();
}

function showFolderMenu(directory) {
  const choices = [
    ['single', 'cmdを1つ開く'],
    ['right', 'cmdを2分割で開く（左右）'],
    ['bottom', 'cmdを2分割で開く（上下）'],
    ['grid', 'cmdを4分割で開く（縦横）'],
  ];
  const menu = Menu.buildFromTemplate(choices.map(([preset, label]) => ({
    id: `folder-${preset}`,
    label,
    click: () => send('folder:open', directory, preset),
  })));
  menu.popup({ window });
}

function showAppMenu() {
  const menu = Menu.buildFromTemplate([
    { id: 'app-import', label: '外部cmdのフォルダーを追加', click: () => send('folder:import-request') },
    { id: 'app-refresh', label: 'フォルダーツリーを更新', click: () => send('folder:refresh-request') },
  ]);
  menu.popup({ window });
}

function showWorkspaceMenu(key) {
  const menu = Menu.buildFromTemplate([
    { id: 'workspace-close', label: '閉じる', click: () => send('workspace:close-request', key) },
  ]);
  menu.popup({ window });
}

function quitFromTray() {
  if (terminalProcesses.size) {
    const options = {
      type: 'question',
      buttons: ['終了', 'キャンセル'],
      defaultId: 1,
      cancelId: 1,
      message: 'cmdnを終了しますか？',
      detail: '開いているすべてのcmdを終了します。',
    };
    const choice = window?.isVisible()
      ? dialog.showMessageBoxSync(window, options)
      : dialog.showMessageBoxSync(options);
    if (choice !== 0) return;
  }
  app.quit();
}

function createTray() {
  tray = new Tray(iconPath);
  tray.setToolTip('cmdn');
  tray.on('click', showWindow);
  tray.setContextMenu(Menu.buildFromTemplate([
    { label: 'cmdnを開く', click: showWindow },
    { type: 'separator' },
    { label: 'cmdnを終了', click: quitFromTray },
  ]));
}

function createWindow() {
  Menu.setApplicationMenu(null);
  app.setAppUserModelId('cmdn.workspace');
  window = new BrowserWindow({
    title: 'cmdn',
    icon: iconPath,
    width: 1360,
    height: 830,
    minWidth: 920,
    minHeight: 540,
    backgroundColor: '#111821',
    titleBarStyle: 'hidden',
    titleBarOverlay: { color: '#141d28', symbolColor: '#c4d0df', height: 40 },
    show: false,
    webPreferences: { preload: path.join(__dirname, 'preload.cjs'), sandbox: true, spellcheck: false },
  });
  window.webContents.setWindowOpenHandler(() => ({ action: 'deny' }));
  window.webContents.on('will-navigate', event => event.preventDefault());
  window.webContents.on('render-process-gone', () => {
    closeTerminals();
    window.destroy();
  });
  window.once('ready-to-show', showWindow);
  window.on('session-end', flushWorkspaceState);
  window.on('close', event => {
    if (quitting) return;
    event.preventDefault();
    window.hide();
  });
  window.loadFile(path.join(__dirname, '..', 'dist', 'index.html'));
}

if (app.isPackaged) {
  // Every packaged release uses the same per-user directory and single-instance lock.
  const profile = path.join(app.getPath('appData'), 'cmdn', 'workspace');
  mkdirSync(profile, { recursive: true });
  app.commandLine.removeSwitch('user-data-dir');
  app.setPath('userData', profile);
  app.setPath('sessionData', profile);
}

const launch = {
  folder: folderArgument(process.argv, process.cwd()),
  importFolders: process.argv.includes('--import-cmd-folders'),
};
if (!app.requestSingleInstanceLock(launch)) {
  app.quit();
} else {
  pendingImport = launch.importFolders;
  if (!pendingImport) pendingFolders.push(launch.folder);
  app.on('second-instance', (_event, args, cwd, data) => {
    if (data?.importFolders) {
      if (rendererReady) send('folder:import-request');
      else pendingImport = true;
    } else {
      const directory = data?.folder || folderArgument(args, cwd);
      if (rendererReady) send('folder:open', directory);
      else pendingFolders.push(directory);
    }
    showWindow();
  });
  app.on('before-quit', () => { quitting = true; });

  app.whenReady().then(() => {
    const appearance = readTerminalAppearance(nativeTheme.shouldUseDarkColors, Number(release().split('.')[2]))
      .catch(error => {
        console.warn('Could not read Windows terminal appearance', error);
        return {};
      });
    handle('app:initialize', async () => {
      const terminalAppearance = await appearance;
      rendererReady = true;
      const importFolders = pendingImport;
      pendingImport = false;
      return { folders: pendingFolders.splice(0), home, importFolders, saved: readWorkspaceState(), terminalAppearance };
    });
    handle('folder:roots', folderRoots);
    handle('folder:list', listFolders);
    handle('folder:resolve', resolveFolder);
    handle('folder:external', externalFolders);
    listen('folder:menu', showFolderMenu);
    listen('app:menu', showAppMenu);
    listen('workspace:menu', showWorkspaceMenu);
    listen('workspace:save', saveWorkspaceState);
    handle('terminal:create', createTerminal);
    listen('terminal:input', (id, data) => terminalProcesses.get(id)?.write(data));
    listen('terminal:resize', (id, cols, rows) => terminalProcesses.get(id)?.resize(cols, rows));
    listen('terminal:close', closeTerminal);
    handle('clipboard:read', () => clipboard.readText());
    listen('clipboard:write', text => clipboard.writeText(text));
    createTray();
    createWindow();
  });
  app.on('window-all-closed', () => app.quit());
  app.on('will-quit', () => {
    flushWorkspaceState();
    closeTerminals();
    tray?.destroy();
  });
}
