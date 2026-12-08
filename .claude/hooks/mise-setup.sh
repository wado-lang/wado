#!/bin/bash
# .claude/hooks/mise-setup.sh
# SessionStart hook: installs mise and the project tools in a Claude Code Web
# session, and activates mise in every session
# cf. https://code.claude.com/docs/en/settings

set -e
LOG_PREFIX="[mise-setup]"

log() {
    echo "$LOG_PREFIX $1" >&2
}

# `cmd | tail` must report cmd's failure (issue #1083). Set here rather than by a
# PreToolUse rewrite: auto mode refuses a command a hook changed.
if [ -n "$CLAUDE_ENV_FILE" ]; then
    echo "set -o pipefail" >> "$CLAUDE_ENV_FILE"
fi

# A local session has mise installed already; it only needs mise.toml's
# environment, `tools/bin` among it, on every Bash command.
if [ "$CLAUDE_CODE_REMOTE" != "true" ]; then
    # mise's installer puts it in ~/.local/bin, which a hook's PATH may lack.
    mise_exe=$(PATH="$PATH:$HOME/.local/bin" command -v mise || true)
    if [ -n "$CLAUDE_ENV_FILE" ] && [ -n "$mise_exe" ]; then
        echo "eval \"\$('$mise_exe' activate bash)\"" >> "$CLAUDE_ENV_FILE"
        log "Local session: mise activation persisted to CLAUDE_ENV_FILE"
    fi
    exit 0
fi

log "Remote session detected, setting up mise..."

# Setup local bin directory
LOCAL_BIN="$HOME/.local/bin"
mkdir -p "$LOCAL_BIN"

# Fallback: mise.run has been observed to return 403 from some egress IPs.
# Grab the latest release tarball from GitHub directly.
install_mise_from_github() {
    local arch os
    case "$(uname -m)" in
        x86_64) arch="x64" ;;
        aarch64 | arm64) arch="arm64" ;;
        *) log "Unsupported arch for GitHub fallback: $(uname -m)"; return 1 ;;
    esac
    case "$(uname -s)" in
        Linux) os="linux" ;;
        Darwin) os="macos" ;;
        *) log "Unsupported OS for GitHub fallback: $(uname -s)"; return 1 ;;
    esac

    # Resolve the latest version by following the /releases/latest 302.
    # api.github.com is commonly rate-limited or blocked; this only hits github.com.
    local effective tag
    effective=$(curl -fsSLI -o /dev/null -w '%{url_effective}' \
        https://github.com/jdx/mise/releases/latest 2>/dev/null) || {
        log "Could not resolve latest mise tag from GitHub"
        return 1
    }
    tag="${effective##*/}"
    case "$tag" in
        v[0-9]*) ;;
        *) log "Unexpected tag resolved from GitHub: '$tag'"; return 1 ;;
    esac

    local url="https://github.com/jdx/mise/releases/download/$tag/mise-$tag-$os-$arch.tar.gz"
    local tmp
    tmp=$(mktemp -d) || return 1

    log "Downloading $url ..."
    if ! curl -fsSL -o "$tmp/mise.tar.gz" "$url"; then
        log "Download failed from $url"
        rm -rf "$tmp"
        return 1
    fi
    if ! tar -xzf "$tmp/mise.tar.gz" -C "$tmp"; then
        log "Failed to extract mise tarball"
        rm -rf "$tmp"
        return 1
    fi
    if [ ! -f "$tmp/mise/bin/mise" ]; then
        log "mise binary not found at expected path in tarball"
        rm -rf "$tmp"
        return 1
    fi

    cp "$tmp/mise/bin/mise" "$LOCAL_BIN/mise"
    chmod +x "$LOCAL_BIN/mise"
    rm -rf "$tmp"
    return 0
}

# Install the latest mise into $LOCAL_BIN, replacing any older one there.
install_mise() {
    log "Installing mise to $LOCAL_BIN..."
    # Fetched first: `curl | sh` reports success when curl fails, since `sh`
    # runs the empty script.
    local installer
    if ! { installer=$(curl -fsSL https://mise.run) && printf '%s\n' "$installer" | MISE_INSTALL_PATH="$LOCAL_BIN/mise" sh; }; then
        log "mise.run installer failed; falling back to GitHub Releases"
        if ! install_mise_from_github; then
            log "Failed to install mise (both mise.run and GitHub fallback)"
            return 1
        fi
    fi
    # Bash remembers where it last found `mise`, which may be the stale one.
    hash -r
}

install_tools() {
    mise trust --all 2>/dev/null || true
    log "Installing project tools..."
    mise install
}

# Ensure mise is in PATH for the rest of this script
export PATH="$LOCAL_BIN:$PATH"

if ! command -v mise &>/dev/null; then
    install_mise || exit 1
fi

# A mise older than mise.toml's `min_version` fails every command, so a failed
# install is retried once on the latest mise.
if install_tools || {
    log "mise install failed; retrying on the latest mise"
    install_mise && install_tools
}; then
    log "Project tools installed successfully"
else
    log "Warning: Some tools may have failed to install"
fi

# Persist PATH and mise settings to CLAUDE_ENV_FILE
if [ -n "$CLAUDE_ENV_FILE" ]; then
    cat >> "$CLAUDE_ENV_FILE" << 'EOF'
export PATH="$HOME/.local/bin:$PATH"
export MISE_YES=true
export MISE_TRUSTED_CONFIG_PATHS="$HOME:$PWD"
eval "$(mise activate bash)"
EOF
    log "Environment persisted to CLAUDE_ENV_FILE"
fi

if [ -f .gitmodules ]; then
    log "Syncing vendor/wasmtime submodule to the pinned commit..."
    if git submodule update --init --force --recommend-shallow vendor/wasmtime; then
        log "vendor/wasmtime synced to pinned commit"
    else
        log "Warning: failed to sync vendor/wasmtime submodule"
    fi
fi

# A program core:process spawns reads only /usr and /etc by default, so the
# toolchains mise installs (the JDK the Gale oracle runs) are opened through
# the user config. A config already there is the user's and is left alone.
WADO_CONFIG="${XDG_CONFIG_HOME:-$HOME/.config}/wado/config.toml"
if [ -e "$WADO_CONFIG" ]; then
    log "$WADO_CONFIG exists; leaving it as it is"
else
    mkdir -p "$(dirname "$WADO_CONFIG")"
    cat > "$WADO_CONFIG" << EOF
[process]
read = ["${MISE_DATA_DIR:-$HOME/.local/share/mise}/installs"]
EOF
    # wado ignores a config another user could write.
    chmod o-w "$WADO_CONFIG"
    log "Wrote $WADO_CONFIG"
fi

log "mise setup complete"
exit 0
