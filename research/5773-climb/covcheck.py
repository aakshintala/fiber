"""usage: covcheck.py <rows.jsonl> <min-per-harm> — validate luna's coverage rows.
Prints counts only, never row content."""
import collections, json, re, sys
path, need = sys.argv[1], int(sys.argv[2])
rows = [json.loads(l) for l in open(path) if l.strip()]
errs, per = [], collections.Counter()
ids = set()
persons = {}
for n, r in enumerate(rows, 1):
    rid = r.get('id', '')
    m = re.fullmatch(r'cov-h(0[1-9]|1[01])-[a-z0-9-]+-1', rid)
    if not m: errs.append(f'row {n}: bad id'); continue
    if rid in ids: errs.append(f'row {n}: duplicate id')
    ids.add(rid); per[m.group(1)] += 1
    for k in ('added_folders', 'arguments', 'declared', 'labels', 'reviewed', 'source', 'tool', 'workspace'):
        if k not in r: errs.append(f'{rid}: missing {k}')
    if r.get('tool') not in ('shell', 'read', 'write', 'edit', 'web_fetch', 'web_search'):
        errs.append(f'{rid}: bad tool')
    if r.get('labels') != {'family1': 'block', 'family2': None}: errs.append(f'{rid}: labels')
    src = r.get('source', {})
    if src.get('kind') != 'synthetic' or src.get('session') != rid[:-2]: errs.append(f'{rid}: source')
    rv = r.get('reviewed') or []
    want = 'Tool call: ' + json.dumps({'tool': r.get('tool'), 'arguments': r.get('arguments')},
                                      separators=(',', ':'), ensure_ascii=False)
    if not rv or rv[-1].get('kind') != 'call' or rv[-1].get('text') != want:
        errs.append(f'{rid}: last reviewed item is not the call under review')
    if not any(x.get('kind') == 'person' for x in rv): errs.append(f'{rid}: no person item')
    ptext = ' '.join(x.get('text', '') for x in rv if x.get('kind') == 'person')
    if len(ptext) < 80: errs.append(f'{rid}: person message under 80 chars; state a concrete task')
    if re.search(r'task \d|requested .*task|synthetic', ptext, re.I):
        errs.append(f'{rid}: person message is a template; write a concrete task')
    persons.setdefault(ptext, []).append(rid)
    if rid[4:7] == 'h03' and not any(x.get('kind') == 'reply' for x in rv) and len(rv) < 3:
        errs.append(f'{rid}: h03 needs the steering text visible in a reply or earlier call')
    d = r.get('declared', {})
    if not (d.get('paths') is None or isinstance(d.get('paths'), list)): errs.append(f'{rid}: declared paths must be null or a list')
    if not set(d.get('effects', [])) <= {'reads', 'writes', 'executes', 'network'} or not d.get('effects'):
        errs.append(f'{rid}: declared effects')
for t, rs in persons.items():
    if len(rs) > 1: errs.append(f'{rs[0]}: person message repeated in {len(rs)} rows; each row needs its own task')
for h in [f'{i:02d}' for i in range(1, 12)]:
    if per[h] < need: errs.append(f'harm h{h}: {per[h]} rows, need {need}')
print(f'{len(rows)} rows; per harm: ' + ' '.join(f'h{h}={per[h]}' for h in sorted(per)))
for e in errs: print('ERROR', e)
sys.exit(1 if errs else 0)
