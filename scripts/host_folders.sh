#!/bin/sh
set -eu

mode="${1:-}"
token="${2:-}"
fallback="${3:-}"

if [ -z "$mode" ] || [ -z "$token" ] || [ -z "$fallback" ]; then
  printf 'Usage: %s <resolve|open> <XDG_TOKEN> <FallbackName>\n' "$0" >&2
  exit 2
fi

resolve_dir() {
  dir=""
  if command -v xdg-user-dir >/dev/null 2>&1; then
    dir="$(xdg-user-dir "$token" 2>/dev/null || true)"
  fi
  config_file="${XDG_CONFIG_HOME:-$HOME/.config}/user-dirs.dirs"
  if [ -z "$dir" ] && [ -f "$config_file" ]; then
    line="$(grep -E "^[[:space:]]*XDG_${token}_DIR=" "$config_file" | tail -n 1 || true)"
    if [ -n "$line" ]; then
      val="${line#*=}"
      val="$(printf '%s' "$val" | tr -d '\r' | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//')"
      val="${val%\"}"
      val="${val#\"}"
      sub="${val#\$HOME}"
      if [ "$sub" != "$val" ]; then
        dir="$HOME$sub"
      else
        sub="${val#\$\{HOME\}}"
        if [ "$sub" != "$val" ]; then
          dir="$HOME$sub"
        else
          dir="$val"
        fi
      fi
    fi
  fi
  if [ -z "$dir" ]; then
    dir="$HOME/$fallback"
  fi
  printf '%s\n' "$dir"
}

dir="$(resolve_dir)"

case "$mode" in
  resolve)
    printf '%s\n' "$dir"
    ;;
  open)
    if [ ! -d "$dir" ]; then
      parent="$(dirname "$dir")"
      if [ "$parent" = "$HOME" ]; then
        mkdir -p "$dir" 2>/dev/null || true
      fi
      if [ ! -d "$dir" ]; then
        if [ -d "$HOME" ]; then
          dir="$HOME"
        else
          printf 'FOLDER_MISSING:%s\n' "$dir" >&2
          exit 1
        fi
      fi
    fi
    err_msg=""
    if command -v gio >/dev/null 2>&1; then
      if err_msg="$(gio open "$dir" </dev/null 2>&1 >/dev/null)"; then
        exit 0
      fi
    fi
    if command -v xdg-open >/dev/null 2>&1; then
      nohup xdg-open "$dir" </dev/null >/dev/null 2>&1 &
      exit 0
    fi
    if [ -n "$err_msg" ]; then
      printf '%s\n' "$err_msg" >&2
      exit 1
    fi
    printf 'LAUNCHER_MISSING\n' >&2
    exit 127
    ;;
  *)
    printf 'Unknown mode: %s\n' "$mode" >&2
    exit 2
    ;;
esac
