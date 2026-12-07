import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { access, mkdir, readFile, rm } from 'node:fs/promises';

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
const setup = path.join(output, `${name}-setup.exe`);
const archive = path.join(output, `${name}-portable.zip`);
const cachedCompiler = path.join(process.env.LOCALAPPDATA, 'tauri', 'NSIS', 'makensis.exe');
const compiler = process.env.CMDN_MAKENSIS
  || await access(cachedCompiler).then(() => cachedCompiler, () => 'makensis.exe');

await mkdir(output, { recursive: true });
try {
  execFileSync(compiler, [
    '/V2', '/INPUTCHARSET', 'UTF8', `/DVERSION=${version}`, `/DARCH=${arch}`, `/DBUILD=${build}`,
    `/DPAYLOAD=${payload}`, `/DOUTPUT=${setup}`, path.resolve('scripts/installer.nsi'),
  ], { stdio: 'inherit', windowsHide: true });
} catch (error) {
  if (error.code === 'ENOENT') throw new Error('Install the NSIS compiler or set CMDN_MAKENSIS.', { cause: error });
  throw error;
}

await rm(archive, { force: true });
const tar = path.join(process.env.SystemRoot, 'System32', 'tar.exe');
execFileSync(tar, ['-a', '-cf', archive, '-C', payload,
  'cmdn.exe', 'conpty.dll', 'OpenConsole.exe', 'ConPTY-LICENSE.txt'], { stdio: 'inherit', windowsHide: true });

console.log(setup);
console.log(archive);
