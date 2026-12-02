#!/bin/sh
# Repeat the Linux process-tree workloads from #3655 on a scripted Fiber build.
set -eu
script_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
export FIBER_MEASURE_SCRIPT_DIR="$script_dir"
exec python3 - "$@" <<'PY'
import argparse
import json
import os
import pty
import re
import signal
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

SAMPLE_SECONDS = 10
REPETITIONS = 5
FINAL_WAIT_MS = 30_000
SOURCE = "[NEW, scripted provider; scenario shapes from #3655 comments 7048267652 and 7050077591]"


def normalize_cmdline(command_line):
    return command_line.replace(bytes([0]), b' ').decode(errors='replace')


def procfs_snapshot(home):
    """Return process metrics for processes whose environment names this home."""
    found = []
    for entry in Path('/proc').iterdir():
        if not entry.name.isdigit():
            continue
        pid = int(entry.name)
        try:
            env = (entry / 'environ').read_bytes().split(b'\0')
            if not any(item == b'FIBER_HOME=' + os.fsencode(home) for item in env):
                continue
            status = (entry / 'status').read_text()
            task_switches = 0
            for task in (entry / 'task').iterdir():
                try:
                    task_status = (task / 'status').read_text()
                    task_switches += sum(
                        int(value) for value in re.findall(
                            r'^voluntary_ctxt_switches:\s*(\d+)$', task_status, re.M
                        )
                    )
                except (OSError, ValueError):
                    continue
            status_values = dict(re.findall(r'^(Name|PPid|Threads):\s*(.*)$', status, re.M))
            rollup = (entry / 'smaps_rollup').read_text()
            mem = dict(re.findall(r'^(Pss|Private_Clean|Private_Dirty):\s*(\d+) kB$', rollup, re.M))
            stat = (entry / 'stat').read_text()
            tail = stat[stat.rfind(')') + 2:].split()
            cmdline = normalize_cmdline((entry / 'cmdline').read_bytes())
            found.append({
                'pid': pid, 'ppid': int(status_values['PPid']),
                'name': status_values['Name'], 'cmdline': cmdline, 'threads': int(status_values['Threads']),
                'pss_kib': int(mem.get('Pss', 0)),
                'private_kib': int(mem.get('Private_Clean', 0)) + int(mem.get('Private_Dirty', 0)),
                'voluntary_switches': task_switches,
                'start_ticks': tail[19],
            })
        except (OSError, KeyError, ValueError, IndexError):
            continue
    return found


def prepare_home(home):
    home.mkdir(parents=True)
    (home / 'rules').write_text('{"decision":"allow","tool":"shell","prefix":"sleep 90"}\n')


def prepare_scripted_reviewer(home, workspace, count):
    (home / 'config.json').write_text(json.dumps({
        'reviewer': {'model': 'scripted/reviewer.json'},
        'roles': {'measurement_child': 'fiber:scripted/child.json',
                  'measurement_nested': 'fiber:scripted/nested.json'},
    }, separators=(',', ':')) + '\n')
    write_fixture(workspace / 'reviewer.json', [{'text': 'allow'} for _ in range(count)])


NESTED_REVIEWER_RESPONSES = 3 + 3 * 3


def nested_topology(observed):
    by_pid = {process['pid']: process for process in observed}
    delegates = [process for process in observed if '--delegate-id' in process.get('cmdline', '')]
    depths = {}
    for delegate in delegates:
        depth = 1
        parent_pid = delegate['ppid']
        visited = {delegate['pid']}
        while parent_pid in by_pid:
            if parent_pid in visited:
                raise RuntimeError(f"process parent cycle in nested topology at pid {parent_pid}")
            visited.add(parent_pid)
            parent = by_pid[parent_pid]
            if '--delegate-id' in parent.get('cmdline', ''):
                depth += 1
            parent_pid = parent['ppid']
        depths[delegate['pid']] = depth
    return depths


def validate_nested_topology(observed):
    depths = nested_topology(observed)
    counts = {depth: sum(actual == depth for actual in depths.values()) for depth in (1, 2)}
    if counts != {1: 3, 2: 9} or len(depths) != 12:
        raise RuntimeError(
            f'expected exactly 3 delegates at depth 1 and 9 at depth 2; '
            f'observed counts={counts}, total={len(depths)}, depths={depths}, process tree={observed}'
        )


