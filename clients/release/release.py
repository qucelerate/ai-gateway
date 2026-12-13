#!/usr/bin/env python3
"""One version for every component of a release: check it, derive from it, bump it.

    clients/release/release.py check v<version>   # a release tag: print GitHub outputs
    clients/release/release.py current            # the version every declaration agrees on
    clients/release/release.py notes <version>    # the GitHub release notes
    clients/release/release.py bump [<version>] [--move-notes]

A release is one tag, v<version>. The gateway (Cargo.toml and Cargo.lock),
the admin console and the docs site (package.json and package-lock.json) and
the Helm chart (version and appVersion) carry that version. Each of the Rust,
Python, Go, Java and C clients carries the version of the release that last
changed it (every declaration version.py reads, plus the Rust client's
Cargo.lock, its README and install lines): the release's own when
clients/<client> changed since the previous release, an older release's
otherwise. A release publishes to the registries only the clients it changed,
because an unchanged client's version is already there.

Versions are calendar versions, YYYY.M.PATCH: the year, the month without a
leading zero (2026.11.0, 2027.1.0), and PATCH, which counts the releases made
in that month from 0. A pre-release appends -rc.N. `scheme()` below is the one
place that knows this; everything else derives from what it returns.

`check` validates a tag, checks every declaration equals its version (a
client's declarations, its own version, no later than the release's), that a
client older than the release is unchanged since the tag of its version, and
that CHANGELOG.md and each client's CHANGELOG.md have notes for the version
the component carries. It prints `key=value` lines for $GITHUB_OUTPUT:
version, prerelease, month, image_tags (X.Y.Z, and for a full release also
YYYY.M and latest), and for each client <client>_version and
<client>_changed (true when the release changed it), plus go_module_tag
(clients/go/v0.YYYYMM.PATCH, the month two digits: a Go module cannot have a
major version of 2 or more without a path suffix) and python_version (the
PEP 440 spelling of the Python client's version, as PyPI and the wheel's
file name show it), both of the client's own version.

`bump` rewrites the declarations (default version: this month's first,
YYYY.M.0, in UTC). The release-wide components always move; a client moves
only when clients/<client> changed since the newest release tag (a change to
its CHANGELOG.md alone is not one), or with --all-clients. With --move-notes
it also renames the changelog sections of the version being replaced (the
root changelog's date becomes today), for a release whose version moved
before it was tagged; never use it on a version that was released.
"""
from __future__ import annotations

import datetime
import re
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Callable, Iterable, Optional

sys.path.insert(0, str(Path(__file__).resolve().parent))
from version import DECLARATIONS as CLIENT_DECLARATIONS  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent.parent

CLIENTS = tuple(CLIENT_DECLARATIONS)


# --- The version scheme ---------------------------------------------------

@dataclass(frozen=True)
class Version:
    """A parsed release version. `text` is it as written."""

    text: str
    year: int
    month: int
    patch: int
    rc: Optional[int]

    @property
    def prerelease(self) -> bool:
        return self.rc is not None

    @property
    def numbers(self) -> tuple[int, int, int]:
        """The three dot-separated numbers (the C header's MAJOR, MINOR, PATCH)."""
        return (self.year, self.month, self.patch)

    @property
    def month_text(self) -> str:
        """The release's month as YYYY-MM."""
        return f"{self.year:04d}-{self.month:02d}"

    @property
    def release_line(self) -> str:
        """The floating image tag of the month: YYYY.M."""
        return "{}.{}".format(*self.numbers[:2])

    def sort_key(self) -> tuple[int, int, int, int, int]:
        # A pre-release sorts before its release.
        return (*self.numbers, 0 if self.prerelease else 1, self.rc or 0)

    def image_tags(self) -> list[str]:
        if self.prerelease:
            return [self.text]
        return [self.text, self.release_line, "latest"]

    def go_module_version(self) -> str:
        suffix = f"-rc.{self.rc}" if self.prerelease else ""
        return f"v0.{self.year:04d}{self.month:02d}.{self.patch}{suffix}"

    def python_version(self) -> str:
        suffix = f"rc{self.rc}" if self.prerelease else ""
        return "{}.{}.{}".format(*self.numbers) + suffix


