#!/bin/sh
set -e

REPO="hienlh/ppm"
INSTALL_DIR="${PPM_INSTALL_DIR:-$HOME/.ppm/bin}"

# Fails unless the archive's SHA-256 is the one SHA256SUMS lists for its name.
# A missing entry is a failure too: an archive nothing vouches for is never installed.
# Usage: ppm_verify_sha256 <archive> <SHA256SUMS file> <file name>
ppm_verify_sha256() {
  expected=$(tr -d '\r' < "$2" | awk -v f="$3" '
    { n = $2; sub(/^\*/, "", n) }
    n == f && length($1) == 64 && $1 ~ /^[0-9a-fA-F]+$/ { print tolower($1); exit }
  ')
  if [ -z "$expected" ]; then
    echo "SHA256SUMS has no entry for $3"; return 1
  fi
  # Hashed from stdin: given a file name with a backslash, sha256sum prefixes the hash with "\".
  if command -v sha256sum >/dev/null 2>&1; then
    actual=$(sha256sum < "$1" | cut -d' ' -f1)
  elif command -v shasum >/dev/null 2>&1; then
    actual=$(shasum -a 256 < "$1" | cut -d' ' -f1)
  else
    echo "Neither sha256sum nor shasum is available to verify the download"; return 1
  fi
  actual=$(echo "$actual" | tr 'A-F' 'a-f')
  if [ "$actual" != "$expected" ]; then
    echo "checksum mismatch for $3: expected $expected, got $actual"; return 1
  fi
}

# Detect OS
OS="$(uname -s)"
case "$OS" in
  Linux*)  os="linux" ;;
  Darwin*) os="darwin" ;;
  *)       echo "Unsupported OS: $OS"; exit 1 ;;
esac

# Detect architecture
ARCH="$(uname -m)"
case "$ARCH" in
  x86_64|amd64) arch="x64" ;;
  arm64|aarch64) arch="arm64" ;;
  *)             echo "Unsupported architecture: $ARCH"; exit 1 ;;
esac

ARTIFACT="ppm-${os}-${arch}"
echo "Detected: ${os}/${arch}"

# Check current version
CURRENT=""
if [ -x "${INSTALL_DIR}/ppm" ]; then
  CURRENT=$("${INSTALL_DIR}/ppm" --version 2>/dev/null || true)
fi

# Get latest release info
echo "Fetching latest release..."
RELEASE_JSON=$(curl -fsSL "https://api.github.com/repos/${REPO}/releases/latest")
TAG=$(echo "$RELEASE_JSON" | grep '"tag_name"' | cut -d'"' -f4)
if [ -z "$TAG" ]; then
  echo "Failed to fetch latest release"; exit 1
fi
LATEST="${TAG#v}"

# Show install/upgrade info
if [ -n "$CURRENT" ]; then
  if [ "$CURRENT" = "$LATEST" ]; then
    echo "Already up to date: v${CURRENT}"
    exit 0
  fi
  echo "Upgrading: v${CURRENT} -> v${LATEST}"
else
  echo "Installing: v${LATEST}"
fi

# Download and extract archive
URL="https://github.com/${REPO}/releases/download/${TAG}/${ARTIFACT}.tar.gz"
echo "Downloading ${ARTIFACT}.tar.gz..."
mkdir -p "$INSTALL_DIR"
TMPFILE=$(mktemp)
curl -fSL# -o "$TMPFILE" "$URL"
# Verify the archive against the release's SHA256SUMS before anything is extracted
SUMSFILE=$(mktemp)
if ! curl -fsSL -o "$SUMSFILE" "https://github.com/${REPO}/releases/download/${TAG}/SHA256SUMS"; then
  rm -f "$TMPFILE" "$SUMSFILE"
  echo "Could not download SHA256SUMS for ${TAG}. Nothing was installed."
  exit 1
