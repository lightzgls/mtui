"""Add today's download and visitor counts to the log in FOLDER.

GitHub reports only the total downloads so far and the last 14 days of visitors,
so growth is visible only if they are written down. Visitors need a token that
may read them, in TRAFFIC_TOKEN; without one only downloads are logged.

Usage: python3 scripts/download-stats.py FOLDER
"""

import csv
import json
import os
import sys
import urllib.error
import urllib.request
from datetime import datetime, timedelta, timezone
from pathlib import Path

REPO = os.environ.get("GITHUB_REPOSITORY", "lightzgls/mtui")
# Downloaded beside the app rather than instead of it.
HELPERS = {"install.sh", "SHA256SUMS"}


def get(path, token):
    headers = {"Accept": "application/vnd.github+json", "User-Agent": "mtui-download-stats"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    request = urllib.request.Request(f"https://api.github.com/repos/{REPO}/{path}", headers=headers)
    with urllib.request.urlopen(request, timeout=30) as reply:
        return json.load(reply)


def fetch_traffic():
    """Visitors and clones, or None when the token is missing or refused."""
    token = os.environ.get("TRAFFIC_TOKEN")
    if not token:
        print("::notice::Visitors are not logged: the TRAFFIC_TOKEN secret is not set")
        return None
    try:
        return get("traffic/views", token), get("traffic/clones", token)
    except (urllib.error.URLError, TimeoutError) as error:
        # An expired token must not cost the download counts as well.
        print(f"::warning::Visitors were not logged, check the TRAFFIC_TOKEN secret: {error}")
        return None


def fetch_releases():
    releases, page = [], 1
    while True:
        batch = get(f"releases?per_page=100&page={page}", os.environ.get("GITHUB_TOKEN"))
        releases += batch
        if len(batch) < 100:
            return releases
        page += 1


def count(releases):
    """App downloads of every published version, newest first."""
    return [
        (
            release["tag_name"],
            sum(a["download_count"] for a in release["assets"] if a["name"] not in HELPERS),
        )
        for release in releases
        if not release["draft"]
    ]


def update(path, header, today, rows):
    """Replaces today's rows, so running twice in a day adds nothing twice."""
    kept = []
    if path.exists():
        with path.open(newline="", encoding="utf-8") as file:
            kept = [row for row in list(csv.reader(file))[1:] if row and row[0] != today]
    kept += [[today, *map(str, row)] for row in rows]
    with path.open("w", newline="", encoding="utf-8") as file:
        csv.writer(file, lineterminator="\n").writerows([header, *kept])
    return kept


def update_visitors(path, traffic):
    """Merges the last 14 days in and returns every day logged so far.

    Newer figures win, because today is still counting.
    """
    days = {}
    if path.exists():
        with path.open(newline="", encoding="utf-8") as file:
            days = {row[0]: row[1:] for row in list(csv.reader(file))[1:] if row}
    fresh = {}
    for offset, (kind, data) in enumerate(zip(("views", "clones"), traffic)):
        for day in data[kind]:
            row = fresh.setdefault(day["timestamp"][:10], ["0"] * 4)
            row[offset * 2 : offset * 2 + 2] = [str(day["count"]), str(day["uniques"])]
    days.update(fresh)
    header = ["date", "views", "visitors", "clones", "cloners"]
    with path.open("w", newline="", encoding="utf-8") as file:
        csv.writer(file, lineterminator="\n").writerows([header, *([d, *days[d]] for d in sorted(days))])
    return days


def total_views(days):
    return sum(int(row[0]) for row in days.values())


def write_badge(path, label, message, color):
    badge = {"schemaVersion": 1, "label": label, "message": message, "color": color}
    path.write_text(json.dumps(badge) + "\n", "utf-8", newline="\n")


def gained(history, today, days):
    """Downloads since `days` ago, or None when the log is younger than that."""
    since = (datetime.fromisoformat(today) - timedelta(days=days)).date().isoformat()
    before = [int(total) for date, total in history if date <= since]
    return int(history[-1][1]) - before[-1] if before else None


def summary(history, versions, today, traffic, logged):
    lines = [
        "# MTUI downloads and visitors",
        "",
        f"**{int(history[-1][1]):,}** app downloads so far. Last updated {today} (UTC).",
        "",
        "| Period | New downloads |",
        "|---|---:|",
    ]
    for label, days in (("Last day", 1), ("Last 7 days", 7), ("Last 30 days", 30)):
        new = gained(history, today, days)
        lines.append(f"| {label} | {'not enough history yet' if new is None else f'{new:+,}'} |")
    if traffic and logged:
        views, clones = traffic
        lines += [
            "",
            f"**{total_views(logged):,}** views of the repository page since {min(logged)}, "
            "the first day GitHub still had when this log began.",
            "",
            f"**{views['uniques']:,}** people opened the repository page in the last 14 days, "
            f"{views['count']:,} times in total. **{clones['uniques']:,}** cloned it.",
            "Day by day: [visitors.csv](visitors.csv).",
        ]
    lines += ["", "| Version | Downloads |", "|---|---:|"]
    lines += [f"| {version} | {downloads:,} |" for version, downloads in versions]
    lines += [
        "",
        "Full history: [total.csv](total.csv) and [by-version.csv](by-version.csv).",
        "",
        "These are downloads, not people: updating counts again. `install.sh` and",
        "`SHA256SUMS` are left out. Written daily by the Download log workflow.",
        "",
    ]
    return "\n".join(lines)


def main():
    folder = Path(sys.argv[1])
    releases = fetch_releases()
    versions = count(releases)
    if not versions:
        sys.exit("GitHub returned no releases; the log is unchanged")
    today = datetime.now(timezone.utc).date().isoformat()
    total = sum(downloads for _, downloads in versions)
    history = update(folder / "total.csv", ["date", "downloads"], today, [(total,)])
    update(folder / "by-version.csv", ["date", "version", "downloads"], today, versions)
    traffic = fetch_traffic()
    days = {}
    if traffic:
        days = update_visitors(folder / "visitors.csv", traffic)
    if days:
        write_badge(folder / "views-badge.json", "repo views", f"{total_views(days):,}", "3b8eea")
        # The badge this one replaced.
        (folder / "visitors-badge.json").unlink(missing_ok=True)
    write_badge(folder / "badge.json", "downloads", f"{total:,}", "2ea88a")
    (folder / "README.md").write_text(summary(history, versions, today, traffic, days), "utf-8", newline="\n")
    print(f"{today}: {total} downloads across {len(versions)} versions")


if __name__ == "__main__":
    main()
