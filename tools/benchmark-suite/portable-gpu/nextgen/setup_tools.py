"""Provision the exact converter and native runner outside the game repository.
Network fetch requires --fetch; no downloads or installs happen implicitly.
"""
import argparse
from contextlib import contextmanager
import json
import uuid
import hashlib
import platform
import re
import tempfile
import os
from pathlib import Path
import shutil
import sys

if __package__:
	from .common import atomic_json, deadline, digest, execute, executable, load
else:
	from common import atomic_json, deadline, digest, execute, executable, load

CONVERTER_REV='b540c8a2484eecc7c2155994c806bbd8a8706f41'
CONVERTER_URL='https://github.com/HansKristian-Work/dxil-spirv.git'
# Cache identity covers the execution, conversion, oracle and reporting chain.
RUNNER_INPUTS=(
	'CMakeLists.txt',
	'src/main.cpp',
	'auto_pr.py',
	'bench.py',
	'control_fixture.py',
	'verdict.py',
	'ci_smoke.py',
	'production_pair.py',
	'root_uav_fixture.py',
	'ci_production.py',
	'fixtures/affine.comp',
	'nextgen/advanced_oracles.py',
	'nextgen/amd_isa.py',
	'nextgen/bindless_smoke.py',
	'nextgen/calibrate.py',
	'nextgen/ci_nextgen.py',
	'nextgen/common.py',
	'nextgen/compare_guest_pages.py',
	'nextgen/descriptor_patch.py',
	'nextgen/diagnose_467.py',
	'nextgen/export_compile.py',
	'nextgen/feature_report.py',
	'nextgen/guest_page_oracle.py',
	'nextgen/launch_cached.py',
	'nextgen/mesh_compile.py',
	'nextgen/mesh_export.py',
	'nextgen/native_mesh.py',
	'nextgen/negative_evidence.py',
	'nextgen/paging_evidence.py',
	'nextgen/plan.py',
	'nextgen/pr_integration.py',
	'nextgen/run_pr.py',
	'nextgen/setup_tools.py',
	'nextgen/smoke_evidence.py',
	'nextgen/spirv.py',
	'nextgen/subgroup_patch.py',
	'nextgen/subgroup_smoke.py',
	'nextgen/fixtures/bindless.comp',
	'nextgen/fixtures/mesh.frag',
	'nextgen/fixtures/mesh.mesh',
	'nextgen/fixtures/rayquery.comp',
	'nextgen/fixtures/subgroup.comp',
)
TOOL_NAMES={'converter','runner','validator','b3sum'}


def runner_sources(package):
	root=Path(package).resolve(strict=True)
	result={}
	for name in RUNNER_INPUTS:
		path=root/name
		if path.is_symlink() or not path.is_file() or not path.resolve(strict=True).is_relative_to(root):
			raise ValueError(f'unsafe or missing runner source: {name}')
		result[name]=digest(path)
	return result


def build_folder(cache,label,source,fingerprint=None):
	# CMake caches absolute paths and compiler settings; content changes get a new build tree.
	encoded=json.dumps(fingerprint,sort_keys=True,allow_nan=False).encode()
	key=hashlib.sha256(os.fsencode(str(Path(source).resolve()))+b'\0'+platform.system().encode()+b'\0'+platform.machine().encode()+b'\0'+encoded).hexdigest()[:20]
	return Path(cache)/(label+'-'+key)


@contextmanager
def cache_lock(cache):
	# Both builders and consumers own the same exclusive lock. Never steal stale locks.
	path=Path(cache)/'.setup.lock';token=uuid.uuid4().hex
	with path.open('x',encoding='ascii') as f:f.write(token)
	try:yield
	finally:
		if not path.is_file() or path.is_symlink() or path.read_text(encoding='ascii')!=token:
			raise RuntimeError('tool cache lock changed; preserve it for inspection')
		path.unlink()


def compiler_fingerprint(cmake,end):
	keys=('CC','CXX','CFLAGS','CXXFLAGS','LDFLAGS','CMAKE_GENERATOR','CMAKE_GENERATOR_PLATFORM','CMAKE_GENERATOR_TOOLSET','CMAKE_TOOLCHAIN_FILE','VULKAN_SDK','SDKROOT','MACOSX_DEPLOYMENT_TARGET')
	result={'cmake_path':str(cmake),'cmake_sha256':digest(cmake),'cmake_version':execute([cmake,'--version'],end),'environment':{k:os.environ.get(k) for k in keys}}
	# A supplied toolchain file can change without changing its path.
	if os.environ.get('CMAKE_TOOLCHAIN_FILE'):
		file=Path(os.environ['CMAKE_TOOLCHAIN_FILE']).resolve(strict=True)
		result['toolchain_sha256']=digest(file)
	return result


