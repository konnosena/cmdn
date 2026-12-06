const { execFile } = require('node:child_process');
const { readFile } = require('node:fs/promises');
const path = require('node:path');
const { promisify } = require('node:util');
const { parse } = require('jsonc-parser');
const schemes = require('./windows-terminal-schemes.json');

const exec = promisify(execFile);
const commandPrompt = '{0caa0dad-35be-5f56-a8ff-afceeeaa6101}';
const defaultHost = '{00000000-0000-0000-0000-000000000000}';
const windowsTerminal = '{e12cff52-a866-4c77-9a90-f570a7aa2c6b}';
const windowsTerminalPreview = '{86633f1f-6454-40ec-89ce-da4eba977ee2}';
const consolePalette = [
  'black', 'blue', 'green', 'cyan', 'red', 'magenta', 'yellow', 'white',
  'brightBlack', 'brightBlue', 'brightGreen', 'brightCyan', 'brightRed', 'brightMagenta', 'brightYellow', 'brightWhite',
];

const registryScript = String.raw`
  [Console]::OutputEncoding = [Text.Encoding]::UTF8
  $title = ($env:SystemRoot + '\System32\cmd.exe').Replace('\', '_')
  $keys = @('HKCU:\Console', 'HKCU:\Console\cmd.exe', 'HKCU:\Console\%SystemRoot%_System32_cmd.exe', ('HKCU:\Console\' + $title))
  $fields = @('ScreenColors', 'DefaultForeground', 'DefaultBackground', 'CursorColor', 'FaceName', 'FontSize')
  $fields += 0..15 | ForEach-Object { 'ColorTable{0:D2}' -f $_ }
  $values = @{}
  foreach ($key in $keys) {
    $entry = Get-ItemProperty -LiteralPath $key -ErrorAction SilentlyContinue
    foreach ($field in $fields) {
      if ($null -ne $entry.$field) { $values[$field] = $entry.$field }
    }
  }
  $startup = Get-ItemProperty -LiteralPath 'HKCU:\Console\%%Startup' -ErrorAction SilentlyContinue
  $values['host'] = $startup.DelegationTerminal
  ConvertTo-Json -InputObject $values -Compress
`;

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

async function readTerminalSettings(host) {
  const local = process.env.LOCALAPPDATA;
  if (!local) return undefined;
  const locations = host === windowsTerminalPreview
    ? ['Packages/Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe/LocalState/settings.json']
    : ['Packages/Microsoft.WindowsTerminal_8wekyb3d8bbwe/LocalState/settings.json', 'Microsoft/Windows Terminal/settings.json'];
  for (const location of locations) {
    try {
      const text = await readFile(path.join(local, location), 'utf8');
      const errors = [];
      const settings = parse(text.replace(/^\uFEFF/, ''), errors, { allowTrailingComma: true });
      if (!errors.length && settings && typeof settings === 'object') return settings;
    } catch {
      // Try the other installation location if this one has no readable settings.
    }
  }
  return undefined;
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

async function readTerminalAppearance(dark, build) {
  const powershell = path.join(process.env.SystemRoot, 'System32', 'WindowsPowerShell', 'v1.0', 'powershell.exe');
  const registry = await exec(powershell, ['-NoProfile', '-NonInteractive', '-Command', registryScript], {
    windowsHide: true, timeout: 3000,
  }).then(({ stdout }) => JSON.parse(stdout)).catch(() => ({}));
  const host = typeof registry.host === 'string' ? registry.host.toLowerCase() : defaultHost;
  if (host === windowsTerminal || host === windowsTerminalPreview || (host === defaultHost && build >= 22621)) {
    const settings = await readTerminalSettings(host);
    if (settings) return terminalAppearance(settings, dark);
  }
  return consoleAppearance(registry);
}

module.exports = { readTerminalAppearance };
