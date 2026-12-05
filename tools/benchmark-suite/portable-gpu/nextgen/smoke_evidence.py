"""Verify fixture-scoped positive and negative Vulkan reports; no timing verdict."""
from pathlib import Path

from common import digest, load
from calibrate import verify_artifacts


def verify_positive(folder, shader, manifest, mode):
	folder=Path(folder);manifest=Path(manifest);m=load(manifest)
	if load(folder/'attempt.json').get('status')!='complete':raise ValueError('positive comparison did not complete')
	r=load(folder/'results.json');s=load(folder/'ai-summary.json');i=r['identity'];device=i['device']
	if s.get('status')!='complete' or r.get('correctness')!='exact_bytes_against_manifest_oracle' or s.get('correctness')!=r['correctness'] or r.get('completed_blocks')!=1 or r.get('resumed_session') or r.get('schedule')!=['ABBA'] or i.get('profile')!='quick' or i.get('blocks')!=1:raise ValueError('missing fresh complete quick fixture evidence')
	expected_kind='software_execution' if device.get('software') is True and device.get('device_type')==4 else 'native_device_execution' if device.get('software') is False and device.get('device_type') in (1,2) else 'unknown_device_execution'
	if r.get('evidence')!=expected_kind or s.get('evidence')!=expected_kind or s.get('device')!=device or (mode=='hardware' and expected_kind!='native_device_execution') or (mode=='software' and expected_kind!='software_execution') or expected_kind=='unknown_device_execution':raise ValueError('renderer identity or mode differs')
	sha=digest(shader)
	if r.get('identical_spirv') is not True or not sha==i['base']['sha256']==i['candidate']['sha256']==s['base_sha256']==s['candidate_sha256'] or i.get('fixture_sha256')!=digest(manifest):raise ValueError('shader or fixture identity differs')
	files={}
	for b in m['bindings']:
		key=(str(b['set'])+'-' if b.get('set',0) else '')+str(b['binding'])+(f"_e{b['element']}" if 'element' in b else '')
		for kind in ('input','expected'):files[f'{key}/{kind}']=digest(manifest.parent/b[kind])
	if files!=i.get('data_sha256'):raise ValueError('fixture input/oracle hashes differ')
	oracle={k.rsplit('/',1)[0]:v for k,v in files.items() if k.endswith('/expected')}
	blocks=r.get('blocks')
	if not isinstance(blocks,list) or len(blocks)!=1 or not isinstance(blocks[0],list) or len(blocks[0])!=4:raise ValueError('incomplete paired block')
	for arm in blocks[0]:
		if arm.get('shader_sha256')!=sha or arm.get('device_info')!=device or arm.get('output_sha256')!=oracle or arm.get('correctness')!='exact_bytes':raise ValueError('arm shader/device/oracle differs')
	verify_artifacts(r,folder)
	return r


def verify_negative(folder,code,binding='1'):
	folder=Path(folder);attempt=load(folder/'attempt.json');s=load(folder/'ai-summary.json')
	reason=f'correctness failure: binding {binding} differs from independent oracle'
	if code==0 or attempt.get('status')!='incomplete_or_failed' or attempt.get('reason')!=reason or s.get('status')!='incomplete_or_failed' or s.get('reason')!=reason or s.get('timing_verdict') is not None or any((folder/f).exists() for f in ('results.json','summary.md','report.html')):raise ValueError('negative oracle did not fail as expected')
