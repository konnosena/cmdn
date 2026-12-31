import { Terminal } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import { SearchAddon } from '@xterm/addon-search';
import { WebLinksAddon } from '@xterm/addon-web-links';
import { icon } from './icons.js';
import { formatDroppedPaths } from './shell-paths.js';
import {
  KittyNotifications, bodyLength, cleanText, clipboardText, notificationPayloadLimit, titleLength,
} from './osc-requests.js';

export const shellLabels = { cmd: 'cmd', powershell: 'PowerShell', wsl: 'WSL' };

// A pane shows at most one toast in this time, so a misbehaving program cannot flood the desktop.
const notificationInterval = 3000;

const compositionSegments = new Intl.Segmenter(undefined, { granularity: 'grapheme' });

// The longest tab label taken from a program's title, in characters.
const tabTitleLength = 200;
// A shell's own executable says nothing about what runs in it.
const shellTitle = /^(?:(?:.*[\\/])?(?:powershell|pwsh|wsl|wslhost)(?:\.exe)?|windows powershell)$/i;
// cmd shows `<path>\cmd.exe` at the prompt and `<path>\cmd.exe - <command>` while a command runs.
const cmdTitle = /^(?:.*?[\\/])?cmd\.exe(?: - (.*))?$/is;
// Claude Code animates a status glyph in front of its title.
const claudeGlyph = /^[✳◐◑◓◒]\uFE0F?\s+/;

