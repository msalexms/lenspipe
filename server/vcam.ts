import { execFile, spawn, type ChildProcess } from 'node:child_process';
import { EventEmitter } from 'node:events';
import { existsSync } from 'node:fs';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { dirname, resolve } from 'node:path';
import { createInterface } from 'node:readline';

/**
 * The virtual camera: a helper process (`lenspipe-vcam`) that joins the relay as one more receiver,
 * decodes the phone's video with ffmpeg and shows it as a webcam ("LensPipe Camera") to Teams, Meet,
 * Zoom and browsers. This class starts and stops that helper and reports what it is doing.
 */

export const CAMERA_NAME = 'LensPipe Camera';
/**
 * The phone's microphone is played into a virtual audio cable, and apps pick the cable's other end as their
 * microphone. This is part of the output device's name: VB-Cable's "CABLE Input (VB-Audio Virtual Cable)".
 */
export const VIRTUAL_MIC_DEVICE = process.env.LENSPIPE_VMIC_DEVICE || 'CABLE Input';
/** The camera's fixed format; the helper and the Windows driver use the same numbers. */
export const CAMERA_FORMAT = { width: 1920, height: 1080, fps: 30 } as const;

/** `idle`: running, and no app has the camera open (so no video is being decoded). */
export type VcamPhase = 'off' | 'starting' | 'waiting-server' | 'idle' | 'waiting-stream' | 'streaming' | 'error';

export interface VcamStatus {
  /** This operating system has a camera backend. */
  supported: boolean;
  /** Everything needed is on disk and reachable; `reason` says what is missing otherwise. */
  available: boolean;
  reason: string | null;
  /** The camera is switched on (it also starts with LensPipe). */
  enabled: boolean;
  phase: VcamPhase;
  /** Pictures per second reaching the camera. */
  fps: number;
  /** An app (Teams, a browser...) has the camera open. */
  inUse: boolean;
  error: string | null;
  driver: { installed: boolean; path: string | null };
  /** The phone microphone as a microphone for apps, through a virtual audio cable. */
  audio: {
    /** Switched on (it only plays while the cable is installed and the phone mic is on). */
    enabled: boolean;
    /** A virtual audio cable is installed; `device` is its output device's name. */
    installed: boolean;
    device: string | null;
    /** The helper is playing into it right now. */
    active: boolean;
  };
  camera: { name: string; width: number; height: number; fps: number };
}

export interface VcamPaths {
  helper: string;
  ffmpeg: string;
  driver: string;
}

export interface ResolveVcamPathsOptions {
  env?: NodeJS.ProcessEnv;
  platform?: NodeJS.Platform;
  cwd?: string;
  /** The server's own executable: in the desktop app the helper, ffmpeg and driver sit next to it. */
  execPath?: string;
  exists?: (path: string) => boolean;
}

const EXE = (platform: NodeJS.Platform) => (platform === 'win32' ? '.exe' : '');

/** The driver file each system needs: only Windows has one so far. */
function driverName(platform: NodeJS.Platform): string | null {
  return platform === 'win32' ? 'softcam.dll' : null;
}

/**
 * Finds the helper, ffmpeg and the camera driver. `LENSPIPE_VCAM_DIR` names the folder that holds them; the
 * installed desktop app has them next to the server; a checkout of the repository uses the build outputs
 * and ffmpeg from the PATH.
 * Returns what is missing instead of throwing, so the studio can say so.
 */
