#!/bin/sh
# Cryochamber CLI installer (macOS & Linux)
# Installs prebuilt `cryo`, `cryohub`, and `cryo-agent` binaries
# with SHA-256 verification. No Rust or Node.js toolchain required.
#
# Usage:
#   curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 -LsSf https://giggleliu.github.io/cryochamber/install.sh | sh
#   curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 -LsSf https://giggleliu.github.io/cryochamber/install.sh | sh -s -- --version v0.4.1
#
# Environment overrides:
#   CRYO_VERSION          Version tag to install (default: latest release)
#   CRYO_INSTALL_DIR      Destination directory (default: $HOME/.local/bin)
#   CRYO_REPO             GitHub repo slug (default: GiggleLiu/cryochamber)
#   CRYO_RELEASE_BASE_URL Override download base URL (HTTPS required, except loopback)

set -eu

# Wrap the entire installer transaction in `main()` and invoke it inside a
# compound `{ main "$@"; }` command at EOF so ANY truncated streamed download
# (`curl ... | sh`), even ending right after `main`, fails POSIX shell parsing
# before executing a single command (Round 59 P3-3, Round 68 P3-1).
main() {

REPO="${CRYO_REPO:-GiggleLiu/cryochamber}"
VERSION="${CRYO_VERSION:-}"
INSTALL_DIR="${CRYO_INSTALL_DIR:-}"
BASE_URL="${CRYO_RELEASE_BASE_URL:-}"
BINARIES="cryo cryohub cryo-agent"

usage() {
  cat <<'EOF'
Cryochamber installer (macOS & Linux)

Usage:
  install.sh [--version <vX.Y.Z>] [--dir <path>]

Options:
  --version <ver>  Install a specific release tag (e.g. v0.4.1)
  --dir <path>     Install binaries into <path> (default: ~/.local/bin)
  -h, --help       Show this help text
EOF
}

say() {
  printf '%s\n' "$*" || true
}

err() {
  printf 'error: %s\n' "$*" >&2 || true
  exit 1
}

need_cmd() {
  if ! command -v "$1" >/dev/null 2>&1; then
    err "required command '$1' was not found on PATH"
  fi
}

is_valid_port() {
  case "$1" in
    ''|*[!0-9]*|0*)
      return 1
      ;;
  esac
  if [ "${#1}" -gt 5 ]; then
    return 1
  fi
  [ "$1" -ge 1 ] && [ "$1" -le 65535 ]
}

is_loopback_http_url() {
  case "$1" in
    http://*)
      ;;
    *)
      return 1
      ;;
  esac
  rest="${1#http://}"
  authority="${rest%%/*}"
  case "$authority" in
    ''|*@*|*\?*|*\#*|*\\*|*[[:space:]]*)
      return 1
      ;;
  esac
  case "$authority" in
    127.0.0.1|localhost|\[::1\])
      return 0
      ;;
    127.0.0.1:*)
      is_valid_port "${authority#127.0.0.1:}"
      return $?
      ;;
    localhost:*)
      is_valid_port "${authority#localhost:}"
      return $?
      ;;
    \[::1\]:*)
      is_valid_port "${authority#\[::1\]:}"
      return $?
      ;;
    *)
      return 1
      ;;
  esac
}

sanitize_url() {
  _raw="$1"
  _raw="${_raw%%#*}"
  _raw="${_raw%%\?*}"
  case "$_raw" in
    *://*)
      _scheme="${_raw%%://*}"
      _rest="${_raw#*://}"
      case "$_scheme" in
        *@*) _scheme="${_scheme##*@}" ;;
      esac
      ;;
    *)
      _scheme=""
      _rest="$_raw"
      ;;
  esac
  _auth="${_rest%%/*}"
  case "$_auth" in
    *@*) _auth="${_auth##*@}" ;;
  esac
  if [ -n "$_scheme" ]; then
    printf '%s://%s' "$_scheme" "$_auth"
  else
    printf '%s' "$_auth"
  fi
}

validate_https_only_url() {
  untrusted="${2:-0}"
  case "$1" in
    https://*)
      return 0
      ;;
    *)
      if [ "$untrusted" -eq 1 ]; then
        err "refusing non-HTTPS redirect target"
      fi
      err "refusing insecure download URL '$(sanitize_url "$1")' (HTTPS is required)"
      ;;
  esac
}

validate_download_url() {
  case "$1" in
    https://*)
      return 0
      ;;
    *)
      if is_loopback_http_url "$1"; then
        return 0
      fi
      err "refusing insecure download URL '$(sanitize_url "$1")' (HTTPS is required for remote downloads)"
      ;;
  esac
}

shell_quote() {
  printf "'%s'" "$(printf '%s' "$1" | sed "s/'/'\\\\''/g")"
}

is_gnu_wget() {
  command -v wget >/dev/null 2>&1 || return 1
  wget --version 2>/dev/null | head -n 1 | grep -q 'GNU Wget'
}

extract_location_url() {
  awk '
    tolower($1) == "location:" && NF >= 2 {
      url = $2
      sub(/\r$/, "", url)
      print url
      exit
    }
  ' "$1"
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --version)
      [ "$#" -ge 2 ] || err "--version requires a value"
      [ -n "$2" ] || err "--version requires a non-empty version tag"
      VERSION="$2"
      shift 2
      ;;
    --dir)
      [ "$#" -ge 2 ] || err "--dir requires a value"
      [ -n "$2" ] || err "--dir requires a non-empty path"
      INSTALL_DIR="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      err "unknown argument: $1 (run with --help for usage)"
      ;;
  esac
done

if [ -z "$INSTALL_DIR" ]; then
  if [ -z "${HOME:-}" ]; then
    err "HOME is not set; specify an install directory with --dir <path> or CRYO_INSTALL_DIR"
  fi
  INSTALL_DIR="${HOME}/.local/bin"
fi

NL='
'
case "$INSTALL_DIR" in
  *"$NL"*)
    err "refusing install directory containing a newline character"
    ;;
  *:*)
    err "refusing install directory containing ':' (cannot be safely represented in POSIX PATH)"
    ;;
esac

detect_target() {
  os="$(uname -s)"
  arch="$(uname -m)"

  case "$os" in
    Linux)  os_part="unknown-linux-musl" ;;
    Darwin) os_part="apple-darwin" ;;
    *)
      err "unsupported operating system '$os' (Cryochamber supports macOS and Linux)"
      ;;
  esac

  case "$arch" in
    x86_64|amd64)  arch_part="x86_64" ;;
    aarch64|arm64) arch_part="aarch64" ;;
    *)
      err "unsupported architecture '$arch' (install from source with: cargo install cryochamber)"
      ;;
  esac

  printf '%s-%s\n' "$arch_part" "$os_part"
}

wget_download_https() {
  cur_url="$1"
  dest="$2"
  hop=0
  hdr_file="${WORK_DIR}/wget-headers.txt"
  while [ "$hop" -lt 6 ]; do
    validate_https_only_url "$cur_url"
    if wget --no-config --secure-protocol=TLSv1_2 --https-only --max-redirect=0 \
      -S -O "$dest" "$cur_url" 2>"$hdr_file"; then
      rm -f "$hdr_file"
      return 0
    fi
    next_url="$(extract_location_url "$hdr_file")"
    rm -f "$hdr_file"
    if [ -z "$next_url" ]; then
      return 1
    fi
    case "$next_url" in
      https://*)
        cur_url="$next_url"
        ;;
      *)
        err "refusing non-HTTPS redirect target"
        ;;
    esac
    hop=$((hop + 1))
  done
  err "too many HTTPS redirects while downloading '$(sanitize_url "$1")'"
}

download_file() {
  url="$1"
  dest="$2"
  validate_download_url "$url"
  err_file="${WORK_DIR}/dl-err.txt"
  if command -v curl >/dev/null 2>&1; then
    if is_loopback_http_url "$url"; then
      if curl -q -g -fsSL --noproxy '*' --proto '=http' --max-redirs 0 "$url" -o "$dest" 2>"$err_file"; then
        rm -f "$err_file"
        return 0
      fi
      rm -f "$err_file"
      return 1
    else
      if curl -q -g -fsSL --proto '=https' --proto-redir '=https' --tlsv1.2 \
        --retry 3 --retry-delay 1 "$url" -o "$dest" 2>"$err_file"; then
        rm -f "$err_file"
        return 0
      fi
      rm -f "$err_file"
      return 1
    fi
  elif is_gnu_wget; then
    if is_loopback_http_url "$url"; then
      if wget --no-config --no-proxy --max-redirect=0 -qO "$dest" "$url" 2>"$err_file"; then
        rm -f "$err_file"
        return 0
      fi
      rm -f "$err_file"
      return 1
    else
      wget_download_https "$url" "$dest"
    fi
  else
    err "curl (or GNU wget with TLS certificate verification) is required to download Cryochamber safely"
  fi
}

is_valid_semver_ident_list() {
  _list="$1"
  [ -n "$_list" ] || return 1
  case "$_list" in
    .*|*.) return 1 ;;
    *..*) return 1 ;;
    *[!A-Za-z0-9.-]*) return 1 ;;
  esac
  return 0
}

is_valid_semver_prerelease() {
  _pre_list="$1"
  is_valid_semver_ident_list "$_pre_list" || return 1
  _rem="$_pre_list"
  while :; do
    case "$_rem" in
      *.*)
        _seg="${_rem%%.*}"
        _rem="${_rem#*.}"
        ;;
      *)
        _seg="$_rem"
        _rem=""
        ;;
    esac
    case "$_seg" in
      *[!0-9]*) ;;
      0[0-9]*) return 1 ;;
    esac
    [ -n "$_rem" ] || break
  done
  return 0
}

is_valid_semver_tag() {
  _cand="$1"
  case "$_cand" in
    v*) _ver="${_cand#v}" ;;
    *) return 1 ;;
  esac
  _build=""
  case "$_ver" in
    *+*)
      _build="${_ver#*+}"
      _ver="${_ver%%+*}"
      is_valid_semver_ident_list "$_build" || return 1
      ;;
  esac
  _pre=""
  case "$_ver" in
    *-*)
      _pre="${_ver#*-}"
      _ver="${_ver%%-*}"
      is_valid_semver_prerelease "$_pre" || return 1
      ;;
  esac
  case "$_ver" in
    *.*.*) ;;
    *) return 1 ;;
  esac
  _major="${_ver%%.*}"
  _rest="${_ver#*.}"
  _minor="${_rest%%.*}"
  _patch="${_rest#*.}"
  case "$_patch" in
    *.*) return 1 ;;
  esac
  for _part in "$_major" "$_minor" "$_patch"; do
    case "$_part" in
      ''|*[!0-9]*|0[0-9]*) return 1 ;;
    esac
  done
  return 0
}

normalize_tag() {
  raw="$1"
  untrusted="${2:-0}"
  case "$raw" in
    v*) tag="$raw" ;;
    *)  tag="v${raw}" ;;
  esac
  if is_valid_semver_tag "$tag"; then
    printf '%s\n' "$tag"
    return 0
  fi
  if [ "$untrusted" -eq 1 ]; then
    err "resolved latest-release URL did not contain a valid version tag"
  fi
  err "invalid version tag '$raw' (expected e.g. v0.4.1)"
}