def prepend_tools(env,tools):
	# Validate actual PATH resolution, not just the separately recorded binary hash.
	parents=list(dict.fromkeys(str(tools[name].parent) for name in ('validator','b3sum') if name in tools))
	env['PATH']=os.pathsep.join(parents+[env.get('PATH','')])
	for name,command in [('validator','spirv-val'),('b3sum','b3sum')]:
		if name in tools:
			found=shutil.which(command,path=env['PATH'])
			if not found or Path(found).resolve()!=tools[name].resolve():raise ValueError(f'PATH resolves a different {command}; remove shadowing binaries')
	return env


def verify_converter_checkout(git,source,end):
	if execute([git,'rev-parse','HEAD'],end,cwd=source).strip()!=CONVERTER_REV:raise ValueError('cached converter revision differs')
	status=execute([git,'submodule','status','--recursive'],end,cwd=source)
	if not status or any(not l.startswith(' ') for l in status.splitlines()):raise ValueError('missing or different converter submodule revision')
	if execute([git,'status','--porcelain','--untracked-files=normal','--ignore-submodules=none'],end,cwd=source).strip():raise ValueError('converter checkout is dirty')
	return status



def find_built(root, name):
	root=Path(root)
	candidates=[p for p in (root/name,root/(name+'.exe'),root/'Release'/name,root/'Release'/(name+'.exe')) if p.is_file()]
	if len(candidates)!=1:raise RuntimeError(f'expected one {name} executable in {root}')
	return executable(candidates[0])


def setup(repo, cache, fetch, jobs, budget):
	if type(jobs) is not int or not 1<=jobs<=32:raise ValueError('jobs must be 1..32')
	end=deadline(budget);repo=Path(repo).resolve(strict=True);cache=Path(cache).resolve()
	if cache==repo or repo in cache.parents:raise ValueError('put build cache outside the clean repository')
	package=repo/'tools/benchmark-suite/portable-gpu'
	if not (package/'CMakeLists.txt').is_file():raise ValueError('missing installed #6–10 portable GPU code')
	source_hashes=runner_sources(package)
	cache.mkdir(parents=True,exist_ok=True)
	# Serialize all writers to the shared cache. Never silently remove a stale lock.
	with cache_lock(cache):
		(cache/'tools.json').unlink(missing_ok=True)
		git=executable('git');cmake=executable('cmake')
		source=cache/('dxil-spirv-'+CONVERTER_REV[:12])
		if not source.exists():
			if not fetch:raise ValueError('converter not cached; rerun explicitly with --fetch')
			# Publish the source directory only after a fully pinned clone succeeds.
			with tempfile.TemporaryDirectory(prefix='converter-stage-',dir=cache) as tmp:
				stage=Path(tmp)/'source'
				execute([git,'init',stage],end)
				execute([git,'remote','add','origin',CONVERTER_URL],end,cwd=stage)
				execute([git,'fetch','--depth','1','origin',CONVERTER_REV],end,cwd=stage)
				execute([git,'checkout','--detach','FETCH_HEAD'],end,cwd=stage)
				execute([git,'submodule','update','--init','--recursive'],end,cwd=stage)
				verify_converter_checkout(git,stage,end)
				stage.rename(source)
		if source.is_symlink():raise ValueError('converter source must not be a symlink')
		if execute([git,'rev-parse','HEAD'],end,cwd=source).strip()!=CONVERTER_REV:raise ValueError('cached converter revision differs')
		if fetch:execute([git,'submodule','update','--init','--recursive'],end,cwd=source)
		status=verify_converter_checkout(git,source,end)
		compiler=compiler_fingerprint(cmake,end)
		dxil_build=build_folder(cache,'dxil-build',source,{'compiler':compiler,'revision':CONVERTER_REV,'submodules':status})
		runner_build=build_folder(cache,'runner-build',package,{'compiler':compiler,'sources':source_hashes})
		for src,dst,opts,target in [(source,dxil_build,['-DDXIL_SPIRV_CLI=ON'],'dxil-spirv'),(package,runner_build,['-DBENCH_ENABLE_VULKAN_SELFTEST=ON','-DBENCH_VULKAN_SELFTEST_MODE=auto'],'victory-vk-bench')]:
			execute([cmake,'-S',src,'-B',dst,'-DCMAKE_BUILD_TYPE=Release',*opts],end)
			execute([cmake,'--build',dst,'--config','Release','--target',target,'--parallel',str(jobs)],end)
		converter=find_built(dxil_build,'dxil-spirv');runner=find_built(runner_build,'victory-vk-bench')
		# Prefer an available external validator; record which provenance was used.
		validator_source='external_executable'
		try:validator=executable('spirv-val')
		except (OSError,ValueError):
			execute([cmake,'--build',dxil_build,'--config','Release','--target','spirv-val','--parallel',str(jobs)],end)
			found=[p for p in dxil_build.rglob('spirv-val*') if p.name in ('spirv-val','spirv-val.exe') and p.is_file() and os.access(p,os.X_OK)]
			if len(found)!=1:raise RuntimeError('unable to locate unique built spirv-val')
			validator=found[0].resolve();validator_source='pinned_converter_submodule'
		try:b3sum=executable('b3sum')
		except (OSError,ValueError):
			try:import blake3
			except ImportError:raise RuntimeError('install b3sum or Python blake3 before production export verification')
			b3sum=None
		env=prepend_tools(dict(os.environ),{'validator':validator,**({'b3sum':b3sum} if b3sum else {})})
		execute([executable('ctest'),'--test-dir',runner_build,'-C','Release','--output-on-failure','--no-tests=error','-R','^victory_vulkan_controls$'],end,env=env)
		if runner_sources(package)!=source_hashes or verify_converter_checkout(git,source,end)!=status:raise ValueError('source changed during tool provisioning')
		result={'status':'complete','converter_revision':CONVERTER_REV,'repo':str(repo),'runner_sources':source_hashes,'platform':platform.system(),'machine':platform.machine(),'converter_submodules':status,'compiler':compiler,'validator_source':validator_source,'tools':{k:{'path':str(v),'sha256':digest(v)} for k,v in [('converter',converter),('runner',runner),('validator',validator)]}}
		if b3sum:result['tools']['b3sum']={'path':str(b3sum),'sha256':digest(b3sum)}
		atomic_json(cache/'tools.json',result);return result


