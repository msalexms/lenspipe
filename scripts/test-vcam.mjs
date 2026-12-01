// End-to-end test of the Windows virtual camera: a fake phone streams H.264 through the real server and the
// real helper, and ffmpeg films the "LensPipe Camera" webcam the way Teams or a browser would.
//
//   npm run build && (cd vcam && cargo build --release) && npm run build:vcam-driver
//   npm run test:vcam
//
// Needs Windows, ffmpeg on the PATH (or LENSPIPE_FFMPEG), and the helper and driver built (see above).
import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import WebSocket from 'ws';
import { chromePath } from './chrome-path.mjs';

if (process.platform !== 'win32') {
  console.log('test-vcam: skipped (the virtual camera is Windows-only so far)');
  process.exit(0);
}

const root = resolve(import.meta.dirname, '..');
const ffmpeg = process.env.LENSPIPE_FFMPEG || 'ffmpeg';
const helper = resolve(root, 'vcam', 'target', 'release', 'lenspipe-vcam.exe');
const PORT = 18443;
const HTTP_PORT = 18444;
const base = `http://127.0.0.1:${HTTP_PORT}`;
const WIDTH = 1920;
const HEIGHT = 1080;
const FRAME_BYTES = WIDTH * HEIGHT * 3;

const dataDir = mkdtempSync(join(tmpdir(), 'lenspipe-vcam-test-'));
const children = [];
let sender = null;
let previousDriver = null;

function startChild(file, args, options = {}) {
  const child = spawn(file, args, { windowsHide: true, ...options });
  children.push(child);
  return child;
}

async function cleanup() {
  sender?.terminate();
  for (const child of children) if (child.exitCode === null) child.kill();
  try {
    if (previousDriver && !previousDriver.installed) execFileSync(helper, ['uninstall'], { windowsHide: true });
    else if (previousDriver?.path) execFileSync(helper, ['install', '--driver', previousDriver.path], { windowsHide: true });
  } catch (error) {
    console.warn(`could not restore the camera registration: ${error.message}`);
  }
  await sleep(1000); // let Chrome and ffmpeg release their files
  try {
    rmSync(dataDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 300 });
  } catch (error) {
    console.warn(`could not remove ${dataDir}: ${error.message}`);
  }
}
process.on('exit', () => children.forEach((child) => child.exitCode === null && child.kill()));

/** A test video: a blue picture with a red box in its top-left corner, as H.264 Annex B. */
function makeVideo(seconds = 3) {
  const source = 'color=c=blue:s=1280x720:r=30,drawbox=x=0:y=0:w=320:h=180:color=red:t=fill';
  return execFileSync(ffmpeg, [
    '-v', 'error', '-f', 'lavfi', '-i', source, '-t', String(seconds),
    '-c:v', 'libx264', '-preset', 'ultrafast', '-tune', 'zerolatency', '-bf', '0', '-g', '30',
    '-pix_fmt', 'yuv420p', '-profile:v', 'high', '-x264-params', 'aud=1:repeat-headers=1',
    '-f', 'h264', 'pipe:1',
  ], { maxBuffer: 256 * 1024 * 1024, windowsHide: true });
}

/** Splits Annex B into NAL units. */
function nalUnits(stream) {
  const starts = [];
  for (let i = 0; i + 2 < stream.length; i++) {
    if (stream[i] === 0 && stream[i + 1] === 0 && stream[i + 2] === 1) starts.push(i + 3);
  }
  return starts.map((begin, index) => {
    let end = index + 1 < starts.length ? starts[index + 1] - 3 : stream.length;
    while (end > begin && stream[end - 1] === 0) end--; // the zero of a 4-byte start code
    return stream.subarray(begin, end);
  });
}

