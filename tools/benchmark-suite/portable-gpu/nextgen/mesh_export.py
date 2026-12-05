"""Export real #469 mesh-mode DXIL via its existing production translator tests.
Uses a disposable detached worktree; never modifies the developer's checkout.
"""
import argparse
import hashlib
import os
from pathlib import Path
import re
import sys
import tempfile
from common import atomic_json, deadline, digest, execute, new_output

REVISION='61a10f575609a89ac565657ea141077bddbc92e4'
SOURCE='crates/victory-shader/src/emit/mod.rs'
SOURCE_BLOB='e2b85d7effe0c891600aa818addd79a6fd698576'
SOURCE_BLOBS={
	REVISION: SOURCE_BLOB,
	'9469e2a82fdecc53e77e99c8a2de492e652a359e': '3b8c0f44d0e088f5703215b128ba027c4732359c',
}
TEST='emit::tests::nextgen_export_mesh_modes'
ANCHOR='    #[test]\n    fn mesh_metadata_tracks_count_optimization_independently() {'
PIXEL_HELPER='    #[cfg(windows)]\n    fn constant_color() -> Vec<u8> {'
HOOK='''    #[test]
    fn nextgen_export_mesh_modes() {
        let out = std::path::PathBuf::from(std::env::var_os("BENCH_MESH_EXPORT_DIR").expect("output directory"));
        let cases = [("triangle", TRIANGLE), ("edge", TRIANGLE | EDGE_FLAGS), ("culled", TRIANGLE | EDGE_FLAGS | CULL)];
        for (case, prim) in cases {
            for (mode, (counts, init)) in MESH_VARIANTS.into_iter().enumerate() {
                let shader = super::lower::with_mesh_optimizations(counts, init, || {
                    triangle_mesh_with_prefix(prim, 4.0, &FIXED_MESH_ALLOCATION).unwrap()
                });
                std::fs::write(out.join(format!("{case}-mode{mode}.dxil")), &shader.dxil).unwrap();
            }
        }
        std::fs::write(out.join("constant-color.dxil"), constant_color()).unwrap();
        eprintln!("nextgen mesh export: 12 mesh variants and one pixel shader");
    }

'''


def transform(source):
	if source.count(ANCHOR)!=1 or 'fn nextgen_export_mesh_modes' in source:raise ValueError('unexpected mesh test source')
	return source.replace(ANCHOR,HOOK+ANCHOR,1)


def export(repo,out,budget,revision=REVISION):
	source_blob=SOURCE_BLOBS[revision]
	repo=Path(repo).resolve(strict=True);out=Path(out).resolve()
	if repo==out or repo in out.parents:raise ValueError('keep export artifacts outside the source checkout')
	out=new_output(out);end=deadline(budget)
	state={'status':'running','revision':revision,'evidence':'production_mesh_translation_test_hook','correctness':'not_executed','performance_claim':None,'fixture':'#469 synthetic triangle / edge flags / cull, four modes each'}
	atomic_json(out/'mesh-export.json',state)
	try:
		execute(['git','cat-file','-e',revision+'^{commit}'],end,cwd=repo)
		with tempfile.TemporaryDirectory(prefix='victory-mesh-export-') as tmp:
			work=Path(tmp)/'source'
			execute(['git','worktree','add','--detach',work,revision],end,cwd=repo)
			try:
				p=work/SOURCE;raw=p.read_bytes().replace(b'\r\n',b'\n')
				if hashlib.sha1(f'blob {len(raw)}\0'.encode()+raw).hexdigest()!=source_blob:raise ValueError('pinned mesh source blob differs')
				source=raw.decode('utf-8')
				if source.count(PIXEL_HELPER)!=1:raise ValueError('unexpected pixel export helper')
				# This helper only emits DXIL. Keep the native device tests Windows-only.
				source=source.replace(PIXEL_HELPER, '    fn constant_color() -> Vec<u8> {', 1)
				new=transform(source);p.write_text(new,encoding='utf-8')
				state['test_hook_source_sha256']=digest(p)
				env={k:v for k,v in os.environ.items() if not k.startswith(('BENCH_', 'VICTORY_'))}
				env['BENCH_MESH_EXPORT_DIR']=str(out)
				# Keep build outputs outside the disposable worktree and reuse an explicit user cache if supplied.
				if 'CARGO_TARGET_DIR' not in env:env['CARGO_TARGET_DIR']=str(repo/'target'/'nextgen-mesh-export')
				execute(['cargo','test','--locked','--release','-p','victory-shader','--lib',TEST,'--','--exact','--nocapture','--test-threads=1'],end,cwd=work,env=env,log=out/'export.log')
				log=(out/'export.log').read_text(errors='replace')
				if 'nextgen mesh export: 12 mesh variants and one pixel shader' not in log or not re.search(r'test result: ok\. 1 passed;',log):raise RuntimeError('export test did not execute exactly once')
				files=[f'{case}-mode{mode}.dxil' for case in ('triangle','edge','culled') for mode in range(4)]+['constant-color.dxil']
				for f in files:
					if (out/f).stat().st_size<32 or (out/f).read_bytes()[:4]!=b'DXBC':raise ValueError('invalid DXIL container')
				state['sha256']={f:digest(out/f) for f in files}
				if state['sha256']['triangle-mode0.dxil']==state['sha256']['triangle-mode3.dxil']:raise ValueError('mesh control did not activate a translation difference')
			finally:
				# Cleanup is separate from the benchmark deadline; the only removed branch is the disposable worktree.
				execute(['git','worktree','remove','--force',work],deadline(60),cwd=repo)
		state['status']='complete';return state
	except Exception as exc:
		state.update(status='failed',reason=str(exc));raise
	finally:atomic_json(out/'mesh-export.json',state)


def main():
	p=argparse.ArgumentParser(description=__doc__);p.add_argument('--repo',required=True);p.add_argument('--out',required=True);p.add_argument('--trust-pr',action='store_true');p.add_argument('--budget',type=float,default=600);p.add_argument('--revision',choices=SOURCE_BLOBS,default=REVISION);a=p.parse_args()
	if not a.trust_pr:p.error('explicit --trust-pr required to compile and run source')
	export(a.repo,a.out,a.budget,a.revision)


if __name__=='__main__':main()
