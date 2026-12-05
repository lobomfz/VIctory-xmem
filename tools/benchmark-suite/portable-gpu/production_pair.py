#!/usr/bin/env python3
"""Compare a matching real exported guest fixture, with an explicit converter and oracle."""
import argparse
import csv
import json
import re
import sys
import time
from pathlib import Path
from types import SimpleNamespace
import bench


def verify_blake3(path, expected, deadline=float('inf')):
	# optional production-only dependency; do not silently accept unverifiable export records
	try:
		import blake3
	except ImportError:
		tool=bench.shutil.which('b3sum')
		if not tool:raise RuntimeError('production export verification requires b3sum or Python blake3')
		actual=bench.execute([tool,str(path)],timeout=bench.remaining(deadline,15)).split()[0]
	else:
		h=blake3.blake3()
		with Path(path).open('rb') as f:
			for chunk in iter(lambda:f.read(1024*1024),b''):h.update(chunk)
		actual=h.hexdigest()
	if actual!=expected:raise ValueError('export DXIL BLAKE3 mismatch')


def read_export(directory, fixture, revision, verify_digest=False, deadline=float('inf')):
	directory=Path(directory).resolve(strict=True)
	if not re.fullmatch(r'[A-Za-z0-9_-]+',fixture):
		raise ValueError('invalid fixture name')
	actual=(directory/'revision.txt').read_text(encoding='utf-8').strip()
	if not re.fullmatch(r'[0-9a-f]{40}',actual) or actual!=revision:
		raise ValueError('export revision does not match pinned revision')
	with (directory/'index.tsv').open(encoding='utf-8',newline='') as f:
		rows=[r for r in csv.DictReader(f,delimiter='\t') if r['fixture']==fixture]
	if len(rows)!=1:
		raise ValueError('fixture must occur exactly once in export index')
	row=rows[0];guest=directory/f'{fixture}.guest.bin';dxil=directory/f'{fixture}.dxil'
	if not all(0<p.stat().st_size<=bench.MAX_BUFFER_BYTES for p in (guest,dxil)):
		raise ValueError('export file size outside supported range')
	if guest.stat().st_size!=int(row['guest_bytes']) or dxil.stat().st_size!=int(row['dxil_bytes']):
		raise ValueError('export byte lengths do not match index')
	if not re.fullmatch(r'[a-f0-9]{64}',row['dxil_blake3']):
		raise ValueError('invalid BLAKE3 entry in export index')
	source_file=directory/'source-evidence.txt'
	source_evidence=source_file.read_text().strip() if source_file.is_file() else 'unverified'
	if verify_digest:
		if source_evidence not in ('harness_pinned_clean_snapshot','clean_git_checkout'):
			raise ValueError('production export requires v4 clean-source evidence; re-export both revisions')
		verify_blake3(dxil,row['dxil_blake3'],deadline)
	# SHA256 pins the independent staging; verified BLAKE3 binds to the export index
	return {'revision':actual,'guest':guest,'dxil':dxil,'guest_sha256':bench.digest(guest),'dxil_sha256':bench.digest(dxil),'recorded_dxil_blake3':row['dxil_blake3'],'export_blake3_verified':verify_digest,'source_evidence':source_evidence,'seed':(directory/'seed.txt').read_text().strip(),'switches':(directory/'shader-switches.txt').read_text().splitlines()}


def match_exports(base,candidate):
	if base['guest_sha256']!=candidate['guest_sha256'] or base['seed']!=candidate['seed']:
		raise ValueError('guest input or seed differs; not a comparable production fixture')


