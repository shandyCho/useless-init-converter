#!/usr/bin/env python3
"""Make the tables of the code structure document: every function and type.

render.py OUTDIR   one Markdown file per tab
render.py --check  only compare items/*.txt with the sources

Ends with 1, and says what, when a function, type or file has no description
or a description has lost its item.
"""
import os
import sys
from collections import Counter, defaultdict

sys.dont_write_bytecode = True  # no __pycache__ in the repository

import calls
from calls import callers, edges, fns, key, types
from source import match, txt

HERE = os.path.dirname(os.path.abspath(__file__))

# Tab (items/TAB.txt, OUTDIR/TAB.md) -> title, lead, its crates with the names
# they have in front of a function of another crate.
TABS = {
    'base': ('uinitconverter-base', '모든 크레이트가 함께 쓰는 바탕이다.',
             {'uinitconverter-base': 'base'}),
    'gen': ('uinitconverter-gen', '유닛 파일을 s6-rc 데이터베이스로 바꾼다.',
            {'uinitconverter-gen': 'gen'}),
    'runner': ('uinitconverter-runner', '유닛 하나를 실제로 실행한다.',
               {'uinitconverter-runner': 'runner'}),
    'exec': ('uinitconverter-exec',
             '프로세스의 격리, cgroup, 소켓, 명령줄을 맡는 라이브러리다.',
             {'uinitconverter-exec': 'exec'}),
    'daemon': ('uinitconverterd',
               '`initconvertd`, 곧 systemd의 D-Bus 인터페이스를 맡는 데몬이다.',
               {'uinitconverterd': 'uinitconverterd'}),
    'cli': ('uinitconverter (initconvert)',
            '사용자가 부르는 `initconvert`와 부팅, 종료의 단계들이다.',
            {'uinitconverter': 'initconvert'}),
    'timers': ('uinitconverter-timers', '`.timer`와 `.path` 유닛을 실행한다.',
               {'uinitconverter-timers': 'timers'}),
    'devices': ('uinitconverter-devices', '장치가 원하는 유닛을 시작한다.',
                {'uinitconverter-devices': 'devices'}),
    'install': ('uinitconverter-install',
                '`[Install]` 절을 처리한다. 데몬이 라이브러리로 쓴다.',
                {'uinitconverter-install': 'install'}),
    'client': ('uinitconverter-client, version',
               '작은 크레이트 둘이다. `uinitconverter-client`는 데몬에 요청하는 D-Bus '
               '클라이언트이고, `uinitconverter-version`은 버전을 알려 준다.',
               {'uinitconverter-client': 'client', 'uinitconverter-version': 'version'}),
    'fdstore': ('uinitconverter-fdstore',
                '코어와 코드를 나누지 않는 독립 도구다. 서비스의 파일 디스크립터를 맡아 둔다.',
                {'uinitconverter-fdstore': 'fdstore'}),
    'relay': ('uinitconverter-journal-relay',
              '코어와 코드를 나누지 않는 독립 도구다. journald 없이 쓸 때 로그를 syslog로 넘긴다.',
              {'uinitconverter-journal-relay': 'journal-relay'}),
}
SHORT = {crate: name for _, _, crates in TABS.values() for crate, name in crates.items()}
KIND = {'struct': '구조체', 'enum': '열거형', 'trait': '트레이트', 'union': '공용체'}
# Who calls a trait's methods.
TRAIT = {
    'Drop': '값이 사라질 때 Rust가 부름',
    'ReadHalf': 'zbus가 부름',
    'serde::Serialize': 'zbus가 답을 보낼 때 부름',
    'AsRawFd': 'tokio가 부름',
}
# More callers than this are only counted.
MOST_CALLERS = 12

types_named = defaultdict(list)
for t in types:
    types_named[t['name']].append(t)


def read_items():
    """{file: description}, {(file, kind, name): description} from items/*.txt."""
    files, items = {}, {}
    for tab in TABS:
        file = None
        path = f'{HERE}/items/{tab}.txt'
        for n, line in enumerate(open(path), 1):
            line = line.rstrip('\n')
            if not line:
                continue
            if line.startswith('['):
                file, _, text = line[1:].partition('] ')
                where, k = files, file
            else:
                kind, name, text = (line.split(' ', 2) + ['', ''])[:3]
                where, k = items, (file, kind, name)
            if not text or k in where:
                sys.exit(f'{path}:{n}: no description, or a second one')
            where[k] = text
    return files, items


