#!/usr/bin/env python3
"""Build screentra-player-client.sh installer from source files."""

from pathlib import Path
import base64
import re
import sys

# Map: heredoc marker -> source file path (relative to the player-client tree)
PLAYER_ROOT = Path(__file__).resolve().parents[1]
SECTIONS = {
    "PY_PREFLIGHT":           PLAYER_ROOT / "scripts/screentra-player-preflight.py",
    "PY_DISCOVERY":           PLAYER_ROOT / "scripts/screentra-discover.py",
    "PY":                     PLAYER_ROOT / "scripts/screentra-player-heartbeat.py",
    "PY_ADOPTION":            PLAYER_ROOT / "scripts/screentra-client-adoption.py",
    "PY_RENDERER":            PLAYER_ROOT / "scripts/screentra-player-renderer.py",
    "PY_GPU_HEALTH":          PLAYER_ROOT / "scripts/screentra-gpu-health.py",
    "PY_DETECT_FILE":         PLAYER_ROOT / "scripts/screentra-display-detect.py",
    "PY_DISPLAY_GOVERNANCE":  PLAYER_ROOT / "scripts/screentra-display-governance.py",
    "PY_ACTOR":               PLAYER_ROOT / "scripts/screentra-player-actor.py",
    "PY_WATCHDOG":            PLAYER_ROOT / "scripts/screentra-player-watchdog.py",
    "PY_PREFETCH":            PLAYER_ROOT / "scripts/screentra-player-prefetch.py",
    "PY_EMERGENCY":           PLAYER_ROOT / "scripts/screentra-player-emergency.py",
    "PY_DIAGNOSTICS":         PLAYER_ROOT / "scripts/screentra-player-diagnostics.py",
    "PY_UPDATER":             PLAYER_ROOT / "scripts/screentra-cast-client-updater.py",
    "PY_PRINTER":             PLAYER_ROOT / "scripts/screentra-client-printer.py",
    "PY_QL_RASTER":           PLAYER_ROOT / "scripts/screentra-ql-raster.py",
    "PY_TRANSCRIPTION_ADMISSION": PLAYER_ROOT / "scripts/screentra-stt-transcription-request-admission.py",
    "PY_ROLLBACK_ADMISSION": PLAYER_ROOT / "scripts/screentra-client-service-rollback-request-admission.py",
    "PY_STATUS_ADMISSION": PLAYER_ROOT / "scripts/screentra-client-service-status-request-admission.py",
    "PY_STATUS_REPORT_ADMISSION": PLAYER_ROOT / "scripts/screentra-client-status-report-admission.py",
    "SH_STATUS":              PLAYER_ROOT / "scripts/screentra-player-status.sh",
    "SH_KIOSK":               PLAYER_ROOT / "install/screentra-kiosk.sh",
    "PY_NOLAYOUT":            PLAYER_ROOT / "static/no-layout.html",
    "PY_CALIB":               PLAYER_ROOT / "static/touch-calibration.html",
    "EOF_UNIT":               PLAYER_ROOT / "static/screentra-cast-kiosk@.service",
}

TEMPLATE = PLAYER_ROOT / "install/player-client.sh"
OUTPUT  = PLAYER_ROOT / "static/install/player-client.sh"
MAX_SOURCE_FILE_BYTES = 8 * 1024 * 1024
MAX_TEMPLATE_BYTES = 16 * 1024 * 1024
RELEASE_VERSION_TOKEN = "__SCREENTRA_RELEASE_VERSION__"


def release_version() -> str:
    """The release the client is stamped with: the tag in release-tag.txt without its `v` (0.1.13-rc.3), so an RC
    bump needs no Cargo change.  Falls back to the Cargo package version when the tag file is absent."""
    tag_file = PLAYER_ROOT.parent / "release-tag.txt"
    if tag_file.is_file():
        tag = read_bounded_text(tag_file, 256).strip()
        if not re.fullmatch(r"v?\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?", tag):
            raise ValueError(f"release-tag.txt does not hold a version tag: {tag!r}")
        return tag[1:] if tag.startswith("v") else tag
    cargo_toml = PLAYER_ROOT.parent / "Cargo.toml"
    text = read_bounded_text(cargo_toml, MAX_SOURCE_FILE_BYTES)
    match = re.search(r"(?ms)^\[package\]\s.*?^version\s*=\s*\"([^\"]+)\"", text)
    if not match:
        raise ValueError(f"[package] version not found in {cargo_toml}")
    return match.group(1)


def read_bounded_text(path: Path, maximum: int) -> str:
    with path.open('rb') as source:
        data = source.read(maximum + 1)
    if len(data) > maximum:
        raise ValueError(f"source file exceeds {maximum} bytes: {path}")
    return data.decode()


def replace_section(text: str, marker: str, src: Path) -> str:
    """Replace heredoc section for marker with source file content."""
    search = f"<<'{marker}'"
    start = text.index(search) + len(search)  # after the <<'MARKER'
    end_marker = f"\n{marker}\n"
    end = text.index(end_marker, start)
    content = read_bounded_text(src, MAX_SOURCE_FILE_BYTES)
    # Preserve the \n that precedes the heredoc body (it's the end of the
    # opening line). Source file provides the body; end marker follows.
    return text[:start] + "\n" + content + text[end:]