fi
if ! VERIFY_MSG=$(ppm_verify_sha256 "$TMPFILE" "$SUMSFILE" "${ARTIFACT}.tar.gz"); then
  rm -f "$TMPFILE" "$SUMSFILE"
  echo "Checksum verification failed: ${VERIFY_MSG}"
  echo "Nothing was installed."
  exit 1
fi
rm -f "$SUMSFILE"
echo "Checksum OK"
# Extract binary + web/ into install dir
tar -xzf "$TMPFILE" -C "$INSTALL_DIR"
rm -f "$TMPFILE"
chmod +x "${INSTALL_DIR}/ppm"
# The bundled Claude CLI (fallback when no system claude); exec bit may not
# survive a tar built on a Windows release host.
[ -f "${INSTALL_DIR}/cli/claude" ] && chmod +x "${INSTALL_DIR}/cli/claude"

# Show changelog
echo ""
echo "========== Changelog =========="
CHANGELOG_URL="https://raw.githubusercontent.com/${REPO}/${TAG}/CHANGELOG.md"
CHANGELOG=$(curl -fsSL "$CHANGELOG_URL" 2>/dev/null || true)
if [ -n "$CHANGELOG" ]; then
  if [ -n "$CURRENT" ]; then
    echo "$CHANGELOG" | awk -v cur="$CURRENT" '
      /^## \[/ {
        ver = $0; gsub(/.*\[/, "", ver); gsub(/\].*/, "", ver)
        if (ver == cur) exit
        printing = 1
      }
      printing { print }
    '
  else
    echo "$CHANGELOG" | awk '
      /^## \[/ { count++; if (count > 1) exit }
      count == 1 { print }
    '
  fi
else
  echo "(changelog unavailable)"
fi
echo "================================"

echo ""
if [ -n "$CURRENT" ]; then
  echo "Upgraded ppm v${CURRENT} -> v${LATEST}"
else
  echo "Installed ppm v${LATEST} to ${INSTALL_DIR}/ppm"
fi

# Add to PATH if not already there
PATH_LINE="export PATH=\"${INSTALL_DIR}:\$PATH\""
case ":$PATH:" in
  *":${INSTALL_DIR}:"*) ;;
  *)
    PROFILE=""
    if [ -n "$ZSH_VERSION" ] || [ "$(basename "$SHELL")" = "zsh" ]; then
      PROFILE="$HOME/.zshrc"
    elif [ -f "$HOME/.bashrc" ]; then
      PROFILE="$HOME/.bashrc"
    elif [ -f "$HOME/.bash_profile" ]; then
      PROFILE="$HOME/.bash_profile"
    elif [ -f "$HOME/.profile" ]; then
      PROFILE="$HOME/.profile"
    fi

    if [ -n "$PROFILE" ]; then
      if ! grep -q "${INSTALL_DIR}" "$PROFILE" 2>/dev/null; then
        echo "" >> "$PROFILE"
        echo "# PPM" >> "$PROFILE"
        echo "$PATH_LINE" >> "$PROFILE"
        echo "Added to PATH in ${PROFILE}"
        echo "Restart your terminal or run: source ${PROFILE}"
      fi
    else
      echo ""
      echo "Could not detect shell profile. Add manually:"
      echo "  ${PATH_LINE}"
    fi
    ;;
esac

# Next steps (fresh install only)
if [ -z "$CURRENT" ]; then
  echo ""
  echo "========== Getting Started =========="
  echo "1. Open a new terminal (or run: source ${PROFILE:-~/.bashrc})"
  echo "2. Run the setup wizard:"
  echo "     ppm init"
  echo "3. Start the server:"
  echo "     ppm start"
  echo "4. Open in browser:"
  echo "     ppm open"
  echo ""
  echo "For remote access (public URL via Cloudflare tunnel):"
  echo "     ppm start --share"
  echo ""
  echo "Docs: https://github.com/${REPO}#readme"
  echo "====================================="
fi
