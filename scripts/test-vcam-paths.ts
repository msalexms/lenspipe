import assert from 'node:assert/strict';
import { resolve } from 'node:path';
import { resolveVcamPaths } from '../server/vcam.js';

const present = (...files: string[]) => (path: string) => files.map((file) => resolve(file)).includes(resolve(path));

// Unsupported systems report why, instead of looking for files that cannot exist.
{
  const result = resolveVcamPaths({ platform: 'linux', exists: () => true });
  assert.equal(result.paths, null);
  assert.match(result.reason ?? '', /not available on this system/);
}

// A checkout of the repository: build outputs under vcam/, ffmpeg from the PATH.
{
  const cwd = resolve('/repo');
  const helper = resolve(cwd, 'vcam/target/release/lenspipe-vcam.exe');
  const driver = resolve(cwd, 'vcam/windows/build/x64/softcam.dll');
  const result = resolveVcamPaths({ platform: 'win32', cwd, env: {}, execPath: resolve('/node/node.exe'), exists: present(helper, driver) });
  assert.deepEqual(result.paths, { helper, driver, ffmpeg: 'ffmpeg' });
  assert.equal(result.reason, null);
}

// The installed desktop app: everything sits next to the server executable.
{
  const dir = resolve('/app');
  const files = ['lenspipe-vcam.exe', 'softcam.dll', 'ffmpeg.exe'].map((name) => resolve(dir, name));
  const result = resolveVcamPaths({ platform: 'win32', env: {}, execPath: resolve(dir, 'lenspipe-server.exe'), cwd: resolve('/elsewhere'), exists: present(...files) });
  assert.deepEqual(result.paths, { helper: files[0], driver: files[1], ffmpeg: files[2] });
}

// LENSPIPE_VCAM_DIR and LENSPIPE_FFMPEG override the lookup.
{
  const dir = resolve('/custom');
  const files = ['lenspipe-vcam.exe', 'softcam.dll'].map((name) => resolve(dir, name));
  const result = resolveVcamPaths({
    platform: 'win32', env: { LENSPIPE_VCAM_DIR: dir, LENSPIPE_FFMPEG: '/tools/ffmpeg.exe' }, execPath: resolve('/node/node.exe'), exists: present(...files),
  });
  assert.deepEqual(result.paths, { helper: files[0], driver: files[1], ffmpeg: '/tools/ffmpeg.exe' });
}

// A missing piece is named, so the studio can say what to build.
{
  const cwd = resolve('/repo');
  const helper = resolve(cwd, 'vcam/target/release/lenspipe-vcam.exe');
  const noHelper = resolveVcamPaths({ platform: 'win32', cwd, env: {}, execPath: resolve('/node/node.exe'), exists: () => false });
  assert.equal(noHelper.paths, null);
  assert.match(noHelper.reason ?? '', /helper is missing/);
  const noDriver = resolveVcamPaths({ platform: 'win32', cwd, env: {}, execPath: resolve('/node/node.exe'), exists: present(helper) });
  assert.equal(noDriver.paths, null);
  assert.match(noDriver.reason ?? '', /driver is missing/);
}

console.log('vcam path resolution ok');