def replace_offline_font_bundle(text: str) -> str:
    start_marker = "__OFFLINE_FONT_BUNDLE__"
    if start_marker not in text:
        raise ValueError("offline font bundle marker not found")
    assets = [
        (PLAYER_ROOT / "static/assets/fonts/berkshire-swash-400.woff2", "berkshire-swash-400.woff2"),
        (PLAYER_ROOT / "static/assets/fonts/butcherman-400.woff2", "butcherman-400.woff2"),
        (PLAYER_ROOT / "static/assets/fonts/creepster-400.woff2", "creepster-400.woff2"),
        (PLAYER_ROOT / "static/assets/fonts/nosifer-400.woff2", "nosifer-400.woff2"),
        (PLAYER_ROOT / "static/assets/fonts/festive-400.woff2", "festive-400.woff2"),
        (PLAYER_ROOT / "static/assets/fonts/pinyon-script-400.woff2", "pinyon-script-400.woff2"),
        (PLAYER_ROOT / "static/assets/fonts/mountains-of-christmas-400.woff2", "mountains-of-christmas-400.woff2"),
        (PLAYER_ROOT / "static/assets/fonts/mountains-of-christmas-700.woff2", "mountains-of-christmas-700.woff2"),
    ]
    lines = [
        'FONT_ASSET_DIR="$INSTALL_DIR/cache/assets/fonts"',
        'mkdir -p "$FONT_ASSET_DIR"',
    ]
    for source, filename in assets:
        if not source.is_file():
            raise ValueError(f"offline font asset missing: {source}")
        encoded = base64.b64encode(source.read_bytes()).decode("ascii")
        lines.extend([
            f'base64 -d > "$FONT_ASSET_DIR/{filename}" <<\'OFFLINE_FONT_{filename.replace(".", "_").replace("-", "_")}\'',
            encoded,
            f"OFFLINE_FONT_{filename.replace('.', '_').replace('-', '_')}",
            f"chmod 0644 \"$FONT_ASSET_DIR/{filename}\"",
        ])
    return text.replace(start_marker, "\n".join(lines), 1)


def render_installer() -> str:
    template = read_bounded_text(TEMPLATE, MAX_TEMPLATE_BYTES)
    for marker, src_path in SECTIONS.items():
        src = Path(src_path)
        if not src.exists():
            print(f"WARNING: {src} not found, skipping {marker}")
            continue
        try:
            template = replace_section(template, marker, src)
            if len(template.encode()) > MAX_TEMPLATE_BYTES:
                raise ValueError(f"generated installer exceeds {MAX_TEMPLATE_BYTES} bytes")
            print(f"  {marker} <- {src_path}")
        except ValueError as e:
            print(f"ERROR: marker '{marker}' not found in template: {e}")
            raise
    try:
        template = replace_offline_font_bundle(template)
    except (OSError, ValueError) as error:
        print(f"ERROR: offline font bundle: {error}")
        raise
    version = release_version()
    template = template.replace(RELEASE_VERSION_TOKEN, version)
    template = template.replace(
        "ap.add_argument('--version', default=os.environ.get('RIPLEY_CLIENT_VERSION', 'unknown'))",
        f"ap.add_argument('--version', default=os.environ.get('RIPLEY_CLIENT_VERSION', '{version}'))",
    )
    if RELEASE_VERSION_TOKEN in template:
        raise ValueError("release version placeholder remains in rendered installer")
    return template


def output_matches(rendered: str, output: Path) -> bool:
    if not output.is_file():
        return False
    with output.open('rb') as existing:
        return existing.read(len(rendered.encode()) + 1) == rendered.encode()


def main():
    deploy_server = None
    check_only = '--check' in sys.argv[1:]
    if '--deploy-server' in sys.argv[1:]:
        index = sys.argv.index('--deploy-server')
        if index + 1 >= len(sys.argv):
            print('ERROR: --deploy-server requires a destination')
            return 2
        deploy_server = Path(sys.argv[index + 1])
    if check_only and deploy_server:
        print('ERROR: --check cannot be combined with --deploy-server')
        return 2

    try:
        template = render_installer()
    except (OSError, UnicodeError, ValueError) as error:
        print(f"ERROR: {error}")
        return 1

    if check_only:
        if output_matches(template, OUTPUT):
            print(f"Verified {OUTPUT} is current")
            return 0
        print(f"ERROR: generated installer is stale: {OUTPUT}")
        return 1

    OUTPUT.parent.mkdir(parents=True, exist_ok=True)
    OUTPUT.write_text(template)
    print(f"\nWrote {OUTPUT} ({len(template)} bytes)")

    if deploy_server:
        dest = deploy_server / "static/install/player-client.sh"
        dest.write_text(template)
        print(f"Deployed to {dest}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
