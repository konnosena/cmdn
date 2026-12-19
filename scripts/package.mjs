import path from 'node:path';
import { createHash } from 'node:crypto';
import { copyFile, mkdir, readFile, writeFile } from 'node:fs/promises';
import { conptyFiles } from './conpty.mjs';

const target = { x64: 'x86_64-pc-windows-msvc', arm64: 'aarch64-pc-windows-msvc' }[process.arch];
if (process.platform !== 'win32' || !target) throw new Error('Build the release on 64-bit Windows.');

const source = `native/target/${target}/release`;
const files = ['cmdn.exe', ...conptyFiles];
const sha256 = data => createHash('sha256').update(data).digest();
const hash = createHash('sha256');
for (const file of files) hash.update(sha256(await readFile(path.join(source, file))));
// The phone web app, as remote/ beside cmdn.exe: a running cmdn serves a newer one from there (native/src/remote/web.rs).
const web = 'dist/remote';
const manifest = JSON.parse(await readFile(`${web}/web.json`, 'utf8'));
const webFiles = ['web.json', ...Object.keys(manifest.files)].sort();
for (const file of webFiles) {
  const digest = sha256(await readFile(`${web}/${file}`));
  if (file !== 'web.json' && digest.toString('hex') !== manifest.files[file]) throw new Error(`${web}/${file} does not match web.json.`);
  hash.update(`remote/${file}\n`).update(digest);
}
const digest = hash.digest('hex');
const release = path.resolve(`release/cmdn-win32-${process.arch}-${digest.slice(0, 16)}`);
const buildId = path.join(release, 'build-id');
const pointer = path.resolve(`release/current-${process.arch}`);

if (await readFile(buildId, 'utf8').catch(() => '') !== digest) {
  await mkdir(release, { recursive: true });
  for (const file of files) await copyFile(path.join(source, file), path.join(release, file));
  for (const file of webFiles) {
    const destination = path.join(release, 'remote', file);
    await mkdir(path.dirname(destination), { recursive: true });
    await copyFile(`${web}/${file}`, destination);
  }
  await writeFile(buildId, digest);
}
await writeFile(pointer, digest);
console.log(release);
