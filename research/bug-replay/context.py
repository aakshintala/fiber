#!/usr/bin/env python3
"""Save public PR discussion bodies for pre-test impact review, without sign-in."""
import html.parser
import json
import os
import pathlib
import sys
import time
import urllib.request


class Bodies(html.parser.HTMLParser):
    def __init__(self):
        super().__init__()
        self.depth = 0
        self.text = []
        self.bodies = []

    def handle_starttag(self, tag, attrs):
        values = dict(attrs)
        if self.depth:
            if tag not in ("br", "hr", "img", "input", "meta", "link", "wbr", "source"):
                self.depth += 1
            self.text.append("\n" if tag in ("p", "div", "li", "h2", "h3", "br") else " ")
        elif "comment-body" in values.get("class", "").split():
            self.depth = 1
            self.text = []

    def handle_endtag(self, tag):
        if self.depth:
            self.depth -= 1
            if not self.depth:
                self.bodies.append(" ".join("".join(self.text).split()))

    def handle_data(self, data):
        if self.depth:
            self.text.append(data)


def main():
    root = pathlib.Path(__file__).resolve().parent
    manifest = json.loads((root / "sample.json").read_text())
    cache = pathlib.Path(os.environ["TMPDIR"]) / "bug-replay-context"
    cache.mkdir(exist_ok=True)
    start, stop = map(int, sys.argv[1:3])
    for rank, candidate in enumerate(manifest["candidates"], 1):
        if not start <= rank <= stop:
            continue
        path = cache / f"{candidate['pr']}.json"
        if not path.exists():
            url = f"https://github.com/aakshintala/fiber/pull/{candidate['pr']}"
            response = urllib.request.urlopen(url, timeout=40)
            raw = response.read().decode()
            parser = Bodies()
            parser.feed(raw)
            if not parser.bodies or "Merged" not in raw:
                raise RuntimeError(f"PR {candidate['pr']}: no discussion body or merge marker")
            path.write_text(json.dumps(dict(pr=candidate["pr"], url=url, bodies=parser.bodies), indent=2) + "\n")
            time.sleep(0.3)
        context = json.loads(path.read_text())
        print(f"\nRANK {rank} {candidate['commit'][:9]} {candidate['title']}")
        for issue in candidate["issue_context"]:
            print(f"ISSUE {issue['number']} {issue['title']}\n{issue['body']}")
        print("PR:", context["bodies"][0], flush=True)


if __name__ == "__main__":
    main()
