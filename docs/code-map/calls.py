"""Which function calls which: fns (with id, cr), types, edges and callers.

The types of variables and fields are followed only as far as it takes to
resolve method calls; what can't be resolved is left out, never guessed from
the name of a common std method. manual-calls.txt has the calls found by
reading the source.
"""
import glob
import os
import re
import sys
import tomllib
from collections import defaultdict

import source
from source import fns, types, uses

def crate(f):
    return f.split('/')[1]

def key(f):
    """The name of a function in the files here: [outer function/][Type::]name."""
    return (f['infn'] + '/' if f['infn'] else '') + (f['impl'] + '::' if f['impl'] else '') + f['name']
DEPS = {}
for p in glob.glob(source.ROOT + 'crates/*/Cargo.toml') + glob.glob(source.ROOT + 'standalone/*/Cargo.toml'):
    d = tomllib.load(open(p, 'rb'))
    DEPS[p.split('/')[-2]] = [k for k in d.get('dependencies', {}) if k.startswith('uinitconverter')]

def reach(c, seen=None):
    """A crate and the workspace crates it depends on, directly or not."""
    seen = seen or {c}
    for d in DEPS.get(c, []):
        if d not in seen:
            seen.add(d)
            reach(d, seen)
    return seen
RE = {c: reach(c) for c in DEPS}

def modpath(f, mod):
    p = f['file'].split('/src/')[-1][:-3].split('/') if '/src/' in f['file'] else ['build']
    if p[-1] == 'mod':
        p = p[:-1]
    if p in (['lib'], ['main']):
        p = []
    return p + f['mod']
for i, f in enumerate(fns):
    f['id'] = i
    f['cr'] = crate(f['file'])
    f['mp'] = modpath(f, 0)
TY = defaultdict(list)
for t in types:
    t['cr'] = crate(t['file'])
    t['mp'] = modpath(t, 0)
    TY[t['name']].append(t)
by = defaultdict(list)
for f in fns:
    by[f['name']].append(f)
METH = defaultdict(list)
for f in fns:
    if f['impl']:
        METH[f['impl'], f['name']].append(f)
free = defaultdict(list)
for f in fns:
    if not f['impl']:
        free[f['name']].append(f)
WR = re.compile("^(?:&|mut |'\\w+ |dyn |impl )+")

def clean(t, self_=None, keepopt=False):
    """strip refs and smart wrappers to a type name"""
    if not t:
        return None
    t = t.strip()
    while True:
        n = WR.sub('', t).strip()
        m = re.match('^(?:[\\w]+::)*(Arc|Rc|Box|Mutex|RwLock|RefCell|Cell|MutexGuard|RwLockReadGuard|RwLockWriteGuard|Ref|RefMut|Cow|OnceLock|LazyLock|AsyncFd|Weak)<(.*)>$', n)
        if m:
            n = m.group(2)
            n = re.sub("^'\\w+,\\s*", '', n)
            n = n.split(', ')[0] if m.group(1) == 'Cow' else n
        if n == t:
            break
        t = n
    return t

def head(t):
    if not t:
        return None
    return re.sub('<.*', '', t).split('::')[-1].strip()

def inner(t):
    """The element type of an Option, Result, Vec or slice."""
    t = clean(t)
    m = re.match('^(?:\\w+::)*(Option|Result|Vec|VecDeque|io::Result)<(.*)>$', t or '')
    if m:
        a = m.group(2)
        d = 0
        for i, ch in enumerate(a):
            if ch in '<([':
                d += 1
            if ch in '>)]':
                d -= 1
            if ch == ',' and d == 0:
                return a[:i]
        return a
    m = re.match('^\\[(.*?)(;.*)?\\]$', t or '')
    return m.group(1) if m else t

def ret(f):
    """The return type in a signature."""
    m = re.search('\\)\\s*->\\s*(.*?)(?:\\bwhere\\b.*)?$', f['sig'])
    if not m:
        return None
    r = m.group(1).strip()
    if f['impl']:
        r = re.sub('\\bSelf\\b', f['impl'], r)
    return r

