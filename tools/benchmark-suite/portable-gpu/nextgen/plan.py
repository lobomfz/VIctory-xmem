"""Union-based routing; unknown changes stay unclassified, never silently covered."""
import argparse
import json
import re
from common import execute, deadline

# Source paths/switches are routing hints, not activation or coverage evidence.
RULES = [
	('mesh', r'VICTORY_MESH_OPT|mesh_prologue|fixed_mesh_counts|mesh_output', ['shaders'], ['mesh_graphics', 'amd_isa']),
	('guest_pages', r'VICTORY_REUSE_GUEST_PAGES|stays_on_guest_page|guest_page_lookup', ['shaders'], ['guest_page_compute', 'amd_isa']),
	('guest_loads', r'VICTORY_(CLUSTER|UNIFORM)_GUEST_LOADS|one_guest_page|known_bits', ['shaders'], ['guest_page_compute', 'amd_isa']),
	('hwrt_remap', r'VICTORY_HW_RT_REMAP|hwrt/remap\.rs', ['ray-tracing'], ['hwrt_remap_gpu']),
	('hwrt_invalidation', r'VICTORY_HW_RT_FREED|hwrt/freed\.rs', ['ray-tracing'], ['hwrt_invalidation_gpu']),
	('hwrt', r'VICTORY_HW_RT|/hwrt[/.]|rayquery\.rs', ['ray-tracing', 'shaders'], ['ray_query_gpu']),
	('residency', r'VICTORY_POOL_|/um/|/pull\.rs', ['memory', 'residency', 'mapping'], ['live_residency']),
	('streaming', r'VICTORY_TEXTURE_STREAM|stream_policy|/texture[/.]', ['textures'], ['live_texture_upload']),
	('barriers', r'VICTORY_TEXTURE_BARRIERS|/waits\.rs', ['synchronization'], ['native_barriers']),
	('watch', r'VICTORY_ASK_AHEAD|/watch[/.]', ['mapping'], ['native_write_watch']),
	('front', r'VICTORY_RECORD_REFRESH_FRONT|front_plan', ['sync', 'frame'], ['native_submission']),
	('radv', r'patches/mesa\.patch', ['mapping'], ['live_radv']),
	('compiler', r'crates/victory-shader/', ['shaders'], ['amd_isa']),
]


def route(paths, diff):
	paths = sorted(set(paths))
	# Diff context can mention unrelated switches; only changed lines are hints.
	changed = '\n'.join(l[1:] for l in diff.splitlines() if l.startswith(('+','-')) and not l.startswith(('+++','---')))
	hay = '\n'.join(paths) + '\n' + changed
	matched = [r for r in RULES if re.search(r[1], hay)]
	return {'matched': [r[0] for r in matched], 'suggested_suites': sorted({s for r in matched for s in r[2]}),
		'required_evidence':sorted({s for r in matched for s in r[3]}), 'paths':paths,
		'coverage':'unverified', 'fallback':'use existing Rust automatic suite selection',
		'unclassified_paths':[p for p in paths if not any(re.search(r[1],p) for r in RULES)]}


def main():
	p=argparse.ArgumentParser(description=__doc__)
	p.add_argument('--repo', required=True);p.add_argument('--base',required=True);p.add_argument('--head',required=True)
	a=p.parse_args();end=deadline(30)
	for rev in (a.base,a.head):
		if not re.fullmatch('[a-f0-9]{40}',rev):raise ValueError('full pinned commit required')
		execute(['git','cat-file','-e',rev+'^{commit}'],end,cwd=a.repo)
	paths=execute(['git','diff','--name-only','-z',a.base,a.head,'--'],end,cwd=a.repo).split('\0')
	diff=execute(['git','diff','--no-ext-diff','--no-textconv','--unified=0',a.base,a.head,'--'],end,cwd=a.repo)
	print(json.dumps(route([p for p in paths if p],diff),indent=2))


if __name__=='__main__':main()
