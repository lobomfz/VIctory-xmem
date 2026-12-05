"""Regression tests for the #13 integration corrections (no GPU simulation claims)."""
from contextlib import contextmanager
import hashlib
import json
from pathlib import Path
import struct
import sys
import tempfile
import unittest
from unittest.mock import patch

NEXTGEN = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(NEXTGEN))
sys.path.insert(0, str(NEXTGEN.parent))
from pr_integration import comparable_env, portable_roots, pr_locks, same_portable_phase
from paging_evidence import expected_fixture, binding_key, verify_paging, sha, recompute_timing
from guest_page_oracle import FIXTURES, memory_images, PAGE_BYTES, FIRST_PAGE, LANES
from diagnose_467 import inspect_comparison, BASE, HEAD, SWITCH, CLUSTER


def write_json(path, value):
	path.parent.mkdir(parents=True, exist_ok=True)
	path.write_text(json.dumps(value), encoding='utf-8')


def test_spirv(path, load_count):
	# Structural parser fixture only, NOT an executable SPIR-V shader.
	words = [0x07230203, 0x00010300, 0, 100, 0]
	def op(n,*args): words.extend([((len(args)+1)<<16)|n,*args])
	op(15,5,20,0x6e69616d,0)
	op(71,9,34,1);op(71,9,33,254)
	op(65,7,10,9,11)
	for n in range(load_count): op(61,1,30+n,10)
	path.write_bytes(struct.pack(f'<{len(words)}I',*words))
	return hashlib.sha256(path.read_bytes()).hexdigest()


def create_report(sidecar, fixture='portable-guest_pages', count=1):
	# Tests deliberately build artificial reports and bytes to exercise validation.
	# They never claim actual GPU execution.
	oracle = sidecar/'oracle';oracle.mkdir(parents=True)
	guest, bindings, buffers = expected_fixture(fixture,1)
	for name,data in buffers.items():(oracle/name).write_bytes(data)
	manifest={'protocol':1,'entry':'main','local_size':[LANES,1,1],'groups_x':1,'guest_sha256':guest,'bindings':bindings}
	write_json(oracle/'manifest.json',manifest)
	manifest_sha=sha((oracle/'manifest.json').read_bytes())
	hashes={f'{binding_key(b)}/{kind}':sha(buffers[b[kind]]) for b in bindings for kind in ('input','expected')}
	expected={binding_key(b):sha(buffers[b['expected']]) for b in bindings}
	pair=sidecar/'comparison';run=pair/'comparison';run.mkdir(parents=True)
	bsha=test_spirv(pair/'base.spv',4 if fixture.endswith('crossing') else 3)
	csha=test_spirv(pair/'candidate.spv',2 if fixture.endswith('crossing') else 1)
	device={'software':True,'device_type':4,'timestamp_bits':0}
	profile,samples,warmup=('quick',5,2) if count==1 else ('standard',15,4)
	i={'base':{'sha256':bsha},'candidate':{'sha256':csha},'base_revision':'a'*40,'candidate_revision':'b'*40,
		'fixture_sha256':manifest_sha,'data_sha256':hashes,'device':device,'profile':profile,'blocks':count,'samples':samples,'warmup':warmup,
		'requested':{'blocks':count,'samples':samples,'warmup':warmup},'icd_environment':{}}
	blocks=[]
	for n in range(count):
		block=[]
		for idx,side in enumerate((0,1,1,0) if n%2==0 else (1,0,0,1)):
			rel=f'block-{n:02d}-test/{idx}';folder=run/rel;folder.mkdir(parents=True)
			arm={'shader_sha256':(bsha,csha)[side],'device_info':device,'correctness':'exact_bytes','output_sha256':expected,
				'artifact_dir':rel,'timestamp_ms':[],'submit_wall_ms':[.1]*samples,
				'runner_protocol':3,'memory_class':'host_visible','buffer_memory_flags':[6]*len(bindings),
				'dispatch_groups_x':1,'allocated_buffer_bytes':sum(len(buffers[b['input']]) for b in bindings),'init_ms':0.1,'compile_ms':0.1}
			for b in bindings:(folder/(binding_key(b)+'.bin')).write_bytes(buffers[b['expected']])
			write_json(folder/'result.json',arm);block.append(arm)
		blocks.append(block)
	counts={'blocks':count,'samples':samples,'warmup':warmup}
	common={'evidence':'software_execution','correctness':'exact_bytes_against_manifest_oracle','identical_spirv':False,
		'executed_profile_counts':counts,'requested_profile_counts':counts}
	raw={**common,'identity':i,'blocks':blocks,'completed_blocks':count,'resumed_session':False,'schedule':['ABBA' if n%2==0 else 'BAAB' for n in range(count)]}
	timestamps,wall,quality=recompute_timing(raw)
	common.update(timestamp_comparison=timestamps,wall_comparison=wall,timestamp_quality=quality)
	raw.update(common)
	summary={**common,'status':'complete','fixture':fixture,'base_sha256':bsha,'candidate_sha256':csha,'base_revision':'a'*40,'candidate_revision':'b'*40,'device':device}
	provenance={'fixture':fixture,'guest_sha256':guest,'manifest_sha256':manifest_sha,'oracle_data_sha256':hashes,'converter_id':'b540c8a2484eecc7c2155994c806bbd8a8706f41',
		'arms':{side:{'revision':i[side+'_revision'],'spirv_sha256':i[side]['sha256'],'guest_sha256':guest,'export_blake3_verified':True} for side in ('base','candidate')}}
	write_json(run/'checkpoint.json',{'version':5,'identity':i,'blocks':blocks})
	write_json(run/'attempt.json',{'status':'complete'})
	write_json(run/'results.json',raw);write_json(pair/'ai-summary.json',summary);write_json(pair/'production-provenance.json',provenance)
	return summary,raw,provenance