export function resolveVcamPaths(options: ResolveVcamPathsOptions = {}): { paths: VcamPaths | null; reason: string | null } {
  const env = options.env ?? process.env;
  const platform = options.platform ?? process.platform;
  const cwd = options.cwd ?? process.cwd();
  const exists = options.exists ?? existsSync;
  const driverFile = driverName(platform);
  if (!driverFile) return { paths: null, reason: 'The virtual camera is not available on this system yet.' };

  const nextToServer = dirname(resolve(options.execPath ?? process.execPath));
  const dir = env.LENSPIPE_VCAM_DIR
    ? resolve(env.LENSPIPE_VCAM_DIR)
    : exists(resolve(nextToServer, `lenspipe-vcam${EXE(platform)}`)) ? nextToServer : null;
  const helper = dir ? resolve(dir, `lenspipe-vcam${EXE(platform)}`) : resolve(cwd, 'vcam', 'target', 'release', `lenspipe-vcam${EXE(platform)}`);
  const driver = dir ? resolve(dir, driverFile) : resolve(cwd, 'vcam', 'windows', 'build', 'x64', driverFile);
  const bundledFfmpeg = dir ? resolve(dir, `ffmpeg${EXE(platform)}`) : null;
  const ffmpeg = env.LENSPIPE_FFMPEG || (bundledFfmpeg && exists(bundledFfmpeg) ? bundledFfmpeg : 'ffmpeg');

  if (!exists(helper)) return { paths: null, reason: `The virtual camera helper is missing (${helper}).` };
  if (!exists(driver)) return { paths: null, reason: `The camera driver is missing (${driver}).` };
  return { paths: { helper, ffmpeg, driver }, reason: null };
}

interface Preferences {
  enabled: boolean;
  audio: boolean;
}

interface HelperStatusLine {
  type?: string;
  phase?: VcamPhase;
  fps?: number;
  inUse?: boolean;
  error?: string | null;
  audioDevice?: string | null;
  message?: string;
}

const STOP_GRACE_MS = 2000;
const RESTART_DELAY_MS = 2000;
const MAX_QUICK_FAILURES = 4;
/** A helper that ran at least this long counts as having worked, whatever happens next. */
const HEALTHY_RUN_MS = 10_000;

export class VirtualCamera extends EventEmitter {
  private child: ChildProcess | null = null;
  private enabled = false;
  private audioEnabled = true;
  private audioDevices: string[] = [];
  private audioCheckedAt = 0;
  private audioActive: string | null = null;
  private starting = false;
  private phase: VcamPhase = 'off';
  private fps = 0;
  private inUse = false;
  private error: string | null = null;
  private driver: { installed: boolean; path: string | null } = { installed: false, path: null };
  private restartTimer: NodeJS.Timeout | null = null;
  private quickFailures = 0;
  private readonly resolved: ReturnType<typeof resolveVcamPaths>;

  constructor(
    private readonly options: {
      /** The loopback HTTP port the helper joins (it has no TLS), or null while there is none. */
      localHttpPort: () => number | null;
      /** Where the on/off choice is remembered. */
      preferencesFile: string;
      paths?: ResolveVcamPathsOptions;
    },
  ) {
    super();
    this.resolved = resolveVcamPaths(options.paths);
  }

  /** Reads the saved choice and, when the camera was left on, starts it. Never throws. */
  async init(): Promise<void> {
    if (!this.resolved.paths) return;
    this.driver = await this.readDriverStatus().catch(() => this.driver);
    const preferences = await this.loadPreferences();
    this.audioEnabled = preferences.audio;
    await this.refreshAudio();
    if (preferences.enabled) await this.enable().catch(() => undefined);
  }

  get status(): VcamStatus {
    const unavailable = this.unavailableReason();
    return {
      supported: process.platform === 'win32',
      available: unavailable === null,
      reason: unavailable,
      enabled: this.enabled,
      phase: this.phase,
      fps: this.fps,
      inUse: this.inUse,
      error: this.error,
      driver: this.driver,
      audio: {
        enabled: this.audioEnabled,
        installed: this.cableDevice() !== null,
        device: this.cableDevice(),
        active: this.audioActive !== null,
      },
      camera: { name: CAMERA_NAME, ...CAMERA_FORMAT },
    };
  }

  private cableDevice(): string | null {
    const needle = VIRTUAL_MIC_DEVICE.toLowerCase();
    return this.audioDevices.find((name) => name.toLowerCase().includes(needle)) ?? null;
  }