SCHEME = re.compile(
    r"(?P<year>[1-9][0-9]{3})\.(?P<month>[1-9][0-9]?)\.(?P<patch>0|[1-9][0-9]*)"
    r"(?:-rc\.(?P<rc>0|[1-9][0-9]*))?"
)


def scheme(text: str) -> Version:
    """Parse a version; ValueError if it is not YYYY.M.PATCH[-rc.N] with a month 1-12."""
    match = SCHEME.fullmatch(text)
    if not match:
        raise ValueError(f"{text!r} is not a release version (YYYY.M.PATCH or YYYY.M.PATCH-rc.N,"
                         " no leading zeros)")
    month = int(match["month"])
    if not 1 <= month <= 12:
        raise ValueError(f"{text!r}: {month} is not a month")
    return Version(text, int(match["year"]), month, int(match["patch"]),
                   None if match["rc"] is None else int(match["rc"]))


def for_date(date: datetime.date, patch: int = 0) -> str:
    """The version of the `patch`th release in `date`'s month."""
    return f"{date.year}.{date.month}.{patch}"


def parse_tag(tag: str) -> Version:
    if not tag.startswith("v"):
        raise ValueError(f"{tag!r} is not a release tag (v<version>)")
    return scheme(tag[1:])


# --- Where the version is declared ----------------------------------------

@dataclass(frozen=True)
class Declaration:
    component: str
    file: str
    pattern: str
    # "version": the version as written; "go": the Go module's version
    # derived from it. A pattern with three groups states the three numbers
    # alone (the C header's MAJOR, MINOR and PATCH macros).
    kind: str = "version"

    @property
    def partial(self) -> bool:
        """It states something derived from the version, not the version itself."""
        return self.kind != "version" or re.compile(self.pattern).groups > 1

    def expects(self, version: Version) -> str:
        if self.kind == "go":
            return version.go_module_version()
        if re.compile(self.pattern).groups > 1:
            return "{}.{}.{}".format(*version.numbers)
        return version.text


# package.json and package-lock.json: the top-level "version" (two-space
# indent, npm's format), and the lockfile's own entry for the root package.
TOP_LEVEL_VERSION = r'(?m)^  "version": "([^"]+)"'
LOCKED_ROOT_VERSION = r'"packages": \{\s*"": \{[^{}]*?"version": "([^"]+)"'


