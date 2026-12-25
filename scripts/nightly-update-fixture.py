#!/usr/bin/env python3
"""Serve the nightly update fixture while running a command against it."""
import argparse
import json
import subprocess
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import urlsplit


def clone_tags(repo, expected):
    tags = subprocess.check_output(["git", "--git-dir", repo, "tag", "--list"], text=True).splitlines()
    if len(expected) != 2 or len(set(expected)) != 2 or set(tags) != set(expected):
        raise ValueError(f"fixture tags {tags} do not match the two expected tags {expected}")
    return {tag: subprocess.check_output(
        ["git", "--git-dir", repo, "rev-parse", f"refs/tags/{tag}^{{commit}}"], text=True
    ).strip() for tag in tags}


def handler(commits):
    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            parsed = urlsplit(self.path)
            if self.path == "/releases?per_page=100":
                self.json_response([{"tag_name": tag, "prerelease": True, "draft": False} for tag in commits])
            elif self.path.startswith("/commits/") and self.path[len("/commits/"):] in commits:
                self.json_response({"sha": commits[self.path[len("/commits/"):]]})
            else:
                parts = parsed.path.split("/")
                if len(parts) == 5 and parts[:3] == ["", "releases", "download"] and parts[3] in commits and parts[4]:
                    self.send_response(302)
                    self.send_header("Location", "https://github.com/aakshintala/fiber" + self.path)
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                else:
                    self.send_error(404)

        def json_response(self, value):
            body = json.dumps(value).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    return Handler


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--repo")
    parser.add_argument("--tag", action="append", required=True)
    parser.add_argument("--commit")
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if args.repo:
        commits = clone_tags(args.repo, args.tag)
    elif len(args.tag) == 1 and args.commit:
        commits = {args.tag[0]: args.commit}
    else:
        parser.error("provide a repo and two tags, or one tag and a commit")
    command = args.command
    if command and command[0] == "--":
        command = command[1:]
    if not command:
        parser.error("a command is required")
    server = HTTPServer(("127.0.0.1", 0), handler(commits))
    thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.1})
    thread.start()
    try:
        return subprocess.run(command + ["--base-url", f"http://127.0.0.1:{server.server_port}"], stdin=subprocess.DEVNULL).returncode
    finally:
        server.shutdown()
        thread.join()
        server.server_close()


if __name__ == "__main__":
    raise SystemExit(main())
