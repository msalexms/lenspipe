// Builds the virtual camera for the desktop app: the camera driver, the helper that feeds it, and the ffmpeg
// they use. The helper and ffmpeg end up in src-tauri/binaries (Tauri bundles them next to the server);
// the driver stays in vcam/windows/build/x64 (listed under bundle.resources in tauri.windows.conf.json).
//
// Windows only for now: other systems have no virtual camera backend yet, so there is nothing to build.
//
//   npm run build:vcam [-- --target x86_64-pc-windows-msvc]
import { execFileSync } from 'node:child_process';
import { copyFile, mkdir } from 'node:fs/promises';
import { existsSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { resolveTargetTriple } from './target-triple.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const triple = resolveTargetTriple();

if (!triple.includes('windows')) {
  console.log(`build-vcam: no virtual camera for ${triple} yet, skipping`);
  process.exit(0);
}
if (!triple.startsWith('x86_64')) {
  console.error(`build-vcam: the camera driver is only built for 64-bit x86 Windows so far (not ${triple})`);
  process.exit(1);
}

function findMsBuild() {
  const programFiles = process.env['ProgramFiles(x86)'] ?? 'C:\\Program Files (x86)';
  const vswhere = resolve(programFiles, 'Microsoft Visual Studio', 'Installer', 'vswhere.exe');
  if (existsSync(vswhere)) {
    const found = execFileSync(vswhere, [
      '-latest', '-products', '*', '-requires', 'Microsoft.Component.MSBuild',
      '-find', 'MSBuild\\**\\Bin\\MSBuild.exe',
    ], { encoding: 'utf8' }).split(/\r?\n/).find(Boolean);
    if (found) return found;
  }
  throw new Error('MSBuild not found. Install the "Desktop development with C++" workload of Visual Studio Build Tools.');
}

// 1. The DirectShow driver (a patched copy of softcam, see vcam/windows/README.md).
const driverDir = resolve(root, 'vcam', 'windows', 'build', 'x64');
await mkdir(driverDir, { recursive: true });
execFileSync(findMsBuild(), [
  resolve(root, 'vcam', 'windows', 'softcam', 'softcam', 'softcam.vcxproj'),
  '/p:Configuration=Release', '/p:Platform=x64', `/p:OutDir=${driverDir}\\`, '/m', '/nologo', '/v:minimal',
], { stdio: 'inherit' });

// 2. The helper.
const cargoArgs = ['build', '--release', '--manifest-path', resolve(root, 'vcam', 'Cargo.toml')];
if (process.argv.some((arg) => arg.startsWith('--target'))) cargoArgs.push('--target', triple);
execFileSync('cargo', cargoArgs, { stdio: 'inherit' });
const built = resolve(root, 'vcam', 'target', ...(cargoArgs.includes('--target') ? [triple] : []), 'release', 'lenspipe-vcam.exe');
const binDir = resolve(root, 'src-tauri', 'binaries');
await mkdir(binDir, { recursive: true });
await copyFile(built, resolve(binDir, `lenspipe-vcam-${triple}.exe`));

// 3. ffmpeg.
execFileSync(process.execPath, [resolve(root, 'scripts', 'fetch-ffmpeg.mjs'), '--target', triple], { stdio: 'inherit' });

console.log(`build-vcam: driver in ${driverDir}, helper and ffmpeg in ${binDir}`);