def _declarations() -> list[Declaration]:
    found = [
        Declaration("gateway", "Cargo.toml", r'(?m)^version = "([^"]+)"'),
        Declaration("gateway", "Cargo.lock", r'(?m)^name = "gateway"\nversion = "([^"]+)"'),
        Declaration("admin", "apps/admin/package.json", TOP_LEVEL_VERSION),
        Declaration("admin", "apps/admin/package-lock.json", TOP_LEVEL_VERSION),
        Declaration("admin", "apps/admin/package-lock.json", LOCKED_ROOT_VERSION),
        # The versions the console's code snippets install.
        Declaration("python", "apps/admin/src/client-versions.ts",
                    r"(?m)^export const PYTHON_CLIENT_VERSION = '([^']+)';"),
        Declaration("rust", "apps/admin/src/client-versions.ts",
                    r"(?m)^export const RUST_CLIENT_VERSION = '([^']+)';"),
        Declaration("java", "apps/admin/src/client-versions.ts",
                    r"(?m)^export const JAVA_CLIENT_VERSION = '([^']+)';"),
        Declaration("go", "apps/admin/src/client-versions.ts",
                    r"(?m)^export const GO_MODULE_VERSION = '([^']+)';", kind="go"),
        Declaration("docs", "apps/docs/package.json", TOP_LEVEL_VERSION),
        Declaration("docs", "apps/docs/package-lock.json", TOP_LEVEL_VERSION),
        Declaration("docs", "apps/docs/package-lock.json", LOCKED_ROOT_VERSION),
        Declaration("chart", "deploy/helm/ai-gateway/Chart.yaml", r"(?m)^version: (\S+)$"),
        Declaration("chart", "deploy/helm/ai-gateway/Chart.yaml", r'(?m)^appVersion: "([^"]+)"$'),
    ]
    for client, declarations in CLIENT_DECLARATIONS.items():
        found += [Declaration(client, f"clients/{file}", pattern) for file, pattern in declarations]
    found.append(Declaration("rust", "clients/rust/Cargo.lock",
                             r'(?m)^name = "qucelerate-ai-gateway"\nversion = "([^"]+)"'))
    # The install instructions in the documentation and the client READMEs.
    clients_page = "apps/docs/clients/index.md"
    found += [
        Declaration("python", clients_page, r"pip install qucelerate-ai-gateway==(\S+)"),
        Declaration("rust", clients_page, r"cargo add qucelerate-ai-gateway@=(\S+)"),
        Declaration("go", clients_page, r"go get github\.com/qucelerate/ai-gateway/clients/go@(\S+)", kind="go"),
        Declaration("java", clients_page, r"the dependency `com\.qucelerate:qucelerate-ai-gateway:([^`]+)`"),
        Declaration("java", clients_page, r"<artifactId>qucelerate-ai-gateway</artifactId>\s*<version>([^<]+)</version>"),
        Declaration("rust", clients_page, r'pin the exact version \(`qucelerate-ai-gateway = "=([^"]+)"`\)'),
        Declaration("rust", "clients/rust/README.md", r"cargo add qucelerate-ai-gateway@=(\S+)"),
        Declaration("go", "clients/go/README.md", r"go get github\.com/qucelerate/ai-gateway/clients/go@(\S+)", kind="go"),
        Declaration("java", "clients/java/README.md",
                    r"<artifactId>qucelerate-ai-gateway</artifactId>\s*<version>([^<]+)</version>"),
    ]
    return found


DECLARATIONS = _declarations()

# Each component's release notes: the root changelog's section is headed
# `## [<version>] - YYYY-MM-DD`, a client's `## <version>`.
CHANGELOGS = {"gateway": "CHANGELOG.md", **{client: f"clients/{client}/CHANGELOG.md" for client in CLIENTS}}
CHANGELOG_TITLES = {"gateway": "Gateway, admin console, chart and documentation",
                    "rust": "Rust client", "python": "Python client", "go": "Go client",
                    "java": "Java client", "c": "C and C++ client"}


def _value(match: re.Match) -> str:
    return ".".join(match.groups())


def declared(root: Path = ROOT) -> list[tuple[Declaration, Optional[str]]]:
    """Every declaration with the version it states (None when its pattern finds nothing)."""
    result = []
    for declaration in DECLARATIONS:
        path = root / declaration.file
        text = path.read_text(encoding="utf-8") if path.is_file() else ""
        match = re.search(declaration.pattern, text)
        result.append((declaration, _value(match) if match else None))
    return result


def client_versions(root: Path = ROOT) -> dict[str, Version]:
    """The version each client carries: what its first declaration (its manifest) states.

    ValueError when a client's declarations do not all state it, or it is not
    a release version, or it is later than the release (the gateway's own).
    """
    found = declared(root)
    result = {}
    for client in CLIENTS:
        own = [(d, value) for d, value in found if d.component == client]
        first = next((value for d, value in own
                      if not d.partial and d.file.startswith(f"clients/{client}/")), None)
        if first is None:
            raise ValueError(f"clients/{client}: no version declaration found in its manifest")
        version = scheme(first)
        for declaration, value in own:
            if value != declaration.expects(version):
                raise ValueError(f"{declaration.file}: declares {value}, not {declaration.expects(version)}"
                                 f" (the {client} client's version, {first})")
        result[client] = version
    return result


