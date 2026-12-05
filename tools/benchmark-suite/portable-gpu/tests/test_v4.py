import json
import sys
import tempfile
import time
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

HERE=Path(__file__).resolve().parents[1]
sys.path.insert(0,str(HERE))
import bench
import verdict
import auto_pr
import control_fixture
import production_pair


def row(name='a',cls='Improvement',eq='identical',delta=-10,ci=(-12,-8),gpu=False):
	return {'name':name,'suite':'shaders','is_gpu':gpu,'baseline_status':'passed','candidate_status':'passed','baseline_median_ms':1,'candidate_median_ms':1+delta/100,'change_pct':delta,'confidence':{'blocks':4,'ci_low_pct':ci[0],'ci_high_pct':ci[1]},'equivalence':eq,'classification':cls,'note':''}


def raw(rows,coverage='Verified',rounds=4,base_extra=None,cand_extra=None):
	env={'git_commit':'a'*40,'os':'macos','arch':'aarch64','cpu_model':'test CPU','cpu_cores':10,'rustc_version':'test'}
	def make_bench(r,side,extra):
		value=1 if side=='baseline' else 1+r['change_pct']/100
		return {'name':r['name'],'extra':extra or {},'status':'passed','correctness_ok':True,'correctness_digest':'mock-digest','workload_version':1,'seed':'322','is_gpu':r['is_gpu'],'warmup_iters':1,'measured_iters':2*rounds,'run_medians_ms':[value]*(2*rounds),'samples_ms':[value]*(2*rounds)}
	return {'compatible':True,'rounds':2*rounds,'interleaved':True,'schedule':['A','B','B','A']*rounds,'coverage':{'status':coverage},'pr_info':{'number':469,'base_sha':'a'*40,'head_sha':'b'*40},'deltas':rows,'baseline':{'profile':'standard','environment':env,'benchmarks':[make_bench(r,'baseline',base_extra) for r in rows]},'candidate':{'profile':'standard','environment':{**env,'git_commit':'b'*40},'benchmarks':[make_bench(r,'candidate',cand_extra) for r in rows]}}


