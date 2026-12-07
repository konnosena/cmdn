import path from 'node:path';
import { access, cp, mkdir, mkdtemp, readFile, rename, rm, writeFile } from 'node:fs/promises';
import { spawnSync } from 'node:child_process';

const key = 'Software\\Microsoft\\Windows\\CurrentVersion\\App Paths\\cmdn.exe';
const system = path.join(process.env.SystemRoot, 'System32');
const installRoot = path.resolve(process.env.LOCALAPPDATA, 'Programs', 'cmdn');
const launcherDirectory = path.join(installRoot, 'bin');
const powershell = path.join(system, 'WindowsPowerShell', 'v1.0', 'powershell.exe');

function registeredPath() {
  const result = spawnSync(powershell, [
    '-NoProfile', '-NonInteractive', '-Command',
    `$entry = Get-Item -LiteralPath 'Registry::HKEY_CURRENT_USER\\${key}' -ErrorAction SilentlyContinue; `
      + `if ($entry) { [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes([string]$entry.GetValue(''))) }; exit 0`,
  ], { encoding: 'utf8', windowsHide: true });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(result.stderr.trim());
  return Buffer.from(result.stdout.trim(), 'base64').toString('utf8');
}

function changeRegistration(...args) {
  const reg = path.join(system, 'reg.exe');
  const result = spawnSync(reg, [args[0], `HKCU\\${key}`, ...args.slice(1)], { stdio: 'inherit', windowsHide: true });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error('Could not update the cmdn registration.');
}

function updateUserPath(remove) {
  const script = String.raw`
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'
    $directory = $env:CMDN_LAUNCHER_DIRECTORY
    $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
    try {
      $raw = [string]$key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
      $entries = $raw.Split(';')
      $remaining = @($entries | Where-Object { $_.Trim().Trim('"').TrimEnd('\') -ine $directory })
      if ($env:CMDN_REMOVE_LAUNCHER -eq '1') {
        $updated = [string]::Join(';', $remaining)
      } elseif ($remaining.Count -ne $entries.Count) {
        exit 0
      } else {
        $updated = if ($raw) { "$raw;$directory" } else { $directory }
      }
      if ($updated -ceq $raw) { exit 0 }
      $kind = if ($key.GetValue('Path', $null) -ne $null) { $key.GetValueKind('Path') } else { 'ExpandString' }
      $key.SetValue('Path', $updated, $kind)
    } finally {
      $key.Dispose()
    }
    Add-Type -Namespace Cmdn -Name EnvironmentNotification -MemberDefinition @'
    [System.Runtime.InteropServices.DllImport("user32.dll", CharSet = System.Runtime.InteropServices.CharSet.Unicode)]
    public static extern System.IntPtr SendMessageTimeout(
        System.IntPtr window, uint message, System.UIntPtr param, string section,
        uint flags, uint timeout, out System.UIntPtr result);
'@
    $result = [UIntPtr]::Zero
    [void][Cmdn.EnvironmentNotification]::SendMessageTimeout([IntPtr]0xffff, 0x1a, [UIntPtr]::Zero, 'Environment', 2, 1000, [ref]$result)
  `;
  const result = spawnSync(powershell, ['-NoProfile', '-NonInteractive', '-EncodedCommand', Buffer.from(script, 'utf16le').toString('base64')], {
    env: { ...process.env, CMDN_LAUNCHER_DIRECTORY: launcherDirectory, CMDN_REMOVE_LAUNCHER: remove ? '1' : '0' },
    stdio: 'inherit',
    windowsHide: true,
  });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error('Could not update the user PATH for cmdn.');
}

async function installLauncher(executable) {
  const version = path.basename(path.dirname(executable));
  const script = `@echo off\r\nsetlocal DisableDelayedExpansion\r\nstart "" "%~dp0..\\${version}\\cmdn.exe" %*\r\n`;
  await mkdir(launcherDirectory, { recursive: true });
  const staged = path.join(launcherDirectory, `cmdn.${process.pid}.tmp`);
  await writeFile(staged, script);
  await rename(staged, path.join(launcherDirectory, 'cmdn.cmd'));
}

async function installPackage(previous) {
  const buildId = await readFile(path.resolve(`release/current-${process.arch}`), 'utf8');
  if (!/^[a-f0-9]{64}$/.test(buildId)) throw new Error('The release build is incomplete.');
  const release = path.resolve(`release/cmdn-win32-${process.arch}-${buildId.slice(0, 16)}`);
  await access(path.join(release, 'cmdn.exe'));
  if (await readFile(path.join(release, 'build-id'), 'utf8') !== buildId) {
    throw new Error('The release build is incomplete.');
  }
  if (previous) {
    const installedBuild = await readFile(path.join(path.dirname(previous), 'build-id'), 'utf8').catch(() => '');
    if (installedBuild === buildId && await access(previous).then(() => true, () => false)) return previous;
  }

  await mkdir(installRoot, { recursive: true });
  const directory = await mkdtemp(path.join(installRoot, `${process.arch}-`));
  try {
    await cp(release, directory, { recursive: true });
  } catch (error) {
    if (path.dirname(directory) === installRoot) await rm(directory, { recursive: true, force: true });
    throw error;
  }
  return path.join(directory, 'cmdn.exe');
}

const previous = registeredPath();
if (previous && path.dirname(path.dirname(path.resolve(previous))).toLowerCase() !== installRoot.toLowerCase()) {
  throw new Error(`cmdn.exe is already registered at ${previous}`);
}

if (process.argv.includes('--remove')) {
  if (previous) changeRegistration('delete', '/ve', '/f');
  updateUserPath(true);
  await rm(path.join(launcherDirectory, 'cmdn.cmd'), { force: true });
} else {
  const executable = await installPackage(previous);
  await installLauncher(executable);
  changeRegistration('add', '/ve', '/t', 'REG_SZ', '/d', executable, '/f');
  updateUserPath(false);
  console.log(executable);
}
