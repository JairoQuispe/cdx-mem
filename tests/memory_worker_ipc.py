"""Exercise the Windows resident hook channel with synthetic, owned data.

The launcher, package hashes and worker are real. The epoch/owner edits below
are labelled SQL fixtures, not claims of native maintenance or purge coverage.
This functional suite does not replace the complete native hook latency gate.
"""

import argparse
from contextlib import closing
import ctypes
from ctypes import wintypes
from hashlib import sha256
import hmac
import json
import os
from pathlib import Path
import shutil
import sqlite3
import struct
import subprocess
import tempfile
import threading
import time
import uuid

from memory_e2e import safe_mock_environment
from memory_lifecycle_e2e import ProcessIdentity
from memory_protocol import DEFAULT_BINARY, ROOT, initialize_project, require
from memory_worker import wait_until, worker_state


DOMAIN = b"cdx-mem/hook-ipc/v1\0"
MAX_FRAME = 1024 * 1024 + 32773
UNCONFIRMED = b"cdx-mem: local hook delivery was not confirmed; original operation continues.\n"
CLIENT_SELFTEST = r"""
const fs=require('node:fs'),crypto=require('node:crypto'),path=require('node:path');
const assert=require('node:assert/strict'),{EventEmitter}=require('node:events');
const source=fs.readFileSync(process.argv[1],'utf8');
const begin=source.indexOf('const IPC_DOMAIN ='),end=source.indexOf('function writeSocket(');
assert(begin>=0&&end>begin);
const {HookFrames,encodeFrame,MAX_FRAME}=new Function('crypto','fs','path',
  source.slice(begin,end)+';return {HookFrames,encodeFrame,MAX_FRAME};')(crypto,fs,path);
class Peer extends EventEmitter {
  constructor(){super();this.destroyed=false;}
  destroy(){if(!this.destroyed){this.destroyed=true;this.emit('close');}}
}
const key=Buffer.alloc(32,0x7b);
async function run(){
  let peer=new Peer(),frames=new HookFrames(peer,key);
  peer.emit('data',Buffer.alloc(2*(MAX_FRAME+36)+1));
  const error=frames.error;
  assert(peer.destroyed&&error&&frames.buffer.length===0&&frames.pending===null);
  for(let i=0;i<16;i++)peer.emit('data',Buffer.alloc(65536));
  frames.abort(new Error('second'));
  assert(frames.error===error&&frames.buffer.length===0);
  await assert.rejects(frames.read(),value=>value===error);

  peer=new Peer();frames=new HookFrames(peer,key);
  let pending=frames.read(),wire=encodeFrame(key,{kind:'output'},Buffer.from('{}\n'));
  wire[wire.length-1]^=1;peer.emit('data',wire);
  await assert.rejects(pending,/authentication/);
  assert(peer.destroyed&&frames.pending===null&&frames.buffer.length===0);

  peer=new Peer();frames=new HookFrames(peer,key);pending=frames.read();
  wire=Buffer.alloc(4);wire.writeUInt32LE(MAX_FRAME+1);peer.emit('data',wire);
  await assert.rejects(pending,/invalid_hook_frame/);
  assert(peer.destroyed&&frames.buffer.length===0);

  peer=new Peer();frames=new HookFrames(peer,key);pending=frames.read();
  wire=encodeFrame(key,{kind:'output'},Buffer.from('{}\n'));
  for(let offset=0;offset<wire.length;offset+=7)peer.emit('data',wire.subarray(offset,offset+7));
  const valid=await pending;
  assert.deepEqual(valid.meta,{kind:'output'});assert.equal(valid.body.toString(),'{}\n');
  assert(!peer.destroyed&&frames.buffer.length===0);peer.destroy();

  peer=new Peer();frames=new HookFrames(peer,key);pending=frames.read();
  peer.emit('data',wire.subarray(0,12));peer.destroy();
  await assert.rejects(pending,/hook_channel_closed/);
  assert(frames.pending===null&&frames.buffer.length===0);

  const clientEnd=source.indexOf('async function main()');assert(clientEnd>end);
  const factory=new Function('crypto','fs','path','net','process',source.slice(begin,clientEnd)+
    ';hookManifest=()=>process.fixtureManifest;return {workerHook};');
  const states=[];
  for(const mode of ['hello_stall','ready_bad_mac','event_eof','output_bad_mac',
                     'stdout_error','done_bad_mac','complete','bootstrap_lost','bootstrap_context']){
    const input=Buffer.from('{"hook_event_name":"SessionStart","session_id":"fixture"}');
    const sent=[],writes=[],errors=[];let hello,events=0;
    const {Readable}=require('node:stream');
    const fixtureProcess={pid:process.pid,env:{CDX_MEM_CAPTURE:'1',CDX_MEM_CONTEXT:'1',CDX_MEM_OBSERVER:'0'},
      fixtureManifest:{pipe:'fixture-only',secret:key.toString('hex'),instance:'1'.repeat(32),
        pid:process.pid,birth:'1',runtime_sha256:'4'.repeat(64)},stdin:Readable.from([input]),
      stdout:{write(bytes,callback){writes.push(Buffer.from(bytes));
        queueMicrotask(()=>{if(callback)callback(mode==='stdout_error'?new Error('Fixture stdout failure'):null);});return true;}},
      stderr:{write(bytes){errors.push(String(bytes));return true;}}};
    class Socket extends Peer {
      write(bytes,callback){
        if(this.destroyed){queueMicrotask(()=>callback(new Error('Fixture closed')));return false;}
        const size=bytes.readUInt32LE(4),metadata=JSON.parse(bytes.subarray(8,8+size));
        sent.push(metadata.kind);if(metadata.kind==='hello')hello=metadata;
        const reply=(kind,extra={})=>({v:1,kind,instance:hello.instance,request_id:hello.request_id,
          client_nonce:hello.client_nonce,server_nonce:'3'.repeat(32),...extra});
        const emit=(kind,body=Buffer.alloc(0),extra={},bad=false)=>{
          const frame=encodeFrame(key,reply(kind,extra),body);if(bad)frame[frame.length-1]^=1;
          queueMicrotask(()=>this.emit('data',frame));
        };
        queueMicrotask(()=>{
          callback(null);
          if(metadata.kind==='hello'&&mode!=='hello_stall')emit('ready',Buffer.alloc(0),
            {pid:process.pid,birth:'1',runtime_sha256:'4'.repeat(64)},mode==='ready_bad_mac');
          if(metadata.kind==='bootstrap'){
            if(mode==='bootstrap_lost')queueMicrotask(()=>this.destroy());
            else emit('output',Buffer.from('{"unexpected":"context"}\n'));
          }
          if(metadata.kind==='hook'){
            events++;assert(bytes.subarray(8+size,bytes.length-32).equals(input));
            if(mode==='event_eof')queueMicrotask(()=>this.destroy());
            else emit('output',Buffer.from('{"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"fixture"}}\n'),{},mode==='output_bad_mac');
          }
          if(metadata.kind==='ack')emit('done',Buffer.alloc(0),{ok:true},mode==='done_bad_mac');
        });
        return true;
      }
    }
    const socket=new Socket();
    const fakeNet={createConnection(){setImmediate(()=>socket.emit('connect'));return socket;}};
    const fakeFs={realpathSync:{native:value=>value}};
    const {workerHook}=factory(crypto,fakeFs,path,fakeNet,fixtureProcess);
    if(mode.startsWith('bootstrap_')){
      await assert.rejects(workerHook({sha256:'4'.repeat(64)},'fixture-home','fixture-project',true),/bootstrap_not_confirmed/);
      assert.deepEqual(sent,['hello','bootstrap']);assert.equal(writes.length,0);
      assert(socket.destroyed);fixtureProcess.stdin.destroy();
      states.push({case:mode,events_sent:events});continue;
    }
    const started=Date.now(),result=await workerHook({sha256:'4'.repeat(64)},'fixture-home','fixture-project');
    fixtureProcess.stdin.destroy();
    if(mode==='hello_stall'||mode==='ready_bad_mac'){
      assert.equal(result.handled,false);assert.equal(events,0);assert.deepEqual(sent,['hello']);
      assert.equal(writes.length,0);assert.equal(errors.length,0);
      if(mode==='hello_stall')assert(Date.now()-started<2000);
    }else{
      assert.equal(result.handled,true);assert.equal(events,1);assert.equal(writes.length,1);
      if(mode==='complete'){assert.deepEqual(sent,['hello','hook','ack','finish']);assert.equal(errors.length,0);}
      else{
        assert.equal(errors.join(''),'cdx-mem: local hook delivery was not confirmed; original operation continues.\n');
        assert(!sent.includes('finish'));
        if(mode!=='done_bad_mac')assert(!sent.includes('ack'));
      }
    }
    assert(socket.destroyed);states.push({case:mode,handled:result.handled,events_sent:events});
  }
  process.stdout.write(JSON.stringify({passed:true,checks:14,fixture_only:true,client_states:states}));
}
run().catch(error=>{console.error(error.message);process.exitCode=1;});
"""


