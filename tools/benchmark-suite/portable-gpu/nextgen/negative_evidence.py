"""Bind expected oracle rejection to the raw output of the actually failing arm."""
from pathlib import Path
import re
from common import digest, load


def verify_rejected_output(folder, binding, identity, manifest, actual_bytes, fail_arm):
	folder=Path(folder).resolve(strict=True);manifest=Path(manifest).resolve(strict=True)
	if type(fail_arm) is not int or fail_arm not in (0,1) or not re.fullmatch(r'(?:1-)?[0-9]+(?:_e[0-9]+)?',binding):raise ValueError('unsupported negative control arm or binding')
	reason=f'correctness failure: binding {binding} differs from independent oracle'
	attempt=load(folder/'attempt.json');summary=load(folder/'ai-summary.json')
	if attempt.get('status')!='incomplete_or_failed' or attempt.get('reason')!=reason or summary.get('status')!='incomplete_or_failed' or summary.get('reason')!=reason or summary.get('timing_verdict') is not None or any((folder/f).exists() for f in ('results.json','summary.md','report.html')):
		raise ValueError('negative control did not report the expected oracle failure')
	checkpoint=load(folder/'checkpoint.json');i=checkpoint.get('identity',{})
	if checkpoint.get('version')!=5 or checkpoint.get('blocks')!=[] or i.get('profile')!='quick' or i.get('blocks')!=1 or i.get('schedule')!='alternating_ABBA_BAAB' or i.get('samples')!=(1 if fail_arm else 5) or i.get('warmup')!=(0 if fail_arm else 2) or i.get('fixture_sha256')!=digest(manifest):raise ValueError('negative control checkpoint or fixture mismatch')
	for key in ('device','runner_sha256','orchestrator_sha256','reporter_sha256','controls_sha256','validator_sha256','icd_environment','host','machine','data_sha256'):
		if i.get(key)!=identity.get(key):raise ValueError('negative control identity differs: '+key)
	for side in ('base','candidate'):
		if i.get(side,{}).get('sha256')!=identity.get(side,{}).get('sha256'):raise ValueError('negative shader identity differs: '+side)
	folders=list(folder.glob('block-00-*'))
	if len(folders)!=1 or not folders[0].is_dir() or folders[0].is_symlink():raise ValueError('missing or ambiguous negative block')
	arm=folders[0]/str(fail_arm)
	if not arm.is_dir() or arm.is_symlink() or (arm/'result.json').exists():raise ValueError('expected failed arm, not a successful result')
	if {x.name for x in folders[0].iterdir()}!={str(n) for n in range(fail_arm+1)}:raise ValueError('unexpected negative arm schedule')
	output=arm/(binding+'.bin')
	if not output.is_file() or output.is_symlink() or output.read_bytes()!=actual_bytes:raise ValueError('negative control raw output differs from the independent expected negative result')
	if i['data_sha256'][binding+'/expected']==digest(output):raise ValueError('negative control output unexpectedly matches its oracle')
	oracle={k.rsplit('/',1)[0]:v for k,v in i['data_sha256'].items() if k.endswith('/expected')}
	if any(not re.fullmatch(r'(?:1-)?[0-9]+(?:_e[0-9]+)?',key) for key in oracle):raise ValueError('unsafe oracle binding')
	for key,sha in oracle.items():
		if key==binding:continue
		other=arm/(key+'.bin')
		if not other.is_file() or other.is_symlink() or digest(other)!=sha:raise ValueError('other negative-arm outputs differ from oracle')
	if fail_arm:
		prior=folders[0]/'0';result=prior/'result.json'
		if prior.is_symlink() or result.is_symlink():raise ValueError('symlinked prior negative-control arm')
		r=load(result)
		if r.get('shader_sha256')!=i['base']['sha256'] or r.get('device_info')!=i['device'] or r.get('correctness')!='exact_bytes' or r.get('output_sha256')!=oracle:raise ValueError('preceding positive arm was not valid')
		for key,sha in oracle.items():
			other=prior/(key+'.bin')
			if not other.is_file() or other.is_symlink() or digest(other)!=sha:raise ValueError('preceding arm output differs from oracle')
