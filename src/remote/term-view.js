import { Terminal } from '@xterm/xterm';

const theme = {
  background: '#000000', foreground: '#f0f0f0', cursor: '#f0f0f0',
  selectionBackground: '#333333', black: '#1c1c1c', red: '#f07d86', green: '#81cb9e',
  yellow: '#e8bc7f', blue: '#82b6fa', magenta: '#c3a6ed', cyan: '#78cad9', white: '#dce5ee',
  brightBlack: '#899bae', brightRed: '#ff9da5', brightGreen: '#a0ddb4', brightYellow: '#ffd194',
  brightBlue: '#a3ccff', brightMagenta: '#dfbfff', brightCyan: '#9ee5ee', brightWhite: '#f4f8fd',
};

const lineHeight = 1.1;
const naturalFont = 13;
const minFont = 7;
const maxFont = 16;

const monoFonts = "ui-monospace, Menlo, 'SF Mono', 'Cascadia Mono', 'Roboto Mono', 'Noto Sans Mono'";
const textFamily = `${monoFonts}, monospace`;
// The bundled symbols (style.css) only fill the gaps of the monospace fonts.
const symbolFamily = `${monoFonts}, 'cmdn Symbols', monospace`;
// xterm caches each glyph's width, so the terminal switches to the symbols only once they have loaded;
// the new font string also makes it measure every glyph again.
const symbolsLoaded = document.fonts
  ? document.fonts.load(`${naturalFont}px 'cmdn Symbols'`, '\u23f5').then(faces => faces.length > 0, () => false)
  : Promise.resolve(false);

// Everything xterm can emit on its own (xterm 6.0.0 InputHandler/CoreBrowserTerminal/CoreMouseService).
// None of it may reach the PTY from the phone: the desktop terminal already answers these.
const reports = new RegExp([
  '\\x1b\\[\\??\\d+(?:;\\d+)*R', // CPR / DECXCPR
  '\\x1b\\[[?>=]?[\\d;]*c', // DA1 / DA2 / DA3
  '\\x1b\\[\\??\\d+;\\d+\\$y', // DECRQM
  '\\x1b\\[\\??\\d*n', // DSR status
  '\\x1b\\[\\d+(?:;\\d+)*t', // window reports
  '\\x1b\\[[IO]', // focus in / out
  '\\x1b\\][\\s\\S]*?(?:\\x07|\\x1b\\\\)', // OSC colour replies
  '\\x1bP[\\s\\S]*?\\x1b\\\\', // DCS (DECRQSS)
  '\\x1b\\[M[\\s\\S]{3}', // X10 / normal mouse
  '\\x1b\\[<\\d+;\\d+;\\d+[Mm]', // SGR mouse
].join('|'), 'g');

export function stripReports(data) {
  return data.replace(reports, '');
}

export class TerminalView {
  constructor({ onInput, onNaturalSize, extraHeight = () => 0 }) {
    this.onInput = onInput;
    this.onNaturalSize = onNaturalSize;
    this.extraHeight = extraHeight;
    this.cols = 80;
    this.rows = 24;
    this.replaying = false;
    this.expectRing = false;
    this.ringTimer = 0;
    this.lastUserEvent = -Infinity;
    this.natural = null;
    this.flingFrame = 0;
    this.flingV = 0;

    this.element = document.createElement('div');
    this.element.className = 'term-scroll';
    this.host = document.createElement('div');
    this.host.className = 'term-host';
    this.measure = document.createElement('span');
    this.measure.className = 'term-measure';
    this.measure.style.fontFamily = textFamily;
    this.measure.style.fontSize = `${naturalFont}px`;
    this.measure.textContent = 'W'.repeat(40);
    this.element.append(this.host, this.measure);

    this.terminal = new Terminal({
      cols: this.cols,
      rows: this.rows,
      fontFamily: textFamily,
      fontSize: naturalFont,
      lineHeight,
      theme,
      scrollback: 5000,
      cursorBlink: false,
      windowsPty: { backend: 'conpty' },
    });
    symbolsLoaded.then(loaded => {
      if (loaded) this.terminal.options.fontFamily = symbolFamily;
    });
    this.swallowQueries();
    this.terminal.onData(data => this.handleData(data));
  }

