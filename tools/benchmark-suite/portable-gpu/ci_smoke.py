#!/usr/bin/env python3
"""Portable CTest/CI entry point for real positive and negative Vulkan controls."""
import argparse
import subprocess
import sys
import tempfile
from pathlib import Path


def main():
	p=argparse.ArgumentParser(description=__doc__)
	p.add_argument('--runner',required=True);p.add_argument('--mode',choices=('auto','hardware','software'),default='auto')
	a=p.parse_args()
	with tempfile.TemporaryDirectory(prefix='victory-vulkan-ci-') as tmp:
		out=Path(tmp)/'controls'
		code=subprocess.run([sys.executable,str(Path(__file__).with_name('bench.py')),'selftest','--runner',a.runner,'--mode',a.mode,'--profile','quick','--groups','64','--budget','45','--out',str(out)],check=False).returncode
		for path in ('selftest.json','aa/ai-summary.json','negative/attempt.json'):
			f=out/path
			if f.is_file():print(f'{path}: {f.read_text()}')
		return code

if __name__=='__main__':sys.exit(main())
