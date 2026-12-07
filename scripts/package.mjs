import path from 'node:path';
import { createHash } from 'node:crypto';
import { copyFile, mkdir, readFile, writeFile } from 'node:fs/promises';
import { conptyFiles } from './conpty.mjs';

const target = { x64: 'x86_64-pc-windows-msvc', arm64: 'aarch64-pc-windows-msvc' }[process.arch];
if (process.platform !== 'win32' || !target) throw new Error('Build the release on 64-bit Windows.');

const source = `native/target/${target}/release`;
const files = ['cmdn.exe', ...conptyFiles];
const hash = createHash('sha256');
for (const file of files) hash.update(createHash('sha256').update(await readFile(path.join(source, file))).digest());
const digest = hash.digest('hex');
const release = path.resolve(`release/cmdn-win32-${process.arch}-${digest.slice(0, 16)}`);
const buildId = path.join(release, 'build-id');
const pointer = path.resolve(`release/current-${process.arch}`);

if (await readFile(buildId, 'utf8').catch(() => '') !== digest) {
  await mkdir(release, { recursive: true });
  for (const file of files) await copyFile(path.join(source, file), path.join(release, file));
  await writeFile(buildId, digest);
}
await writeFile(pointer, digest);
console.log(release);