def encode_frame(key, metadata, body=b"", bad_mac=False):
    encoded = json.dumps(metadata, separators=(",", ":")).encode()
    payload = struct.pack("<I", len(encoded)) + encoded + body
    size = struct.pack("<I", len(payload))
    mac = hmac.digest(key, DOMAIN + size + payload, "sha256")
    return size + payload + (bytes(32) if bad_mac else mac)


class Pipe:
    """Bounded reads from one fixture endpoint; no process termination rights."""

    def __init__(self, manifest):
        import msvcrt
        self.kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        self.kernel.CreateFileW.argtypes = (wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, ctypes.c_void_p,
                                           wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE)
        self.kernel.CreateFileW.restype = wintypes.HANDLE
        self.kernel.CloseHandle.argtypes = (wintypes.HANDLE,)
        deadline = time.monotonic() + 3
        while True:
            handle = self.kernel.CreateFileW(manifest["pipe"], 0xc0000000, 0, None, 3, 0, None)
            if handle != ctypes.c_void_p(-1).value:
                break
            error = ctypes.get_last_error()
            if error != 231 or time.monotonic() >= deadline:
                raise ctypes.WinError(error)
            time.sleep(.001)
        try:
            descriptor = msvcrt.open_osfhandle(handle, os.O_RDWR | os.O_BINARY)
        except BaseException:
            self.kernel.CloseHandle(handle)
            raise
        try:
            self.file = os.fdopen(descriptor, "r+b", buffering=0)
        except BaseException:
            os.close(descriptor)
            raise
        self.handle = msvcrt.get_osfhandle(self.file.fileno())
        self.key = bytes.fromhex(manifest["secret"])
        self.kernel.PeekNamedPipe.argtypes = (
            wintypes.HANDLE, ctypes.c_void_p, wintypes.DWORD, ctypes.c_void_p,
            ctypes.POINTER(wintypes.DWORD), ctypes.c_void_p)

    def close(self):
        self.file.close()

    def exact(self, count, deadline):
        result = bytearray()
        while len(result) < count:
            available = wintypes.DWORD()
            if not self.kernel.PeekNamedPipe(self.handle, None, 0, None, ctypes.byref(available), None):
                raise BrokenPipeError("Fixture hook channel disconnected")
            if available.value:
                part = self.file.read(min(count - len(result), available.value))
                require(part, "Fixture hook channel reached EOF")
                result.extend(part)
            else:
                require(time.monotonic() < deadline, "Fixture hook channel deadline")
                time.sleep(.001)
        return bytes(result)

    def receive(self):
        deadline = time.monotonic() + 3
        size = self.exact(4, deadline)
        length = struct.unpack("<I", size)[0]
        require(4 <= length <= MAX_FRAME, "Hook frame bound")
        payload, mac = self.exact(length, deadline), self.exact(32, deadline)
        require(hmac.compare_digest(mac, hmac.digest(self.key, DOMAIN + size + payload, "sha256")),
                "Hook response authentication")
        length = struct.unpack("<I", payload[:4])[0]
        require(length <= 32768 and length <= len(payload) - 4, "Hook metadata bound")
        return json.loads(payload[4:4 + length]), payload[4 + length:], mac

    def send(self, metadata, body=b"", bad_mac=False):
        self.file.write(encode_frame(self.key, metadata, body, bad_mac))


