// Downloads the ffmpeg that ships with the desktop app (the virtual camera decodes the phone's video with it)
// and puts it where Tauri bundles sidecars: src-tauri/binaries/ffmpeg-<target-triple>.exe.
//
// Windows only for now. The build is pinned by version and SHA-256, so a release is always made with the same
// ffmpeg. It is a GPL build (essentials) from gyan.dev; LensPipe is GPL-3.0 too, see THIRD-PARTY-NOTICES.md.
import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { createReadStream, createWriteStream, existsSync, statSync } from 'node:fs';
import { copyFile, mkdir, rm } from 'node:fs/promises';
import { dirname, resolve } from 'node:path';
import { Readable } from 'node:stream';
import { pipeline } from 'node:stream/promises';
import { fileURLToPath } from 'node:url';
import { resolveTargetTriple } from './target-triple.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');

const BUILD = {
  version: '9.1',
  url: 'https://github.com/GyanD/codexffmpeg/releases/download/9.1/ffmpeg-9.1-essentials_build.zip',
  sha256: 'b9bbbb3acece000cbeec994f856649354e52c773807841e78908374b24d658fd',
  entry: 'ffmpeg-9.1-essentials_build/bin/ffmpeg.exe',
  /** Size of the extracted ffmpeg.exe: tells a finished copy from a missing or partial one. */
  size: 110_590_976,
};

const triple = resolveTargetTriple();
if (!triple.includes('windows')) {
  console.log(`fetch-ffmpeg: no virtual camera for ${triple} yet, nothing to fetch`);
  process.exit(0);
}
if (!triple.startsWith('x86_64')) {
  console.error(`fetch-ffmpeg: no pinned ffmpeg for ${triple} yet`);
  process.exit(1);
}

const output = resolve(root, 'src-tauri', 'binaries', `ffmpeg-${triple}.exe`);
if (existsSync(output) && statSync(output).size === BUILD.size) {
  console.log(`fetch-ffmpeg: ${output} is already in place`);
  process.exit(0);
}

const workDir = resolve(root, 'artifacts', 'ffmpeg');
const archive = resolve(workDir, `ffmpeg-${BUILD.version}.zip`);
await mkdir(workDir, { recursive: true });

async function sha256(file) {
  const hash = createHash('sha256');
  await pipeline(createReadStream(file), hash);
  return hash.digest('hex');
}

if (!existsSync(archive) || (await sha256(archive)) !== BUILD.sha256) {
  console.log(`fetch-ffmpeg: downloading ${BUILD.url}`);
  const response = await fetch(BUILD.url);
  if (!response.ok || !response.body) throw new Error(`download failed: HTTP ${response.status}`);
  await pipeline(Readable.fromWeb(response.body), createWriteStream(archive));
  const actual = await sha256(archive);
  if (actual !== BUILD.sha256) {
    await rm(archive, { force: true });
    throw new Error(`the download does not match the pinned ffmpeg (sha256 ${actual})`);
  }
}

// Windows' own bsdtar reads zip files (a GNU tar earlier on the PATH, as in Git Bash, does not).
const tar = resolve(process.env.SystemRoot ?? 'C:\\Windows', 'System32', 'tar.exe');
const extractDir = resolve(workDir, `ffmpeg-${BUILD.version}`);
await rm(extractDir, { recursive: true, force: true });
await mkdir(extractDir, { recursive: true });
execFileSync(tar, ['-xf', archive, '-C', extractDir, BUILD.entry], { stdio: 'inherit' });

await mkdir(dirname(output), { recursive: true });
await copyFile(resolve(extractDir, BUILD.entry), output);
if (statSync(output).size !== BUILD.size) throw new Error('the extracted ffmpeg has an unexpected size');
console.log(`fetch-ffmpeg: ${output}`);
