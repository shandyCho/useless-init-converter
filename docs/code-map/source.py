"""The functions and types of the workspace's Rust sources, without the tests.

A small lexer and item parser, not a full Rust parser: enough for this
repository's code. Importing it reads the sources; the results are fns, types
(lists of dicts) and uses (file -> the text of its `use` items).
"""
import glob
import os
import re

ROOT = os.path.realpath(os.path.join(os.path.dirname(__file__), '..', '..')) + '/'
TOK = re.compile(r'''
    (?P<doc>///[^\n]*|//![^\n]*)
  | (?P<com>//[^\n]*)
  | (?P<bcom>/\*.*?\*/)
  | (?P<raw>b?r(?P<h>\#*)".*?"(?P=h))
  | (?P<str>[bc]?"(?:\\.|[^"\\])*")
  | (?P<chr>b?'(?:\\(?:x[0-9a-fA-F]{2}|u\{[^}]*\}|.)|[^\\'])')
  | (?P<life>'[A-Za-z_]\w*)
  | (?P<id>(?:r\#)?[A-Za-z_]\w*)
  | (?P<num>\d[\w.]*?(?=\.\.|[^\w.]|$)|\d\w*)
  | (?P<ws>\s+)
  | (?P<p>::|->|=>|\.\.=?|&&|\|\||[-+*/%^&|=<>!]=|.)
''', re.S | re.X)

def lex(s):
    """Rust text -> tokens (kind, text, line); kinds are TOK's group names, strings all 'str'."""
    out = []
    line = 1
    for m in TOK.finditer(s):
        k = m.lastgroup
        if k == 'h':
            k = 'raw'
        t = m.group(0)
        if m.group('raw') is not None:
            k = 'str'
        if k not in ('ws',):
            out.append((k, t, line))
        line += t.count('\n')
    return out
OPEN = {'(': ')', '[': ']', '{': '}'}

def match(T, i):
    """The index of the bracket that closes the one at i."""
    d = 0
    while i < len(T):
        k, t, _ = T[i]
        if k == 'p':
            if t in OPEN:
                d += 1
            elif t in ')]}':
                d -= 1
                if d == 0:
                    return i
        i += 1
    return len(T) - 1
fns = []
types = []
uses = {}

def txt(T):
    """Tokens as one line of text, without comments."""
    s = ''
    prev = ''
    for k, t, _ in T:
        if k in ('doc', 'com', 'bcom'):
            continue
        if prev and re.match('\\w', t[0]) and re.match("[\\w']", prev[-1]):
            s += ' '
        if t in ('->', '=', '+', '=>', '|'):
            s += ' ' + t + ' '
        elif t in (',', ':'):
            s += t + ' '
        else:
            s += t
        prev = t
    return s.strip()