resolve_latest_tag() {
  latest_url="https://github.com/${REPO}/releases/latest"
  if command -v curl >/dev/null 2>&1; then
    err_file="${WORK_DIR}/latest-err.txt"
    final_url="$(curl -q -g -fsSL --proto '=https' --proto-redir '=https' --tlsv1.2 \
      -o /dev/null -w '%{url_effective}' "$latest_url" 2>"$err_file")" || {
      rm -f "$err_file"
      err "failed to resolve latest release from $(sanitize_url "$latest_url")"
    }
    rm -f "$err_file"
  elif is_gnu_wget; then
    hdr_file="${WORK_DIR}/latest-headers.txt"
    wget --no-config --secure-protocol=TLSv1_2 --https-only --max-redirect=0 \
      -S -O /dev/null "$latest_url" 2>"$hdr_file" || true
    final_url="$(extract_location_url "$hdr_file")"
    rm -f "$hdr_file"
    if [ -z "$final_url" ]; then
      err "failed to resolve latest release from $(sanitize_url "$latest_url")"
    fi
    validate_https_only_url "$final_url" 1
  else
    err "curl (or GNU wget with TLS certificate verification) is required to resolve the latest release"
  fi

  validate_https_only_url "$final_url" 1
  clean_final="${final_url%%#*}"
  clean_final="${clean_final%%\?*}"
  clean_final="${clean_final%/}"
  case "$clean_final" in
    https://*/releases/tag/*)
      raw_tag="${clean_final#*/releases/tag/}"
      case "$raw_tag" in
        ''|*/*)
          err "unexpected latest-release redirect target from $(sanitize_url "$latest_url")"
          ;;
      esac
      ;;
    *)
      err "unexpected latest-release redirect target from $(sanitize_url "$latest_url")"
      ;;
  esac
  normalize_tag "$raw_tag" 1
}

is_valid_sha256() {
  case "$1" in
    [0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f])
      return 0
      ;;
    *)
      return 1
      ;;
  esac
}

sha256_file() {
  _sf_file="$1"
  _sf_out=""
  _sf_digest=""
  if command -v sha256sum >/dev/null 2>&1; then
    _sf_out="$(sha256sum -- "$_sf_file")" || return 1
    # GNU sha256sum prefixes escaped filenames (containing `\` or newline)
    # with a leading `\` before the hex digest (Round 35 P3-4).
    _sf_digest="$(printf '%s\n' "$_sf_out" | awk 'NR==1 { d = $1; sub(/^\\/, "", d); print d }' | tr 'A-F' 'a-f')"
  elif command -v shasum >/dev/null 2>&1; then
    _sf_out="$(shasum -a 256 -- "$_sf_file")" || return 1
    _sf_digest="$(printf '%s\n' "$_sf_out" | awk 'NR==1 { d = $1; sub(/^\\/, "", d); print d }' | tr 'A-F' 'a-f')"
  elif command -v openssl >/dev/null 2>&1; then
    _sf_out="$(openssl dgst -sha256 "$_sf_file")" || return 1
    _sf_digest="$(printf '%s\n' "$_sf_out" | awk 'NR==1 { print $NF }' | tr 'A-F' 'a-f')"
  else
    return 1
  fi
  is_valid_sha256 "$_sf_digest" || return 1
  printf '%s\n' "$_sf_digest"
}

file_inode() {
  _fi_out="$(ls -id -- "$1" 2>/dev/null | awk 'NR==1 { print $1 }')" || return 1
  case "$_fi_out" in
    ''|*[!0-9]*) return 1 ;;
  esac
  printf '%s' "$_fi_out"
}

# Duplicate symlink `src` to absent `dst` preserving exact raw target bytes
# (including any trailing newlines, without shell command-substitution
# stripping) and refusing existing files or directories (Round 33 P3-2).
copy_symlink_exact() {
  _cse_src="$1"
  _cse_dst="$2"
  if command -v perl >/dev/null 2>&1; then
    perl -e 'my $t = readlink($ARGV[0]); defined($t) or exit 1; symlink($t, $ARGV[1]) or exit 1' \
      -- "$_cse_src" "$_cse_dst" 2>/dev/null
    return $?
  elif command -v python3 >/dev/null 2>&1; then
    python3 -c 'import os, sys; os.symlink(os.readlink(sys.argv[1]), sys.argv[2])' \
      "$_cse_src" "$_cse_dst" 2>/dev/null
    return $?
  elif command -v readlink >/dev/null 2>&1; then
    _cse_raw="$(readlink -- "$_cse_src" 2>/dev/null && printf x)" || return 1
    case "$_cse_raw" in
      *"$NL"x) _cse_tgt="${_cse_raw%"${NL}x"}" ;;
      *x)      _cse_tgt="${_cse_raw%x}" ;;
      *)       return 1 ;;
    esac
    atomic_symlink_exact "$_cse_tgt" "$_cse_dst"
    return $?
  fi
  return 1
}

# Compare two symlinks by exact raw target bytes (including trailing newlines)
# without ever calling open(2) (Round 33 P3-2).
same_symlink_target() {
  _sst_a="$1"
  _sst_b="$2"
  if command -v perl >/dev/null 2>&1; then
    perl -e 'my $a = readlink($ARGV[0]); my $b = readlink($ARGV[1]); exit((defined($a) && defined($b) && $a eq $b) ? 0 : 1)' \
      -- "$_sst_a" "$_sst_b" 2>/dev/null
    return $?
  elif command -v python3 >/dev/null 2>&1; then
    python3 -c 'import os, sys; sys.exit(0 if os.readlink(sys.argv[1]) == os.readlink(sys.argv[2]) else 1)' \
      "$_sst_a" "$_sst_b" 2>/dev/null
    return $?
  elif command -v readlink >/dev/null 2>&1; then
    _sst_ra="$(readlink -- "$_sst_a" 2>/dev/null && printf x)" || return 1
    _sst_rb="$(readlink -- "$_sst_b" 2>/dev/null && printf x)" || return 1
    [ "$_sst_ra" = "$_sst_rb" ]
    return $?
  fi
  return 1
}

EXACT_REPLACE_MODE=""
ATOMIC_LINK_MODE=""
ATOMIC_EXCHANGE_MODE=""
probe_exact_replace_mode() {
  _pr_base="$1"
  _pr_dir="${_pr_base}/probe-dir"
  _pr_src="${_pr_base}/probe-src"
  _pr_dst="${_pr_base}/probe-dst"
  _pr_exist="${_pr_base}/probe-exist"
  _pr_sym="${_pr_base}/probe-sym"
  _pl_src="${_pr_base}/probe-link-src"
  _pl_dst="${_pr_base}/probe-link-dst"
  _pr_clean() {
    rm -f "$_pr_src" "$_pr_dst" "$_pr_exist" "$_pr_sym" "$_pl_src" "$_pl_dst" \
      "${_pr_dir}/probe-src" "${_pr_dir}/probe-link-src" "${_pr_dir}/probe-target" 2>/dev/null || true
    rmdir "$_pr_dir" 2>/dev/null || true
  }
  mkdir -p "$_pr_dir"

  # 1. Prefer GNU/BusyBox/Toybox `mv -T -f` (calls rename(2) directly: refuses
  #    directory targets, moves to absent targets, and replaces existing files).
  printf 'x' > "$_pr_src"
  printf 'old' > "$_pr_exist"
  if ! mv -T -f "$_pr_src" "$_pr_dir" 2>/dev/null \
    && [ -f "$_pr_src" ] && [ ! -e "${_pr_dir}/probe-src" ] \
    && mv -T -f "$_pr_src" "$_pr_dst" 2>/dev/null \
    && [ -f "$_pr_dst" ] && [ ! -e "$_pr_src" ] \
    && mv -T -f "$_pr_dst" "$_pr_exist" 2>/dev/null \
    && [ -f "$_pr_exist" ] && [ ! -e "$_pr_dst" ] \
    && [ "$(cat "$_pr_exist" 2>/dev/null || true)" = "x" ]; then
    EXACT_REPLACE_MODE="mv_T"
  fi
  _pr_clean

  # 2. Portable POSIX fallback (macOS BSD `mv` lacks `-T`): `perl` rename(2).
  if [ -z "$EXACT_REPLACE_MODE" ] && command -v perl >/dev/null 2>&1; then
    mkdir -p "$_pr_dir"
    printf 'x' > "$_pr_src"
    printf 'old' > "$_pr_exist"
    if ! perl -e 'rename($ARGV[0], $ARGV[1]) or exit 1' -- "$_pr_src" "$_pr_dir" 2>/dev/null \
      && [ -f "$_pr_src" ] && [ ! -e "${_pr_dir}/probe-src" ] \
      && perl -e 'rename($ARGV[0], $ARGV[1]) or exit 1' -- "$_pr_src" "$_pr_dst" 2>/dev/null \
      && [ -f "$_pr_dst" ] && [ ! -e "$_pr_src" ] \
      && perl -e 'rename($ARGV[0], $ARGV[1]) or exit 1' -- "$_pr_dst" "$_pr_exist" 2>/dev/null \
      && [ -f "$_pr_exist" ] && [ ! -e "$_pr_dst" ] \
      && [ "$(cat "$_pr_exist" 2>/dev/null || true)" = "x" ]; then
      EXACT_REPLACE_MODE="perl"
    fi
    _pr_clean
  fi

  # 3. Secondary portable fallback: `python3` os.replace(2).
  if [ -z "$EXACT_REPLACE_MODE" ] && command -v python3 >/dev/null 2>&1; then
    mkdir -p "$_pr_dir"
    printf 'x' > "$_pr_src"
    printf 'old' > "$_pr_exist"
    if ! python3 -c 'import os, sys; os.replace(sys.argv[1], sys.argv[2])' "$_pr_src" "$_pr_dir" 2>/dev/null \
      && [ -f "$_pr_src" ] && [ ! -e "${_pr_dir}/probe-src" ] \
      && python3 -c 'import os, sys; os.replace(sys.argv[1], sys.argv[2])' "$_pr_src" "$_pr_dst" 2>/dev/null \
      && [ -f "$_pr_dst" ] && [ ! -e "$_pr_src" ] \
      && python3 -c 'import os, sys; os.replace(sys.argv[1], sys.argv[2])' "$_pr_dst" "$_pr_exist" 2>/dev/null \
      && [ -f "$_pr_exist" ] && [ ! -e "$_pr_dst" ] \
      && [ "$(cat "$_pr_exist" 2>/dev/null || true)" = "x" ]; then
      EXACT_REPLACE_MODE="python3"
    fi
    _pr_clean
  fi

  if [ -z "$EXACT_REPLACE_MODE" ]; then
    err "no exact-target rename tool found (need mv -T, perl, or python3) to replace binaries safely without entering directory targets"
  fi

  # Probe exact-target atomic no-replace link(2)/symlink(2) support (must
  # refuse BOTH existing files AND existing directories without creating a
  # child inside a directory) (Round 32 P2-3, P2-4).
  mkdir -p "$_pr_dir"
  printf 'x' > "$_pl_src"
  printf 'y' > "$_pr_exist"
  if ! ln -T "$_pl_src" "$_pr_dir" 2>/dev/null \
    && [ ! -e "${_pr_dir}/probe-link-src" ] \
    && ! ln -T "$_pl_src" "$_pr_exist" 2>/dev/null \
    && ln -T "$_pl_src" "$_pl_dst" 2>/dev/null \
    && [ -f "$_pl_dst" ] \
    && ! ln -T -s "probe-target" "$_pr_dir" 2>/dev/null \
    && [ ! -L "${_pr_dir}/probe-target" ] \
    && ! ln -T -s "probe-target" "$_pr_exist" 2>/dev/null \
    && ln -T -s "probe-target" "$_pr_sym" 2>/dev/null \
    && [ -L "$_pr_sym" ]; then
    ATOMIC_LINK_MODE="ln_T"
  fi
  _pr_clean

  if [ -z "$ATOMIC_LINK_MODE" ] && command -v perl >/dev/null 2>&1; then
    mkdir -p "$_pr_dir"
    printf 'x' > "$_pl_src"
    printf 'y' > "$_pr_exist"
    if ! perl -e 'link($ARGV[0], $ARGV[1]) or exit 1' -- "$_pl_src" "$_pr_dir" 2>/dev/null \
      && [ ! -e "${_pr_dir}/probe-link-src" ] \
      && ! perl -e 'link($ARGV[0], $ARGV[1]) or exit 1' -- "$_pl_src" "$_pr_exist" 2>/dev/null \
      && perl -e 'link($ARGV[0], $ARGV[1]) or exit 1' -- "$_pl_src" "$_pl_dst" 2>/dev/null \
      && [ -f "$_pl_dst" ] \
      && ! perl -e 'symlink($ARGV[0], $ARGV[1]) or exit 1' -- "probe-target" "$_pr_dir" 2>/dev/null \
      && ! perl -e 'symlink($ARGV[0], $ARGV[1]) or exit 1' -- "probe-target" "$_pr_exist" 2>/dev/null \
      && perl -e 'symlink($ARGV[0], $ARGV[1]) or exit 1' -- "probe-target" "$_pr_sym" 2>/dev/null \
      && [ -L "$_pr_sym" ]; then
      ATOMIC_LINK_MODE="perl"
    fi
    _pr_clean
  fi

  if [ -z "$ATOMIC_LINK_MODE" ] && command -v python3 >/dev/null 2>&1; then
    mkdir -p "$_pr_dir"
    printf 'x' > "$_pl_src"
    printf 'y' > "$_pr_exist"
    if ! python3 -c 'import os, sys; os.link(sys.argv[1], sys.argv[2])' "$_pl_src" "$_pr_dir" 2>/dev/null \
      && [ ! -e "${_pr_dir}/probe-link-src" ] \
      && ! python3 -c 'import os, sys; os.link(sys.argv[1], sys.argv[2])' "$_pl_src" "$_pr_exist" 2>/dev/null \
      && python3 -c 'import os, sys; os.link(sys.argv[1], sys.argv[2])' "$_pl_src" "$_pl_dst" 2>/dev/null \
      && [ -f "$_pl_dst" ] \
      && ! python3 -c 'import os, sys; os.symlink(sys.argv[1], sys.argv[2])' "probe-target" "$_pr_dir" 2>/dev/null \
      && ! python3 -c 'import os, sys; os.symlink(sys.argv[1], sys.argv[2])' "probe-target" "$_pr_exist" 2>/dev/null \
      && python3 -c 'import os, sys; os.symlink(sys.argv[1], sys.argv[2])' "probe-target" "$_pr_sym" 2>/dev/null \
      && [ -L "$_pr_sym" ]; then
      ATOMIC_LINK_MODE="python3"
    fi
    _pr_clean
  fi

  if [ -z "$ATOMIC_LINK_MODE" ]; then
    err "destination filesystem '${INSTALL_DIR_ABS}' or available tools (need ln -T, perl, or python3) does not support atomic no-replace hard linking required for safe installation"
  fi

  # Probe kernel atomic two-path exchange (`renameat2(RENAME_EXCHANGE)` on
  # Linux, `renamex_np(RENAME_SWAP)` on macOS) directly on the destination
  # filesystem so upgrades replace live commands atomically with ZERO
  # missing-command window while retaining the displaced original inode for
  # verification and rollback (Round 68 P2-25).
  if command -v python3 >/dev/null 2>&1; then
    mkdir -p "$_pr_dir"
    printf 'new-bin' > "$_pr_src"
    printf 'old-bin' > "$_pr_exist"
    atomic_symlink_exact "sym-target" "$_pr_sym" 2>/dev/null || true
    if ! _atomic_exchange_py "$_pr_src" "$_pr_dir" 2>/dev/null \
      && [ -f "$_pr_src" ] && [ -d "$_pr_dir" ] \
      && ! _atomic_exchange_py "$_pr_src" "$_pr_dst" 2>/dev/null \
      && _atomic_exchange_py "$_pr_src" "$_pr_exist" 2>/dev/null \
      && [ "$(cat "$_pr_exist" 2>/dev/null || true)" = "new-bin" ] \
      && [ "$(cat "$_pr_src" 2>/dev/null || true)" = "old-bin" ] \
      && [ -L "$_pr_sym" ] \
      && _atomic_exchange_py "$_pr_src" "$_pr_sym" 2>/dev/null \
      && [ -L "$_pr_src" ] && [ ! -L "$_pr_sym" ] \
      && [ "$(cat "$_pr_sym" 2>/dev/null || true)" = "old-bin" ]; then
      ATOMIC_EXCHANGE_MODE="python3"
    fi
    _pr_clean
  fi
  if [ -z "$ATOMIC_EXCHANGE_MODE" ] && command -v perl >/dev/null 2>&1; then
    mkdir -p "$_pr_dir"
    printf 'new-bin' > "$_pr_src"
    printf 'old-bin' > "$_pr_exist"
    atomic_symlink_exact "sym-target" "$_pr_sym" 2>/dev/null || true
    if ! _atomic_exchange_perl "$_pr_src" "$_pr_dir" 2>/dev/null \
      && [ -f "$_pr_src" ] && [ -d "$_pr_dir" ] \
      && ! _atomic_exchange_perl "$_pr_src" "$_pr_dst" 2>/dev/null \
      && _atomic_exchange_perl "$_pr_src" "$_pr_exist" 2>/dev/null \
      && [ "$(cat "$_pr_exist" 2>/dev/null || true)" = "new-bin" ] \
      && [ "$(cat "$_pr_src" 2>/dev/null || true)" = "old-bin" ] \
      && [ -L "$_pr_sym" ] \
      && _atomic_exchange_perl "$_pr_src" "$_pr_sym" 2>/dev/null \
      && [ -L "$_pr_src" ] && [ ! -L "$_pr_sym" ] \
      && [ "$(cat "$_pr_sym" 2>/dev/null || true)" = "old-bin" ]; then
      ATOMIC_EXCHANGE_MODE="perl"
    fi
    _pr_clean
  fi
}

_atomic_exchange_perl() {
  perl -e '
use POSIX qw(uname);
my ($a, $b, $pre) = @ARGV;
$pre = "" unless defined $pre;
my @sb = lstat($b) or exit 2;
exit 3 if -d _;
my ($sysname, $nodename, $release, $version, $machine) = uname();
exit 4 unless $sysname eq "Linux";
my %nr_map = (
  x86_64  => 316,
  aarch64 => 276,
  arm64   => 276,
  riscv64 => 276,
  ppc64le => 357,
  s390x   => 349,
  armv7l  => 382,
);
my $nr = $nr_map{$machine};
exit 4 unless defined $nr;
my $sa = "$a";
my $sb_path = "$b";
my $rc = syscall($nr, -100, $sa, -100, $sb_path, 2);
exit 1 if $rc != 0;
my @sd = lstat($a) or exit 1;
if (-d _) {
  syscall($nr, -100, $sa, -100, $sb_path, 2);
  exit 3;
}
if ($pre ne "") {
  rename($a, $pre) or exit 1;
}
exit 0;
' -- "$@"
}

_atomic_exchange_py() {
  python3 -c '
import ctypes, os, platform, stat, sys
a, b = sys.argv[1], sys.argv[2]
pre = sys.argv[3] if len(sys.argv) > 3 else ""
try:
    st_b = os.lstat(b)
except OSError:
    sys.exit(2)
if stat.S_ISDIR(st_b.st_mode):
    sys.exit(3)
ba, bb = os.fsencode(a), os.fsencode(b)
nr = None
if sys.platform == "darwin":
    libc = ctypes.CDLL("/usr/lib/libSystem.B.dylib", use_errno=True)
    libc.renamex_np.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint]
    libc.renamex_np.restype = ctypes.c_int
    def do_swap():
        return libc.renamex_np(ba, bb, 2)
elif sys.platform.startswith("linux"):
    libc = ctypes.CDLL(None, use_errno=True)
    if hasattr(libc, "renameat2"):
        libc.renameat2.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
        libc.renameat2.restype = ctypes.c_int
        def do_swap():
            return libc.renameat2(-100, ba, -100, bb, 2)
    else:
        nr = {"x86_64": 316, "aarch64": 276, "arm64": 276, "riscv64": 276, "ppc64le": 357, "s390x": 349, "armv7l": 382}.get(platform.machine())
        if nr is None:
            sys.exit(4)
        libc.syscall.argtypes = [ctypes.c_long, ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
        libc.syscall.restype = ctypes.c_long
        def do_swap():
            return libc.syscall(nr, -100, ba, -100, bb, 2)
else:
    sys.exit(4)
if do_swap() != 0:
    sys.exit(1)
try:
    st_disp = os.lstat(a)
except OSError:
    sys.exit(1)
if stat.S_ISDIR(st_disp.st_mode):
    do_swap()
    sys.exit(3)
if pre:
    os.replace(a, pre)
' "$@"
}

atomic_exchange() {
  case "$ATOMIC_EXCHANGE_MODE" in
    python3) _atomic_exchange_py "$@" ;;
    perl)    _atomic_exchange_perl "$@" ;;
    *)       return 1 ;;
  esac
}

exact_replace() {
  case "$EXACT_REPLACE_MODE" in
    mv_T)    mv -T -f -- "$1" "$2" ;;
    perl)    perl -e 'rename($ARGV[0], $ARGV[1]) or exit 1' -- "$1" "$2" ;;
    python3) python3 -c 'import os, sys; os.replace(sys.argv[1], sys.argv[2])' "$1" "$2" ;;
    *)       return 1 ;;
  esac
}

atomic_link_exact() {
  case "$ATOMIC_LINK_MODE" in
    ln_T)    ln -T -- "$1" "$2" 2>/dev/null ;;
    perl)    perl -e 'link($ARGV[0], $ARGV[1]) or exit 1' -- "$1" "$2" 2>/dev/null ;;
    python3) python3 -c 'import os, sys; os.link(sys.argv[1], sys.argv[2])' "$1" "$2" 2>/dev/null ;;
    *)       return 1 ;;
  esac
}

atomic_symlink_exact() {
  case "$ATOMIC_LINK_MODE" in
    ln_T)    ln -T -s -- "$1" "$2" 2>/dev/null ;;
    perl)    perl -e 'symlink($ARGV[0], $ARGV[1]) or exit 1' -- "$1" "$2" 2>/dev/null ;;
    python3) python3 -c 'import os, sys; os.symlink(sys.argv[1], sys.argv[2])' "$1" "$2" 2>/dev/null ;;
    *)       return 1 ;;
  esac
}

# Copy regular file `src` into a brand-new PRIVATE `dst` inside 0700 STAGE_DIR
# (NEVER a public destination!) via `O_NOFOLLOW | O_NONBLOCK` on input and
# `O_WRONLY | O_CREAT | O_EXCL` on output, handling short writes, read errors,
# and output close failures (Round 32 P2-5/P3-4, Round 33 P2-2/P3-3).
copy_regular_nonblocking_excl_private() {
  _crn_src="$1"
  _crn_dst="$2"
  _crn_exp_ino="$3"
  _crn_ino_which="$4"
  _crn_ino_file="$5"
  if command -v python3 >/dev/null 2>&1; then
    python3 -c '
import os, stat, sys
src, dst, exp_ino, ino_which, ino_file = sys.argv[1:6]
flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
fd = os.open(src, flags)
try:
    st = os.fstat(fd)
    if not stat.S_ISREG(st.st_mode):
        sys.exit(2)
    if exp_ino and str(st.st_ino) != exp_ino:
        sys.exit(3)
    mode = stat.S_IMODE(st.st_mode)
    out = os.open(dst, os.O_WRONLY | os.O_CREAT | os.O_EXCL, mode)
    out_closed = False
    ok = False
    try:
        while True:
            chunk = os.read(fd, 65536)
            if not chunk:
                break
            view = memoryview(chunk)
            while view:
                n = os.write(out, view)
                if n <= 0:
                    sys.exit(4)
                view = view[n:]
        os.fchmod(out, mode)
        out_st = os.fstat(out)
        os.close(out)
        out_closed = True
        if ino_file:
            val = st.st_ino if ino_which == "in" else out_st.st_ino
            with open(ino_file, "w") as f:
                f.write(f"{val}\n")
        ok = True
    finally:
        if not out_closed:
            try:
                os.close(out)
            except OSError:
                pass
        if not ok:
            try:
                os.unlink(dst)
            except OSError:
                pass
finally:
    os.close(fd)
' "$_crn_src" "$_crn_dst" "$_crn_exp_ino" "$_crn_ino_which" "$_crn_ino_file" 2>/dev/null
    return $?
  elif command -v perl >/dev/null 2>&1; then
    perl -e '
use Fcntl qw(O_RDONLY O_WRONLY O_CREAT O_EXCL O_NOFOLLOW O_NONBLOCK);
my ($src, $dst, $exp_ino, $ino_which, $ino_file) = @ARGV;
sysopen(my $in, $src, O_RDONLY | O_NOFOLLOW | O_NONBLOCK) or exit 2;
my @st = stat($in) or exit 2;
(-f $in) or exit 2;
if ($exp_ino ne "" && "$st[1]" ne $exp_ino) { exit 3; }
my $mode = $st[2] & 07777;
sysopen(my $out, $dst, O_WRONLY | O_CREAT | O_EXCL, $mode) or exit 2;
my $out_closed = 0;
my $ok = 0;
eval {
    my $buf;
    while (1) {
        my $n = sysread($in, $buf, 65536);
        die "read" if !defined($n);
        last if $n == 0;
        my $off = 0;
        while ($off < $n) {
            my $w = syswrite($out, $buf, $n - $off, $off);
            die "write" if !defined($w) || $w <= 0;
            $off += $w;
        }
    }
    chmod($mode, $out) or die "chmod";
    my @ost = stat($out) or die "fstat";
    close($out) or die "close";
    $out_closed = 1;
    if ($ino_file ne "") {
        open(my $ifh, ">", $ino_file) or die "ino";
        print $ifh (($ino_which eq "in" ? $st[1] : $ost[1]) . "\n") or die "ino";
        close($ifh) or die "ino";
    }
    $ok = 1;
};
if (!$out_closed) {
    close($out);
}
close($in);
if (!$ok) {
    unlink($dst);
    exit 4;
}
' -- "$_crn_src" "$_crn_dst" "$_crn_exp_ino" "$_crn_ino_which" "$_crn_ino_file" 2>/dev/null
    return $?
  fi
  return 1
}

# Atomically publish/restore regular file `src` (in private STAGE_DIR) into
# absent `dst` strictly via exact-target atomic link(2) — never creating a
# partially copied public executable, never unlinking a public destination on
# failure, and never rewriting the pre-recorded staged inode record after
# publication (Round 32 P2-3/P2-4, Round 33 P2-1/P2-2, Round 34 P2-4).
atomic_publish_no_replace() {
  _apn_src="$1"
  _apn_dst="$2"
  if atomic_link_exact "$_apn_src" "$_apn_dst"; then
    rm -f "$_apn_src"
    return 0
  fi
  return 1
}

verify_published_dest() {
  _vpd_dst="$1"
  _vpd_exp_ino="$2"
  _vpd_exp_sha="$3"
  _vpd_bin="$4"
  _vpd_sig_out="${5:-}"
  _vpd_exp_mode="$(cat "${STAGE_DIR}/ref/${_vpd_bin}.mode" 2>/dev/null || true)"
  is_valid_sha256 "$_vpd_exp_sha" || return 1
  [ -n "$_vpd_exp_ino" ] && [ -n "$_vpd_exp_mode" ] || return 1
  [ ! -L "$_vpd_dst" ] && [ -f "$_vpd_dst" ] && [ -s "$_vpd_dst" ] && [ -x "$_vpd_dst" ] || return 1
  _vpd_sig1="$(file_stat_sig "$_vpd_dst" || true)"
  _vpd_ino1="$(file_inode "$_vpd_dst" || true)"
  _vpd_mode1="$(file_mode "$_vpd_dst" 2>/dev/null || true)"
  [ -n "$_vpd_sig1" ] && [ -n "$_vpd_ino1" ] && [ "$_vpd_ino1" = "$_vpd_exp_ino" ] \
    && [ "$_vpd_mode1" = "$_vpd_exp_mode" ] || return 1

  # Hash a verified private copy/link inside 0700 STAGE_DIR/iso (obtained via
  # non-blocking link(2) or O_NOFOLLOW|O_NONBLOCK open+fstat) so a FIFO racing
  # at `dst` can NEVER block hashing while holding the install lock (Round 32 P2-5).
  _vpd_pin="${STAGE_DIR}/iso/verify-${_vpd_bin}"
  rm -f "$_vpd_pin" 2>/dev/null || true
  if atomic_link_exact "$_vpd_dst" "$_vpd_pin"; then
    if [ -L "$_vpd_pin" ] || [ ! -f "$_vpd_pin" ]; then
      rm -f "$_vpd_pin" 2>/dev/null || true
      return 1
    fi
    _vpd_pin_ino="$(file_inode "$_vpd_pin" || true)"
    if [ "$_vpd_pin_ino" != "$_vpd_exp_ino" ]; then
      rm -f "$_vpd_pin" 2>/dev/null || true
      return 1
    fi
  elif ! copy_regular_nonblocking_excl_private "$_vpd_dst" "$_vpd_pin" "$_vpd_exp_ino" "" ""; then
    rm -f "$_vpd_pin" 2>/dev/null || true
    return 1
  fi

  _vpd_sha="$(sha256_file "$_vpd_pin" 2>/dev/null || true)"
  rm -f "$_vpd_pin" 2>/dev/null || true
  is_valid_sha256 "$_vpd_sha" || return 1
  [ "$_vpd_sha" = "$_vpd_exp_sha" ] || return 1

  # Recheck destination inode, high-res modification signature, and exact
  # expected permissions AFTER hashing so an in-place write, replacement, or
  # chmod (e.g. 0777/0700) during hashing is caught before committing
  # (Round 31 P2-8, Round 42 P3-1, Round 60 P2-5, Round 73 P2-11).
  _vpd_sig2="$(file_stat_sig "$_vpd_dst" || true)"
  _vpd_ino2="$(file_inode "$_vpd_dst" || true)"
  _vpd_mode2="$(file_mode "$_vpd_dst" 2>/dev/null || true)"
  if [ ! -L "$_vpd_dst" ] && [ -f "$_vpd_dst" ] && [ -s "$_vpd_dst" ] && [ -x "$_vpd_dst" ] \
    && [ "$_vpd_ino2" = "$_vpd_exp_ino" ] \
    && [ "$_vpd_mode2" = "$_vpd_exp_mode" ] \
    && [ -n "$_vpd_sig2" ] && [ "$_vpd_sig1" = "$_vpd_sig2" ]; then
    if [ -n "$_vpd_sig_out" ]; then
      printf '%s\n' "$_vpd_sig2" > "$_vpd_sig_out" 2>/dev/null || return 1
    fi
    return 0
  fi
  return 1
}

backup_existing_dest() {
  _bed_bin="$1"
  _bed_dst="${INSTALL_DIR_ABS}/${_bed_bin}"
  _bed_bak="${STAGE_DIR}/backup/${_bed_bin}"
  _bed_orig_kind="${STAGE_DIR}/orig/${_bed_bin}.kind"
  _bed_orig_ino="${STAGE_DIR}/orig/${_bed_bin}.ino"
  _bed_orig_sha="${STAGE_DIR}/orig/${_bed_bin}.sha256"

  if [ ! -e "$_bed_dst" ] && [ ! -L "$_bed_dst" ]; then
    printf 'absent\n' > "$_bed_orig_kind"
    return 0
  fi
  if [ -d "$_bed_dst" ]; then
    err "refusing to back up '${_bed_dst}': destination became a directory or directory symlink"
  fi
  if [ -L "$_bed_dst" ]; then
    # Duplicate symlink directly via readlink(2) + symlink(2) preserving exact
    # target bytes including trailing newlines (zero open(2)) (Round 31 P2-9,
    # Round 32 P2-5, Round 33 P3-2). Also retain an independent reference under
    # `orig/<bin>.link` so symlink verification still works after backup
    # restoration moves/removes `backup/<bin>` (Round 58 P3-1).
    copy_symlink_exact "$_bed_dst" "$_bed_bak" \
      || err "refusing to back up '${_bed_dst}': destination changed from symlink or symlink copy failed"
    copy_symlink_exact "$_bed_bak" "${STAGE_DIR}/orig/${_bed_bin}.link" \
      || err "failed to record independent symlink reference for '${_bed_dst}'"
    printf 'symlink\n' > "$_bed_orig_kind"
    return 0
  fi
  # Hard-link into private 0700 STAGE_DIR first: link(2) never opens the target
  # so a racing FIFO cannot block while holding the install lock (Round 31 P2-9,
  # Round 32 P2-4/P2-5/P3-4).
  _bed_link="${_bed_bak}.link"
  rm -f "$_bed_link" 2>/dev/null || true
  if atomic_link_exact "$_bed_dst" "$_bed_link"; then
    if [ -L "$_bed_link" ] || [ ! -f "$_bed_link" ]; then
      rm -f "$_bed_link" 2>/dev/null || true
      err "refusing to back up '${_bed_dst}': destination is not a regular file"
    fi
    _bed_ino="$(file_inode "$_bed_link")" || {
      rm -f "$_bed_link" 2>/dev/null || true
      err "could not determine inode of existing destination '${_bed_dst}'"
    }
    cp -p "$_bed_link" "$_bed_bak"
    rm -f "$_bed_link" 2>/dev/null || true
    printf '%s\n' "$_bed_ino" > "$_bed_orig_ino"
  elif ! copy_regular_nonblocking_excl_private "$_bed_dst" "$_bed_bak" "" "in" "$_bed_orig_ino"; then
    err "refusing to back up non-regular or unreadable destination '${_bed_dst}'"
  fi
  _bed_sha="$(sha256_file "$_bed_bak")" \
    || err "failed to compute SHA-256 digest of backup for '${_bed_dst}'"
  printf '%s\n' "$_bed_sha" > "$_bed_orig_sha"
  _bed_mode="$(file_mode "$_bed_bak" 2>/dev/null || true)"
  if [ -z "$_bed_mode" ]; then
    err "could not determine file permissions of existing destination '${_bed_dst}'"
  fi
  printf '%s\n' "$_bed_mode" > "${STAGE_DIR}/orig/${_bed_bin}.mode"
  printf 'file\n' > "$_bed_orig_kind"
}

restore_path_if_absent() {
  _rpa_src="$1"
  _rpa_dst="$2"
  if [ -L "$_rpa_src" ]; then
    # Exact-target atomic symlink(2) preserving trailing newlines: refuses
    # existing files AND directories without ever creating a child inside a
    # directory (Round 32 P2-3, Round 33 P3-2).
    if copy_symlink_exact "$_rpa_src" "$_rpa_dst"; then
      rm -f "$_rpa_src" 2>/dev/null || true
      return 0
    fi
    return 1
  fi
  if [ -f "$_rpa_src" ]; then
    # Exact-target atomic link(2): refuses existing files AND directories
    # without ever creating partial files or unlinking public destinations
    # (Round 32 P2-3, Round 33 P2-1/P2-2).
    atomic_publish_no_replace "$_rpa_src" "$_rpa_dst"
    return $?
  fi
  if [ ! -L "$_rpa_src" ] && [ -d "$_rpa_src" ]; then
    # If an external directory raced into `dst` and was isolated into private
    # staging, restore it atomically only if `dst` is still absent (never
    # overwriting an existing target or nesting inside a directory).
    if command -v python3 >/dev/null 2>&1; then
      if python3 -c '
import ctypes, os, platform, sys
a, b = os.fsencode(sys.argv[1]), os.fsencode(sys.argv[2])
if sys.platform == "darwin":
    libc = ctypes.CDLL("/usr/lib/libSystem.B.dylib", use_errno=True)
    libc.renamex_np.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint]
    libc.renamex_np.restype = ctypes.c_int
    sys.exit(0 if libc.renamex_np(a, b, 4) == 0 else 1)
elif sys.platform.startswith("linux"):
    libc = ctypes.CDLL(None, use_errno=True)
    if hasattr(libc, "renameat2"):
        libc.renameat2.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
        libc.renameat2.restype = ctypes.c_int
        sys.exit(0 if libc.renameat2(-100, a, -100, b, 1) == 0 else 1)
    nr = {"x86_64": 316, "aarch64": 276, "arm64": 276, "riscv64": 276, "ppc64le": 357, "s390x": 349, "armv7l": 382}.get(platform.machine())
    if nr is None:
        sys.exit(1)
    libc.syscall.argtypes = [ctypes.c_long, ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
    libc.syscall.restype = ctypes.c_long
    sys.exit(0 if libc.syscall(nr, -100, a, -100, b, 1) == 0 else 1)
sys.exit(1)
' "$_rpa_src" "$_rpa_dst" 2>/dev/null; then
        return 0
      fi
    fi
    return 1
  fi
  # Never fall back to unconditional rename over an unknown destination type.
  return 1
}

need_cmd tar
need_cmd mktemp

WORK_DIR=""
STAGE_DIR=""
LOCK_DIR=""
LOCK_FD_OPEN=0
LOCK_OWNER_TOKEN=""
LOCK_OWNER_PRIVATE=""
LOCK_OWNER_IDENTITY=""
RECLAIM_GUARD_DIR=""
RECLAIM_GUARD_TOKEN=""
INSTALL_DIR_ABS=""
INSTALL_STARTED=0
INSTALL_COMMITTED=0
CLEANUP_DONE=0
ROLLBACK_FAILED=0
REPLACED_BINS=""
# Emit a high-resolution (subsecond) non-following file metadata signature
# (`dev:ino:size:mtime_hi_res`), deliberately excluding `ctime` so removing one
# hard link to a shared inode (for example, two existing commands linked to the
# same binary or temporary verification links) never triggers a false
# concurrent-modification failure (Round 60 P2-8, P3-1). Fails closed (returns 1)
# if no subsecond timestamp backend is available so callers conservatively
# preserve files rather than missing same-length within-second overwrites.
file_stat_sig() {
  if command -v python3 >/dev/null 2>&1; then
    _fss_out="$(python3 -c 'import os,sys; s=os.lstat(sys.argv[1]); print(f"{s.st_dev}:{s.st_ino}:{s.st_size}:{s.st_mtime_ns}")' "$1" 2>/dev/null || true)"
    case "$_fss_out" in
      *[!0-9:]*|""|*:*:*:*:*) ;;
      [0-9]*:[0-9]*:[0-9]*:[0-9]*) printf '%s\n' "$_fss_out"; return 0 ;;
    esac
  fi
  if command -v stat >/dev/null 2>&1; then
    _fss_out="$(stat -c '%d:%i:%s:%.9Y' "$1" 2>/dev/null || true)"
    case "$_fss_out" in
      *[!0-9:.]*|""|*:*:*:*:*|*.*.*) ;;
      [0-9]*:[0-9]*:[0-9]*:[0-9]*.[0-9]*) printf '%s\n' "$_fss_out"; return 0 ;;
    esac
    _fss_out="$(stat -f '%d:%i:%z:%Fm' "$1" 2>/dev/null || true)"
    case "$_fss_out" in
      *[!0-9:.]*|""|*:*:*:*:*|*.*.*) ;;
      [0-9]*:[0-9]*:[0-9]*:[0-9]*.[0-9]*) printf '%s\n' "$_fss_out"; return 0 ;;
    esac
  fi
  if command -v perl >/dev/null 2>&1; then
    _fss_out="$(perl -e 'use Time::HiRes qw(lstat); my @s = lstat($ARGV[0]); exit 1 unless @s; printf "%s:%s:%s:%.9f\n", $s[0], $s[1], $s[7], $s[9];' -- "$1" 2>/dev/null || true)"
    case "$_fss_out" in
      *[!0-9:.]*|""|*:*:*:*:*|*.*.*) ;;
      [0-9]*:[0-9]*:[0-9]*:[0-9]*.[0-9]*) printf '%s\n' "$_fss_out"; return 0 ;;
    esac
  fi
  return 1
}

verify_pre_bin_matches_orig() {
  _vpm_bin="$1"
  _vpm_pre="$2"
  _vpm_bak="$3"
  _vpm_sig_out="${4:-}"
  _vpm_kind="$(cat "${STAGE_DIR}/orig/${_vpm_bin}.kind" 2>/dev/null || true)"
  if [ "$_vpm_kind" = "file" ] && [ ! -L "$_vpm_pre" ] && [ -f "$_vpm_pre" ]; then
    _vpm_orig_ino="$(cat "${STAGE_DIR}/orig/${_vpm_bin}.ino" 2>/dev/null || true)"
    _vpm_orig_sha="$(cat "${STAGE_DIR}/orig/${_vpm_bin}.sha256" 2>/dev/null || true)"
    _vpm_orig_mode="$(cat "${STAGE_DIR}/orig/${_vpm_bin}.mode" 2>/dev/null || true)"
    # Verify identity, permissions, AND modification metadata BOTH before and
    # after hashing so an in-place open-FD write, chmod, or replacement
    # occurring during the hash is always caught and preserved (Round 59 P2-7,
    # Round 72 P2-2). Treat missing/unavailable mode conservatively as mismatch.
    _vpm_sig1="$(file_stat_sig "$_vpm_pre" || true)"
    _vpm_ino1="$(file_inode "$_vpm_pre" || true)"
    _vpm_mode1="$(file_mode "$_vpm_pre" 2>/dev/null || true)"
    _vpm_pre_sha="$(sha256_file "$_vpm_pre" 2>/dev/null || true)"
    _vpm_sig2="$(file_stat_sig "$_vpm_pre" || true)"
    _vpm_ino2="$(file_inode "$_vpm_pre" || true)"
    _vpm_mode2="$(file_mode "$_vpm_pre" 2>/dev/null || true)"
    if [ ! -L "$_vpm_pre" ] && [ -f "$_vpm_pre" ] \
      && [ -n "$_vpm_orig_ino" ] && [ "$_vpm_ino1" = "$_vpm_orig_ino" ] \
      && [ "$_vpm_ino2" = "$_vpm_orig_ino" ] \
      && [ -n "$_vpm_orig_mode" ] && [ "$_vpm_mode1" = "$_vpm_orig_mode" ] \
      && [ "$_vpm_mode2" = "$_vpm_orig_mode" ] \
      && [ -n "$_vpm_sig1" ] && [ "$_vpm_sig1" = "$_vpm_sig2" ] \
      && is_valid_sha256 "$_vpm_orig_sha" && [ "$_vpm_pre_sha" = "$_vpm_orig_sha" ]; then
      if [ -n "$_vpm_sig_out" ]; then
        printf '%s\n' "$_vpm_sig2" > "$_vpm_sig_out" 2>/dev/null || true
      fi
      return 0
    fi
  elif [ "$_vpm_kind" = "symlink" ] && [ -L "$_vpm_pre" ]; then
    _vpm_orig_link="${STAGE_DIR}/orig/${_vpm_bin}.link"
    if [ -L "$_vpm_orig_link" ] && same_symlink_target "$_vpm_pre" "$_vpm_orig_link"; then
      return 0
    fi
  fi
  return 1
}

file_mode() {
  if command -v python3 >/dev/null 2>&1; then
    _fm_out="$(python3 -c 'import os,stat,sys; print(format(stat.S_IMODE(os.lstat(sys.argv[1]).st_mode), "o"))' "$1" 2>/dev/null || true)"
    case "$_fm_out" in
      ''|*[!0-7]*) ;;
      *) printf '%s\n' "$_fm_out"; return 0 ;;
    esac
  fi
  if command -v stat >/dev/null 2>&1; then
    _fm_out="$(stat -c '%a' "$1" 2>/dev/null || true)"
    case "$_fm_out" in
      ''|*[!0-7]*) ;;
      *) printf '%s\n' "$_fm_out"; return 0 ;;
    esac
    _fm_out="$(stat -f '%Lp' "$1" 2>/dev/null || true)"
    case "$_fm_out" in
      ''|*[!0-7]*) ;;
      *) printf '%s\n' "$_fm_out"; return 0 ;;
    esac
  fi
  if command -v perl >/dev/null 2>&1; then
    _fm_out="$(perl -e 'my @s = lstat($ARGV[0]); exit 1 unless @s; printf "%o\n", ($s[2] & 07777);' -- "$1" 2>/dev/null || true)"
    case "$_fm_out" in
      ''|*[!0-7]*) ;;
      *) printf '%s\n' "$_fm_out"; return 0 ;;
    esac
  fi
  return 1
}

verify_backup_matches_orig() {
  _vbm_bin="$1"
  _vbm_cand="$2"
  _vbm_kind="$(cat "${STAGE_DIR}/orig/${_vbm_bin}.kind" 2>/dev/null || true)"
  if [ "$_vbm_kind" = "file" ] && [ ! -L "$_vbm_cand" ] && [ -f "$_vbm_cand" ]; then
    _vbm_orig_sha="$(cat "${STAGE_DIR}/orig/${_vbm_bin}.sha256" 2>/dev/null || true)"
    _vbm_orig_mode="$(cat "${STAGE_DIR}/orig/${_vbm_bin}.mode" 2>/dev/null || true)"
    _vbm_sig1="$(file_stat_sig "$_vbm_cand" || true)"
    _vbm_mode1="$(file_mode "$_vbm_cand" 2>/dev/null || true)"
    _vbm_sha="$(sha256_file "$_vbm_cand" 2>/dev/null || true)"
    _vbm_sig2="$(file_stat_sig "$_vbm_cand" || true)"
    _vbm_mode2="$(file_mode "$_vbm_cand" 2>/dev/null || true)"
    if [ ! -L "$_vbm_cand" ] && [ -f "$_vbm_cand" ] \
      && [ -n "$_vbm_sig1" ] && [ "$_vbm_sig1" = "$_vbm_sig2" ] \
      && is_valid_sha256 "$_vbm_orig_sha" && [ "$_vbm_sha" = "$_vbm_orig_sha" ] \
      && [ -n "$_vbm_orig_mode" ] && [ "$_vbm_mode1" = "$_vbm_orig_mode" ] \
      && [ "$_vbm_mode2" = "$_vbm_orig_mode" ]; then
      return 0
    fi
  elif [ "$_vbm_kind" = "symlink" ] && [ -L "$_vbm_cand" ]; then
    _vbm_orig_link="${STAGE_DIR}/orig/${_vbm_bin}.link"
    if [ -L "$_vbm_orig_link" ] && same_symlink_target "$_vbm_cand" "$_vbm_orig_link"; then
      return 0
    fi
  fi
  return 1
}

is_staged_new_ours() {
  _isn_path="$1"
  _isn_ref_ino="$2"
  _isn_ref_sha="$3"
  _isn_ref_mode="${4:-}"
  if [ ! -L "$_isn_path" ] && [ -f "$_isn_path" ] \
    && [ -n "$_isn_ref_ino" ] && [ -n "$_isn_ref_mode" ] \
    && is_valid_sha256 "$_isn_ref_sha"; then
    _isn_s1="$(file_stat_sig "$_isn_path" || true)"
    _isn_i1="$(file_inode "$_isn_path" || true)"
    _isn_m1="$(file_mode "$_isn_path" 2>/dev/null || true)"
    _isn_sha="$(sha256_file "$_isn_path" 2>/dev/null || true)"
    _isn_s2="$(file_stat_sig "$_isn_path" || true)"
    _isn_i2="$(file_inode "$_isn_path" || true)"
    _isn_m2="$(file_mode "$_isn_path" 2>/dev/null || true)"
    if [ ! -L "$_isn_path" ] && [ -f "$_isn_path" ] \
      && [ "$_isn_i1" = "$_isn_ref_ino" ] && [ "$_isn_i2" = "$_isn_ref_ino" ] \
      && [ "$_isn_m1" = "$_isn_ref_mode" ] && [ "$_isn_m2" = "$_isn_ref_mode" ] \
      && [ -n "$_isn_s1" ] && [ "$_isn_s1" = "$_isn_s2" ] \
      && [ "$_isn_sha" = "$_isn_ref_sha" ]; then
      return 0
    fi
  fi
  return 1
}

remove_staged_new_if_ours() {
  _rsn_path="$1"
  _rsn_ref_ino="$2"
  _rsn_ref_sha="$3"
  _rsn_ref_mode="${4:-}"
  if [ ! -e "$_rsn_path" ] && [ ! -L "$_rsn_path" ]; then
    return 0
  fi
  if is_staged_new_ours "$_rsn_path" "$_rsn_ref_ino" "$_rsn_ref_sha" "$_rsn_ref_mode"; then
    rm -f "$_rsn_path" 2>/dev/null || true
    return 0
  fi
  ROLLBACK_FAILED=1
  printf 'error: staged path %s holds a displaced or modified non-installer object; preserving it untouched\n' \
    "$_rsn_path" >&2 || true
  return 1
}

rollback_install() {
  if [ "$INSTALL_STARTED" -eq 1 ] && [ "$INSTALL_COMMITTED" -eq 0 ] && [ -n "$INSTALL_DIR_ABS" ]; then
    for rbin in $REPLACED_BINS; do
      dst="${INSTALL_DIR_ABS}/${rbin}"
      staged_new="${STAGE_DIR}/new/${rbin}"
      staged_ino_file="${STAGE_DIR}/ref/${rbin}.ino"
      staged_sha_file="${STAGE_DIR}/ref/${rbin}.sha256"
      staged_mode_file="${STAGE_DIR}/ref/${rbin}.mode"
      backup_bin="${STAGE_DIR}/backup/${rbin}"
      pre_bin="${STAGE_DIR}/pre/${rbin}"
      iso_bin="${STAGE_DIR}/iso/${rbin}"

      _ref_ino=""
      _ref_sha=""
      _ref_mode=""
      if [ -n "$STAGE_DIR" ] && [ -f "$staged_ino_file" ] && [ -f "$staged_sha_file" ]; then
        _ref_ino="$(cat "$staged_ino_file" 2>/dev/null || true)"
        _ref_sha="$(cat "$staged_sha_file" 2>/dev/null || true)"
        _ref_mode="$(cat "$staged_mode_file" 2>/dev/null || true)"
      fi

      # Classify ANY surviving `$staged_new` BEFORE ANY early `continue` exit!
      # An interrupted `atomic_exchange` can leave the displaced object at
      # `$staged_new` even if `$dst` subsequently disappeared or changed inode
      # (Round 71 P2-1, Round 72 P2-1, Round 73 P2-11).
      if [ -n "$STAGE_DIR" ] && { [ -e "$staged_new" ] || [ -L "$staged_new" ]; }; then
        if [ ! -e "$pre_bin" ] && [ ! -L "$pre_bin" ] \
          && verify_pre_bin_matches_orig "$rbin" "$staged_new" "$backup_bin"; then
          exact_replace "$staged_new" "$pre_bin" 2>/dev/null || true
        elif ! is_staged_new_ours "$staged_new" "$_ref_ino" "$_ref_sha" "$_ref_mode"; then
          ROLLBACK_FAILED=1
          printf 'error: interrupted exchange left displaced concurrent object at %s for %s; leaving %s untouched and preserving %s without substituting backup\n' \
            "$staged_new" "$rbin" "$dst" "$staged_new" >&2 || true
          continue
        fi
      fi

      # Handle pre-publish or mid-link states when `staged_new` still exists
      # (now positively verified above to be our unmodified staged binary):
      # - If `dst` is absent and `pre_bin` exists, we isolated the original into
      #   `pre_bin` before publishing; restore `pre_bin` atomically.
      # - If `dst` exists with a DIFFERENT inode than `_ref_ino`, we did NOT
      #   publish `staged_new` into `dst` (leave `dst` untouched; if `pre_bin`
      #   exists, a concurrent writer occupied `dst` so mark incomplete rollback).
      # - If `dst` exists with inode == `_ref_ino`, `link(2)` published before
      #   `rm -f staged_new` ran — fall through to full verified rollback!
      if [ -n "$STAGE_DIR" ] && { [ -e "$staged_new" ] || [ -L "$staged_new" ]; }; then
        if [ ! -e "$dst" ] && [ ! -L "$dst" ]; then
          if [ -e "$pre_bin" ] || [ -L "$pre_bin" ]; then
            if ! restore_path_if_absent "$pre_bin" "$dst"; then
              _pre_fb_ok=0
              # Only fall back to `$backup_bin` and remove `$pre_bin` after
              # positively verifying `$pre_bin` still matches our recorded
              # original identity and contents BOTH before backup restoration
              # AND again immediately before deleting `$pre_bin` (Round 56 P2-1,
              # Round 57 P2-1).
              if verify_pre_bin_matches_orig "$rbin" "$pre_bin" "$backup_bin"; then
                if [ ! -e "$dst" ] && [ ! -L "$dst" ] \
                  && { [ -e "$backup_bin" ] || [ -L "$backup_bin" ]; }; then
                  if restore_path_if_absent "$backup_bin" "$dst"; then
                    if verify_pre_bin_matches_orig "$rbin" "$pre_bin" "$backup_bin"; then
                      _pre_fb_ok=1
                      rm -f "$pre_bin" 2>/dev/null || true
                    else
                      ROLLBACK_FAILED=1
                      printf 'error: isolated original %s changed during backup fallback; preserving %s untouched\n' \
                        "$pre_bin" "$pre_bin" >&2 || true
                    fi
                  fi
                fi
              fi
              if [ "$_pre_fb_ok" -ne 1 ]; then
                ROLLBACK_FAILED=1
                printf 'error: failed to restore isolated object for %s; preserving %s untouched\n' \
                  "$dst" "$pre_bin" >&2 || true
              fi
            fi
          fi
          continue
        fi
        _cur_pre_ino=""
        if [ ! -L "$dst" ] && [ -f "$dst" ]; then
          _cur_pre_ino="$(file_inode "$dst" || true)"
        fi
        if [ -z "$_ref_ino" ] || [ "$_cur_pre_ino" != "$_ref_ino" ]; then
          if [ -e "$pre_bin" ] || [ -L "$pre_bin" ]; then
            if verify_pre_bin_matches_orig "$rbin" "$dst" "$backup_bin" \
              && verify_pre_bin_matches_orig "$rbin" "$pre_bin" "$backup_bin"; then
              # Gap-free replacement pinned `$pre_bin` without removing `$dst`,
              # and `$dst` still holds the intact original object (Round 69 P2-7).
              rm -f "$pre_bin" 2>/dev/null || true
            else
              ROLLBACK_FAILED=1
              printf 'error: %s was occupied concurrently before publication completed; leaving it untouched (original preserved at %s)\n' \
                "$dst" "$pre_bin" >&2
            fi
          fi
          continue
        fi
      fi

      # Quick non-destructive pre-check before isolating `dst` so obviously
      # external files/symlinks/directories or permission-altered objects are
      # never touched at all (Round 73 P2-11).
      _pre_ok=0
      if [ -n "$_ref_ino" ] && [ -n "$_ref_mode" ] && is_valid_sha256 "$_ref_sha" \
        && [ ! -L "$dst" ] && [ -f "$dst" ]; then
        _pre_ino="$(file_inode "$dst" || true)"
        _pre_mode="$(file_mode "$dst" 2>/dev/null || true)"
        if [ -n "$_pre_ino" ] && [ "$_pre_ino" = "$_ref_ino" ] \
          && [ "$_pre_mode" = "$_ref_mode" ]; then
          _pre_ok=1
        fi
      fi
      if [ "$_pre_ok" -ne 1 ]; then
        ROLLBACK_FAILED=1
        if [ -n "$STAGE_DIR" ] && { [ -e "$backup_bin" ] || [ -L "$backup_bin" ]; }; then
          printf 'error: %s was modified or replaced externally before rollback; leaving it untouched (previous backup preserved at %s)\n' \
            "$dst" "$backup_bin" >&2
        else
          printf 'error: %s was modified, removed, or replaced externally before rollback; leaving destination untouched\n' \
            "$dst" >&2
        fi
        continue
      fi

      # Before touching or removing the currently installed live executable at
      # `$dst`, verify `$pre_bin` (when present) still matches our recorded
      # original. If `$pre_bin` was modified externally, safe restoration is
      # impossible — KEEP the currently installed executable at `$dst` live,
      # preserve `$pre_bin` untouched in staging, and report incomplete
      # rollback instead of leaving the live command missing (Round 69 P2-8).
      _pre_verified_before_restore=0
      if [ -n "$STAGE_DIR" ] && { [ -e "$pre_bin" ] || [ -L "$pre_bin" ]; }; then
        if verify_pre_bin_matches_orig "$rbin" "$pre_bin" "$backup_bin"; then
          _pre_verified_before_restore=1
        else
          ROLLBACK_FAILED=1
          printf 'error: isolated pre-install file %s for %s did not match recorded original; keeping currently installed %s live and preserving %s without substituting backup\n' \
            "$pre_bin" "$rbin" "$dst" "$pre_bin" >&2 || true
          continue
        fi
      fi

      # For any in-place replacement (`_rb_orig_kind != "absent"`), rollback MUST
      # preserve continuous command availability throughout verification and
      # restoration using single-syscall `atomic_exchange` (`$pre_bin <-> $dst`
      # or verified backup fallback `$backup_bin <-> $dst`), NEVER isolating
      # `$dst` away before hashing (Round 68 P2-25, Round 69 P2-8, Round 70 P2-5).
      _rb_orig_kind="$(cat "${STAGE_DIR}/orig/${rbin}.kind" 2>/dev/null || true)"
      if [ "$_rb_orig_kind" != "absent" ]; then
        _rb_used_src=""
        if [ -n "$ATOMIC_EXCHANGE_MODE" ] && [ -n "$STAGE_DIR" ] \
          && [ "$_pre_verified_before_restore" -eq 1 ] \
          && [ ! -L "$dst" ] && [ -f "$dst" ] \
          && [ "$(file_inode "$dst" || true)" = "$_ref_ino" ] \
          && [ "$(file_mode "$dst" 2>/dev/null || true)" = "$_ref_mode" ] \
          && { [ -e "$pre_bin" ] || [ -L "$pre_bin" ]; }; then
          if atomic_exchange "$pre_bin" "$dst" "$iso_bin"; then
            _rb_used_src="pre"
          else
            # Atomic exchange with `$pre_bin` failed — re-verify `$pre_bin`
            # BEFORE considering backup fallback so an open-FD mutation of
            # `$pre_bin` is NEVER discarded or shadowed by an older backup
            # (Round 57 P2-1, Round 69 P2-8).
            if [ -e "$pre_bin" ] || [ -L "$pre_bin" ]; then
              if ! verify_pre_bin_matches_orig "$rbin" "$pre_bin" "$backup_bin"; then
                ROLLBACK_FAILED=1
                printf 'error: isolated pre-install file %s for %s changed during restoration; keeping currently installed %s live and preserving %s without substituting backup\n' \
                  "$pre_bin" "$rbin" "$dst" "$pre_bin" >&2 || true
                continue
              fi
            fi
          fi
        fi

        # If `$pre_bin` exchange was unavailable or failed while `$pre_bin`
        # still matches our recorded original (or was absent), verify
        # `$backup_bin` identity, digest, and permissions BEFORE exchanging it
        # into the live command so a damaged or altered backup can NEVER become
        # live (Round 55 P2-1, Round 58 P3-1, Round 70 P2-5, Round 71 P2-2).
        if [ -z "$_rb_used_src" ] && [ -n "$ATOMIC_EXCHANGE_MODE" ] && [ -n "$STAGE_DIR" ] \
          && [ ! -L "$dst" ] && [ -f "$dst" ] \
          && [ "$(file_inode "$dst" || true)" = "$_ref_ino" ] \
          && [ "$(file_mode "$dst" 2>/dev/null || true)" = "$_ref_mode" ] \
          && { [ -e "$backup_bin" ] || [ -L "$backup_bin" ]; }; then
          if ! verify_backup_matches_orig "$rbin" "$backup_bin"; then
            ROLLBACK_FAILED=1
            printf 'error: backup %s for %s failed integrity or permission verification before rollback; keeping currently installed %s live and preserving %s\n' \
              "$backup_bin" "$rbin" "$dst" "$pre_bin" >&2 || true
            continue
          fi
          if atomic_exchange "$backup_bin" "$dst" "$iso_bin"; then
            _rb_used_src="backup"
          fi
        fi

        if [ -z "$_rb_used_src" ]; then
          ROLLBACK_FAILED=1
          if [ -L "$dst" ] || [ ! -f "$dst" ] \
            || [ "$(file_inode "$dst" || true)" != "$_ref_ino" ] \
            || [ "$(file_mode "$dst" 2>/dev/null || true)" != "$_ref_mode" ]; then
            printf 'error: %s was modified, removed, or replaced externally before rollback; leaving destination untouched\n' "$dst" >&2
          else
            printf 'error: failed to atomically restore %s without interrupting live command; keeping currently installed %s live (original preserved at %s)\n' \
              "$rbin" "$dst" "$pre_bin" >&2 || true
          fi
          continue
        fi

        _iso_owned=0
        _iso_sig2=""
        if [ ! -L "$iso_bin" ] && [ -f "$iso_bin" ] && [ -n "$_ref_mode" ]; then
          _iso_sig1="$(file_stat_sig "$iso_bin" || true)"
          _iso_ino1="$(file_inode "$iso_bin" || true)"
          _iso_mode1="$(file_mode "$iso_bin" 2>/dev/null || true)"
          _iso_sha="$(sha256_file "$iso_bin" 2>/dev/null || true)"
          _iso_sig2="$(file_stat_sig "$iso_bin" || true)"
          _iso_ino2="$(file_inode "$iso_bin" || true)"
          _iso_mode2="$(file_mode "$iso_bin" 2>/dev/null || true)"
          if [ ! -L "$iso_bin" ] && [ -f "$iso_bin" ] \
            && [ -n "$_iso_ino1" ] && [ "$_iso_ino1" = "$_ref_ino" ] \
            && [ "$_iso_ino2" = "$_ref_ino" ] \
            && [ "$_iso_mode1" = "$_ref_mode" ] && [ "$_iso_mode2" = "$_ref_mode" ] \
            && [ -n "$_iso_sig1" ] && [ "$_iso_sig1" = "$_iso_sig2" ] \
            && is_valid_sha256 "$_iso_sha" && [ "$_iso_sha" = "$_ref_sha" ]; then
            _iso_owned=1
          fi
        fi

        if [ "$_iso_owned" -ne 1 ]; then
          ROLLBACK_FAILED=1
          # Only undo the exchange if `$dst` still holds our temporarily
          # restored original/backup, and AFTER the undo exchange verify the
          # newly displaced object in `$iso_bin` matches before removing it so
          # a second concurrent update is NEVER discarded (Round 69 P2-9).
          _undo_dst_ok=0
          if [ "$_rb_used_src" = "pre" ]; then
            verify_pre_bin_matches_orig "$rbin" "$dst" "$backup_bin" && _undo_dst_ok=1
          else
            verify_backup_matches_orig "$rbin" "$dst" && _undo_dst_ok=1
          fi
          if [ "$_undo_dst_ok" -eq 1 ] && atomic_exchange "$iso_bin" "$dst" 2>/dev/null; then
            _undo_iso_ok=0
            if [ "$_rb_used_src" = "pre" ]; then
              verify_pre_bin_matches_orig "$rbin" "$iso_bin" "$backup_bin" && _undo_iso_ok=1
            else
              verify_backup_matches_orig "$rbin" "$iso_bin" && _undo_iso_ok=1
            fi
            if [ "$_undo_iso_ok" -eq 1 ]; then
              rm -f "$iso_bin" 2>/dev/null || true
              printf 'error: %s was modified or replaced externally before rollback; restored external object and left backup at %s\n' \
                "$dst" "$backup_bin" >&2
            else
              printf 'error: %s changed again during rollback undo; preserved second concurrent object at %s\n' \
                "$dst" "$iso_bin" >&2
            fi
          else
            printf 'error: %s was modified or replaced externally before rollback; preserved displaced external object at %s\n' \
              "$dst" "$iso_bin" >&2
          fi
          continue
        fi

        # Verify the newly restored live destination `$dst` (contents, inode/sig,
        # AND permissions) for BOTH preferred `pre` restoration AND `backup`
        # fallback BEFORE cleanup deletes remaining recovery copies (Round 56
        # P2-1, Round 57 P2-1, Round 58 P3-1, Round 71 P2-2, Round 72 P2-2).
        if [ "$_rb_used_src" = "pre" ]; then
          if ! verify_pre_bin_matches_orig "$rbin" "$dst" "$backup_bin"; then
            ROLLBACK_FAILED=1
            printf 'error: restored destination %s for %s failed post-exchange original verification; preserving backup at %s\n' \
              "$dst" "$rbin" "$backup_bin" >&2 || true
          fi
        elif [ "$_rb_used_src" = "backup" ]; then
          if ! verify_backup_matches_orig "$rbin" "$dst"; then
            ROLLBACK_FAILED=1
            printf 'error: restored destination %s for %s failed post-exchange backup verification; preserving remaining recovery copy at %s\n' \
              "$dst" "$rbin" "$pre_bin" >&2 || true
          elif [ "$_pre_verified_before_restore" -eq 1 ] \
            && { [ -e "$pre_bin" ] || [ -L "$pre_bin" ]; }; then
            if verify_pre_bin_matches_orig "$rbin" "$pre_bin" "$backup_bin"; then
              rm -f "$pre_bin" 2>/dev/null || true
            else
              ROLLBACK_FAILED=1
              printf 'error: isolated pre-install file %s for %s changed before cleanup; preserving it untouched\n' \
                "$pre_bin" "$rbin" >&2 || true
            fi
          fi
        fi

        # Re-verify `$iso_bin` identity, permissions, and high-res modification
        # metadata immediately before deleting it (Round 60 P2-6, Round 73 P2-11).
        _iso_cur_ino="$(file_inode "$iso_bin" || true)"
        _iso_cur_sig="$(file_stat_sig "$iso_bin" || true)"
        _iso_cur_mode="$(file_mode "$iso_bin" 2>/dev/null || true)"
        if [ ! -L "$iso_bin" ] && [ -f "$iso_bin" ] \
          && [ -n "$_iso_cur_ino" ] && [ "$_iso_cur_ino" = "$_ref_ino" ] \
          && [ -n "$_ref_mode" ] && [ "$_iso_cur_mode" = "$_ref_mode" ] \
          && [ -n "$_iso_sig2" ] && [ "$_iso_cur_sig" = "$_iso_sig2" ]; then
          if ! rm -f "$iso_bin"; then
            ROLLBACK_FAILED=1
            printf 'error: failed to remove isolated staged binary %s during rollback\n' "$iso_bin" >&2 || true
          fi
        else
          ROLLBACK_FAILED=1
          printf 'error: isolated staged binary %s for %s changed concurrently before rollback cleanup; preserving it untouched\n' \
            "$iso_bin" "$rbin" >&2 || true
        fi
        remove_staged_new_if_ours "$staged_new" "$_ref_ino" "$_ref_sha" "$_ref_mode" || true
        continue
      fi

      # Fresh-install rollback (`_rb_orig_kind == "absent"`): no pre-existing
      # live command existed at `$dst`. Re-verify `$dst` is still our staged
      # regular file with its exact staged mode before isolating it into private
      # staging for verification and unlink (Round 31 P2-8, Round 73 P2-11).
      if [ -L "$dst" ] || [ ! -f "$dst" ] \
        || [ "$(file_inode "$dst" || true)" != "$_ref_ino" ] \
        || [ -z "$_ref_mode" ] \
        || [ "$(file_mode "$dst" 2>/dev/null || true)" != "$_ref_mode" ]; then
        ROLLBACK_FAILED=1
        printf 'error: %s was modified, removed, or replaced externally before rollback; leaving destination untouched\n' "$dst" >&2
        continue
      fi

      if ! exact_replace "$dst" "$iso_bin"; then
        ROLLBACK_FAILED=1
        printf 'error: failed to isolate %s during rollback; leaving destination untouched\n' "$dst" >&2
        continue
      fi

      _iso_owned=0
      _iso_sig2=""
      if [ ! -L "$iso_bin" ] && [ -f "$iso_bin" ] && [ -n "$_ref_mode" ]; then
        _iso_sig1="$(file_stat_sig "$iso_bin" || true)"
        _iso_ino1="$(file_inode "$iso_bin" || true)"
        _iso_mode1="$(file_mode "$iso_bin" 2>/dev/null || true)"
        _iso_sha="$(sha256_file "$iso_bin" 2>/dev/null || true)"
        _iso_sig2="$(file_stat_sig "$iso_bin" || true)"
        _iso_ino2="$(file_inode "$iso_bin" || true)"
        _iso_mode2="$(file_mode "$iso_bin" 2>/dev/null || true)"
        if [ ! -L "$iso_bin" ] && [ -f "$iso_bin" ] \
          && [ -n "$_iso_ino1" ] && [ "$_iso_ino1" = "$_ref_ino" ] \
          && [ "$_iso_ino2" = "$_ref_ino" ] \
          && [ "$_iso_mode1" = "$_ref_mode" ] && [ "$_iso_mode2" = "$_ref_mode" ] \
          && [ -n "$_iso_sig1" ] && [ "$_iso_sig1" = "$_iso_sig2" ] \
          && is_valid_sha256 "$_iso_sha" && [ "$_iso_sha" = "$_ref_sha" ]; then
          _iso_owned=1
        fi
      fi

      if [ "$_iso_owned" -ne 1 ]; then
        ROLLBACK_FAILED=1
        if restore_path_if_absent "$iso_bin" "$dst"; then
          printf 'error: %s was modified or replaced externally before rollback; restored external object and left backup at %s\n' \
            "$dst" "$backup_bin" >&2
        else
          printf 'error: %s was modified or replaced externally before rollback; preserved displaced external object at %s\n' \
            "$dst" "$iso_bin" >&2
        fi
        continue
      fi

      _iso_cur_ino="$(file_inode "$iso_bin" || true)"
      _iso_cur_sig="$(file_stat_sig "$iso_bin" || true)"
      _iso_cur_mode="$(file_mode "$iso_bin" 2>/dev/null || true)"
      if [ ! -L "$iso_bin" ] && [ -f "$iso_bin" ] \
        && [ -n "$_iso_cur_ino" ] && [ "$_iso_cur_ino" = "$_ref_ino" ] \
        && [ -n "$_ref_mode" ] && [ "$_iso_cur_mode" = "$_ref_mode" ] \
        && [ -n "$_iso_sig2" ] && [ "$_iso_cur_sig" = "$_iso_sig2" ]; then
        if ! rm -f "$iso_bin"; then
          ROLLBACK_FAILED=1
          printf 'error: failed to remove isolated staged binary %s during rollback\n' "$iso_bin" >&2 || true
        fi
      else
        ROLLBACK_FAILED=1
        printf 'error: isolated staged binary %s for %s changed concurrently before rollback cleanup; preserving it untouched\n' \
          "$iso_bin" "$rbin" >&2 || true
      fi
      remove_staged_new_if_ours "$staged_new" "$_ref_ino" "$_ref_sha" "$_ref_mode" || true
    done
    if [ "$ROLLBACK_FAILED" -eq 0 ]; then
      printf 'note: rolled back partial installation in %s\n' "$INSTALL_DIR_ABS" >&2 || true
    else
      printf 'error: rollback in %s was incomplete; inspect remaining files manually\n' "$INSTALL_DIR_ABS" >&2 || true
    fi
  fi
}
flock_fd_nb() {
  # Try every available flock backend in order (do NOT stop if an earlier
  # wrapper/shim fails!) so a broken `flock` binary never masks working
  # python3/perl flock support (Round 69 P2-10, Round 70 P2-3, Round 72 P2-3).
  # Return codes: 0 = locked, 2 = definitely contended (EAGAIN/EWOULDBLOCK),
  # 1 = no working flock backend available.
  _ffd_num="$1"
  if command -v flock >/dev/null 2>&1; then
    _ff9_rc=0
    flock -n -E 42 "$_ffd_num" 2>/dev/null || _ff9_rc=$?
    if [ "$_ff9_rc" -eq 0 ]; then
      return 0
    elif [ "$_ff9_rc" -eq 42 ]; then
      return 2
    fi
  fi
  if command -v python3 >/dev/null 2>&1; then
    _ff9_rc=0
    python3 -c '
import errno, fcntl, sys
fd = int(sys.argv[1])
try:
    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
except OSError as e:
    sys.exit(2 if e.errno in (errno.EAGAIN, errno.EWOULDBLOCK) else 1)
' "$_ffd_num" 2>/dev/null || _ff9_rc=$?
    if [ "$_ff9_rc" -eq 0 ]; then
      return 0
    elif [ "$_ff9_rc" -eq 2 ]; then
      return 2
    fi
  fi
  if command -v perl >/dev/null 2>&1; then
    _ff9_rc=0
    perl -e '
use Errno qw(EAGAIN EWOULDBLOCK);
use Fcntl qw(:flock);
my $fd = int($ARGV[0]);
open(my $fh, ">&=", $fd) or exit 1;
if (!flock($fh, LOCK_EX | LOCK_NB)) {
  exit(($!{EAGAIN} || $!{EWOULDBLOCK}) ? 2 : 1);
}
' -- "$_ffd_num" 2>/dev/null || _ff9_rc=$?
    if [ "$_ff9_rc" -eq 0 ]; then
      return 0
    elif [ "$_ff9_rc" -eq 2 ]; then
      return 2
    fi
  fi
  return 1
}

flock_fd9_nb() {
  flock_fd_nb 9
}

# One bounded nonblocking read obtains both fields from the same regular
# inode. With no working interpreter, callers must decline pathname reads.
owner_metadata_io() {
  if command -v python3 >/dev/null 2>&1; then
    if python3 -c '
import os, stat, sys
mode, path = sys.argv[1:3]
flags = os.O_NOFOLLOW | os.O_NONBLOCK
if mode == "create":
    fd = os.open(path, flags | os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    data = ("\n".join(sys.argv[3:5]) + "\n").encode("ascii")
    if os.write(fd, data) != len(data):
        sys.exit(1)
else:
    fd = os.open(path, flags | os.O_RDONLY)
    if not stat.S_ISREG(os.fstat(fd).st_mode):
        sys.exit(1)
    raw = os.read(fd, 513)
    if len(raw) > 512:
        sys.exit(1)
    pid, token, *_ = (raw.decode("ascii").split("\n") + [""])
    if ":" in pid:
        sys.exit(1)
    print(pid + ":" + token)
os.close(fd)
' "$@" 2>/dev/null; then
      return 0
    fi
  fi
  if command -v perl >/dev/null 2>&1; then
    perl -e '
use Fcntl qw(O_RDONLY O_WRONLY O_CREAT O_EXCL O_NOFOLLOW O_NONBLOCK);
my ($mode, $path, $pid, $tok) = @ARGV;
my $flags = O_NOFOLLOW | O_NONBLOCK;
if ($mode eq "create") {
  sysopen(my $fh, $path, $flags | O_WRONLY | O_CREAT | O_EXCL, 0600) or exit 1;
  my $data = "$pid\n$tok\n";
  (syswrite($fh, $data) // 0) == length($data) or exit 1;
  close($fh) or exit 1;
} else {
  sysopen(my $fh, $path, $flags | O_RDONLY) or exit 1;
  -f $fh or exit 1;
  my $size = sysread($fh, my $raw, 513);
  defined($size) && $size <= 512 && $raw !~ /[^\x00-\x7f]/ or exit 1;
  my ($pid, $tok) = split(/\n/, $raw, 3);
  $pid //= "";
  $tok //= "";
  $pid !~ /:/ or exit 1;
  print "$pid:$tok\n";
}
' -- "$@" 2>/dev/null
    return $?
  fi
  return 1
}

read_owner_metadata_nonblocking() {
  owner_metadata_io read "$1"
}

owner_identity() {
  if _oi_id="$(stat -c '%d:%i' "$1" 2>/dev/null)"; then
    printf '%s' "$_oi_id"
  else
    stat -f '%d:%i' "$1" 2>/dev/null
  fi
}

verify_lock_ownership() {
  _vlo_dir="$1"
  _vlo_owner="$_vlo_dir/owner"
  [ -d "$_vlo_dir" ] && [ ! -L "$_vlo_dir" ] || return 1
  [ -f "$_vlo_owner" ] && [ ! -L "$_vlo_owner" ] || return 1
  [ -n "${LOCK_OWNER_PRIVATE:-}" ] && [ -n "${LOCK_OWNER_TOKEN:-}" ] || return 1
  _vlo_ref="${LOCK_OWNER_IDENTITY:-}"
  [ -n "$_vlo_ref" ] || return 1
  [ "$(owner_identity "$_vlo_owner")" = "$_vlo_ref" ] || return 1
  if _vlo_meta="$(read_owner_metadata_nonblocking "$_vlo_owner")"; then
    [ "$_vlo_meta" = "$$:$LOCK_OWNER_TOKEN" ] || return 1
  else
    # In a minimal-PATH installation only read our private reference.
    # The shared pathname is checked for identity and never opened by sh.
    [ "$(owner_identity "$LOCK_OWNER_PRIVATE/owner")" = "$_vlo_ref" ] || return 1
    _vlo_meta="$(cat "$LOCK_OWNER_PRIVATE/owner")" || return 1
    [ "$_vlo_meta" = "$$
$LOCK_OWNER_TOKEN" ] || return 1
  fi
  [ "$(owner_identity "$_vlo_owner")" = "$_vlo_ref" ]
}

close_lock_owner() {
  if [ "${LOCK_FD_OPEN:-0}" -eq 1 ]; then
    LOCK_FD_OPEN=0
    exec 9>&-
  fi
  if [ -n "${LOCK_OWNER_PRIVATE:-}" ]; then
    rm -f "$LOCK_OWNER_PRIVATE/owner" 2>/dev/null || true
    rmdir "$LOCK_OWNER_PRIVATE" 2>/dev/null || true
    LOCK_OWNER_PRIVATE=""
  fi
  LOCK_OWNER_TOKEN=""
  LOCK_OWNER_IDENTITY=""
}

publish_lock_owner_link() {
  if ln "$1" "$2/" 2>/dev/null; then
    return 0
  fi
  [ -d "$2" ] && [ ! -L "$2" ] || return 1
  if [ -e "$2/owner" ] || [ -L "$2/owner" ]; then
    return 1
  fi
  # Some installations cannot use ln(1). Reuse the exact-target link(2)
  # backends so the retained descriptor still refers to the published inode.
  if ATOMIC_LINK_MODE=python3 atomic_link_exact "$1" "$2/owner"; then
    return 0
  fi
  ATOMIC_LINK_MODE=perl atomic_link_exact "$1" "$2/owner"
}

attach_lock_owner() {
  _alo_dir="$1"
  _alo_nonce="$(date +%s 2>/dev/null || echo 0)-$$-${lock_tries:-0}"
  LOCK_OWNER_TOKEN="$$:$_alo_nonce"
  # Open the retained descriptor inside an exclusive private directory on
  # the destination filesystem before exposing its inode in the shared lock
  # directory. A hard link for the basename owner fails if it already exists.
  LOCK_OWNER_PRIVATE="$(umask 077 && mktemp -d "${_alo_dir%/*}/.cryochamber-owner.XXXXXX")" || return 1
  exec 9>"$LOCK_OWNER_PRIVATE/owner"
  LOCK_FD_OPEN=1
  _alo_flock_rc=0
  if ! printf '%s\n%s\n' "$$" "$LOCK_OWNER_TOKEN" >&9; then
    close_lock_owner
    return 1
  fi
  if ! LOCK_OWNER_IDENTITY="$(owner_identity "$LOCK_OWNER_PRIVATE/owner")"; then
    close_lock_owner
    return 1
  fi
  flock_fd9_nb || _alo_flock_rc=$?
  if [ "$_alo_flock_rc" -eq 2 ] || ! publish_lock_owner_link "$LOCK_OWNER_PRIVATE/owner" "$_alo_dir" \
    || ! verify_lock_ownership "$_alo_dir"; then
    close_lock_owner
    return 1
  fi
  return 0
}

release_reclaim_guard() {
  if [ -n "${RECLAIM_GUARD_DIR:-}" ]; then
    _rrg_dir="$RECLAIM_GUARD_DIR"
    if verify_reclaim_guard; then
      rm -f "$_rrg_dir/owner" 2>/dev/null || true
      rmdir "$_rrg_dir" 2>/dev/null || true
    fi
    RECLAIM_GUARD_DIR=""
    RECLAIM_GUARD_TOKEN=""
  fi
}

# Atomically reclaim a stale `<lock>.reclaim` guard directory and create our
# fresh guard while holding a non-blocking, identity-verified kernel `flock`
# on the stable never-unlinked `<lock>.reclaim.lock` file (`O_NOFOLLOW |
# O_NONBLOCK`, `S_ISREG(fstat)`, `lstat == fstat`). Refuses existing non-regular
# lock objects (e.g. FIFO/symlink/dir) without ever blocking (Round 72 P2-3,
# Round 73 P2-12).
#
# Return codes:
#   0 = stale guard reclaimed and replaced with our fresh guard
#   1 = contended or guard changed concurrently (retry after sleep)
#   2 = non-regular/hostile reclaim lock or no kernel flock backend available
reclaim_stale_guard_locked() {
  _rsg_flock="$1"
  _rsg_dir="$2"
  _rsg_my_pid="$3"
  _rsg_my_tok="$4"
  _rsg_old_pid="$5"
  _rsg_old_tok="$6"
  _rsg_expect_absent="$7"

  if [ -e "$_rsg_flock" ] || [ -L "$_rsg_flock" ]; then
    if [ -L "$_rsg_flock" ] || [ ! -f "$_rsg_flock" ]; then
      return 2
    fi
  fi

  if command -v python3 >/dev/null 2>&1; then
    _rsg_rc=0
    python3 -c '
import errno, fcntl, os, stat, sys
flock_path, guard_dir, my_pid, my_tok, old_pid, old_tok, exp_abs = sys.argv[1:8]
flags = os.O_RDWR | os.O_CREAT | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
old_umask = os.umask(0o077)
try:
    fd = os.open(flock_path, flags, 0o600)
except OSError as e:
    os.umask(old_umask)
    sys.exit(2)
os.umask(old_umask)
try:
    st_fd = os.fstat(fd)
    if not stat.S_ISREG(st_fd.st_mode):
        sys.exit(2)
    st_path = os.lstat(flock_path)
    if (st_path.st_dev, st_path.st_ino) != (st_fd.st_dev, st_fd.st_ino):
        sys.exit(2)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError as e:
        sys.exit(1 if e.errno in (errno.EAGAIN, errno.EWOULDBLOCK) else 2)
    owner_path = os.path.join(guard_dir, "owner")
    try:
        st_dir = os.lstat(guard_dir)
    except FileNotFoundError:
        st_dir = None
    except OSError:
        sys.exit(1)
    if st_dir is not None:
        if not stat.S_ISDIR(st_dir.st_mode):
            sys.exit(2)
        if exp_abs == "1":
            if os.path.lexists(owner_path):
                sys.exit(1)
        else:
            oflags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
            try:
                ofd = os.open(owner_path, oflags)
            except FileNotFoundError:
                sys.exit(1)
            except OSError:
                sys.exit(2)
            try:
                ost = os.fstat(ofd)
                if not stat.S_ISREG(ost.st_mode):
                    sys.exit(2)
                raw = os.read(ofd, 256).decode("ascii", "ignore")
            finally:
                os.close(ofd)
            lines = raw.splitlines()
            cur_pid = lines[0] if len(lines) >= 1 else ""
            cur_tok = lines[1] if len(lines) >= 2 else ""
            if cur_pid != old_pid or cur_tok != old_tok:
                sys.exit(1)
            os.unlink(owner_path)
        try:
            os.rmdir(guard_dir)
        except OSError:
            sys.exit(1)
    try:
        os.mkdir(guard_dir, 0o700)
    except OSError:
        sys.exit(1)
    cflags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_NONBLOCK
    try:
        cfd = os.open(owner_path, cflags, 0o600)
    except OSError:
        sys.exit(1)
    try:
        os.write(cfd, f"{my_pid}\n{my_tok}\n".encode("ascii"))
    finally:
        os.close(cfd)
    sys.exit(0)
finally:
    os.close(fd)
' "$_rsg_flock" "$_rsg_dir" "$_rsg_my_pid" "$_rsg_my_tok" "$_rsg_old_pid" "$_rsg_old_tok" "$_rsg_expect_absent" 2>/dev/null || _rsg_rc=$?
    if [ "$_rsg_rc" -eq 0 ] || [ "$_rsg_rc" -eq 1 ] || [ "$_rsg_rc" -eq 2 ]; then
      return "$_rsg_rc"
    fi
  fi

  if command -v perl >/dev/null 2>&1; then
    _rsg_rc=0
    perl -e '
use Errno qw(EAGAIN EWOULDBLOCK ENOENT);
use Fcntl qw(:flock O_RDWR O_RDONLY O_WRONLY O_CREAT O_EXCL O_NOFOLLOW O_NONBLOCK);
my ($flock_path, $guard_dir, $my_pid, $my_tok, $old_pid, $old_tok, $exp_abs) = @ARGV;
my $old_umask = umask(0077);
my $ok = sysopen(my $fh, $flock_path, O_RDWR | O_CREAT | O_NOFOLLOW | O_NONBLOCK, 0600);
umask($old_umask);
exit 2 unless $ok;
my @s_fd = stat($fh) or exit 2;
exit 2 unless -f $fh;
my @s_path = lstat($flock_path) or exit 2;
exit 2 unless $s_fd[0] == $s_path[0] && $s_fd[1] == $s_path[1];
if (!flock($fh, LOCK_EX | LOCK_NB)) {
  exit(($!{EAGAIN} || $!{EWOULDBLOCK}) ? 1 : 2);
}
my $owner_path = "$guard_dir/owner";
if (lstat($guard_dir)) {
  exit 2 unless -d _ && !-l _;
  if ($exp_abs eq "1") {
    exit 1 if lstat($owner_path);
  } else {
    sysopen(my $ofh, $owner_path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK) or exit($!{ENOENT} ? 1 : 2);
    exit 2 unless -f $ofh;
    my $buf = "";
    sysread($ofh, $buf, 256);
    close($ofh);
    my @lines = split(/\r?\n/, $buf);
    my $cur_pid = defined($lines[0]) ? $lines[0] : "";
    my $cur_tok = defined($lines[1]) ? $lines[1] : "";
    exit 1 unless $cur_pid eq $old_pid && $cur_tok eq $old_tok;
    unlink($owner_path) or exit 1;
  }
  rmdir($guard_dir) or exit 1;
}
mkdir($guard_dir, 0700) or exit 1;
sysopen(my $cfh, $owner_path, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_NONBLOCK, 0600) or exit 1;
print $cfh "$my_pid\n$my_tok\n";
close($cfh);
exit 0;
' -- "$_rsg_flock" "$_rsg_dir" "$_rsg_my_pid" "$_rsg_my_tok" "$_rsg_old_pid" "$_rsg_old_tok" "$_rsg_expect_absent" 2>/dev/null || _rsg_rc=$?
    if [ "$_rsg_rc" -eq 0 ] || [ "$_rsg_rc" -eq 1 ] || [ "$_rsg_rc" -eq 2 ]; then
      return "$_rsg_rc"
    fi
  fi

  # Decline automatic stale-guard reclamation when neither `python3` nor `perl`
  # is available for non-blocking, identity-verified kernel `flock`
  # (`O_NOFOLLOW | O_NONBLOCK` + `S_ISREG(fstat)` + `lstat == fstat`), avoiding
  # any blocking shell `exec` redirection race against a racing FIFO
  # (Round 72 P2-3, Round 73 P2-12, Round 74 P3-3).
  return 2
}

# Serialize all stale-lock reclamation paths (python3, perl, POSIX fallback,
# and empty-dir) behind an exclusive sibling `mkdir` guard `<lock>.reclaim`,
# serializing stale-guard cleanup itself under a non-blocking, identity-verified
# kernel lock on `<lock>.reclaim.lock` (Round 71 P2-3, Round 72 P2-3, Round 73 P2-12).
#
# Return codes:
#   0 = guard acquired exclusively
#   1 = temporarily busy / contended (retry after sleep)
#   2 = ambiguous/non-regular/unserialized `.reclaim` guard or lock artifact
acquire_reclaim_guard() {
  _arg_dir="$1"
  _arg_tries="$2"
  _arg_owner="${_arg_dir}/owner"
  _arg_flock_file="${_arg_dir}.lock"
  _arg_tok="$$:$(date +%s 2>/dev/null || echo 0):reclaim:${_arg_tries}"

  # Reject any existing non-regular reclaim lock artifact (FIFO, symlink, dir,
  # socket) IMMEDIATELY before opening or proceeding (Round 73 P2-12).
  if [ -e "$_arg_flock_file" ] || [ -L "$_arg_flock_file" ]; then
    if [ -L "$_arg_flock_file" ] || [ ! -f "$_arg_flock_file" ]; then
      return 2
    fi
  fi

  if ! command -v python3 >/dev/null 2>&1 && ! command -v perl >/dev/null 2>&1; then
    if [ -e "$_arg_dir" ] || [ -L "$_arg_dir" ] || [ "$_arg_tries" -ge 2 ]; then
      return 2
    fi
    return 1
  fi
  if (umask 077; mkdir "$_arg_dir") 2>/dev/null; then
    if owner_metadata_io create "$_arg_owner" "$$" "$_arg_tok"; then
      RECLAIM_GUARD_DIR="$_arg_dir"
      RECLAIM_GUARD_TOKEN="$_arg_tok"
      return 0
    fi
    rmdir "$_arg_dir" 2>/dev/null || true
    return 2
  fi

  # Guard directory already exists. Inspect its owner metadata safely.
  _arg_guard_is_stale=0
  _arg_expect_absent=0
  _arg_pid=""
  _arg_old_tok=""
  if [ -d "$_arg_dir" ] && [ ! -L "$_arg_dir" ]; then
    if [ -f "$_arg_owner" ] && [ ! -L "$_arg_owner" ]; then
      _arg_meta="$(read_owner_metadata_nonblocking "$_arg_owner")" || return 2
      _arg_pid="${_arg_meta%%:*}"
      _arg_old_tok="${_arg_meta#*:}"
      case "$_arg_pid" in
        ''|*[!0-9]*)
          if [ -z "$_arg_pid" ] && [ "$_arg_tries" -ge 3 ]; then
            _arg_guard_is_stale=1
          elif [ -n "$_arg_pid" ] && [ "$_arg_tries" -ge 2 ]; then
            # Malformed owner metadata: ambiguous guard.
            release_reclaim_guard
            return 2
          fi
          ;;
        *)
          _arg_alive=0
          _arg_kerr=""
          if _arg_kerr="$(kill -0 "$_arg_pid" 2>&1)"; then
            _arg_alive=1
          else
            case "$_arg_kerr" in
              *[Pp]erm*|*EPERM*) _arg_alive=1 ;;
            esac
          fi
          if [ "$_arg_alive" -eq 0 ] && command -v ps >/dev/null 2>&1 && ps -p "$_arg_pid" >/dev/null 2>&1; then
            _arg_alive=1
          fi
          if [ "$_arg_alive" -eq 0 ] && [ "$_arg_tries" -ge 2 ]; then
            _arg_guard_is_stale=1
          fi
          ;;
      esac
    elif [ ! -e "$_arg_owner" ] && [ ! -L "$_arg_owner" ] && [ "$_arg_tries" -ge 2 ]; then
      _arg_guard_is_stale=1
      _arg_expect_absent=1
    elif [ -L "$_arg_owner" ] || [ -e "$_arg_owner" ]; then
      release_reclaim_guard
      return 2
    fi
  elif [ -L "$_arg_dir" ] || [ -e "$_arg_dir" ]; then
    release_reclaim_guard
    return 2
  fi

  if [ "$_arg_guard_is_stale" -eq 1 ]; then
    _arg_rrc=0
    reclaim_stale_guard_locked "$_arg_flock_file" "$_arg_dir" "$$" "$_arg_tok" \
      "$_arg_pid" "$_arg_old_tok" "$_arg_expect_absent" || _arg_rrc=$?
    if [ "$_arg_rrc" -eq 0 ]; then
      RECLAIM_GUARD_DIR="$_arg_dir"
      RECLAIM_GUARD_TOKEN="$_arg_tok"
      return 0
    fi
    release_reclaim_guard
    return "$_arg_rrc"
  fi

  release_reclaim_guard
  return 1
}

verify_reclaim_guard() {
  [ -n "${RECLAIM_GUARD_DIR:-}" ] && [ -n "${RECLAIM_GUARD_TOKEN:-}" ] || return 1
  _vrg_meta="$(read_owner_metadata_nonblocking "$RECLAIM_GUARD_DIR/owner")" || return 1
  [ "$_vrg_meta" = "$$:$RECLAIM_GUARD_TOKEN" ]
}

# Safely reclaim an abandoned `.cryochamber-install.lock` directory stranded by
# SIGKILL or reboot: serialized under `<lock>.reclaim` across ALL reclamation
# backends (python3, perl, minimal-PATH POSIX, and empty-dir) so two competing
# reclaimers can NEVER remove another installer's newly acquired lock
# (Round 68 P3-2, Round 69 P2-10, Round 70 P3-2, Round 71 P2-3).
try_reclaim_abandoned_lock() {
  _trl_dir="$1"
  _trl_tries="$2"
  [ -d "$_trl_dir" ] && [ ! -L "$_trl_dir" ] || return 1
  _trl_owner="$_trl_dir/owner"
  if [ -L "$_trl_owner" ] || { [ -e "$_trl_owner" ] && [ ! -f "$_trl_owner" ]; }; then
    return 3
  fi
  _trl_guard="${_trl_dir}.reclaim"
  _trl_guard_rc=0
  acquire_reclaim_guard "$_trl_guard" "$_trl_tries" || _trl_guard_rc=$?
  if [ "$_trl_guard_rc" -ne 0 ]; then
    return "$_trl_guard_rc"
  fi
  _trl_ret=1
  if ! verify_reclaim_guard; then
    release_reclaim_guard
    return 1
  fi
  _trl_owner="${_trl_dir}/owner"
  if [ -L "$_trl_owner" ] || { [ -e "$_trl_owner" ] && [ ! -f "$_trl_owner" ]; }; then
    release_reclaim_guard
    return 3
  fi
  if [ -f "$_trl_owner" ] && [ ! -L "$_trl_owner" ]; then
    # Exit code contract for reclamation helpers:
    #   0 = reclaimed abandoned lock
    #   2 = definitely live / active lock (stop immediately, do not fall through)
    #   other = helper unavailable or broken (fall through to next backend)
    _trl_decided=0
    if command -v python3 >/dev/null 2>&1; then
      _trl_rc=0
      python3 -c '
import errno, fcntl, os, stat, sys, time
lock_dir, owner_path = sys.argv[1], sys.argv[2]
flags = os.O_RDWR | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
try:
    fd = os.open(owner_path, flags)
except OSError:
    sys.exit(2)
try:
    st_fd = os.fstat(fd)
    if not stat.S_ISREG(st_fd.st_mode):
        sys.exit(2)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        sys.exit(2)
    try:
        st_path = os.lstat(owner_path)
    except OSError:
        sys.exit(2)
    if (st_path.st_dev, st_path.st_ino) != (st_fd.st_dev, st_fd.st_ino):
        sys.exit(2)
    raw = os.read(fd, 256).decode("ascii", "ignore")
    first_line = raw.splitlines()[0].strip() if raw.splitlines() else ""
    age = time.time() - st_fd.st_mtime
    if first_line.isdigit():
        pid = int(first_line)
        alive = True
        try:
            os.kill(pid, 0)
        except OSError as e:
            if e.errno == errno.ESRCH:
                alive = False
        if alive:
            sys.exit(2)
    elif first_line:
        # Unrecognized non-empty owner metadata: refuse to reclaim.
        sys.exit(2)
    elif age < 2.0:
        sys.exit(2)
    os.unlink(owner_path)
    try:
        os.rmdir(lock_dir)
    except OSError:
        sys.exit(2)
    sys.exit(0)
finally:
    os.close(fd)
' "$_trl_dir" "$_trl_owner" 2>/dev/null || _trl_rc=$?
      if [ "$_trl_rc" -eq 0 ]; then
        _trl_ret=0
        _trl_decided=1
      elif [ "$_trl_rc" -eq 2 ]; then
        _trl_decided=1
      fi
    fi
    if [ "$_trl_decided" -eq 0 ] && command -v perl >/dev/null 2>&1; then
      _trl_rc=0
      perl -e '
use Fcntl qw(:flock O_RDWR O_NOFOLLOW O_NONBLOCK);
my ($lock_dir, $owner_path) = @ARGV;
sysopen(my $fh, $owner_path, O_RDWR | O_NOFOLLOW | O_NONBLOCK) or exit 2;
my @s1 = stat($fh) or exit 2;
exit 2 unless -f $fh;
flock($fh, LOCK_EX | LOCK_NB) or exit 2;
my @s2 = lstat($owner_path) or exit 2;
exit 2 unless $s1[0] == $s2[0] && $s1[1] == $s2[1];
my $buf = "";
sysread($fh, $buf, 256);
my ($first) = split(/\r?\n/, $buf);
$first = "" unless defined $first;
$first =~ s/^\s+|\s+$//g;
my $age = time() - $s1[9];
if ($first =~ /^\d+$/) {
  my $alive = kill(0, int($first)) || $!{EPERM};
  exit 2 if $alive;
} elsif ($first ne "") {
  exit 2;
} elsif ($age < 2) {
  exit 2;
}
unlink($owner_path) or exit 2;
rmdir($lock_dir) or exit 2;
exit 0;
' -- "$_trl_dir" "$_trl_owner" 2>/dev/null || _trl_rc=$?
      if [ "$_trl_rc" -eq 0 ]; then
        _trl_ret=0
        _trl_decided=1
      elif [ "$_trl_rc" -eq 2 ]; then
        _trl_decided=1
      fi
    fi
    # Decline automatic stale lock-owner reclamation when neither `python3` nor
    # `perl` is available for non-blocking, identity-verified kernel `flock`
    # (`O_NOFOLLOW | O_NONBLOCK` + `S_ISREG(fstat)` + `lstat == fstat`), avoiding
    # any blocking shell fd-8 read redirection race against a racing FIFO
    # (Round 74 P3-3, Round 75 P3-2).
    release_reclaim_guard
    return "$_trl_ret"
  fi
  if [ "$_trl_tries" -ge 2 ] && [ ! -e "$_trl_owner" ] && [ ! -L "$_trl_owner" ]; then
    # Empty directory stranded after SIGKILL before owner creation (or from an
    # older installer): verify mtime age >= 2s and remove via atomic `rmdir`
    # (which fails safely with ENOTEMPTY if a live installer created `owner`).
    _trl_stale=0
    _trl_checked=0
    if command -v python3 >/dev/null 2>&1; then
      _trl_rc=0
      python3 -c 'import os, sys, time; st = os.lstat(sys.argv[1]); sys.exit(0 if (time.time() - st.st_mtime) >= 2.0 else 2)' "$_trl_dir" 2>/dev/null || _trl_rc=$?
      if [ "$_trl_rc" -eq 0 ]; then
        _trl_stale=1
        _trl_checked=1
      elif [ "$_trl_rc" -eq 2 ]; then
        _trl_checked=1
      fi
    fi
    if [ "$_trl_checked" -eq 0 ] && command -v perl >/dev/null 2>&1; then
      _trl_rc=0
      perl -e 'my @s = lstat($ARGV[0]) or exit 2; exit((time() - $s[9]) >= 2 ? 0 : 2)' -- "$_trl_dir" 2>/dev/null || _trl_rc=$?
      if [ "$_trl_rc" -eq 0 ]; then
        _trl_stale=1
        _trl_checked=1
      elif [ "$_trl_rc" -eq 2 ]; then
        _trl_checked=1
      fi
    fi
    if [ "$_trl_checked" -eq 0 ]; then
      # `_trl_tries >= 2` already guaranteed >= 2 real `sleep 1` ticks.
      _trl_stale=1
    fi
    if [ "$_trl_stale" -eq 1 ] && verify_reclaim_guard; then
      rmdir "$_trl_dir" 2>/dev/null && _trl_ret=0
    fi
  fi
  release_reclaim_guard
  return "$_trl_ret"
}

release_lock() {
  if [ -n "$LOCK_DIR" ]; then
    _lock_to_release="$LOCK_DIR"
    LOCK_DIR=""
    if verify_lock_ownership "$_lock_to_release"; then
      rm -f "$_lock_to_release/owner" 2>/dev/null || true
      if ! rmdir "$_lock_to_release" 2>/dev/null; then
        printf 'warning: failed to remove install lock %s\n' "$_lock_to_release" >&2 || true
      fi
    fi
  fi
  close_lock_owner
}
cleanup() {
  # Mask signals BEFORE checking/setting CLEANUP_DONE so an arriving signal
  # cannot re-enter cleanup or bypass rollback and lock release (Round 57 P2-2, P3-1).
  trap '' EXIT INT TERM HUP PIPE
  set +e
  [ "$CLEANUP_DONE" -eq 1 ] && return 0
  CLEANUP_DONE=1
  rollback_install
  # Before deleting `$STAGE_DIR` after publication has started, verify that NO
  # surviving entry in `${STAGE_DIR}/new/` is an unclassified/displaced
  # non-installer object so an interrupted exchange can NEVER lose a concurrent
  # edit via cleanup (Round 72 P2-1). Before `INSTALL_STARTED=1`, no destination
  # exchange has occurred and preflight probes (e.g. `file_stat_sig`) may have
  # failed cleanly, so `$STAGE_DIR` only holds our own private staging files.
  if [ "$INSTALL_STARTED" -eq 1 ] && [ "$ROLLBACK_FAILED" -eq 0 ] && [ -n "$STAGE_DIR" ] && [ -d "${STAGE_DIR}/new" ]; then
    for _cl_new in "${STAGE_DIR}/new"/*; do
      [ -e "$_cl_new" ] || [ -L "$_cl_new" ] || continue
      _cl_base="${_cl_new##*/}"
      _cl_ino="$(cat "${STAGE_DIR}/ref/${_cl_base}.ino" 2>/dev/null || true)"
      _cl_sha="$(cat "${STAGE_DIR}/ref/${_cl_base}.sha256" 2>/dev/null || true)"
      _cl_mode="$(cat "${STAGE_DIR}/ref/${_cl_base}.mode" 2>/dev/null || true)"
      if ! is_staged_new_ours "$_cl_new" "$_cl_ino" "$_cl_sha" "$_cl_mode"; then
        ROLLBACK_FAILED=1
        printf 'error: staging entry %s is not positively verified as installer-owned; preserving %s\n' \
          "$_cl_new" "$STAGE_DIR" >&2 || true
      fi
    done
  fi
  if [ "$ROLLBACK_FAILED" -eq 0 ] && [ -n "$STAGE_DIR" ] && [ -d "$STAGE_DIR" ]; then
    if ! rm -rf "$STAGE_DIR"; then
      printf 'warning: failed to remove staging directory %s\n' "$STAGE_DIR" >&2 || true
    fi
  fi
  release_reclaim_guard
  release_lock
  if [ -n "$WORK_DIR" ] && [ -d "$WORK_DIR" ]; then
    if ! rm -rf "$WORK_DIR"; then
      printf 'warning: failed to remove temporary work directory %s\n' "$WORK_DIR" >&2 || true
    fi
  fi
}
on_signal() {
  trap '' EXIT INT TERM HUP PIPE
  cleanup
  exit 130
}
# Ignore SIGPIPE throughout the install transaction and cleanup so a closed
# stdout/stderr consumer pipe can never kill the shell before rollback and
# lock release run (Round 57 P2-2).
trap '' PIPE
trap cleanup EXIT
trap on_signal INT TERM HUP

