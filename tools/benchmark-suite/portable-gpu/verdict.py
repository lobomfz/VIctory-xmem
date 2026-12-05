"""Conservative result classification and human-readable, offline reports."""
import html
import math
from pathlib import Path


LABELS = {
	'improved': 'IMPROVED', 'improvement': 'IMPROVED',
	'regressed': 'REGRESSION', 'no_detected_difference':'NO DETECTED DIFFERENCE', 'failed':'FAILED', 'regression': 'REGRESSION',
	'equivalent_within_threshold': 'EQUIVALENT (within threshold)',
	'no_significant_difference': 'NO DETECTED DIFFERENCE',
	'inconclusive': 'INCONCLUSIVE', 'descriptive': 'DESCRIPTIVE ONLY',
	'identical_spirv_control': 'IDENTICAL CODE — CONTROL',
	'descriptive_renderer_only': 'SOFTWARE / OTHER RENDERER ONLY',
	'unsupported': 'UNSUPPORTED', 'unavailable': 'UNAVAILABLE',
	'failed_correctness_validation': 'CORRECTNESS FAILED',
}


def finite_number(v):
	return type(v) in (int, float) and math.isfinite(v)


def number(v, unit=''):
	return f'{v:.6g}{unit}' if finite_number(v) else '—'


def percent(v):
	return f'{v:+.2f}%' if finite_number(v) else '—'


def interval(v):
	return f'[{percent(v[0])}, {percent(v[1])}]' if isinstance(v, (list, tuple)) and len(v)==2 and all(map(finite_number,v)) else '—'


def normalized(value):
	return str(value or '').strip().lower().replace(' ', '_')


def label(value):
	return LABELS.get(normalized(value), str(value or 'unavailable').replace('_', ' ').upper())


def gpu_verdict(report):
	stats=report['timestamp_comparison']; cls=stats['classification']
	if report['identical_spirv']:
		return 'identical_code', 'IDENTICAL CODE — no optimization-specific execution evidence'
	if report['evidence']!='native_device_execution':
		return 'correctness_only', 'CORRECTNESS PASSED — hardware performance not measured'
	return {'improved':('improved','IMPROVED on this device and fixture'),
		'regressed':('regressed','REGRESSION on this device and fixture'),
		'equivalent_within_threshold':('equivalent','EQUIVALENT within the practical threshold')}.get(cls,('inconclusive','INCONCLUSIVE — no confirmed direction'))


def pr_verdict(report):
	# original #322 classification is preserved; do not combine incomparable metrics into one score
	counts={k:0 for k in ('improved','regressed','no_detected_difference','inconclusive','unsupported','failed')}
	if report.get('compatible') is not True:
		return {'status':'invalid','headline':'INCOMPATIBLE — no performance verdict','counts':counts}
	for row in report.get('rows',[]):
		cls=normalized(row.get('classification')); states=(row.get('baseline_status'),row.get('candidate_status'))
		if any(s in ('error','failed_correctness') for s in states) or cls=='failed_correctness_validation' or row.get('equivalence')=='diverged': key='failed'
		elif states!=('passed','passed') or cls=='unsupported': key='unsupported'
		elif row.get('review_gate') or (row.get('is_gpu') and row.get('execution_kind')!='native_device_execution'): key='inconclusive'
		elif cls in ('improvement','improved','regression','regressed'):
			ci=row.get('confidence') or {}; lo,hi=row.get('review_ci95_pct') or [None,None]; delta=row.get('change_pct')
			# require complete paired evidence and a direction consistent with the interval
			if (report.get('interleaved') is True and (report.get('rounds') or 0)>=4 and (ci.get('blocks') or 0)>=4
				and all(map(finite_number,(lo,hi,delta))) and lo<=delta<=hi
				and row.get('equivalence') in ('identical','semantic_ok')):
				key='improved' if cls in ('improvement','improved') and hi<-2 else 'regressed' if cls in ('regression','regressed') and lo>2 else 'inconclusive'
			else:key='inconclusive'
		elif cls=='no_significant_difference' and row.get('review_ci95_pct') and report.get('interleaved') is True and (report.get('rounds') or 0)>=4 and row.get('equivalence') in ('identical','semantic_ok'):key='no_detected_difference'
		else:key='inconclusive'
		row['review_classification']=key
		counts[key]+=1
	coverage=normalized((report.get('coverage') or {}).get('status'))
	if counts['failed']: status,headline='failed','FAILED — correctness or execution error'
	elif coverage in ('documentation_only','no_changed_runtime_code'): status,headline='not_applicable','DOCUMENTATION ONLY'
	elif counts['improved'] and counts['regressed']:status,headline='mixed','MIXED — improvements and regressions detected'
	elif counts['regressed']:status,headline='regressed','REGRESSION DETECTED'
	elif counts['improved']:status,headline='improved','IMPROVEMENT DETECTED'
	elif counts['no_detected_difference'] and not (counts['inconclusive'] or counts['unsupported']):status,headline='no_detected_difference','NO DETECTED DIFFERENCE (not proof of equivalence)'
	else:status,headline='inconclusive','INCONCLUSIVE — more evidence required'
	if status in ('improved','regressed','mixed','no_detected_difference') and (coverage!='verified' or counts['unsupported'] or counts['inconclusive']):headline+='; incomplete coverage/evidence'
	return {'status':status,'headline':headline,'counts':counts,'coverage':coverage}