def release_version(root: Path = ROOT) -> Version:
    """The release's own version: what the release-wide declarations agree on."""
    found = [(d, value) for d, value in declared(root) if d.component not in CLIENTS]
    values = {value for d, value in found if not d.partial}
    if len(values) != 1 or None in values:
        raise ValueError("the declarations disagree:\n" + "\n".join(f"  {d.file}: {v}" for d, v in found))
    return scheme(next(iter(values)))


def client_changed_since(client: str, tag: str, root: Path = ROOT) -> Optional[bool]:
    """Whether clients/<client> differs from its state at `tag`; None when git cannot tell.

    A change to the client's CHANGELOG.md alone is not one: it is notes about
    a release, not part of what is published.
    """
    base = ["git", "-C", str(root)]
    try:
        if subprocess.run([*base, "rev-parse", "--verify", "--quiet", f"refs/tags/{tag}^{{commit}}"],
                          capture_output=True).returncode != 0:
            return None
        diff = subprocess.run(
            [*base, "diff", "--quiet", tag, "--", f"clients/{client}", f":(exclude)clients/{client}/CHANGELOG.md"],
            capture_output=True)
    except OSError:
        return None
    return diff.returncode == 1 if diff.returncode in (0, 1) else None


def newest_release_tag(root: Path = ROOT) -> Optional[str]:
    """The newest v<version> tag that is not a pre-release, or None."""
    try:
        listing = subprocess.run(["git", "-C", str(root), "tag", "--list", "v*"],
                                 capture_output=True, text=True, check=True).stdout.split()
    except (OSError, subprocess.CalledProcessError):
        return None
    tags = []
    for tag in listing:
        try:
            version = parse_tag(tag)
        except ValueError:
            continue
        if not version.prerelease:
            tags.append((version.sort_key(), tag))
    return max(tags)[1] if tags else None


def changed_clients(root: Path = ROOT) -> set[str]:
    """The clients that changed since the newest release tag (all of them when there is none)."""
    tag = newest_release_tag(root)
    if tag is None:
        return set(CLIENTS)
    return {client for client in CLIENTS if client_changed_since(client, tag, root) is not False}


def section(text: str, version: str) -> Optional[str]:
    """The body of a changelog's section for `version`, or None when missing or empty."""
    heading = re.compile(
        rf"^## (?:{re.escape(version)}|\[{re.escape(version)}\])(?: - \d{{4}}-\d{{2}}-\d{{2}})?[ \t]*$", re.M)
    match = heading.search(text)
    if not match:
        return None
    rest = text[match.end():]
    end = re.search(r"^## ", rest, re.M)
    body = (rest[: end.start()] if end else rest)
    # Link reference definitions at the end of the file are not notes.
    body = re.sub(r"(?m)^\[[^\]]+\]: \S+\s*$", "", body).strip()
    return body or None


def declaration_problems(version: Version, root: Path = ROOT) -> list[str]:
    """Every declaration that does not state the version its component carries."""
    found = []
    try:
        clients = client_versions(root)
    except ValueError as error:
        found.append(str(error))
        clients = {}
    for client, own in clients.items():
        if own.sort_key() > version.sort_key():
            found.append(f"the {client} client declares {own.text}, later than the release {version.text}")
    for declaration, value in declared(root):
        expected = clients.get(declaration.component, version) if declaration.component in CLIENTS else version
        if value is None:
            found.append(f"{declaration.file}: no version declaration matching {declaration.pattern!r}")
        elif value != declaration.expects(expected):
            found.append(f"{declaration.file}: declares {value}, not {declaration.expects(expected)}"
                         f" ({declaration.component})")
    return found