def verified_tools(manifest,record=None):
	m=load(manifest) if record is None else record
	if m.get('status')!='complete' or m.get('converter_revision')!=CONVERTER_REV:raise ValueError('unverified tool cache')
	if m.get('platform')!=platform.system() or m.get('machine')!=platform.machine():raise ValueError('tool cache belongs to another platform or architecture')
	if not isinstance(m.get('tools'),dict) or not {'converter','runner','validator'}<=m['tools'].keys() or set(m['tools'])-TOOL_NAMES:raise ValueError('incomplete or unexpected tool cache entries')
	tools={}
	for name,t in m['tools'].items():
		if not isinstance(t,dict) or not isinstance(t.get('path'),str) or not Path(t['path']).is_absolute() or not isinstance(t.get('sha256'),str) or not re.fullmatch('[a-f0-9]{64}',t['sha256']):raise ValueError('invalid cached tool identity')
		p=executable(t['path'])
		if digest(p)!=t['sha256']:raise ValueError(f'cached {name} changed')
		tools[name]=p
	if not {'converter','runner','validator'}<=tools.keys():raise ValueError('incomplete tool cache')
	return tools


def tool_env(manifest,repo=None,record=None):
	m=load(manifest) if record is None else record
	tools=verified_tools(manifest,m)
	if repo is not None:
		repo=Path(repo).resolve(strict=True);package=repo/'tools/benchmark-suite/portable-gpu'
		if m.get('repo')!=str(repo):raise ValueError('tool cache belongs to another checkout; rebuild tool cache')
		if m.get('runner_sources')!=runner_sources(package):raise ValueError('runner source changed; rebuild tool cache')
	env={k:v for k,v in os.environ.items() if not k.startswith(('BENCH_EXPORT_', 'BENCH_GIT_')) and k != 'BENCH_VULKAN_TOOLS'}
	prepend_tools(env,tools)
	env.update(BENCH_DXIL_SPIRV=str(tools['converter']),BENCH_DXIL_SPIRV_ID=CONVERTER_REV,BENCH_VULKAN_RUNNER=str(tools['runner']),BENCH_PYTHON=sys.executable,PYTHONDONTWRITEBYTECODE='1')
	return env


@contextmanager
def scoped_tool_path(env):
	# The original production_pair helper resolves b3sum in this Python process.
	# Apply the verified PATH for that call and restore it even on failure.
	old=os.environ.get('PATH')
	os.environ['PATH']=env['PATH']
	try:yield
	finally:
		if old is None:os.environ.pop('PATH',None)
		else:os.environ['PATH']=old


@contextmanager
def cache_session(manifest,repo=None):
	# Keep provisioning from replacing live binaries until the consumer exits.
	manifest=Path(manifest).resolve(strict=True)
	if manifest.name!='tools.json':raise ValueError('use the original tools.json in its cache directory')
	with cache_lock(manifest.parent):
		record=load(manifest);tools=verified_tools(manifest,record)
		env=tool_env(manifest,repo,record)
		try:yield tools,env
		finally:
			if load(manifest)!=record:raise ValueError('tool manifest changed during execution')
			verified_tools(manifest,record)
			if repo is not None and record.get('runner_sources')!=runner_sources(Path(repo)/'tools/benchmark-suite/portable-gpu'):raise ValueError('runner source changed during execution')


def main():
	p=argparse.ArgumentParser(description=__doc__);p.add_argument('--repo',required=True,type=Path);p.add_argument('--cache',required=True,type=Path);p.add_argument('--fetch',action='store_true');p.add_argument('--jobs',type=int,default=2);p.add_argument('--budget',type=float,default=1800)
	a=p.parse_args()
	if not 1<=a.jobs<=32:p.error('jobs must be 1..32')
	setup(a.repo,a.cache,a.fetch,a.jobs,a.budget);print(a.cache/'tools.json')


if __name__=='__main__':main()
