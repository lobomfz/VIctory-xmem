import ast
import hashlib
import importlib.util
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
import auto_pr
import production_pair


class ReviewTests(unittest.TestCase):
	def test_virtual_not_hardware(self):
		d={'index':1,'queue_family':0,'software':False,'device_type':3,'timestamp_bits':64}
		with self.assertRaises(RuntimeError): bench.choose_device([d],'hardware')
		with self.assertRaises(RuntimeError): bench.choose_device([d],'auto')
		self.assertEqual(bench.choose_device([d],'auto',1),d)

	def test_old_vulkan_device(self):
		d={'index':1,'queue_family':0,'software':False,'device_type':1,'timestamp_bits':64,'api_version':0x400000}
		with self.assertRaises(RuntimeError): bench.choose_device([d],'hardware')

	def test_timestamp_drift(self):
		block=[{'timestamp_ms':[x]} for x in (100,70,70,120)]
		self.assertEqual(bench.paired_summary([block]*4,'timestamp_ms')['classification'],'inconclusive_drift')

	def test_atomic_json_failure_cleanup(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'data.json'
			bench.atomic_json(p,{'ok':True})
			with self.assertRaises(ValueError): bench.atomic_json(p,{'bad':float('nan')})
			self.assertEqual(json.loads(p.read_text()),{'ok':True})
			self.assertEqual(list(Path(d).iterdir()),[p])

	def test_snapshot_mismatch(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d); (p/'i').write_bytes(b'abcd');old=bench.digest(p/'i');(p/'i').write_bytes(b'efgh')
			with self.assertRaisesRegex(ValueError,'changed while staging'): bench.snapshot_file(p/'i',p/'staged',old)

	def test_checkpoint_arm_order(self):
		device={'timestamp_bits':64};identity={'base':{'sha256':'a'},'candidate':{'sha256':'b'}};manifest={'bindings':[{'binding':0,'expected_sha256':'c'}]};a=SimpleNamespace(blocks=4,samples=1)
		def arm(shader): return {'device_info':device,'correctness':'exact_bytes','output_sha256':{'0':'c'},'shader_sha256':shader,'timestamp_ms':[1],'submit_wall_ms':[2],'allocated_buffer_bytes':4,'compile_ms':1}
		cp={'version':bench.CHECKPOINT_VERSION,'identity':identity,'created_unix':time.time(),'blocks':[[arm(x) for x in 'abba']]}
		self.assertEqual(len(bench.validate_checkpoint(cp,identity,manifest,device,a)),1)
		cp['blocks'][0][0]['shader_sha256']='b'
		with self.assertRaisesRegex(ValueError,'arm identity'): bench.validate_checkpoint(cp,identity,manifest,device,a)
		cp['blocks'][0]=[arm(x) for x in 'aba']
		with self.assertRaisesRegex(ValueError,'incomplete'): bench.validate_checkpoint(cp,identity,manifest,device,a)

	def test_checkpoint_wrong_oracle_and_time(self):
		device={'timestamp_bits':0};identity={'base':{'sha256':'a'},'candidate':{'sha256':'b'}};manifest={'bindings':[{'binding':0,'expected_sha256':'c'}]};a=SimpleNamespace(blocks=4,samples=1)
		def arm(shader): return {'device_info':device,'correctness':'exact_bytes','output_sha256':{'0':'c'},'shader_sha256':shader,'timestamp_ms':[],'submit_wall_ms':[2],'allocated_buffer_bytes':4,'compile_ms':1}
		cp={'version':bench.CHECKPOINT_VERSION,'identity':identity,'created_unix':time.time(),'blocks':[[arm(x) for x in 'abba']]}
		cp['blocks'][0][1]['output_sha256']={'0':'wrong'}
		with self.assertRaisesRegex(ValueError,'correctness'): bench.validate_checkpoint(cp,identity,manifest,device,a)
		cp['created_unix']=time.time()+60
		with self.assertRaisesRegex(RuntimeError,'clock mismatch'): bench.validate_checkpoint(cp,identity,manifest,device,a)

	def test_assess_coverage_and_correctness(self):
		r={'compatible':True,'base_sha':'a'*40,'head_sha':'b'*40,'coverage':{'status':'partial'},'rows':[{'baseline_status':'passed','candidate_status':'unsupported'}]}
		self.assertEqual(auto_pr.assess(r),'no_comparable_workloads')
		r['rows'][0]['candidate_status']='failed_correctness';self.assertEqual(auto_pr.assess(r),'failed_correctness_or_execution')
		r['rows'][0]['candidate_status']='passed';r['rows'][0]['classification']='regression';self.assertEqual(auto_pr.assess(r),'comparable')

	def test_mismatched_guest_exports(self):
		with self.assertRaisesRegex(ValueError,'guest input'): production_pair.match_exports({'guest_sha256':'a','seed':'1'},{'guest_sha256':'b','seed':'1'})
		with self.assertRaisesRegex(ValueError,'seed'): production_pair.match_exports({'guest_sha256':'a','seed':'1'},{'guest_sha256':'a','seed':'2'})

	def test_read_export_exact_revision(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d);f='test';(p/'revision.txt').write_text('a'*40);(p/'seed.txt').write_text('322');(p/'shader-switches.txt').write_text('VICTORY_SHADER_OPT=1\n');(p/f'{f}.guest.bin').write_bytes(b'guest');(p/f'{f}.dxil').write_bytes(b'dxil');(p/'index.tsv').write_text('fixture\tguest_bytes\tdxil_bytes\tdxil_blake3\n'+f+'\t5\t4\t'+'0'*64+'\n')
			r=production_pair.read_export(p,f,'a'*40)
			self.assertEqual(r['guest_sha256'],hashlib.sha256(b'guest').hexdigest())
			with self.assertRaisesRegex(ValueError,'revision'): production_pair.read_export(p,f,'b'*40)
			(p/f'{f}.dxil').write_bytes(b'longer')
			with self.assertRaisesRegex(ValueError,'lengths'): production_pair.read_export(p,f,'a'*40)

	def test_timeout_budget(self):
		with self.assertRaises(TimeoutError): bench.remaining(time.monotonic()-1)
		self.assertLessEqual(bench.remaining(time.monotonic()+2,20),2)

	def test_malformed_spirv_operand(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'bad.spv';words=[0x07230203,0x00010300,0,20,0,(1<<16)|17];p.write_bytes(struct.pack('<6I',*words))
			with self.assertRaisesRegex(ValueError,'truncated'): bench.inspect_spirv(p)

	def test_complete_and_resume(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d); (p/'i.bin').write_bytes(b'abcd');(p/'e.bin').write_bytes(b'efgh');(p/'runner').write_bytes(b'runner')
			bench.atomic_json(p/'m.json',{'protocol':1,'groups_x':1,'local_size':[1,1,1],'bindings':[{'binding':0,'type':'storage','input':'i.bin','expected':'e.bin'}]})
			(p/'a.spv').write_bytes(b'a');(p/'b.spv').write_bytes(b'b')
			device={'index':0,'queue_family':0,'software':True,'device_type':4,'timestamp_bits':64,'timestamp_period_ns':1,'device':'mock'}
			a=SimpleNamespace(runner=p/'runner',mode='auto',device=None,manifest=p/'m.json',base=p/'a.spv',candidate=p/'b.spv',out=p/'out',samples=2,warmup=0,profile='quick',blocks=1,budget=60,arm_timeout=30,resume=False,base_revision='a'*40,candidate_revision='b'*40)
			def prepared(path,manifest,validator,deadline): return path,{'sha256':bench.digest(path),'target_env':'vulkan1.1'}
			def fake(cmd,timeout=60,cwd=None):
				if cmd[1]=='--version': return 'mock validator'
				(Path(cmd[8])/'0.bin').write_bytes(b'efgh')
				return json.dumps({'device_info':device,'timestamp_ms':[1,1],'submit_wall_ms':[2,2],'allocated_buffer_bytes':4,'compile_ms':0.5,'init_ms':0.2,'memory_class':'host_visible','buffer_memory_flags':[6],'dispatch_groups_x':1,'runner_protocol':3})
			with patch.object(bench,'devices',return_value=[device]),patch.object(bench,'prepare_shader',side_effect=prepared),patch.object(bench,'find_tool',return_value='validator'),patch.object(bench,'execute',side_effect=fake):
				bench.compare(a)
				r=json.loads((a.out/'ai-summary.json').read_text());self.assertEqual(r['evidence'],'software_execution');self.assertEqual(r['timestamp_comparison']['classification'],'descriptive_renderer_only');self.assertEqual(r['completed_blocks'],1)
				with self.assertRaises(RuntimeError): bench.compare(a)
				a.resume=True
				bench.compare(a)
				self.assertEqual(json.loads((a.out/'ai-summary.json').read_text())['completed_blocks'],1)

	def test_staged_installer_contexts(self):
		# use exact context strings embedded in installer, not a substitute for real Rust compile
		installer=HERE.parents[2]/'apply_upgrade.py'
		if not installer.is_file(): self.skipTest('installer-only test: run from extracted package')
		sp=importlib.util.spec_from_file_location('installer',installer);m=importlib.util.module_from_spec(sp);sp.loader.exec_module(m)
		source=installer.read_text();tree=ast.parse(source)
		groups={k:[] for k in ('pr.rs','main.rs','compare.rs','suites/shaders.rs')}
		for node in ast.walk(tree):
			if isinstance(node,ast.Call) and isinstance(node.func,ast.Name) and node.func.id=='replace_once' and len(node.args)==3 and isinstance(node.args[1],ast.Constant):
				line=node.lineno;name=None
				for l in reversed(source.splitlines()[:line]):
					if "p=changed['" in l:
						name=l.split("p=changed['",1)[1].split("']",1)[0];break
				groups[name].append(node.args[1].value)
		with tempfile.TemporaryDirectory() as d:
			root=Path(d);prefix=root/m.PREFIX/'src'
			for name,contexts in groups.items():
				p=prefix/name;p.parent.mkdir(parents=True,exist_ok=True);p.write_text('\n'.join(contexts))
			core=m.edits(root,'core');self.assertEqual(len(core),3)
			for path,old,new in core: path.write_text(new)
			self.assertTrue(all(old==new for _,old,new in m.edits(root,'core')))
			export=m.edits(root,'export');self.assertEqual(len(export),1);self.assertIn('revision.txt',export[0][2]);self.assertEqual(m.edits(root,'payload'),[])

if __name__=='__main__': unittest.main()
