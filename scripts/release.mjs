import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { mkdir, readFile, rm, writeFile } from 'node:fs/promises';

const arch = process.arch;
if (process.platform !== 'win32' || !['x64', 'arm64'].includes(arch)) {
  throw new Error('Build the Windows installer on 64-bit Windows.');
}

const { version } = JSON.parse(await readFile('package.json', 'utf8'));
if (!/^\d+\.\d+\.\d+$/.test(version)) throw new Error('Use a three-part Windows release version.');
const digest = (await readFile(`release/current-${arch}`, 'utf8')).trim();
if (!/^[a-f0-9]{64}$/.test(digest)) throw new Error('The release build is incomplete.');
const build = digest.slice(0, 16);
const payload = path.resolve(`release/cmdn-win32-${arch}-${build}`);
const output = path.resolve(`release/github/v${version}`);
const name = `cmdn-${version}-windows-${arch}`;
const setup = path.join(output, `${name}-setup.msi`);
const archive = path.join(output, `${name}-portable.zip`);
const intermediate = path.resolve(`release/.wix/${name}`);
const launcher = path.join(intermediate, 'cmdn.cmd');
const project = path.resolve('scripts/installer.wxs');
const wixObject = path.join(intermediate, 'installer.wixobj');
const wixDirectory = process.env.CMDN_WIX;

await mkdir(output, { recursive: true });
await mkdir(intermediate, { recursive: true });
await writeFile(launcher, '@echo off\r\nsetlocal DisableDelayedExpansion\r\nstart "" cmdn.exe %*\r\n');

function runWix(executable, args) {
  const command = wixDirectory ? path.resolve(wixDirectory, executable) : executable;
  execFileSync(command, ['-nologo', ...args], { stdio: 'inherit', windowsHide: true });
}

try {
  runWix('candle.exe', [
    '-arch', arch, '-dAppName=cmdn', `-dVersion=${version}`, `-dPackageFolder=msi-${arch}-${build}`,
    '-dUpgradeCode=7F2F88B3-A530-48BA-AB2E-E80DE147B106',
    `-dPackageComponentCode=DF2498A9-6612-447E-8C4F-${build.slice(0, 12)}`,
    '-dLauncherComponentCode=F2E939CA-C0E8-4A14-89E4-EA19ACC6A920', `-dPayload=${payload}`,
    `-dLauncher=${launcher}`, `-dIconPath=${path.resolve('src/cmdn.ico')}`, '-out', wixObject, project,
  ]);
  // ICE91 concerns per-machine installs. This package installs per user.
  runWix('light.exe', ['-spdb', '-sice:ICE91', '-out', setup, wixObject]);
} catch (error) {
  if (error.code === 'ENOENT') throw new Error('Install WiX Toolset 3.14 or set CMDN_WIX to its bin directory.', { cause: error });
  throw error;
}

await rm(archive, { force: true });
const tar = path.join(process.env.SystemRoot, 'System32', 'tar.exe');
execFileSync(tar, ['-a', '-cf', archive, '-C', payload,
  'cmdn.exe', 'conpty.dll', 'OpenConsole.exe', 'ConPTY-LICENSE.txt'], { stdio: 'inherit', windowsHide: true });

console.log(setup);
console.log(archive);
