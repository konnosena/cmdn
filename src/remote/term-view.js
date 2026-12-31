import { Terminal } from '@xterm/xterm';

const minFont = 7;
// The largest the text grows to fill the width when the PC's size has fewer columns, or the chosen size if larger.
const maxFont = 16;

// Touch scrolling.
const flingStop = 0.02; // px/ms: a fling this slow eases onto its line
const tailPx = 1.5; // px left for that ease, which then takes 2 * 1.5 / 0.02 = 150 ms from the fling's own speed
const settleMs = 150; // an ease onto the nearest line from rest

const monoFonts = "ui-monospace, Menlo, 'SF Mono', 'Cascadia Mono', 'Roboto Mono', 'Noto Sans Mono'";
const textFamily = `${monoFonts}, monospace`;
// The bundled symbols (style.css) only fill the gaps of the monospace fonts.
const symbolFamily = `${monoFonts}, 'cmdn Symbols', monospace`;
// xterm caches each glyph's width, so the terminal switches to the symbols only once they have loaded;
// the new font string also makes it measure every glyph again.
const symbolsLoaded = document.fonts
  ? document.fonts.load(`16px 'cmdn Symbols'`, '\u23f5').then(faces => faces.length > 0, () => false)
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

// The smallest natural size, as the PC allows a client (MIN_COLS, MIN_ROWS in native/src/terminal/shared.rs).
const minCols = 20;
const minRows = 5;

