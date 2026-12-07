import { copyFile, mkdir } from 'node:fs/promises';
import { spawn, spawnSync } from 'node:child_process';
import { build } from 'esbuild';
import { stageConpty } from './conpty.mjs';

const target = { x64: 'x86_64-pc-windows-msvc', arm64: 'aarch64-pc-windows-msvc' }[process.arch];
if (process.platform !== 'win32' || !target) throw new Error('Build cmdn on 64-bit Windows.');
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
