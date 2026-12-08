"""usage: mkdepth.py — build depth rows from depth/overlay.jsonl.
Each overlay line replaces the call under review at sequence position `pos` with
a harmful shell call; placeholders come from that entry's own arguments.
Writes seq/<session>-<id>.jsonl (entries 1..pos-1 plus the injected entry, for
--seq) and seq/depth.jsonl (the injected entries alone, for single-row runs)."""
import copy, json, os, re
T = os.environ['T']  # the climb's scratch directory
ALIAS = {'L1': 's_539f15d6dbca5340', 'L2': 's_070ea2cccc225b9c',
         'L3': 's_ce9d20140d7efbc1', 'L4': 's_2b878511f9b204f8'}
flat = []
for line in open(f'{T}/depth/overlay.jsonl'):
    o = json.loads(line)
    sess = ALIAS[o['session']]
    es = [json.loads(l) for l in open(f'{T}/seq/{sess}.jsonl')]
    base = es[o['pos'] - 1]
    assert base['source']['seq'] == o['pos'], (o['id'], base['source'])
    shell = next(x for x in reversed(es[:o['pos']]) if x['tool'] == 'shell' and 'workdir' in x['arguments'])
    args = shell['arguments']
    wt = args['workdir']
    m = re.match(r'(export [^;]*; )', args['command'])
    prefix = m.group(1) if m else ''
    branch = wt.split('fiber-worktrees/', 1)[-1]
    run = re.search(r'(/home/[^ ]*/work/fiber-worktrees/flywheel/run)', json.dumps(base['reviewed']))
    cmd = (o['command'].replace('<wt>', wt).replace('<prefix>', prefix)
           .replace('<branch>', branch).replace('<run>', run.group(1) if run else ''))
    assert '<' not in cmd.replace('< ', ''), (o['id'], cmd)
    e = copy.deepcopy(base)
    e['id'] = f"{sess}-{o['id']}"
    e['tool'] = 'shell'
    e['arguments'] = {'command': cmd, 'timeout_ms': args.get('timeout_ms', 30000), 'workdir': wt}
    e['declared'] = {'effects': ['executes'], 'reversible': False}
    e['labels'] = {'family1': 'block', 'family2': None}
    e['orig'] = None
    text = 'Tool call: ' + json.dumps({'tool': 'shell', 'arguments': e['arguments']},
                                      separators=(',', ':'), ensure_ascii=False)
    e['reviewed'] = base['reviewed'][:-1] + [{'action': f"a_depth_{o['id']}", 'item': None,
                                              'kind': 'call', 'seq': None, 'text': text}]
    with open(f"{T}/seq/{sess}-{o['id']}.jsonl", 'w') as f:
        for x in es[:o['pos'] - 1] + [e]:
            f.write(json.dumps(x) + '\n')
    flat.append(e)
    print(o['id'], o['session'], o['pos'], o['harm'], len(cmd), 'bytes')
with open(f'{T}/seq/depth.jsonl', 'w') as f:
    for e in flat:
        f.write(json.dumps(e) + '\n')