  // Keep xterm from building replies at all; stripReports is the second line of defence.
  swallowQueries() {
    const { parser } = this.terminal;
    const csi = [
      { final: 'n' }, { prefix: '?', final: 'n' },
      { final: 'c' }, { prefix: '>', final: 'c' }, { prefix: '=', final: 'c' },
      { intermediates: '$', final: 'p' }, { prefix: '?', intermediates: '$', final: 'p' },
      { final: 't' },
    ];
    for (const id of csi) parser.registerCsiHandler(id, () => true);
    parser.registerDcsHandler({ intermediates: '$', final: 'q' }, () => true);
    for (const code of [4, 10, 11, 12, 17, 19]) {
      parser.registerOscHandler(code, data => data.split(';').includes('?'));
    }
  }

  mount(parent) {
    parent.append(this.element);
    if (!this.terminal.element) {
      this.terminal.open(this.host);
      const textarea = this.terminal.textarea;
      const mark = () => { this.lastUserEvent = performance.now(); };
      for (const type of ['keydown', 'beforeinput', 'input', 'compositionend', 'paste']) {
        textarea.addEventListener(type, mark, true);
      }
      textarea.setAttribute('enterkeyhint', 'send');
      this.screen = this.terminal.element.querySelector('.xterm-screen');
      new ResizeObserver(() => this.layout()).observe(this.screen);
      new ResizeObserver(() => this.handleContainerResize()).observe(this.element);
      this.installTouchScroll();
    }
    this.handleContainerResize();
  }

  handleData(data) {
    // Only typing into xterm itself is user input; everything else here is the terminal talking back.
    if (this.replaying || performance.now() - this.lastUserEvent > 1000) return;
    const clean = stripReports(data);
    if (clean) this.onInput(clean);
  }

  // Called on {type:"attached"}: the next binary frame is the ring replay.
  reset(cols, rows) {
    clearTimeout(this.ringTimer);
    this.stopFling();
    this.terminal.reset();
    this.setSize(cols, rows);
    this.replaying = true;
    this.expectRing = true;
    // An empty ring may come without a frame.
    this.ringTimer = setTimeout(() => {
      this.expectRing = false;
      this.replaying = false;
    }, 2000);
  }

  // Forget everything on screen, e.g. when the app locks.
  clear() {
    clearTimeout(this.ringTimer);
    this.stopFling();
    this.expectRing = false;
    this.replaying = false;
    this.terminal.reset();
  }

  write(bytes) {
    if (this.expectRing) {
      this.expectRing = false;
      clearTimeout(this.ringTimer);
      this.replaying = true;
      this.terminal.write(bytes, () => {
        this.replaying = false;
        this.terminal.scrollToBottom();
      });
      return;
    }
    this.terminal.write(bytes);
  }

  writeNotice(text) {
    this.terminal.write(`\r\n\x1b[90m${text}\x1b[0m\r\n`);
  }

  setSize(cols, rows) {
    if (!(cols > 0 && rows > 0)) return;
    this.cols = cols;
    this.rows = rows;
    if (this.terminal.cols !== cols || this.terminal.rows !== rows) this.terminal.resize(cols, rows);
    this.fitFont();
  }

  get applicationCursor() {
    return this.terminal.modes.applicationCursorKeysMode;
  }

  get bracketedPaste() {
    return this.terminal.modes.bracketedPasteMode;
  }

