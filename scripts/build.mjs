import { copyFile, mkdir } from 'node:fs/promises';
import { spawnSync } from 'node:child_process';
import { build } from 'esbuild';

const target = { x64: 'x86_64-pc-windows-msvc', arm64: 'aarch64-pc-windows-msvc' }[process.arch];
if (process.platform !== 'win32' || !target) throw new Error('Build cmdn on 64-bit Windows.');
const cargo = spawnSync('cargo', ['build', '--release', '--locked', '--target', target,
  '--target-dir', 'native/target', '--manifest-path', 'native/Cargo.toml'], { stdio: 'inherit' });
if (cargo.error) throw cargo.error;
if (cargo.status !== 0) process.exit(cargo.status ?? 1);

await mkdir('dist', { recursive: true });
await Promise.all([
  copyFile('src/index.html', 'dist/index.html'),
  copyFile(`native/target/${target}/release/cmdn-folders.exe`, 'dist/cmdn-folders.exe'),
  build({
    entryPoints: ['src/renderer.js'],
    bundle: true,
    outfile: 'dist/renderer.js',
    platform: 'browser',
    legalComments: 'linked',
    minify: true,
  }),
]);
