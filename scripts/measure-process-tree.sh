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
            found.append({
                'pid': pid, 'ppid': int(status_values['PPid']),
                'name': status_values['Name'], 'threads': int(status_values['Threads']),
                'pss_kib': int(mem.get('Pss', 0)),
                'private_kib': int(mem.get('Private_Clean', 0)) + int(mem.get('Private_Dirty', 0)),
                'voluntary_switches': task_switches,
                'start_ticks': tail[19],
            })
        except (OSError, KeyError, ValueError, IndexError):
            continue
    return found


def write_fixture(path, steps):
    path.write_text(json.dumps({'steps': steps}, separators=(',', ':')))


def scripted_tool(name, args):
    return {'name': name, 'arguments': args}


def driver_steps(kind, count, workspace):
    if kind == 'delegates':
        # Fiber allows at most ten active delegates, even when a larger count is requested.
        calls = [scripted_tool('delegate_spawn', {
            'description': f'measurement child {i}', 'prompt': 'Reply done.',
            'model': 'scripted/child.json', 'isolation': 'none',
        }) for i in range(min(count, 10))]
    elif kind == 'nested':
        calls = [scripted_tool('delegate_spawn', {
            'description': f'nested parent {i}', 'prompt': 'Start three children.',
            'model': 'scripted/nested.json', 'isolation': 'none',
        }) for i in range(3)]
    else:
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


def wait_ready(proc, timeout=45):
    until = time.monotonic() + timeout
    while time.monotonic() < until:
        if proc.poll() is not None:
            raise RuntimeError(f'Fiber exited before measurement (status {proc.returncode})')
        if procfs_snapshot(proc.env_home):
            return
        time.sleep(0.1)
    raise RuntimeError('timed out waiting for Fiber processes in the isolated home')


def start_ask(binary, home, workspace, fixture, prompt):
    env = os.environ.copy()
    env['FIBER_HOME'] = str(home)
    env['TERM'] = 'xterm-256color'
    proc = subprocess.Popen(
        [str(binary), 'ask', '--model', f'scripted/{fixture.name}', prompt],
        cwd=workspace, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        text=True, start_new_session=True,
    )
    proc.env_home = str(home)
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


def run_tool_scenario(binary, scenario, count, repetition, output_root):
    with tempfile.TemporaryDirectory(prefix='fiber-measure-') as tmp:
        base = Path(tmp)
        home, workspace = base / 'home', base / 'workspace'
        home.mkdir(); workspace.mkdir()
        write_fixture(workspace / 'child.json', [{'text': 'done'}])
        write_fixture(workspace / 'nested.json', [
            {'tool_calls': [scripted_tool('delegate_spawn', {
                'description': f'nested child {i}', 'prompt': 'Reply done.',
                'model': 'scripted/child.json', 'isolation': 'none',
            }) for i in range(3)]},
            {'text': 'done'},
        ])
        fixture = workspace / 'run.json'
        write_fixture(fixture, driver_steps(scenario, count, workspace))
        proc = start_ask(binary, home, workspace, fixture, 'Run the scripted workload.')
        try:
            wait_ready(proc)
            time.sleep(5)
            before = procfs_snapshot(home)
            load = [float(v) for v in Path('/proc/loadavg').read_text().split()[:3]]
            time.sleep(SAMPLE_SECONDS)
            after = procfs_snapshot(home)
            out, err = proc.communicate(timeout=45)
            if proc.returncode:
                raise RuntimeError(f'fiber ask failed ({proc.returncode}): {(err or out)[-2000:]}')
            return aggregate(scenario, count, repetition, before, after, load)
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
        home.mkdir(); workspace.mkdir()
        fixture = workspace / 'terminal.json'
        write_fixture(fixture, [{'text': 'Ready.'}])
        env = os.environ.copy(); env['FIBER_HOME'] = str(home)
        env['TERM'] = 'xterm-256color'
        sessions = []
        terminals = []
        try:
            for i in range(count):
                ask = subprocess.run([str(binary), 'ask', '--model', f'scripted/{fixture.name}', 'Say done.'],
                    cwd=workspace, env=env, text=True, capture_output=True, timeout=60)
                if ask.returncode:
                    raise RuntimeError(f'fiber ask failed ({ask.returncode}): {(ask.stderr or ask.stdout)[-2000:]}')
                events = [json.loads(line) for line in ask.stdout.splitlines() if line.startswith('{')]
                started = next((e for e in events if e.get('kind') == 'session_started'), None)
                if started is None:
                    raise RuntimeError(f'fiber ask emitted no session_started event: {ask.stdout[-2000:]}')
                sid = started.get('session_id') or started.get('payload', {}).get('session_id')
                if not sid:
                    raise RuntimeError('session_started has no session_id')
                sessions.append(sid)
            for sid in sessions:
                proc, master = launch_terminal(binary, home, workspace, 'scripted/terminal.json', sid)
                terminals.append((proc, master))
            time.sleep(3)
            before = procfs_snapshot(home)
            if not before:
                raise RuntimeError('no Fiber process in isolated home after terminal attachment')
            load = [float(v) for v in Path('/proc/loadavg').read_text().split()[:3]]
            time.sleep(SAMPLE_SECONDS)
            after = procfs_snapshot(home)
            return aggregate(f'terminals_{count}', count, repetition, before, after, load)
        finally:
            for proc, master in terminals:
                stop_group(proc)
                try: os.close(master)
                except OSError: pass
            stop_home(binary, home)


