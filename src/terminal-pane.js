import { Terminal } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import { icon, iconButton } from './icons.js';

const defaultTheme = {
  background: '#101721', foreground: '#dde7f2', cursor: '#80bdff', cursorAccent: '#101721',
  selectionBackground: '#315479', black: '#1c2837', red: '#f07d86', green: '#81cb9e',
  yellow: '#e8bc7f', blue: '#82b6fa', magenta: '#c3a6ed', cyan: '#78cad9', white: '#dce5ee',
  brightBlack: '#899bae', brightRed: '#ff9da5', brightGreen: '#a0ddb4', brightYellow: '#ffd194',
  brightBlue: '#a3ccff', brightMagenta: '#dfbfff', brightCyan: '#9ee5ee', brightWhite: '#f4f8fd',
};

export class TerminalPane {
  constructor(workspace, number, onFocus, onClose, onUpdate, appearance = {}) {
    this.workspace = workspace;
    this.number = number;
    this.id = crypto.randomUUID();
    this.onUpdate = onUpdate;
    this.running = false;
    this.disposed = false;
    this.element = document.createElement('section');
    this.element.className = 'terminal-pane';
    this.element.setAttribute('aria-label', `cmd ${number}`);

    const header = document.createElement('header');
    header.className = 'pane-header';
    const title = document.createElement('span');
    title.className = 'pane-title';
    title.append(icon('terminal'), `cmd ${number}`);
    this.status = document.createElement('span');
    this.status.className = 'pane-status';
    this.restart = iconButton('refresh', 'cmdを再起動');
    this.restart.hidden = true;
    this.restart.addEventListener('click', () => {
      void this.start();
      this.focus();
    });
    const close = iconButton('close', `cmd ${number}を閉じる`);
    close.addEventListener('click', onClose);
    header.append(title, this.status, this.restart, close);

    this.surface = document.createElement('div');
    this.surface.className = 'pane-surface';
    this.host = document.createElement('div');
    this.host.className = 'terminal-host';
    this.surface.append(this.host);
    this.element.append(header, this.surface);
    this.element.addEventListener('focusin', onFocus);
    header.addEventListener('click', event => {
      if (!event.target.closest('button')) this.focus();
    });

    this.terminal = new Terminal({
      lineHeight: 1.16,
      cursorBlink: true,
      scrollback: 7000,
      windowsPty: { backend: 'conpty' },
    });
    this.fitAddon = new FitAddon();
    this.terminal.loadAddon(this.fitAddon);
    this.applyAppearance(appearance);
  }

  applyAppearance(appearance) {
    const theme = { ...defaultTheme, ...appearance.theme };
    theme.cursorAccent = theme.background;
    this.surface.style.setProperty('--console-background', theme.background);
    const fallbackFont = 'Cascadia Mono, Consolas, Yu Gothic UI, monospace';
    const fontFamily = typeof appearance.fontFace === 'string' && appearance.fontFace.trim()
      ? `${JSON.stringify(appearance.fontFace)}, ${fallbackFont}`
      : fallbackFont;
    this.terminal.options = {
      theme,
      fontFamily,
      fontSize: appearance.fontSize || 14,
      cursorStyle: appearance.cursorStyle || 'block',
    };
    this.fit();
  }

  mount() {
    this.terminal.open(this.host);
    this.terminal.textarea?.setAttribute('aria-label', `cmd ${this.number}の入力`);
    this.terminal.onData(data => {
      if (this.running) window.cmdn.writeTerminal(this.id, data);
    });
    this.terminal.onResize(({ cols, rows }) => {
      if (this.running) window.cmdn.resizeTerminal(this.id, cols, rows);
      this.onUpdate();
    });
    this.terminal.attachCustomKeyEventHandler(event => this.handleKey(event));
    this.observer = new ResizeObserver(() => this.fit());
    this.observer.observe(this.host);
    void this.start();
  }

  handleKey(event) {
    if (event.type !== 'keydown' || !event.ctrlKey || event.altKey) return true;
    const key = event.key.toLowerCase();
    if (key === 'c' && (event.shiftKey || this.terminal.hasSelection())) {
      if (this.terminal.hasSelection()) window.cmdn.writeClipboard(this.terminal.getSelection());
    } else if (key === 'v' && event.shiftKey) {
      void window.cmdn.readClipboard().then(text => {
        if (this.running) this.terminal.paste(text);
      });
    } else {
      return true;
    }
    event.preventDefault();
    return false;
  }

  fit() {
    if (this.host.clientWidth && this.host.clientHeight) this.fitAddon.fit();
  }

  focus() {
    this.fit();
    this.terminal.focus();
  }

  async start() {
    this.terminal.reset();
    this.fit();
    this.running = true;
    this.status.textContent = '';
    this.restart.hidden = true;
    try {
      await window.cmdn.createTerminal(this.id, this.workspace.path, this.terminal.cols, this.terminal.rows);
    } catch (error) {
      if (this.disposed) return;
      this.stop('起動できませんでした');
      this.terminal.writeln(error.message);
    }
  }

  stop(label) {
    this.running = false;
    this.status.textContent = label;
    this.restart.hidden = false;
  }

  dispose() {
    this.disposed = true;
    this.running = false;
    this.observer?.disconnect();
    this.terminal.dispose();
    if (this.observer) window.cmdn.closeTerminal(this.id);
  }
}
