"""Use a verified tool cache for a native benchmark CLI invocation."""
import argparse
from pathlib import Path
import sys

from common import deadline, process
from setup_tools import cache_session


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--repo', required=True, type=Path)
    parser.add_argument('--tools', required=True, type=Path)
    parser.add_argument('--binary', required=True, type=Path)
    parser.add_argument('--budget', required=True, type=float)
    parser.add_argument('args', nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if not args.args or args.args[0] != '--':
        parser.error('pass benchmark arguments after --')
    end = deadline(args.budget)
    with cache_session(args.tools, args.repo) as (_, env):
        env.pop('BENCH_VULKAN_TOOLS', None)
        code, _ = process([args.binary, *args.args[1:]], end, env=env)
    return code


if __name__ == '__main__':
    sys.exit(main())
