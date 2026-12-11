#!/usr/bin/env bash
set -euo pipefail

BIN_DIR="${XDG_BIN_HOME:-$HOME/.local/bin}"
TARGET_BIN="$BIN_DIR/agyx"

LINK_MODE=0
FORCE=0
UNINSTALL=0
SKIP_DOCTOR=0
SKIP_CLIPBOARD_DEPS="${AGYX_SKIP_CLIPBOARD_DEPS:-0}"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --link) LINK_MODE=1; shift ;;
    --force) FORCE=1; shift ;;
    --uninstall) UNINSTALL=1; shift ;;
    --no-doctor) SKIP_DOCTOR=1; shift ;;
    --no-clipboard-deps) SKIP_CLIPBOARD_DEPS=1; shift ;;
    -h|--help)
      cat <<EOF
Usage:
  ./install.sh [--link] [--force] [--uninstall] [--no-doctor] [--no-clipboard-deps]

Builds the Rust release binary from this repository and installs it to ~/.local/bin/agyx
(copies by default; pass --link to symlink instead).

Options:
  --link               Symlink ~/.local/bin/agyx to target/release/agyx instead of copying
  --force              Replace an existing non-symlink file at ~/.local/bin/agyx when using --link
  --uninstall          Remove the installed ~/.local/bin/agyx binary or symlink
  --no-doctor          Skip running \`agyx --doctor\` after installation
  --no-clipboard-deps  Skip installing wl-clipboard / xclip on Linux
  -h, --help           Show this help message
EOF
      exit 0
      ;;
    *)
      printf 'Unknown option: %s\n' "$1" >&2
      exit 1
      ;;
  esac
done

if [[ "$UNINSTALL" -eq 1 ]]; then
  if [[ -L "$TARGET_BIN" ]]; then
    rm -f "$TARGET_BIN"
    printf 'Removed symlink: %s\n' "$TARGET_BIN"
  elif [[ -f "$TARGET_BIN" ]]; then
    rm -f "$TARGET_BIN"
    printf 'Removed binary: %s\n' "$TARGET_BIN"
  elif [[ -e "$TARGET_BIN" ]]; then
    printf 'Refusing to remove non-file entry at %s (remove manually if desired)\n' "$TARGET_BIN" >&2
    exit 1
  else
    printf 'No installed agyx binary or symlink found at %s.\n' "$TARGET_BIN"
  fi
  exit 0
fi

if ! command -v cargo >/dev/null 2>&1; then
  printf 'Error: cargo (Rust >= 1.85) is required to build agyx.\n' >&2
  exit 1
fi

run_privileged() {
  if [[ "${EUID:-$(id -u)}" -eq 0 ]]; then
    "$@"
    return $?
  fi
  if command -v sudo >/dev/null 2>&1; then
    if sudo -n true 2>/dev/null; then
      sudo -n "$@"
      return $?
    fi
    if [[ -r /dev/tty && -w /dev/tty ]]; then
      sudo "$@" < /dev/tty
      return $?
    fi
    return 126
  fi
  if command -v doas >/dev/null 2>&1 && [[ -r /dev/tty && -w /dev/tty ]]; then
    doas "$@" < /dev/tty
    return $?
  fi
  return 126
}

ensure_linux_clipboard_deps() {
  if [[ "$SKIP_CLIPBOARD_DEPS" == "1" ]]; then
    return 0
  fi
  if [[ "$(uname -s)" != "Linux" ]]; then
    return 0
  fi
  if [[ -n "${WSL_DISTRO_NAME:-}" ]] && command -v powershell.exe >/dev/null 2>&1; then
    return 0
  fi

  local pkg=""
  if [[ -n "${WAYLAND_DISPLAY:-}" || "${XDG_SESSION_TYPE:-}" == "wayland" ]]; then
    if command -v wl-paste >/dev/null 2>&1 && command -v wl-copy >/dev/null 2>&1; then
      return 0
    fi
    pkg="wl-clipboard"
  else
    if command -v xclip >/dev/null 2>&1; then
      return 0
    fi
    pkg="xclip"
  fi

  local -a cmd=()
  local pre_apt=0
  if command -v dnf >/dev/null 2>&1; then
    cmd=(dnf install -y "$pkg")
  elif command -v apt-get >/dev/null 2>&1; then
    pre_apt=1
    cmd=(apt-get install -y "$pkg")
  elif command -v pacman >/dev/null 2>&1; then
    cmd=(pacman -Sy --noconfirm --needed "$pkg")
  elif command -v zypper >/dev/null 2>&1; then
    cmd=(zypper --non-interactive install "$pkg")
  elif command -v apk >/dev/null 2>&1; then
    cmd=(apk add --no-cache "$pkg")
  elif command -v xbps-install >/dev/null 2>&1; then
    cmd=(xbps-install -Sy "$pkg")
  else
    printf 'Note: %s is not installed and no supported package manager was detected. Install %s manually for clipboard image paste.\n' "$pkg" "$pkg"
    return 0
  fi

  printf 'Installing %s for clipboard image paste (%s)...\n' "$pkg" "${cmd[0]}"
  if [[ "$pre_apt" -eq 1 ]]; then
    if ! run_privileged apt-get update -qq; then
      printf 'Note: skipped automatic %s install (sudo unavailable or cancelled). Install manually: sudo apt-get install -y %s\n' "$pkg" "$pkg"
      return 0
    fi
  fi
  if ! run_privileged "${cmd[@]}"; then
    printf 'Note: skipped automatic %s install (sudo unavailable or cancelled). Install manually: sudo %s\n' "$pkg" "${cmd[*]}"
  fi
  return 0
}

install_copy() {
  local bin_file="$1"
  mkdir -p "$BIN_DIR"
  if [[ -d "$TARGET_BIN" && ! -L "$TARGET_BIN" ]]; then
    printf 'Error: %s is a directory.\n' "$TARGET_BIN" >&2
    exit 1
  fi
  local tmp_file
  tmp_file="$(mktemp "$BIN_DIR/.agyx.XXXXXX")"
  if ! cp "$bin_file" "$tmp_file" || ! chmod 0755 "$tmp_file" || ! mv -f "$tmp_file" "$TARGET_BIN"; then
    rm -f "$tmp_file"
    printf 'Error: failed to copy %s to %s\n' "$bin_file" "$TARGET_BIN" >&2
    exit 1
  fi
  printf 'Installed %s (copied from %s)\n' "$TARGET_BIN" "$bin_file"
}

install_link() {
  local bin_file="$1"
  mkdir -p "$BIN_DIR"
  if [[ -d "$TARGET_BIN" && ! -L "$TARGET_BIN" ]]; then
    printf 'Error: %s is a directory.\n' "$TARGET_BIN" >&2
    exit 1
  fi
  chmod +x "$bin_file"
  if [[ -L "$TARGET_BIN" ]]; then
    ln -sfn "$bin_file" "$TARGET_BIN"
  elif [[ -e "$TARGET_BIN" ]]; then
    if [[ "$FORCE" -eq 1 ]]; then
      rm -f "$TARGET_BIN"
      ln -s "$bin_file" "$TARGET_BIN"
    else
      printf 'Error: %s already exists and is not a symlink. Re-run with --force to replace it.\n' "$TARGET_BIN" >&2
      exit 1
    fi
  else
    ln -s "$bin_file" "$TARGET_BIN"
  fi
  printf 'Linked %s -> %s\n' "$TARGET_BIN" "$bin_file"
}

ROOT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
if [[ ! -f "$ROOT_DIR/Cargo.toml" ]]; then
  printf 'Error: Cargo.toml not found under %s\n' "$ROOT_DIR" >&2
  exit 1
fi

printf 'Building agyx release binary from %s...\n' "$ROOT_DIR"
(cd "$ROOT_DIR" && cargo build --release --locked)
if [[ "$LINK_MODE" -eq 1 ]]; then
  install_link "$ROOT_DIR/target/release/agyx"
else
  install_copy "$ROOT_DIR/target/release/agyx"
fi
ensure_linux_clipboard_deps

case ":$PATH:" in
  *":$BIN_DIR:"*) ;;
  *)
    printf '\nAdd %s to your PATH if `agyx` is not found in a new shell:\n' "$BIN_DIR"
    printf '  export PATH="%s:$PATH"\n' "$BIN_DIR"
    ;;
esac

if [[ "$SKIP_DOCTOR" -eq 0 ]]; then
  printf '\nRunning environment check (agyx --doctor)...\n'
  if ! "$TARGET_BIN" --doctor; then
    printf '\nInstalled %s, but agy was not detected or needs login. Fix the check above and run `agyx --doctor`.\n' "$TARGET_BIN" >&2
    exit 1
  fi
fi

printf '\nReady! Run `agyx` inside any project directory.\n'
