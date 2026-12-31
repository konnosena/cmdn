// How this phone shows things: text size, line spacing, colour theme and whose width the program draws for.
// Kept per phone.
const storageKey = 'cmdn-remote-display';

// The terminal's natural font size. A larger one gives fewer columns when the phone sets the PTY size.
export const textSizes = [
  { id: 'small', label: '小', font: 12 },
  { id: 'medium', label: '中', font: 14 },
  { id: 'large', label: '大', font: 16 },
  { id: 'huge', label: '特大', font: 18 },
];

// cmdの幅: 'phone' takes the pane's width while it is open here, so programs draw for this screen;
// 'pc' never does, and the PC's width is fitted to the screen. The wide layout calls the first 画面に合わせる.
export const widths = [
  { id: 'phone', label: 'スマホに合わせる', wideLabel: '画面に合わせる' },
  { id: 'pc', label: 'PCのまま' },
];

export const spacings = [
  { id: 'normal', label: '標準', lineHeight: 1.15 },
  { id: 'relaxed', label: 'ゆったり', lineHeight: 1.35 },
];

// Each background matches --background of the same data-theme in style.css, so the grid has no seam.
// contrast: xterm lightens or darkens text below this ratio to its background. Programs pick their colours
// for the PC's terminal (Claude Code often in truecolor), which can be faint here, above all on ライト.
export const themes = [
  {
    id: 'dark',
    label: 'ダーク',
    contrast: 4.5,
    terminal: {
      background: '#000000', foreground: '#f0f0f0', cursor: '#f0f0f0', cursorAccent: '#000000',
      selectionBackground: '#333333',
      black: '#1c1c1c', red: '#f07d86', green: '#81cb9e', yellow: '#e8bc7f',
      blue: '#82b6fa', magenta: '#c3a6ed', cyan: '#78cad9', white: '#dce5ee',
      brightBlack: '#899bae', brightRed: '#ff9da5', brightGreen: '#a0ddb4', brightYellow: '#ffd194',
      brightBlue: '#a3ccff', brightMagenta: '#dfbfff', brightCyan: '#9ee5ee', brightWhite: '#f4f8fd',
    },
  },
  {
    id: 'soft',
    label: 'やわらかダーク',
    contrast: 4.5,
    terminal: {
      background: '#24211e', foreground: '#e4dccf', cursor: '#e2bb78', cursorAccent: '#24211e',
      selectionBackground: '#4a443d',
      black: '#3a3531', red: '#e98a7f', green: '#a8c68a', yellow: '#e2bb78',
      blue: '#8fb0d6', magenta: '#cda0c6', cyan: '#8cc2b5', white: '#d4ccbf',
      brightBlack: '#9a9084', brightRed: '#f3a59b', brightGreen: '#bed8a2', brightYellow: '#efcf96',
      brightBlue: '#aac6e6', brightMagenta: '#ddb8d7', brightCyan: '#a7d6ca', brightWhite: '#f3ede3',
    },
  },
  {
    id: 'light',
    label: 'ライト',
    contrast: 7,
    terminal: {
      background: '#f6f2e9', foreground: '#2a2723', cursor: '#2a2723', cursorAccent: '#f6f2e9',
      selectionBackground: '#d9cfba',
      black: '#2a2723', red: '#a8322a', green: '#336d22', yellow: '#7a5500',
      blue: '#2955a3', magenta: '#7f3797', cyan: '#166873', white: '#d9d2c4',
      brightBlack: '#6e675d', brightRed: '#c2392e', brightGreen: '#387d26', brightYellow: '#8c6408',
      brightBlue: '#3268c0', brightMagenta: '#9a45b3', brightCyan: '#1b7682', brightWhite: '#ebe5d9',
    },
  },
  {
    id: 'contrast',
    label: 'ハイコントラスト',
    contrast: 7,
    terminal: {
      background: '#000000', foreground: '#ffffff', cursor: '#ffff55', cursorAccent: '#000000',
      selectionBackground: '#1aebff', selectionForeground: '#000000',
      black: '#3c3c3c', red: '#ff7b7b', green: '#5ff25f', yellow: '#ffff55',
      blue: '#75adff', magenta: '#ff80ff', cyan: '#55ffff', white: '#e8e8e8',
      brightBlack: '#b4b4b4', brightRed: '#ffa3a3', brightGreen: '#a0ffa0', brightYellow: '#ffffa8',
      brightBlue: '#a8ccff', brightMagenta: '#ffb0ff', brightCyan: '#a8ffff', brightWhite: '#ffffff',
    },
  },
];

const defaults = { size: 'medium', spacing: 'normal', theme: 'dark', width: 'phone' };
const choices = { size: textSizes, spacing: spacings, theme: themes, width: widths };

const pick = (key, id) => choices[key].find(choice => choice.id === id) || choices[key].find(choice => choice.id === defaults[key]);

export function loadDisplay() {
  let saved = {};
  try { saved = JSON.parse(localStorage.getItem(storageKey)) || {}; } catch {}
  return Object.fromEntries(Object.keys(defaults).map(key => [key, pick(key, saved[key]).id]));
}

export function saveDisplay(display) {
  try { localStorage.setItem(storageKey, JSON.stringify(display)); } catch { /* storage full or blocked: the choice lasts until reload */ }
}

// What the terminal needs: { fontSize, lineHeight, theme, contrast }.
export function terminalDisplay(display) {
  const theme = pick('theme', display.theme);
  return {
    fontSize: pick('size', display.size).font,
    lineHeight: pick('spacing', display.spacing).lineHeight,
    theme: theme.terminal,
    contrast: theme.contrast,
  };
}

// The page around the terminal: style.css's variables for data-theme, and the browser's own bars.
export function applyPageTheme(display) {
  const theme = pick('theme', display.theme);
  document.documentElement.dataset.theme = theme.id;
  document.querySelector('meta[name="theme-color"]')?.setAttribute('content', theme.terminal.background);
}
