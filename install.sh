#!/usr/bin/env bash
set -euo pipefail

REPO_URL="${CW_REPO_URL:-https://github.com/Zebraine/aes-coursework-cli.git}"
REPO_REF="${CW_REPO_REF:-main}"
SKILL_DIR="${CW_SKILL_DIR:-$HOME/.agents/skills/cw-cli}"
INSTALL_SKILL=1
USE_LOCKED=1

usage() {
  cat <<'EOF'
Usage: install.sh [OPTIONS]

Install the `cw` CLI (and optionally its Agent SKILL.md for Orca / Codex / Claude).

Options:
  --ref <branch|tag>   Git ref to install when running outside a local checkout (default: main)
  --skill-dir <path>   Destination directory for SKILL.md (default: ~/.agents/skills/cw-cli)
  --no-skill           Skip installing SKILL.md
  --no-locked          Do not pass --locked to cargo install
  -h, --help           Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --ref)
      [[ $# -ge 2 ]] || { echo "Error: --ref requires a value" >&2; exit 1; }
      REPO_REF="$2"
      shift 2
      ;;
    --skill-dir)
      [[ $# -ge 2 ]] || { echo "Error: --skill-dir requires a value" >&2; exit 1; }
      SKILL_DIR="$2"
      shift 2
      ;;
    --no-skill)
      INSTALL_SKILL=0
      shift
      ;;
    --no-locked)
      USE_LOCKED=0
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Error: unknown option: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

need_cmd() {
  if ! command -v "$1" >/dev/null 2>&1; then
    echo "Error: required command '$1' not found in PATH." >&2
    return 1
  fi
}

if ! need_cmd cargo; then
  echo "Install Rust (edition 2024 / stable) first: https://rustup.rs" >&2
  exit 1
fi
need_cmd git || exit 1

if ! command -v cc >/dev/null 2>&1 && ! command -v gcc >/dev/null 2>&1 && ! command -v clang >/dev/null 2>&1; then
  echo "Warning: no C compiler (cc/gcc/clang) detected; building aws-lc-sys may require one." >&2
fi

SCRIPT_DIR=""
if [[ -n "${BASH_SOURCE[0]:-}" ]] && [[ -f "${BASH_SOURCE[0]}" ]]; then
  SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
fi

TEMP_DIR=""
cleanup() {
  if [[ -n "$TEMP_DIR" && -d "$TEMP_DIR" ]]; then
    rm -rf "$TEMP_DIR"
  fi
}
trap cleanup EXIT

SOURCE_DIR=""
if [[ -n "$SCRIPT_DIR" && -f "$SCRIPT_DIR/Cargo.toml" && -f "$SCRIPT_DIR/src/main.rs" ]]; then
  SOURCE_DIR="$SCRIPT_DIR"
  echo "==> Installing cw from local checkout: $SOURCE_DIR"
else
  TEMP_DIR="$(mktemp -d)"
  echo "==> Cloning $REPO_URL (ref: $REPO_REF)..."
  git clone --depth 1 --branch "$REPO_REF" "$REPO_URL" "$TEMP_DIR/src"
  SOURCE_DIR="$TEMP_DIR/src"
fi

CARGO_ARGS=(install --path "$SOURCE_DIR" --force)
if [[ "$USE_LOCKED" -eq 1 && -f "$SOURCE_DIR/Cargo.lock" ]]; then
  CARGO_ARGS+=(--locked)
fi

echo "==> Building and installing cw..."
cargo "${CARGO_ARGS[@]}"

if [[ "$INSTALL_SKILL" -eq 1 && -f "$SOURCE_DIR/SKILL.md" ]]; then
  mkdir -p "$SKILL_DIR"
  cp "$SOURCE_DIR/SKILL.md" "$SKILL_DIR/SKILL.md"
  echo "==> Installed Agent Skill to: $SKILL_DIR/SKILL.md"
fi

CARGO_BIN="${CARGO_HOME:-$HOME/.cargo}/bin"
CW_BIN="$CARGO_BIN/cw"

echo ""
if [[ -x "$CW_BIN" ]]; then
  echo "==> Installed successfully: $("$CW_BIN" --version)"
else
  echo "==> Installed successfully."
fi

case ":$PATH:" in
  *":$CARGO_BIN:"*)
    ;;
  *)
    echo ""
    echo "Note: $CARGO_BIN is not currently in your PATH. Add this to your shell rc:"
    echo "  export PATH=\"$CARGO_BIN:\$PATH\""
    ;;
esac

echo ""
echo "Next steps:"
echo "  cw login --url https://courseworks.example.edu --email student@example.edu"
echo "  cw whoami"
echo "  cw mirror --dir ./course-review"