/** The phone's wire format: an avcC record, and frames as length-prefixed NAL units. */
function toWireFormat(stream) {
  const sps = [];
  const pps = [];
  const frames = [];
  let current = null;
  for (const nal of nalUnits(stream)) {
    const type = nal[0] & 0x1f;
    if (type === 9) {
      current = { key: false, nals: [] };
      frames.push(current);
    } else if (type === 7) sps.push(nal);
    else if (type === 8) pps.push(nal);
    else if (type === 1 || type === 5) {
      current.nals.push(nal);
      if (type === 5) current.key = true;
    }
  }
  const avcc = Buffer.concat([
    Buffer.from([1, sps[0][1], sps[0][2], sps[0][3], 0xff, 0xe1, sps[0].length >> 8, sps[0].length & 0xff]), sps[0],
    Buffer.from([1, pps[0].length >> 8, pps[0].length & 0xff]), pps[0],
  ]);
  const codec = `avc1.${[...sps[0].subarray(1, 4)].map((b) => b.toString(16).padStart(2, '0')).join('').toUpperCase()}`;
  const packets = frames.map(({ key, nals }) => {
    const body = Buffer.concat(nals.flatMap((nal) => {
      const length = Buffer.alloc(4);
      length.writeUInt32BE(nal.length);
      return [length, nal];
    }));
    return { key, body };
  });
  return { avcc, codec, packets };
}

const control = (message) => Buffer.concat([Buffer.from([0x10]), Buffer.from(JSON.stringify(message))]);

function videoConfig(video, rotation) {
  const json = {
    decoderConfig: { codec: video.codec, codedWidth: 1280, codedHeight: 720, description: video.avcc.toString('base64') },
    orientation: { rotation, flip: false },
  };
  return Buffer.concat([Buffer.from([0x01]), Buffer.from(JSON.stringify(json))]);
}

async function connectSender(video) {
  const ws = new WebSocket(`ws://127.0.0.1:${HTTP_PORT}/ws/sender`);
  await new Promise((done, fail) => { ws.once('open', done); ws.once('error', fail); });
  ws.on('message', (data) => {
    const packet = Buffer.from(data);
    if (packet[0] !== 0x10) return;
    const message = JSON.parse(packet.subarray(1).toString());
    if (message.type === 'ping') ws.send(control({ type: 'pong', id: message.id }));
  });
  let index = 0;
  let stopped = false;
  const startedAt = performance.now();
  // Paced by the clock, not by the timer: Windows timers tick every ~16 ms, so a 33 ms interval runs at ~21 fps.
  const timer = setInterval(() => {
    while (!stopped && ws.readyState === WebSocket.OPEN && index < ((performance.now() - startedAt) * 30) / 1000) {
      const { key, body } = video.packets[index % video.packets.length];
      const header = Buffer.alloc(9);
      header[0] = key ? 0x02 : 0x03;
      header.writeDoubleBE(index * 33333, 1);
      ws.send(Buffer.concat([header, body]));
      index++;
    }
  }, 5);
  ws.stopFrames = () => { stopped = true; clearInterval(timer); };
  return ws;
}

async function api(action) {
  const response = await fetch(`${base}/api/vcam`, {
    method: action ? 'POST' : 'GET',
    headers: { origin: base, 'x-lenspipe-action': 'vcam', 'content-type': 'application/json' },
    body: action ? JSON.stringify({ action }) : undefined,
  });
  return { status: response.status, body: await response.json() };
}

async function waitForStatus(predicate, label, timeout = 15_000) {
  const deadline = Date.now() + timeout;
  let last = null;
  while (Date.now() < deadline) {
    last = (await api()).body;
    if (predicate(last)) return last;
    await sleep(200);
  }
  throw new Error(`timed out waiting for ${label}; last status: ${JSON.stringify(last)}`);
}

/** Films the camera for `seconds` like an app would, and returns the last picture as RGB. */
function filmCamera(seconds) {
  return new Promise((done, fail) => {
    const chunks = [];
    const capture = startChild(ffmpeg, [
      '-v', 'error', '-f', 'dshow', '-i', 'video=LensPipe Camera', '-t', String(seconds),
      '-f', 'rawvideo', '-pix_fmt', 'rgb24', 'pipe:1',
    ], { stdio: ['ignore', 'pipe', 'pipe'] });
    let errors = '';
    capture.stdout.on('data', (chunk) => chunks.push(chunk));
    capture.stderr.on('data', (chunk) => { errors += chunk; });
    capture.once('exit', () => {
      const all = Buffer.concat(chunks);
      const count = Math.floor(all.length / FRAME_BYTES);
      if (count === 0) fail(new Error(`the camera gave no picture. ${errors.trim()}`));
      else done({ frame: all.subarray((count - 1) * FRAME_BYTES, count * FRAME_BYTES), count });
    });
  });
}

