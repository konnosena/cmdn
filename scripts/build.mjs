import path from 'node:path';
import { createHash } from 'node:crypto';
import { copyFile, mkdir, readFile, readdir, rm, writeFile } from 'node:fs/promises';
import { spawn, spawnSync } from 'node:child_process';
import { build } from 'esbuild';
import { stageConpty } from './conpty.mjs';

async function buildDesktop() {
  await mkdir('dist/web', { recursive: true });
  await Promise.all([
    copyFile('src/index.html', 'dist/web/index.html'),
    copyFile('src/windows-terminal-license.txt', 'dist/web/windows-terminal-license.txt'),
    build({
      entryPoints: ['src/renderer.js'],
      bundle: true,
      outfile: 'dist/web/renderer.js',
      platform: 'browser',
      legalComments: 'linked',
      minify: true,
    }),
  ]);
}

// The phone web app. Rust embeds dist/remote at compile time, so this runs before cargo.
async function buildRemote() {
  const out = 'dist/remote';
  await rm(out, { recursive: true, force: true });
  await mkdir(out, { recursive: true });
  await build({
    entryPoints: { app: 'src/remote/app.js', style: 'src/remote/style.css' },
    bundle: true,
    outdir: out,
    platform: 'browser',
    target: ['safari15', 'chrome100'],
    legalComments: 'linked',
    minify: true,
    // style.css's font, copied to fonts/ under its own name.
    loader: { '.woff2': 'copy' },
    assetNames: 'fonts/[name]',
  });
  // Cache-bust through the query string so the served file names stay fixed.
  const version = async file => createHash('sha256').update(await readFile(`${out}/${file}`)).digest('hex').slice(0, 10);
  const font = './fonts/symbols.woff2';
  const css = await readFile(`${out}/style.css`, 'utf8');
  await writeFile(`${out}/style.css`, css.replace(font, `${font}?v=${await version('fonts/symbols.woff2')}`));
  // The package version is filled into the template before it is hashed, so a release bump changes the web version too.
  const { version: packageVersion } = JSON.parse(await readFile('package.json', 'utf8'));
  const html = (await readFile('src/remote/index.html', 'utf8'))
    .replace('<meta name="cmdn-package-version" content="">', `<meta name="cmdn-package-version" content="${packageVersion}">`)
    .replace('src="app.js"', `src="app.js?v=${await version('app.js')}"`)
    .replace('href="style.css"', `href="style.css?v=${await version('style.css')}"`);
  await Promise.all(['sw.js', 'manifest.webmanifest', 'icon-192.png', 'icon-512.png', 'fonts/symbols-license.txt']
    .map(file => copyFile(`src/remote/${file}`, `${out}/${file}`)));
  if (!html.includes(`content="${packageVersion}"`)) throw new Error('src/remote/index.html lost its cmdn-package-version meta tag.');
  await writeManifest(out, html);
}

const sha256 = data => createHash('sha256').update(data).digest('hex');

// web.json: what a running cmdn.exe needs to serve this build in place of its own (native/src/remote/web.rs).
// The version names the content, so the same sources always give the same web.json.
async function writeManifest(out, html) {
  const { protocol } = JSON.parse(await readFile('src/remote/protocol.json', 'utf8'));
  if (!Number.isInteger(protocol) || protocol < 1) throw new Error('src/remote/protocol.json needs a positive "protocol".');
  const files = {};
  const names = (await readdir(out, { recursive: true, withFileTypes: true }))
    .filter(entry => entry.isFile())
    .map(entry => path.relative(out, path.join(entry.parentPath, entry.name)).replaceAll(path.sep, '/'))
    .sort();
  for (const name of names) files[name] = sha256(await readFile(`${out}/${name}`));
  // index.html carries the version, so it is hashed as the template it is made from.
  const version = sha256([protocol, ...names.map(name => `${name} ${files[name]}`), html].join('\n')).slice(0, 16);
  const page = html.replace('<meta name="cmdn-web-version" content="">', `<meta name="cmdn-web-version" content="${version}">`);
  if (page === html) throw new Error('src/remote/index.html lost its cmdn-web-version meta tag.');
  await writeFile(`${out}/index.html`, page);
  files['index.html'] = sha256(page);
  const sorted = Object.fromEntries(Object.keys(files).sort().map(name => [name, files[name]]));
  await writeFile(`${out}/web.json`, `${JSON.stringify({ protocol, version, files: sorted }, null, 2)}\n`);
}

await Promise.all([buildDesktop(), buildRemote()]);
if (process.argv.includes('--web-only')) process.exit(0);

const target = { x64: 'x86_64-pc-windows-msvc', arm64: 'aarch64-pc-windows-msvc' }[process.arch];
if (process.platform !== 'win32' || !target) throw new Error('Build cmdn on 64-bit Windows.');
const cargo = spawnSync('cargo', ['build', '--release', '--locked', '--target', target,
  '--target-dir', 'native/target', '--manifest-path', 'native/Cargo.toml',
  '--features', 'custom-protocol'], { stdio: 'inherit' });
if (cargo.error) throw cargo.error;
if (cargo.status !== 0) process.exit(cargo.status ?? 1);
const release = `native/target/${target}/release`;
await stageConpty(release);
if (process.argv.includes('--start')) {
  spawn(`${release}/cmdn.exe`, { detached: true, stdio: 'ignore' }).unref();
}