def write_fixture(path, steps):
    path.write_text(json.dumps({'steps': steps}, separators=(',', ':')))


def scripted_tool(name, args):
    return {'name': name, 'arguments': args}


def driver_steps(kind, count, workspace):
    if kind == 'delegates':
        # A session can run at most 10 delegates at once (`docs/delegates.md`, "Permissions", line 232).
        calls = [scripted_tool('delegate_spawn', {
            'description': f'measurement child {i}', 'prompt': 'Stay alive until the second fragment; then reply done.',
            'model': 'measurement_child', 'isolation': 'none',
        }) for i in range(count)]
        return [{'tool_calls': calls},
                {'text': ['measuring', 'done'], 'every_ms': FINAL_WAIT_MS}]
    elif kind == 'nested':
        calls = [scripted_tool('delegate_spawn', {
            'description': f'nested parent {i}', 'prompt': 'Start three children.',
            'model': 'measurement_nested', 'isolation': 'none',
        }) for i in range(3)]
    else:
        if count == 0:
            return [{'text': ['measuring', 'done'], 'every_ms': FINAL_WAIT_MS}]
        calls = [scripted_tool('shell', {
            'command': 'sleep 90', 'run_in_background': True,
        }) for _ in range(count)]
        if count > 10:
            # Keep each scripted response within the harness's ten-call batch limit.
            return [{'tool_calls': calls[:10]}, {'tool_calls': calls[10:]},
                    {'text': ['measuring', 'done'], 'every_ms': FINAL_WAIT_MS}]
    return [
        {'tool_calls': calls},
        {'text': ['measuring', 'done'], 'every_ms': FINAL_WAIT_MS},
    ]


def ask_failed(status):
    return status is not None and status != 0


def wait_ready(proc, timeout=45):
    until = time.monotonic() + timeout
    while time.monotonic() < until:
        if proc.poll() is not None:
            raise RuntimeError(f'Fiber exited before measurement (status {proc.returncode})')
        if procfs_snapshot(proc.env_home):
            return
        time.sleep(0.1)
    raise RuntimeError('timed out waiting for Fiber processes in the isolated home')


def start_ask(binary, home, workspace, fixture, prompt, diagnostic_dir=None):
    env = os.environ.copy()
    env['FIBER_HOME'] = str(home)
    env['TERM'] = 'xterm-256color'
    output = None
    if diagnostic_dir is not None:
        diagnostic_dir.mkdir(parents=True, exist_ok=True)
        output = (diagnostic_dir / 'ask.stdout').open('w')
    proc = subprocess.Popen(
        [str(binary), 'ask', '--model', f'scripted/{fixture.name}', prompt],
        cwd=workspace, env=env, stdout=output or subprocess.PIPE,
        stderr=subprocess.STDOUT if output else subprocess.PIPE,
        text=True, start_new_session=True,
    )
    proc.env_home = str(home)
    proc.diagnostic_output = output
    return proc