  /** Looks for the virtual audio cable among the sound devices. At most every few seconds; never throws. */
  async refreshAudio(): Promise<void> {
    if (!this.resolved.paths || Date.now() - this.audioCheckedAt < 3000) return;
    this.audioCheckedAt = Date.now();
    try {
      const parsed = JSON.parse(await run(this.resolved.paths.helper, ['audio-devices'])) as { devices?: string[] };
      this.audioDevices = parsed.devices ?? [];
    } catch {
      this.audioDevices = [];
    }
  }

  /** Switches the phone microphone on or off as an app microphone. */
  async setAudio(enabled: boolean): Promise<void> {
    this.audioEnabled = enabled;
    await this.savePreferences();
    this.sendAudioCommand();
    this.emitChange();
  }

  /** Tells the running helper which sound device to play the phone mic into (it keeps trying until it exists). */
  private sendAudioCommand(): void {
    this.child?.stdin?.write(this.audioEnabled ? `audio-device ${VIRTUAL_MIC_DEVICE}\n` : 'audio-off\n');
  }

  private unavailableReason(): string | null {
    if (!this.resolved.paths) return this.resolved.reason;
    if (this.options.localHttpPort() === null) return 'The local listener the camera needs is off (set LENSPIPE_LOCAL_HTTP=1).';
    return null;
  }

  /** Switches the camera on: makes it visible to apps, then starts the helper. */
  async enable(): Promise<void> {
    const reason = this.unavailableReason();
    if (reason) throw new Error(reason);
    this.enabled = true;
    this.quickFailures = 0;
    this.error = null;
    await this.savePreferences();
    await this.launch();
  }

  /** Switches the camera off. It stays listed in apps (showing black) until `uninstall`. */
  async disable(): Promise<void> {
    this.enabled = false;
    await this.savePreferences();
    await this.halt();
    this.phase = 'off';
    this.fps = 0;
    this.inUse = false;
    this.emitChange();
  }

  /** Removes the camera from the system. */
  async uninstall(): Promise<void> {
    await this.disable();
    const paths = this.requirePaths();
    await run(paths.helper, ['uninstall']);
    this.driver = await this.readDriverStatus();
    this.emitChange();
  }

  /** Stops the helper when the server shuts down; the saved choice is left as it was. */
  async shutdown(): Promise<void> {
    this.enabled = false;
    await this.halt();
  }

  private requirePaths(): VcamPaths {
    if (!this.resolved.paths) throw new Error(this.resolved.reason ?? 'The virtual camera is not available.');
    return this.resolved.paths;
  }

  private async readDriverStatus(): Promise<{ installed: boolean; path: string | null }> {
    const paths = this.requirePaths();
    const parsed = JSON.parse(await run(paths.helper, ['status'])) as { installed?: boolean; path?: string | null };
    return { installed: Boolean(parsed.installed), path: parsed.path ?? null };
  }

  /** Registers the driver for this user when it is missing or points somewhere else (the app was moved or updated). */
  private async ensureDriver(paths: VcamPaths): Promise<void> {
    this.driver = await this.readDriverStatus();
    const registered = this.driver.path?.toLowerCase();
    if (this.driver.installed && registered === resolve(paths.driver).toLowerCase()) return;
    await run(paths.helper, ['install', '--driver', paths.driver]);
    this.driver = await this.readDriverStatus();
  }

