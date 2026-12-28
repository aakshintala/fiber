import os, subprocess, tempfile, unittest
from pathlib import Path


class InstallToken(unittest.TestCase):
    def request(self, args, token, channel='nightly'):
        with tempfile.TemporaryDirectory() as t:
            p = Path(t)
            curl = p / 'curl'
            curl.write_text('''#!/bin/sh
n=1
[ ! -f "$LOG/count" ] || n=$(($(cat "$LOG/count") + 1))
echo "$n" > "$LOG/count"
printf '%s\\n' "$@" > "$LOG/args-$n"
cat > "$LOG/input-$n"
case "$*" in
  *releases.json*|*api.github.com*)
    printf '%s\\n' '[{"tag_name":"v1.2.3-nightly.20261212","prerelease":true,"draft":false}]'
    exit 0 ;;
esac
exit 1
''')
            curl.chmod(0o755)
            env = dict(os.environ, PATH=t + ':' + os.environ['PATH'], LOG=t, HOME=t)
            env.pop('FIBER_VERSION', None)
            if token is None: env.pop('GITHUB_TOKEN', None)
            else: env['GITHUB_TOKEN'] = token
            subprocess.run(['sh', '/app/scripts/install.sh', '--channel', channel, '--no-setup', '--no-path', *args], env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=10)
            count = int((p/'count').read_text())
            return [((p/f'args-{n}').read_text(), (p/f'input-{n}').read_text()) for n in range(1, count + 1)]

    def assert_no_token(self, call):
        args, stdin = call
        self.assertNotIn('@-', args)
        self.assertNotIn('secret-example', args + stdin)
        self.assertNotIn('Authorization', stdin)

    def test_github_token_is_only_on_list_stdin(self):
        calls = self.request([], 'secret-example')
        self.assertEqual(len(calls), 2)
        args, stdin = calls[0]
        self.assertIn('api.github.com', args)
        self.assertIn('@-', args)
        self.assertNotIn('secret-example', args)
        self.assertIn('Authorization: Bearer secret-example', stdin)
        self.assertIn('.tar.gz', calls[1][0])
        self.assert_no_token(calls[1])

    def test_missing_or_empty_token(self):
        for token in (None, ''):
            calls = self.request([], token)
            self.assertEqual(len(calls), 2)
            for call in calls: self.assert_no_token(call)

    def test_custom_list_never_gets_token(self):
        calls = self.request(['--base-url', 'https://example.test'], 'secret-example')
        self.assertEqual(len(calls), 2)
        self.assertIn('example.test/releases.json', calls[0][0])
        for call in calls: self.assert_no_token(call)

    def test_stable_archive_never_gets_token(self):
        calls = self.request([], 'secret-example', channel='stable')
        self.assertEqual(len(calls), 1)
        self.assertIn('latest/download', calls[0][0])
        self.assertIn('.tar.gz', calls[0][0])
        self.assert_no_token(calls[0])


unittest.main()
