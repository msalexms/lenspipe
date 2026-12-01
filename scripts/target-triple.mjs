/** The Rust target triple the desktop app is being built for: `--target`, then Tauri's variable, then this machine. */
export function resolveTargetTriple(args = process.argv.slice(2), env = process.env) {
  for (let i = 0; i < args.length; i++) {
    if (args[i] === '--target' && args[i + 1]) return args[i + 1];
    if (args[i].startsWith('--target=')) return args[i].slice('--target='.length);
  }
  if (env.TAURI_ENV_TARGET_TRIPLE) return env.TAURI_ENV_TARGET_TRIPLE;

  const map = {
    'win32:x64': 'x86_64-pc-windows-msvc',
    'win32:arm64': 'aarch64-pc-windows-msvc',
    'darwin:arm64': 'aarch64-apple-darwin',
    'darwin:x64': 'x86_64-apple-darwin',
    'linux:x64': 'x86_64-unknown-linux-gnu',
    'linux:arm64': 'aarch64-unknown-linux-gnu',
  };
  const key = `${process.platform}:${process.arch}`;
  const triple = map[key];
  if (!triple) throw new Error(`Unsupported host platform/arch for the desktop build: ${key}`);
  return triple;
}