def stop_home(binary, home):
    env = os.environ.copy(); env['FIBER_HOME'] = str(home)
    try:
        subprocess.run([str(binary), 'stop'], env=env, stdout=subprocess.DEVNULL,
                       stderr=subprocess.DEVNULL, timeout=15, check=False)
    except (OSError, subprocess.TimeoutExpired):
        pass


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
    return {
        'scenario': name, 'requested': requested, 'repetition': repetition,
        'source': SOURCE, 'loadavg': load,
        'process_count': len(ending), 'pss_kib': sum(p['pss_kib'] for p in ending.values()),
        'private_kib': sum(p['private_kib'] for p in ending.values()),
        'threads': sum(p['threads'] for p in ending.values()),
        'wakeups_per_second': sum(wakeups.values()),
        'processes': sorted(ending.values(), key=lambda p: p['pid']),
    }


def median_report(rows):
    groups = {}
    for row in rows:
        groups.setdefault(row['scenario'], []).append(row)
    return [{
        'scenario': name, 'runs': len(items), 'source': SOURCE,
        **{metric: statistics.median(item[metric] for item in items)
           for metric in ('process_count', 'pss_kib', 'private_kib', 'threads', 'wakeups_per_second')},
    } for name, items in sorted(groups.items())]


def self_test():
    calls = driver_steps('delegates', 2, Path('/tmp'))[0]['tool_calls']
    assert len(calls) == 2 and all(c['name'] == 'delegate_spawn' for c in calls)
    assert len(driver_steps('delegates', 10, Path('/tmp'))[0]['tool_calls']) == 10
    assert len(driver_steps('delegates', 20, Path('/tmp'))[0]['tool_calls']) == 10
    assert len(driver_steps('background', 5, Path('/tmp'))[0]['tool_calls']) == 5
    background_batches = driver_steps('background', 20, Path('/tmp'))
    assert [len(step['tool_calls']) for step in background_batches[:2]] == [10, 10]
    assert len(driver_steps('nested', 3, Path('/tmp'))[0]['tool_calls']) == 3
    assert procfs_snapshot('/definitely/not/a/fiber/home') == []
    print('self-test: fixture generation and procfs discovery passed')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, help='musl release fiber binary (default: target/x86_64-unknown-linux-musl/release/fiber)')
    parser.add_argument('--output', type=Path, help='raw JSON results (default: results/process-tree-<commit>.json)')
    parser.add_argument('--measured-commit', help='source commit used to build the binary (default: current HEAD)')
    parser.add_argument('--repetitions', type=int, default=REPETITIONS)
    parser.add_argument('--self-test', action='store_true')
    args = parser.parse_args()
    if args.self_test:
        self_test(); return
    if args.repetitions < 5:
        parser.error('--repetitions must be at least 5')
    repo = Path(os.environ['FIBER_MEASURE_SCRIPT_DIR']).resolve().parent.parent
    binary = (args.binary or repo / 'target/x86_64-unknown-linux-musl/release/fiber').resolve()
    if not binary.is_file() or not os.access(binary, os.X_OK):
        parser.error(f'musl Fiber binary is missing or not executable: {binary}')
    commit = args.measured_commit or subprocess.run(['git', '-C', str(repo), 'rev-parse', 'HEAD'], text=True,
                            capture_output=True, check=True).stdout.strip()
    scenarios = [('delegates', n) for n in (1, 5, 10, 20)]
    scenarios += [('nested', 3)]
    scenarios += [('background', n) for n in (1, 5, 10, 20)]
    scenarios += [('terminals', n) for n in (1, 5, 10)]
    rows = []
    for name, count in scenarios:
        for repetition in range(1, args.repetitions + 1):
            print(f'measuring {name}={count}, run {repetition}/{args.repetitions}', flush=True)
            if name == 'terminals':
                rows.append(terminal_scenario(binary, count, repetition, None))
            else:
                rows.append(run_tool_scenario(binary, name, count, repetition, None))
    result = {'measured_commit': commit, 'binary': str(binary), 'repetitions': args.repetitions,
              'sample_seconds': SAMPLE_SECONDS, 'source': SOURCE, 'raw': rows,
              'medians': median_report(rows)}
    output = args.output or Path.home() / '.fiber' / 'measurements' / f'process-tree-{commit[:12]}.json'
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(result, indent=2) + '\n')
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