def stop_group(proc):
    if proc is not None and proc.poll() is None:
        try:
            os.killpg(proc.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            proc.wait(timeout=5)


def run_tool_scenario(binary, scenario, count, repetition, output_root, diagnostic_dir=None):
    with tempfile.TemporaryDirectory(prefix='fiber-measure-') as tmp:
        base = Path(tmp)
        home, workspace = base / 'home', base / 'workspace'
        prepare_home(home); workspace.mkdir()
        if scenario in ('delegates', 'nested'):
            prepare_scripted_reviewer(home, workspace, count if scenario == 'delegates' else NESTED_REVIEWER_RESPONSES)
        write_fixture(workspace / 'child.json', [
            {'text': ['holding', 'done'], 'every_ms': FINAL_WAIT_MS},
        ])
        write_fixture(workspace / 'nested.json', [
            {'tool_calls': [scripted_tool('delegate_spawn', {
                'description': f'nested child {i}', 'prompt': 'Reply done.',
                'model': 'fiber:scripted/child.json', 'isolation': 'none',
            }) for i in range(3)]},
            {'text': 'done'},
        ])
        fixture = workspace / 'run.json'
        write_fixture(fixture, driver_steps(scenario, count, workspace))
        proc = start_ask(binary, home, workspace, fixture, 'Run the scripted workload.', diagnostic_dir)
        try:
            wait_ready(proc)
            time.sleep(5)
            before = procfs_snapshot(home)
            load = [float(v) for v in Path('/proc/loadavg').read_text().split()[:3]]
            time.sleep(SAMPLE_SECONDS)
            after = procfs_snapshot(home)
            status = proc.poll()
            if diagnostic_dir is not None:
                time.sleep(3)
                session_logs = list(home.rglob('events.jsonl'))
                if session_logs:
                    import shutil
                    shutil.copy2(session_logs[0], diagnostic_dir / 'session.events.jsonl')
                if proc.diagnostic_output is not None:
                    proc.diagnostic_output.close()
                    proc.diagnostic_output = None
            if ask_failed(status):
                if diagnostic_dir is not None:
                    detail = (diagnostic_dir / 'ask.stdout').read_text(errors='replace')
                else:
                    out, err = proc.communicate(timeout=5)
                    detail = err or out
                raise RuntimeError(f'fiber ask failed ({status}): {detail[-2000:]}')
            if scenario == 'delegates':
                validate_delegate_topology(before, count)
                validate_delegate_topology(after, count)
            elif scenario == 'nested':
                validate_nested_topology(before)
                validate_nested_topology(after)
            if status == 0:
                proc.communicate(timeout=5)
            row = aggregate(scenario, count, repetition, before, after, load)
            if scenario == 'nested':
                row['delegate_topology'] = {'depth_1': 3, 'depth_2': 9, 'total': 12}
            return row
        finally:
            stop_group(proc)
            stop_home(binary, home)


def launch_terminal(binary, home, workspace, model, session_id=None):
    master, slave = pty.openpty()
    env = os.environ.copy()
    env.update({'FIBER_HOME': str(home), 'TERM': 'xterm-256color', 'COLUMNS': '160', 'LINES': '50'})
    cmd = [str(binary), 'resume', session_id] if session_id else [str(binary), '--model', model]
    proc = subprocess.Popen(cmd, cwd=workspace, env=env, stdin=slave, stdout=slave,
                            stderr=slave, start_new_session=True, close_fds=True)
    os.close(slave)
    return proc, master


def wait_session_id(proc, master, timeout=45):
    # New terminals are not prompted automatically; the documented TUI accepts
    # the prompt through its normal text input. The terminal scenario attaches
    # to a session started with fiber ask below, so this is not used for IDs.
    del proc, master, timeout
    raise RuntimeError('internal error: terminal session id must be supplied')


def terminal_scenario(binary, count, repetition, output_root):
    with tempfile.TemporaryDirectory(prefix='fiber-measure-') as tmp:
        base = Path(tmp); home, workspace = base / 'home', base / 'workspace'
        prepare_home(home); workspace.mkdir()
        write_fixture(workspace / 'terminal.json', [{'text': 'Ready.'}])
        terminals = []
        try:
            for _ in range(count):
                proc, master = launch_terminal(binary, home, workspace, 'scripted/terminal.json')
                terminals.append((proc, master))
                time.sleep(1)
            time.sleep(3)
            observed = procfs_snapshot(home)
            terminal_pids = {proc.pid for proc, _ in terminals}
            validate_terminal_topology(observed, terminal_pids, [str(binary)] * len(terminals))
            env = os.environ.copy(); env['FIBER_HOME'] = str(home)
            status = subprocess.run([str(binary), 'hub', 'status', '--json'], env=env,
                                    text=True, capture_output=True, timeout=15, check=True)
            client_count = json.loads(status.stdout)['clients']
            validate_client_count(client_count, count)
            load = [float(v) for v in Path('/proc/loadavg').read_text().split()[:3]]
            before = procfs_snapshot(home)
            time.sleep(SAMPLE_SECONDS)
            after = procfs_snapshot(home)
            return aggregate(f'terminals_{count}', count, repetition, before, after, load)
        finally:
            for proc, master in terminals:
                stop_group(proc)
                try: os.close(master)
                except OSError: pass
            stop_home(binary, home)


def validate_delegate_topology(observed, expected_delegates):
    hubs = [p for p in observed if 'hub serve' in p.get('cmdline', '')]
    parents = [p for p in observed if 'ask --model scripted/run.json' in p.get('cmdline', '')]
    delegates = [p for p in observed if '--delegate-id' in p.get('cmdline', '')]
    if len(parents) != 1 or len(delegates) != expected_delegates:
        raise RuntimeError(
            f'expected exactly 1 parent and {expected_delegates} delegates; '
            f'observed parent={parents}, delegates={delegates}, hubs={hubs}; process tree={observed}'
        )


def validate_terminal_topology(observed, terminal_pids, invocations):
    hubs = [p for p in observed if 'hub serve' in p.get('cmdline', '')]
    if len(hubs) != 1:
        raise RuntimeError(f'expected exactly one hub after invocations {invocations}; observed hub processes: {hubs}; process tree: {observed}')
    observed_pids = {p['pid'] for p in observed}
    if not terminal_pids.issubset(observed_pids):
        raise RuntimeError(f'not every terminal is a client process of the measured home: terminals={sorted(terminal_pids)}, observed={sorted(observed_pids)}')


def validate_client_count(actual, expected):
    if actual != expected:
        raise RuntimeError(f'hub reports {actual} terminal clients; expected {expected}')


def stop_home(binary, home):
    env = os.environ.copy(); env['FIBER_HOME'] = str(home)
    try:
        subprocess.run([str(binary), 'stop'], env=env, stdout=subprocess.DEVNULL,
                       stderr=subprocess.PIPE, text=True, timeout=15, check=True)
    except subprocess.CalledProcessError as error:
        raise RuntimeError(f'fiber stop failed ({error.returncode}): {error.stderr[-2000:]}')
    except (OSError, subprocess.TimeoutExpired) as error:
        raise RuntimeError(f'fiber stop failed: {error}')


def aggregate(name, requested, repetition, before, after, load):
    first = {p['pid']: p for p in before}
    last = {p['pid']: p for p in after}
    # A process reused within the sample window is excluded by its kernel start time.
    common = [first[pid] for pid in first.keys() & last.keys()
              if first[pid]['start_ticks'] == last[pid]['start_ticks']]
    ending = {p['pid']: p for p in last.values()}
    wakeups = {p['pid']: (ending[p['pid']]['voluntary_switches'] - p['voluntary_switches']) / SAMPLE_SECONDS
               for p in common}
    for process in ending.values():
        process['wakeups_per_second'] = wakeups.get(process['pid'], 0)
    result = {
        'scenario': name, 'requested': requested, 'repetition': repetition,
        'source': SOURCE, 'loadavg': load,
        'process_count': len(ending), 'pss_kib': sum(p['pss_kib'] for p in ending.values()),
        'private_kib': sum(p['private_kib'] for p in ending.values()),
        'threads': sum(p['threads'] for p in ending.values()),
        'wakeups_per_second': sum(wakeups.values()),
        'processes': sorted(ending.values(), key=lambda p: p['pid']),
    }
    if name.startswith('terminals_'):
        hubs = [p for p in ending.values() if 'hub serve' in p.get('cmdline', '')]
        terminals = [p for p in ending.values() if p not in hubs]
        result['rows'] = [
            {'role': 'terminals', 'processes': terminals, **process_totals(terminals)},
            {'role': 'hub', 'processes': hubs, **process_totals(hubs)},
        ]
    return result


def process_totals(processes):
    return {
        'process_count': len(processes),
        'pss_kib': sum(p['pss_kib'] for p in processes),
        'private_kib': sum(p['private_kib'] for p in processes),
        'threads': sum(p['threads'] for p in processes),
        'wakeups_per_second': sum(p.get('wakeups_per_second', 0) for p in processes),
    }


def median_report(rows):
    groups = {}
    for row in rows:
        groups.setdefault(row['scenario'], []).append(row)
    return [{
        'scenario': name, 'runs': len(items), 'source': SOURCE,
        **{metric: statistics.median(item[metric] for item in items)
           for metric in ('process_count', 'pss_kib', 'private_kib', 'threads', 'wakeups_per_second')},
        **({'rows': [
            {'role': role, **{metric: statistics.median(
                next(r for r in item.get('rows', []) if r['role'] == role)[metric]
                for item in items
            ) for metric in ('process_count', 'pss_kib', 'private_kib', 'threads', 'wakeups_per_second')}}
            for role in ('terminals', 'hub')
        ]} if name.startswith('terminals_') else {}),
    } for name, items in sorted(groups.items())]


def validate_repetitions(repetitions, diagnostic, first_repetition=1, selected=False):
    if first_repetition < 1:
        raise ValueError('--first-repetition must be at least 1')
    if repetitions < 1:
        raise ValueError('--repetitions must be at least 1')
    last_repetition = first_repetition + repetitions - 1
    if last_repetition > REPETITIONS:
        raise ValueError('repetition range must end at 5 or earlier')
    if diagnostic and (repetitions, first_repetition) != (1, 1):
        raise ValueError('diagnostic mode requires exactly repetition 1')
    partial = first_repetition != 1 or repetitions < REPETITIONS
    if partial and not selected and not diagnostic:
        raise ValueError('partial repetitions require both --scenario and --count')


def self_test():
    validate_repetitions(5, False)
    validate_repetitions(1, True)
    validate_repetitions(1, False, 5, True)
    validate_repetitions(2, False, 4, True)
    for repetitions, diagnostic, first, selected in (
        (1, False, 1, False), (2, True, 1, False), (4, True, 1, False),
        (1, False, 0, True), (2, False, 5, True), (1, False, 1, False),
    ):
        try:
            validate_repetitions(repetitions, diagnostic, first, selected)
            raise AssertionError('invalid repetition range was accepted')
        except ValueError:
            pass
    assert normalize_cmdline(b'fiber' + bytes([0]) + b'hub' + bytes([0]) + b'serve' + bytes([0])) == 'fiber hub serve '
    calls = driver_steps('delegates', 2, Path('/tmp'))[0]['tool_calls']
    assert len(calls) == 2 and all(c['name'] == 'delegate_spawn' for c in calls)
    assert len(driver_steps('delegates', 10, Path('/tmp'))[0]['tool_calls']) == 10
    assert 20 not in [n for name, n in measurement_matrix() if name == 'delegates']
    assert [n for name, n in measurement_matrix() if name == 'delegates'] == [1, 5, 10]
    delegate_tree = [
        {'pid': 10, 'cmdline': 'fiber ask --model scripted/run.json'},
        {'pid': 11, 'cmdline': 'fiber session --delegate-id d1'},
        {'pid': 12, 'cmdline': 'fiber session --delegate-id d2'},
        {'pid': 13, 'cmdline': 'fiber hub serve'},
    ]
    validate_delegate_topology(delegate_tree[:3], 2)
    validate_delegate_topology(delegate_tree[:3] + [delegate_tree[3]], 2)
    for tree, count in ((delegate_tree[:2], 2), (delegate_tree[:3] + [delegate_tree[1]], 2),
                        (delegate_tree, 1)):
        try:
            validate_delegate_topology(tree, count)
            raise AssertionError('invalid delegate topology was accepted')
        except RuntimeError:
            pass
    assert not ask_failed(None)
    assert not ask_failed(0)
    assert ask_failed(1)
    assert len(driver_steps('background', 0, Path('/tmp'))[0].get('tool_calls', [])) == 0
    assert len(driver_steps('background', 1, Path('/tmp'))[0]['tool_calls']) == 1
    assert len(driver_steps('background', 5, Path('/tmp'))[0]['tool_calls']) == 5
    background_batches = driver_steps('background', 20, Path('/tmp'))
    assert [len(step['tool_calls']) for step in background_batches[:2]] == [10, 10]
    nested_tree = [
        {'pid': 20, 'ppid': 1, 'cmdline': 'fiber ask --model scripted/run.json'},
        {'pid': 21, 'ppid': 20, 'cmdline': 'fiber session --delegate-id p1'},
        {'pid': 22, 'ppid': 20, 'cmdline': 'fiber session --delegate-id p2'},
        {'pid': 23, 'ppid': 20, 'cmdline': 'fiber session --delegate-id p3'},
    ]
    nested_tree.extend({'pid': 30 + i, 'ppid': 21 + i // 3,
                        'cmdline': f'fiber session --delegate-id c{i}'} for i in range(9))
    validate_nested_topology(nested_tree)
    for tree in (nested_tree[:-1], nested_tree + [{'pid': 99, 'ppid': 20,
                                                   'cmdline': 'fiber session --delegate-id extra'}],
                 [dict(p, ppid=1) if p['pid'] >= 30 else p for p in nested_tree]):
        try:
            validate_nested_topology(tree)
            raise AssertionError('invalid nested delegate topology was accepted')
        except RuntimeError:
            pass
    assert NESTED_REVIEWER_RESPONSES == 12
    nested_calls = driver_steps('nested', 3, Path('/tmp'))[0]['tool_calls']
    child_fixture = [{'tool_calls': [scripted_tool('delegate_spawn', {
        'model': 'fiber:scripted/child.json'}) for _ in range(3)]}]
    child_calls = [call for step in child_fixture for call in step['tool_calls']]
    assert len(nested_calls) + 3 * len(child_calls) == NESTED_REVIEWER_RESPONSES
    assert procfs_snapshot('/definitely/not/a/fiber/home') == []
    one_hub = [{'pid': 10, 'cmdline': 'fiber hub serve'}, {'pid': 11, 'cmdline': 'fiber'}]
    validate_terminal_topology(one_hub, {11}, ['fiber'])
    for hubs in ([], [{'pid': 10, 'cmdline': 'fiber hub serve'}, {'pid': 12, 'cmdline': 'fiber hub serve'}]):
        try:
            validate_terminal_topology(hubs + [{'pid': 11, 'cmdline': 'fiber'}], {11}, ['fiber'])
            raise AssertionError('invalid hub count was accepted')
        except RuntimeError:
            pass
    validate_client_count(1, 1)
    for count in (0, 2):
        try:
            validate_client_count(count, 1)
            raise AssertionError('wrong terminal client count was accepted')
        except RuntimeError:
            pass
    try:
        validate_terminal_topology([{'pid': 10, 'cmdline': 'fiber hub serve'}], {11}, ['fiber'])
        raise AssertionError('missing terminal client was accepted')
    except RuntimeError:
        pass
    try:
        validate_external_path(Path('/checkout/run.jsonl'), Path('/checkout'))
        raise AssertionError('checkout output path was accepted')
    except ValueError:
        pass
    assert validate_external_path(Path('/outside/run.jsonl'), Path('/checkout')) == Path('/outside/run.jsonl')
    rule_root = Path(tempfile.mkdtemp(prefix='fiber-rule-test-'))
    rule_home = rule_root / 'home'
    try:
        prepare_home(rule_home)
        assert (rule_home / 'rules').read_text() == '{"decision":"allow","tool":"shell","prefix":"sleep 90"}\n'
        rule_workspace = rule_root / 'workspace'
        rule_workspace.mkdir()
        write_fixture(rule_workspace / 'nested.json', [
            {'tool_calls': [scripted_tool('delegate_spawn', {
                'description': f'nested child {i}', 'prompt': 'Reply done.',
                'model': 'fiber:scripted/child.json', 'isolation': 'none',
            }) for i in range(3)]},
        ])
        prepare_scripted_reviewer(rule_home, rule_workspace, NESTED_REVIEWER_RESPONSES)
        assert json.loads((rule_home / 'config.json').read_text()) == {
            'reviewer': {'model': 'scripted/reviewer.json'},
            'roles': {'measurement_child': 'fiber:scripted/child.json',
                      'measurement_nested': 'fiber:scripted/nested.json'},
        }
        assert len(json.loads((rule_workspace / 'reviewer.json').read_text())['steps']) == NESTED_REVIEWER_RESPONSES
        assert all(call['arguments']['model'] == 'measurement_child'
                   for call in driver_steps('delegates', 1, rule_workspace)[0]['tool_calls'])
        assert all(call['arguments']['model'] == 'measurement_nested'
                   for call in driver_steps('nested', 3, rule_workspace)[0]['tool_calls'])
        nested_fixture_calls = [call for step in json.loads(
            (rule_workspace / 'nested.json').read_text())['steps']
            for call in step.get('tool_calls', [])]
        assert all(call['arguments']['model'] == 'fiber:scripted/child.json'
                   for call in nested_fixture_calls)
    finally:
        import shutil
        shutil.rmtree(rule_root)
    print('self-test: fixture generation, rule, topology and procfs discovery passed')


def measurement_matrix():
    return [('delegates', count) for count in (1, 5, 10)] + \
        [('nested', 3)] + [('background', count) for count in (0, 1, 5, 10, 20)] + \
        [('terminals', count) for count in (1, 5, 10)]


def validate_external_path(path, repo):
    output = path.resolve()
    if output.is_relative_to(repo):
        raise ValueError('--output must be outside the checkout')
    return output


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, help='musl release fiber binary (default: target/x86_64-unknown-linux-musl/release/fiber)')
    parser.add_argument('--output', type=Path, help='raw JSONL samples (required for a measurement run)')
    parser.add_argument('--measured-commit', help='source commit used to build the binary (default: current HEAD)')
    parser.add_argument('--repetitions', type=int, default=REPETITIONS)
    parser.add_argument('--first-repetition', type=int, default=1)
    parser.add_argument('--scenario', choices=('delegates', 'nested', 'background', 'terminals'),
                        help='run only this scenario family')
    parser.add_argument('--count', type=int, help='run one size within --scenario')
    parser.add_argument('--diagnostic-dir', type=Path, help='retain a delegates=5 ask event stream and session log')
    parser.add_argument('--self-test', action='store_true')
    args = parser.parse_args()
    if args.self_test:
        self_test(); return
    diagnostic_mode = args.diagnostic_dir is not None and (args.scenario, args.count, args.repetitions, args.first_repetition) == ('delegates', 5, 1, 1)
    selected = args.scenario is not None and args.count is not None
    try:
        validate_repetitions(args.repetitions, diagnostic_mode, args.first_repetition, selected)
    except ValueError as error:
        parser.error(str(error))
    if not args.output:
        parser.error('--output is required and must be outside the checkout')
    repo = Path(os.environ['FIBER_MEASURE_SCRIPT_DIR']).resolve().parent
    binary = (args.binary or repo / 'target/x86_64-unknown-linux-musl/release/fiber').resolve()
    if not binary.is_file() or not os.access(binary, os.X_OK):
        parser.error(f'musl Fiber binary is missing or not executable: {binary}')
    commit = args.measured_commit or subprocess.run(['git', '-C', str(repo), 'rev-parse', 'HEAD'], text=True,
                            capture_output=True, check=True).stdout.strip()
    scenarios = measurement_matrix()
    if args.scenario:
        scenarios = [(name, count) for name, count in scenarios if name == args.scenario]
    if args.count is not None:
        scenarios = [(name, count) for name, count in scenarios if count == args.count]
    if not scenarios:
        parser.error('--scenario and --count select no workload from the measurement matrix')
    if args.diagnostic_dir and (args.scenario, args.count, args.repetitions, args.first_repetition) != ('delegates', 5, 1, 1):
        parser.error('--diagnostic-dir requires --scenario delegates --count 5 --repetitions 1')
    if args.diagnostic_dir and args.diagnostic_dir.exists():
        parser.error('--diagnostic-dir must be a new path')
    if args.diagnostic_dir and validate_external_path(args.diagnostic_dir, repo) != args.diagnostic_dir.resolve():
        parser.error('--diagnostic-dir must be outside the checkout')
    output = validate_external_path(args.output, repo)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text('')
    rows = []
    for name, count in scenarios:
        for repetition in range(args.first_repetition, args.first_repetition + args.repetitions):
            print(f'measuring {name}={count}, run {repetition}/{REPETITIONS}', flush=True)
            if name == 'terminals':
                row = terminal_scenario(binary, count, repetition, output)
            else:
                row = run_tool_scenario(binary, name, count, repetition, output, args.diagnostic_dir)
            row['measured_commit'] = commit
            with output.open('a') as samples:
                samples.write(json.dumps(row, separators=(',', ':')) + '\n')
                samples.flush(); os.fsync(samples.fileno())
            rows.append(row)
    result = {'measured_commit': commit, 'binary': str(binary), 'repetitions': args.repetitions,
              'sample_seconds': SAMPLE_SECONDS, 'source': SOURCE,
              'medians': median_report(rows)}
    print(json.dumps({'output': str(output), 'medians': result['medians']}, indent=2))


if __name__ == '__main__':
    try:
        main()
    except KeyboardInterrupt:
        print('interrupted; owned process groups are being cleaned up', file=sys.stderr)
        sys.exit(130)
    except Exception as error:
        print(f'measurement failed: {error}', file=sys.stderr)
        sys.exit(1)
PY
