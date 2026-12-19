import { copyFile, mkdir, readFile, rm, writeFile } from 'node:fs/promises';
import { basename } from 'node:path';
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
  const result = await build({
    entryPoints: { app: 'src/remote/app.js', style: 'src/remote/style.css' },
    entryNames: '[name]-[hash]',
    bundle: true,
    outdir: out,
    platform: 'browser',
    target: ['safari15', 'chrome100'],
    legalComments: 'linked',
    minify: true,
    metafile: true,
  });
  const names = {};
  for (const [file, { entryPoint }] of Object.entries(result.metafile.outputs)) {
    if (entryPoint) names[basename(entryPoint)] = basename(file);
  }
  const html = (await readFile('src/remote/index.html', 'utf8'))
    .replace('src="app.js"', `src="${names['app.js']}"`)
    .replace('href="style.css"', `href="${names['style.css']}"`);
  await Promise.all([
    writeFile(`${out}/index.html`, html),
    ...['sw.js', 'manifest.webmanifest', 'icon-192.png', 'icon-512.png']
      .map(file => copyFile(`src/remote/${file}`, `${out}/${file}`)),
  ]);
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