class Exchange:
    def __init__(self, fixture):
        self.fixture = fixture
        self.pipe = Pipe(fixture.manifest())
        self.request = uuid.uuid4().hex
        self.client = uuid.uuid4().hex
        self.server = ""
        hello = {**self.meta("hello"), "client_pid": os.getpid(), "scope": str(fixture.project),
                 "home": str(Path(fixture.env["CODEX_HOME"]).resolve()),
                 "options": {"capture": "1", "context": "1", "observer": "0", "trace": None}}
        try:
            self.pipe.send(hello)
            ready, body, _ = self.pipe.receive()
            self.server = ready["server_nonce"]
            require(ready == {**self.meta("ready"), "pid": fixture.identity.record["pid"],
                              "birth": str(fixture.identity.record["birth"]),
                              "runtime_sha256": fixture.digest} and not body, "Authenticated READY identity")
        except BaseException:
            self.close()
            raise

    def meta(self, kind):
        return {"v": 1, "kind": kind, "instance": self.fixture.manifest()["instance"],
                "request_id": self.request, "client_nonce": self.client, "server_nonce": self.server}

    def close(self):
        self.pipe.close()

    def event(self, session):
        event = {"hook_event_name": "SessionStart", "source": "startup", "session_id": session,
                 "cwd": str(self.fixture.project)}
        self.pipe.send(self.meta("hook"), json.dumps(event).encode())
        output, body, mac = self.pipe.receive()
        require(output == self.meta("output"), "Authenticated OUTPUT binding")
        return json.loads(body), mac

    def acknowledge(self, mac):
        self.pipe.send({**self.meta("ack"), "output_mac": mac.hex()})
        done, body, _ = self.pipe.receive()
        require(done.keys() == (self.meta("done") | {"ok": True}).keys() and
                all(done[key] == value for key, value in self.meta("done").items()) and not body,
                "Authenticated DONE binding")
        self.pipe.send(self.meta("finish"))
        return done["ok"]


def failure_details(error):
    return {"type": type(error).__name__, "message": str(error),
            "errno": getattr(error, "errno", None), "winerror": getattr(error, "winerror", None)}


def read_manifest_when_available(endpoint, unavailable=None):
    try:
        return json.loads(endpoint.read_text(encoding="utf-8"))
    except (FileNotFoundError, PermissionError) as error:
        if unavailable is not None:
            unavailable[:] = [failure_details(error)]
        return None


def manifest_reader_selfcheck(base):
    """Use an owned exclusive Windows handle, without a worker or IPC request."""
    endpoint = base / "manifest-reader-selfcheck.json"
    require(read_manifest_when_available(endpoint) is None, "Missing manifest was treated as ready")
    endpoint.write_text('{"ready":true}', encoding="utf-8")
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.CreateFileW.argtypes = (wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, ctypes.c_void_p,
                                   wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE)
    kernel.CreateFileW.restype = wintypes.HANDLE
    kernel.CloseHandle.argtypes = (wintypes.HANDLE,)
    unavailable = []
    try:
        handle = kernel.CreateFileW(str(endpoint), 0x80000000, 0, None, 3, 0, None)
        require(handle != ctypes.c_void_p(-1).value, "Cannot acquire own exclusive selfcheck handle")
        try:
            require(read_manifest_when_available(endpoint, unavailable) is None and
                    unavailable[0]["type"] == "PermissionError", "Exclusive manifest read was not held pending")
        finally:
            kernel.CloseHandle(handle)
        require(read_manifest_when_available(endpoint) == {"ready": True}, "Released manifest did not become ready")
        endpoint.write_text("invalid JSON", encoding="utf-8")
        try:
            read_manifest_when_available(endpoint)
        except json.JSONDecodeError:
            pass
        else:
            raise AssertionError("Invalid manifest JSON was treated as not ready")
        return {"passed": True, "checks": 4, "exclusive_read_error": unavailable[0], "worker_processes": 0}
    finally:
        endpoint.unlink()


