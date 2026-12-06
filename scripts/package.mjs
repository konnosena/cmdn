import path from 'node:path';
import { createRequire } from 'node:module';
import { createHash } from 'node:crypto';
import { copyFile, cp, mkdir, readFile, writeFile } from 'node:fs/promises';

if (process.platform !== 'win32') throw new Error('Build the release on Windows.');

const require = createRequire(import.meta.url);
const electron = require('electron');
const mainFiles = ['main.cjs', 'preload.cjs', 'cmdn.ico', 'terminal-settings.cjs', 'windows-terminal-schemes.json',
  'windows-terminal-license.txt'];
const hash = createHash('sha256');
for (const file of ['package.json', 'package-lock.json', 'scripts/package.mjs', ...mainFiles.map(file => `src/${file}`),
  'dist/index.html', 'dist/renderer.js', 'dist/renderer.css', 'dist/cmdn-folders.exe']) {
  hash.update(await readFile(file));
}
const digest = hash.digest('hex');
const release = path.resolve(`release/cmdn-win32-${process.arch}-${digest.slice(0, 16)}`);
const app = path.join(release, 'resources', 'app');
const pty = path.join(app, 'node_modules', 'node-pty');
const buildId = path.join(release, 'build-id');
const pointer = path.resolve(`release/current-${process.arch}`);
const { name, version, description, main } = JSON.parse(await readFile('package.json', 'utf8'));

if (await readFile(buildId, 'utf8').catch(() => '') === digest) {
  await writeFile(pointer, digest);
  console.log(release);
  process.exit(0);
}
await mkdir(path.join(app, 'src'), { recursive: true });
await mkdir(pty, { recursive: true });
await Promise.all([
  cp(path.dirname(electron), release, {
    recursive: true,
    filter: source => source !== electron && path.basename(source) !== 'default_app.asar',
  }),
  writeFile(path.join(app, 'package.json'), JSON.stringify({ name, version, description, main })),
  cp('dist', path.join(app, 'dist'), { recursive: true }),
  ...mainFiles.map(file => copyFile(`src/${file}`, path.join(app, 'src', file))),
  cp('node_modules/jsonc-parser', path.join(app, 'node_modules', 'jsonc-parser'), { recursive: true }),
  copyFile('node_modules/node-pty/package.json', path.join(pty, 'package.json')),
  copyFile('node_modules/node-pty/LICENSE', path.join(pty, 'LICENSE')),
  cp('node_modules/node-pty/lib', path.join(pty, 'lib'), {
    recursive: true,
    filter: source => !/\.test\.js(?:\.map)?$/.test(source),
  }),
  cp(`node_modules/node-pty/prebuilds/win32-${process.arch}`, path.join(pty, 'prebuilds', `win32-${process.arch}`), {
    recursive: true,
    filter: source => !source.endsWith('.pdb'),
  }),
]);

await copyFile(electron, path.join(release, 'cmdn.exe'));
await writeFile(buildId, digest);
await writeFile(pointer, digest);
console.log(release);