def parse(T, i, end, ctx):
    """Add the items in T[i:end] to fns, types and uses; what is #[cfg(test)] or a test is left out."""
    doc = []
    test = False
    attrs = []
    while i < end:
        k, t, ln = T[i]
        if k == 'doc':
            if not t.startswith('//!'):
                doc.append(t[3:].strip())
            i += 1
            continue
        if k in ('com', 'bcom'):
            doc.append(t[2:].strip().strip('*/'))
            i += 1
            continue
        if t == '#':
            j = i + 1
            if T[j][1] == '!':
                j += 1
            e = match(T, j)
            a = txt(T[j + 1:e])
            attrs.append(a)
            if re.search('cfg\\(.*\\btest\\b', a) and 'not(test)' not in a or a == 'test' or a == 'tokio::test' or a.startswith('tokio::test'):
                test = True
            i = e + 1
            continue
        if k == 'id' and t in ('mod', 'impl', 'trait', 'fn', 'struct', 'enum', 'union', 'use', 'const', 'static', 'type', 'extern', 'macro_rules', 'unsafe', 'async', 'pub', 'default'):
            if t == 'pub':
                i += 1
                if T[i][1] == '(':
                    i = match(T, i) + 1
                continue
            if t in ('unsafe', 'async', 'default'):
                i += 1
                continue
            if t == 'const' and T[i + 1][1] in ('fn', 'unsafe', 'async'):
                i += 1
                continue
            if t == 'extern':
                if T[i + 1][0] == 'str' and T[i + 2][1] == 'fn':
                    i += 2
                    continue
                j = i
                while T[j][1] not in ('{', ';'):
                    j += 1
                i = (match(T, j) if T[j][1] == '{' else j) + 1
                doc = []
                attrs = []
                test = False
                continue
            if t == 'mod':
                name = T[i + 1][1]
                if T[i + 2][1] == '{':
                    e = match(T, i + 2)
                    if not test:
                        parse(T, i + 3, e, {**ctx, 'mod': ctx['mod'] + [name]})
                    i = e + 1
                else:
                    i += 3
            elif t == 'use':
                j = i
                while T[j][1] != ';':
                    j += 1
                if not test:
                    uses.setdefault(ctx['file'], []).append(txt(T[i + 1:j]))
                i = j + 1
            elif t in ('impl', 'trait'):
                j = i + 1
                d = 0
                while not (T[j][1] == '{' and d == 0) and T[j][1] != ';':
                    if T[j][1] in '([':
                        d += 1
                    if T[j][1] in ')]':
                        d -= 1
                    j += 1
                if T[j][1] == ';':
                    i = j + 1
                    doc = []
                    attrs = []
                    test = False
                    continue
                e = match(T, j)
                head = [x for x in T[i + 1:j] if x[0] not in ('doc', 'com')]
                h = txt(head)
                h0 = h
                if t == 'trait':
                    nm = re.match('\\w+', h).group(0)
                    if not test:
                        types.append(dict(file=ctx['file'], mod=ctx['mod'], kind='trait', name=nm, line=ln, doc=doc, fields={}, toks=[], open='{', attrs=attrs, infn=ctx.get('infn')))
                    c = {**ctx, 'impl': nm, 'trait': None, 'istrait': True}
                else:
                    if h.startswith('<'):
                        d = 0
                        for p, ch in enumerate(h):
                            d += ch == '<'
                            d -= ch == '>' and h[p - 1] != '-'
                            if d == 0:
                                break
                        h = h[p + 1:].strip()
                    h = re.split('\\bwhere\\b', h)[0]
                    m = re.match('(.*?)\\bfor\\b(.*)', h)
                    tr = None
                    if m:
                        tr = m.group(1).strip()
                        h = m.group(2)
                    nm = re.sub('<.*', '', h).strip().lstrip('&').strip().split('::')[-1].strip()
                    c = {**ctx, 'impl': nm, 'trait': tr}
                if not test:
                    parse(T, j + 1, e, c)
                i = e + 1
            elif t == 'fn':
                name = T[i + 1][1]
                j = i + 2
                d = 0
                while True:
                    u = T[j][1]
                    if T[j][0] == 'p':
                        if u in '([':
                            d += 1
                        elif u in ')]':
                            d -= 1
                        elif u in '{;' and d == 0:
                            break
                    j += 1
                sig = txt(T[i:j])
                e = match(T, j) if T[j][1] == '{' else j
                if not test:
                    f = dict(file=ctx['file'], mod=ctx['mod'], impl=ctx.get('impl'), trait=ctx.get('trait'), istrait=ctx.get('istrait', False), name=name, sig=sig, line=ln, end=T[e][2], doc=doc, attrs=attrs, infn=ctx.get('infn'), T=[x for x in T[j + 1:e] if x[0] not in ('doc', 'com', 'bcom')], decl=T[j][1] == ';')
                    fns.append(f)
                    q = j + 1
                    while q < e:
                        if T[q][0] == 'id' and T[q][1] in ('fn', 'struct', 'enum', 'impl') and (T[q - 1][1] in ('{', '}', ';', ']', 'unsafe', 'async')) or (T[q][0] == 'id' and T[q][1] == 'fn' and (T[q - 1][0] in ('str', 'doc', 'com')) and (T[q + 1][0] == 'id') and (T[q + 2][1] in '(<')):
                            n0 = len(fns)
                            b = q
                            z = q
                            while T[z][1] not in ('{', ';'):
                                z += 1
                            ze = match(T, z) if T[z][1] == '{' else z
                            dd = []
                            w = q - 1
                            while T[w][0] in ('doc', 'com') or T[w][1] in ('unsafe', 'async'):
                                if T[w][0] in ('doc', 'com'):
                                    dd.insert(0, T[w][1].lstrip('/').strip())
                                w -= 1
                            n1 = len(types)
                            parse(T, q, ze + 1, {**ctx, 'impl': None if T[q][1] != 'impl' else None, 'trait': None, 'istrait': False, 'infn': name})
                            if T[q][1] == 'fn' and len(fns) > n0 and (not fns[n0]['doc']):
                                fns[n0]['doc'] = dd
                            if T[q][1] in ('struct', 'enum') and len(types) > n1 and (not types[n1]['doc']):
                                types[n1]['doc'] = dd
                            q = ze + 1
                        else:
                            q += 1
                i = e + 1
            elif t in ('struct', 'enum', 'union') and T[i + 1][0] == 'id':
                j = i + 2
                while T[j][1] not in ('{', ';', '('):
                    j += 1
                if T[j][1] == '(':
                    e = match(T, j)
                    z = e
                    while T[z][1] != ';':
                        z += 1
                else:
                    e = z = match(T, j) if T[j][1] == '{' else j
                fields = {}
                if t == 'struct' and T[j][1] == '{':
                    q = j + 1
                    while q < e:
                        if T[q][1] == '#':
                            q = match(T, q + 1) + 1
                            continue
                        if T[q][1] == 'pub':
                            q += 1
                            if T[q][1] == '(':
                                q = match(T, q) + 1
                            continue
                        if T[q][0] == 'id' and T[q + 1][1] == ':':
                            fn = T[q][1]
                            w = q + 2
                            d = 0
                            while w < e and (not (T[w][1] == ',' and d == 0)):
                                if T[w][1] in ('(', '[', '<', '{'):
                                    d += 1
                                if T[w][1] in (')', ']', '>', '}'):
                                    d -= 1
                                w += 1
                            fields[fn] = txt(T[q + 2:w])
                            q = w + 1
                        else:
                            q += 1
                if not test:
                    types.append(dict(file=ctx['file'], mod=ctx['mod'], kind=t, name=T[i + 1][1], line=ln, doc=doc, toks=[x for x in T[j + 1:e] if x[0] not in ('doc', 'com', 'bcom')], open=T[j][1], fields=fields, attrs=attrs, infn=ctx.get('infn')))
                i = z + 1
            elif t == 'macro_rules':
                j = i
                while T[j][1] not in ('{', '('):
                    j += 1
                i = match(T, j) + 1
            else:
                j = i
                while T[j][1] != ';':
                    if T[j][1] in OPEN:
                        j = match(T, j)
                    j += 1
                i = j + 1
            doc = []
            attrs = []
            test = False
            continue
        doc = []
        attrs = []
        test = False
        if t in OPEN:
            i = match(T, i) + 1
        else:
            i += 1
files = sorted(glob.glob(ROOT + 'crates/*/src/**/*.rs', recursive=True) + glob.glob(ROOT + 'standalone/*/src/**/*.rs', recursive=True) + glob.glob(ROOT + 'crates/*/build.rs') + glob.glob(ROOT + 'standalone/*/build.rs'))
testfiles = set()
for p in files:
    s = open(p).read()
    for m in re.finditer('#\\[cfg\\(test\\)\\]\\s*(?:#\\[path *= *"([^"]+)"\\]\\s*)?(?:pub(?:\\([^)]*\\))? )?mod (\\w+);', s):
        b = os.path.dirname(p) if os.path.basename(p) in ('main.rs', 'lib.rs', 'mod.rs') else p[:-3]
        for c in [os.path.join(os.path.dirname(p), m.group(1))] if m.group(1) else [b + '/' + m.group(2) + '.rs', b + '/' + m.group(2) + '/mod.rs']:
            testfiles.add(c)
for p in files:
    if p in testfiles or any((p.startswith(t[:-3] + '/') for t in testfiles)):
        continue
    T = lex(open(p).read())
    f = p[len(ROOT):]
    parse(T, 0, len(T), dict(file=f, mod=[]))
