#!/usr/bin/env python3
"""Derive the report from the cited history directory; no network or builds."""
import collections
import csv
import json
import pathlib
import random
import re
import sys

from inventory import ROOT, inventory

# Estimated judgments after reading sampled issue titles and bodies. These are
# editorial inputs, not keyword classifications. L=lost data, P=permission or
# secret exposed, H=crash or hang, W=wrong but noticed at once, C=cosmetic.
# I=inside a crate, A=across crates, B=the binary, N=none.
JUDGMENTS = """
6604 W I Typed digit answers an import instead of entering the prompt
4963 W N Benchmark counts a due refresh as idle; workload/measurement check
487 L I Replacement loses a requested byte order mark
4234 W A Reviewer input must retain consent across several calls; model eval
6340 W N External catalog drift stops generation; validate catalog input
4700 H B Terminal exits under tmux; exercise actual terminal lifecycle
6436 P A Rewind drops opening events and falsely says commands are reviewed
6303 P A Restored mode and displayed mode disagree after hub stop
6232 W A Review assembled brief plus background-and-wait call; model eval
4152 W N Resource preflight stops viable CI; script fixture rather than Rust test
5953 H I Pairing listener has no bounded admission quota
3759 W I Long key bindings cannot be read; render narrow rows and move focus
4977 P A Resumed delegate output bypasses redaction hook
884 W I Client accepts unsupported hub schema
1403 W A Provider declarations and reviewer selection deny headless work
719 W I Installer operation must execute at final path and roll back on failure
4686 W B Installation and build provenance require actual packaged invocation
4576 W I First-run gate mistakes one logged-out provider for no credentials
5560 W N External catalog introduces an unclassified row; generator input check
4748 P A Reviewer permits escalation beyond consent; assembled-input model eval
2614 W I Config load silently ignores repository credential instead of notice
2184 W B Top-level argument parser refuses documented flags
5950 P I Restore filesystem operation must resist a path swap at its seam
1416 W I Removal API reports success for an absent installed extension
899 W N Documentation drift needs review against code not executable tests
3076 W I Import answer state and notice routing can be driven in app memory
3017 H I Request encoder must replay malformed arguments as protocol-valid input
6603 W I Reviewer selection reason should appear in both message variants
887 H B Empty platform trust store requires environment-isolated connection
5541 W I Catalog apply must retain filled placeholder models
6154 H B Installed user service lifecycle must survive logout as documented
2286 H I Reader-spawn failure must report and clear pending state
4611 H I Encoder/decoder round trip must retain tool-call thought signature
5507 H I Image/PDF runner must bound drain joins after cancellation
6114 W A Switch validation must agree with reviewer fallback selection
867 W I Request encoding must keep smaller configured output cap
3963 W I Stress planner must resolve the actual Rust module path
4971 L I Installed process handlers must commit hook state not a test-only seam
4589 W I Clearing search must restore tabs and focus
1398 W A Scripted model selection must not record a credential label
861 W I Shell environment filter must remove inherited function entries
4816 H N Release-only compile failure needs a release build not a runtime test
1077 W I HTTP error mapping needs body evidence before blaming a model
1230 W A Usage event creation and folding must count cancelled calls once
5844 W N Resident-memory regression needs paging benchmark not functional test
4190 W A Catalog presence filtering must reach all model-list consumers
6304 W A Fork startup must inherit parent review mode
857 L I Fuzzy edit must not treat trailing tabs as spaces and alter wrong text
4696 W I Host-call origin refusal must return the right public error code
6046 W N Stamped version overtakes release fixtures; fixture maintenance check
6617 W I Notice layout must retain reason and exclude decoration from copy
5350 W A Reviewer ignores correctly assembled consent; live model eval
4104 W N Historical measurement prose needs a dated source not a runtime test
5387 W N Working configuration keys need accurate reference documentation
896 W I Step must not execute automatic and tool handoff twice
6324 W I Late catalog result must not open a first-run overlay off home
4177 H A Command execution and terminal status/output must be connected
6112 W A Picker role display and routing presence must agree with configuration
3961 H A Queued catalog read must complete and reach the picker
2963 W A Hub resume failure must not leave an unusable terminal rail card
"""
HARM = dict(L='lost data', P='permission or secret exposed', H='crash or hang',
            W='wrong but noticed at once', C='cosmetic')
LAYER = dict(I='inside a crate', A='across crates', B='the binary', N='none')


def rows(source, name):
    with (source / name).open(newline='') as f:
        return list(csv.DictReader(f))


def write(out, name, fields, records):
    with (out / name).open('w', newline='') as f:
        writer = csv.DictWriter(f, fieldnames=fields, lineterminator='\n')
        writer.writeheader()
        writer.writerows(records)