def convert_pair(a,deadline,out):
	base=read_export(a.base_export,a.fixture,a.base_revision,verify_digest=True,deadline=deadline)
	candidate=read_export(a.candidate_export,a.fixture,a.candidate_revision,verify_digest=True,deadline=deadline)
	match_exports(base,candidate)
	# independent oracle must be explicitly bound to these guest bytes
	manifest_sha=bench.digest(a.manifest)
	manifest,oracle_hashes=bench.validate_manifest(a.manifest)
	if bench.digest(a.manifest)!=manifest_sha: raise ValueError('manifest changed during validation')
	if manifest.get('guest_sha256')!=base['guest_sha256']:
		raise ValueError('manifest must contain guest_sha256 matching the exact guest shader input')
	if not isinstance(manifest.get('oracle_description'),str) or not manifest['oracle_description'].strip():
		raise ValueError('manifest must document the independent oracle')
	out.mkdir(parents=True,exist_ok=True)
	if any(out.iterdir()):
		raise ValueError('choose a new output directory for the production comparison')
	cmd=a.converter[1:] if a.converter and a.converter[0]=='--' else a.converter
	if not cmd or not a.converter_id:
		raise ValueError('provide converter argv and pinned converter revision/version')
	converter=Path(bench.shutil.which(cmd[0]) or cmd[0]).resolve(strict=True)
	cmd=[str(converter),*cmd[1:]]
	converter_sha=bench.digest(converter)
	meta={'fixture':a.fixture,'converter_id':a.converter_id,'converter_sha256':converter_sha,'manifest_sha256':manifest_sha,'oracle_data_sha256':oracle_hashes,'guest_sha256':base['guest_sha256'],'arms':{}}
	for name,arm in [('base',base),('candidate',candidate)]:
		staged=out/f'{name}.dxil'
		bench.snapshot_file(arm['dxil'],staged,arm['dxil_sha256'])
		verify_blake3(staged,arm['recorded_dxil_blake3'],deadline)
		if bench.digest(converter)!=converter_sha:
			raise ValueError('converter binary changed')
		bench.convert(SimpleNamespace(dxil=staged,out=out/f'{name}.spv',command=cmd,budget=bench.remaining(deadline,60)))
		conversion=json.loads((out/f'{name}.provenance.json').read_text())
		if conversion['source_dxil_sha256'] != arm['dxil_sha256'] or conversion['converter_sha256'] != converter_sha or conversion['spirv_sha256']!=bench.digest(out/f'{name}.spv'):
			raise ValueError('conversion provenance mismatch')
		meta['arms'][name]={k:v for k,v in arm.items() if k not in ('dxil','guest')}
		meta['arms'][name]['spirv_sha256']=bench.digest(out/f'{name}.spv')
	bench.atomic_json(out/'production-provenance.json',meta)
	if bench.digest(a.manifest)!=meta['manifest_sha256'] or bench.validate_manifest(a.manifest)[1]!=oracle_hashes:
		raise ValueError('manifest changed during conversion')
	defaults={'quick':(1,5,2),'standard':(4,15,4),'full':(8,30,6)}[a.profile]
	args=SimpleNamespace(runner=a.runner,mode=a.mode,device=a.device,base=out/'base.spv',candidate=out/'candidate.spv',manifest=a.manifest,base_revision=a.base_revision,candidate_revision=a.candidate_revision,out=out/'comparison',profile=a.profile,blocks=defaults[0],samples=defaults[1],warmup=defaults[2],budget=a.budget,deadline=deadline,arm_timeout=30,resume=False,expected_inputs={'manifest_sha256':meta['manifest_sha256'],'data_sha256':oracle_hashes,'base_sha256':meta['arms']['base']['spirv_sha256'],'candidate_sha256':meta['arms']['candidate']['spirv_sha256']})
	bench.compare(args)
	# provenance is separate from the generic runner report; do not imply broad PR coverage
	report=json.loads((args.out/'ai-summary.json').read_text())
	report['production_provenance']='production-provenance.json';report['fixture']=a.fixture
	report['coverage']='one exported production-translator compute fixture; independent oracle supplied by caller'
	bench.atomic_json(out/'ai-summary.json',report)


def main():
	p=argparse.ArgumentParser(description=__doc__)
	for key in ('base-export','candidate-export','base-revision','candidate-revision','fixture','manifest','converter-id','out'):
		p.add_argument('--'+key,required=True)
	p.add_argument('--runner');p.add_argument('--mode',choices=('auto','hardware','software'),default='auto');p.add_argument('--device',type=int);p.add_argument('--profile',choices=('quick','standard','full'),default='quick');p.add_argument('--budget',type=int,default=120);p.add_argument('converter',nargs=argparse.REMAINDER)
	a=p.parse_args()
	try:
		if a.budget<1: raise ValueError('positive budget required')
		convert_pair(a,time.monotonic()+a.budget,Path(a.out).resolve())
		return 0
	except (OSError,ValueError,RuntimeError,KeyError,TimeoutError,bench.subprocess.TimeoutExpired) as e:
		print(f'production comparison not completed: {e}',file=sys.stderr);return 1

if __name__=='__main__': sys.exit(main())
