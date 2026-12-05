import json
import os
import struct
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
import control_fixture
import auto_pr


class V3Tests(unittest.TestCase):
	def test_known_control_bytes_and_oracle(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d);m=control_fixture.generate(p,1)
			self.assertEqual(m['local_size'],[64,1,1]);self.assertEqual(m['groups_x'],1)
			self.assertEqual(bench.inspect_spirv(p/'affine.spv')['bindings'],{'0':'storage'})
			self.assertNotEqual(bench.digest(p/'affine.spv'),bench.digest(p/'wrong.spv'))
			vals=struct.unpack('<64I',(p/'input.bin').read_bytes())
			self.assertEqual(struct.unpack('<64I',(p/'expected.bin').read_bytes()),tuple((x*1664525+1013904223)%2**32 for x in vals))
			before=bench.digest(p/'input.bin');control_fixture.generate(p,1);self.assertEqual(bench.digest(p/'input.bin'),before)

	def test_only_known_controls_can_skip_external_validator(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d);bench.atomic_json(p/'fixture.json',control_fixture.generate(p,1));m,_=bench.validate_manifest(p/'fixture.json')
			bench.prepare_shader(p/'affine.spv',m,None)
			(p/'another.spv').write_bytes(control_fixture.affine_spirv(1234))
			with self.assertRaisesRegex(ValueError,'spirv-val required'):bench.prepare_shader(p/'another.spv',m,None)
			m['groups_x']=2
			with self.assertRaisesRegex(ValueError,'buffer length'):bench.prepare_shader(p/'affine.spv',m,None)

	def test_timestamp_wrap_and_clock(self):
		arm={'timestamp_ms':[0.01],'submit_wall_ms':[0.02]}
		self.assertEqual(bench.timestamp_quality([[arm]*4],{'timestamp_bits':8,'timestamp_period_ns':1}),'inconclusive_timestamp_wrap')
		self.assertIsNone(bench.timestamp_quality([[arm]*4],{'timestamp_bits':64,'timestamp_period_ns':1}))
		arm['timestamp_ms']=[5]
		self.assertEqual(bench.timestamp_quality([[arm]*4],{'timestamp_bits':64,'timestamp_period_ns':1}),'inconclusive_timestamp_clock')
		self.assertEqual(bench.timestamp_quality([[arm]*4],{'timestamp_bits':0,'timestamp_period_ns':1}),'unavailable')

	def test_production_input_pinning(self):
		a=SimpleNamespace(expected_inputs={'manifest_sha256':'m','data_sha256':{'0/input':'i'},'base_sha256':'a','candidate_sha256':'b'})
		bench.verify_expected_inputs(a,'m',{'0/input':'i'},'a','b')
		with self.assertRaisesRegex(ValueError,'changed after conversion'):bench.verify_expected_inputs(a,'m',{'0/input':'changed'},'a','b')
		with self.assertRaisesRegex(ValueError,'changed after conversion'):bench.verify_expected_inputs(a,'m',{'0/input':'i'},'a','changed')

	def test_compact_exact_counts_and_no_fps_inference(self):
		a={'status':'passed','workload_version':2,'seed':'1','measured_iters':2,'extra':{'dxil_bytes':'9007199254740993','unused':'11','fps':'100'},'micro_metrics':{'latency_p99_us':1.2},'frame_metrics':{'synthetic_avg_fps':30}}
		b={**a,'extra':{**a['extra'],'dxil_bytes':'9007199254740992','unused':'12','fps':'120'},'micro_metrics':{'latency_p99_us':1.0},'frame_metrics':{'synthetic_avg_fps':40}}
		m=auto_pr.supplemental_metrics(a,b)
		self.assertEqual(m['extra.dxil_bytes']['change'],-1);self.assertNotIn('extra.fps',m);self.assertNotIn('frame_metrics.synthetic_avg_fps',m)
		self.assertEqual(auto_pr.supplemental_metrics(a,{**b,'seed':'2'}),{})

	def test_conversion_failure_leaves_no_spirv(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d);(p/'dxil').write_bytes(b'dxil');(p/'converter').write_bytes(b'fake');a=SimpleNamespace(dxil=p/'dxil',out=p/'out.spv',command=[str(p/'converter'),'{input}','{output}'],budget=30)
			def converter(args,timeout=60):
				Path(args[-1]).write_bytes(b'invalid spirv');raise RuntimeError('converter failed')
			with patch.object(bench,'execute',side_effect=converter):
				with self.assertRaisesRegex(RuntimeError,'converter failed'):bench.convert(a)
			self.assertFalse(a.out.exists());self.assertFalse(a.out.with_suffix('.provenance.json').exists())

	def test_run_arm_checks_staged_input(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d);(p/'in').write_bytes(b'changed');m={'groups_x':1,'bindings':[{'binding':0,'type':'storage','input':str(p/'in'),'input_sha256':'old'}]}
			a=SimpleNamespace(samples=1,warmup=0,arm_timeout=1)
			with patch.object(bench,'execute') as f:
				with self.assertRaisesRegex(ValueError,'staged buffer'):bench.run_arm('runner','shader',m,{'index':0},a,p/'arm',float('inf'))
				f.assert_not_called()

	def test_identical_fast_path_and_resume_artifact_integrity(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d);bench.atomic_json(p/'fixture.json',control_fixture.generate(p,1));(p/'runner').write_bytes(b'mock')
			device={'index':0,'queue_family':0,'software':False,'device_type':1,'timestamp_bits':64,'timestamp_period_ns':1,'device':'mock'}
			a=SimpleNamespace(runner=p/'runner',mode='hardware',device=None,manifest=p/'fixture.json',base=p/'affine.spv',candidate=p/'affine.spv',out=p/'out',samples=15,warmup=4,profile='standard',blocks=4,budget=60,arm_timeout=30,resume=False,base_revision='a'*40,candidate_revision='b'*40)
			calls=[]
			def fake(cmd,timeout=60,cwd=None):
				if cmd[1]=='--version':return 'mock validator'
				if cmd[0]=='validator':calls.append(cmd);return ''
				calls.append(cmd);(Path(cmd[8])/'0.bin').write_bytes((p/'expected.bin').read_bytes())
				return json.dumps({'device_info':device,'timestamp_ms':[1]*cmd[5],'submit_wall_ms':[2]*cmd[5],'allocated_buffer_bytes':256,'compile_ms':0.5,'buffer_memory_flags':[6],'init_ms':0.2,'memory_class':'host_visible','dispatch_groups_x':1,'runner_protocol':3})
			with patch.object(bench,'devices',return_value=[device]),patch.object(bench,'find_tool',return_value='validator'),patch.object(bench,'execute',side_effect=fake):
				bench.compare(a);r=json.loads((a.out/'ai-summary.json').read_text());self.assertEqual(len(calls),6) # two shader validation calls + four arms
				self.assertEqual(r['completed_blocks'],1);self.assertEqual(r['timestamp_comparison']['classification'],'identical_spirv_control')
				self.assertEqual(r['requested_profile_counts']['blocks'],4)
				cp=json.loads((a.out/'checkpoint.json').read_text());target=a.out/cp['blocks'][0][0]['artifact_dir']/'0.bin';target.write_bytes(b'changed')
				a.resume=True
				with self.assertRaisesRegex(ValueError,'output artifact differs'):bench.compare(a)
				self.assertEqual(json.loads((a.out/'ai-summary.json').read_text())['status'],'incomplete_or_failed')

if __name__=='__main__':unittest.main()