WORK_DIR="$(mktemp -d)"
# Normalize relative `WORK_DIR` (e.g., `TMPDIR=-tmp` yielding `-tmp/tmp.XYZ`)
# by prefixing `./` so downstream `mkdir`, `rm`, `curl`, and `cd` never parse
# leading-dash work paths as option flags (Round 37 P3-3).
case "$WORK_DIR" in
  /*|./*) ;;
  *)      WORK_DIR="./${WORK_DIR}" ;;
esac

TARGET="$(detect_target)"

if [ -n "$VERSION" ]; then
  TAG="$(normalize_tag "$VERSION")"
else
  if [ -n "$BASE_URL" ]; then
    err "CRYO_VERSION or --version is required when CRYO_RELEASE_BASE_URL is set"
  fi
  say "Resolving latest Cryochamber release..."
  TAG="$(resolve_latest_tag)"
fi

ARCHIVE="cryochamber-${TAG}-${TARGET}.tar.gz"
CHECKSUM="${ARCHIVE}.sha256"

if [ -n "$BASE_URL" ]; then
  CLEAN_BASE="${BASE_URL%/}"
  validate_download_url "$CLEAN_BASE"
  ARCHIVE_URL="${CLEAN_BASE}/${ARCHIVE}"
  CHECKSUM_URL="${CLEAN_BASE}/${CHECKSUM}"
else
  ARCHIVE_URL="https://github.com/${REPO}/releases/download/${TAG}/${ARCHIVE}"
  CHECKSUM_URL="https://github.com/${REPO}/releases/download/${TAG}/${CHECKSUM}"
fi

say "Downloading ${ARCHIVE}..."
if ! download_file "$ARCHIVE_URL" "${WORK_DIR}/${ARCHIVE}"; then
  err "could not download ${ARCHIVE} from $(sanitize_url "$ARCHIVE_URL"). Prebuilt CLI binaries may not be published for ${TAG} (${TARGET}) yet — install from crates.io instead: cargo install cryochamber"
fi

if ! download_file "$CHECKSUM_URL" "${WORK_DIR}/${CHECKSUM}"; then
  err "could not download checksum file ${CHECKSUM} from $(sanitize_url "$CHECKSUM_URL"); refusing to install unverified binary"
fi

EXPECTED_SHA="$(awk 'NR==1 { print $1 }' < "${WORK_DIR}/${CHECKSUM}" | tr 'A-F' 'a-f')"
case "$EXPECTED_SHA" in
  [0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f])
    ;;
  *)
    err "malformed SHA-256 checksum in ${CHECKSUM}"
    ;;
esac

ACTUAL_SHA="$(sha256_file "${WORK_DIR}/${ARCHIVE}")" \
  || err "failed to compute SHA-256 checksum for ${ARCHIVE} (need sha256sum, shasum, or openssl)"
if ! is_valid_sha256 "$ACTUAL_SHA" || [ "$ACTUAL_SHA" != "$EXPECTED_SHA" ]; then
  err "SHA-256 mismatch for ${ARCHIVE} (expected ${EXPECTED_SHA}, got ${ACTUAL_SHA})"
fi
say "Verified SHA-256 checksum."

mkdir -p "${WORK_DIR}/extract"
# Open the archive BEFORE entering the subshell `cd -P` so relative `TMPDIR`
# paths (e.g. `TMPDIR=.`) resolve cleanly, and pass explicit `-f -` so GNU tar
# reads stdin rather than honoring `$TAPE`, while neither unquoting backslashes
# in `-C` (e.g. `\b`) nor parsing colons in `-f` as remote hosts (Round 35 P3-4,
# Round 36 P3-2, Round 37 P2-5).
( CDPATH="" cd -P -- "${WORK_DIR}/extract" && tar -xzf - ) < "${WORK_DIR}/${ARCHIVE}"

NESTED_SRC_DIR="${WORK_DIR}/extract/cryochamber-${TAG}-${TARGET}"
if [ -L "$NESTED_SRC_DIR" ]; then
  err "refusing archive with symlinked package directory in ${ARCHIVE}"
elif [ -d "$NESTED_SRC_DIR" ]; then
  SRC_DIR="$NESTED_SRC_DIR"
else
  SRC_DIR="${WORK_DIR}/extract"
fi
if [ -L "$SRC_DIR" ] || [ ! -d "$SRC_DIR" ]; then
  err "invalid extracted package directory in ${ARCHIVE}"
fi

# Validate all three non-empty regular binaries before modifying INSTALL_DIR so
# a malformed archive can never leave a partial or empty upgrade behind
# (Round 41 P3-1).
for bin in $BINARIES; do
  src_bin="${SRC_DIR}/${bin}"
  if [ -L "$src_bin" ] || [ ! -f "$src_bin" ] || [ ! -s "$src_bin" ]; then
    err "expected non-empty regular binary '${bin}' not found in ${ARCHIVE}"
  fi
done

mkdir -p -- "$INSTALL_DIR"
case "$INSTALL_DIR" in
  /*) INSTALL_DIR_NORM="$INSTALL_DIR" ;;
  *)  INSTALL_DIR_NORM="./${INSTALL_DIR}" ;;
esac
INSTALL_DIR_ABS_RAW="$(CDPATH= cd -P -- "$INSTALL_DIR_NORM" >/dev/null && pwd -P && printf x)"
INSTALL_DIR_ABS="${INSTALL_DIR_ABS_RAW%?}"
INSTALL_DIR_ABS="${INSTALL_DIR_ABS%"$NL"}"
case "$INSTALL_DIR_ABS" in
  ''|*"$NL"*)
    err "refusing resolved install directory containing a newline character"
    ;;
  *:*)
    err "refusing resolved install directory containing ':' (cannot be safely represented in POSIX PATH)"
    ;;
esac

# Serialize concurrent installations into the same destination directory using
# an atomic POSIX mkdir lock across backup, replacement, and rollback. Ignore
# INT/TERM/HUP (SIG_IGN is inherited across execve(2)) across the single atomic
# `mkdir` + `LOCK_DIR` assignment so even a process-group signal cannot kill
# external `mkdir` after directory creation and before ownership is recorded.
LOCK_CANDIDATE="${INSTALL_DIR_ABS}/.cryochamber-install.lock"
lock_tries=0
while :; do
  old_umask="$(umask)"
  trap '' INT TERM HUP
  umask 077
  lock_err=""
  if lock_err="$(mkdir "$LOCK_CANDIDATE" 2>&1)"; then
    if attach_lock_owner "$LOCK_CANDIDATE"; then
      LOCK_DIR="$LOCK_CANDIDATE"
      umask "$old_umask"
      trap on_signal INT TERM HUP
      break
    fi
    umask "$old_umask"
    trap on_signal INT TERM HUP
    lock_tries=$((lock_tries + 1))
    if [ "$lock_tries" -ge 30 ]; then
      err "another Cryochamber installation into '${INSTALL_DIR_ABS}' is in progress or lock ownership could not be established (lock: ${LOCK_CANDIDATE})"
    fi
    sleep 1
    continue
  fi
  umask "$old_umask"
  trap on_signal INT TERM HUP
  if [ ! -e "$LOCK_CANDIDATE" ] && [ ! -L "$LOCK_CANDIDATE" ]; then
    # A competing installer may have released the lock right between our failed
    # `mkdir` and this existence check; retry `mkdir` once immediately before
    # reporting a permission/filesystem error (Round 20 P3-4).
    old_umask="$(umask)"
    trap '' INT TERM HUP
    umask 077
    if lock_err="$(mkdir "$LOCK_CANDIDATE" 2>&1)"; then
      if attach_lock_owner "$LOCK_CANDIDATE"; then
        LOCK_DIR="$LOCK_CANDIDATE"
        umask "$old_umask"
        trap on_signal INT TERM HUP
        break
      fi
      umask "$old_umask"
      trap on_signal INT TERM HUP
      lock_tries=$((lock_tries + 1))
      if [ "$lock_tries" -ge 30 ]; then
        err "another Cryochamber installation into '${INSTALL_DIR_ABS}' is in progress or lock ownership could not be established (lock: ${LOCK_CANDIDATE})"
      fi
      sleep 1
      continue
    fi
    umask "$old_umask"
    trap on_signal INT TERM HUP
    if [ ! -e "$LOCK_CANDIDATE" ] && [ ! -L "$LOCK_CANDIDATE" ]; then
      err "cannot create install lock '${LOCK_CANDIDATE}': ${lock_err:-permission denied or directory not writable}"
    fi
  fi
  _reclaim_rc=0
  try_reclaim_abandoned_lock "$LOCK_CANDIDATE" "$lock_tries" || _reclaim_rc=$?
  if [ "$_reclaim_rc" -eq 0 ]; then
    continue
  elif [ "$_reclaim_rc" -eq 2 ]; then
    err "refusing automatic reclamation of ambiguous or stale lock guard '${LOCK_CANDIDATE}.reclaim' without kernel flock serialization (lock: ${LOCK_CANDIDATE}); verify no installer is running and remove both directories manually"
  elif [ "$_reclaim_rc" -eq 3 ]; then
    err "refusing automatic reclamation of non-regular or symlinked lock owner '${LOCK_CANDIDATE}/owner'; verify no installer is running and inspect '${LOCK_CANDIDATE}' manually"
  fi
  lock_tries=$((lock_tries + 1))
  if [ "$lock_tries" -ge 30 ]; then
    err "another Cryochamber installation into '${INSTALL_DIR_ABS}' is in progress (lock: ${LOCK_CANDIDATE})"
  fi
  sleep 1
done

# Preflight all three destination paths under the destination lock: reject
# directories / directory symlinks (`mv -f` would move inside them) and special
# files such as FIFOs (`cp -Pp` during backup would block while holding the lock).
for bin in $BINARIES; do
  dest_bin="${INSTALL_DIR_ABS}/${bin}"
  if [ -d "$dest_bin" ]; then
    err "refusing to install '${bin}': destination '${dest_bin}' is an existing directory or directory symlink"
  fi
  if [ -e "$dest_bin" ] && [ ! -L "$dest_bin" ] && [ ! -f "$dest_bin" ]; then
    err "refusing to install '${bin}': destination '${dest_bin}' is not a regular file or symlink"
  fi
done

# Stage inside a private 0700 temp directory on the destination filesystem so
# rename(2) is atomic and immune to predictable-filename symlink attacks.
# Existing binaries are backed up into STAGE_DIR/backup with `cp -Pp` (preserving
# symlinks and original permission modes even under restrictive umasks) so a
# failed or interrupted replacement sequence rolls back cleanly.
STAGE_DIR="$(umask 077 && mktemp -d "${INSTALL_DIR_ABS}/.cryochamber-install.XXXXXX")"
mkdir -p "${STAGE_DIR}/new" "${STAGE_DIR}/backup" "${STAGE_DIR}/ref" "${STAGE_DIR}/iso" "${STAGE_DIR}/orig" "${STAGE_DIR}/pre"
# Probe exact-target rename(2) AND atomic no-replace hard-link/symlink support
# directly inside the private 0700 destination staging directory BEFORE modifying
# any existing binary — independent of temporary filesystem capabilities
# (Round 33 P2-1/P2-2, Round 34 P3-2).
probe_exact_replace_mode "${STAGE_DIR}/iso"
for bin in $BINARIES; do
  cp "${SRC_DIR}/${bin}" "${STAGE_DIR}/new/${bin}"
  chmod 755 "${STAGE_DIR}/new/${bin}"
  if [ -L "${STAGE_DIR}/new/${bin}" ] || [ ! -f "${STAGE_DIR}/new/${bin}" ] || [ ! -s "${STAGE_DIR}/new/${bin}" ] || [ ! -x "${STAGE_DIR}/new/${bin}" ]; then
    err "staged binary '${bin}' is missing, empty, or not executable"
  fi
  # Retain unconditional staged-file inode identity + validated 64-hex SHA-256
  # digest (plus a pinning hard link when supported by the filesystem) so
  # rollback and post-move commit verification NEVER rely on content-only
  # matching or empty digests (Round 29 P2-7, Round 30 P2-7/P2-9, Round 32 P2-6).
  _staged_ino="$(file_inode "${STAGE_DIR}/new/${bin}")" || err "could not determine inode of staged binary '${bin}'"
  printf '%s\n' "$_staged_ino" > "${STAGE_DIR}/ref/${bin}.ino"
  atomic_link_exact "${STAGE_DIR}/new/${bin}" "${STAGE_DIR}/ref/${bin}" || true
  _staged_sha="$(sha256_file "${STAGE_DIR}/new/${bin}")" \
    || err "failed to compute SHA-256 digest of staged binary '${bin}'"
  printf '%s\n' "$_staged_sha" > "${STAGE_DIR}/ref/${bin}.sha256"
  backup_existing_dest "$bin"
done
# Probe high-resolution (subsecond) file metadata support against a staged
# regular file BEFORE setting INSTALL_STARTED=1 or modifying INSTALL_DIR_ABS so
# a host lacking python3, GNU stat %.9Y, BSD stat %Fm, and Perl Time::HiRes
# fails cleanly with zero partial installation (Round 61 P2-1).
if ! file_stat_sig "${STAGE_DIR}/new/cryo" >/dev/null 2>&1; then
  err "cannot verify subsecond file modification metadata (requires python3, GNU stat %.9Y, BSD stat %Fm, or Perl Time::HiRes); refusing to modify '${INSTALL_DIR_ABS}'"
fi
# Verify EVERY staged binary STILL has the exact intended `755` permission
# mode BEFORE `INSTALL_STARTED=1` and record `755` into `ref/<bin>.mode` so a
# permission change occurring between `chmod 755` and the mode-capture loop is
# NEVER adopted as the expected baseline (Round 73 P2-11, Round 74 P3-2).
for bin in $BINARIES; do
  _staged_mode="$(file_mode "${STAGE_DIR}/new/${bin}" 2>/dev/null || true)"
  if [ -z "$_staged_mode" ]; then
    err "cannot verify file permission modes (requires python3, stat, or perl); refusing to modify '${INSTALL_DIR_ABS}'"
  fi
  if [ "$_staged_mode" != "755" ]; then
    err "staged binary '${bin}' has unexpected permission mode '${_staged_mode}' (expected 755); refusing to modify '${INSTALL_DIR_ABS}'"
  fi
  printf '755\n' > "${STAGE_DIR}/ref/${bin}.mode"
done
# Require kernel two-path atomic exchange (`renameat2(RENAME_EXCHANGE)` /
# `renamex_np(RENAME_SWAP)`) before modifying ANY pre-existing binary so in-place
# upgrades and rollbacks simultaneously preserve continuous live-command
# availability AND never overwrite concurrent replacements. Fresh installs into
# absent destinations continue to work on minimal PATH via atomic no-replace
# publication (Round 70 P2-4, Round 70 P2-5).
_needs_inplace_replace=0
for bin in $BINARIES; do
  if [ "$(cat "${STAGE_DIR}/orig/${bin}.kind")" != "absent" ]; then
    _needs_inplace_replace=1
    break
  fi
done
if [ "$_needs_inplace_replace" -eq 1 ] && [ -z "$ATOMIC_EXCHANGE_MODE" ]; then
  err "refusing in-place upgrade in '${INSTALL_DIR_ABS}' without kernel atomic exchange support (requires python3 on Linux/macOS or perl on Linux with renameat2/renamex_np so live commands remain continuously available and concurrent replacements are never overwritten)"
fi
# Re-verify exclusive lock ownership immediately before entering the publication
# transaction (Round 70 P2-3).
if ! verify_lock_ownership "$LOCK_DIR"; then
  err "lost exclusive install lock ownership before publication (lock: ${LOCK_DIR}); refusing to modify '${INSTALL_DIR_ABS}'"
fi
INSTALL_STARTED=1
for bin in $BINARIES; do
  dst="${INSTALL_DIR_ABS}/${bin}"
  orig_kind="$(cat "${STAGE_DIR}/orig/${bin}.kind")"
  pre_bin="${STAGE_DIR}/pre/${bin}"
  backup_bin="${STAGE_DIR}/backup/${bin}"

  # Bind publication to the originally inspected destination identity and
  # contents so concurrent updates between backup and publication are NEVER
  # discarded or overwritten by an older backup (Round 32 P2-4).
  if [ "$orig_kind" = "absent" ]; then
    REPLACED_BINS="${REPLACED_BINS} ${bin}"
    if ! atomic_publish_no_replace "${STAGE_DIR}/new/${bin}" "$dst"; then
      err "failed to install '${bin}' into '${INSTALL_DIR_ABS}' (destination may have been created concurrently); attempting rollback"
    fi
  else
    # Quick non-destructive check before isolating `dst`.
    if [ -d "$dst" ]; then
      err "refusing to install '${bin}': destination '${dst}' became a directory or directory symlink before replacement"
    fi
    if [ "$orig_kind" = "file" ]; then
      _orig_ino="$(cat "${STAGE_DIR}/orig/${bin}.ino")"
      _orig_sha="$(cat "${STAGE_DIR}/orig/${bin}.sha256")"
      if [ -L "$dst" ] || [ ! -f "$dst" ] || [ "$(file_inode "$dst" || true)" != "$_orig_ino" ]; then
        err "refusing to overwrite '${dst}': destination changed concurrently since backup; attempting rollback"
      fi
    elif [ "$orig_kind" = "symlink" ]; then
      if [ ! -L "$dst" ] || ! same_symlink_target "$dst" "${STAGE_DIR}/orig/${bin}.link"; then
        err "refusing to overwrite '${dst}': symlink changed concurrently since backup; attempting rollback"
      fi
    else
      err "internal error: unexpected backup kind '${orig_kind}' for '${bin}'"
    fi

    # Record replacement intent BEFORE mutating `dst` so a signal in the
    # publish window still rolls back atomically. Because in-place upgrades
    # preflight `ATOMIC_EXCHANGE_MODE` before `INSTALL_STARTED=1`, every
    # pre-existing destination is swapped via single-syscall atomic exchange
    # (`renameat2(RENAME_EXCHANGE)` / `renamex_np(RENAME_SWAP)`) so live
    # commands NEVER vanish AND concurrent replacements are atomically captured
    # in `$pre_bin` (Round 68 P2-25, Round 70 P2-4).
    REPLACED_BINS="${REPLACED_BINS} ${bin}"
    if [ -z "$ATOMIC_EXCHANGE_MODE" ]; then
      err "internal error: missing kernel atomic exchange support for in-place upgrade of '${dst}'; attempting rollback"
    fi
    if ! atomic_exchange "${STAGE_DIR}/new/${bin}" "$dst" "$pre_bin"; then
      err "failed to atomically exchange '${bin}' into '${INSTALL_DIR_ABS}'; attempting rollback"
    fi
    # Verify the displaced original matches our exact recorded pre-install
    # identity and contents; if `$dst` changed concurrently right before the
    # exchange, atomically swap the concurrent update right back into `$dst`
    # AND verify the newly displaced `$pre_bin` matches our staged binary
    # before removing it so a second concurrent update is NEVER discarded
    # (Round 68 P2-25, Round 69 P2-9).
    if ! verify_pre_bin_matches_orig "$bin" "$pre_bin" "$backup_bin"; then
      _exp_ino_rb="$(cat "${STAGE_DIR}/ref/${bin}.ino" 2>/dev/null || true)"
      _exp_sha_rb="$(cat "${STAGE_DIR}/ref/${bin}.sha256" 2>/dev/null || true)"
      _exp_mode_rb="$(cat "${STAGE_DIR}/ref/${bin}.mode" 2>/dev/null || true)"
      if [ ! -L "$dst" ] && [ -f "$dst" ] && [ -n "$_exp_ino_rb" ] && [ -n "$_exp_mode_rb" ] \
        && [ "$(file_inode "$dst" || true)" = "$_exp_ino_rb" ] \
        && [ "$(file_mode "$dst" 2>/dev/null || true)" = "$_exp_mode_rb" ] \
        && atomic_exchange "$pre_bin" "$dst"; then
        _undo_owned=0
        if [ ! -L "$pre_bin" ] && [ -f "$pre_bin" ]; then
          _u_sig1="$(file_stat_sig "$pre_bin" || true)"
          _u_ino1="$(file_inode "$pre_bin" || true)"
          _u_mode1="$(file_mode "$pre_bin" 2>/dev/null || true)"
          _u_sha="$(sha256_file "$pre_bin" 2>/dev/null || true)"
          _u_sig2="$(file_stat_sig "$pre_bin" || true)"
          _u_ino2="$(file_inode "$pre_bin" || true)"
          _u_mode2="$(file_mode "$pre_bin" 2>/dev/null || true)"
          if [ ! -L "$pre_bin" ] && [ -f "$pre_bin" ] \
            && [ "$_u_ino1" = "$_exp_ino_rb" ] && [ "$_u_ino2" = "$_exp_ino_rb" ] \
            && [ "$_u_mode1" = "$_exp_mode_rb" ] && [ "$_u_mode2" = "$_exp_mode_rb" ] \
            && [ -n "$_u_sig1" ] && [ "$_u_sig1" = "$_u_sig2" ] \
            && is_valid_sha256 "$_u_sha" && [ "$_u_sha" = "$_exp_sha_rb" ]; then
            _undo_owned=1
          fi
        fi
        if [ "$_undo_owned" -eq 1 ]; then
          rm -f "$pre_bin" 2>/dev/null || true
          err "refusing to overwrite '${dst}': destination changed concurrently during exchange (restored concurrent update); attempting rollback"
        else
          ROLLBACK_FAILED=1
          err "refusing to overwrite '${dst}': destination changed again during exchange undo (preserved second concurrent object at ${pre_bin}); attempting rollback"
        fi
      else
        ROLLBACK_FAILED=1
        err "refusing to overwrite '${dst}': destination changed concurrently during exchange (preserved displaced object at ${pre_bin}); attempting rollback"
      fi
    fi
  fi

  # Verify immediately after publication (non-blocking verified-object hash +
  # 64-hex check + post-hash inode recheck) (Round 31 P2-8, Round 32 P2-5/P2-6).
  _exp_ino="$(cat "${STAGE_DIR}/ref/${bin}.ino")"
  _exp_sha="$(cat "${STAGE_DIR}/ref/${bin}.sha256")"
  if ! verify_published_dest "$dst" "$_exp_ino" "$_exp_sha" "$bin"; then
    err "post-move verification failed for '${dst}' (destination may have been replaced concurrently); attempting rollback"
  fi
done
# Step 1 (non-destructive): Verify every isolated original BEFORE deleting
# anything and BEFORE final published-destination verification so a concurrent
# destination removal/replacement during this hash pass still rolls back with
# all recovery files intact (Round 58 P2-9, Round 59 P2-6/P2-7).
_commit_changed_bins=""
for bin in $REPLACED_BINS; do
  pre_bin="${STAGE_DIR}/pre/${bin}"
  backup_bin="${STAGE_DIR}/backup/${bin}"
  sig_file="${STAGE_DIR}/orig/${bin}.verified_sig"
  if [ -e "$pre_bin" ] || [ -L "$pre_bin" ]; then
    if ! verify_pre_bin_matches_orig "$bin" "$pre_bin" "$backup_bin" "$sig_file"; then
      _commit_changed_bins="${_commit_changed_bins} ${bin}"
    fi
  fi
done
# Step 2: Final verification across all three published destinations immediately
# before committing (AFTER the isolated-original hash pass), recording each
# destination's verified high-resolution metadata signature (Round 59 P2-6,
# Round 60 P2-5).
for bin in $BINARIES; do
  dst="${INSTALL_DIR_ABS}/${bin}"
  _exp_ino="$(cat "${STAGE_DIR}/ref/${bin}.ino")"
  _exp_sha="$(cat "${STAGE_DIR}/ref/${bin}.sha256")"
  _dst_sig_file="${STAGE_DIR}/ref/${bin}.verified_sig"
  if ! verify_published_dest "$dst" "$_exp_ino" "$_exp_sha" "$bin" "$_dst_sig_file"; then
    err "pre-commit verification failed for '${dst}'; attempting rollback"
  fi
done
# Step 2b: Fast re-verification across all three published destinations AFTER
# the slow Step 2 hash pass and BEFORE discarding any recovery files or
# committing, so removing or modifying an earlier binary (e.g. `cryo`) while a
# later hash (`cryohub`) runs still rolls back with all recovery files intact
# (Round 60 P2-5).
for bin in $BINARIES; do
  dst="${INSTALL_DIR_ABS}/${bin}"
  _exp_ino="$(cat "${STAGE_DIR}/ref/${bin}.ino" 2>/dev/null || true)"
  _exp_sig="$(cat "${STAGE_DIR}/ref/${bin}.verified_sig" 2>/dev/null || true)"
  _exp_mode="$(cat "${STAGE_DIR}/ref/${bin}.mode" 2>/dev/null || true)"
  _cur_ino="$(file_inode "$dst" || true)"
  _cur_sig="$(file_stat_sig "$dst" || true)"
  _cur_mode="$(file_mode "$dst" 2>/dev/null || true)"
  if [ -L "$dst" ] || [ ! -f "$dst" ] || [ ! -s "$dst" ] || [ ! -x "$dst" ] \
    || [ -z "$_exp_ino" ] || [ "$_cur_ino" != "$_exp_ino" ] \
    || [ -z "$_exp_mode" ] || [ "$_cur_mode" != "$_exp_mode" ] \
    || [ -z "$_exp_sig" ] || [ "$_cur_sig" != "$_exp_sig" ]; then
    err "final pre-commit destination check failed for '${dst}'; attempting rollback"
  fi
done
trap '' INT TERM HUP
# Step 3: Fast final identity+metadata check on each verified isolated original
# right before deleting it; preserve any original that changed during Step 1 or
# between Step 1 and Step 3 untouched (Round 58 P2-9, Round 59 P2-6/P2-7).
_commit_preserved_pre=""
for bin in $REPLACED_BINS; do
  pre_bin="${STAGE_DIR}/pre/${bin}"
  backup_bin="${STAGE_DIR}/backup/${bin}"
  if [ -e "$pre_bin" ] || [ -L "$pre_bin" ]; then
    _already_changed=0
    for cbin in $_commit_changed_bins; do
      if [ "$cbin" = "$bin" ]; then
        _already_changed=1
        break
      fi
    done
    _fast_ok=0
    if [ "$_already_changed" -eq 0 ]; then
      _f_kind="$(cat "${STAGE_DIR}/orig/${bin}.kind" 2>/dev/null || true)"
      if [ "$_f_kind" = "file" ] && [ ! -L "$pre_bin" ] && [ -f "$pre_bin" ]; then
        _f_exp_sig="$(cat "${STAGE_DIR}/orig/${bin}.verified_sig" 2>/dev/null || true)"
        _f_cur_sig="$(file_stat_sig "$pre_bin" || true)"
        _f_exp_ino="$(cat "${STAGE_DIR}/orig/${bin}.ino" 2>/dev/null || true)"
        _f_cur_ino="$(file_inode "$pre_bin" || true)"
        _f_exp_mode="$(cat "${STAGE_DIR}/orig/${bin}.mode" 2>/dev/null || true)"
        _f_cur_mode="$(file_mode "$pre_bin" 2>/dev/null || true)"
        if [ -n "$_f_exp_sig" ] && [ "$_f_cur_sig" = "$_f_exp_sig" ] \
          && [ -n "$_f_exp_ino" ] && [ "$_f_cur_ino" = "$_f_exp_ino" ] \
          && [ -n "$_f_exp_mode" ] && [ "$_f_cur_mode" = "$_f_exp_mode" ]; then
          _fast_ok=1
        fi
      elif [ "$_f_kind" = "symlink" ] && [ -L "$pre_bin" ]; then
        _f_orig_link="${STAGE_DIR}/orig/${bin}.link"
        if [ -L "$_f_orig_link" ] && same_symlink_target "$pre_bin" "$_f_orig_link"; then
          _fast_ok=1
        fi
      fi
    fi
    if [ "$_fast_ok" -eq 1 ]; then
      if ! rm -f "$pre_bin" 2>/dev/null; then
        _commit_preserved_pre="${_commit_preserved_pre} ${pre_bin}"
        printf 'error: failed to remove verified pre-install file %s for %s before commit; preserving %s\n' \
          "$pre_bin" "$bin" "$pre_bin" >&2 || true
      fi
    else
      _commit_preserved_pre="${_commit_preserved_pre} ${pre_bin}"
      printf 'error: isolated pre-install file %s for %s changed concurrently before commit; preserving it untouched\n' \
        "$pre_bin" "$bin" >&2 || true
    fi
  fi
done
if [ -n "$_commit_preserved_pre" ]; then
  _kept_stage="$STAGE_DIR"
  STAGE_DIR=""
  INSTALL_COMMITTED=1
  rm -rf "${_kept_stage}/new" "${_kept_stage}/ref" "${_kept_stage}/orig" \
    "${_kept_stage}/backup" "${_kept_stage}/iso" 2>/dev/null || true
  release_reclaim_guard
  release_lock
  trap on_signal INT TERM HUP
  printf 'error: preserved concurrently updated pre-install file(s):%s (new binaries remain installed in %s; inspect preserved file(s) before removing %s)\n' \
    "$_commit_preserved_pre" "$INSTALL_DIR_ABS" "$_kept_stage" >&2 || true
  exit 1
fi
INSTALL_COMMITTED=1
if [ -n "$STAGE_DIR" ] && [ -d "$STAGE_DIR" ]; then
  if ! rm -rf "$STAGE_DIR"; then
    printf 'warning: failed to remove staging directory %s\n' "$STAGE_DIR" >&2 || true
  fi
fi
STAGE_DIR=""
release_lock
trap on_signal INT TERM HUP

say ""
say "Installed cryochamber ${TAG} (${TARGET}) to ${INSTALL_DIR_ABS}:"
say "  cryo, cryohub, cryo-agent"

canonical_dir() {
  raw_dir="$1"
  [ -n "$raw_dir" ] || raw_dir="."
  case "$raw_dir" in
    /*) norm_dir="$raw_dir" ;;
    *)  norm_dir="./${raw_dir}" ;;
  esac
  out_raw="$(CDPATH= cd -P -- "$norm_dir" >/dev/null 2>&1 && pwd -P && printf x)" || return 1
  out_dir="${out_raw%?}"
  out_dir="${out_dir%"$NL"}"
  printf '%s' "$out_dir"
}

dir_is_on_path() {
  target_canon="$1"
  rest="${PATH:-}"
  [ -n "$rest" ] || return 1
  while :; do
    case "$rest" in
      *:*)
        entry="${rest%%:*}"
        rest="${rest#*:}"
        more=1
        ;;
      *)
        entry="$rest"
        rest=""
        more=0
        ;;
    esac
    if entry_canon="$(canonical_dir "$entry")" && [ "$entry_canon" = "$target_canon" ]; then
      return 0
    fi
    [ "$more" -eq 1 ] || break
  done
  return 1
}

hash -r 2>/dev/null || true
INSTALLED_HUB="${INSTALL_DIR_ABS}/cryohub"
RESOLVED_HUB="$(command -v cryohub 2>/dev/null || true)"
RESOLVED_HUB_CANON=""
if [ -n "$RESOLVED_HUB" ]; then
  case "$RESOLVED_HUB" in
    */*)
      resolved_parent="${RESOLVED_HUB%/*}"
      [ -n "$resolved_parent" ] || resolved_parent="/"
      ;;
    *)
      resolved_parent="."
      ;;
  esac
  resolved_dir="$(canonical_dir "$resolved_parent" || true)"
  if [ -n "$resolved_dir" ]; then
    RESOLVED_HUB_CANON="${resolved_dir}/${RESOLVED_HUB##*/}"
  fi
