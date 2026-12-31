"""Check relative links and heading anchors in every tracked Markdown file.

    python -B tests/check_docs.py             # files and anchors, no network
    python -B tests/check_docs.py --external  # also request each web link

Files are found through Git, including new files that are not ignored.
"""

import argparse
import re
import subprocess
import sys
import urllib.error
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from urllib.parse import unquote

ROOT = Path(__file__).resolve().parents[1]
FENCE = re.compile(r"^ {0,3}(```|~~~).*?^ {0,3}\1[`~]*\s*?$", re.M | re.S)
LINK = re.compile(r"\]\(\s*<?([^)\s>]+)>?(?:\s+\"[^\"]*\")?\s*\)")


def slugs(text):
    """GitHub's heading anchors, including the suffix for repeated headings."""
    seen, result = {}, set()
    for heading in re.findall(r"^#{1,6}\s+(.+?)\s*#*$", FENCE.sub("", text), re.M):
        heading = re.sub(r"\[([^\]]*)\]\([^)]*\)", r"\1", heading)
        slug = re.sub(r"[^\w\- ]", "", heading.lower()).replace(" ", "-")
        count = seen.get(slug, 0)
        seen[slug] = count + 1
        result.add(f"{slug}-{count}" if count else slug)
    return result


def links(text):
    return LINK.findall(re.sub(r"`[^`\n]*`", "``", FENCE.sub("", text)))


def problem(source, target):
    path, _, anchor = target.partition("#")
    file = (source.parent / unquote(path)).resolve() if path else source
    if not file.is_relative_to(ROOT):
        return "outside the repository"
    if not file.exists():
        return "missing file"
    if anchor and file.suffix == ".md" and anchor not in slugs(file.read_text(encoding="utf-8")):
        return "missing heading"
    return None


def request(url):
    query = urllib.request.Request(url, headers={"User-Agent": "docs-link-check"})
    try:
        with urllib.request.urlopen(query, timeout=20) as reply:
            return None if reply.status < 400 else str(reply.status)
    except urllib.error.HTTPError as error:
        return str(error.code)
    except OSError as error:
        return str(error)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--external", action="store_true")
    external = parser.parse_args().external
    listed = subprocess.check_output(["git", "ls-files", "-co", "--exclude-standard", "*.md"], cwd=ROOT, text=True)
    files = [ROOT / name for name in sorted(set(listed.splitlines())) if (ROOT / name).exists()]
    failures, count, urls = [], 0, {}
    for file in files:
        name = file.relative_to(ROOT).as_posix()
        for target in links(file.read_text(encoding="utf-8")):
            count += 1
            if target.startswith(("https://", "http://")):
                urls.setdefault(target.partition("#")[0], name)
            elif not target.startswith("mailto:") and (reason := problem(file, target)):
                failures.append(f"{name}: {target}: {reason}")
    if external:
        with ThreadPoolExecutor(8) as pool:
            for (url, name), reason in zip(urls.items(), pool.map(request, urls)):
                if reason:
                    failures.append(f"{name}: {url}: {reason}")
    print("\n".join(failures))
    checked = f"{len(urls)} web addresses requested" if external else f"{len(urls)} web addresses not requested"
    print(f"{len(files)} files, {count} links, {checked}, {len(failures)} problems")
    return bool(failures)


if __name__ == "__main__":
    sys.exit(main())
