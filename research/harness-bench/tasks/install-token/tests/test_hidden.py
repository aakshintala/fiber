import os, subprocess, tempfile, unittest
from pathlib import Path

class InstallToken(unittest.TestCase):
    def request(self, args, token):
        with tempfile.TemporaryDirectory() as t:
            p = Path(t)
            curl = p / 'curl'
            curl.write_text('#!/bin/sh\nprintf "%s\\n" "$@" > "$LOG"\ncat > "$INPUT"\nexit 1\n')
            curl.chmod(0o755)
            env = dict(os.environ, PATH=t + ':' + os.environ['PATH'], LOG=str(p/'args'), INPUT=str(p/'input'), HOME=t)
            if token is None: env.pop('GITHUB_TOKEN', None)
            else: env['GITHUB_TOKEN'] = token
            subprocess.run(['sh', '/app/scripts/install.sh', '--channel', 'nightly', '--no-setup', '--no-path', *args], env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=10)
            return (p/'args').read_text(), (p/'input').read_text()
    def test_github_token_is_only_on_stdin(self):
        args, stdin = self.request([], 'secret-example')
        self.assertIn('api.github.com', args)
        self.assertIn('@-', args)
        self.assertNotIn('secret-example', args)
        self.assertIn('Authorization: Bearer secret-example', stdin)
    def test_missing_or_empty_token(self):
        for token in (None, ''):
            args, stdin = self.request([], token)
            self.assertNotIn('@-', args)
            self.assertNotIn('Authorization', stdin)
    def test_custom_list_never_gets_token(self):
        args, stdin = self.request(['--base-url', 'https://example.test'], 'secret-example')
        self.assertIn('example.test/releases.json', args)
        self.assertNotIn('@-', args)
        self.assertNotIn('secret-example', args + stdin)

unittest.main()
