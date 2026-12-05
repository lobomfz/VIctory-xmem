"""Shared, fail-closed helpers. Python 3.9+, no mandatory third-party packages."""
import hashlib
import json
import math
import os
from pathlib import Path
import shutil
import signal
import subprocess
import tempfile
import time


def digest(path):
	h = hashlib.sha256()
	with Path(path).open('rb') as f:
		for chunk in iter(lambda: f.read(1024 * 1024), b''):
			h.update(chunk)
	return h.hexdigest()


def atomic_json(path, data):
	path = Path(path)
	with tempfile.NamedTemporaryFile(mode='w', encoding='utf-8', dir=path.parent, delete=False) as f:
		tmp = Path(f.name)
		try:
			json.dump(data, f, indent=2, allow_nan=False, sort_keys=True)
			f.write('\n')
			f.flush()
			os.fsync(f.fileno())
		except BaseException:
			f.close()
			tmp.unlink(missing_ok=True)
			raise
	try:
		os.replace(tmp, path)
	finally:
		tmp.unlink(missing_ok=True)


def load(path):
	return parse_json(Path(path).read_text(encoding='utf-8'))


def parse_json(data):
	def reject(value):
		raise ValueError(f'non-finite JSON number: {value}')
	def unique(pairs):
		result={}
		for k,v in pairs:
			if k in result:raise ValueError(f'duplicate JSON key: {k}')
			result[k]=v
		return result
	def finite_float(value):
		number=float(value)
		if not math.isfinite(number):raise ValueError(f'non-finite JSON number: {value}')
		return number
	return json.loads(data, parse_constant=reject, parse_float=finite_float, object_pairs_hook=unique)


def deadline(seconds):
	if not math.isfinite(seconds) or seconds <= 0:
		raise ValueError('positive finite budget required')
	return time.monotonic() + seconds


def remaining(end):
	left = end - time.monotonic()
	if left <= 0:
		raise TimeoutError('overall budget exhausted')
	return left


def executable(name):
	path = shutil.which(str(name)) or str(name)
	path = Path(path).resolve(strict=True)
	if not path.is_file() or not os.access(path, os.X_OK):
		raise ValueError(f'not an executable: {path}')
	return path


def descendants(pid):
	# Capture ordinary descendants even if they created separate POSIX sessions.
	try:
		r=subprocess.run(['ps','-axo','pid=,ppid='],capture_output=True,text=True,timeout=2,check=True)
	except (OSError,subprocess.SubprocessError):return set()
	children={}
	for line in r.stdout.splitlines():
		fields=line.split()
		if len(fields)==2 and all(x.isdecimal() for x in fields):
			child,parent=map(int,fields)
			if child>1:children.setdefault(parent,set()).add(child)
	seen={pid};pending=[pid]
	while pending:
		for child in children.get(pending.pop(),()):
			if child not in seen:seen.add(child);pending.append(child)
	return seen-{pid}


def terminate_posix(proc):
	# Freeze the owned session before walking descendants. A deliberately daemonized,
	# reparented process is outside this guarantee; never kill unrelated processes.
	def send(pid,sig,group=False):
		try:(os.killpg if group else os.kill)(pid,sig)
		except ProcessLookupError:pass
	if proc.poll() is None:
		send(proc.pid,signal.SIGSTOP,True)
		owned=descendants(proc.pid)
		for pid in owned:send(pid,signal.SIGSTOP)
		for pid in descendants(proc.pid)-owned:
			send(pid,signal.SIGSTOP);owned.add(pid)
		for pid in owned:send(pid,signal.SIGKILL)
	send(proc.pid,signal.SIGKILL,True)


def process(argv, end, cwd=None, env=None, stdout=None, stderr=None):
	args = [str(x) for x in argv]
	left = remaining(end)
	options = {'creationflags':subprocess.CREATE_NEW_PROCESS_GROUP} if os.name=='nt' else {'start_new_session':True}
	with subprocess.Popen(args, cwd=cwd, env=env, stdout=stdout,
		stderr=subprocess.STDOUT if stderr is None and stdout is not None else stderr, **options) as proc:
		try:
			data,_ = proc.communicate(timeout=left)
		except (subprocess.TimeoutExpired, KeyboardInterrupt):
			if os.name=='nt':
				try:subprocess.run(['taskkill','/PID',str(proc.pid),'/T','/F'],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,timeout=10,check=False)
				except (OSError,subprocess.TimeoutExpired):pass
				if proc.poll() is None:proc.kill()
			else:terminate_posix(proc)
			if proc.stdout is not None:proc.stdout.close()
			if proc.stderr is not None:proc.stderr.close()
			proc.wait(timeout=10)
			raise
		return proc.returncode,data


def execute(argv, end, cwd=None, env=None, log=None):
	# No shell; one shared deadline for every stage.
	if log is None:
		code,data=process(argv,end,cwd,env,subprocess.PIPE)
		if code:raise RuntimeError(f'{argv[0]} exited {code}: {data[-3000:].decode(errors="replace")}')
		return data.decode(errors='replace')
	with Path(log).open('xb') as f:
		code,_=process(argv,end,cwd,env,f)
	if code:raise RuntimeError(f'{argv[0]} exited {code}; see {log}')
	return ''


def execute_json(argv, end, env=None):
	# Vulkan drivers may write diagnostics to stderr even when the probe succeeds.
	with tempfile.TemporaryFile() as diagnostics:
		code, data = process(argv, end, env=env, stdout=subprocess.PIPE, stderr=diagnostics)
		if code:
			diagnostics.seek(max(0, diagnostics.tell() - 3000))
			raise RuntimeError(f'{argv[0]} exited {code}: {diagnostics.read().decode(errors="replace")}')
	return parse_json(data)


def new_output(path):
	path = Path(path).resolve()
	path.mkdir(parents=True, exist_ok=False)
	return path