// A program's title as a tab label: '' when it names only the shell.
export function cleanTitle(title) {
  const text = String(title)
    .replace(/\p{Cc}/gu, ' ')
    .replace(/[\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/g, '')
    .replace(/\s+/g, ' ')
    .trim();
  if (shellTitle.test(text)) return '';
  const command = cmdTitle.exec(text);
  const label = (command ? command[1] ?? '' : text).replace(claudeGlyph, '').trim();
  return Array.from(label).slice(0, tabTitleLength).join('');
}

// The path in an OSC 7 `file://<host>/<path>` URL.
function fileUrlPath(url) {
  const match = /^file:\/\/[^/]*(\/[^?#]*)/i.exec(url);
  if (!match) return '';
  try {
    return decodeURIComponent(match[1]);
  } catch {
    return '';
  }
}

const defaultTheme = {
  background: '#000000', foreground: '#f0f0f0', cursor: '#f0f0f0',
  selectionBackground: '#333333', black: '#1c1c1c', red: '#f07d86', green: '#81cb9e',
  yellow: '#e8bc7f', blue: '#82b6fa', magenta: '#c3a6ed', cyan: '#78cad9', white: '#dce5ee',
  brightBlack: '#899bae', brightRed: '#ff9da5', brightGreen: '#a0ddb4', brightYellow: '#ffd194',
  brightBlue: '#a3ccff', brightMagenta: '#dfbfff', brightCyan: '#9ee5ee', brightWhite: '#f4f8fd',
};

// When the user last pressed a key or a pointer anywhere in the window. Focus that follows one is the user's,
// as when a click on a tab or a shortcut moves to a pane; focus that cmdn moves on its own is not.
let lastGesture = -Infinity;
for (const type of ['pointerdown', 'keydown']) {
  window.addEventListener(type, () => { lastGesture = performance.now(); }, true);
}

const searchDecorations = {
  matchBackground: '#4a4a2a',
  matchBorder: '#8a8a55',
  matchOverviewRuler: '#8a8a55',
  activeMatchBackground: '#6b5a1f',
  activeMatchBorder: '#e8bc7f',
  activeMatchColorOverviewRuler: '#e8bc7f',
};

export class TerminalPane {
  constructor(workspace, number, onFocus, onUpdate, onActivity, appearance = {}, shell = 'cmd') {
    this.workspace = workspace;
    this.number = number;
    this.shell = shell;
    this.label = shellLabels[shell];
    this.id = crypto.randomUUID();
    this.onUpdate = onUpdate;
    this.onActivity = onActivity;
    this.running = false;
    // True once the shell session exists, so the phone can attach to it.
    this.connected = false;
    this.onRunningChange = undefined;
    // When something last happened here (ms since epoch; 0 for a restored pane). Output does not count.
    this.changedAt = 0;
    this.onChanged = undefined;
    // Set by the owner: shows a program's notification and returns true, or false while the pane is in view.
    this.onNotification = undefined;
    this.quietUntil = 0;
    this.kittyNotifications = new KittyNotifications();
    // While a phone, browser or app owns the size, xterm follows the PTY instead of the window.
    this.remoteOwned = false;
    this.desktopSize = undefined;
    this.pasting = false;
    this.activity = '';
    this.hasProgramStatus = false;
    this.hasClaudeTitle = false;
    // The program's title, cleaned for the tab label.
    this.title = '';
    this.onTitle = undefined;
    // The folder the shell starts in; undefined for the workspace folder.
    this.directory = undefined;
    // The folder the shell last reported, as a Windows path, for new tabs and splits.
    this.cwd = undefined;
    // A WSL shell's distro, which names the Windows paths of its Linux folders.
    this.distro = undefined;
    // { tool, id } of the agent session this pane resumes on its first start.
    // `started` and `done` follow the program through cmd's title.
    this.resume = undefined;
    this.disposed = false;
    this.element = document.createElement('section');
    this.element.className = 'terminal-pane';
    this.element.setAttribute('aria-label', `${this.label} ${number}`);

    this.exitActions = document.createElement('div');
    this.exitActions.className = 'pane-exit';
    this.exitActions.hidden = true;
    this.status = document.createElement('span');
    this.status.className = 'pane-status';
    this.status.setAttribute('role', 'status');
    const restart = document.createElement('button');
    restart.className = 'toolbar-button';
    restart.type = 'button';
    restart.textContent = `${this.label}を再起動`;
    restart.addEventListener('click', () => {
      void this.start();
      this.focus();
    });
    this.exitActions.append(this.status, restart);

    this.surface = document.createElement('div');
    this.surface.className = 'pane-surface';
    this.host = document.createElement('div');
    this.host.className = 'terminal-host';
    // Names the device that has the size.
    const remoteSize = document.createElement('span');
    remoteSize.className = 'pane-remote-size';
    this.remoteDevice = document.createElement('span');
    this.remoteDevice.className = 'pane-remote-device';
    remoteSize.append(icon('width'), this.remoteDevice);
    this.surface.append(this.host, this.createSearchBar(), remoteSize);
    this.element.append(this.surface, this.exitActions);
    this.element.addEventListener('focusin', onFocus);
    // A click anywhere in the pane, or the user moving the focus to it, takes the size back.
    this.element.addEventListener('pointerdown', () => this.claim(), true);
    this.element.addEventListener('focusin', () => {
      if (performance.now() - lastGesture < 1000) this.claim();
    });
    this.host.addEventListener('contextmenu', event => this.handleContextMenu(event), { capture: true });

    this.terminal = new Terminal({
      lineHeight: 1.16,
      cursorBlink: true,
      scrollback: 7000,
      windowsPty: { backend: 'conpty' },
      allowProposedApi: true,
      // OSC 8 links (Claude Code prints them) would otherwise get xterm's confirm() and window.open().
      linkHandler: {
        activate: (event, uri) => {
          if (event.ctrlKey) window.cmdn.openUrl(uri);
        },
      },
    });
    this.fitAddon = new FitAddon();
    this.searchAddon = new SearchAddon();
    this.terminal.loadAddon(this.fitAddon);
    this.terminal.loadAddon(this.searchAddon);
    this.terminal.loadAddon(new WebLinksAddon((event, uri) => {
      if (event.ctrlKey) window.cmdn.openUrl(uri);
    }));
    this.searchAddon.onDidChangeResults(({ resultIndex, resultCount }) => {
      this.searchCount.textContent = !this.searchInput.value ? ''
        : resultCount ? `${resultIndex + 1}/${resultCount}` : '0件';
    });
    this.applyAppearance(appearance);
  }

  createSearchBar() {
    const bar = document.createElement('div');
    bar.className = 'pane-search';
    bar.hidden = true;
    this.searchBar = bar;
    this.searchInput = document.createElement('input');
    this.searchInput.type = 'text';
    this.searchInput.placeholder = '検索';
    this.searchInput.setAttribute('aria-label', '端末内を検索');
    this.searchCount = document.createElement('span');
    this.searchCount.className = 'pane-search-count';
    const button = (label, text, action) => {
      const element = document.createElement('button');
      element.type = 'button';
      element.className = 'pane-search-button';
      element.textContent = text;
      element.title = label;
      element.setAttribute('aria-label', label);
      element.addEventListener('click', action);
      return element;
    };
    bar.append(this.searchInput, this.searchCount,
      button('前へ (Shift+Enter)', '↑', () => this.findNext(true)),
      button('次へ (Enter)', '↓', () => this.findNext(false)),
      button('閉じる (Esc)', '×', () => this.closeSearch()));
    this.searchInput.addEventListener('input', () => this.findNext(false, true));
    this.searchInput.addEventListener('keydown', event => {
      if (event.key === 'Escape') {
        this.closeSearch();
      } else if (event.key === 'Enter') {
        this.findNext(event.shiftKey);
      } else {
        return;
      }
      event.preventDefault();
    });
    return bar;
  }

  openSearch() {
    this.searchBar.hidden = false;
    const selection = this.terminal.getSelection();
    if (selection && !selection.includes('\n')) this.searchInput.value = selection;
    this.searchInput.focus();
    this.searchInput.select();
    this.findNext(false, true);
  }

  closeSearch() {
    this.searchBar.hidden = true;
    this.searchAddon.clearDecorations();
    this.searchCount.textContent = '';
    this.terminal.focus();
  }

  findNext(backward, incremental = false) {
    const term = this.searchInput.value;
    if (!term) {
      this.searchAddon.clearDecorations();
      this.searchCount.textContent = '';
      return;
    }
    const options = { caseSensitive: false, incremental, decorations: searchDecorations };
    if (backward) this.searchAddon.findPrevious(term, options);
    else this.searchAddon.findNext(term, options);
  }

  markChanged() {
    // The owner looks at the old time first, to tell whether the order changes.
    this.onChanged?.(this);
    this.changedAt = Date.now();
  }

  insertPaths(paths) {
    if (!this.running || !paths.length) return;
    this.markChanged();
    this.claim();
    window.cmdn.writeTerminal(this.id, formatDroppedPaths(paths, this.shell));
  }

  applyAppearance(appearance) {
    const theme = { ...defaultTheme, ...appearance.theme };
    theme.cursorAccent = theme.background;
    this.surface.style.setProperty('--console-background', theme.background);
    this.surface.style.setProperty('--console-foreground', theme.foreground);
    const fallbackFont = 'Cascadia Mono, Consolas, Yu Gothic UI, monospace';
    const fontFamily = typeof appearance.fontFace === 'string' && appearance.fontFace.trim()
      ? `${JSON.stringify(appearance.fontFace)}, ${fallbackFont}`
      : fallbackFont;
    const fontSize = appearance.fontSize || 14;
    this.terminal.options = {
      theme,
      fontFamily,
      fontSize,
      cursorStyle: appearance.cursorStyle || 'block',
    };
    // xterm renders the committed rows and the IME input in separate elements.
    this.host.style.fontFamily = fontFamily;
    this.host.style.fontSize = `${fontSize}px`;
    this.host.style.fontWeight = this.terminal.options.fontWeight;
    this.fit();
  }

  mount() {
    this.terminal.open(this.host);
    this.terminal.textarea?.setAttribute('aria-label', `${this.label} ${this.number}の入力`);
    this.terminal.textarea?.addEventListener('compositionupdate', event => {
      this.alignComposition(event.data);
    });
    this.terminal.onData(data => {
      if (this.running) window.cmdn.writeTerminal(this.id, data);
    });
    // Mouse reports in xterm's default encoding (mouse tracking without SGR mode 1006) arrive here.
    // Past column or row 94 a coordinate byte is no longer ASCII, and Windows Terminal drops those too.
    this.terminal.onBinary(data => {
      if (this.running && /^[\x00-\x7f]*$/.test(data)) window.cmdn.writeTerminal(this.id, data);
    });
    // Only user input takes the size back; xterm's own replies also arrive through onData.
    // onKey fires before the key's data, and capture runs before xterm's paste and IME handlers.
    this.terminal.onKey(() => {
      this.markChanged();
      this.claim();
    });
    for (const type of ['paste', 'compositionend', 'input']) {
      this.host.addEventListener(type, event => {
        if (event.target === this.terminal.textarea && !(type === 'input' && event.isComposing)) {
          this.markChanged();
          this.claim();
        }
      }, { capture: true });
    }
    this.terminal.parser.registerOscHandler(7501, data => this.handleProgramStatus(data));
    this.terminal.parser.registerOscHandler(9, data => this.handleProgress(data));
    this.terminal.parser.registerOscHandler(9, data => this.handleTextNotification(data));
    this.terminal.parser.registerOscHandler(777, data => this.handleNotifyCommand(data));
    this.terminal.parser.registerOscHandler(99, data => this.handleKittyNotification(data));
    this.terminal.parser.registerOscHandler(52, data => this.handleClipboard(data));
    this.terminal.parser.registerOscHandler(133, data => {
      if (data === 'A' || data.startsWith('A;')) this.clearActivity();
      return false;
    });
    this.terminal.parser.registerOscHandler(7, data => {
      this.reportFolder(fileUrlPath(data));
      return true;
    });
    // Only 9;9 (Windows Terminal's folder report); other OSC 9 sequences go to their own handlers.
    this.terminal.parser.registerOscHandler(9, data => {
      if (!data.startsWith('9;')) return false;
      this.reportFolder(data.slice(2).replace(/^"(.*)"$/s, '$1'));
      return true;
    });
    this.terminal.onTitleChange(title => this.handleTitleActivity(title));
    this.terminal.onTitleChange(title => this.setTitle(title));
    this.terminal.onResize(({ cols, rows }) => {
      if (this.running && !this.remoteOwned) window.cmdn.resizeTerminal(this.id, cols, rows);
      this.onUpdate();
    });
    this.terminal.attachCustomKeyEventHandler(event => this.handleKey(event));
    this.observer = new ResizeObserver(() => this.fit());
    this.observer.observe(this.host);
    void this.start();
  }

  handleProgramStatus(data) {
    // The native side answers Claude Code's status probe, even while this window is hidden.
    if (data === '?') return true;
    if (!this.running || data.length > 4096) return true;
    const fields = data.split(':');
    if (fields.some(field => field.startsWith('id=') && field.length > 3)) return true;
    const state = fields.find(field => field.startsWith('state='))?.slice(6);
    if (['idle', 'working', 'done', 'blocked', 'error', 'clear'].includes(state)) {
      this.hasProgramStatus = state !== 'clear';
      this.setActivity({ idle: 'ready', working: 'working', done: 'ready', blocked: 'blocked' }[state] || '');
    }
    return true;
  }

  handleProgress(data) {
    const match = /^4;([0-4])(?:;\d{0,3})?$/.exec(data);
    if (!match) return false;
    if (this.running && !this.hasProgramStatus) {
      this.setActivity(match[1] === '1' || match[1] === '3' ? 'working' : '');
    }
    return true;
  }

  // OSC 9 with text is iTerm2's notification. A number first is a ConEmu command instead,
  // such as 4 (progress) or 9 (directory), so it is left to the other OSC 9 handlers.
  handleTextNotification(data) {
    if (/^\d+(?:;|$)/.test(data)) return false;
    if (data.length <= notificationPayloadLimit) this.notify('', data);
    return true;
  }

  // OSC 777;notify;title;body, from urxvt and foot. Other 777 commands are not notifications.
  handleNotifyCommand(data) {
    if (!data.startsWith('notify;')) return false;
    if (data.length <= notificationPayloadLimit) {
      const [, title, ...body] = data.split(';');
      this.notify(title, body.join(';'));
    }
    return true;
  }

  handleKittyNotification(data) {
    const notification = this.kittyNotifications.handle(data);
    if (notification) this.notify(notification.title, notification.body);
    return true;
  }

  notify(title, body) {
    if (!this.running || !this.onNotification) return;
    const now = Date.now();
    if (now < this.quietUntil) return;
    title = cleanText(title, titleLength);
    body = cleanText(body, bodyLength);
    if (!title && !body) return;
    if (this.onNotification(this, title, body)) this.quietUntil = now + notificationInterval;
  }

  // OSC 52 copies a program's text, for example from vim or tmux over SSH. It never reads the clipboard.
  handleClipboard(data) {
    const text = this.running ? clipboardText(data) : undefined;
    if (text) window.cmdn.writeClipboard(text);
    return true;
  }

  handleTitleActivity(title) {
    const prompt = /(^|[\\/])cmd\.exe$/i.test(title);
    if (this.resume && !this.resume.done) {
      // cmd names itself alone at the prompt, so the resumed program has ended
      // once that title follows any other.
      if (!prompt) this.resume.started = true;
      else if (this.resume.started) this.resume.done = true;
    }
    if (prompt) {
      this.clearActivity();
      return;
    }
    if (!this.running || this.hasProgramStatus) return;

    // The Claude title still reports progress if its status probe timed out.
    const match = /^([✳◐◑◓◒])\uFE0F?\s+(.+)$/.exec(title);
    if (title === 'Claude Code' || match?.[2] === 'Claude Code') this.hasClaudeTitle = true;
    if (match && this.hasClaudeTitle) this.setActivity(match[1] === '✳' ? 'ready' : 'working');
  }

  setTitle(title) {
    const label = this.running ? cleanTitle(title) : '';
    if (label === this.title) return;
    this.title = label;
    this.onTitle?.(this);
  }

  // Keeps a reported folder as a Windows path; one that has none leaves the folder unknown.
  reportFolder(path) {
    // OSC 7 writes a drive path as /C:/Users.
    const drive = /^\/?([a-z]:)([\\/].*)?$/is.exec(path);
    if (drive) {
      this.cwd = drive[1] + (drive[2] || '\\').replaceAll('/', '\\');
    } else if (path.startsWith('\\\\') || (this.shell !== 'wsl' && path.startsWith('//'))) {
      this.cwd = path.replaceAll('/', '\\');
    } else if (this.shell === 'wsl' && path.startsWith('/')) {
      // WSL mounts drives at /mnt/<letter>; other folders are under \\wsl.localhost\<distro>.
      const mount = /^\/mnt\/([a-z])(\/.*)?$/is.exec(path);
      this.cwd = mount ? `${mount[1].toUpperCase()}:${(mount[2] || '\\').replaceAll('/', '\\')}`
        : this.distro ? `\\\\wsl.localhost\\${this.distro}${path.replaceAll('/', '\\')}` : undefined;
    } else {
      this.cwd = undefined;
    }
  }

  clearActivity() {
    this.hasProgramStatus = false;
    this.hasClaudeTitle = false;
    this.setActivity('');
  }

  setActivity(activity) {
    if (this.activity === activity) return;
    this.activity = activity;
    this.changedAt = Date.now();
    this.onActivity();
  }

  alignComposition(text) {
    const composition = this.host.querySelector('.composition-view.active');
    const screen = this.host.querySelector('.xterm-screen');
    // Reuse the width table from the pinned xterm version, which also lays out
    // the committed text. If it changes, xterm's native composition still works.
    const unicode = this.terminal._core?.unicodeService;
    if (!text || !composition || !screen || !unicode?.getStringCellWidth) return;

    const cellWidth = screen.getBoundingClientRect().width / this.terminal.cols;
    if (!cellWidth) return;
    const segments = Array.from(compositionSegments.segment(text), ({ segment }) => ({
      text: segment,
      width: unicode.getStringCellWidth(segment),
    }));
    if (!segments.some(segment => segment.width > 1)) return;

    const content = document.createDocumentFragment();
    let narrowText = '';
    for (const segment of segments) {
      if (segment.width <= 1) {
        narrowText += segment.text;
        continue;
      }
      if (narrowText) {
        content.append(narrowText);
        narrowText = '';
      }
      const cell = document.createElement('span');
      cell.style.width = `${segment.width * cellWidth}px`;
      cell.textContent = segment.text;
      content.append(cell);
    }
    if (narrowText) content.append(narrowText);
    composition.replaceChildren(content);
  }

  handleKey(event) {
    if (event.type !== 'keydown' || !event.ctrlKey || event.altKey) return true;
    const key = event.key.toLowerCase();
    if (key === 'f' && event.shiftKey) {
      this.openSearch();
    } else if (key === 'c' && (event.shiftKey || this.terminal.hasSelection())) {
      if (this.terminal.hasSelection()) window.cmdn.writeClipboard(this.terminal.getSelection());
    } else if (key === 'v' && !event.isComposing) {
      // Ctrl+V pastes like Ctrl+Shift+V instead of sending ^V to the shell.
      this.pasteClipboard();
    } else {
      return true;
    }
    event.preventDefault();
    return false;
  }

  handleContextMenu(event) {
    // xterm's browser menu handler would move the textarea away from the cursor.
    event.preventDefault();
    event.stopPropagation();
    if (event.button !== 2 || (!event.shiftKey && this.terminal.modes.mouseTrackingMode !== 'none')) return;

    const selection = this.terminal.getSelection();
    if (selection) {
      window.cmdn.writeClipboard(selection);
      this.terminal.clearSelection();
    } else {
      this.terminal.focus();
      this.pasteClipboard();
    }
  }

  pasteClipboard() {
    // Finish one paste before starting another, so key repeat cannot pile up image saves.
    if (!this.running || this.pasting) return;
    this.pasting = true;
    this.markChanged();
    this.claim();
    void window.cmdn.pasteClipboard().then(content => {
      if (!this.running) return;
      // Files and images are pasted as paths, which programs like Claude Code read as attachments.
      const paths = content.kind === 'files' ? content.paths : content.kind === 'image' ? [content.path] : [];
      if (content.kind === 'text' && content.text) this.terminal.paste(content.text);
      else if (paths.length) this.terminal.paste(formatDroppedPaths(paths, this.shell));
    }).catch(console.error).finally(() => {
      this.pasting = false;
    });
  }

  fit() {
    if (!this.host.clientWidth || !this.host.clientHeight) return;
    if (!this.remoteOwned) {
      this.fitAddon.fit();
      return;
    }
    // Keep the desktop size known, so taking the pane back resizes it only once. Measured without the scrollbars
    // that a larger remote grid adds, which are gone once the pane is back.
    this.host.style.overflow = 'hidden';
    const size = this.fitAddon.proposeDimensions();
    this.host.style.overflow = '';
    if (!this.running || !(size?.cols > 0) || !(size?.rows > 0)) return;
    if (size.cols === this.desktopSize?.cols && size.rows === this.desktopSize?.rows) return;
    this.desktopSize = { cols: size.cols, rows: size.rows };
    window.cmdn.resizeTerminal(this.id, size.cols, size.rows);
  }

  // Follows a PTY resize reported by the native side. device names the remote owner.
  followSize(owner, cols, rows, device = '') {
    if (owner === 'remote') {
      this.remoteDevice.textContent = device || '接続先';
      if (!this.remoteOwned) {
        this.remoteOwned = true;
        this.desktopSize = { cols: this.terminal.cols, rows: this.terminal.rows };
        this.element.classList.add('is-remote-sized');
      }
      if (cols !== this.terminal.cols || rows !== this.terminal.rows) this.terminal.resize(cols, rows);
    } else if (this.remoteOwned) {
      // Match the PTY first, in case the pane is hidden and cannot fit.
      if (cols !== this.terminal.cols || rows !== this.terminal.rows) this.terminal.resize(cols, rows);
      this.useDesktopSize();
    }
    // Desktop-owned resizes are echoes of this pane's own reports.
  }

  // Input, a click or the focus on this PC takes the size back.
  claim() {
    if (!this.remoteOwned || !this.running) return;
    // The claim is queued before the input that follows it.
    void window.cmdn.claimTerminal(this.id);
    this.useDesktopSize();
  }

  useDesktopSize() {
    this.remoteOwned = false;
    this.element.classList.remove('is-remote-sized');
    const { cols, rows } = this.terminal;
    this.fit();
    // A changed size is reported by onResize; an unchanged one still has to reach the PTY.
    if (this.running && this.terminal.cols === cols && this.terminal.rows === rows) {
      window.cmdn.resizeTerminal(this.id, cols, rows);
    }
  }

  setConnected(connected) {
    if (this.connected === connected) return;
    this.connected = connected;
    this.onRunningChange?.();
  }

  focus() {
    this.fit();
    this.terminal.focus();
  }

  async start() {
    this.terminal.reset();
    this.kittyNotifications.clear();
    this.exitActions.hidden = true;
    // A new session starts with the desktop size.
    this.remoteOwned = false;
    this.element.classList.remove('is-remote-sized');
    this.setConnected(false);
    this.fit();
    this.running = true;
    this.status.textContent = '';
    this.setTitle('');
    // Until the shell reports a folder, assume the one it was asked to start in.
    this.cwd = this.directory;
    this.distro = undefined;
    try {
      // Only the first start resumes; a restarted shell is a plain one.
      const resume = this.resume && !this.resume.requested ? { tool: this.resume.tool, id: this.resume.id } : null;
      if (this.resume) this.resume.requested = true;
      const started = await window.cmdn.createTerminal(this.id, this.workspace.path, this.terminal.cols,
        this.terminal.rows, this.shell, this.directory, resume);
      if (typeof started?.distro === 'string') this.distro = started.distro;
      if (this.running && !this.disposed) this.setConnected(true);
    } catch (error) {
      if (this.disposed) return;
      this.stop('起動できませんでした');
      this.terminal.writeln(error.message);
    }
  }

  stop(label) {
    if (this.resume) this.resume.done = true;
    this.running = false;
    this.setConnected(false);
    this.clearActivity();
    this.setTitle('');
    this.status.textContent = label;
    this.exitActions.hidden = false;
  }

  dispose() {
    this.disposed = true;
    this.running = false;
    this.setConnected(false);
    this.clearActivity();
    this.observer?.disconnect();
    this.terminal.dispose();
    if (this.observer) window.cmdn.closeTerminal(this.id);
  }
}
