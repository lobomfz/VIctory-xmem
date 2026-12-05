import time
import signal
import json
import hashlib
import math
import os
import platform
import random
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest
from contextlib import nullcontext
from unittest.mock import patch

HERE=Path(__file__).resolve().parents[1]
sys.path.insert(0,str(HERE))
import amd_isa
import calibrate
import common
import plan
import setup_tools
import spirv
import subgroup_patch
import subgroup_smoke
import descriptor_patch
import bindless_smoke
import mesh_export
import native_mesh
import feature_report
import guest_page_oracle
import launch_cached
import advanced_oracles
import smoke_evidence
import run_pr
import negative_evidence


def spv(stage=5,cap=1,extra=()):
	words=[0x07230203,0x00010300,0,10,0,(2<<16)|17,cap,(5<<16)|15,stage,1,0x6e69616d,0,*extra]
	return struct.pack(f'<{len(words)}I',*words)


class Basic(unittest.TestCase):
	def test_cached_launch_preserves_arguments_and_clears_its_trigger(self):
		argv = ['launch_cached', '--repo', '.', '--tools', 'tools.json', '--binary',
			'victory-bench', '--budget', '5', '--', '--pr', '467', '--out', 'result dir']
		env = {'BENCH_VULKAN_TOOLS': 'tools.json', 'BENCH_DXIL_SPIRV': 'verified-converter'}
		with patch.object(sys, 'argv', argv), \
				patch.object(launch_cached, 'cache_session', return_value=nullcontext(({}, env))) as cache, \
				patch.object(launch_cached, 'process', return_value=(7, None)) as run:
			self.assertEqual(launch_cached.main(), 7)
		cache.assert_called_once_with(Path('tools.json'), Path('.'))
		self.assertEqual(run.call_args.args[0], [Path('victory-bench'), '--pr', '467', '--out', 'result dir'])
		self.assertEqual(run.call_args.kwargs['env'], {'BENCH_DXIL_SPIRV': 'verified-converter'})

	def test_spirv_counts_direct_page_directory_load_sites(self):
		# Two loads use the directory. A third load uses unrelated storage.
		words = (
			4 << 16 | 71, 3, 34, 1, 4 << 16 | 71, 3, 33, 254,
			5 << 16 | 65, 2, 4, 3, 9,
			4 << 16 | 61, 2, 5, 4, 4 << 16 | 61, 2, 6, 4,
			4 << 16 | 61, 2, 7, 8,
		)
		with tempfile.TemporaryDirectory() as directory:
			path = Path(directory) / 'fixture.spv'
			path.write_bytes(spv(extra=words))
			self.assertEqual(spirv.inspect(path)['direct_descriptor_loads'], {'1:254': 2})

	def test_guest_page_memory_oracles_cover_repeated_and_crossing_addresses(self):
		page = guest_page_oracle.PAGE_BYTES
		for name, (_, offsets) in guest_page_oracle.FIXTURES.items():
			before, after = guest_page_oracle.memory_images(3, offsets)
			word = lambda image, at: struct.unpack_from('<I', image, at)[0]
			for group in range(1, 4):
				base = page * group
				self.assertEqual(word(after, base - 4) - word(before, base - 4),
					int(name.endswith('crossing')))
				self.assertEqual(word(after, base + 8) - word(before, base + 8),
					1 if name.endswith('crossing') else 2)
				self.assertEqual(before[base + 32:base + 36], after[base + 32:base + 36])
			self.assertEqual(before[-page:], after[-page:])
		with self.assertRaises(ValueError):
			guest_page_oracle.memory_images(129, (0,))

	def test_json_probe_separates_driver_diagnostics(self):
		cmd = [sys.executable, '-c', 'import sys; print("driver message", file=sys.stderr); print("{\\"devices\\": []}")']
		self.assertEqual(common.execute_json(cmd, common.deadline(5)), {'devices': []})
		cmd[2] += '; sys.exit(4)'
		with self.assertRaisesRegex(RuntimeError, 'exited 4: driver message'):
			common.execute_json(cmd, common.deadline(5))

	def test_json_atomic(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'data.json';common.atomic_json(p,{'x':1})
			self.assertEqual(common.load(p),{'x':1})
			with self.assertRaises(ValueError):common.atomic_json(p,{'x':math.nan})
			self.assertEqual(common.load(p),{'x':1});self.assertEqual(len(list(Path(d).iterdir())),1)

	def test_bad_json(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'data.json';p.write_text('{"a":NaN}')
			with self.assertRaises(ValueError):common.load(p)

	def test_overflow_json_number_rejected(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'data.json';p.write_text('{"nested":[1e999]}')
			with self.assertRaises(ValueError):common.load(p)

	def test_duplicate_json_keys_rejected(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'data.json';p.write_text('{"status":"failed","status":"complete"}')
			with self.assertRaises(ValueError):common.load(p)

	def test_timeout_and_exit(self):
		with self.assertRaises(subprocess.TimeoutExpired):common.execute([sys.executable,'-c','import time;time.sleep(5)'],common.deadline(.05))
		with self.assertRaises(RuntimeError):common.execute([sys.executable,'-c','raise SystemExit(4)'],common.deadline(5))
		self.assertEqual(common.execute([sys.executable,'-c','print(123)'],common.deadline(5)).strip(),'123')

	@unittest.skipIf(os.name=='nt','POSIX session test')
	def test_terminate_nested_session(self):
		with tempfile.TemporaryDirectory() as d:
			pidfile=Path(d)/'child.pid'
			parent="import subprocess,sys,time,pathlib; p=subprocess.Popen([sys.executable,'-c','import time;time.sleep(60)'],start_new_session=True); f=pathlib.Path(sys.argv[1]); f.with_suffix('.tmp').write_text(str(p.pid)); f.with_suffix('.tmp').rename(f); time.sleep(60)"
			proc=subprocess.Popen([sys.executable,'-c',parent,str(pidfile)],start_new_session=True)
			try:
				# Synchronize on the actual child creation, not a short startup timeout.
				until=time.monotonic()+10
				while not pidfile.exists() and proc.poll() is None and time.monotonic()<until:time.sleep(.02)
				self.assertTrue(pidfile.exists(),'nested process failed to start')
				pid=int(pidfile.read_text())
				common.terminate_posix(proc);proc.wait(timeout=5)
				for _ in range(40):
					r=subprocess.run(['ps','-p',str(pid),'-o','stat='],capture_output=True,text=True)
					if r.returncode or r.stdout.strip().startswith('Z'):break
					time.sleep(.05)
				else:self.fail('nested session survived termination')
			finally:
				if proc.poll() is None:common.terminate_posix(proc)
				proc.wait(timeout=5)

	def test_output_refuses_overwrite(self):
		with tempfile.TemporaryDirectory() as d:
			with self.assertRaises(FileExistsError):common.new_output(d)

	def test_bad_budget(self):
		for v in [0,-1,float('inf'),float('nan')]:
			with self.subTest(v=v),self.assertRaises(ValueError):common.deadline(v)


class Spirv(unittest.TestCase):
	def test_compute_and_mesh_inventory(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'x.spv'
			for stage,name in [(5,'comp'),(5365,'mesh'),(5313,'rgen')]:
				p.write_bytes(spv(stage));r=spirv.inspect(p);self.assertEqual(r['entries'],[{'stage':name,'name':'main'}]);self.assertEqual(r['instruction_count'],2)

	def test_spirv_vulkan_version_mapping(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'shader.spv'
			for version,target in [(0x10300,'vulkan1.1'),(0x10400,'vulkan1.2'),(0x10500,'vulkan1.2'),(0x10600,'vulkan1.3')]:
				data=bytearray(spv());struct.pack_into('<I',data,4,version);p.write_bytes(data);self.assertEqual(spirv.inspect(p)['target_env'],target)
			struct.pack_into('<I',data,4,0x10301);p.write_bytes(data)
			with self.assertRaises(ValueError):spirv.inspect(p)

	def test_malformed(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'x.spv'
			for x in [b'',spv()+b'\0',spv()[:-4],spv(extra=[0]),spv(extra=[(20<<16)|17]),bytes(20)]:
				p.write_bytes(x)
				with self.subTest(x=x),self.assertRaises(ValueError):spirv.inspect(p)

	def test_unterminated_name(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'x.spv';words=[0x07230203,0x10300,0,10,0,(4<<16)|15,5,1,0x41414141];p.write_bytes(struct.pack('<9I',*words))
			with self.assertRaises(ValueError):spirv.inspect(p)


class Routes(unittest.TestCase):
	def test_mixed_pr_union(self):
		r=plan.route(['crates/victory-gpu/src/hwrt/remap.rs','crates/victory-shader/src/emit/lower.rs','unknown.rs'],'+let x=mesh_prologue();\n+stays_on_guest_page();')
		self.assertTrue({'hwrt_remap_gpu','mesh_graphics','guest_page_compute'}<=set(r['required_evidence']))
		self.assertEqual(r['coverage'],'unverified');self.assertIn('unknown.rs',r['unclassified_paths'])

	def test_context_not_activation(self):
		r=plan.route(['README.md'],' VICTORY_MESH_OPT\n+++ b/VICTORY_MESH_OPT')
		self.assertFalse(r['matched']);self.assertEqual(r['coverage'],'unverified')

	def test_suite_names(self):
		valid={'shaders','memory','residency','textures','raytracing','ray-tracing','sync','synchronization','descriptors','mapping','frame'}
		for rule in plan.RULES:self.assertTrue(set(rule[2])<=valid,rule)


class Rga(unittest.TestCase):
	def test_parse_stats(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'x.csv';p.write_text('VGPRs used,SGPRs used,LDS usage (bytes),Scratch bytes,Unknown\n32,48,1024,0,foo\n')
			self.assertEqual(amd_isa.parse_analysis(p)['metrics'],{'vgprs':32,'sgprs':48,'lds_bytes':1024,'scratch_bytes':0})

	def test_reject_ambiguous(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'x.csv'
			for text in ['VGPRs\n1\n2\n','VGPRs,VGPRs used\n1,2\n','VGPRs,VGPRs\n1,2\n','VGPRs\n1,2\n']:
				p.write_text(text)
				with self.subTest(text=text),self.assertRaises(ValueError):amd_isa.parse_analysis(p)

	def test_truncated_csv_and_unknown_units(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'x.csv';p.write_text('VGPRs,SGPRs\n12\n')
			with self.assertRaises(ValueError):amd_isa.parse_analysis(p)
			p.write_text('VGPRs,LDS usage,Scratch memory,ISA size\n12,4,5,6\n')
			self.assertEqual(amd_isa.parse_analysis(p)['metrics'],{'vgprs':12})

	def test_unknown_target_cannot_write_outside_output(self):
		with tempfile.TemporaryDirectory() as d:
			out=Path(d)/'out'
			with self.assertRaises(ValueError):amd_isa.compare('a','b',out,'rga','spirv-val',['../elsewhere'],'2.15.0',20)
			self.assertFalse(out.exists())

	def test_missing_metric_is_not_zero(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'x.csv';p.write_text('VGPRs,SGPRs\nN/A,12\n');self.assertEqual(amd_isa.parse_analysis(p)['metrics'],{'sgprs':12})

	def test_compiler_flow_mock(self):
		with tempfile.TemporaryDirectory() as d:
			root=Path(d);b=root/'base.spv';c=root/'candidate.spv';b.write_bytes(spv());c.write_bytes(spv(extra=[(2<<16)|17,1]));exe=Path(sys.executable)
			def fake(argv,end,cwd=None,env=None,log=None):
				if '--version' in argv:return 'RGA 2.15.0'
				if '-h' in argv:return '--comp --asic --isa --analysis'
				if '--isa' in argv:
					Path(argv[argv.index('--isa')+1]).write_text('ISA')
					Path(argv[argv.index('--analysis')+1]).write_text('VGPRs,SGPRs\n'+('32' if Path(cwd).name=='base' else '30')+',48\n')
				return ''
			with patch.object(amd_isa,'execute',side_effect=fake):r=amd_isa.compare(b,c,root/'out',exe,exe,['gfx1201'],'2.15.0',20)
			self.assertEqual(r['targets']['gfx1201']['delta'],{'vgprs':-2,'sgprs':0});self.assertEqual(r['correctness'],'not_executed');self.assertIsNone(r['performance_claim'])


class Subgroups(unittest.TestCase):
	def test_patch_unique_anchors(self):
		for edits in (subgroup_patch.PYTHON_EDITS,subgroup_patch.CPP_EDITS):
			old='\n'.join(x[0] for x in edits);new=subgroup_patch.transform(old,edits)
			for a,b in edits:self.assertIn(b,new)
			with self.assertRaises(ValueError):subgroup_patch.transform(old+'\n'+edits[0][0],edits)
			with self.assertRaises(ValueError):subgroup_patch.transform('',edits)

	def test_device_filter_requires_memory_model(self):
		fragment=next(new for old,new in subgroup_patch.PYTHON_EDITS if old.startswith('device = choose_device'))
		def choose_device(items,*args):return items[0]
		from types import SimpleNamespace
		scope={'bi':{'requires_vulkan_memory_model':True},'ci':{},'runner':None,'deadline':None,'min_api':0x401000,'args':SimpleNamespace(mode='auto',device=None),'choose_device':choose_device,'devices':lambda *_:[{'name':'wrong','vulkan_memory_model':False},{'name':'right','vulkan_memory_model':True}]}
		exec(fragment.replace('\n\t','\n'),scope)
		self.assertEqual(scope['device']['name'],'right');self.assertEqual(scope['min_api'],0x402000)
		scope['devices']=lambda *_:[{'vulkan_memory_model':False}]
		with self.assertRaises(RuntimeError):exec(fragment.replace('\n\t','\n'),scope)

	def test_oracle(self):
		with tempfile.TemporaryDirectory() as d:
			root=Path(d);m=subgroup_smoke.generate(root,3,17);self.assertEqual(m['groups_x'],3)
			self.assertEqual((root/'expected.bin').read_bytes(),struct.pack('<I',18)*192)
			self.assertEqual((root/'zero.bin').stat().st_size,768)
			with self.assertRaises(ValueError):subgroup_smoke.generate(root,0)


class Tools(unittest.TestCase):
	def test_cache_pins(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'tools.json';exe=Path(sys.executable).resolve();t={'path':str(exe),'sha256':common.digest(exe)}
			common.atomic_json(p,{'status':'complete','converter_revision':setup_tools.CONVERTER_REV,'platform':platform.system(),'machine':platform.machine(),'tools':{'converter':t,'runner':t,'validator':t}})
			with patch.object(setup_tools,'prepend_tools',side_effect=lambda env,tools:env):
				env=setup_tools.tool_env(p);self.assertEqual(env['BENCH_DXIL_SPIRV_ID'],setup_tools.CONVERTER_REV)
			m=common.load(p);m['tools']['runner']['sha256']='0'*64;common.atomic_json(p,m)
			with self.assertRaises(ValueError):setup_tools.tool_env(p)


	def test_build_cache_separates_checkouts(self):
		with tempfile.TemporaryDirectory() as d:
			root=Path(d);a=root/'one';b=root/'two';a.mkdir();b.mkdir()
			self.assertNotEqual(setup_tools.build_folder(root,'runner',a),setup_tools.build_folder(root,'runner',b))
			self.assertEqual(setup_tools.build_folder(root,'runner',a),setup_tools.build_folder(root,'runner',a/'.'))

	def test_cache_lock_serializes_build_and_consumption(self):
		with tempfile.TemporaryDirectory() as d:
			root=Path(d)
			with setup_tools.cache_lock(root):
				with self.assertRaises(FileExistsError):
					with setup_tools.cache_lock(root):pass
			self.assertFalse((root/'.setup.lock').exists())
			with self.assertRaises(RuntimeError):
				with setup_tools.cache_lock(root):(root/'.setup.lock').write_text('different owner')
			self.assertEqual((root/'.setup.lock').read_text(),'different owner')

	def test_tool_cache_wrong_checkout_and_mutation(self):
		with tempfile.TemporaryDirectory() as d:
			root=Path(d);manifest=root/'tools.json';exe=Path(sys.executable).resolve();t={'path':str(exe),'sha256':common.digest(exe)}
			m={'status':'complete','converter_revision':setup_tools.CONVERTER_REV,'platform':platform.system(),'machine':platform.machine(),'repo':str(root/'other'),'tools':{'converter':t,'runner':t,'validator':t}}
			common.atomic_json(manifest,m)
			with self.assertRaises(ValueError):setup_tools.tool_env(manifest,root)
			with patch.object(setup_tools,'prepend_tools',side_effect=lambda env,tools:env):
				with self.assertRaises(ValueError):
					with setup_tools.cache_session(manifest):
						m['repo']='changed';common.atomic_json(manifest,m)
			self.assertFalse((root/'.setup.lock').exists())

	def test_verified_path_scope_restored_after_failure(self):
		before=os.environ.get('PATH')
		with self.assertRaises(RuntimeError):
			with setup_tools.scoped_tool_path({'PATH':'verified-path'}):
				self.assertEqual(os.environ['PATH'],'verified-path');raise RuntimeError('test')
		self.assertEqual(os.environ.get('PATH'),before)

	def test_build_cache_separates_source_and_compiler_fingerprints(self):
		with tempfile.TemporaryDirectory() as d:
			root=Path(d)
			self.assertNotEqual(setup_tools.build_folder(root,'runner',root,{'source':'a'}),setup_tools.build_folder(root,'runner',root,{'source':'b'}))

	def test_source_fingerprint_includes_control_and_reporter(self):
		with tempfile.TemporaryDirectory() as d:
			root=Path(d)
			for name in setup_tools.RUNNER_INPUTS:
				p=root/name;p.parent.mkdir(parents=True,exist_ok=True);p.write_text(name)
			before=setup_tools.runner_sources(root)
			for name in ('control_fixture.py','nextgen/paging_evidence.py','nextgen/guest_page_oracle.py','nextgen/setup_tools.py','nextgen/fixtures/mesh.mesh'):
				path=root/name
				path.write_text('changed')
				self.assertNotEqual(before,setup_tools.runner_sources(root))
				path.write_text(name)
				self.assertEqual(before,setup_tools.runner_sources(root))
			(root/'nextgen/paging_evidence.py').unlink()
			with self.assertRaisesRegex(ValueError,'missing runner source'):
				setup_tools.runner_sources(root)

	def test_path_shadowing_rejected(self):
		with tempfile.TemporaryDirectory() as d:
			root=Path(d);a=root/'one';b=root/'two';a.mkdir();b.mkdir()
			validator=a/'spirv-val';b3sum=b/'b3sum';shadow=a/'b3sum'
			for p in (validator,b3sum,shadow):p.write_text('test');p.chmod(0o755)
			with patch.object(setup_tools.shutil,'which',side_effect=lambda name,path=None:str(validator if name=='spirv-val' else shadow)):
				with self.assertRaises(ValueError):setup_tools.prepend_tools({'PATH':''},{'validator':validator,'b3sum':b3sum})

	def test_foreign_architecture_and_unknown_tool_rejected(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'tools.json';exe=Path(sys.executable).resolve();t={'path':str(exe),'sha256':common.digest(exe)}
			m={'status':'complete','converter_revision':setup_tools.CONVERTER_REV,'platform':platform.system(),'machine':'foreign','tools':{'converter':t,'runner':t,'validator':t}}
			common.atomic_json(p,m)
			with self.assertRaises(ValueError):setup_tools.verified_tools(p)
			m['machine']=platform.machine();m['tools']['unknown']=t;common.atomic_json(p,m)
			with self.assertRaises(ValueError):setup_tools.verified_tools(p)

def control(increment=1013904223, rounds=0):
 words=[0x07230203,0x00010300,0,28+rounds,0]
 def op(code,*args): words.extend([((len(args)+1)<<16)|code,*args])
 for args in [(17,1),(14,0,1),(15,5,20,0x6e69616d,0,10),(16,20,17,64,1,1),(71,10,11,28),(71,5,6,4),(71,6,2),(72,6,0,35,0),(71,9,34,0),(71,9,33,0),(19,1),(33,2,1),(21,3,32,0),(23,4,3,3),(29,5,3),(30,6,5),(32,7,12,6),(32,8,12,3),(32,11,1,4),(43,3,12,0),(43,3,13,1664525),(43,3,14,increment),(59,7,9,12),(59,11,10,1),(54,1,20,0,2),(248,21),(61,4,22,10),(81,3,23,22,0),(65,8,24,9,12,23),(61,3,25,24),(132,3,26,25,13),(128,3,27,26,14),(62,24,27)]: op(*args)
 for i in range(rounds): op(61,3,28+i,24,1);op(62,24,28+i,1)
 op(253);op(56)
 return struct.pack(f'<{len(words)}I',*words)

class Calibration(unittest.TestCase):
	def make(self,root,evidence='native_device_execution'):
		common.atomic_json(root/'selftest.json',{'status':'complete','positive':True,'negative_rejected':True})
		for name,inc,n in [('affine.spv',1013904223,0),('wrong.spv',1013904224,0),('slow.spv',1013904223,64)]:
			(root/name).write_bytes(control(inc,n))
		rng=random.Random(322);values=[rng.getrandbits(32) for _ in range(64)]
		(root/'input.bin').write_bytes(struct.pack('<64I',*values));(root/'expected.bin').write_bytes(struct.pack('<64I',*((v*1664525+1013904223)&0xffffffff for v in values)))
		common.atomic_json(root/'fixture.json',{'protocol':1,'entry':'main','groups_x':1,'local_size':[64,1,1],'bindings':[{'binding':0,'type':'storage','input':'input.bin','expected':'expected.bin'}]})
		(root/'negative').mkdir();negative={'status':'incomplete_or_failed','reason':'correctness failure: binding 0 differs from independent oracle','timing_verdict':None};common.atomic_json(root/'negative'/'attempt.json',negative);common.atomic_json(root/'negative'/'ai-summary.json',negative)
		for name,times,shaders,classification in [('aa',(1,1),('a','a'),'identical_spirv_control'),('added_work',(1,1.1),('a','b'),'regressed'),('removed_work',(1.1,1),('b','a'),'improved')]:
			p=root/name;p.mkdir();device={'name':'fake','timestamp_period_ns':1,'software':False,'device_type':2,'timestamp_bits':64};identity={'device':device,'profile':'standard','samples':15,'warmup':4,'blocks':4,'base':{'sha256':calibrate.CONTROL_SHA256['affine.spv' if shaders[0]=='a' else 'slow.spv']},'candidate':{'sha256':calibrate.CONTROL_SHA256['affine.spv' if shaders[1]=='a' else 'slow.spv']},'fixture_sha256':common.digest(root/'fixture.json'),'data_sha256':{'0/input':common.digest(root/'input.bin'),'0/expected':common.digest(root/'expected.bin')},**{k:'a'*64 for k in ('runner_sha256','orchestrator_sha256','reporter_sha256','controls_sha256')}}
			blocks=[]
			for index in range(4):
				order=(0,1,1,0) if index%2==0 else (1,0,0,1)
				blocks.append([{'shader_sha256':identity[('base','candidate')[side]]['sha256'],'device_info':device,'output_sha256':{'0':identity['data_sha256']['0/expected']},'correctness':'exact_bytes','timestamp_ms':[times[side]]*15,'submit_wall_ms':[2]*15,'buffer_memory_flags':[3]} for side in order])
			for n,block in enumerate(blocks):
				for j,arm in enumerate(block):
					arm['artifact_dir']=f'block-{n}/{j}';folder=p/arm['artifact_dir'];folder.mkdir(parents=True);(folder/'0.bin').write_bytes((root/'expected.bin').read_bytes());common.atomic_json(folder/'result.json',arm)
			r={'identity':identity,'correctness':'exact_bytes_against_manifest_oracle','completed_blocks':4,'resumed_session':False,'evidence':evidence,'timestamp_quality':None,'identical_spirv':name=='aa','blocks':blocks,'schedule':['ABBA','BAAB','ABBA','BAAB']}
			r['timestamp_comparison']={**calibrate.raw_stats(r),'classification':classification,'calibration_classification':'equivalent_within_threshold' if name=='aa' else None}
			common.atomic_json(p/'results.json',r)
			if name=='aa':
				negative=root/'negative';i=dict(identity,profile='quick',blocks=1,samples=1,warmup=0,schedule='alternating_ABBA_BAAB',candidate={'sha256':calibrate.CONTROL_SHA256['wrong.spv']})
				common.atomic_json(negative/'checkpoint.json',{'version':5,'identity':i,'blocks':[]})
				arm=negative/'block-00-test'/'1';arm.mkdir(parents=True);prior=arm.parent/'0';prior.mkdir()
				(prior/'0.bin').write_bytes((root/'expected.bin').read_bytes());common.atomic_json(prior/'result.json',{'shader_sha256':i['base']['sha256'],'device_info':i['device'],'correctness':'exact_bytes','output_sha256':{'0':i['data_sha256']['0/expected']}})
				(arm/'0.bin').write_bytes(struct.pack('<64I',*((v*1664525+1013904224)&0xffffffff for v in values)))

	def test_gate_pass_and_software_fail(self):
		for evidence,expected in [('native_device_execution',True),('software_execution',False)]:
			with tempfile.TemporaryDirectory() as d:
				root=Path(d);self.make(root,evidence);self.assertEqual(calibrate.evaluate(root)['pass'],expected)

	def test_drift_missing_ci_and_resolution(self):
		for updates in [{'median_abs_baseline_drift_pct':6},{'paired_change_pct':0.01},{'ci95_pct':None},{'calibration_classification':'inconclusive_resolution'}]:
			with tempfile.TemporaryDirectory() as d:
				root=Path(d);self.make(root);p=root/'aa'/'results.json';r=common.load(p);r['timestamp_comparison'].update(updates);common.atomic_json(p,r);self.assertFalse(calibrate.evaluate(root)['pass'])

	def test_directional_labels_cannot_override_recomputed_ci(self):
		for multiplier in (0.9,1.01,1.02):
			with tempfile.TemporaryDirectory() as d:
				root=Path(d);self.make(root);p=root/'added_work'/'results.json';r=common.load(p)
				for block in r['blocks']:
					for arm in block:
						if arm['shader_sha256']==r['identity']['candidate']['sha256']:arm['timestamp_ms']=[multiplier]*15
						common.atomic_json(p.parent/arm['artifact_dir']/'result.json',arm)
				r['timestamp_comparison'].update(calibrate.raw_stats(r));common.atomic_json(p,r)
				self.assertFalse(calibrate.evaluate(root)['pass'])

	def test_control_inputs_and_negative_must_match(self):
		for file in ('affine.spv','expected.bin','negative/attempt.json'):
			with tempfile.TemporaryDirectory() as d:
				root=Path(d);self.make(root);(root/file).write_bytes(b'{}')
				with self.assertRaises(ValueError):calibrate.evaluate(root)

	def test_negative_raw_output_and_identity(self):
		for change in ('bytes','identity','schedule','preceding'):
			with tempfile.TemporaryDirectory() as d:
				root=Path(d);self.make(root);negative=root/'negative';p=negative/'checkpoint.json'
				if change=='bytes':(negative/'block-00-test'/'1'/'0.bin').write_bytes(b'wrong')
				elif change=='identity':
					r=common.load(p);r['identity']['candidate']['sha256']='f'*64;common.atomic_json(p,r)
				elif change=='schedule':(negative/'block-00-test'/'2').mkdir()
				else:(negative/'block-00-test'/'0'/'0.bin').write_bytes(b'wrong')
				with self.assertRaises(ValueError):calibrate.evaluate(root)

	def test_requested_group_count_must_match(self):
		with tempfile.TemporaryDirectory() as d:
			root=Path(d);self.make(root)
			with self.assertRaises(ValueError):calibrate.evaluate(root,2)

	def test_output_file_tampering(self):
		with tempfile.TemporaryDirectory() as d:
			root=Path(d);self.make(root);(root/'aa'/'block-0'/'0'/'0.bin').write_bytes(b'wrong')
			with self.assertRaises(ValueError):calibrate.evaluate(root)

	def test_different_device(self):
		with tempfile.TemporaryDirectory() as d:
			root=Path(d);self.make(root);p=root/'added_work'/'results.json';r=common.load(p);r['identity']['device']={'name':'other'};common.atomic_json(p,r)
			with self.assertRaises(ValueError):calibrate.evaluate(root)



	def test_tampered_output_and_incomplete_block(self):
		for change in ('output','block'):
			with tempfile.TemporaryDirectory() as d:
				root=Path(d);self.make(root);p=root/'added_work'/'results.json';r=common.load(p)
				if change=='output':r['blocks'][0][0]['output_sha256']={'0':'wrong'}
				else:r['blocks'].pop()
				common.atomic_json(p,r)
				with self.assertRaises(ValueError):calibrate.evaluate(root)


class Descriptor(unittest.TestCase):
	def test_layout_valid_and_invalid(self):
		# Exercise the exact helper embedded in the patch, without a Vulkan SDK.
		anchor,code=descriptor_patch.PYTHON_EDITS[1];scope={'binding_key':lambda b,s=0:f'{s}-{b}' if s else str(b)}
		exec(code.split('\n\ndef inspect_spirv(path):')[0],scope)
		layout=scope['manifest_layout'];base={'binding':0,'type':'storage'};a=[{**base,'element':i} for i in range(4)]
		self.assertEqual(layout(a),({'0':'storage'},{'0':4}))
		self.assertEqual(layout([base]),({'0':'storage'},{}))
		for invalid in [a+[a[0]],a+[base],a[1:],a[:2]+[{**base,'element':2,'type':'uniform'}],[{**base,'element':8}]]:
			with self.subTest(invalid=invalid),self.assertRaises(ValueError):layout(invalid)

	def test_combined_patch_order(self):
		for first,second in [(subgroup_patch.PYTHON_EDITS,descriptor_patch.PYTHON_EDITS),(subgroup_patch.CPP_EDITS,descriptor_patch.CPP_EDITS)]:
			base='\n'.join(x[0] for x in first)
			for old,_ in second:
				if not any(old in after for _,after in first):base+='\n'+old
			self.assertTrue(subgroup_patch.transform(subgroup_patch.transform(base,first),second))

	def test_array_oracle(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d);m=bindless_smoke.generate(p,1);self.assertEqual(len(m['bindings']),5)
			v=struct.unpack('<64I',(p/'expected.bin').read_bytes());self.assertEqual(v[:8],(11,30,55,100,15,34,59,104))

	def test_patch_anchor_rejection(self):
		for edits in (descriptor_patch.PYTHON_EDITS,descriptor_patch.CPP_EDITS):
			with self.assertRaises(ValueError):subgroup_patch.transform('',edits)


class Mesh(unittest.TestCase):
	def test_export_hook_unique(self):
		self.assertIn('nextgen_export_mesh_modes',mesh_export.transform(mesh_export.ANCHOR))
		with self.assertRaises(ValueError):mesh_export.transform(mesh_export.ANCHOR*2)

	def test_native_skip_is_not_pass(self):
		base='test result: ok. 1 passed;'
		self.assertEqual(native_mesh.verdict(base)['status'],'unsupported')
		self.assertEqual(native_mesh.verdict('warp: edge-flagged triangles drew\n'+base)['status'],'software_fixture_passed')
		self.assertEqual(native_mesh.verdict('hardware: edge-flagged triangles drew\n'+base)['status'],'hardware_fixture_passed')
		with self.assertRaises(ValueError):native_mesh.verdict('test result: ok. 0 passed;')


class Features(unittest.TestCase):
	def test_feature_scope(self):
		d={'device':'test','index':0,'device_type':4,'software':True,'subgroup_operations':5,'subgroup_stages':32,'descriptor_features':20,'advanced_feature_flags':5}
		r=feature_report.classify(d);self.assertTrue(r['compute_subgroup_arithmetic']);self.assertTrue(r['mesh_reported']);self.assertTrue(r['ray_query_as_bda_reported']);self.assertIn('not pipeline',r['scope'])
		self.assertFalse(feature_report.classify({'index':0,'device_type':4,'software':True})['advanced_probe_present'])


class AdvancedOracles(unittest.TestCase):
	def test_known_mesh_and_ray_bytes(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'fixtures';r=advanced_oracles.generate(p,1)
			self.assertEqual((p/'mesh-visible.bin').read_bytes(),struct.pack('<4f',1,.5,.25,1)*256)
			self.assertEqual((p/'mesh-culled.bin').read_bytes(),bytes(4096))
			self.assertEqual((p/'ray-expected.bin').read_bytes(),struct.pack('<2I',1,0)*32)
			self.assertEqual(r['status'],'fixtures_generated_not_executed')
			for name,sha in r['artifact_sha256'].items():self.assertEqual(common.digest(p/name),sha)


class SmokeEvidence(unittest.TestCase):
	def make(self,root):
		shader=root/'shader.spv';shader.write_bytes(b'fake shader')
		manifest=root/'fixture.json';common.atomic_json(manifest,subgroup_smoke.generate(root,1))
		folder=root/'positive';folder.mkdir();device={'software':False,'device_type':2}
		m=common.load(manifest);files={f'{b["binding"]}/{kind}':common.digest(root/b[kind]) for b in m['bindings'] for kind in ('input','expected')};sha=common.digest(shader)
		identity={'device':device,'profile':'quick','blocks':1,'base':{'sha256':sha},'candidate':{'sha256':sha},'fixture_sha256':common.digest(manifest),'data_sha256':files}
		arms=[]
		for j in range(4):
			path=folder/str(j);path.mkdir();outputs={}
			for b in m['bindings']:
				key=str(b['binding']);(path/(key+'.bin')).write_bytes((root/b['expected']).read_bytes());outputs[key]=files[key+'/expected']
			arm={'shader_sha256':sha,'device_info':device,'output_sha256':outputs,'correctness':'exact_bytes','artifact_dir':str(j)};common.atomic_json(path/'result.json',arm);arms.append(arm)
		r={'identity':identity,'correctness':'exact_bytes_against_manifest_oracle','completed_blocks':1,'resumed_session':False,'schedule':['ABBA'],'identical_spirv':True,'evidence':'native_device_execution','blocks':[arms]}
		common.atomic_json(folder/'attempt.json',{'status':'complete'});common.atomic_json(folder/'results.json',r);common.atomic_json(folder/'ai-summary.json',{'status':'complete','correctness':r['correctness'],'evidence':r['evidence'],'device':device,'base_sha256':sha,'candidate_sha256':sha})
		return folder,shader,manifest

	def test_positive_fixture_identity_and_mode(self):
		with tempfile.TemporaryDirectory() as d:
			folder,shader,manifest=self.make(Path(d));self.assertEqual(smoke_evidence.verify_positive(folder,shader,manifest,'hardware')['completed_blocks'],1)
			with self.assertRaises(ValueError):smoke_evidence.verify_positive(folder,shader,manifest,'software')
			(folder/'1'/'1.bin').write_bytes(b'corrupted')
			with self.assertRaises(ValueError):smoke_evidence.verify_positive(folder,shader,manifest,'hardware')

	def test_negative_first_arm_checks_other_bindings_and_oracle(self):
		with tempfile.TemporaryDirectory() as d:
			root=Path(d);folder,shader,manifest=self.make(root);positive=common.load(folder/'results.json')
			m=common.load(manifest);m['bindings'][1]['expected']='wrong.bin';wrong=bytearray((root/'expected.bin').read_bytes());wrong[0]^=1;(root/'wrong.bin').write_bytes(wrong)
			bad_manifest=root/'wrong.json';common.atomic_json(bad_manifest,m)
			i=dict(positive['identity'],profile='quick',blocks=1,samples=5,warmup=2,schedule='alternating_ABBA_BAAB',fixture_sha256=common.digest(bad_manifest));i['data_sha256']=dict(i['data_sha256'],**{'1/expected':common.digest(root/'wrong.bin')})
			negative=root/'negative';arm=negative/'block-00-test'/'0';arm.mkdir(parents=True)
			failure={'status':'incomplete_or_failed','reason':'correctness failure: binding 1 differs from independent oracle','timing_verdict':None}
			for name in ('attempt.json','ai-summary.json'):common.atomic_json(negative/name,failure)
			common.atomic_json(negative/'checkpoint.json',{'version':5,'blocks':[],'identity':i})
			for key,name in [('0','input.bin'),('1','expected.bin')]:(arm/(key+'.bin')).write_bytes((root/name).read_bytes())
			negative_evidence.verify_rejected_output(negative,'1',i,bad_manifest,(root/'expected.bin').read_bytes(),0)
			(arm/'0.bin').write_bytes(b'wrong input')
			with self.assertRaises(ValueError):negative_evidence.verify_rejected_output(negative,'1',i,bad_manifest,(root/'expected.bin').read_bytes(),0)

	def test_negative_rejects_stale_success_and_unrelated_failure(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d);failure={'status':'incomplete_or_failed','reason':'correctness failure: binding 1 differs from independent oracle','timing_verdict':None}
			for name in ('attempt.json','ai-summary.json'):common.atomic_json(p/name,failure)
			smoke_evidence.verify_negative(p,1)
			with self.assertRaises(ValueError):smoke_evidence.verify_negative(p,0)
			(p/'results.json').write_text('{}')
			with self.assertRaises(ValueError):smoke_evidence.verify_negative(p,1)
			(p/'results.json').unlink();failure['reason']='converter failed';common.atomic_json(p/'attempt.json',failure)
			with self.assertRaises(ValueError):smoke_evidence.verify_negative(p,1)


class Wrapper(unittest.TestCase):
	def report(self,phase):return {'pr':467,'base_sha':'a'*40,'head_sha':'b'*40,'base_profile':phase,'candidate_profile':phase,'compatible':True,'verdict':{'status':'inconclusive'},'exit_code':0}

	def test_completed_and_quick_only(self):
		s={'status':'complete','quick':self.report('quick'),'standard':self.report('standard')}
		self.assertTrue(run_pr.review_summary(s,467,'a'*40,False,0)[1])
		s.update(status='quick_only',standard=None)
		self.assertTrue(run_pr.review_summary(s,467,None,True,0)[1])
		with self.assertRaises(ValueError):run_pr.review_summary(s,467,None,False,0)

	def test_success_does_not_hide_failed_quick_phase(self):
		for k,v in [('compatible',False),('exit_code',1),('verdict',{'status':'failed'}),('pr',True)]:
			s={'status':'complete','quick':self.report('quick'),'standard':self.report('standard')};s['quick'][k]=v
			with self.assertRaises(ValueError):run_pr.review_summary(s,467,None,False,0)

	def test_wrong_pr_base_status_and_revision_rejected(self):
		for key,value in [('pr',469),('base_sha','c'*40),('head_sha','c'*40),('candidate_profile','quick'),('compatible',False),('exit_code',1),('verdict',{'status':'failed'})]:
			s={'status':'complete','quick':self.report('quick'),'standard':self.report('standard')};s['standard'][key]=value
			with self.subTest(key=key),self.assertRaises(ValueError):run_pr.review_summary(s,467,'a'*40,False,0)
		self.assertFalse(run_pr.review_summary({'status':'failed'},467,None,False,1)[1])


if __name__=='__main__':unittest.main()
