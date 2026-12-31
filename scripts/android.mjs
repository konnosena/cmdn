// Standalone Windows build. Uses the installed Android SDK and NDK.
import { execFileSync } from 'node:child_process';
import { copyFileSync, mkdirSync, mkdtempSync, readdirSync, existsSync } from 'node:fs';
import { readFileSync, writeFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { join, resolve } from 'node:path';
import { homedir } from 'node:os';

const sdk = process.env.ANDROID_HOME || join(process.env.LOCALAPPDATA, 'Android/Sdk');
const tools = join(sdk, 'build-tools/36.0.0');
const ndk = join(sdk, 'ndk/29.0.14206865/toolchains/llvm/prebuilt/windows-x86_64/bin');
const api = join(sdk, 'platforms/android-36/android.jar');
const run = (exe, ...args) => execFileSync(exe, args, { stdio: 'inherit' });
const zxing = '.cache/zxing.jar';
mkdirSync('.cache', { recursive: true });
if (!existsSync(zxing)) run('curl.exe', '-fsSL', 'https://repo.maven.apache.org/maven2/com/google/zxing/core/3.5.3/core-3.5.3.jar', '-o', zxing);
if (createHash('sha256').update(readFileSync(zxing)).digest('hex') !== '8d8064c1636fdaef7189dd9055c7d59950a8940a12f2293956446ec3c109fd82')
  throw Error('ZXing checksum mismatch');
const abis = { 'arm64-v8a': 'aarch64-linux-android', x86_64: 'x86_64-linux-android' };
const targets = [];
for (const triple of Object.values(abis)) {
  process.env['CARGO_TARGET_' + triple.toUpperCase().replaceAll('-', '_') + '_LINKER'] =
    join(ndk, triple + '30-clang.cmd');
  targets.push('--target', triple);
}
run('cargo', '+1.98.0', 'build', '--release', '--locked', '--manifest-path', 'android/Cargo.toml', ...targets);
mkdirSync('release', { recursive: true });
const out = mkdtempSync(resolve('android/target/apk-'));
const path = name => join(out, name);
for (const name of ['classes', ...Object.keys(abis).map(a => 'lib/' + a)]) {
  mkdirSync(path(name), { recursive: true });
}
for (const [abi, triple] of Object.entries(abis)) {
  copyFileSync('android/target/' + triple + '/release/libcmdn_android.so', path('lib/' + abi + '/libcmdn_android.so'));
}
run('javac', '-encoding', 'UTF-8', '--release', '17', '-cp', api + ';' + zxing, '-d', path('classes'), ...readdirSync('android/src').filter(f => f.endsWith('.java')).map(f => join('android/src', f)));
const pkg = path('classes/app/cmdn');
run('java', '-cp', join(tools, 'lib/d8.jar'), 'com.android.tools.r8.D8', '--lib', api, '--min-api', '30',
  '--output', out, zxing, ...readdirSync(pkg).map(f => join(pkg, f)));
run(join(tools, 'aapt.exe'), 'package', '-f', '-M', 'android/AndroidManifest.xml', '-I', api,
  '-S', 'android/res', '-A', 'android/assets', '-F', path('base.apk'));
// assets/symbols.ttf is src/remote/fonts/symbols.woff2 as TTF; its licence ships beside it.
run('jar', 'uf', path('base.apk'), '-C', out, 'classes.dex', '-C', out, 'lib', '-C', 'android', 'zxing-LICENSE.txt',
  '-C', 'src/remote/fonts', 'symbols-license.txt');
run(join(tools, 'zipalign.exe'), '-f', '-P', '16', '4', path('base.apk'), path('aligned.apk'));
const signer = join(tools, 'lib/apksigner.jar');
const key = join(homedir(), '.android/debug.keystore');
if (!existsSync(key)) throw Error('Android SDK debug.keystore is required');
const manifest = readFileSync('android/AndroidManifest.xml', 'utf8');
const version = manifest.match(/android:versionName="([0-9.]+)"/)[1];
const code = Number(manifest.match(/android:versionCode="(\d+)"/)[1]);
const apk = 'release/cmdn-android-' + version + '-test.apk';
run('java', '-jar', signer, 'sign', '--ks', key, '--ks-key-alias', 'androiddebugkey',
  '--ks-pass', 'pass:android', '--key-pass', 'pass:android', '--out', apk, path('aligned.apk'));
run('java', '-jar', signer, 'verify', '--verbose', apk);
// The Windows host embeds the signed APK on its next build.
const header = Buffer.alloc(4);
header.writeUInt32BE(code);
mkdirSync('dist',{recursive:true});
writeFileSync('dist/android.update', Buffer.concat([header, readFileSync(apk)]));
console.log(resolve(apk));