def markdown_cell(v):
	return str(v).replace('|','\\|').replace('\r',' ').replace('\n',' ')


def gpu_rows(report):
	rows=[]
	for title,key in [('Device queue timestamp (ms)','timestamp_comparison'),('Host submit + fence wait (ms)','wall_comparison')]:
		s=report[key];rows.append([title,number(s.get('baseline_median_ms')),number(s.get('candidate_median_ms')),percent(s.get('paired_change_pct')),interval(s.get('ci95_pct')),label(s['classification']) + (f' ({label(s["raw_statistical_classification"])})' if s.get('raw_statistical_classification') and not report['identical_spirv'] else '')])
	for title,key in [('Buffer allocation (bytes)','allocated_buffer_bytes'),('Pipeline creation (ms, descriptive)','pipeline_create_ms')]:
		s=report['metrics'][key];a,b=s['baseline'],s['candidate'];rows.append([title,number(a),number(b),percent((b/a-1)*100) if a>0 else '—','—','DESCRIPTIVE ONLY'])
	return rows


def gpu_markdown(report):
	d=report['identity']['device'];v=report['verdict'];info=report['identity'];n=report['executed_profile_counts']
	lines=['# Vulkan fixture comparison','',f'**{v["headline"]}**','',f'Device: {d["device"]} ({report["evidence"]}); driver {d.get("driver_version","unknown")}.',f'Base: `{info.get("base_revision") or info["base"]["sha256"]}` → candidate: `{info.get("candidate_revision") or info["candidate"]["sha256"]}`.',f'Correctness: exact byte oracle; {n["blocks"]} complete paired blocks, {n["samples"]} dispatches per arm.',f'Coverage: {report["coverage"]}.',f'Schedule: {", ".join(report.get("schedule",[]))}. Timestamp quality: {report.get("timestamp_quality") or "no flagged issue"}.',f'Practical threshold: ±{report["timestamp_comparison"].get("practical_threshold_pct",2):g}%. Negative time changes are faster. Paired estimates need not equal pooled median ratios.','', '| Metric | Baseline | Candidate | Change | 95% CI | Verdict |','|---|---:|---:|---:|---|---|']
	lines+=['| '+' | '.join(map(markdown_cell,r))+' |' for r in gpu_rows(report)]
	lines+=['',f'**Next action:** {report["recommendation"]}.','', 'No gameplay FPS inference. Host-visible buffer allocations are not total VRAM. Host wait and pipeline creation are not GPU execution speed. Confidence intervals are per workload, not simultaneous across a suite.','']
	return '\n'.join(lines)


def render_html(title,headline,metadata,headers,rows,footnotes):
	# escaped static document: works offline, no scripts, trackers or dependencies
	e=lambda x:html.escape(str(x),quote=True)
	def css_class(row):
		status=str(row[-1]).upper()
		if status.startswith(('REGRESSION','FAILED','CORRECTNESS FAILED')):return 'bad'
		if status.startswith('IMPROVED'):return 'good'
		return 'neutral'
	return '<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>'+e(title)+'</title><style>body{font:15px/1.5 system-ui,sans-serif;color:#142033;background:#f4f6f9;margin:0}main{max-width:1160px;margin:32px auto;padding:24px;background:white;border:1px solid #dfe4ea;border-radius:12px}h1{font-size:24px}h2{font-size:18px;border-left:4px solid #52647a;padding-left:12px}p{overflow-wrap:anywhere}table{width:100%;border-collapse:collapse;font-variant-numeric:tabular-nums}th,td{text-align:left;padding:10px;border-bottom:1px solid #e1e6ed}th{background:#edf1f5}td:not(:first-child){white-space:nowrap}td:last-child{white-space:normal;font-weight:600}.good td:last-child{color:#087443}.bad td:last-child{color:#b42318}.neutral td:last-child{color:#475569}.table{overflow-x:auto}small{color:#475569}</style><main><h1>'+e(title)+'</h1><h2>'+e(headline)+'</h2>'+''.join('<p>'+e(x)+'</p>' for x in metadata)+'<div class="table"><table><thead><tr>'+''.join('<th>'+e(x)+'</th>' for x in headers)+'</tr></thead><tbody>'+''.join('<tr class="'+css_class(row)+'">'+''.join('<td>'+e(x)+'</td>' for x in row)+'</tr>' for row in rows)+'</tbody></table></div>'+''.join('<p><small>'+e(x)+'</small></p>' for x in footnotes)+'</main></html>\n'


def gpu_html(report):
	d=report['identity']['device'];i=report['identity']
	return render_html('Vulkan fixture comparison',report['verdict']['headline'],[f'{d["device"]} • {report["evidence"]} • driver {d.get("driver_version","unknown")}',f'Base {i.get("base_revision") or i["base"]["sha256"]} → candidate {i.get("candidate_revision") or i["candidate"]["sha256"]}',f'Exact-byte oracle passed; {report["completed_blocks"]} complete paired blocks; {report["coverage"]}.'],['Metric','Baseline','Candidate','Change','95% CI','Verdict'],gpu_rows(report),[report['recommendation'],'Negative time change = faster. ±2% practical threshold. Per-workload confidence intervals, no gameplay FPS inference. Host-visible buffer allocation is not total VRAM.',f'Timestamp quality: {report.get("timestamp_quality") or "no flagged issue"}. Schedule: {", ".join(report.get("schedule",[]))}.'])
