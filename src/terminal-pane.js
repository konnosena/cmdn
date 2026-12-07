import { Terminal } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';

const compositionSegments = new Intl.Segmenter(undefined, { granularity: 'grapheme' });

const defaultTheme = {
  background: '#000000', foreground: '#f0f0f0', cursor: '#f0f0f0',
  selectionBackground: '#333333', black: '#1c1c1c', red: '#f07d86', green: '#81cb9e',
  yellow: '#e8bc7f', blue: '#82b6fa', magenta: '#c3a6ed', cyan: '#78cad9', white: '#dce5ee',
  brightBlack: '#899bae', brightRed: '#ff9da5', brightGreen: '#a0ddb4', brightYellow: '#ffd194',
  brightBlue: '#a3ccff', brightMagenta: '#dfbfff', brightCyan: '#9ee5ee', brightWhite: '#f4f8fd',
};

export class TerminalPane {
  constructor(workspace, number, onFocus, onUpdate, appearance = {}) {
    this.workspace = workspace;
    this.number = number;
    this.id = crypto.randomUUID();
    this.onUpdate = onUpdate;
    this.running = false;
    this.disposed = false;
    this.element = document.createElement('section');
    this.element.className = 'terminal-pane';
    this.element.setAttribute('aria-label', `cmd ${number}`);

    this.exitActions = document.createElement('div');
    this.exitActions.className = 'pane-exit';
    this.exitActions.hidden = true;
    this.status = document.createElement('span');
    this.status.className = 'pane-status';
    this.status.setAttribute('role', 'status');
    const restart = document.createElement('button');
    restart.className = 'toolbar-button';
    restart.type = 'button';
    restart.textContent = 'cmdを再起動';
    restart.addEventListener('click', () => {
      void this.start();
      this.focus();
    });
    this.exitActions.append(this.status, restart);

    this.surface = document.createElement('div');
    this.surface.className = 'pane-surface';
    this.host = document.createElement('div');
    this.host.className = 'terminal-host';
    this.surface.append(this.host);
    this.element.append(this.surface, this.exitActions);
    this.element.addEventListener('focusin', onFocus);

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
    this.terminal.textarea?.setAttribute('aria-label', `cmd ${this.number}の入力`);
    this.terminal.textarea?.addEventListener('compositionupdate', event => {
      this.alignComposition(event.data);
    });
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
    this.exitActions.hidden = true;
    this.fit();
    this.running = true;
    this.status.textContent = '';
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
    this.exitActions.hidden = false;
  }

  dispose() {
    this.disposed = true;
    this.running = false;
    this.observer?.disconnect();
    this.terminal.dispose();
    if (this.observer) window.cmdn.closeTerminal(this.id);
  }
}