def problems(version: Version, root: Path = ROOT,
             changed_since: Optional[Callable[[str, str], Optional[bool]]] = None,
             strict: bool = False) -> list[str]:
    """Everything that stops `version` from being released from `root`.

    `changed_since(client, tag)` says whether a client differs from its state
    at a tag (None: unknown); with it, a client older than the release must
    be unchanged since the tag of the version it carries. `strict` makes
    "unknown" a problem too (the release's check has every tag).
    """
    found = declaration_problems(version, root)
    try:
        clients = client_versions(root)
    except ValueError:
        clients = {}
    for component, file in CHANGELOGS.items():
        wanted = clients[component].text if component in clients else version.text
        path = root / file
        if not path.is_file():
            found.append(f"{file} is missing")
        elif section(path.read_text(encoding="utf-8"), wanted) is None:
            found.append(f"{file} has no notes for {wanted} (a '## {wanted}' section)")
    if changed_since is not None:
        for client, own in clients.items():
            if own.text == version.text:
                continue
            changed = changed_since(client, f"v{own.text}")
            if changed is True:
                found.append(f"clients/{client} changed since v{own.text}, the version the {client} client"
                             f" carries: bump it to {version.text} (release.py bump)")
            elif changed is None and strict:
                found.append(f"cannot compare clients/{client} with v{own.text}, the version it carries:"
                             " is that tag fetched?")
    root_notes = (root / CHANGELOGS["gateway"])
    if root_notes.is_file():
        dated = re.search(rf"^## \[{re.escape(version.text)}\] - (\d{{4}}-\d{{2}}-\d{{2}})",
                          root_notes.read_text(encoding="utf-8"), re.M)
        if dated and dated[1][:7] != version.month_text:
            found.append(f"CHANGELOG.md dates {version.text} {dated[1]}, outside its month ({version.month_text})")
    return found


def outputs(version: Version, clients: Optional[dict[str, Version]] = None) -> dict[str, str]:
    """The workflow's outputs. `clients`: each client's version (default: all the release's)."""
    clients = clients or {client: version for client in CLIENTS}
    result = {
        "version": version.text,
        "prerelease": "true" if version.prerelease else "false",
        "month": version.month_text,
        "image_tags": " ".join(version.image_tags()),
    }
    for client, own in clients.items():
        result[f"{client}_version"] = own.text
        result[f"{client}_changed"] = "true" if own.text == version.text else "false"
    result["go_module_tag"] = f"clients/go/{clients['go'].go_module_version()}"
    result["python_version"] = clients["python"].python_version()
    return result


def notes(version: Version, root: Path = ROOT) -> str:
    clients = client_versions(root)
    parts = []
    for component, file in CHANGELOGS.items():
        carried = clients[component] if component in clients else version
        if carried.text != version.text:
            # The release does not publish this client: its version is already out.
            parts.append(f"## {CHANGELOG_TITLES[component]}\n\nNo changes in this release; the latest version"
                         f" is {carried.text}.")
            continue
        body = section((root / file).read_text(encoding="utf-8"), version.text)
        if body is None:
            raise ValueError(f"{file} has no notes for {version.text}")
        # A section's own headings (### Added, ### Breaking) sit below the
        # component's `##` title as they are.
        parts.append(f"## {CHANGELOG_TITLES[component]}\n\n{body}")
    return "\n\n".join(parts) + "\n"


