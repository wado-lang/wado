#!/bin/bash
# SessionStart hook: signs gcloud in to the service account whose JSON key,
# base64-encoded, is in GCP_SA_KEY_B64. The environment's setup script cannot do
# this, because it does not see the environment's variables.
set -euo pipefail

[[ "${CLAUDE_CODE_REMOTE:-}" == "true" && -n "${GCP_SA_KEY_B64:-}" ]] || exit 0

log() { echo "[gcloud-auth] $1" >&2; }

if ! command -v gcloud >/dev/null; then
    log "gcloud is not installed; skipping"
    exit 0
fi

# Where client libraries look for credentials by default.
key="$HOME/.config/gcloud/application_default_credentials.json"
mkdir -p "$(dirname "$key")"
(umask 077 && printf '%s' "$GCP_SA_KEY_B64" | base64 -d > "$key")
gcloud auth activate-service-account --key-file="$key" --quiet
gcloud config set project "$(jq -er .project_id "$key")" --quiet --verbosity=error

# The cloud container sets a placeholder token, which gcloud prefers to the
# account and the API answers with a 401.
if [[ -n "${CLAUDE_ENV_FILE:-}" ]]; then
    echo "unset CLOUDSDK_AUTH_ACCESS_TOKEN" >> "$CLAUDE_ENV_FILE"
fi