def check(files, items):
    """What the descriptions lack or have too much, as lines."""
    have = {(t['file'], t['kind'], t['name']) for t in types}
    have |= {(f['file'], 'fn', key(f)) for f in fns}
    sources = {k[0] for k in have}
    lines = [f'new: [{f}]' for f in sorted(sources - set(files))]
    lines += [f'gone: [{f}]' for f in sorted(set(files) - sources)]
    lines += ['new: ' + ' '.join(k) for k in sorted(have - set(items))]
    lines += ['gone: ' + ' '.join(k) for k in sorted(set(items) - have)]
    lines += [f'no tab in render.py: {c}' for c in sorted({f['cr'] for f in fns} - set(SHORT))]
    if len(have) != len(fns) + len(types):
        lines.append('two items of one file have the same name')
    return lines


def in_src(path):
    return path.split('/src/')[1] if '/src/' in path else os.path.basename(path)


def module(x):
    """The last part of the module path, as it stands in front of a name."""
    m = in_src(x['file'])[:-3].split('/')[-1]
    if m == 'lib':
        return SHORT[x['cr']]
    return 'daemon' if m == 'mod' else m


def fn_name(f, seen_from):
    """A function's name in the row of another."""
    if f['impl']:
        same = {t['file'] for t in types_named[f['impl']] if t['cr'] == f['cr']}
        front = module(f) + '::' if len(same) > 1 and f['file'] != seen_from['file'] else ''
        return f"{front}{f['impl']}::{f['name']}"
    if f['file'] == seen_from['file']:
        return f['name']
    if f['cr'] == seen_from['cr']:
        return f"{module(f)}::{f['name']}"
    front = SHORT[f['cr']] + '::'
    if in_src(f['file']) != 'lib.rs':
        front += module(f) + '::'
    return front + f['name']


def type_name(t, seen_from):
    if t['cr'] != seen_from['cr']:
        return f"{SHORT[t['cr']]}::{t['name']}"
    same = sum(x['cr'] == t['cr'] for x in types_named[t['name']])
    front = module(t) + '::' if same > 1 and t['file'] != seen_from['file'] else ''
    return front + t['name']


def code(names):
    return ', '.join(f'`{n}`' for n in names)


def names_near_first(ids, f):
    """Names of functions: those of f's file first, then of its crate."""
    def order(i):
        x = fns[i]
        return x['cr'] != f['cr'], x['file'] != f['file'], x['cr'], x['file'], x['line']
    return list(dict.fromkeys(fn_name(fns[i], f) for i in sorted(ids, key=order)))


def called_from(f):
    if f['name'] == 'main' and in_src(f['file']) == 'main.rs':
        return '프로그램의 시작점'
    if f['name'] == 'main' and in_src(f['file']) == 'build.rs':
        return 'cargo가 빌드할 때 실행'
    if f['trait']:
        return TRAIT.get(f['trait'], f"`{f['trait']}` 트레이트의 메서드")
    ids = callers[f['id']]
    if not ids:
        return '시험에서만 부름'
    names = names_near_first(ids, f)
    if len(names) <= MOST_CALLERS:
        return code(names)
    count = Counter(SHORT[fns[i]['cr']] for i in sorted(ids))
    return f'{len(ids)}곳: ' + ', '.join(f'{c} {n}' for c, n in count.most_common())


def fields(t):
    """The names of a struct's fields, or an enum's variants with their data."""
    T = t['toks']
    if t['open'] == '(':
        text = txt([x for x in T if x[1] != 'pub'])
        return ['(' + text.replace('(super)', '').replace('(crate)', '').rstrip(', ') + ')']
    out, i = [], 0
    while i < len(T):
        if T[i][1] == '#':
            i = match(T, i + 1) + 1
        elif T[i][1] == 'pub':
            i = match(T, i + 1) + 1 if T[i + 1][1] == '(' else i + 1
        elif T[i][0] == 'id':
            end, depth = i + 1, 0
            while end < len(T) and not (T[end][1] == ',' and depth == 0):
                depth += T[end][1] in ('(', '[', '<', '{')
                depth -= T[end][1] in (')', ']', '>', '}')
                end += 1
            out.append(txt(T[i:end]) if t['kind'] == 'enum' else T[i][1])
            i = end + 1
        else:
            i += 1
    return out