def params(f):
    """Parameter name -> type."""
    s = f['sig']
    i = s.index('(', s.index(f['name']) + len(f['name'])) if '<' not in s.split('(')[0] else None
    if i is None:
        k = s.index(f['name']) + len(f['name'])
        d = 0
        for j in range(k, len(s)):
            if s[j] == '<':
                d += 1
            if s[j] == '>' and s[j - 1] != '-':
                d -= 1
            if s[j] == '(' and d == 0:
                i = j
                break
    d = 0
    out = []
    cur = ''
    for j in range(i + 1, len(s)):
        c = s[j]
        if c in '(<[{':
            d += 1
        if c in ')>]}' and (not (c == '>' and s[j - 1] == '-')):
            if c == ')' and d == 0:
                break
            d -= 1
        if c == ',' and d == 0:
            out.append(cur)
            cur = ''
            continue
        cur += c
    out.append(cur)
    r = {}
    for p in out:
        m = re.match('^(?:#\\[.*?\\])?\\s*(?:mut )?(\\w+):\\s*(.*)$', p.strip())
        if m:
            r[m.group(1)] = m.group(2)
        elif re.search('\\bself$', p.strip()):
            r['self'] = f['impl']
    return r

def pick(c, f):
    """best candidate(s) for a path/bare name seen from f"""
    c = [x for x in c if x['cr'] in RE[f['cr']]]
    if len(c) > 1:
        s = [x for x in c if x['file'] == f['file'] and x['mod'] == f['mod']] or [x for x in c if x['file'] == f['file']] or [x for x in c if x['cr'] == f['cr']]
        if s:
            c = s
    return c
USE = {}

def usemap(file):
    """A file's `use` items: (name -> path, glob paths)."""
    if file in USE:
        return USE[file]
    m = {}
    globs = []

    def ex(pre, s):
        s = s.strip()
        d = 0
        b = s.find('{')
        if b >= 0:
            p = pre + s[:b]
            body = s[b + 1:s.rindex('}')]
            cur = ''
            for ch in body + ',':
                if ch == '{':
                    d += 1
                if ch == '}':
                    d -= 1
                if ch == ',' and d == 0:
                    if cur.strip():
                        ex(p, cur)
                    cur = ''
                else:
                    cur += ch
            return
        full = (pre + s).strip()
        if ' as ' in full:
            a, al = full.split(' as ')
            m[al.strip()] = a.strip().split('::')
        elif full.endswith('::self'):
            q = full.split('::')[:-1]
            m[q[-1]] = q
        elif full.endswith('::*'):
            globs.append(full.split('::')[:-1])
        else:
            q = full.split('::')
            m[q[-1]] = q
    for u in uses.get(file, []):
        ex('', u)
    USE[file] = (m, globs)
    return USE[file]
STD = set('std core alloc libc tokio zbus zvariant serde_json io fs env process thread mem ptr cmp fmt ffi str iter'.split())
ALIAS = defaultdict(dict)
for fl, us in uses.items():
    for al, real in re.findall('(\\w+) as (\\w+)', ' '.join(us)):
        ALIAS[crate(fl)][real] = al
BU = {}

def bodyuse(f):
    """The same for the `use` items inside a function."""
    if f['id'] in BU:
        return BU[f['id']]
    T = f['T']
    out = []
    i = 0
    while i < len(T):
        if T[i][0] == 'id' and T[i][1] == 'use':
            j = i
            while T[j][1] != ';':
                j += 1
            out.append(source.txt(T[i + 1:j]))
            i = j
        i += 1
    key = 'body%d' % f['id']
    uses[key] = out
    BU[f['id']] = usemap(key) if out else ({}, [])
    return BU[f['id']]

def resolve_path(seg, f, loose=True):
    """list of path segments -> candidate fns"""
    m, gl = usemap(f['file'])
    name = seg[-1]
    bm, bg = bodyuse(f)
    if bm or bg:
        m = {**m, **bm}
        gl = gl + bg
    r = resolve0(seg, f, m, gl, name)
    if r:
        return r
    if len(seg) >= 2 and seg[-2] in ALIAS[f['cr']] and (seg[-2] not in STD):
        r = resolve0(seg[:-2] + [ALIAS[f['cr']][seg[-2]], name], f, m, gl, name)
        if r:
            return r
    if loose and len(seg) == 1 and (name not in m):
        c = [x for x in free[name] if x['cr'] in RE[f['cr']] and x['infn'] is None]
        c = [x for x in c if x['cr'] == f['cr']] if len([x for x in c if x['cr'] == f['cr']]) == 1 else c
        if len(c) > 1:
            c = [x for x in c if x['cr'] == 'uinitconverter-base']
        if len(c) == 1:
            return c
    return []