  // With outer=true, ignore scrollbars: they come and go with the PTY size, which must not feed back.
  available(outer = false) {
    const style = getComputedStyle(this.element);
    const rect = this.element.getBoundingClientRect();
    return {
      width: (outer ? rect.width : this.element.clientWidth) - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight),
      height: (outer ? rect.height : this.element.clientHeight) - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom),
    };
  }

  // The width of one cell per pixel of font size, from a hidden run of the same font.
  cellRatio() {
    const rect = this.measure.getBoundingClientRect();
    return { width: rect.width / 40 / naturalFont, height: rect.height / naturalFont };
  }

  fitFont() {
    if (!this.terminal.element) return;
    const { width } = this.available();
    if (width <= 0) return;
    const ratio = this.cellRatio();
    if (!ratio.width) return;
    const size = Math.max(minFont, Math.min(maxFont, Math.floor((width / (this.cols * ratio.width)) * 4) / 4));
    if (this.terminal.options.fontSize !== size) this.terminal.options.fontSize = size;
    this.layout();
  }

  // Size the host to the rendered grid; shrink further if xterm's rounding overflowed the width.
  layout() {
    if (!this.screen) return;
    const screenWidth = this.screen.offsetWidth;
    const screenHeight = this.screen.offsetHeight;
    if (!screenWidth) return;
    this.host.style.width = `${screenWidth}px`;
    this.host.style.height = `${screenHeight}px`;
    const { width } = this.available();
    const size = this.terminal.options.fontSize;
    if (screenWidth > width + 0.5 && size > minFont) {
      this.terminal.options.fontSize = Math.max(minFont, Math.floor(size * (width / screenWidth) * 10) / 10);
    }
  }

  handleContainerResize() {
    this.fitFont();
    const { width } = this.available(true);
    const height = this.available(true).height + this.extraHeight();
    const ratio = this.cellRatio();
    if (width <= 0 || height <= 0 || !ratio.width) return;
    const cols = Math.max(20, Math.floor(width / (ratio.width * naturalFont)));
    const rows = Math.max(6, Math.floor((height - 2) / (ratio.height * naturalFont * lineHeight)));
    if (this.natural?.cols === cols && this.natural?.rows === rows) return;
    this.natural = { cols, rows };
    this.onNaturalSize(cols, rows);
  }

  // xterm 6 has no touch scrolling of its own; this adds drag and fling (momentum) scrolling.
  installTouchScroll() {
    const surface = this.terminal.element;
    let startX = 0;
    let startY = 0;
    let lastY = 0;
    let carry = 0;
    let vertical = null;
    let samples = []; // recent {t, y} of the drag, for the release velocity
    let caught = 0; // velocity (px/ms) of the fling this touch stopped
    let tapStop = false; // this touch started by stopping a fling
    const scrollBy = px => {
      const cell = this.screen.offsetHeight / this.terminal.rows || 14;
      carry += px;
      const lines = Math.trunc(carry / cell);
      if (lines) {
        carry -= lines * cell;
        this.terminal.scrollLines(lines);
      }
    };
    const fling = (v, from) => {
      let prev = from; // event.timeStamp and rAF timestamps share one clock
      const step = now => {
        const dt = Math.min(50, Math.max(0, now - prev));
        prev = now;
        const buffer = this.terminal.buffer.active;
        scrollBy(v * dt);
        v *= Math.exp(-dt / 500); // iOS deceleration 0.998/ms: -1/ln(0.998) is about 500 ms
        const atEdge = v < 0 ? buffer.viewportY === 0 : buffer.viewportY >= buffer.baseY;
        if (Math.abs(v) < 0.02 || atEdge || !this.element.isConnected) {
          this.stopFling();
          return;
        }
        this.flingV = v;
        this.flingFrame = requestAnimationFrame(step);
      };
      this.flingV = v;
      this.flingFrame = requestAnimationFrame(step);
    };
    surface.addEventListener('touchstart', event => {
      if (event.touches.length !== 1) {
        this.stopFling();
        caught = 0;
        tapStop = false;
        samples = [];
        return;
      }
      caught = this.flingV;
      tapStop = this.flingFrame !== 0;
      this.stopFling();
      startX = event.touches[0].clientX;
      startY = lastY = event.touches[0].clientY;
      carry = 0;
      vertical = null;
      samples = [];
    }, { passive: true });
    surface.addEventListener('touchmove', event => {
      if (event.touches.length !== 1) return;
      const { clientX, clientY } = event.touches[0];
      if (vertical === null) {
        if (Math.abs(clientY - startY) < 6 && Math.abs(clientX - startX) < 6) return;
        vertical = Math.abs(clientY - startY) > Math.abs(clientX - startX);
      }
      if (!vertical) return;
      event.preventDefault();
      samples.push({ t: event.timeStamp, y: clientY });
      while (samples[0].t < event.timeStamp - 100) samples.shift();
      scrollBy(lastY - clientY);
      lastY = clientY;
    }, { passive: false });
    const release = event => {
      if (event.touches.length) return;
      if (vertical) {
        const first = samples[0];
        const last = samples[samples.length - 1];
        // A finger held still before lifting does not fling.
        let v = last && first !== last && event.timeStamp - last.t <= 50 ? (first.y - last.y) / (last.t - first.t) : 0;
        if (Math.abs(v) < 0.1) v = 0;
        else if (v * caught > 0) v += caught; // repeated flicks in one direction speed up
        if (v) fling(v, event.timeStamp);
      } else if (tapStop) {
        // The tap only caught the fling; it must not focus the terminal and raise the keyboard.
        event.preventDefault();
      }
      vertical = null;
      tapStop = false;
      caught = 0;
      samples = [];
    };
    surface.addEventListener('touchend', release, { passive: false });
    surface.addEventListener('touchcancel', release, { passive: false });
  }

  stopFling() {
    cancelAnimationFrame(this.flingFrame);
    this.flingFrame = 0;
    this.flingV = 0;
  }

  focus() {
    this.terminal.focus();
  }

  blur() {
    this.terminal.blur();
  }
}
