#!/usr/bin/env bash
# Report which user-side login / install steps are still pending.
# Never prints secrets.
set -uo pipefail
: "${HOME:?check-user-setup: HOME is not set}"

row() { printf '%-22s %-10s %s\n' "$1" "$2" "$3"; }
echo "item                   state      detail"
echo "---------------------- ---------- ----------------------------------------"

# zcode (the setup-pending marker is not removed by every login path; trust the stored token)
if [ -f "$HOME/.zcode/v2/credentials.json" ] && grep -q '"oauth:zai:access_token"' "$HOME/.zcode/v2/credentials.json"; then
  row "zcode" "ok" "authenticated (Z.AI)"
elif [ -f "$HOME/.zcode/cli/setup-pending" ]; then
  row "zcode" "PENDING" "run: zcode login zai"
else
  row "zcode" "ok?" "check: zcode doctor"
fi

# qoder
if command -v qodercli >/dev/null 2>&1; then
  if qout="$(timeout 15 qodercli auth status 2>&1)"; then
    if printf '%s' "$qout" | grep -q 'Not logged in'; then
      row "qodercli" "PENDING" "run: qodercli  then /login"
    else
      row "qodercli" "ok" "authenticated"
    fi
  else
    row "qodercli" "PENDING" "run: qodercli  then /login"
  fi
else
  row "qodercli" "MISSING" "install qodercli"
fi
if dpkg -s qoder >/dev/null 2>&1 || [ -x /opt/Qoder/qoder ]; then
  row "qoder desktop" "ok" "installed"
else
  row "qoder desktop" "PENDING" "sudo apt install ~/downloads/Qoder-linux-amd64.deb"
fi

# Hugging Face
if command -v hf >/dev/null 2>&1; then
  hout="$(timeout 15 hf auth whoami 2>&1 || true)"
  if printf '%s' "$hout" | grep -q '^user='; then
    row "huggingface" "ok" "authenticated (OAuth)"
  else
    row "huggingface" "PENDING" "run: hf auth login"
  fi
else
  row "huggingface" "PENDING" "install huggingface_hub (hf)"
fi

# DeepAI Code (GUI login cannot be checked from CLI)
if [ -x "$HOME/Applications/DeepAI-Code-0.3.56-x86_64.AppImage" ]; then
  row "DeepAI Code" "GUI" "login + free models; API needs Pro (2026-12-05)"
else
  row "DeepAI Code" "MISSING" "download AppImage to ~/Applications"
fi

# AMD / Logfare keys (fnox: length only, value never printed)
for pair in "amd:RADEON_API_KEY" "logfare:LOGFARE_API_KEY"; do
  name="${pair%%:*}"; env_name="${pair##*:}"
  size="$("$HOME/.local/share/mise/shims/fnox" -c "$HOME/.config/fnox/config.toml" get "$env_name" 2>/dev/null | tr -d '\r\n' | wc -c | tr -d ' ')"
  if [ "${size:-0}" -gt 0 ]; then
    row "$name key" "ok" "${size} bytes (fnox)"
  else
    row "$name key" "PENDING" "run: ~/.config/opencode/scripts/set-provider-keys.rs"
  fi
done

# wrangler
if command -v wrangler >/dev/null 2>&1; then
  if wout="$(timeout 20 wrangler whoami 2>&1)"; then
    if printf '%s' "$wout" | grep -qi 'not authenticated'; then
      row "wrangler" "PENDING" "run: wrangler login"
    else
      row "wrangler" "ok" "authenticated"
    fi
  else
    row "wrangler" "PENDING" "run: wrangler login"
  fi
else
  row "wrangler" "MISSING" "install wrangler"
fi

# bitwarden
if command -v bw >/dev/null 2>&1; then
  bout="$(timeout 10 bw status 2>&1 || true)"
  st="$(printf '%s' "$bout" | sed -n 's/.*"status":"\([^"]*\)".*/\1/p')"
  case "$st" in
    unlocked) row "bitwarden" "ok" "unlocked (this shell)" ;;
    locked) row "bitwarden" "SESSION" "unlocked elsewhere? export BW_SESSION in this shell" ;;
    unauthenticated|"") row "bitwarden" "PENDING" "run: bw login  (then bw unlock)" ;;
    *) row "bitwarden" "PENDING" "$st" ;;
  esac
else
  row "bitwarden" "MISSING" "install bw"
fi

# npm publish auth
if timeout 15 npm whoami >/dev/null 2>&1; then
  row "npm" "ok" "logged in"
else
  row "npm" "PENDING" "run: npm login (publish only)"
fi

# GitHub CLI account
expected_gh_account="${EXPECTED_GH_ACCOUNT:-Seduce0068}"
ghout="$(timeout 15 gh auth status 2>&1 || true)"
gh_user="$(printf '%s\n' "$ghout" | awk 'match($0, /account [^ ]+/) && user == "" { user = substr($0, RSTART + 8, RLENGTH - 8) } END { print user }')"
if [ -n "$gh_user" ]; then
  if [ "$gh_user" = "$expected_gh_account" ]; then
    row "gh" "ok" "account: $gh_user"
  else
    row "gh" "WARN" "account: $gh_user (expected $expected_gh_account; renamed account? run: gh auth login)"
  fi
else
  row "gh" "PENDING" "run: gh auth login"
fi

# Antigravity
aout="$(timeout 15 agy usage 2>&1 || true)"
if printf '%s' "$aout" | grep -q 'Limit Remaining'; then
  row "antigravity" "ok" "agy authenticated"
else
  row "antigravity" "PENDING" "open the app and sign in"
fi

# Colab CLI (ADC avoids the browser flow)
if timeout 30 colab --auth=adc sessions >/dev/null 2>&1; then
  row "colab" "ok" "ADC authenticated"
else
  row "colab" "PENDING" "run: colab sessions (OAuth) or gcloud ADC"
fi

# Google Cloud
if command -v gcloud >/dev/null 2>&1; then
  if gout="$(timeout 15 gcloud auth list --format='value(account)' 2>/dev/null)" && printf '%s' "$gout" | grep -q .; then
    row "gcloud" "ok" "account present"
  else
    row "gcloud" "PENDING" "run: gcloud auth login"
  fi
else
  row "gcloud" "MISSING" "install gcloud"
fi