  private async launch(): Promise<void> {
    if (this.child || this.starting || !this.enabled) return;
    const paths = this.requirePaths();
    const port = this.options.localHttpPort();
    if (port === null) throw new Error('The local listener the camera needs is off.');
    this.starting = true;
    this.phase = 'starting';
    this.emitChange();
    try {
      await this.ensureDriver(paths);
    } catch (error) {
      this.starting = false;
      this.fail(`Could not register the camera: ${messageOf(error)}`);
      return;
    }
    if (!this.enabled) {
      this.starting = false;
      return;
    }

    const child = spawn(
      paths.helper,
      ['run', '--url', `ws://127.0.0.1:${port}/ws/vcam`, '--ffmpeg', paths.ffmpeg, '--driver', paths.driver],
      { stdio: ['pipe', 'pipe', 'pipe'], windowsHide: true },
    );
    this.child = child;
    this.starting = false;
    this.sendAudioCommand();
    const startedAt = Date.now();
    let helperError: string | null = null;

    createInterface({ input: child.stdout! }).on('line', (line) => {
      let message: HelperStatusLine;
      try {
        message = JSON.parse(line) as HelperStatusLine;
      } catch {
        return;
      }
      if (message.type === 'status') {
        this.phase = message.phase ?? this.phase;
        this.fps = message.fps ?? 0;
        this.inUse = Boolean(message.inUse);
        this.audioActive = message.audioDevice ?? null;
        this.error = message.error ?? null;
        this.emitChange();
      } else if (message.type === 'error') {
        helperError = message.message ?? 'The virtual camera stopped.';
      }
    });
    createInterface({ input: child.stderr! }).on('line', (line) => console.log(`[vcam] ${line}`));
    child.stdin!.on('error', () => undefined);
    child.once('error', (error) => {
      helperError = `Cannot start the virtual camera helper: ${error.message}`;
    });
    child.once('exit', (code) => {
      if (this.child !== child) return;
      this.child = null;
      this.fps = 0;
      this.inUse = false;
      this.audioActive = null;
      if (!this.enabled) return;
      if (Date.now() - startedAt >= HEALTHY_RUN_MS) this.quickFailures = 0;
      this.quickFailures++;
      const reason = helperError ?? `The virtual camera helper stopped (code ${code}).`;
      if (this.quickFailures >= MAX_QUICK_FAILURES) {
        this.fail(reason);
        return;
      }
      this.phase = 'starting';
      this.error = reason;
      this.emitChange();
      this.restartTimer = setTimeout(() => {
        this.restartTimer = null;
        void this.launch();
      }, RESTART_DELAY_MS);
    });
  }

  private fail(message: string): void {
    this.enabled = false;
    this.phase = 'error';
    this.error = message;
    this.fps = 0;
    this.inUse = false;
    console.warn(`Virtual camera: ${message}`);
    this.emitChange();
  }

  /** Asks the helper to stop (by closing its input) and kills it when it does not. */
  private async halt(): Promise<void> {
    if (this.restartTimer) {
      clearTimeout(this.restartTimer);
      this.restartTimer = null;
    }
    const child = this.child;
    this.child = null;
    if (!child || child.exitCode !== null) return;
    await new Promise<void>((done) => {
      const timer = setTimeout(() => {
        child.kill();
        done();
      }, STOP_GRACE_MS);
      child.once('exit', () => {
        clearTimeout(timer);
        done();
      });
      child.stdin?.end();
    });
  }

  private emitChange(): void {
    this.emit('change', this.status);
  }

  private async loadPreferences(): Promise<Preferences> {
    try {
      const parsed = JSON.parse(await readFile(this.options.preferencesFile, 'utf8')) as Partial<Preferences>;
      return { enabled: parsed.enabled === true, audio: parsed.audio !== false };
    } catch {
      return { enabled: false, audio: true };
    }
  }

  private async savePreferences(): Promise<void> {
    try {
      await mkdir(dirname(this.options.preferencesFile), { recursive: true });
      await writeFile(this.options.preferencesFile, JSON.stringify({ enabled: this.enabled, audio: this.audioEnabled }));
    } catch (error) {
      console.warn(`Could not save the virtual camera setting: ${messageOf(error)}`);
    }
  }
}

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** Runs a short command and returns what it printed. A non-zero exit rejects with its error line. */
function run(file: string, args: string[]): Promise<string> {
  return new Promise((resolvePromise, reject) => {
    execFile(file, args, { windowsHide: true, timeout: 15_000 }, (error, stdout, stderr) => {
      if (error) {
        const line = stderr.trim().split(/\r?\n/).pop();
        reject(new Error(line || error.message));
        return;
      }
      resolvePromise(stdout.trim().split(/\r?\n/).pop() ?? '');
    });
  });
}
