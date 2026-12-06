const { contextBridge, ipcRenderer } = require('electron');

function subscribe(channel, callback) {
  ipcRenderer.on(channel, (_event, ...args) => callback(...args));
}

contextBridge.exposeInMainWorld('cmdn', {
  initialize: () => ipcRenderer.invoke('app:initialize'),
  showAppMenu: () => ipcRenderer.send('app:menu'),
  roots: () => ipcRenderer.invoke('folder:roots'),
  folders: directory => ipcRenderer.invoke('folder:list', directory),
  resolve: (directory, base) => ipcRenderer.invoke('folder:resolve', directory, base),
  onOpenFolder: callback => subscribe('folder:open', callback),
  showFolderMenu: directory => ipcRenderer.send('folder:menu', directory),
  showWorkspaceMenu: key => ipcRenderer.send('workspace:menu', key),
  onCloseWorkspace: callback => subscribe('workspace:close-request', callback),
  saveWorkspaces: state => ipcRenderer.send('workspace:save', state),
  externalFolders: () => ipcRenderer.invoke('folder:external'),
  onImportFolders: callback => subscribe('folder:import-request', callback),
  onRefreshFolders: callback => subscribe('folder:refresh-request', callback),
  createTerminal: (id, directory, cols, rows) => ipcRenderer.invoke('terminal:create', id, directory, cols, rows),
  writeTerminal: (id, data) => ipcRenderer.send('terminal:input', id, data),
  resizeTerminal: (id, cols, rows) => ipcRenderer.send('terminal:resize', id, cols, rows),
  closeTerminal: id => ipcRenderer.send('terminal:close', id),
  onTerminalData: callback => subscribe('terminal:data', callback),
  onTerminalExit: callback => subscribe('terminal:exit', callback),
  readClipboard: () => ipcRenderer.invoke('clipboard:read'),
  writeClipboard: text => ipcRenderer.send('clipboard:write', text),
});