export class TerminalView {
  // display: { fontSize, lineHeight, theme, contrast } from display.js.
  // keyboardOpen: whether an on-screen keyboard may be taking the bottom of the screen.
  constructor({ onInput, onNaturalSize, extraHeight = () => 0, keyboardOpen = () => false, display }) {
    this.onInput = onInput;
    this.onNaturalSize = onNaturalSize;
    this.extraHeight = extraHeight;
    this.keyboardOpen = keyboardOpen;
    // The space the terminal has without the on-screen keyboard: { width, height }.
    this.full = null;
    this.underKeyboard = false;
    // The font size and line height the natural size is counted in.
    this.naturalFont = display.fontSize;
    this.lineHeight = display.lineHeight;
    this.cols = 80;
    this.rows = 24;
    this.replaying = false;
    this.expectRing = false;
    this.ringTimer = 0;
    this.lastUserEvent = -Infinity;
    this.natural = null;
    this.motionFrame = 0;
    this.flingV = 0;
    this.awaitRender = false;
    // Touch scrolling keeps a fractional position in px. xterm shows the nearest whole line and
    // .xterm-screen is shifted by the rest, so the text follows the finger pixel by pixel.
    this.scrollPos = 0;
    this.scrollLine = 0; // the line last asked of xterm
    this.drawnLine = 0; // the line xterm last drew
    this.cell = 0;
    this.shift = 0;
    this.screenSize = '';
    this.realigning = false; // xterm's scroll events are ours while realignViewport runs
    this.wheeling = false; // a trackpad is scrolling: the position is ours until it rests
    this.wheelGlide = false; // the glide is a mouse wheel's

    this.element = document.createElement('div');
    this.element.className = 'term-scroll';
    this.host = document.createElement('div');
    this.host.className = 'term-host';
    this.measure = document.createElement('span');
    this.measure.className = 'term-measure';
    this.measure.style.fontFamily = textFamily;
    this.measure.style.fontSize = `${this.naturalFont}px`;
    this.measure.textContent = 'W'.repeat(40);
    this.element.append(this.host, this.measure);

    this.terminal = new Terminal({
      cols: this.cols,
      rows: this.rows,
      fontFamily: textFamily,
      fontSize: this.naturalFont,
      lineHeight: this.lineHeight,
      theme: display.theme,
      minimumContrastRatio: display.contrast,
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
    // Mouse reports never reach the PTY (stripReports), so a program asking for them would only take away
    // selecting with the mouse and scrolling with the wheel. A request that also sets other modes goes through.
    const mouseModes = new Set([9, 1000, 1001, 1002, 1003, 1005, 1006, 1015, 1016]);
    const onlyMouse = params => params.length > 0 && params.every(param => mouseModes.has(Array.isArray(param) ? param[0] : param));
    parser.registerCsiHandler({ prefix: '?', final: 'h' }, onlyMouse);
    parser.registerCsiHandler({ prefix: '?', final: 'l' }, onlyMouse);
  }

  // A physical keyboard: Ctrl+C copies a selection (else it is ^C), Ctrl+Shift+C always copies, and Ctrl+V or
  // Ctrl+Shift+V pastes through the browser, which xterm wraps in bracketed paste when the program asked for it.
  installKeys() {
    this.terminal.attachCustomKeyEventHandler(event => {
      if (event.type !== 'keydown' || !event.ctrlKey || event.altKey || event.metaKey) return true;
      const key = event.key.toLowerCase();
      if (key === 'v') return false; // the browser's paste event, which xterm handles
      if (key !== 'c' || (!event.shiftKey && !this.terminal.hasSelection())) return true;
      // Ctrl+Shift+C would open Chrome's element picker. Copied, the selection goes, as in Windows Terminal.
      event.preventDefault();
      const text = this.terminal.getSelection();
      if (text) navigator.clipboard?.writeText(text).catch(() => {});
      this.terminal.clearSelection();
      return false;
    });
  }

  mount(parent) {
    // Moving the element would reset its scroll position.
    if (this.element.parentNode !== parent) parent.append(this.element);
    if (!this.terminal.element) {
      this.terminal.open(this.host);
      const textarea = this.terminal.textarea;
      const mark = () => { this.lastUserEvent = performance.now(); };
      for (const type of ['keydown', 'beforeinput', 'input', 'compositionend', 'paste']) {
        // Mark input before xterm's own capture handlers on the textarea.
        this.host.addEventListener(type, mark, true);
      }
      textarea.setAttribute('enterkeyhint', 'send');
      this.screen = this.terminal.element.querySelector('.xterm-screen');
      new ResizeObserver(() => this.layout()).observe(this.screen);
      new ResizeObserver(() => this.handleContainerResize()).observe(this.element);
      this.terminal.onWriteParsed(() => this.keepBottom());
      this.terminal.onScroll(() => this.keepBottom());
      this.installTouchScroll();
      this.installKeys();
    }
    this.snapScroll();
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
    this.terminal.reset();
    this.snapScroll();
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
    this.expectRing = false;
    this.replaying = false;
    this.terminal.reset();
    this.snapScroll();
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

  // The width of one cell per pixel of font size, from a hidden run of the same font at the natural size.
  cellRatio() {
    const rect = this.measure.getBoundingClientRect();
    return { width: rect.width / 40 / this.naturalFont, height: rect.height / this.naturalFont };
  }

  // A new text size or line spacing changes the natural size, which goes out as a rotation's would.
  setDisplay({ fontSize, lineHeight, theme, contrast }) {
    const { options } = this.terminal;
    options.theme = theme;
    options.minimumContrastRatio = contrast;
    if (fontSize === this.naturalFont && lineHeight === this.lineHeight) return;
    this.naturalFont = fontSize;
    this.lineHeight = lineHeight;
    this.measure.style.fontSize = `${fontSize}px`;
    options.lineHeight = lineHeight;
    // The rows move even when the grid keeps its size: the next layout measures the cell again.
    this.screenSize = '';
    this.handleContainerResize();
  }

  fitFont() {
    if (!this.terminal.element) return;
    const { width } = this.available();
    if (width <= 0) return;
    const ratio = this.cellRatio();
    if (!ratio.width) return;
    const largest = Math.max(maxFont, this.naturalFont);
    const size = Math.max(minFont, Math.min(largest, Math.floor((width / (this.cols * ratio.width)) * 4) / 4));
    if (this.terminal.options.fontSize !== size) this.terminal.options.fontSize = size;
    this.layout();
  }

  // Size the host to the rendered grid; shrink further if xterm's rounding overflowed the width.
  layout() {
    if (!this.screen) return;
    const screenWidth = this.screen.offsetWidth;
    const screenHeight = this.screen.offsetHeight;
    if (!screenWidth) return;
    // Another font or grid moves every line: measure the rows again, put xterm's own scroll position
    // back on the line it shows, and drop any sub-line shift.
    if (`${screenWidth}x${screenHeight}` !== this.screenSize) {
      this.screenSize = `${screenWidth}x${screenHeight}`;
      this.cell = 0;
      this.realignViewport();
      this.snapScroll();
    }
    this.host.style.width = `${screenWidth}px`;
    this.host.style.height = `${screenHeight}px`;
    this.keepBottom();
    const { width } = this.available();
    const size = this.terminal.options.fontSize;
    if (screenWidth > width + 0.5 && size > minFont) {
      this.terminal.options.fontSize = Math.max(minFont, Math.floor(size * (width / screenWidth) * 10) / 10);
    }
  }

  // After a resize or a new row height, xterm 6's viewport keeps its old pixel scroll position (its sync is
  // handed the line it last scrolled to, so it does not move) even when the lines it shows have moved, and
  // scrollLines counts from that position: the first scroll after would jump by the difference. Going past
  // the top clamps any old position to 0, and from there the way back down is exact. The move up also makes
  // xterm read its new scroll height; should a stale one still cut the way down short, finish it.
  realignViewport() {
    const buffer = this.terminal.buffer.active;
    const line = buffer.viewportY;
    this.realigning = true;
    this.terminal.scrollLines(-Number.MAX_SAFE_INTEGER);
    this.terminal.scrollLines(line);
    if (buffer.viewportY !== line) this.terminal.scrollLines(line - buffer.viewportY);
    this.realigning = false;
  }

  // The natural size counts the height without the on-screen keyboard: a program redraws on every resize, and
  // the keyboard comes and goes all the time. While it is up, the grid runs under it, with its last line in view.
  // Any other change, a new width above all, counts at once.
  handleContainerResize() {
    this.fitFont();
    const { width, height: measured } = this.available(true);
    const ratio = this.cellRatio();
    if (width <= 0 || measured <= 0 || !ratio.width) return;
    let height = measured;
    if (this.keyboardOpen() && this.full && Math.abs(this.full.width - width) < 1) {
      this.full.height = Math.max(this.full.height, measured);
      height = this.full.height;
    } else {
      this.full = { width, height: measured };
    }
    this.underKeyboard = height > measured;
    this.keepBottom();
    height += this.extraHeight();
    const cols = Math.max(minCols, Math.floor(width / (ratio.width * this.naturalFont)));
    const rows = Math.max(minRows, Math.floor((height - 2) / (ratio.height * this.naturalFont * this.lineHeight)));
    if (this.natural?.cols === cols && this.natural?.rows === rows) return;
    this.natural = { cols, rows };
    this.onNaturalSize(cols, rows);
  }

  // While the keyboard covers the bottom of the grid, the last row with something on it, or the cursor, stays in
  // view, where the prompt is.
  keepBottom() {
    if (!this.underKeyboard || !this.screen) return;
    const buffer = this.terminal.buffer.active;
    const rows = this.terminal.rows;
    const cursor = buffer.baseY + buffer.cursorY - buffer.viewportY;
    let last = rows - 1;
    while (last > 0 && last !== cursor && !buffer.getLine(buffer.viewportY + last)?.translateToString(true).trim()) last--;
    const rowHeight = this.screen.offsetHeight / rows;
    const scroll = this.element.scrollTop;
    const top = this.host.getBoundingClientRect().top - this.element.getBoundingClientRect().top + scroll;
    const bottom = top + (last + 1) * rowHeight + parseFloat(getComputedStyle(this.element).paddingBottom);
    const view = this.element.clientHeight;
    if (bottom > scroll + view || bottom < scroll + rowHeight) this.element.scrollTop = Math.max(0, bottom - view);
  }

  // xterm 6 has no touch scrolling of its own; this adds drag and fling (momentum) scrolling.
  installTouchScroll() {
    const surface = this.terminal.element;
    let startX = 0;
    let startY = 0;
    let lastY = 0;
    let touching = false;
    let vertical = null;
    let samples = []; // recent {t, y} of the drag, for the release velocity
    let caught = 0; // velocity (px/ms) of the fling this touch stopped
    let tapStop = false; // this touch started by stopping a fling or an ease
    // An ease-out step over distance px: from speed v (px/ms), so a fling's tail has no jolt, or from rest in settleMs.
    const ease = (distance, v = 0) => {
      const duration = v * distance > 0 ? Math.min(1000, (2 * distance) / v) : settleMs;
      let t = 0;
      let done = 0;
      return dt => {
        t = Math.min(duration, t + dt);
        const part = 1 - (1 - t / duration) ** 2;
        this.scrollTo(this.scrollPos + (part - done) * distance);
        done = part;
        if (t < duration) return true;
        const cell = this.cellHeight();
        this.scrollTo(Math.round(this.scrollPos / cell) * cell);
        return false;
      };
    };
    const settle = from => {
      const cell = this.cellHeight();
      const distance = Math.round(this.scrollPos / cell) * cell - this.scrollPos;
      if (distance) this.animate(from, ease(distance));
    };
    const fling = (v, from) => {
      const cell = this.cellHeight();
      // Aim the decay so that its tail ends on a line; this changes v by at most half a line per 500 ms.
      const sign = Math.sign(v);
      const land = Math.round((this.scrollPos + sign * ((Math.abs(v) - flingStop) * 500 + tailPx)) / cell) * cell;
      if (land >= 0 && land <= this.terminal.buffer.active.baseY * cell) {
        v = sign * ((Math.abs(land - this.scrollPos) - tailPx) / 500 + flingStop);
      }
      let tail = null;
      this.animate(from, dt => {
        if (tail) return tail(dt);
        const decay = Math.exp(-dt / 500);
        this.scrollTo(this.scrollPos + v * 500 * (1 - decay)); // the decay's exact distance over dt
        v *= decay; // iOS deceleration 0.998/ms: -1/ln(0.998) is about 500 ms
        const cell = this.cellHeight();
        const atEdge = v < 0 ? this.scrollPos <= 0 : this.scrollPos >= this.terminal.buffer.active.baseY * cell;
        if (atEdge) return false;
        if (Math.abs(v) < flingStop) {
          // Finish on the next line ahead, carrying on at the fling's own speed.
          const next = (v > 0 ? Math.ceil(this.scrollPos / cell) : Math.floor(this.scrollPos / cell)) * cell;
          tail = ease(next - this.scrollPos, v);
          v = 0;
        }
        this.flingV = v;
        return true;
      });
      this.flingV = v;
    };
    surface.addEventListener('touchstart', event => {
      touching = true;
      if (event.touches.length !== 1) {
        // A second finger stops a glide; a drag carries on once it lifts.
        this.stopMotion();
        if (!vertical) settle(event.timeStamp);
        caught = 0;
        tapStop = false;
        samples = [];
        return;
      }
      caught = this.flingV;
      tapStop = this.motionFrame !== 0;
      this.stopMotion();
      // A caught glide stays where it is, even between two lines.
      if (!tapStop) {
        this.cell = 0;
        this.snapScroll();
      }
      startX = event.touches[0].clientX;
      startY = lastY = event.touches[0].clientY;
      vertical = null;
      samples = [];
    }, { passive: true });
    surface.addEventListener('touchmove', event => {
      if (event.touches.length !== 1) return;
      const { clientX, clientY } = event.touches[0];
      if (vertical === null) {
        if (Math.abs(clientY - startY) < 6 && Math.abs(clientX - startX) < 6) return;
        vertical = Math.abs(clientY - startY) > Math.abs(clientX - startX);
        if (vertical) this.stopMotion();
      }
      if (!vertical) return;
      event.preventDefault();
      samples.push({ t: event.timeStamp, y: clientY });
      while (samples[0].t < event.timeStamp - 100) samples.shift();
      this.scrollTo(this.scrollPos + lastY - clientY);
      lastY = clientY;
    }, { passive: false });
    const release = (event, cancelled) => {
      if (event.touches.length) return;
      touching = false;
      let v = 0;
      if (vertical && !cancelled) {
        const first = samples[0];
        const last = samples[samples.length - 1];
        // A finger held still before lifting does not fling.
        v = last && first !== last && event.timeStamp - last.t <= 50 ? (first.y - last.y) / (last.t - first.t) : 0;
        if (Math.abs(v) < 0.1) v = 0;
        else if (v * caught > 0) v += caught; // repeated flicks in one direction speed up
      } else if (!vertical && tapStop && !cancelled) {
        // The tap only caught the fling; it must not focus the terminal and raise the keyboard.
        event.preventDefault();
      }
      // Whatever ends the touch, the screen comes to rest on a whole line.
      if (v) fling(v, event.timeStamp);
      else if (!this.motionFrame) settle(event.timeStamp);
      vertical = null;
      tapStop = false;
      caught = 0;
      samples = [];
    };
    surface.addEventListener('touchend', event => release(event, false), { passive: false });
    surface.addEventListener('touchcancel', event => release(event, true), { passive: false });

    // The same scrolling for a mouse and a trackpad, in place of xterm's own: a wheel's notch glides by whole
    // lines, a trackpad follows the fingers pixel by pixel and comes to rest on a line once they stop.
    let wheelTarget = 0;
    let wheelRest = 0;
    this.host.addEventListener('wheel', event => {
      if (event.ctrlKey) return; // the browser's zoom
      event.stopPropagation();
      // Sideways goes to the page, for a grid wider than the screen.
      if (Math.abs(event.deltaX) > Math.abs(event.deltaY)) return;
      event.preventDefault();
      const cell = this.cellHeight();
      const delta = event.deltaY * (event.deltaMode === 1 ? cell : event.deltaMode === 2 ? this.element.clientHeight : 1);
      if (!delta) return;
      const end = this.terminal.buffer.active.baseY * cell;
      const notch = event.deltaMode !== 0 || (Math.abs(event.deltaY) >= 50 && Number.isInteger(event.deltaY));
      if (notch) {
        clearTimeout(wheelRest);
        this.wheeling = false;
        const from = this.wheelGlide ? wheelTarget : this.scrollPos;
        wheelTarget = Math.min(end, Math.max(0, Math.round((from + delta) / cell) * cell));
        if (wheelTarget === this.scrollPos) return;
        this.animate(event.timeStamp, ease(wheelTarget - this.scrollPos));
        this.wheelGlide = true;
        return;
      }
      this.stopMotion();
      this.wheeling = true;
      this.scrollTo(this.scrollPos + delta);
      clearTimeout(wheelRest);
      wheelRest = setTimeout(() => {
        this.wheeling = false;
        if (!this.motionFrame) settle(performance.now());
      }, 120);
    }, { capture: true, passive: false });

    // xterm draws a scroll in its next animation frame; the shift is measured against what it drew.
    this.terminal.onRender(() => {
      const y = this.terminal.buffer.active.viewportY;
      this.drawnLine = y;
      if (!touching && !this.wheeling && !this.motionFrame) {
        // At rest the screen sits on xterm's own line.
        this.scrollLine = y;
        this.scrollPos = y * this.cell;
      }
      this.applyShift();
      if (this.motionFrame && this.awaitRender) {
        // xterm drew after our step: queue its next frame now, behind our next one (see animate).
        this.awaitRender = false;
        this.terminal.refresh(0, 0);
      }
    });
    this.terminal.onScroll(y => {
      if (y === this.scrollLine || this.realigning) return;
      if ((touching || this.wheeling || this.motionFrame) && y < this.terminal.buffer.active.baseY) {
        // A full scrollback dropped its oldest lines and xterm moved up to keep the same text: follow it.
        const lines = y - this.scrollLine;
        this.scrollLine = y;
        this.drawnLine += lines;
        this.scrollPos += lines * this.cell;
        return;
      }
      // Output at the bottom, typing, scrollToBottom: someone else scrolled.
      this.snapScroll();
    });
    this.terminal.buffer.onBufferChange(() => this.snapScroll());
    // Animation frames stop in the background; a glide must not resume later with its old speed.
    document.addEventListener('visibilitychange', () => {
      if (document.hidden) this.snapScroll();
    });
  }

  // The height of one row as laid out, so a whole-line scroll and the shift cancel exactly.
  cellHeight() {
    if (!this.cell) {
      const row = this.screen.querySelector('.xterm-rows > div');
      this.cell = row?.getBoundingClientRect().height || this.screen.offsetHeight / this.terminal.rows;
    }
    return this.cell || 14;
  }

  // xterm scrolls to the nearest whole line (its viewport rounds to rows); the shift shows the rest.
  scrollTo(px) {
    const buffer = this.terminal.buffer.active;
    const cell = this.cellHeight();
    this.scrollPos = Math.min(buffer.baseY * cell, Math.max(0, px));
    // Set before scrollLines: its onScroll comes back synchronously and must be recognised as ours.
    this.scrollLine = Math.round(this.scrollPos / cell);
    const lines = this.scrollLine - buffer.viewportY;
    if (lines) this.terminal.scrollLines(lines);
    this.applyShift();
  }

  applyShift() {
    const cell = this.cell;
    // At most a line, so a frame xterm has not drawn yet cannot open a gap.
    const offset = cell ? Math.max(-cell, Math.min(cell, this.scrollPos - this.drawnLine * cell)) : 0;
    this.setShift(Math.abs(offset) < 0.01 ? 0 : offset);
  }

  setShift(px) {
    if (px === this.shift || !this.screen) return;
    this.shift = px;
    this.screen.style.transform = px ? `translateY(${-px}px)` : '';
  }

  // Drops any glide and sub-line shift at once, for scrolls, resets and layouts this code did not make.
  snapScroll() {
    this.stopMotion();
    if (!this.screen) return;
    const y = this.terminal.buffer.active.viewportY;
    // Taken as drawn: xterm draws it before the next paint, or, while it holds output back, shows its old rows unshifted.
    this.scrollLine = this.drawnLine = y;
    this.scrollPos = y * this.cellHeight();
    this.setShift(0);
  }

  // Runs step(dt) once a frame until it returns false.
  // xterm draws in an animation frame of its own, and one asked for inside a frame callback only runs a frame
  // later. So ours is asked for first, and xterm's is kept queued behind it with a one-row refresh: a line a step
  // scrolls to is then drawn in the same frame as the step's shift.
  animate(from, step) {
    this.stopMotion();
    let prev = from; // event.timeStamp and rAF timestamps share one clock
    const frame = now => {
      const dt = Math.min(50, Math.max(0, now - prev));
      prev = now;
      if (!this.element.isConnected) {
        this.snapScroll();
        return;
      }
      this.motionFrame = requestAnimationFrame(frame);
      if (!step(dt)) {
        this.stopMotion();
        return;
      }
      this.awaitRender = true;
      this.terminal.refresh(0, 0);
    };
    this.motionFrame = requestAnimationFrame(frame);
    this.terminal.refresh(0, 0);
  }

  stopMotion() {
    cancelAnimationFrame(this.motionFrame);
    this.motionFrame = 0;
    this.flingV = 0;
    this.wheelGlide = false;
    this.awaitRender = false;
  }

  focus() {
    this.terminal.focus();
  }

  blur() {
    this.terminal.blur();
  }
}