class IntegrationFixes(unittest.TestCase):
	def test_normalizes_both_real_fixture_paths(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)
			for fixture,prefix in [('portable-root_uav','portable-root-uav-'),('portable-guest_pages','portable-guest-pages-'),('portable-guest_pages_crossing','portable-guest-pages-crossing-')]:
				for arm in ('base','candidate'):
					def flags(phase):return ['BENCH_EXPORT_DXIL_DIR='+str(p/phase/(prefix+'random')/arm),'BENCH_EXPORT_DXIL_FIXTURE='+fixture,'VICTORY_REUSE_GUEST_PAGES=1']
					self.assertEqual(comparable_env(flags('quick'),p/'quick',arm,[]),comparable_env(flags('standard'),p/'standard',arm,[]))

	def test_preserves_explicit_and_unrelated_paths(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d);flags=['BENCH_EXPORT_DXIL_DIR='+str(p/'portable-guest-pages-abc'/'base'),'BENCH_EXPORT_DXIL_FIXTURE=portable-guest_pages']
			for explicit in (flags[:1],flags[1:]):self.assertEqual(comparable_env(flags,p,'base',explicit),flags)
			self.assertEqual(comparable_env(flags,p,'candidate',[]),flags)
			self.assertEqual(comparable_env(flags,p/'another','base',[]),flags)
			self.assertEqual(comparable_env(flags+flags[:1],p,'base',[]),flags+flags[:1])
			cross=flags[:1]+['BENCH_EXPORT_DXIL_FIXTURE=portable-guest_pages_crossing']
			self.assertEqual(comparable_env(cross,p,'base',[]),cross)
			self.assertNotEqual(comparable_env(flags+['VICTORY_REUSE_GUEST_PAGES=0'],p,'base',[]),comparable_env(flags+['VICTORY_REUSE_GUEST_PAGES=1'],p,'base',[]))

	def test_discovery_prefers_exact_longest_prefix(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)
			self.assertEqual(portable_roots(p),[])
			(p/'portable-guest-pages-crossing-123').mkdir()
			self.assertEqual(portable_roots(p),[(p/'portable-guest-pages-crossing-123','portable-guest_pages_crossing')])
			(p/'portable-root-uav-456').mkdir();self.assertEqual(len(portable_roots(p)),2)

	def test_discovery_rejects_symlink(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d);(p/'actual').mkdir()
			try:(p/'portable-guest-pages-link').symlink_to(p/'actual',target_is_directory=True)
			except (OSError,NotImplementedError):self.skipTest('symlinks unavailable')
			with self.assertRaises(ValueError):portable_roots(p)

	def test_cache_order_and_no_recursive_renderer_lock(self):
		events=[];owned=set()
		@contextmanager
		def cache(manifest, repo):
			self.assertEqual(manifest,'tools.json');self.assertEqual(repo,'repo');events.append('cache+')
			try:yield {},{'BENCH_VULKAN_TOOLS':manifest,'BENCH_DXIL_SPIRV':'converter','BENCH_VULKAN_RUNNER':'runner'}
			finally:events.append('cache-')
		@contextmanager
		def lock(scope='renderer'):
			if scope in owned:raise RuntimeError('recursive lock')
			owned.add(scope);events.append(scope+'+')
			try:yield
			finally:owned.remove(scope);events.append(scope+'-')
		with pr_locks(False,'repo',lock,{'BENCH_VULKAN_TOOLS':'tools.json'},cache) as env:
			self.assertNotIn('BENCH_VULKAN_TOOLS',env)
			self.assertEqual(owned,{'orchestration'})
			with lock():pass
		self.assertEqual(events,['cache+','orchestration+','renderer+','renderer-','orchestration-','cache-'])
		self.assertEqual(owned,set())

	def test_cpu_only_and_inherited_cache_do_not_acquire_cache(self):
		events=[]
		@contextmanager
		def lock(scope='renderer'):
			events.append(scope);yield
		def forbidden(*args):raise AssertionError('unexpected cache acquisition')
		with pr_locks(True,'repo',lock,{'BENCH_VULKAN_TOOLS':'tools.json'},forbidden):pass
		self.assertEqual(events,['orchestration','renderer']);events.clear()
		with pr_locks(False,'repo',lock,{'BENCH_DXIL_SPIRV':'converter'},forbidden):pass
		self.assertEqual(events,['orchestration'])

	def test_cache_failure_propagates_after_child(self):
		@contextmanager
		def bad_cache(*args):
			yield {},{'BENCH_DXIL_SPIRV':'converter','BENCH_VULKAN_RUNNER':'runner'}
			raise ValueError('cache changed')
		@contextmanager
		def lock(scope='renderer'):yield
		with self.assertRaisesRegex(ValueError,'cache changed'):
			with pr_locks(False,'repo',lock,{'BENCH_VULKAN_TOOLS':'tools.json'},bad_cache):pass

	def test_cross_profile_checks_device_shader_and_oracle(self):
		base={'status':'reported_fixture_pass','fixture':'portable-guest_pages','execution_kind':'native_device_execution','device':{'id':1},'code_comparison':'different_spirv','base_sha256':'a','candidate_sha256':'b','oracle_sha256':'c','oracle_data_sha256':{'0/input':'d'}}
		self.assertTrue(same_portable_phase(base,dict(base,reported_timing_classification='inconclusive')))
		for key,value in [('device',{'id':2}),('candidate_sha256','x'),('oracle_sha256','x'),('fixture','portable-root_uav')]:
			self.assertFalse(same_portable_phase(base,dict(base,**{key:value})))
		self.assertFalse(same_portable_phase(base,{'status':'not_run'}))
		self.assertTrue(same_portable_phase(None,{'status':'not_run'}))

	def test_independent_memory_edges(self):
		for name,(_,offsets) in FIXTURES.items():
			before,after=memory_images(2,offsets)
			self.assertEqual(len(after),4*PAGE_BYTES)
			self.assertEqual(after[-64:],bytes([0xa5])*64)
			first=PAGE_BYTES
			for offset in set(offsets):
				b,=struct.unpack_from('<I',before,first+offset);c,=struct.unpack_from('<I',after,first+offset)
				self.assertEqual(c,(b+offsets.count(offset))&0xffffffff)

	def test_raw_page_provenance(self):
		for label in ('portable-guest_pages','portable-guest_pages_crossing'):
			with tempfile.TemporaryDirectory() as d:
				p=Path(d)/'sidecar';s,r,prov=create_report(p,label)
				result=verify_paging(p,s,r,prov)
				self.assertEqual(result['verified_raw_arms'],4)
				self.assertTrue(result['directory_reuse_observed'])
				self.assertEqual(result['candidate_directory_load_sites'],2 if label.endswith('crossing') else 1)

	def test_wrong_raw_bytes_are_rejected_even_when_json_looks_valid(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'sidecar';s,r,prov=create_report(p)
			f=p/'comparison'/'comparison'/r['blocks'][0][0]['artifact_dir']/'0_e1.bin'
			data=bytearray(f.read_bytes());data[0]^=1;f.write_bytes(data)
			with self.assertRaisesRegex(ValueError,'raw output differs'):verify_paging(p,s,r,prov)

	def test_oracle_mutation_cannot_pass_even_with_hash_update(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'sidecar';s,r,prov=create_report(p)
			f=p/'oracle'/'expected.bin';data=bytearray(f.read_bytes());data[0]^=1;f.write_bytes(data)
			r['identity']['data_sha256']['0_e1/expected']=sha(data)
			with self.assertRaisesRegex(ValueError,'oracle differs'):verify_paging(p,s,r,prov)

	def test_timing_tampering_is_rejected_even_when_reports_agree(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'sidecar';s,r,prov=create_report(p)
			s['wall_comparison']['paired_change_pct']=-90.0
			r['wall_comparison']=s['wall_comparison']
			with self.assertRaisesRegex(ValueError,'timing evidence differs'):verify_paging(p,s,r,prov)

	def test_requested_profile_counts_cannot_be_substituted(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'sidecar';s,r,prov=create_report(p)
			r['requested_profile_counts']={'blocks':4,'samples':15,'warmup':4}
			with self.assertRaisesRegex(ValueError,'requested paging profile'):verify_paging(p,s,r,prov)

	def test_recomputed_native_timing_is_profile_and_quality_aware(self):
		device={'software':False,'device_type':2,'timestamp_bits':64,'timestamp_period_ns':1}
		blocks=[]
		for n in range(4):
			order=(0,1,1,0) if n%2==0 else (1,0,0,1)
			blocks.append([{'timestamp_ms':[1.0 if side==0 else 0.9]*15,'submit_wall_ms':[2.0]*15,'buffer_memory_flags':[6]} for side in order])
		raw={'identity':{'device':device,'icd_environment':{}},'blocks':blocks,'evidence':'native_device_execution','resumed_session':False,'identical_spirv':False}
		timestamps,wall,quality=recompute_timing(raw)
		self.assertEqual(timestamps['classification'],'improved')
		self.assertIsNone(quality)
		raw['identity']['icd_environment']['VK_INSTANCE_LAYERS']='validation'
		timestamps,wall,quality=recompute_timing(raw)
		self.assertEqual(timestamps['classification'],'diagnostic_layers_enabled')

	def test_missing_paired_block_and_wrong_path(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'sidecar';s,r,prov=create_report(p)
			r['blocks'][0].pop()
			write_json(p/'comparison'/'comparison'/'checkpoint.json',{'version':5,'identity':r['identity'],'blocks':r['blocks']})
			with self.assertRaisesRegex(ValueError,'paired block'):verify_paging(p,s,r,prov)

	def test_static_only_diagnosis_keeps_failure(self):
		base={'environment':{'git_commit':BASE},'profile':'quick','benchmarks':[{'name':'shaders/guest_load_clusters','extra':{'rejected_digest':'a','rejected_case/overlap':'a'}}]}
		cand={'environment':{'git_commit':HEAD},'profile':'quick','benchmarks':[{'name':'shaders/guest_load_clusters','extra':{'rejected_digest':'b','rejected_case/overlap':'b'}}]}
		r={'baseline':base,'candidate':cand,'baseline_env':[SWITCH+'=0',CLUSTER+'=0'],'candidate_env':[SWITCH+'=1',CLUSTER+'=0'],'compatible':True,'deltas':[{'name':'shaders/guest_load_clusters','baseline_status':'passed','candidate_status':'passed','equivalence':'diverged','classification':'FailedCorrectnessValidation'}]}
		result=inspect_comparison(r,BASE,HEAD,'0','1',2)
		self.assertEqual(result['exit_code'],2)
		self.assertEqual(result['rows'][0]['changed_case_digests'],{'rejected_case/overlap':{'base':'a','candidate':'b'}})
		with self.assertRaises(ValueError):inspect_comparison(r,BASE,HEAD,'1','1',2)

	@unittest.skipUnless((NEXTGEN.parent/'auto_pr.py').is_file(),'installed checkout integration only')
	def test_actual_auto_pr_reports_and_gates_paging(self):
		import auto_pr
		with tempfile.TemporaryDirectory() as d:
			folder=Path(d);p=folder/'portable-guest-pages-test';s,r,prov=create_report(p)
			native={'base_sha':'a'*40,'head_sha':'b'*40,'base_profile':'quick','candidate_profile':'quick'}
			out=auto_pr.portable_evidence(folder,native)
			self.assertEqual(out['status'],'reported_fixture_pass')
			self.assertIn('paging_evidence',out)
			self.assertEqual(out['timing_verification'],'recomputed_from_raw_arms')
			self.assertEqual(auto_pr.portable_evidence(folder,dict(native,base_profile='standard',candidate_profile='standard'))['status'],'incomplete_or_invalid')
			f=p/'comparison'/'comparison'/r['blocks'][0][0]['artifact_dir']/'0_e1.bin';f.write_bytes(b'wrong')
			bad=auto_pr.portable_evidence(folder,native)
			self.assertEqual(bad['status'],'incomplete_or_invalid')
			self.assertEqual(auto_pr.assess({'compatible':True,'portable_gpu':bad}),'failed_correctness_or_execution')


if __name__=='__main__':unittest.main()
