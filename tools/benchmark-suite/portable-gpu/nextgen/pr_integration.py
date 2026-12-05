"""Shared, scope-limited portable PR routing and cache orchestration helpers."""
from contextlib import contextmanager, nullcontext
import os
from pathlib import Path

FIXTURE_PREFIX = {
	'portable-root_uav': 'portable-root-uav-',
	'portable-guest_pages': 'portable-guest-pages-',
	'portable-guest_pages_crossing': 'portable-guest-pages-crossing-',
}


def portable_roots(folder):
	# Longest prefix wins, so future crossing reports cannot masquerade as within-page.
	prefixes = sorted(FIXTURE_PREFIX.items(), key=lambda item: -len(item[1]))
	roots = []
	for path in Path(folder).iterdir():
		for fixture, prefix in prefixes:
			if path.name.startswith(prefix):
				if path.is_symlink() or not path.is_dir():
					raise ValueError('invalid portable sidecar directory')
				roots.append((path, fixture))
				break
	return sorted(roots)


def comparable_env(flags, folder, arm, explicit):
	# Only normalize the unique auto-generated destination for the selected fixture.
	# Never erase explicit overrides, duplicate keys, alternate fixture names or switch values.
	keys = {'BENCH_EXPORT_DXIL_DIR', 'BENCH_EXPORT_DXIL_FIXTURE'}
	if arm not in ('base', 'candidate') or any(f.partition('=')[0] in keys for f in explicit):
		return flags
	selected = [f.partition('=')[2] for f in flags if f.startswith('BENCH_EXPORT_DXIL_FIXTURE=')]
	dirs = [f for f in flags if f.startswith('BENCH_EXPORT_DXIL_DIR=')]
	if len(selected) != 1 or len(dirs) != 1 or selected[0] not in FIXTURE_PREFIX:
		return flags
	key, _, value = dirs[0].partition('=')
	try:
		relative = Path(value).resolve().relative_to(Path(folder).resolve())
	except (ValueError, OSError):
		return flags
	if len(relative.parts) != 2 or relative.parts[1] != arm:
		return flags
	matching = [f for f, prefix in FIXTURE_PREFIX.items() if relative.parts[0].startswith(prefix)]
	if not matching or max(matching, key=lambda f: len(FIXTURE_PREFIX[f])) != selected[0]:
		return flags
	return [f'{key}=<portable-artifact-dir>/{arm}' if f == dirs[0] else f for f in flags]


def portable_enabled(cpu_only, env=None):
	env = os.environ if env is None else env
	return not cpu_only and bool(env.get('BENCH_DXIL_SPIRV') or env.get('BENCH_VULKAN_TOOLS'))


@contextmanager
def verified_pr_environment(cpu_only, repo, env=None, cache_factory=None):
	# The outermost cache owner retains the cache lock for BOTH profiles.
	# Children get the verified tools, not the trigger that would reacquire the lock.
	env = os.environ if env is None else env
	manifest = env.get('BENCH_VULKAN_TOOLS') if not cpu_only else None
	if not manifest:
		yield None
		return
	if cache_factory is None:
		from .setup_tools import cache_session as cache_factory
	with cache_factory(manifest, repo) as (_, child_env):
		child_env = dict(child_env)
		child_env.pop('BENCH_VULKAN_TOOLS', None)
		if not child_env.get('BENCH_DXIL_SPIRV') or not child_env.get('BENCH_VULKAN_RUNNER'):
			raise ValueError('verified cache did not provide required portable tools')
		yield child_env


@contextmanager
def pr_locks(cpu_only, repo, renderer_lock, env=None, cache_factory=None):
	# Lock order is cache -> orchestration -> renderer (only CPU/legacy path).
	# The real Vulkan child takes the renderer lock itself.
	with verified_pr_environment(cpu_only, repo, env, cache_factory) as child_env:
		with renderer_lock(scope='orchestration'):
			with nullcontext() if portable_enabled(cpu_only, child_env if child_env is not None else env) else renderer_lock():
				yield child_env


def same_portable_phase(quick, standard):
	quick = quick or {'status': 'not_run'}
	standard = standard or {'status': 'not_run'}
	if quick.get('status') != standard.get('status'):
		return False
	if quick.get('status') == 'not_run':
		return True
	if quick.get('status') != 'reported_fixture_pass':
		return False
	keys = ('fixture', 'execution_kind', 'device', 'code_comparison', 'base_sha256',
		'candidate_sha256', 'oracle_sha256', 'oracle_data_sha256')
	return all(key in quick and key in standard and quick[key] == standard[key] for key in keys)
