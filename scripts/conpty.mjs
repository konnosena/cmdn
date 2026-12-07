import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { copyFile, mkdir, readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';

const version = '1.25.261109001';
const digest = '3d77f535df848e44225c2a8912ac844fecb23f3057732b639f3034b587496f09';
const packageName = 'microsoft.windows.console.conpty';

export const conptyFiles = ['conpty.dll', 'OpenConsole.exe', 'ConPTY-LICENSE.txt'];

export async function stageConpty(directory) {
  const cache = path.resolve(`.cache/conpty/${version}`);
  const archive = path.join(cache, 'conpty.nupkg');
  const matches = bytes => createHash('sha256').update(bytes).digest('hex') === digest;
  const cached = await readFile(archive).catch(error => {
    if (error.code !== 'ENOENT') throw error;
    return Buffer.alloc(0);
  });
  if (!matches(cached)) {
    const url = `https://api.nuget.org/v3-flatcontainer/${packageName}/${version}/${packageName}.${version}.nupkg`;
    const response = await fetch(url, { signal: AbortSignal.timeout(30_000) });
    if (!response.ok) throw new Error(`Could not download Microsoft ConPTY (${response.status}).`);
    const bytes = Buffer.from(await response.arrayBuffer());
    if (!matches(bytes)) throw new Error('Microsoft ConPTY package checksum does not match.');
    await mkdir(cache, { recursive: true });
    await writeFile(archive, bytes);
  }

  const arch = process.arch;
  const tar = path.join(process.env.SystemRoot, 'System32', 'tar.exe');
  const entries = [`runtimes/win-${arch}/native/conpty.dll`, `build/native/runtimes/${arch}/OpenConsole.exe`];
  for (const entry of entries) {
    const bytes = execFileSync(tar, ['-xOf', archive, entry], { maxBuffer: 4 * 1024 * 1024 });
    await writeFile(path.join(directory, path.basename(entry)), bytes);
  }
  await copyFile('src/windows-terminal-license.txt', path.join(directory, 'ConPTY-LICENSE.txt'));
}