def artifact_failures(source):
    for name in ('new-breaks.csv', 'flaky-tests-macos-26.csv',
                 'flaky-tests-ubuntu-24.04-arm.csv'):
        for row in rows(source, name):
            # base-executed means it ran, not that it failed.
            if name == 'new-breaks.csv' and row['file'] != 'head-failures.txt':
                continue
            if row['file'].startswith('collection-complete'):
                continue
            identity = row['line'].split('\t')[0].split()
            if len(identity) == 2:
                yield dict(row, binary=identity[0], test=identity[1], source=name)


def derive(source, out):
    failures = rows(source, 'junit-failures.csv')
    all_failures = [dict(r, source='junit') for r in failures] + list(artifact_failures(source))
    by_test = collections.defaultdict(list)
    for row in all_failures:
        by_test[row['binary'], row['test']].append(row)
    issues = [r for r in rows(source, 'issues.csv')
              if re.search(r'flak(?:y|e|ing)', r['title'], re.I)
              or 'flaky-test' in r['labels']]
    current = collections.Counter()
    names = collections.defaultdict(set)
    source_lines = {}
    for package, path, line in inventory(ROOT):
        current[package] += 1
        if path not in source_lines:
            source_lines[path] = (ROOT / path).read_text().splitlines()
        following = '\n'.join(source_lines[path][line:line + 12])
        match = re.search(r'\bfn\s+(\w+)\s*\(', following)
        if match:
            names[package].add(match[1])
    matched = collections.Counter()
    no_flake = collections.Counter()
    derived = []
    for (binary, test), records in sorted(by_test.items()):
        package = binary.split('::')[0]
        leaf = test.split('::')[-1]
        present = leaf in names[package]
        flake_ids = [r['number'] for r in issues if leaf in r['title']]
        matched[package] += present
        no_flake[package] += present and not flake_ids
        derived.append(dict(binary=binary, test=test, records=len(records),
                            first=min(x['created'] for x in records),
                            last=max(x['created'] for x in records),
                            sources=';'.join(sorted({x['source'] for x in records})),
                            current_name_match=present, flake_issues=';'.join(flake_ids)))
    write(out, 'failed-tests.csv', list(derived[0]), derived)
    write(out, 'current-packages.csv', ['package', 'literal_test_attributes',
          'failed_identities_name_matched', 'matched_without_flake_title'], [
              dict(package=p, literal_test_attributes=current[p],
                   failed_identities_name_matched=matched[p],
                   matched_without_flake_title=no_flake[p]) for p in sorted(current)])
    selected = random.Random(2455).sample(failures, 60)
    sample = []
    for row in selected:
        # cd4978589 (#6449) explicitly explains the old second-stage request
        # assertions in these suites; no evidence attributes the other failures.
        old_request = (row['binary'] in ('loop::reviewer', 'loop::review_jig')
                       or row['test'].startswith('review_sweep::'))
        verdict = 'out-of-date test' if old_request else 'unknown'
        evidence = ('cd4978589 merge explanation: old second-stage request assertions'
                    if old_request else 'JUnit has no message; no causal evidence for this record')
        sample.append(dict(row, verdict=verdict, evidence=evidence))
    write(out, 'failure-sample.csv', list(sample[0]), sample)
    times = rows(source, 'test-seconds.csv')
    by_package = collections.defaultdict(list)
    for row in times:
        by_package[row['binary'].split('::')[0]].append(row)
    write(out, 'package-seconds.csv', ['package', 'tests', 'mean_seconds_per_test', 'sum_mean_seconds'], [
        dict(package=p, tests=len(rs), mean_seconds_per_test=f"{sum(float(x['mean_seconds']) for x in rs)/len(rs):.3f}",
             sum_mean_seconds=f"{sum(float(x['mean_seconds']) for x in rs):.3f}")
        for p, rs in sorted(by_package.items())])
    write(out, 'slowest-100.csv', ['binary', 'test', 'runs', 'mean_seconds', 'max_seconds'],
          sorted(times, key=lambda x: -float(x['mean_seconds']))[:100])
    bugs = [json.loads(line) for line in (source / 'bug-issues.jsonl').read_text().splitlines()]
    random.Random(2455).shuffle(bugs)
    eligible = []
    for bug in bugs:
        text = (bug['title'] + ' ' + (bug['body'] or '')).lower()
        if any(word in bug['title'].lower() for word in ('flake', 'flaky', 'flaking')) or 'flaky test' in text:
            continue
        eligible.append(bug)
    judgments = {int(n): (HARM[h], LAYER[t], why) for n, h, t, why in
                 (line.split(' ', 3) for line in JUDGMENTS.strip().splitlines())}
    sample = [dict(number=b['number'], title=b['title'], harm=judgments[b['number']][0],
                   cheapest_test=judgments[b['number']][1], reason=judgments[b['number']][2])
              for b in eligible[:60]]
    write(out, 'bug-sample.csv', list(sample[0]), sample)


if __name__ == '__main__':
    derive(pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2]) if len(sys.argv) > 2
           else pathlib.Path(__file__).parent)