class Fixture:
    def __init__(self, binary, package, base):
        self.binary, self.base = binary, base
        self.digest = sha256(binary.read_bytes()).hexdigest()
        self.env = safe_mock_environment(base, 1)
        self.db, self.project = base / "memory.sqlite3", base / "project"
        self.env.update(CDX_MEM_DB=str(self.db), CDX_MEM_CAPTURE="1", CDX_MEM_CONTEXT="1",
                        CDX_MEM_OBSERVER="0", GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
        initialize_project(self.project)
        (self.project / ".codex").mkdir()
        self.policy = {"capture": {"enabled": True}, "context": {"enabled": True},
                       "observer": {"enabled": False}, "codebase": {"enabled": False}}
        self.write_policy()
        self.package = base / "package"
        shutil.copytree(package, self.package)
        self.metadata = json.loads((self.package / "bin/runtime.json").read_text())
        self.runtime_id = self.metadata["version"] + "-" + self.digest[:16]
        self.runtime = Path(self.env["CODEX_HOME"]) / "memory/cdx-mem/runtimes" / self.runtime_id
        self.spawn_log = base / "native-spawn.jsonl"
        self.preload = base / "record-spawn.cjs"
        self.preload.write_text(
            "const fs=require('node:fs'),cp=require('node:child_process'),original=cp.spawn;"
            "cp.spawn=function(...args){fs.appendFileSync(process.env.CDX_IPC_TEST_SPAWN,"
            "JSON.stringify({file:args[0]})+'\\n');"
            "if(process.env.CDX_IPC_TEST_FORBID==='1')throw new Error('Unexpected native fallback');"
            "return original(...args);};", encoding="utf-8")
        self.identity = None

    def write_policy(self):
        (self.project / ".codex/memory.json").write_text(json.dumps(self.policy), encoding="utf-8")

    def cli(self, *arguments, data=None):
        result = subprocess.run([str(self.binary), "--db", str(self.db), "--project", str(self.project),
                                 *arguments], cwd=self.project, env=self.env, capture_output=True,
                                input=json.dumps(data).encode() if data is not None else None, timeout=30)
        require(result.returncode == 0, "Fixture command failed: " + result.stderr.decode("utf-8", "replace"))
        return json.loads(result.stdout)

    def start(self):
        self.cli("worker", "stop")
        self.memory = self.cli("save", data={"kind": "decision", "title": "Resident hook fixture",
            "text": "Decidimos conservar IPC_RESIDENT_AMBAR para esta fixture."})["memory"]
        worker = worker_state(self.cli("worker", "start"))
        require(worker["running"], "Fixture worker did not start")
        self.identity = ProcessIdentity(worker["worker"], self.binary)
        self.manifest()

    def manifest(self):
        endpoint = self.db.with_suffix(".hook-ipc.json")
        unavailable = []
        try:
            value = wait_until(lambda: read_manifest_when_available(endpoint, unavailable),
                               "Fixture endpoint publication", seconds=10)
        except AssertionError as error:
            if unavailable:
                error.errno = unavailable[0]["errno"]
                error.winerror = unavailable[0]["winerror"]
            raise
        require(value["runtime_sha256"] == self.digest and value["pid"] == self.identity.record["pid"] and
                value["birth"] == str(self.identity.record["birth"]), "Fixture endpoint owner differs")
        return value

    def node(self, event, unconfirmed=False, fallback=False, extra_env=None, expected_stderr=None, bootstrap=False):
        node = shutil.which("node")
        require(node, "Node.js is required")
        env = {**self.env, "NODE_OPTIONS": "--require " + json.dumps(str(self.preload)),
               "CDX_IPC_TEST_SPAWN": str(self.spawn_log), "CDX_IPC_TEST_FORBID": "0" if fallback else "1",
               **(extra_env or {})}
        before = self.spawn_log.read_text().splitlines() if self.spawn_log.exists() else []
        started = time.perf_counter_ns()
        action = "hook-bootstrap" if bootstrap else "hook"
        result = subprocess.run([node, str(self.package / "bin/cdx-mem.cjs"), action], cwd=self.project,
                                env=env, capture_output=True,
                                input=json.dumps({**event, "cwd": str(self.project)}).encode(), timeout=10)
        elapsed = (time.perf_counter_ns() - started) / 1e6
        expected = expected_stderr if expected_stderr is not None else (UNCONFIRMED if unconfirmed else b"")
        require(result.returncode == 0 and result.stderr == expected,
                "Launcher failed: " + result.stderr.decode("utf-8", "replace"))
        after = self.spawn_log.read_text().splitlines() if self.spawn_log.exists() else []
        require(len(after) - len(before) == int(fallback), "Unexpected CLI fallback count")
        return json.loads(result.stdout), round(elapsed, 3)

    def scalar(self, sql, params=()):
        with closing(sqlite3.connect(self.db, timeout=3)) as conn:
            return conn.execute(sql, params).fetchone()[0]

    def cleanup(self):
        try:
            state = worker_state(self.cli("worker", "stop"))
            exited = self.identity is None or not self.identity.alive()
            result = {"running": state["running"], "lock_held": state["lock_held"],
                      "original_worker_exited": exited,
                      "manifest_removed": not self.db.with_suffix(".hook-ipc.json").exists()}
            require(not result["running"] and not result["lock_held"] and exited and result["manifest_removed"],
                    "Fixture worker or endpoint leaked")
            return result
        finally:
            if self.identity:
                self.identity.close()


def access_boundary(fixture, report):
    """Inspect each private DACL, then deny an anonymous test-thread identity."""
    import msvcrt
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    security = ctypes.WinDLL("advapi32", use_last_error=True)
    pointer = ctypes.c_void_p
    kernel.GetCurrentProcess.restype = wintypes.HANDLE
    kernel.GetCurrentThread.restype = wintypes.HANDLE
    kernel.CloseHandle.argtypes = (wintypes.HANDLE,)
    kernel.LocalFree.argtypes = (pointer,)
    kernel.LocalFree.restype = pointer
    kernel.CreateFileW.argtypes = (wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, pointer,
                                   wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE)
    kernel.CreateFileW.restype = wintypes.HANDLE
    security.OpenProcessToken.argtypes = (wintypes.HANDLE, wintypes.DWORD, ctypes.POINTER(wintypes.HANDLE))
    security.GetTokenInformation.argtypes = (wintypes.HANDLE, wintypes.DWORD, pointer, wintypes.DWORD,
                                            ctypes.POINTER(wintypes.DWORD))
    security.ConvertSidToStringSidW.argtypes = (pointer, ctypes.POINTER(pointer))
    security.GetSecurityInfo.argtypes = (wintypes.HANDLE, wintypes.DWORD, wintypes.DWORD,
        ctypes.POINTER(pointer), pointer, ctypes.POINTER(pointer), pointer, ctypes.POINTER(pointer))
    security.GetSecurityInfo.restype = wintypes.DWORD
    security.GetSecurityDescriptorControl.argtypes = (pointer, ctypes.POINTER(wintypes.WORD),
                                                      ctypes.POINTER(wintypes.DWORD))
    security.GetAclInformation.argtypes = (pointer, pointer, wintypes.DWORD, wintypes.DWORD)
    security.GetAce.argtypes = (pointer, wintypes.DWORD, ctypes.POINTER(pointer))
    security.ImpersonateAnonymousToken.argtypes = (wintypes.HANDLE,)
    security.RevertToSelf.argtypes = ()
    invalid_handle = ctypes.c_void_p(-1).value

    def sid_text(sid):
        text = pointer()
        require(security.ConvertSidToStringSidW(sid, ctypes.byref(text)), "Cannot inspect fixture SID")
        try:
            return ctypes.wstring_at(text.value)
        finally:
            kernel.LocalFree(text)

    token = wintypes.HANDLE()
    require(security.OpenProcessToken(kernel.GetCurrentProcess(), 8, ctypes.byref(token)), "Cannot inspect test SID")
    try:
        needed = wintypes.DWORD()
        security.GetTokenInformation(token, 1, None, 0, ctypes.byref(needed))
        require(0 < needed.value < 65536, "Test SID bound")
        buffer = ctypes.create_string_buffer(needed.value)
        require(security.GetTokenInformation(token, 1, buffer, needed, ctypes.byref(needed)), "Cannot read test SID")
        own_sid = sid_text(ctypes.cast(buffer, ctypes.POINTER(pointer)).contents.value)
    finally:
        kernel.CloseHandle(token)

    class AclSize(ctypes.Structure):
        _fields_ = [("count", wintypes.DWORD), ("used", wintypes.DWORD), ("free", wintypes.DWORD)]

    def inspect(handle):
        owner, acl, descriptor = pointer(), pointer(), pointer()
        require(security.GetSecurityInfo(handle, 1, 5, ctypes.byref(owner), None, ctypes.byref(acl), None,
                                         ctypes.byref(descriptor)) == 0, "Cannot inspect fixture private DACL")
        try:
            flags, revision, size = wintypes.WORD(), wintypes.DWORD(), AclSize()
            require(security.GetSecurityDescriptorControl(descriptor, ctypes.byref(flags), ctypes.byref(revision)),
                    "Cannot inspect DACL protection")
            require(acl.value and security.GetAclInformation(acl, ctypes.byref(size), ctypes.sizeof(size), 2),
                    "Cannot inspect DACL entries")
            require(flags.value & 0x1000 and size.count == 1 and sid_text(owner) == own_sid,
                    "Fixture DACL is inherited, broad or owned by another SID")
            ace = pointer()
            require(security.GetAce(acl, 0, ctypes.byref(ace)), "Cannot inspect owner ACE")
            header = (ctypes.c_ubyte * 8).from_address(ace.value)
            require(header[0] == 0 and header[1] == 0 and sid_text(ace.value + 8) == own_sid,
                    "Fixture ACE grants another SID or inherits rights")
            return {"protected": True, "ace_count": 1, "owner_sid_only": True, "inherited_aces": 0}
        finally:
            kernel.LocalFree(descriptor)

    manifest = fixture.manifest()
    endpoint = fixture.db.with_suffix(".hook-ipc.json")
    file = kernel.CreateFileW(str(endpoint), 0x20000, 7, None, 3, 0x200000, None)
    require(file != invalid_handle, "Cannot open own manifest ACL")
    try:
        manifest_acl = inspect(file)
    finally:
        kernel.CloseHandle(file)
    with closing(Pipe(manifest)) as pipe:
        pipe_acl = inspect(msvcrt.get_osfhandle(pipe.file.fileno()))

    result = {}

    def anonymous_probe():
        impersonated = bool(security.ImpersonateAnonymousToken(kernel.GetCurrentThread()))
        if not impersonated:
            result.update(supported=False, limitation="Anonymous impersonation unavailable on this host",
                          winerror=ctypes.get_last_error())
            return
        try:
            result["supported"] = True
            for label, path, access, share in (("manifest", str(endpoint), 0x80000000, 7),
                                               ("pipe", manifest["pipe"], 0xc0000000, 0)):
                handle = kernel.CreateFileW(path, access, share, None, 3, 0, None)
                error = ctypes.get_last_error()
                if handle != invalid_handle:
                    kernel.CloseHandle(handle)
                result[label] = {"opened": handle != invalid_handle, "winerror": error}
        finally:
            result["reverted"] = bool(security.RevertToSelf())

    before = fixture.scalar("SELECT COUNT(*) FROM capture_events")
    thread = threading.Thread(target=anonymous_probe, name="own-ipc-anonymous-test", daemon=True)
    thread.start()
    thread.join(5)
    require(not thread.is_alive(), "Anonymous test-thread did not return")
    if result.get("supported"):
        require(result.get("reverted") and all(not result[name]["opened"] and result[name]["winerror"] == 5
                for name in ("manifest", "pipe")), "Anonymous identity was not denied both private resources")
    else:
        require(result.get("supported") is False, "Anonymous test-thread failed unexpectedly")
    require(fixture.identity.alive() and fixture.scalar("SELECT COUNT(*) FROM capture_events") == before,
            "Access probe changed worker identity or captured data")
    report["access_boundary"] = {"manifest_dacl": manifest_acl, "pipe_dacl": pipe_acl,
                                 "anonymous": result, "new_capture_rows": 0, "same_worker": True}


def resident_and_ack(fixture, report):
    require(not fixture.runtime.exists(), "Functional fixture prewarmed the external runtime")
    manifest = fixture.manifest()
    with closing(Pipe(manifest)) as pipe:
        pipe.send({"v": 1, "kind": "hello"}, bad_mac=True)
        try:
            pipe.exact(1, time.monotonic() + 3)
            raise AssertionError("Bad HELLO connection remained readable")
        except BrokenPipeError:
            pass
    report["bad_hello_closed"] = True
    with closing(Pipe(manifest)) as pipe:
        pipe.file.write(struct.pack("<I", MAX_FRAME + 1))
        try:
            pipe.exact(1, time.monotonic() + 3)
            raise AssertionError("Oversized frame connection remained readable")
        except BrokenPipeError:
            pass
    with closing(Exchange(fixture)) as exchange:
        request = exchange.meta("hook")
        request["server_nonce"] = "0" * 32
        exchange.pipe.send(request, b"{}")
        try:
            exchange.pipe.exact(1, time.monotonic() + 3)
            raise AssertionError("Wrong server nonce connection remained readable")
        except BrokenPipeError:
            pass
    report["oversized_frame_closed"] = True
    report["wrong_nonce_closed"] = True
    report["resident_samples"] = []
    for index in range(3):
        value, elapsed = fixture.node({"hook_event_name": "SessionStart", "source": "startup",
                                       "session_id": "resident-" + str(index)})
        require(value.get("hookSpecificOutput", {}).get("additionalContext"), "Resident context missing")
        require(fixture.identity.alive(), "Resident worker identity changed")
        require(not fixture.runtime.exists(), "Resident-only hook materialized an unused runtime")
        report["resident_samples"].append({"node_elapsed_ms": elapsed, "same_worker": True})
    require(fixture.scalar("SELECT COUNT(*) FROM capture_events") == 3, "Bad HELLO persisted data or event lost")
    require(fixture.scalar("SELECT COUNT(*) FROM context_deliveries") == 3, "Resident deliveries missing")
    with closing(Exchange(fixture)) as exchange:
        output, _ = exchange.event("lost-ack")
        require(output.get("hookSpecificOutput", {}).get("additionalContext"), "ACK fixture context missing")
        # Close before ACK. Capture is durable but the delivery ledger must roll back.
    def ledger_released():
        try:
            with closing(sqlite3.connect(fixture.db, timeout=.05)) as conn, conn:
                conn.execute("BEGIN IMMEDIATE")
                return conn.execute("SELECT COUNT(*) FROM capture_events WHERE session_id='lost-ack'").fetchone()[0] == 1 and \
                    conn.execute("SELECT COUNT(*) FROM context_deliveries WHERE session_id='lost-ack'").fetchone()[0] == 0
        except sqlite3.OperationalError:
            return False
    wait_until(ledger_released, "Missing ACK rollback", seconds=5)
    # The peer may retain its connection until the bounded completion deadline.
    # While that connection drains, the production launcher may safely fall back.
    # Wait for admission availability before requiring the next IPC-only request.
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.WaitNamedPipeW.argtypes = (wintypes.LPCWSTR, wintypes.DWORD)
    recovery = time.perf_counter_ns()
    require(kernel.WaitNamedPipeW(fixture.manifest()["pipe"], 3000), "Listener did not recover after missing ACK")
    recovery_ms = round((time.perf_counter_ns() - recovery) / 1e6, 3)
    value, _ = fixture.node({"hook_event_name": "SessionStart", "source": "startup", "session_id": "after-lost-ack"})
    require(value.get("hookSpecificOutput", {}).get("additionalContext"), "Listener failed after missing ACK")
    report["lost_ack"] = {"capture_rows": 1, "delivery_rows": 0, "listener_reused": True,
                           "listener_recovery_wait_ms": recovery_ms, "availability_wait_bound_ms": 3000}
    report["resident_runtime_materialized"] = fixture.runtime.exists()


def tamper_payloads(fixture, report, cached):
    directory = fixture.runtime if cached else fixture.package / "bin/runtime" / fixture.runtime_id
    section = "cached" if cached else "bundled"
    rows = {}
    for label, file in (("exe", directory / "cdx-mem.exe"),
                        ("relay", directory / fixture.metadata["relay_file"])):
        require(file.resolve().is_relative_to(fixture.base.resolve()), "Payload tamper escaped own fixture")
        before = fixture.scalar("SELECT COUNT(*) FROM capture_events")
        with file.open("r+b") as stream:
            original = stream.read(1)
            require(original, "Empty payload fixture")
            stream.seek(0)
            stream.write(bytes([original[0] ^ 1]))
            stream.flush()
            try:
                value, _ = fixture.node({"hook_event_name": "SessionStart", "source": "startup",
                                          "session_id": "tamper-" + section + "-" + label},
                                         expected_stderr=b"cdx-mem bootstrap could not verify its local runtime.\n")
                require(value == {} and fixture.scalar("SELECT COUNT(*) FROM capture_events") == before and
                        fixture.identity.alive(), "Corrupted payload admitted data or replaced its worker")
                rows[label] = {"refused": True, "new_capture_rows": 0, "native_spawns": 0}
            finally:
                stream.seek(0)
                stream.write(original)
                stream.flush()
    report[section + "_integrity"] = rows


def option_fallback(fixture, report):
    output, _ = fixture.node({"hook_event_name": "SessionStart", "source": "startup",
                              "session_id": "option-mismatch"}, fallback=True, extra_env={"CDX_MEM_CONTEXT": "0"})
    require(output == {} and fixture.identity.alive(), "Option mismatch used stale worker options")
    require(fixture.scalar("SELECT COUNT(*) FROM capture_events WHERE session_id='option-mismatch'") == 1,
            "Option fallback omitted or duplicated capture")
    report["option_mismatch"] = {"native_spawns": 1, "capture_rows": 1, "output_empty": True,
                                 "original_worker_alive": True}


def owner_fence(fixture, report):
    original = None
    before = fixture.scalar("SELECT COUNT(*) FROM capture_events")
    generation = fixture.scalar("SELECT generation FROM lifecycle_meta WHERE id=1")
    try:
        with closing(Exchange(fixture)) as exchange:
            with closing(sqlite3.connect(fixture.db)) as conn, conn:
                original = conn.execute("SELECT runtime_version FROM lifecycle_worker WHERE pid=?",
                                        (fixture.identity.record["pid"],)).fetchone()[0]
                conn.execute("UPDATE lifecycle_worker SET runtime_version='invalid-owned-fixture' WHERE pid=?",
                             (fixture.identity.record["pid"],))
            output, mac = exchange.event("changed-owner")
            require(output == {} and not exchange.acknowledge(mac), "Changed owner confirmed output")
        require(fixture.scalar("SELECT COUNT(*) FROM capture_events") == before, "Changed owner admitted capture")
        require(fixture.scalar("SELECT generation FROM lifecycle_meta WHERE id=1") == generation,
                "Owner fixture accidentally advanced generation")
        report["owner_fence"] = {"same_generation": True, "new_capture_rows": 0, "done_ok": False,
                                 "fixture": "Only own SQL runtime_version changes after READY"}
    finally:
        if original is not None:
            with closing(sqlite3.connect(fixture.db)) as conn, conn:
                conn.execute("UPDATE lifecycle_worker SET runtime_version=? WHERE pid=?",
                             (original, fixture.identity.record["pid"]))


def project_fence(fixture, report):
    with closing(sqlite3.connect(fixture.db)) as conn, conn:
        conn.execute("INSERT INTO lifecycle_projects(project_id,generation,blocked) VALUES(?,2,0) "
                     "ON CONFLICT(project_id) DO UPDATE SET generation=2,blocked=0", (fixture.memory["project_id"],))
    event = {"hook_event_name": "SessionStart", "source": "startup", "session_id": "fresh-after-epoch",
             "cwd": str(fixture.project)}
    require(fixture.cli("hook", data=event).get("hookSpecificOutput", {}).get("additionalContext"),
            "Fresh CLI context missing")

    def snapshot():
        with closing(sqlite3.connect(fixture.db)) as conn:
            return conn.execute("SELECT epoch,compact_phase FROM context_sessions WHERE session_id='fresh-after-epoch'").fetchall()

    before = snapshot()
    require(before, "Fresh context actor missing")
    fixture.policy["capture"]["enabled"] = False
    fixture.write_policy()
    output, _ = fixture.node({"hook_event_name": "UserPromptSubmit", "session_id": "fresh-after-epoch",
                              "turn_id": "retained-ticket", "prompt": "Recuerda IPC_RESIDENT_AMBAR"}, unconfirmed=True)
    require(output == {} and snapshot() == before and fixture.identity.alive(),
            "Skipped admission refreshed an old project ticket")
    report["project_fence"] = {"before": before, "after": snapshot(), "output_empty": True,
                               "fixture": "Only own SQL project epoch advances; no native purge claim"}


def stopped_fallback(fixture, report):
    # The old project ticket has already been fenced; stop through the public API,
    # restore policy, then prove endpoint absence reuses the original CLI once.
    state = worker_state(fixture.cli("worker", "stop"))
    require(not state["running"] and not state["lock_held"] and not fixture.identity.alive(),
            "Worker stop did not close the endpoint")
    fixture.policy["capture"]["enabled"] = True
    fixture.write_policy()
    bootstrap, _ = fixture.node({"hook_event_name": "SessionStart", "session_id": "stopped-bootstrap",
                                  "source": "startup"}, bootstrap=True, fallback=True)
    require(bootstrap == {} and fixture.scalar("SELECT count(*) FROM capture_events WHERE session_id='stopped-bootstrap'") == 0,
            "A stopped worker's bootstrap captured an event or returned context")
    value, _ = fixture.node({"hook_event_name": "SessionStart", "source": "startup",
                             "session_id": "endpoint-absent"}, fallback=True)
    require(value.get("hookSpecificOutput", {}).get("additionalContext"), "Absent endpoint CLI context missing")
    require(fixture.scalar("SELECT COUNT(*) FROM capture_events WHERE session_id='endpoint-absent'") == 1,
            "Absent endpoint omitted or duplicated capture")
    observed = worker_state(fixture.cli("worker", "status"))
    require(not observed["running"] and not observed["lock_held"] and not observed["enabled"] and
            observed["stop_requested"] and observed["worker"] is None, "Disabled worker unexpectedly launched a successor")
    report["endpoint_absent"] = {"native_spawns": 1, "capture_rows": 1, "additional_context": True,
                                 "worker_disabled": True, "successor_launched": False}


def run(binary, base):
    require(os.name == "nt", "Resident hook IPC integration requires Windows")
    package = ROOT / "plugins/cdx-mem"
    digest = sha256(binary.read_bytes()).hexdigest()
    require(json.loads((package / "bin/runtime.json").read_text())["sha256"] == digest,
            "Candidate and coordinated package differ")
    base.mkdir(parents=True, exist_ok=False)
    source = Path(__file__).read_bytes()
    (base / "test-source.py").write_bytes(source)
    report = {"passed": False, "binary_sha256": digest, "source_sha256": sha256(source).hexdigest(),
              "purpose": "Functional transport boundaries; elapsed samples are not the native20 gate"}
    fixture = Fixture(binary, package, base)
    try:
        parser_test = subprocess.run([shutil.which("node"), "-e", CLIENT_SELFTEST,
                                      str(package / "bin/cdx-mem.cjs")],
                                     env={**fixture.env, "NODE_OPTIONS": ""}, capture_output=True, timeout=10)
        require(parser_test.returncode == 0 and not parser_test.stderr,
                "Client parser self-check failed: " + parser_test.stderr.decode("utf-8", "replace"))
        report["client_parser_selftest"] = json.loads(parser_test.stdout)
        report["manifest_reader_selfcheck"] = manifest_reader_selfcheck(base)
        fixture.start()
        report["worker"] = fixture.identity.record
        bootstrap, elapsed = fixture.node({"hook_event_name": "SessionStart", "session_id": "resident-bootstrap",
                                            "source": "startup"}, bootstrap=True)
        require(bootstrap == {} and not fixture.runtime.exists() and fixture.identity.alive() and
                fixture.scalar("SELECT count(*) FROM capture_events WHERE session_id='resident-bootstrap'") == 0,
                "Resident bootstrap launched a runtime, changed ownership, or captured the MCP event")
        report["resident_bootstrap_ms"] = elapsed
        access_boundary(fixture, report)
        tamper_payloads(fixture, report, cached=False)
        resident_and_ack(fixture, report)
        option_fallback(fixture, report)
        tamper_payloads(fixture, report, cached=True)
        owner_fence(fixture, report)
        project_fence(fixture, report)
        stopped_fallback(fixture, report)
        require(sha256(binary.read_bytes()).hexdigest() == digest and
                json.loads((package / "bin/runtime.json").read_text())["sha256"] == digest,
                "Candidate/package changed during IPC integration")
        report["passed"] = True
    except BaseException as caught:
        report["failure"] = failure_details(caught)
    finally:
        try:
            report["cleanup"] = fixture.cleanup()
        except BaseException as caught:
            report["passed"] = False
            report["cleanup_failure"] = failure_details(caught)
        (base / "result.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    require(report["passed"], "Resident IPC integration failed: " +
            json.dumps({key: report[key] for key in ("failure", "cleanup_failure") if key in report}) +
            "; see " + str(base / "result.json"))
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--artifacts", type=Path)
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    if args.artifacts:
        result = run(binary, args.artifacts.resolve())
    else:
        with tempfile.TemporaryDirectory(prefix="memory-worker-ipc-") as temporary:
            result = run(binary, Path(temporary) / "run")
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
