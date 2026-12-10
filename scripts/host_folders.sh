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
    line="$(grep -E "^XDG_${token}_DIR=" "$config_file" | tail -n 1 || true)"
    if [ -n "$line" ]; then
      val="${line#*=}"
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
          printf 'Folder does not exist: %s\n' "$dir" >&2
          exit 1
        fi
      fi
    fi
    if command -v xdg-open >/dev/null 2>&1; then
      if xdg-open "$dir" </dev/null >/dev/null 2>&1; then
        exit 0
      fi
    fi
    if command -v gio >/dev/null 2>&1; then
      if gio open "$dir" </dev/null >/dev/null 2>&1; then
        exit 0
      fi
      exit 1
    fi
    printf 'Neither xdg-open nor gio was found\n' >&2
    exit 1
    ;;
  *)
    printf 'Unknown mode: %s\n' "$mode" >&2
    exit 2
    ;;
esac