def resolve0(seg, f, m, gl, name):
    if len(seg) == 1:
        if name in m:
            p = m[name]
            if p[0] in STD and p[0] not in ('io', 'fs', 'process', 'env'):
                return []
            r = resolve_path(p, f) if len(p) > 1 else []
            return r
        loc = [x for x in free[name] if x['file'] == f['file'] and (x['infn'] in (None, f['name']) or x['infn'] == f['infn'])]
        if loc:
            return loc[:1] if len(loc) == 1 else [x for x in loc if x['mod'] == f['mod']][:1] or loc[:1]
        for g in gl:
            if g and g[0] == 'libc':
                continue
            c = [x for x in free[name] if x['cr'] in RE[f['cr']] and (not g or (g[-1] in ('super', 'crate', 'self') and x['cr'] == f['cr'] and (x['mp'] == f['mp'][:-1])) or (x['mp'] and x['mp'][-1:] == g[-1:]))]
            if c:
                return c[:1]
        if gl:
            c = [x for x in free[name] if x['cr'] == f['cr'] and x['infn'] is None]
            if len(c) == 1:
                return c
        return []
    q = seg[-2]
    if q == 'Self':
        q = f['impl']
    if q in m and m[q][-1] != q:
        q = m[q][-1]
    if q and q[0].isupper():
        c = pick(METH.get((q, name), []), f)
        return c[:1]
    if len(seg) == 2 and q in STD and (q not in m) and (not any((x['mp'][-1:] == [q] and x['cr'] == f['cr'] for x in free[name]))):
        return []
    if seg[0] in ('std', 'libc', 'tokio', 'core', 'zbus', 'serde_json', 'nix'):
        return []
    if q in m and m[q][0] in ('std', 'libc', 'tokio', 'core', 'zbus'):
        return []
    if q == 'super':
        c = [x for x in free[name] if x['cr'] == f['cr'] and x['mp'] == f['mp'][:-1]]
    elif q in ('crate',):
        c = [x for x in free[name] if x['cr'] == f['cr'] and x['mp'] == []] or [x for x in free[name] if x['cr'] in RE[f['cr']] and x['mp'] == []]
    elif q == 'self':
        c = [x for x in free[name] if x['mp'] == f['mp'] and x['cr'] == f['cr']]
    elif q.startswith('uinitconverter'):
        c = [x for x in free[name] if x['cr'].replace('-', '_') == q and x['mp'] == []]
    else:
        c = [x for x in free[name] if x['mp'][-1:] == [q] and x['cr'] in RE[f['cr']]]
        if len(c) > 1:
            full = (m.get(seg[0], [seg[0]]) + seg[1:])[:-1]
            full = [z for z in full if z not in ('crate', 'super', 'self')]
            s = [x for x in c if x['mp'][-len(full):] == full or x['cr'].replace('-', '_') in full]
            c = s or c
            s = [x for x in c if x['cr'] == f['cr']]
            c = s or c
    if not c and q and (q not in STD):
        r = [x for x in free[name] if x['cr'] in RE[f['cr']] and x['infn'] is None]
        s = [x for x in r if q in x['mp'] or x['cr'].replace('-', '_') == q or x['cr'] == q or (q in ('crate', 'super') and x['cr'] == f['cr'])]
        r = s or (r if len(r) == 1 else [])
        if len(r) == 1 or (len({x['cr'] for x in r}) == 1 and r):
            c = r
    return c[:1]

def fieldtype(tn, fld, f):
    """The type of field fld of type tn."""
    for t in sorted(TY.get(head(clean(tn)) or '', []), key=lambda t: (t['file'] != f['file'], t['cr'] != f['cr'])):
        if fld in t['fields'] and t['cr'] in RE[f['cr']]:
            return t['fields'][fld]
