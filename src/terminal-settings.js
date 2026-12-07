import { parse } from 'jsonc-parser';
import schemes from './windows-terminal-schemes.json';

const commandPrompt = '{0caa0dad-35be-5f56-a8ff-afceeeaa6101}';
const consolePalette = [
  'black', 'blue', 'green', 'cyan', 'red', 'magenta', 'yellow', 'white',
  'brightBlack', 'brightBlue', 'brightGreen', 'brightCyan', 'brightRed', 'brightMagenta', 'brightYellow', 'brightWhite',
];

export const terminalSchemes = Object.keys(schemes);

export function readAppearancePreferences(value) {
  const fontFace = typeof value?.fontFace === 'string' ? value.fontFace.trim().slice(0, 128) : '';
  const fontSize = value?.fontSize;
  return {
    fontFace: fontFace || undefined,
    fontSize: Number.isInteger(fontSize) && fontSize >= 8 && fontSize <= 48 ? fontSize : undefined,
    scheme: Object.hasOwn(schemes, value?.scheme) ? value.scheme : undefined,
    cursorStyle: ['bar', 'underline'].includes(value?.cursorStyle) ? value.cursorStyle : 'block',
  };
}

export function resolveTerminalAppearance(windows, preferences) {
  return {
    theme: preferences.scheme ? xtermTheme(schemes[preferences.scheme]) : windows.theme,
    fontFace: preferences.fontFace ?? windows.fontFace,
    fontSize: preferences.fontSize ?? windows.fontSize,
    cursorStyle: preferences.cursorStyle,
  };
}

function hexColor(value) {
  return typeof value === 'string' && /^#(?:[0-9a-f]{3}|[0-9a-f]{6})$/i.test(value) ? value : undefined;
}

function colorRef(value) {
  if (!Number.isInteger(value) || value < 0 || value > 0xffffff) return undefined;
  const bytes = [value & 255, (value >> 8) & 255, (value >> 16) & 255];
  return `#${bytes.map(byte => byte.toString(16).padStart(2, '0')).join('')}`;
}

function xtermTheme(scheme, overrides = {}) {
  const keys = { magenta: 'purple', brightMagenta: 'brightPurple', cursor: 'cursorColor' };
  const theme = {};
  for (const index of [...consolePalette, 'foreground', 'background', 'cursor', 'selectionBackground']) {
    const name = keys[index] || index;
    const color = hexColor(overrides[name]) || hexColor(scheme[name]);
    if (color) theme[index] = color;
  }
  return theme;
}

function consoleAppearance(registry) {
  const theme = xtermTheme(schemes.Campbell);
  for (const [index, color] of consolePalette.entries()) {
    const override = colorRef(registry[`ColorTable${String(index).padStart(2, '0')}`]);
    if (override) theme[color] = override;
  }
  const attributes = registry.ScreenColors ?? 7;
  theme.foreground = colorRef(registry.DefaultForeground) || theme[consolePalette[attributes & 15]];
  theme.background = colorRef(registry.DefaultBackground) || theme[consolePalette[(attributes >> 4) & 15]];
  theme.cursor = colorRef(registry.CursorColor) || theme.foreground;
  const fontFace = registry.FaceName === '__DefaultTTFont__' ? undefined : registry.FaceName;
  return { theme, fontFace, fontSize: (registry.FontSize >>> 16) || undefined };
}

function terminalAppearance(settings, dark) {
  const profiles = settings.profiles || {};
  const list = Array.isArray(profiles) ? profiles : Array.isArray(profiles.list) ? profiles.list : [];
  const defaults = profiles.defaults || {};
  const profile = list.find(item => typeof item?.guid === 'string' && item.guid.toLowerCase() === commandPrompt)
    || list.find(item => typeof item?.commandline === 'string'
      && /^"?(?:[^"\r\n]*[\\/])?cmd(?:\.exe)?"?(?:\s|$)/i.test(item.commandline.trim()))
    || {};
  const themes = Array.isArray(settings.themes) ? settings.themes : [];
  const settingsMode = themes.find(theme => theme?.name === settings.theme)?.window?.applicationTheme || settings.theme;
  const mode = settingsMode === 'light' || settingsMode === 'dark' ? settingsMode : dark ? 'dark' : 'light';
  const colorScheme = profile.colorScheme ?? defaults.colorScheme;
  const name = typeof colorScheme === 'string' ? colorScheme : colorScheme?.[mode];
  const userSchemes = Array.isArray(settings.schemes) ? settings.schemes : [];
  const preset = Object.hasOwn(schemes, name) ? schemes[name] : schemes.Campbell;
  const scheme = userSchemes.find(item => item?.name === name) || preset;
  const theme = xtermTheme(scheme, { ...defaults, ...profile });
  const fontFace = profile.font?.face ?? profile.fontFace ?? defaults.font?.face ?? defaults.fontFace ?? 'Cascadia Mono';
  const points = profile.font?.size ?? profile.fontSize ?? defaults.font?.size ?? defaults.fontSize ?? 12;
  const fontSize = Number.isFinite(points) && points > 0 ? points * 4 / 3 : undefined;
  return { theme, fontFace, fontSize };
}

export function readTerminalAppearance({ registry, settings, dark }) {
  for (const text of settings) {
    const errors = [];
    const config = parse(text.replace(/^\uFEFF/, ''), errors, { allowTrailingComma: true });
    if (!errors.length && config && typeof config === 'object') return terminalAppearance(config, dark);
  }
  return consoleAppearance(registry);
}