def bump(new: Version, root: Path = ROOT, move_notes: bool = False,
         today: Optional[datetime.date] = None, clients: Optional[Iterable[str]] = None) -> list[str]:
    """Rewrite the declarations to `new`; return the files changed.

    The release-wide components always move; of the clients only `clients`
    (default: all of them), the others keep the version they carry.
    With `move_notes`, the changelog sections of the version replaced are
    renamed to `new`, the root changelog's dated `today` (default: today, UTC).
    """
    moving = set(CLIENTS if clients is None else clients)
    texts: dict[str, str] = {}
    old_versions: dict[str, set[str]] = {}
    for declaration in DECLARATIONS:
        text = texts.get(declaration.file)
        if text is None:
            text = (root / declaration.file).read_text(encoding="utf-8")
        match = re.search(declaration.pattern, text)
        if not match:
            raise ValueError(f"{declaration.file}: no version declaration matching {declaration.pattern!r}")
        texts[declaration.file] = text
        if declaration.component in CLIENTS and declaration.component not in moving:
            continue
        if not declaration.partial:
            old_versions.setdefault(declaration.component, set()).add(_value(match))
        values = declaration.expects(new).split(".") if match.re.groups > 1 else [declaration.expects(new)]
        if len(values) != match.re.groups:
            raise ValueError(f"{declaration.file}: {match.re.groups} groups, cannot write {new.text}")
        for index in range(match.re.groups, 0, -1):  # right to left: earlier spans stay valid
            start, end = match.span(index)
            text = text[:start] + values[index - 1] + text[end:]
        texts[declaration.file] = text
    if move_notes:
        # Only the sections of the untagged release being replaced move: the
        # gateway's, and those of the clients bumped in the same cycle, which
        # carry that same version. A client that carries an older version
        # keeps its published notes.
        gateway_olds = {value for name, values in old_versions.items() if name not in CLIENTS for value in values}
        if len(gateway_olds) != 1:
            raise ValueError("--move-notes needs the release-wide declarations to agree first: "
                             + ", ".join(sorted(gateway_olds)))
        (old,) = gateway_olds
        dated = today or datetime.datetime.now(datetime.timezone.utc).date()
        for component, file in CHANGELOGS.items():
            if component in CLIENTS and old_versions.get(component) != {old}:
                continue
            texts[file] = _move_notes(
                texts.get(file) or (root / file).read_text(encoding="utf-8"), old, new, dated)
    changed = []
    for file, text in texts.items():
        path = root / file
        if path.read_text(encoding="utf-8") != text:
            path.write_text(text, encoding="utf-8")
            changed.append(file)
    return changed


def _move_notes(text: str, old: str, new: Version, dated: datetime.date) -> str:
    escaped = re.escape(old)
    text = re.sub(rf"(?m)^## \[{escaped}\](?: - \d{{4}}-\d{{2}}-\d{{2}})?",
                  f"## [{new.text}] - {dated.isoformat()}", text)
    text = re.sub(rf"(?m)^## {escaped}(?= - |\s*$)", f"## {new.text}", text)
    text = re.sub(rf"(?m)^\[{escaped}\]: (\S*?){escaped}\s*$",
                  lambda m: f"[{new.text}]: {m[1]}{new.text}", text)
    return text


def current(root: Path = ROOT) -> str:
    """The release version the declarations state; ValueError when they disagree."""
    version = release_version(root)
    found = declaration_problems(version, root)
    if found:
        raise ValueError("the declarations disagree:\n" + "\n".join(f"  {line}" for line in found))
    return version.text


def _utc_today() -> datetime.date:
    return datetime.datetime.now(datetime.timezone.utc).date()


def main(argv: list[str], today: Callable[[], datetime.date] = _utc_today) -> int:
    usage = __doc__.split("\n\n")[1]
    try:
        if len(argv) == 2 and argv[0] == "check":
            version = parse_tag(argv[1])
            found = problems(version, changed_since=client_changed_since, strict=True)
            if found:
                print(f"{argv[1]} cannot be released:", *found, sep="\n  ", file=sys.stderr)
                return 1
            for key, value in outputs(version, client_versions()).items():
                print(f"{key}={value}")
        elif argv == ["current"]:
            version = scheme(current())
            found = problems(version)
            if found:
                print(f"{version.text}:", *found, sep="\n  ", file=sys.stderr)
                return 1
            print(version.text)
        elif len(argv) == 2 and argv[0] == "notes":
            print(notes(scheme(argv[1])), end="")
        elif argv and argv[0] == "bump" and len(argv) <= 4:
            rest = argv[1:]
            move = "--move-notes" in rest
            every = "--all-clients" in rest
            rest = [a for a in rest if a not in ("--move-notes", "--all-clients")]
            if len(rest) > 1:
                raise ValueError("bump takes one version")
            new = scheme(rest[0] if rest else for_date(today()))
            moving = None if every else changed_clients()
            print("clients moved: " + (", ".join(c for c in CLIENTS if moving is None or c in moving) or "none"))
            for file in bump(new, move_notes=move, today=today(), clients=moving):
                print(f"updated {file}")
        else:
            print(usage, file=sys.stderr)
            return 2
    except (ValueError, OSError) as error:
        print(error, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