PASS = set('as_ref as_mut clone borrow borrow_mut lock read write await unwrap expect unwrap_or_default as_deref to_owned iter iter_mut into_iter first last next ok get_ref get_mut cloned copied deref to_vec unwrap_or unwrap_or_else take blocking_lock rev filter skip'.split())
KNOWN = set((t['name'] for t in types))
STDM = set(dir(str)) | set(dir(list)) | set(dir(dict)) | set('len push pop insert remove get contains clear is_empty iter next write read flush join spawn wait kill send recv set new from into default fmt drop eq lines bytes chars split find replace starts_with ends_with trim parse map filter all any chain zip take skip min max open create connect accept bind listen shutdown status output args arg env id start stop name path run exit close seek lock entry keys values extend append retain sort first last end cmp hash exists metadata call reply emit cancel abort poll ready add sub call_method'.split())
edges = defaultdict(set)

def bound(f):
    """names bound in the body: name -> (index, is a closure)"""
    T = f['T']
    n = len(T)
    b = {p: (-1, True) for p in params(f)}

    def add(a, z, clo=False):
        for k in range(a, z):
            if T[k][0] == 'id' and T[k][1][0].islower() and (T[k][1] not in ('mut', 'ref')):
                b.setdefault(T[k][1], (z, clo))
    i = 0
    while i < n:
        t = T[i][1]
        if T[i][0] == 'id' and t == 'let':
            j = i + 1
            d = 0
            while j < n and (not (T[j][1] in ('=', ';', ':') and d == 0)):
                if T[j][1] in '([{':
                    d += 1
                if T[j][1] in ')]}':
                    d -= 1
                j += 1
            k = j
            while k < n and T[k][1] != '=' and (T[k][1] != ';'):
                k += 1
            k += 1
            while k < n and T[k][1] in ('move', '&', 'async', 'mut'):
                k += 1
            add(i + 1, j, k < n and T[k][1] in ('|', '||'))
        elif T[i][0] == 'id' and t == 'for':
            j = i + 1
            while j < n and T[j][1] != 'in':
                j += 1
            add(i + 1, j)
        elif t == '|' and i and (T[i - 1][1] in ('(', ',', '=', 'move', '{', '=>')):
            j = i + 1
            d = 0
            while j < n and (not (T[j][1] == '|' and d == 0)):
                j += 1
            if j - i < 40:
                add(i + 1, j)
        elif t == '=>':
            j = i - 1
            d = 0
            while j >= 0 and (not (T[j][1] in ('{', '}', ',', ';') and d == 0)):
                if T[j][1] in ')]}':
                    d += 1
                if T[j][1] in '([{':
                    d -= 1
                if d < 0:
                    break
                j -= 1
            add(j + 1, i)
        i += 1
    return b

