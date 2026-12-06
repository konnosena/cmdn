import path from 'node:path';
import { access, cp, mkdir, mkdtemp, readFile, rm } from 'node:fs/promises';
import { spawnSync } from 'node:child_process';

const key = 'Software\\Microsoft\\Windows\\CurrentVersion\\App Paths\\cmdn.exe';
const system = path.join(process.env.SystemRoot, 'System32');
const installRoot = path.resolve(process.env.LOCALAPPDATA, 'Programs', 'cmdn');

function registeredPath() {
  const result = spawnSync(path.join(system, 'WindowsPowerShell', 'v1.0', 'powershell.exe'), [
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
} else {
  const executable = await installPackage(previous);
  changeRegistration('add', '/ve', '/t', 'REG_SZ', '/d', executable, '/f');
  console.log(executable);
}
