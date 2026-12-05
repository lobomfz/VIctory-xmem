"""Release-gate tests: bad evidence must never produce a confirmed win."""
import json
import struct
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

HERE=Path(__file__).resolve().parents[1]
sys.path.insert(0,str(HERE))
import auto_pr
import bench
import control_fixture
from test_v4 import raw,row

class ReleaseGate(unittest.TestCase):
	def test_incomplete_schedule(self):
		r=raw([row()]);r['schedule'].pop()
		s=auto_pr.compact(r)
		self.assertEqual(s['verdict']['status'],'inconclusive')
		self.assertIn('schedule',s['rows'][0]['review_gate'])

	def test_false_timing_claim(self):
		r=raw([row()]);r['candidate']['benchmarks'][0].update(run_medians_ms=[1]*8,samples_ms=[1]*8)
		s=auto_pr.compact(r)
		self.assertEqual(s['verdict']['status'],'inconclusive')
		self.assertIn('paired change',s['rows'][0]['review_gate'])

	def test_wrong_run_median(self):
		r=raw([row()]);r['candidate']['benchmarks'][0]['samples_ms'][0]=2
		s=auto_pr.compact(r)
		self.assertIn('run medians',s['rows'][0]['review_gate'])
		self.assertEqual(s['verdict']['status'],'inconclusive')

	def test_missing_raw_correctness(self):
		r=raw([row()]);del r['candidate']['benchmarks'][0]['correctness_ok']
		self.assertEqual(auto_pr.compact(r)['verdict']['status'],'inconclusive')

	def test_mismatched_gpu_scope(self):
		r=raw([row()]);r['candidate']['benchmarks'][0]['is_gpu']=True
		self.assertEqual(auto_pr.compact(r)['verdict']['status'],'inconclusive')

	def test_inconsistent_ci_replication(self):
		r=raw([row()]);r['deltas'][0]['confidence']['blocks']=16
		self.assertEqual(auto_pr.compact(r)['verdict']['status'],'inconclusive')

	def test_false_narrow_ci(self):
		r=raw([row(delta=-10,ci=(-10.1,-9.9))]);v=[.5,.5,1.62,1.62,.5,.5,1.62,1.62]
		r['candidate']['benchmarks'][0].update(run_medians_ms=v,samples_ms=v)
		s=auto_pr.compact(r);self.assertEqual(s['verdict']['status'],'inconclusive')
		self.assertGreater(s['rows'][0]['review_ci95_pct'][1],0)

	def test_missing_delta_cannot_hide_regression(self):
		r=raw([row(),row('b','Regression',delta=10,ci=(5,15))]);r['deltas'].pop()
		self.assertEqual(auto_pr.compact(r)['verdict']['status'],'invalid')

	def test_duplicate_delta(self):
		r=raw([row()]);r['deltas'].append(r['deltas'][0])
		with self.assertRaisesRegex(ValueError,'duplicate'):auto_pr.compact(r)

	def test_one_unstable_block_is_not_hidden_by_median(self):
		b=[{'timestamp_ms':[v]} for v in (100,70,70,100)]
		bad=[{'timestamp_ms':[v]} for v in (100,70,70,140)]
		r=bench.paired_summary([b,b,b,bad],'timestamp_ms')
		self.assertEqual(r['classification'],'inconclusive_drift')

	def test_odd_alternating_schedule_is_descriptive(self):
		blocks=[[{'timestamp_ms':[v]} for v in (100,70,70,100)] if i%2==0 else [{'timestamp_ms':[v]} for v in (70,100,100,70)] for i in range(5)]
		self.assertEqual(bench.paired_summary(blocks,'timestamp_ms',balanced=True)['classification'],'inconclusive_unbalanced')

	def test_staged_inputs_modified_during_execution(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d);(p/'i').write_bytes(b'1234');(p/'o').write_bytes(b'4321')
			m={'groups_x':1,'bindings':[{'binding':0,'type':'storage','input':str(p/'i'),'input_sha256':bench.digest(p/'i'),'expected':str(p/'o')}]}
			a=SimpleNamespace(samples=1,warmup=0,arm_timeout=1)
			def fake(*args,**kwargs):
				(p/'i').write_bytes(b'xxxx');return '{}'
			with patch.object(bench,'execute',fake):
				with self.assertRaisesRegex(ValueError,'changed during execution'):bench.run_arm('fake','s',m,{'index':0},a,p/'arm',float('inf'))

	def test_false_identical_output_claim(self):
		r=raw([row()]);r['candidate']['benchmarks'][0]['correctness_digest']='different'
		self.assertEqual(auto_pr.compact(r)['verdict']['status'],'inconclusive')

	def test_hidden_raw_correctness_error(self):
		r=raw([row(),row('b')]);r['candidate']['benchmarks'][1]['status']='failed_correctness'
		self.assertEqual(auto_pr.compact(r)['verdict']['status'],'failed')

	def test_wrong_profile_or_pr_is_rejected(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d);binary=p/'fake';binary.write_bytes(b'fake');out=p/'out';out.mkdir()
			a=SimpleNamespace(binary=str(binary),pr=469,pr_repo='lobomfz/VIctory-xmem',cpu_only=True,base_commit=None,suite=None,no_auto_flags=False,base_env=[],cand_env=[],offline=False,quick_only=False)
			def fake(cmd,cwd,log,deadline):
				r=raw([row()],rounds=1);r['pr_info']['number']=999
				bench.atomic_json(Path(cmd[cmd.index('--out')+1])/'results.json',r);return 0
			with patch.object(auto_pr,'run_logged',fake):
				self.assertNotEqual(auto_pr.run_pr_inner(a,p,out,bench.time.monotonic()+120,{}),0)
			self.assertFalse((out/'pr-comment.md').exists())
			self.assertEqual(json.loads((out/'quick'/'ai-summary.json').read_text())['verdict']['status'],'invalid')

	def test_complete_native_wrapper_flow(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d);binary=p/'fake';binary.write_bytes(b'fake');out=p/'out';out.mkdir()
			a=SimpleNamespace(binary=str(binary),pr=469,pr_repo='lobomfz/VIctory-xmem',cpu_only=True,base_commit=None,suite=None,no_auto_flags=False,base_env=[],cand_env=[],offline=False,quick_only=False)
			phases=[]
			def fake(cmd,cwd,log,deadline):
				profile=cmd[cmd.index('--profile')+1];phases.append(profile)
				r=raw([row()],rounds=1 if profile=='quick' else 4)
				for side in ('baseline','candidate'):r[side]['profile']=profile
				if profile=='standard':self.assertIn('--offline',cmd)
				bench.atomic_json(Path(cmd[cmd.index('--out')+1])/'results.json',r);return 0
			with patch.object(auto_pr,'run_logged',fake):
				self.assertEqual(auto_pr.run_pr_inner(a,p,out,bench.time.monotonic()+120,{}),0)
			self.assertEqual(phases,['quick','standard'])
			self.assertIn('IMPROVEMENT DETECTED',(out/'pr-comment.md').read_text())
			self.assertEqual(json.loads((out/'ai-summary.json').read_text())['status'],'complete')

	def test_native_wrapper_failed_standard_never_publishes(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d);binary=p/'fake';binary.write_bytes(b'fake');out=p/'out';out.mkdir()
			a=SimpleNamespace(binary=str(binary),pr=469,pr_repo='lobomfz/VIctory-xmem',cpu_only=True,base_commit=None,suite=None,no_auto_flags=False,base_env=[],cand_env=[],offline=False,quick_only=False)
			def fake(cmd,cwd,log,deadline):
				profile=cmd[cmd.index('--profile')+1];r=raw([row()],rounds=1 if profile=='quick' else 4)
				for side in ('baseline','candidate'):r[side]['profile']=profile
				bench.atomic_json(Path(cmd[cmd.index('--out')+1])/'results.json',r);return 4 if profile=='standard' else 0
			with patch.object(auto_pr,'run_logged',fake):
				self.assertEqual(auto_pr.run_pr_inner(a,p,out,bench.time.monotonic()+120,{}),4)
			self.assertFalse((out/'pr-comment.md').exists())
			self.assertEqual(json.loads((out/'ai-summary.json').read_text())['status'],'standard_failed')

	def test_public_report_flags_and_limits(self):
		r=raw([row()]);r['candidate_env']=['VICTORY_TEST=1']
		s=auto_pr.compact(r);t=auto_pr.public_comment(s)
		self.assertIn('VICTORY_TEST=1',t);self.assertIn('fixed ABBA',t)


	def test_portable_orchestration_lock_is_distinct(self):
		with tempfile.TemporaryDirectory() as d:
			with patch.object(bench.tempfile,'gettempdir',return_value=d):
				with bench.renderer_lock(scope='orchestration'):
					with bench.renderer_lock():
						with self.assertRaises(RuntimeError):
							with bench.renderer_lock():pass
					with self.assertRaises(RuntimeError):
						with bench.renderer_lock(scope='orchestration'):pass

	def test_portable_wrapper_ignores_only_its_generated_export_paths(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d);binary=p/'fake';binary.write_bytes(b'fake');out=p/'out';out.mkdir()
			a=SimpleNamespace(binary=str(binary),pr=469,pr_repo='lobomfz/VIctory-xmem',cpu_only=False,base_commit=None,suite=None,no_auto_flags=False,base_env=[],cand_env=[],offline=False,quick_only=False)
			def fake(cmd,cwd,log,deadline):
				profile=cmd[cmd.index('--profile')+1];folder=Path(cmd[cmd.index('--out')+1])
				r=raw([row()],rounds=1 if profile=='quick' else 4)
				for side,arm in (('baseline','base'),('candidate','candidate')):
					r[side]['profile']=profile
					r[side+'_env']=['BENCH_EXPORT_DXIL_DIR='+str(folder/('portable-root-uav-'+profile)/arm),'BENCH_EXPORT_DXIL_FIXTURE=portable-root_uav','VICTORY_MESH_OPT=3']
				bench.atomic_json(folder/'results.json',r);return 0
			with patch.object(auto_pr,'run_logged',fake):
				self.assertEqual(auto_pr.run_pr_inner(a,p,out,bench.time.monotonic()+120,{}),0)
			self.assertTrue((out/'pr-comment.md').is_file())
			flags=['BENCH_EXPORT_DXIL_DIR='+str(p/'external'),'BENCH_EXPORT_DXIL_FIXTURE=portable-root_uav','VICTORY_MESH_OPT=3']
			self.assertEqual(auto_pr.comparable_env(flags,out/'quick','base',[]),flags)
			generated=['BENCH_EXPORT_DXIL_DIR='+str(out/'quick'/'portable-root-uav-quick'/'base'),'BENCH_EXPORT_DXIL_FIXTURE=portable-root_uav']
			self.assertEqual(auto_pr.comparable_env(generated,out/'quick','base',generated),generated)
			self.assertNotEqual(auto_pr.comparable_env(generated+['VICTORY_MESH_OPT=0'],out/'quick','base',[]),auto_pr.comparable_env(generated+['VICTORY_MESH_OPT=3'],out/'quick','base',[]))


	def test_portable_report_keeps_fixture_scope_and_pins_evidence(self):
		with tempfile.TemporaryDirectory() as d:
			folder=Path(d);native=raw([row()]);base=native['pr_info']['base_sha'];head=native['pr_info']['head_sha']
			bench.atomic_json(folder/'results.json',native)
			root=folder/'portable-root-uav-test'/'comparison'
			(root/'comparison').mkdir(parents=True)
			(root/'base.spv').write_bytes(b'same shader');(root/'candidate.spv').write_bytes(b'same shader')
			# Artificial report fixture, never a GPU execution claim.
			from root_uav_fixture import GUEST_SHA256
			from nextgen.paging_evidence import recompute_timing
			sha=bench.digest(root/'base.spv');guest=GUEST_SHA256
			oracle=root.parent/'oracle';oracle.mkdir()
			canary=0xA6A7A8A9
			(oracle/'user.bin').write_bytes(struct.pack('<4I',0,0,16,0))
			(oracle/'uav-in.bin').write_bytes(struct.pack('<40I',*([canary]*40)))
			(oracle/'uav-expected.bin').write_bytes(struct.pack('<40I',*([canary]*4+list(range(1,33))+[canary]*4)))
			bindings=[{'set':0,'binding':0,'type':'uniform','input':'user.bin','expected':'user.bin'},
				{'set':1,'binding':0,'type':'storage','input':'uav-in.bin','expected':'uav-expected.bin'}]
			manifest={'protocol':1,'local_size':[32,1,1],'groups_x':1,'guest_sha256':guest,'bindings':bindings}
			bench.atomic_json(oracle/'manifest.json',manifest)
			hashes={f'{bench.manifest_binding_key(b)}/{kind}':bench.digest(oracle/b[kind]) for b in bindings for kind in ('input','expected')}
			expected={bench.manifest_binding_key(b):hashes[f'{bench.manifest_binding_key(b)}/expected'] for b in bindings}
			device={'name':'test device','software':True,'device_type':4,'timestamp_bits':0}
			provenance={'fixture':'portable-root_uav','converter_id':'b540c8a2484eecc7c2155994c806bbd8a8706f41','guest_sha256':guest,'manifest_sha256':bench.digest(oracle/'manifest.json'),'oracle_data_sha256':hashes,'arms':{side:{'revision':rev,'spirv_sha256':sha,'guest_sha256':guest,'export_blake3_verified':True} for side,rev in (('base',base),('candidate',head))}}
			requested={'blocks':4,'samples':15,'warmup':4}
			counts={'blocks':1,'samples':5,'warmup':2}
			identity={'base_revision':base,'candidate_revision':head,'base':{'sha256':sha},'candidate':{'sha256':sha},'fixture_sha256':provenance['manifest_sha256'],'data_sha256':hashes,'device':device,'profile':native['baseline']['profile'],**counts,'requested':requested,'icd_environment':{}}
			run=root/'comparison';block=[]
			for idx in range(4):
				rel=f'block-00-test/{idx}';arm_dir=run/rel;arm_dir.mkdir(parents=True)
				arm={'shader_sha256':sha,'device_info':device,'correctness':'exact_bytes','output_sha256':expected,'artifact_dir':rel,'timestamp_ms':[],'submit_wall_ms':[1.0]*5,
					'runner_protocol':3,'memory_class':'host_visible','buffer_memory_flags':[6,6],'dispatch_groups_x':1,'allocated_buffer_bytes':176,'init_ms':0.1,'compile_ms':0.1}
				for b in bindings:(arm_dir/(bench.manifest_binding_key(b)+'.bin')).write_bytes((oracle/b['expected']).read_bytes())
				bench.atomic_json(arm_dir/'result.json',arm);block.append(arm)
			evidence={'correctness':'exact_bytes_against_manifest_oracle','evidence':'software_execution','identical_spirv':True,'requested_profile_counts':requested,'executed_profile_counts':counts}
			raw_report={**evidence,'identity':identity,'blocks':[block],'completed_blocks':1,'schedule':['ABBA'],'resumed_session':False}
			ts,wall,quality=recompute_timing(raw_report)
			evidence.update(timestamp_comparison=ts,wall_comparison=wall,timestamp_quality=quality)
			raw_report.update(evidence)
			summary={**evidence,'status':'complete','fixture':'portable-root_uav','base_revision':base,'candidate_revision':head,'base_sha256':sha,'candidate_sha256':sha,'device':device}
			bench.atomic_json(run/'checkpoint.json',{'version':5,'identity':identity,'blocks':[block]})
			bench.atomic_json(run/'attempt.json',{'status':'complete'})
			bench.atomic_json(root/'production-provenance.json',provenance)
			bench.atomic_json(run/'results.json',raw_report)
			bench.atomic_json(root/'ai-summary.json',summary)
			compact=auto_pr.summarize(folder/'results.json')
			self.assertEqual(compact['verdict'],auto_pr.compact(native)['verdict'])
			self.assertEqual(compact['portable_gpu']['code_comparison'],'identical_control')
			self.assertEqual(compact['portable_gpu']['activation'],'not_established_for_pr')
			self.assertEqual(compact['portable_gpu']['timing_verification'],'recomputed_from_raw_arms')
			self.assertEqual(compact['portable_gpu']['verified_raw_arms'],4)
			output=run/block[0]['artifact_dir']/'1-0.bin'
			original=output.read_bytes();output.write_bytes(b'wrong')
			self.assertEqual(auto_pr.summarize(folder/'results.json')['portable_gpu']['status'],'incomplete_or_invalid')
			output.write_bytes(original)
			summary['wall_comparison']['classification']='improved'
			raw_report['wall_comparison']=summary['wall_comparison']
			bench.atomic_json(run/'results.json',raw_report);bench.atomic_json(root/'ai-summary.json',summary)
			self.assertEqual(auto_pr.summarize(folder/'results.json')['portable_gpu']['status'],'incomplete_or_invalid')
			ts,wall,quality=recompute_timing(raw_report)
			summary['wall_comparison']=wall;raw_report['wall_comparison']=wall
			bench.atomic_json(run/'results.json',raw_report);bench.atomic_json(root/'ai-summary.json',summary)
			self.assertEqual(auto_pr.portable_evidence(folder,dict(compact,base_profile='wrong'))['status'],'incomplete_or_invalid')
			self.assertIn('mesh, RT and gameplay coverage not established',auto_pr.public_comment(compact))
			summary['candidate_revision']='f'*40;bench.atomic_json(root/'ai-summary.json',summary)
			self.assertEqual(auto_pr.summarize(folder/'results.json')['portable_gpu']['status'],'incomplete_or_invalid')
			summary['candidate_revision']=head;bench.atomic_json(root/'ai-summary.json',summary)
			(root/'candidate.spv').write_bytes(b'changed')
			self.assertEqual(auto_pr.summarize(folder/'results.json')['portable_gpu']['status'],'incomplete_or_invalid')

	def test_portable_evidence_absent_or_ambiguous(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)
			self.assertEqual(auto_pr.portable_evidence(p,{})['status'],'not_run')
			(p/'portable-root-uav-1').mkdir();(p/'portable-root-uav-2').mkdir()
			self.assertEqual(auto_pr.portable_evidence(p,{})['status'],'invalid')

if __name__=='__main__':unittest.main()