/**
 * Opens the camera in a real browser, the way Meet or Teams on the web does: it must be listed by name, open at
 * 1920x1080 and show the phone's picture. Skipped when Chrome is not installed.
 */
async function checkInChrome() {
  let chrome;
  try {
    chrome = chromePath();
  } catch {
    console.log('Chrome not found: browser check skipped');
    return;
  }
  const port = 9400 + (process.pid % 200);
  startChild(chrome, [
    '--headless=new', '--disable-gpu', '--no-first-run', '--no-default-browser-check',
    `--remote-debugging-port=${port}`, `--user-data-dir=${join(dataDir, 'chrome-profile')}`, `${base}/api/health`,
  ], { stdio: 'ignore' });
  let page;
  for (let i = 0; i < 50 && !page; i++) {
    try {
      page = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()).find((target) => target.type === 'page');
    } catch {
      await sleep(200);
    }
  }
  assert.ok(page, 'Chrome should start');
  const ws = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((done, fail) => { ws.once('open', done); ws.once('error', fail); });
  let nextId = 1;
  const pending = new Map();
  ws.on('message', (data) => {
    const message = JSON.parse(data);
    pending.get(message.id)?.(message);
  });
  const call = (method, params) => new Promise((done) => {
    const id = nextId++;
    pending.set(id, done);
    ws.send(JSON.stringify({ id, method, params }));
  });
  const evaluate = async (expression) => (await call('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true })).result;
  try {
    for (let i = 0; i < 50 && (await evaluate('location.href')).result?.value?.startsWith(base) !== true; i++) await sleep(200);
    // Granting the permission shows device names without opening any camera, so no other webcam is touched.
    await call('Browser.grantPermissions', { origin: base, permissions: ['videoCapture'] });
    const { result, exceptionDetails } = await evaluate(`(async () => {
        const cameras = (await navigator.mediaDevices.enumerateDevices()).filter((d) => d.kind === 'videoinput');
        const camera = cameras.find((d) => d.label.includes('LensPipe Camera'));
        if (!camera) return { labels: cameras.map((d) => d.label) };
        const stream = await navigator.mediaDevices.getUserMedia({ video: { deviceId: { exact: camera.deviceId } } });
        const settings = stream.getVideoTracks()[0].getSettings();
        const video = document.createElement('video');
        video.srcObject = stream;
        video.muted = true;
        await video.play();
        // Decoding is still running from the previous app (the helper keeps it a few seconds), so the picture
        // must be there almost at once, like when Meet or Teams reopen the camera.
        await new Promise((done) => setTimeout(done, 1500));
        const canvas = document.createElement('canvas');
        canvas.width = 1920;
        canvas.height = 1080;
        const context = canvas.getContext('2d');
        context.drawImage(video, 0, 0, 1920, 1080);
        const at = (x, y) => [...context.getImageData(x, y, 1, 1).data.slice(0, 3)];
        stream.getTracks().forEach((track) => track.stop());
        return { settings: { width: settings.width, height: settings.height }, red: at(100, 100), blue: at(1800, 1000) };
      })()`);
    assert.ok(!exceptionDetails, `the browser failed: ${JSON.stringify(exceptionDetails)}`);
    const value = result.value;
    assert.ok(value.settings, `Chrome should list "LensPipe Camera"; it lists: ${JSON.stringify(value.labels)}`);
    assert.deepEqual(value.settings, { width: WIDTH, height: HEIGHT });
    assert.ok(isRed(value.red), `Chrome should see the red box, got rgb(${value.red})`);
    assert.ok(isBlue(value.blue), `Chrome should see blue, got rgb(${value.blue})`);
    console.log('Chrome lists and opens the camera: 1920x1080, picture correct');
  } finally {
    ws.close();
  }
}

const pixel = (frame, x, y) => [...frame.subarray((y * WIDTH + x) * 3, (y * WIDTH + x) * 3 + 3)];
const isRed = ([r, g, b]) => r > 150 && g < 90 && b < 90;
const isBlue = ([r, g, b]) => b > 150 && r < 90 && g < 90;
const isBlack = ([r, g, b]) => r < 40 && g < 40 && b < 40;
function expectColor(frame, x, y, name, test) {
  const rgb = pixel(frame, x, y);
  assert.ok(test(rgb), `pixel (${x}, ${y}) should be ${name} but is rgb(${rgb.join(', ')})`);
}

try {
  previousDriver = JSON.parse(execFileSync(helper, ['status'], { windowsHide: true }).toString());

  const server = startChild(process.execPath, [resolve(root, 'dist-server', 'index.js')], {
    cwd: root,
    env: {
      ...process.env, PORT: String(PORT), LOCAL_HTTP_PORT: String(HTTP_PORT), LENSPIPE_LOCAL_HTTP: '1',
      LENSPIPE_DATA_DIR: dataDir, LOG_LEVEL: 'warn',
    },
    stdio: ['ignore', 'pipe', 'inherit'],
  });
  await new Promise((done, fail) => {
    const timer = setTimeout(() => fail(new Error('the server did not start')), 20_000);
    server.stdout.on('data', (chunk) => {
      if (String(chunk).includes('local HTTP')) { clearTimeout(timer); done(); }
    });
    server.once('exit', () => fail(new Error('the server exited')));
  });
  console.log('server up');

  const off = (await api()).body;
  assert.equal(off.supported, true);
  assert.equal(off.available, true, `the camera must be available: ${off.reason}`);
  assert.equal(off.phase, 'off');
  assert.equal((await fetch(`${base}/api/vcam`, { method: 'POST', body: '{}', headers: { 'content-type': 'application/json' } })).status, 403, 'POST needs the action header');

  const enabled = await api('enable');
  assert.equal(enabled.status, 200, JSON.stringify(enabled.body));
  assert.equal(enabled.body.driver.installed, true, 'enabling registers the camera for this user');
  await waitForStatus((s) => s.phase === 'idle', 'the helper to join the relay');
  console.log('camera on, idle');

  // 1. No phone yet: apps can already open the camera, and see black.
  const empty = await filmCamera(2);
  assert.equal(empty.frame.length, FRAME_BYTES);
  expectColor(empty.frame, 960, 540, 'black', isBlack);
  console.log(`no stream: camera opens, ${empty.count} black pictures`);

  // 2. The phone streams upright.
  const video = toWireFormat(makeVideo());
  sender = await connectSender(video);
  sender.send(videoConfig(video, 0));
  const upright = await filmCamera(5);
  expectColor(upright.frame, 100, 100, 'red', isRed);
  expectColor(upright.frame, 1800, 100, 'blue', isBlue);
  expectColor(upright.frame, 100, 1000, 'blue', isBlue);
  expectColor(upright.frame, 1800, 1000, 'blue', isBlue);
  console.log(`upright stream: red box top-left, ${upright.count} pictures`);
  // Just after the app closed the camera, decoding goes on at the phone's full rate.
  const streaming = await waitForStatus((s) => s.phase === 'streaming' && s.fps >= 27, 'decoding at 30 fps', 5000);
  assert.equal(streaming.error, null);

  await checkInChrome();

  // 3. The phone turns 90 degrees clockwise: a portrait picture with black bars at the sides.
  sender.send(videoConfig(video, 90));
  await sleep(500);
  const turned = await filmCamera(5);
  expectColor(turned.frame, 1200, 100, 'red', isRed);
  expectColor(turned.frame, 800, 100, 'blue', isBlue);
  expectColor(turned.frame, 100, 540, 'black', isBlack);
  expectColor(turned.frame, 1800, 540, 'black', isBlack);
  console.log(`rotated stream: portrait picture with bars, ${turned.count} pictures`);

  // 4. The phone leaves: the camera goes back to black.
  sender.stopFrames();
  sender.close();
  sender = null;
  await sleep(500);
  const gone = await filmCamera(4);
  expectColor(gone.frame, 1200, 100, 'black', isBlack);
  console.log('stream ended: camera back to black');

  // 5. Off again.
  const disabled = await api('disable');
  assert.equal(disabled.body.phase, 'off');
  console.log('virtual camera test passed');
} catch (error) {
  console.error(error);
  process.exitCode = 1;
} finally {
  await cleanup();
  process.exit(process.exitCode ?? 0);
}
