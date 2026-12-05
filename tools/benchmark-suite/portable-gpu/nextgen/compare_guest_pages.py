"""Compare exact production guest-page exports through the bounded Vulkan path."""
import argparse
from pathlib import Path
import sys

from common import atomic_json, deadline, execute, load, new_output, remaining
from guest_page_oracle import FIXTURES, write_fixture
from setup_tools import CONVERTER_REV, cache_session
from spirv import inspect


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('base-export', 'candidate-export', 'base-revision', 'candidate-revision', 'tools', 'out'):
        parser.add_argument('--' + arg, required=True)
    parser.add_argument('--fixture', choices=FIXTURES, default='guest_pages')
    parser.add_argument('--groups', type=int, default=8)
    parser.add_argument('--profile', choices=('quick', 'standard', 'full'), default='quick')
    parser.add_argument('--mode', choices=('auto', 'hardware', 'software'), default='auto')
    parser.add_argument('--budget', type=int, default=120)
    parser.add_argument('--require-directory-reuse', action='store_true')
    args = parser.parse_args()
    end = deadline(args.budget)
    out = new_output(args.out)
    label = 'portable-' + args.fixture
    package = Path(__file__).resolve().parents[1]
    with cache_session(args.tools) as (tools, env):
        manifest = write_fixture(Path(args.base_export) / (label + '.guest.bin'), out / 'oracle', args.fixture, args.groups)
        pair = out / 'pair'
        execute([
            sys.executable, package / 'production_pair.py',
            '--base-export', args.base_export, '--candidate-export', args.candidate_export,
            '--base-revision', args.base_revision, '--candidate-revision', args.candidate_revision,
            '--fixture', label, '--manifest', manifest, '--converter-id', CONVERTER_REV,
            '--runner', tools['runner'], '--mode', args.mode, '--profile', args.profile,
            '--budget', str(int(remaining(end))), '--out', pair, '--',
            tools['converter'], '{input}', '--output', '{output}', '--validate',
            '--ssbo-uav', '--ssbo-srv', '--no-bda',
            '--root-constant', '0', '0', '0', '4', '--root-constant-inline-ubo', '0', '1',
        ], end, env=env, log=out / 'pair.log')
        report = load(pair / 'ai-summary.json')
        if (report['status'] != 'complete' or report['fixture'] != label
                or report['correctness'] != 'exact_bytes_against_manifest_oracle'):
            raise ValueError('missing verified production execution evidence')
        base, cand = (inspect(pair / f'{arm}.spv') for arm in ('base', 'candidate'))
        if (report['base_sha256'], report['candidate_sha256']) != (base['sha256'], cand['sha256']):
            raise ValueError('directory evidence does not match executed SPIR-V')
        base_loads, cand_loads = (info['direct_descriptor_loads'].get('1:254', 0) for info in (base, cand))
        if not base_loads or not cand_loads:
            raise ValueError('missing direct page-directory access')
        active = cand_loads < base_loads
        retained_crossing = args.fixture != 'guest_pages_crossing' or cand_loads >= 2
        atomic_json(out / 'activation.json', {
            'scope': 'static SPIR-V directory load sites; not measured transactions',
            'fixture': label, 'base_sha256': base['sha256'], 'candidate_sha256': cand['sha256'],
            'base_directory_load_sites': base_loads, 'candidate_directory_load_sites': cand_loads,
            'directory_reuse_observed': active, 'crossing_directory_load_retained': retained_crossing,
            'production_report': 'pair/ai-summary.json',
        })
        if not retained_crossing or (args.require_directory_reuse and not active):
            raise ValueError('missing required directory activation or crossing evidence')
    print(out / 'activation.json')


if __name__ == '__main__':
    main()