class V4Tests(unittest.TestCase):
	def test_real_protocol_names_improvement(self):
		r=auto_pr.compact(raw([row()]));self.assertEqual(r['verdict']['status'],'improved');self.assertIn('IMPROVEMENT DETECTED',auto_pr.public_comment(r))
		self.assertIn('| 1 | 0.9 | -10.00% |',auto_pr.public_comment(r))

	def test_real_protocol_names_regression_mixed(self):
		r=auto_pr.compact(raw([row(),row('b','Regression',delta=10,ci=(5,15))]));self.assertEqual(r['verdict']['status'],'mixed')
		self.assertEqual(r['verdict']['counts']['regressed'],1)

	def test_real_protocol_names_failed_and_doc_only(self):
		r=auto_pr.compact(raw([row(cls='Failed correctness validation')]));self.assertEqual(r['verdict']['status'],'failed');self.assertEqual(auto_pr.assess(r),'failed_correctness_or_execution')
		r=auto_pr.compact(raw([],coverage='No changed runtime code'));self.assertEqual(r['verdict']['status'],'not_applicable');self.assertEqual(auto_pr.assess(r),'documentation_only')

	def test_unverified_semantics_never_confirmed_win(self):
		r=auto_pr.compact(raw([row(eq='struct_valid_unverified')]));self.assertEqual(r['verdict']['status'],'inconclusive')
		r=auto_pr.compact(raw([row(eq='diverged')]));self.assertEqual(r['verdict']['status'],'failed')

	def test_runs_per_arm_matches_rust_schedule(self):
		r=raw([row()])
		self.assertEqual(r['rounds'],8)
		self.assertIsNone(auto_pr.compact(r)['rows'][0]['review_gate'])
		for wrong in (4,7,9,16):
			r['rounds']=wrong
			self.assertIn('schedule',auto_pr.compact(r)['rows'][0]['review_gate'])
		r=raw([row()],rounds=1)
		self.assertEqual(r['rounds'],2)
		self.assertIn('fewer than four',auto_pr.compact(r)['rows'][0]['review_gate'])

	def test_quick_no_confirmed_win(self):
		self.assertEqual(auto_pr.compact(raw([row()],rounds=1))['verdict']['status'],'inconclusive')
		self.assertEqual(auto_pr.compact(raw([row(delta=-3,ci=(-5,-1))]))['verdict']['status'],'inconclusive')

	def test_no_difference_is_not_equivalence(self):
		r=auto_pr.compact(raw([row(cls='No significant difference',delta=0,ci=(-3,3))]));self.assertEqual(r['verdict']['status'],'no_detected_difference')

	def test_software_never_hardware_win(self):
		e={'gpu_mode':'software','gpu_adapter':'WARP','gpu_device_id':'123','gpu_workload':'test','time_source':'d3d12_queue_timestamps'}
		r=auto_pr.compact(raw([row(gpu=True)],base_extra=e,cand_extra=e));self.assertEqual(r['verdict']['status'],'inconclusive');self.assertEqual(r['rows'][0]['execution_kind'],'software_execution')
		e['gpu_mode']='hardware';e['gpu_adapter']='Radeon RX';r=auto_pr.compact(raw([row(gpu=True)],base_extra=e,cand_extra={**e,'gpu_device_id':'456'}));self.assertEqual(r['verdict']['status'],'inconclusive')

	def test_unsupported_is_not_a_correctness_failure(self):
		r=raw([row(cls='Unsupported')]);r['deltas'][0]['candidate_status']='unsupported';r['candidate']['benchmarks'][0].update(status='unsupported',correctness_ok=False);r=auto_pr.compact(r);self.assertEqual(r['verdict']['counts']['unsupported'],1);self.assertEqual(r['verdict']['counts']['failed'],0)

	def test_native_gpu_verified(self):
		e={'gpu_mode':'hardware','gpu_adapter':'Radeon RX','gpu_device_id':'123','gpu_workload':'test','time_source':'d3d12_queue_timestamps'}
		r=auto_pr.compact(raw([row(gpu=True)],base_extra=e,cand_extra=e));self.assertEqual(r['verdict']['status'],'improved')
		r=auto_pr.compact(raw([row(gpu=True)],base_extra=e,cand_extra={**e,'gpu_workload':'different'}));self.assertEqual(r['verdict']['status'],'inconclusive')

	def test_native_failure_exit_not_publishable(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'results.json';bench.atomic_json(p,raw([row()]));r=auto_pr.summarize(p,exit_code=4);self.assertEqual(r['verdict']['status'],'failed')
			self.assertIn('no publishable verdict',(p.parent/'review.html').read_text())

	def test_cross_host_incompatible(self):
		r=raw([row()]);r['candidate']['environment']['cpu_model']='different';r=auto_pr.compact(r);self.assertFalse(r['compatible']);self.assertEqual(r['verdict']['status'],'invalid')

	def test_balanced_order_removes_position_bias(self):
		# middle positions are 20% faster for both revisions; ABBA alone would report a false win
		b=[{'timestamp_ms':[v]} for v in (100,80,80,100)]
		self.assertEqual(bench.paired_summary([b]*4,'timestamp_ms')['classification'],'improved')
		r=bench.paired_summary([b]*4,'timestamp_ms',balanced=True);self.assertAlmostEqual(r['paired_change_pct'],0);self.assertNotEqual(r['classification'],'improved')

	def test_candidate_drift_rejects(self):
		b=[{'timestamp_ms':[v]} for v in (100,50,80,100)]
		self.assertEqual(bench.paired_summary([b]*4,'timestamp_ms')['classification'],'inconclusive_drift')

	def test_resolution_margin(self):
		b=[{'timestamp_ms':[v]} for v in (100,96,96,100)]
		self.assertEqual(bench.paired_summary([b]*4,'timestamp_ms',resolution_ms=2)['classification'],'inconclusive')

	def test_duplicate_blocks_cannot_resume(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d);device={'timestamp_bits':64};identity={'base':{'sha256':'a'},'candidate':{'sha256':'a'}};data=b'good';(p/'oracle').write_bytes(data);h=bench.digest(p/'oracle');manifest={'groups_x':1,'bindings':[{'binding':0,'expected_sha256':h}]};a=SimpleNamespace(blocks=4,samples=1)
			block=[]
			for i in range(4):
				folder=p/'block-00-test'/str(i);folder.mkdir(parents=True);(folder/'0.bin').write_bytes(data)
				arm={'device_info':device,'correctness':'exact_bytes','output_sha256':{'0':h},'shader_sha256':'a','timestamp_ms':[1],'submit_wall_ms':[2],'allocated_buffer_bytes':4,'compile_ms':1,'init_ms':0,'runner_protocol':3,'memory_class':'host_visible','buffer_memory_flags':[6],'dispatch_groups_x':1,'artifact_dir':folder.relative_to(p).as_posix()};bench.atomic_json(folder/'result.json',arm);block.append(arm)
			cp={'version':bench.CHECKPOINT_VERSION,'identity':identity,'created_unix':time.time(),'blocks':[block,block]}
			with self.assertRaisesRegex(ValueError,'duplicate or incorrect'):bench.validate_checkpoint(cp,identity,manifest,device,a,p)

	def test_failed_preflight_removes_old_success(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d);a=SimpleNamespace(out=p,resume=True,budget=60)
			for name in ('results.json','summary.md','report.html','ai-summary.json'):(p/name).write_text('old success')
			with patch.object(bench,'compare_locked',side_effect=ValueError('bad input')):
				with self.assertRaisesRegex(ValueError,'bad input'):bench.compare(a)
			for name in ('results.json','summary.md','report.html'):self.assertFalse((p/name).exists())
			self.assertEqual(json.loads((p/'ai-summary.json').read_text())['status'],'incomplete_or_failed')

	def test_renderer_lock_contention(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'lock'
			with bench.renderer_lock(p):
				with self.assertRaisesRegex(RuntimeError,'another portable'):
					with bench.renderer_lock(p):pass
			with bench.renderer_lock(p):pass

	def test_html_escaped_and_data_present(self):
		r=auto_pr.compact(raw([row(name='<script>bad</script>')]));
		with tempfile.TemporaryDirectory() as d:
			auto_pr.write_review_report(r,d);h=(Path(d)/'review.html').read_text();self.assertNotIn('<script>',h);self.assertIn('&lt;script&gt;',h);self.assertIn('IMPROVEMENT DETECTED',h)

	def test_control_size_checked_even_with_validator(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d);bench.atomic_json(p/'fixture.json',control_fixture.generate(p,1));m,_=bench.validate_manifest(p/'fixture.json');m['groups_x']=2
			with patch.object(bench,'execute') as f:
				with self.assertRaisesRegex(ValueError,'buffer length'):bench.prepare_shader(p/'affine.spv',m,'validator')
				f.assert_not_called()

	def test_production_requires_clean_export_marker(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d);f='test';(p/'revision.txt').write_text('a'*40);(p/'seed.txt').write_text('322');(p/'shader-switches.txt').write_text('');(p/f'{f}.guest.bin').write_bytes(b'guest');(p/f'{f}.dxil').write_bytes(b'dxil');(p/'index.tsv').write_text('fixture\tguest_bytes\tdxil_bytes\tdxil_blake3\n'+f+'\t5\t4\t'+'0'*64+'\n')
			with self.assertRaisesRegex(ValueError,'clean-source evidence'):production_pair.read_export(p,f,'a'*40,verify_digest=True)
			(p/'source-evidence.txt').write_text('harness_pinned_clean_snapshot')
			with patch.object(production_pair,'verify_blake3') as verify:
				r=production_pair.read_export(p,f,'a'*40,verify_digest=True);self.assertTrue(r['export_blake3_verified']);verify.assert_called_once()

	def test_production_export_hash_verified(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d);(p/'file').write_bytes(b'data')
			# force the command-line verification path; no dependency required in tests
			with patch.dict(sys.modules,{'blake3':None}),patch.object(bench.shutil,'which',return_value='/b3sum'),patch.object(bench,'execute',return_value='actual  file'):
				with self.assertRaisesRegex(ValueError,'BLAKE3 mismatch'):production_pair.verify_blake3(p/'file','different')
				production_pair.verify_blake3(p/'file','actual')

if __name__=='__main__':unittest.main()