def held_types(t):
    """The workspace's types in the fields of t."""
    T, out, depth = t['toks'], [], 0
    for i, (kind, word, _) in enumerate(T):
        if word in ('(', '[', '{', '<'):
            depth += 1
        elif word in (')', ']', '}', '>') and T[i - 1][1] != '-':
            depth -= 1
        if kind != 'id' or word not in types_named:
            continue
        if t['kind'] == 'enum' and depth == 0:
            continue  # a variant's name
        if word == 'Call' and t['file'].endswith('received.rs'):
            continue  # a type alias of that file, not caller.rs's struct
        found = [x for x in types_named[word] if x['cr'] in calls.RE[t['cr']]]
        before = T[i - 2][1] if i > 1 and T[i - 1][1] == '::' else 'self'
        if before in ('super', 'crate', 'self') or before.startswith('uinitconverter'):
            found = ([x for x in found if x['file'] == t['file']]
                     or [x for x in found if x['cr'] == t['cr']] or found)
        else:
            found = [x for x in found if x['file'].endswith(f'/{before}.rs')]
        if found and found[0] is not t and found[0] not in out:
            out.append(found[0])
    return out


def row(*cells):
    return '| ' + ' | '.join(c.replace('|', '\\|') for c in cells) + ' |'


def render(tab, files, items, holds, held_by):
    title, lead, crates = TABS[tab]
    n_fns = sum(f['cr'] in crates for f in fns)
    n_types = sum(t['cr'] in crates for t in types)
    out = [f'# {title}', '',
           f'{lead} 함수 {n_fns}개와 타입 {n_types}개가 있다. '
           '표를 읽는 법은 첫 탭의 "전체 목록" 절에 있다.', '']
    # In the order of items/TAB.txt.
    for path, text in files.items():
        crate = path.split('/')[1]
        if crate not in crates:
            continue
        name = path.split('/', 2)[2]
        out += [f'## {crate}/{name}' if len(crates) > 1 else f'## {name}', '', text, '']
        here = [t for t in types if t['file'] == path]
        if here:
            out += [row('타입', '하는 일', '필드 또는 값', '필드로 쓰는 타입', '이 타입을 가진 타입'),
                    row(*['---'] * 5)]
            for t in here:
                both = [code(type_name(x, t) for x in side[id(t)]) for side in (holds, held_by)]
                out.append(row(f"`{t['name']}` ({KIND[t['kind']]})",
                               items[path, t['kind'], t['name']],
                               *(c or '없음' for c in [code(fields(t))] + both)))
            out.append('')
        here = [f for f in fns if f['file'] == path]
        if here:
            out += [row('함수', '하는 일', '부르는 함수', '불리는 곳'), row(*['---'] * 4)]
            for f in here:
                name = f"{f['impl']}::{f['name']}" if f['impl'] else f['name']
                out.append(row(f'`{name}`', items[path, 'fn', key(f)],
                               code(names_near_first(edges[f['id']], f)) or '없음',
                               called_from(f)))
            out.append('')
    return '\n'.join(out), n_fns, n_types


def main():
    if len(sys.argv) != 2 or sys.argv[1] in ('-h', '--help'):
        sys.exit(__doc__)
    files, items = read_items()
    problems = check(files, items)
    if problems:
        sys.exit('\n'.join(problems))
    if sys.argv[1] == '--check':
        print(f'{len(fns)} functions and {len(types)} types, each with a description')
        return
    holds = {id(t): held_types(t) for t in types}
    held_by = defaultdict(list)
    for t in types:
        for x in holds[id(t)]:
            held_by[id(x)].append(t)
    os.makedirs(sys.argv[1], exist_ok=True)
    for tab in TABS:
        text, n_fns, n_types = render(tab, files, items, holds, held_by)
        with open(f'{sys.argv[1]}/{tab}.md', 'w') as out:
            out.write(text)
        print(f'{tab}.md: {n_fns} functions, {n_types} types')
    print(f'{len(fns)} functions, {len(types)} types, {sum(map(len, edges.values()))} calls')


if __name__ == '__main__':
    main()