def analyse(f):
    """The ids of the functions that f calls or passes on as a value."""
    T = f['T']
    env = dict(params(f))
    n = len(T)
    BD = bound(f)
    res = set()

    def chain_type(i):
        """type of expression ending at token i (inclusive), walking back"""
        parts = []
        j = i
        while j >= 0:
            t = T[j][1]
            if t == '?':
                parts.append(('?',))
                j -= 1
                continue
            if t == ')' or t == ']':
                d = 0
                k = j
                while k >= 0:
                    if T[k][1] in ')]}' and T[k][0] == 'p':
                        d += 1
                    if T[k][1] in '([{' and T[k][0] == 'p':
                        d -= 1
                        if d == 0:
                            break
                    k -= 1
                if t == ']':
                    parts.append(('idx',))
                    j = k - 1
                else:
                    if k > 0 and T[k - 1][0] == 'id' and (T[k - 1][1] not in ('if', 'match', 'while', 'return', 'in', 'else')):
                        seg = [T[k - 1][1]]
                        q = k - 2
                        while q >= 1 and T[q][1] == '::' and (T[q - 1][0] == 'id'):
                            seg.insert(0, T[q - 1][1])
                            q -= 2
                        if q >= 0 and T[q][1] == '.':
                            parts.append(('m', seg[0], k - 1))
                            j = q - 1
                            continue
                        parts.append(('call', seg))
                        break
                    r = chain_type(j - 1) if j - 1 > k else None
                    parts.append(('ty', r))
                    break
                continue
            if T[j][0] == 'id':
                if j > 0 and T[j - 1][1] == '.':
                    parts.append(('f', t))
                    j -= 2
                    continue
                if j > 1 and T[j - 1][1] == '::':
                    parts.append(('ty', None))
                    break
                parts.append(('v', t))
                break
            if T[j][0] == 'num' and j > 0 and (T[j - 1][1] == '.'):
                parts.append(('tup', t))
                j -= 2
                continue
            parts.append(('ty', None))
            break
        ty = None
        for p in reversed(parts):
            if p[0] == 'v':
                ty = env.get(p[1]) if p[1] != 'self' else env.get('self') or f['impl']
            elif p[0] == 'ty':
                ty = p[1]
            elif p[0] == 'call':
                c = resolve_path(p[1], f)
                ty = ret(c[0]) if c else None
                if not c and len(p[1]) >= 2 and (p[1][-2] in KNOWN):
                    ty = p[1][-2]
                if p[1][-1] in ('Some', 'Ok'):
                    ty = None
            elif p[0] == 'f':
                ty = fieldtype(ty, p[1], f) if ty else None
            elif p[0] == '?':
                ty = inner(ty)
            elif p[0] == 'idx':
                ty = inner(ty)
            elif p[0] == 'm':
                if p[1] in PASS and (not METH.get((head(clean(ty)), p[1]))):
                    if p[1] in ('unwrap', 'expect', 'unwrap_or_default', 'ok', 'next', 'first', 'last', 'unwrap_or', 'unwrap_or_else'):
                        ty = inner(ty)
                    elif p[1] == 'lock':
                        ty = clean(ty)
                else:
                    c = pick(METH.get((head(clean(ty)), p[1]), []), f) if ty else []
                    ty = ret(c[0]) if c else ty if p[1] in ('with', 'map_err', 'ok_or', 'ok_or_else', 'filter') else None
            if ty:
                ty = ty.strip()
            if p[0] == 'v' and ty is None and (p[1] in env):
                ty = env[p[1]]
        return ty
    i = 0
    while i < n:
        k, t, _ = T[i]
        if k == 'id' and t in ('let',):
            j = i + 1
            pat = []
            d = 0
            while j < n and (not (T[j][1] in ('=', ';') and d == 0)):
                if T[j][1] in '([{<':
                    d += 1
                if T[j][1] in ')]}>':
                    d -= 1
                j += 1
            pat = T[i + 1:j]
            names = [x[1] for x in pat if x[0] == 'id' and x[1] != 'mut']
            tystr = None
            col = [q for q, x in enumerate(pat) if x[1] == ':']
            if col and pat[0][1] not in ('Some', 'Ok'):
                tystr = source.txt(pat[col[0] + 1:])
            if j < n and T[j][1] == '=' and (tystr is None):
                e = j + 1
                d = 0
                while e < n:
                    if T[e][0] == 'p':
                        if T[e][1] in '([{':
                            if T[e][1] == '{' and d == 0 and (e > j + 1):
                                break
                            d += 1
                        elif T[e][1] in ')]}':
                            if d == 0:
                                break
                            d -= 1
                        elif T[e][1] == ';' and d == 0:
                            break
                    if T[e][1] == 'else' and d == 0:
                        break
                    e += 1
                ty = None
                last = e - 1
                if T[j + 1][0] == 'id' and T[j + 1][1] in KNOWN and (j + 2 < n) and (T[j + 2][1] == '{'):
                    ty = T[j + 1][1]
                elif last > j:
                    ty = chain_type(last)
                if ty and pat and (pat[0][1] in ('Some', 'Ok')):
                    ty = inner(ty)
                tystr = ty
            if tystr:
                nm = [x for x in names if x not in ('Some', 'Ok', 'Err', 'ref')]
                if nm and (not pat or pat[0][1] != '('):
                    env[nm[0]] = tystr
                elif pat and pat[0][1] == '(' and clean(tystr).startswith('('):
                    parts_ = []
                    d = 0
                    cur = ''
                    for ch in clean(tystr)[1:-1]:
                        if ch in '(<[':
                            d += 1
                        if ch in ')>]':
                            d -= 1
                        if ch == ',' and d == 0:
                            parts_.append(cur)
                            cur = ''
                        else:
                            cur += ch
                    parts_.append(cur)
                    for a, b in zip([x[1] for x in pat if x[0] == 'id' and x[1] not in ('mut', 'ref')], parts_):
                        env[a] = b
        if k == 'id' and t == 'for' and (i + 2 < n) and (T[i + 1][0] == 'id') and (T[i + 2][1] == 'in'):
            e = i + 3
            d = 0
            while e < n and (not (T[e][1] == '{' and d == 0)):
                if T[e][1] in '([':
                    d += 1
                if T[e][1] in ')]':
                    d -= 1
                e += 1
            ty = chain_type(e - 1)
            if ty:
                env[T[i + 1][1]] = inner(ty)
        if t == '|' and i + 2 < n and (T[i + 1][0] == 'id') and (T[i + 2][1] == '|') and (i >= 2) and (T[i - 1][1] == '(') and (T[i - 2][0] == 'id'):
            if i >= 4 and T[i - 3][1] == '.':
                ty = chain_type(i - 4)
                if ty:
                    env.setdefault(T[i + 1][1], inner(ty))
        if k == 'id' and t not in ('fn', 'Some', 'Ok', 'Err', 'if', 'match', 'while', 'return', 'in', 'for', 'loop', 'move', 'unsafe', 'async', 'as', 'let', 'else', 'mut', 'ref'):
            nx = T[i + 1][1] if i + 1 < n else ''
            call = False
            if nx == '(':
                call = True
            elif nx == '::' and i + 2 < n and (T[i + 2][1] == '<'):
                d = 0
                q = i + 2
                while q < n:
                    if T[q][1] == '<':
                        d += 1
                    if T[q][1] == '>':
                        d -= 1
                    if d == 0:
                        break
                    q += 1
                call = q + 1 < n and T[q + 1][1] == '('
            pv = T[i - 1][1] if i else ''
            if pv == '.' and call:
                ty = chain_type(i - 2)
                h = head(clean(ty)) if ty else None
                c = pick(METH.get((h, t), []), f) if h else []
                if not c and ty:
                    h2 = head(clean(inner(ty)))
                    c = pick(METH.get((h2, t), []), f) if h2 else []
                if not c and (not ty) and (t in ('get', 'get_all', 'get_words', 'get_bool')) and (i + 4 < n) and (T[i + 2][0] == 'str') and (T[i + 3][1] == ','):
                    c = METH['Unit', t]
                if c:
                    res.add(c[0]['id'])
                elif not ty or head(clean(ty)) not in KNOWN:
                    cand = [x for x in by[t] if x['impl'] and 'self' in params(x) and (x['cr'] in RE[f['cr']])]
                    if cand:
                        if len({x['impl'] for x in cand}) == 1 and t not in STDM:
                            res.add(cand[0]['id'])
            elif pv != '.':
                if nx == '::' and (not call):
                    pass
                else:
                    seg = [t]
                    q = i - 1
                    while q >= 1 and T[q][1] == '::' and (T[q - 1][0] == 'id'):
                        seg.insert(0, T[q - 1][1])
                        q -= 2
                    isval = not call and nx != '!' and (nx != '{') and (nx != ':') and (len(seg) > 1 or pv in ('(', ',', '&', '='))
                    if call or isval:
                        if len(seg) == 1 and t in BD and (not call and BD[t][0] <= i or (call and BD[t][1] and (BD[t][0] <= i))):
                            pass
                        elif not call and len(seg) == 1 and (t in env):
                            pass
                        else:
                            c = resolve_path(seg, f, call)
                            if c and (not (not call and len(seg) == 1 and (c[0]['name'] in env))):
                                res.add(c[0]['id'])
        i += 1
    return res
for f in fns:
    for c in analyse(f):
        if c != f['id']:
            edges[f['id']].add(c)
        else:
            f['rec'] = True

def add_manual():
    """The calls of manual-calls.txt: `FILE FUNCTION -> FILE FUNCTION`."""
    names = {(f['file'], key(f)): f['id'] for f in fns}
    for line in open(os.path.join(os.path.dirname(__file__), 'manual-calls.txt')):
        if line.startswith('#') or not line.strip():
            continue
        a, b = (tuple(x.split()) for x in line.split(' -> '))
        if a in names and b in names:
            edges[names[a]].add(names[b])
        else:
            sys.exit('manual-calls.txt: not in the sources: ' + line.strip())
add_manual()
callers = defaultdict(set)
for a, b in edges.items():
    for c in b:
        callers[c].add(a)
