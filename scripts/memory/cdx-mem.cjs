'use strict';
// Requires Node.js 22 or later. No packages, network, or model invocation.
const RUNTIME_BINDING = ''; // RUNTIME_BINDING
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const { spawn } = require('node:child_process');
const net = require('node:net');
const IS_HOOK = process.argv.slice(2).includes('hook');
function fail(message) {
  process.stderr.write(message + '\n');
  if (IS_HOOK) process.stdout.write('{}\n');
  process.exitCode = IS_HOOK ? 0 : 1;
}

function digest(file) {
  const hash = crypto.createHash('sha256');
  const buffer = Buffer.allocUnsafe(65536);
  const fd = fs.openSync(file, 'r');
  try {
    let length;
    while ((length = fs.readSync(fd, buffer, 0, buffer.length, null)) !== 0) hash.update(buffer.subarray(0, length));
    return hash.digest('hex');
  } finally { fs.closeSync(fd); }
}
function verify(file, expected) {
  if (!fs.statSync(file).isFile() || digest(file) !== expected) throw new Error('immutable_runtime_mismatch');
}
const IPC_DOMAIN = Buffer.from('cdx-mem/hook-ipc/v1\0');
const MAX_HOOK_BYTES = 1024 * 1024;
const MAX_META = 32 * 1024;
const MAX_FRAME = MAX_HOOK_BYTES + 1 + MAX_META + 4;
function normalizedFile(value) {
  if (value.startsWith('\\\\?\\UNC\\')) value = '\\\\' + value.slice(8);
  else if (value.startsWith('\\\\?\\')) value = value.slice(4);
  return path.normalize(value);
}
function effective(name) {
  return process.env[name] === undefined ? process.env['CODEX_MEMORY_' + name.slice('CDX_MEM_'.length)] : process.env[name];
}
function hookOptions() {
  return { capture: effective('CDX_MEM_CAPTURE') ?? null, context: effective('CDX_MEM_CONTEXT') ?? null,
    observer: effective('CDX_MEM_OBSERVER') ?? null, trace: effective('CDX_MEM_CAPTURE_TRACE') ?? null };
}
function hookDatabase(home, originalProject) {
  const override = effective('CDX_MEM_DB');
  if (override) return path.resolve(originalProject, override);
  if (process.env.PLUGIN_DATA) return path.resolve(originalProject, process.env.PLUGIN_DATA, 'memory.sqlite3');
  const current = path.join(home, 'memory', 'cdx-mem', 'memory.sqlite3');
  const legacy = path.join(home, 'memory', 'codex-memory', 'memory.sqlite3');
  return !fs.existsSync(current) && fs.existsSync(legacy) ? legacy : current;
}
function hookManifest(meta, home, originalProject) {
  const db = normalizedFile(fs.realpathSync.native(hookDatabase(home, originalProject)));
  const file = db.slice(0, db.length - path.extname(db).length) + '.hook-ipc.json';
  const before = fs.lstatSync(file, { bigint: true });
  if (!before.isFile() || before.isSymbolicLink() || before.size > 16384n ||
      normalizedFile(fs.realpathSync.native(file)) !== file) throw new Error('invalid_hook_endpoint');
  const fd = fs.openSync(file, fs.constants.O_RDONLY);
  let value;
  try {
    const opened = fs.fstatSync(fd, { bigint: true });
    if (!opened.isFile() || opened.dev !== before.dev || opened.ino !== before.ino) throw new Error('hook_endpoint_changed');
    const bytes = Buffer.alloc(16385);
    const length = fs.readSync(fd, bytes, 0, bytes.length, 0);
    const after = fs.fstatSync(fd, { bigint: true });
    if (length > 16384 || after.dev !== before.dev || after.ino !== before.ino || after.size !== before.size ||
        normalizedFile(fs.realpathSync.native(file)) !== file) throw new Error('hook_endpoint_changed');
    value = JSON.parse(bytes.subarray(0, length).toString('utf8'));
  } finally { fs.closeSync(fd); }
  const hex = /^[a-f0-9]+$/;
  if (value.version !== 1 || typeof value.instance !== 'string' || value.instance.length !== 32 || !hex.test(value.instance) ||
      value.pipe !== '\\\\.\\pipe\\cdx-mem-hook-v1-' + value.instance ||
      typeof value.secret !== 'string' || value.secret.length !== 64 || !hex.test(value.secret) ||
      !Number.isInteger(value.pid) || value.pid <= 0 || value.pid > 0xffffffff || !/^\d{1,20}$/.test(value.birth) ||
      value.runtime_sha256 !== meta.sha256 || value.db !== db ||
      value.home !== normalizedFile(fs.realpathSync.native(home)) ||
      JSON.stringify(value.options) !== JSON.stringify(hookOptions())) throw new Error('incompatible_hook_endpoint');
  return value;
}
function frameMac(secret, payload) {
  const length = Buffer.alloc(4); length.writeUInt32LE(payload.length);
  return crypto.createHmac('sha256', secret).update(IPC_DOMAIN).update(length).update(payload).digest();
}
function encodeFrame(secret, meta, body = Buffer.alloc(0)) {
  const json = Buffer.from(JSON.stringify(meta));
  if (json.length > MAX_META || json.length + body.length + 4 > MAX_FRAME) throw new Error('oversized_hook_frame');
  const metaLength = Buffer.alloc(4); metaLength.writeUInt32LE(json.length);
  const payload = Buffer.concat([metaLength, json, body]);
  const length = Buffer.alloc(4); length.writeUInt32LE(payload.length);
  return Buffer.concat([length, payload, frameMac(secret, payload)]);
}
class HookFrames {
  constructor(socket, secret) {
    this.socket = socket; this.secret = secret; this.buffer = Buffer.alloc(0); this.pending = null; this.error = null;
    socket.on('data', bytes => {
      if (this.error) return;
      if (this.buffer.length + bytes.length > 2 * (MAX_FRAME + 36)) return this.abort(new Error('oversized_hook_stream'));
      this.buffer = Buffer.concat([this.buffer, bytes]); this.pump();
    });
    socket.on('error', error => this.abort(error));
    socket.on('close', () => this.abort(new Error('hook_channel_closed')));
  }
  abort(error) {
    if (this.error) return;
    this.error = error; this.buffer = Buffer.alloc(0);
    if (this.pending) { const pending = this.pending; this.pending = null; pending.reject(this.error); }
    this.socket.destroy();
  }
  pump() {
    if (!this.pending || this.buffer.length < 4) return;
    try {
      const length = this.buffer.readUInt32LE(0);
      if (length < 4 || length > MAX_FRAME) throw new Error('invalid_hook_frame');
      if (this.buffer.length < length + 36) return;
      const payload = this.buffer.subarray(4, 4 + length);
      const mac = this.buffer.subarray(4 + length, length + 36);
      if (!crypto.timingSafeEqual(mac, frameMac(this.secret, payload))) throw new Error('hook_channel_authentication');
      const metaLength = payload.readUInt32LE(0);
      if (metaLength > MAX_META || metaLength > payload.length - 4) throw new Error('invalid_hook_frame');
      const result = { meta: JSON.parse(payload.subarray(4, 4 + metaLength).toString('utf8')),
        body: Buffer.from(payload.subarray(4 + metaLength)), mac: Buffer.from(mac) };
      this.buffer = this.buffer.subarray(length + 36);
      const pending = this.pending; this.pending = null; pending.resolve(result);
    } catch (error) { this.abort(error); }
  }
  read() {
    if (this.error) return Promise.reject(this.error);
    return new Promise((resolve, reject) => { this.pending = { resolve, reject }; this.pump(); });
  }
}
function writeSocket(socket, bytes) {
  return new Promise((resolve, reject) => socket.write(bytes, error => error ? reject(error) : resolve()));
}
function readHookInput(timeout) {
  return new Promise((resolve, reject) => {
    const chunks = []; let length = 0;
    function finish(error) {
      clearTimeout(timer);
      process.stdin.removeListener('data', data); process.stdin.removeListener('end', end); process.stdin.removeListener('error', errorHandler);
      process.stdin.pause(); process.stdin.on('error', () => {});
      if (error) reject(error); else resolve(Buffer.concat(chunks, length));
    }
    function data(bytes) {
      const part = bytes.subarray(0, MAX_HOOK_BYTES + 1 - length); chunks.push(part); length += part.length;
      if (length >= MAX_HOOK_BYTES + 1) finish();
    }
    const end = () => finish(); const errorHandler = error => finish(error);
    const timer = setTimeout(() => finish(new Error('hook_input_deadline')), Math.max(1, timeout));
    process.stdin.on('data', data); process.stdin.once('end', end); process.stdin.once('error', errorHandler); process.stdin.resume();
  });
}
async function workerHook(meta, home, originalProject, bootstrap = false) {
  let manifest;
  try { manifest = hookManifest(meta, home, originalProject); } catch { return { handled: false }; }
  const secret = Buffer.from(manifest.secret, 'hex');
  const id = crypto.randomBytes(16).toString('hex'), client = crypto.randomBytes(16).toString('hex');
  const socket = net.createConnection(manifest.pipe); const frames = new HookFrames(socket, secret);
  let expires = Date.now() + 150;
  let deadline = setTimeout(() => socket.destroy(new Error('hook_hello_deadline')), 150);
  let input, inputStarted = false, submitted = false, emitted = false;
  const base = (kind, server) => ({ v: 1, kind, instance: manifest.instance, request_id: id, client_nonce: client, server_nonce: server });
  const valid = (frame, kind, server, extra = []) => {
    const expected = base(kind, server);
    return Object.keys(frame.meta).length === 6 + extra.length &&
      Object.entries(expected).every(([key, value]) => frame.meta[key] === value) && extra.every(key => Object.hasOwn(frame.meta, key));
  };
  try {
    await new Promise((resolve, reject) => { socket.once('connect', resolve); socket.once('error', reject); });
    const hello = { ...base('hello', ''), client_pid: process.pid, scope: originalProject,
      home: normalizedFile(fs.realpathSync.native(home)), options: hookOptions() };
    await writeSocket(socket, encodeFrame(secret, hello));
    const ready = await frames.read();
    const server = ready.meta.server_nonce;
    if (typeof server !== 'string' || !/^[a-f0-9]{32}$/.test(server) || ready.body.length ||
        !valid(ready, ready.meta.kind, server, ['pid', 'birth', 'runtime_sha256']) ||
        !['ready', 'unavailable'].includes(ready.meta.kind) || ready.meta.pid !== manifest.pid ||
        ready.meta.birth !== manifest.birth || ready.meta.runtime_sha256 !== meta.sha256) throw new Error('incompatible_hook_channel');
    if (ready.meta.kind === 'unavailable') return { handled: false };
    clearTimeout(deadline);
    expires = Date.now() + 2000;
    deadline = setTimeout(() => socket.destroy(new Error('hook_channel_deadline')), 2000);
    inputStarted = true;
    input = await readHookInput(expires - Date.now());
    if (socket.destroyed || frames.error) throw new Error('hook_channel_closed_before_submission');
    submitted = true; // A partial write may already have admitted the event: never replay it through CLI.
    await writeSocket(socket, encodeFrame(secret, base(bootstrap ? 'bootstrap' : 'hook', server), input));
    const output = await frames.read();
    if (!valid(output, 'output', server) || (bootstrap && !output.body.equals(Buffer.from('{}\n'))))
      throw new Error('invalid_hook_output');
    const value = JSON.parse(output.body.toString('utf8'));
    if (!value || Array.isArray(value) || typeof value !== 'object' || output.body[output.body.length - 1] !== 10) throw new Error('invalid_hook_output');
    emitted = true;
    await new Promise((resolve, reject) => process.stdout.write(output.body, error => error ? reject(error) : resolve()));
    await writeSocket(socket, encodeFrame(secret, { ...base('ack', server), output_mac: output.mac.toString('hex') }));
    const done = await frames.read();
    if (!valid(done, 'done', server, ['ok']) || done.body.length) throw new Error('hook_channel_not_confirmed');
    await writeSocket(socket, encodeFrame(secret, base('finish', server)));
    if (done.meta.ok !== true) throw new Error('hook_channel_not_confirmed');
    process.exitCode = 0; return { handled: true };
  } catch {
    if (!submitted && (!inputStarted || input !== undefined)) return { handled: false, input };
    if (bootstrap) throw new Error('bootstrap_not_confirmed');
    process.stderr.write('cdx-mem: local hook delivery was not confirmed; original operation continues.\n');
    if (!emitted) process.stdout.write('{}\n');
    process.exitCode = 0; return { handled: true };
  } finally { clearTimeout(deadline); socket.destroy(); }
}
async function main() {
  if (Number(process.versions.node.split('.')[0]) < 22) throw new Error('node_version');
  const originalProject = process.cwd();
  const bin = __dirname;
  const meta = JSON.parse(fs.readFileSync(path.join(bin, 'runtime.json'), 'utf8').replace(/^\uFEFF/, ''));
  const hex = /^[a-f0-9]{64}$/;
  if (meta.schema_version !== 2 || !/^\d+\.\d+\.\d+(?:-[A-Za-z0-9.-]+)?$/.test(meta.version) ||
      !hex.test(meta.sha256) || !hex.test(meta.relay_sha256) || !hex.test(meta.relay_source_sha256) ||
      meta.worker_protocol !== 2 || ![3,4,5,6].includes(meta.memory_schema) || ![1,2].includes(meta.context_schema) || meta.relay_abi !== 1 ||
      meta.relay_file !== 'relay-' + meta.relay_sha256.slice(0, 16) + '.dll' ||
      RUNTIME_BINDING !== meta.version + ':' + meta.sha256 + ':' + meta.relay_sha256) throw new Error('invalid_runtime_metadata');
  const home = path.resolve(process.env.CODEX_HOME || path.join(process.env.USERPROFILE || '', '.codex'));
  if (!process.env.CODEX_HOME && !process.env.USERPROFILE) throw new Error('codex_home_missing');
  process.env.CODEX_HOME = home;
  process.env.PLUGIN_DATA = '';
  const runtimeId = meta.version + '-' + meta.sha256.slice(0, 16);
  const runtimeRoot = path.join(home, 'memory', 'cdx-mem', 'runtimes');
  const runtime = path.join(runtimeRoot, runtimeId);
  const executable = path.join(runtime, 'cdx-mem.exe');
  const relay = path.join(runtime, meta.relay_file);
  const bundled = path.join(bin, 'runtime', runtimeId);
  const bundledExe = path.join(bundled, 'cdx-mem.exe');
  const bundledRelay = path.join(bundled, meta.relay_file);
  // Do not run the external copy when the installed executable has been removed.
  verify(bundledExe, meta.sha256);
  let args = process.argv.slice(2);
  let hookInput, hookAttempted = false;
  const bootstrap = args[0] === 'hook-bootstrap';
  const residentHook = process.platform === 'win32' && args.length === 1 && (args[0] === 'hook' || bootstrap);
  if (residentHook && !fs.existsSync(runtime)) {
    let available = false;
    try { hookManifest(meta, home, originalProject); available = true; } catch {}
    if (available) {
      // A resident worker uses its own already verified image. Validate every
      // bundled payload before sending it an event, and materialize the CLI
      // runtime only if this pre-submission fast path actually needs fallback.
      verify(bundledRelay, meta.relay_sha256);
      // A concurrent MCP launcher may have published the runtime meanwhile.
      // Existing runtimes retain the same corruption/relay-repair checks below.
      if (!fs.existsSync(runtime)) {
        const result = await workerHook(meta, home, originalProject, bootstrap);
        hookAttempted = true;
        if (result.handled) return;
        hookInput = result.input;
      }
    }
  }
  fs.mkdirSync(runtimeRoot, { recursive: true });
  if (!fs.existsSync(runtime)) {
    const stage = fs.mkdtempSync(path.join(runtimeRoot, '.stage-'));
    try {
      verify(bundledRelay, meta.relay_sha256);
      fs.copyFileSync(bundledExe, path.join(stage, 'cdx-mem.exe'), fs.constants.COPYFILE_EXCL);
      fs.copyFileSync(bundledRelay, path.join(stage, meta.relay_file), fs.constants.COPYFILE_EXCL);
      verify(path.join(stage, 'cdx-mem.exe'), meta.sha256);
      verify(path.join(stage, meta.relay_file), meta.relay_sha256);
      try { fs.renameSync(stage, runtime); } catch (error) { if (!fs.existsSync(runtime)) throw error; }
    } finally {
      // stage is generated by mkdtemp directly within the fixed runtime root.
      if (path.dirname(stage) !== runtimeRoot) throw new Error('invalid_stage');
      fs.rmSync(stage, { recursive: true, force: true });
    }
  }
  verify(executable, meta.sha256);
  if (!fs.existsSync(relay)) {
    verify(bundledRelay, meta.relay_sha256);
    const stage = path.join(runtime, '.relay-' + crypto.randomUUID() + '.tmp');
    try {
      fs.copyFileSync(bundledRelay, stage, fs.constants.COPYFILE_EXCL);
      verify(stage, meta.relay_sha256);
      try { fs.linkSync(stage, relay); } catch (error) { if (!fs.existsSync(relay)) throw error; }
    } finally { if (fs.existsSync(stage)) fs.unlinkSync(stage); }
  }
  verify(relay, meta.relay_sha256);
  if (residentHook && !hookAttempted) {
    const result = await workerHook(meta, home, originalProject, bootstrap);
    if (result.handled) return;
    hookInput = result.input;
  }
  if (!args.some(value => value === '--project' || value.startsWith('--project='))) args = ['--project', originalProject, ...args];
  process.chdir(runtime);
  const child = spawn(executable, args, { cwd: runtime, env: process.env,
    stdio: hookInput === undefined ? 'inherit' : ['pipe', 'inherit', 'inherit'], windowsHide: true });
  if (hookInput !== undefined) { child.stdin.on('error', () => {}); child.stdin.end(hookInput); }
  child.on('error', () => { fail('cdx-mem bootstrap could not start its local runtime.'); });
  child.on('exit', (code, signal) => { process.exitCode = code === null ? 1 : code; });
  for (const signal of ['SIGINT', 'SIGTERM']) process.on(signal, () => { if (!child.killed) child.kill(signal); });
}
main().catch(error => {
  if (error.code === 'ENOENT' && path.basename(error.path || '') === 'cdx-mem.exe') {
    fail('cdx-mem.exe missing. Check the installation and Windows Security protection history.');
  } else {
    fail('cdx-mem bootstrap could not verify its local runtime.');
  }
});
