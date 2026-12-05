#!/usr/bin/env python3
"""在临时目录执行固定提交，输出 UTF-8 黄金语料。"""
from __future__ import annotations

import argparse
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile

CORPUS = Path(__file__).resolve().parents[1]
REPO = CORPUS.parents[1]
PY = '4aeb2263325852aa3da7dda8929750821276238b'
EL = '35b8388e69517b87542e68e878bf9cef8361917b'
EDGE = 'c2f8a8faed46a3b3faf2b60ba91b19dbf9f46d2e'
ASSETS = 'c1345e00e5031cf560b1fcf79017706b09c5609a'
XS = 'b6cfaaeca8aa6a95e2f07ccaef606e301fa8ad7a'
PF = '2d5c6afed9240f2bdb98634b5b8b1fab352aefa5'


def git(repo: Path, *args: str) -> bytes:
    return subprocess.check_output(['git', '-C', str(repo), *args])


def archive(repo: Path, rev: str, dest: Path, *paths: str) -> None:
    with tarfile.open(fileobj=io.BytesIO(git(repo, 'archive', rev, *paths))) as content:
        content.extractall(dest, filter='data')


def write(path: Path, obj: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(obj, ensure_ascii=False, indent=2, allow_nan=False) + '\n', encoding='utf-8', newline='\n')


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--submodule-root', type=Path, default=REPO / 'third_party',
                        help='含两个已初始化子模块的 third_party 目录，只读取固定提交')
    parser.add_argument('--output', type=Path, default=CORPUS)
    args = parser.parse_args()
    os.environ.setdefault('QT_QPA_PLATFORM', 'offscreen')
    sys.dont_write_bytecode = True
    with tempfile.TemporaryDirectory(prefix='bdsp-corpus-') as temp:
        root = Path(temp)
        legacy, electron = root / 'pyside6', root / 'electron'
        archive(REPO, PY, legacy, 'src', 'tests', 'script', 'packaging/project_xs_overrides')
        archive(REPO, EL, electron, 'desktop')
        archive(REPO, EDGE, root / 'electron-edge', 'desktop')
        for name, rev, paths in (
            ('Project_Xs_CHN', XS, ('src', 'configs', 'images')),
            ('PokeFinder', PF, ('Core',)),
        ):
            checkout = args.submodule_root.resolve() / name
            if Path(os.fsdecode(git(checkout, 'rev-parse', '--show-toplevel')).strip()).resolve() != checkout:
                parser.error(f'{checkout} 尚未初始化。请初始化子模块或指定 --submodule-root。')
            archive(checkout, rev, legacy / 'third_party' / name, *paths)
        sys.path.insert(0, str(legacy / 'src'))
        sys.path.insert(0, str(legacy / 'third_party/Project_Xs_CHN/src'))
        from blink_vectors import extract as blink
        from other_vectors import extract as other
        data = blink(legacy) | other(legacy, electron, root, REPO)
        for name, case in sorted(data.items()):
            write(args.output / name, {'schemaVersion': 1, **case})
            print(f'generated {name}', flush=True)


if __name__ == '__main__':
    main()