fi

HUB_CMD="cryohub"
if dir_is_on_path "$INSTALL_DIR_ABS"; then
  if [ -n "$RESOLVED_HUB" ] && [ "$RESOLVED_HUB_CANON" != "$INSTALLED_HUB" ]; then
    HUB_CMD="$(shell_quote "$INSTALLED_HUB")"
    say ""
    say "Note: 'cryohub' on your PATH currently resolves to ${RESOLVED_HUB} instead of ${INSTALLED_HUB}."
    say "Put ${INSTALL_DIR_ABS} earlier in PATH, remove the older binary, or run ${HUB_CMD} directly."
  fi
else
  HUB_CMD="$(shell_quote "$INSTALLED_HUB")"
  shell_rc="~/.profile"
  case "${SHELL:-}" in
    */zsh)  shell_rc="~/.zshrc" ;;
    */bash) shell_rc="~/.bashrc" ;;
  esac
  quoted_dir="$(shell_quote "$INSTALL_DIR_ABS")"
  export_line="export PATH=${quoted_dir}:\"\$PATH\""
  quoted_export_line="$(shell_quote "$export_line")"
  say ""
  say "Note: ${INSTALL_DIR_ABS} is not on your PATH yet. Add it with:"
  say "  ${export_line}"
  say "  printf '%s\\n' ${quoted_export_line} >> ${shell_rc}"
  if [ -n "$RESOLVED_HUB" ]; then
    say "Another 'cryohub' currently takes precedence on PATH (${RESOLVED_HUB}); run ${HUB_CMD} directly until PATH is updated."
  fi
fi

systemd_unsafe_path=0
case "$TARGET" in
  *-linux-*)
    case "$INSTALL_DIR_ABS" in
      *\\*|*\"*|*\'*|*\$*) systemd_unsafe_path=1 ;;
    esac
    ;;
esac

say ""
say "Next steps:"
if [ "$systemd_unsafe_path" -eq 1 ]; then
  say "  Note: ${INSTALL_DIR_ABS} contains backslashes, quotes, or '\$', which systemd user units reject or mishandle in ExecStart."
  say "  CRYO_NO_SERVICE=1 ${HUB_CMD} start --foreground   # run without systemd (use \`${HUB_CMD} token owner\` to print your login token)"
  say "  # Or reinstall into a standard path (e.g. ~/.local/bin) before running \`cryohub setup\`."
else
  say "  ${HUB_CMD} setup          # guided first-run setup (worker + voice agent, service, HTTPS + QR)"
  say "  ${HUB_CMD} restart        # if upgrading in-place with an existing XDG-pinned service"
  say "  ${HUB_CMD} start          # if upgrading a legacy service (pre-XDG pinning) or switching install paths (e.g. ~/.cargo/bin -> ~/.local/bin)"
fi

}

{ main "$@"; }
