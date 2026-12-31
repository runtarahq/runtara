#!/bin/sh
# Renders the console's config.js (window.__RUNTARA_CONFIG__) and its
# security headers from RUNTARA_UI_* env vars, into RUNTARA_UI_RUNTIME_DIR
# (default /tmp/runtara), which nginx serves. Runs from the nginx image's
# /docker-entrypoint.d at every start, so one image serves any deployment.
#
#   RUNTARA_UI_AUTH_MODE          oidc (default) | local | trust_proxy
#   RUNTARA_UI_API_BASE_URL       the server's URL, e.g. https://api.example.com
#                                 (it lists this console in CORS_ALLOWED_ORIGINS);
#                                 unset only when one host routes /api to it
#   RUNTARA_UI_BLOB_PREVIEW_ORIGIN distinct origin for sandboxed BlobRef previews
#                                 (mirrors server RUNTARA_BLOB_PREVIEW_ORIGIN)
#   RUNTARA_UI_TENANT_ID          the tenant of a server without an IdP
#   RUNTARA_UI_STRIP_ORG_ID       "true" for a single-tenant server
#   RUNTARA_UI_OIDC_AUTHORITY     required with oidc
#   RUNTARA_UI_OIDC_CLIENT_ID     required with oidc
#   RUNTARA_UI_OIDC_AUDIENCE      where the provider needs one for an API token (Auth0)
#   RUNTARA_UI_LOGOUT_URL         optional sign-out URL for trust_proxy mode
#                                 (e.g. /?gcp-iap-mode=CLEAR_LOGIN_COOKIE or /cdn-cgi/access/logout)
#   RUNTARA_UI_HEADLESS           "true" when the server has no spaces of its own
#   RUNTARA_UI_VERSION            the console's release, when not the one built in
set -eu

out=${RUNTARA_UI_RUNTIME_DIR:-/tmp/runtara}
hashes=${RUNTARA_UI_SCRIPT_HASHES:-/etc/runtara/inline-script-hashes}
mkdir -p "$out"

fail() {
    echo "runtara-frontend: $*" >&2
    exit 1
}

# A JSON string. Values are URLs and identifiers; control characters are
# refused rather than escaped.
json() {
    case $1 in
        *[[:cntrl:]]*) fail "a RUNTARA_UI_* value has a control character" ;;
    esac
    printf '"%s"' "$(printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g; s#</#<\\/#g')"
}

# The origin of a URL (scheme://host[:port]). Plain http is allowed: an
# air-gapped install may have no TLS.
origin() {
    value=$1
    key=$2
    case $value in
        *://*) ;;
        *) value="https://$value" ;;
    esac
    found=$(printf '%s' "$value" | sed -n 's|^\(https\{0,1\}://[^/?#]\{1,\}\).*|\1|p')
    [ -n "$found" ] || fail "$key is not an http(s) URL: $1"
    printf '%s' "$found"
}

auth_mode=${RUNTARA_UI_AUTH_MODE:-oidc}
case $auth_mode in
    oidc)
        [ -n "${RUNTARA_UI_OIDC_AUTHORITY:-}" ] || fail "authMode oidc needs RUNTARA_UI_OIDC_AUTHORITY"
        [ -n "${RUNTARA_UI_OIDC_CLIENT_ID:-}" ] || fail "authMode oidc needs RUNTARA_UI_OIDC_CLIENT_ID"
        ;;
    local | trust_proxy) ;;
    trust-proxy) auth_mode=trust_proxy ;;
    *) fail "RUNTARA_UI_AUTH_MODE must be oidc, local or trust_proxy, not '$auth_mode'" ;;
esac

config="\"authMode\":$(json "$auth_mode")"
add() {
    if [ -n "$2" ]; then config="$config,\"$1\":$(json "$2")"; fi
}
add apiBaseUrl "${RUNTARA_UI_API_BASE_URL:-}"
add blobPreviewOrigin "${RUNTARA_UI_BLOB_PREVIEW_ORIGIN:-}"
add tenantId "${RUNTARA_UI_TENANT_ID:-}"
add stripOrgId "${RUNTARA_UI_STRIP_ORG_ID:-}"
add oidcAuthority "${RUNTARA_UI_OIDC_AUTHORITY:-}"
add oidcClientId "${RUNTARA_UI_OIDC_CLIENT_ID:-}"
add oidcAudience "${RUNTARA_UI_OIDC_AUDIENCE:-}"
add logoutUrl "${RUNTARA_UI_LOGOUT_URL:-}"
add headless "${RUNTARA_UI_HEADLESS:-}"
add version "${RUNTARA_UI_VERSION:-}"
printf 'window.__RUNTARA_CONFIG__ = {%s};\n' "$config" > "$out/config.js.tmp"
mv "$out/config.js.tmp" "$out/config.js"

if [ -z "${RUNTARA_UI_API_BASE_URL:-}" ]; then
    echo "runtara-frontend: RUNTARA_UI_API_BASE_URL is unset: the console calls /api on its own origin" >&2
fi

# The same policy as Runtara Cloud's console: the console's own origin, the
# API and the IdP.
scripts="'self'"
connects="'self'"
frames="'self'"
[ -n "${RUNTARA_UI_API_BASE_URL:-}" ] && connects="$connects $(origin "$RUNTARA_UI_API_BASE_URL" RUNTARA_UI_API_BASE_URL)"
if [ -n "${RUNTARA_UI_BLOB_PREVIEW_ORIGIN:-}" ]; then
    blob_preview=$(origin "$RUNTARA_UI_BLOB_PREVIEW_ORIGIN" RUNTARA_UI_BLOB_PREVIEW_ORIGIN)
    frames="$frames $blob_preview"
fi
if [ -n "${RUNTARA_UI_OIDC_AUTHORITY:-}" ]; then
    idp=$(origin "$RUNTARA_UI_OIDC_AUTHORITY" RUNTARA_UI_OIDC_AUTHORITY)
    connects="$connects $idp"
    # Silent sign-in renews the session in a hidden frame on the IdP.
    frames="$frames $idp"
fi
scripts="$scripts 'wasm-unsafe-eval' $(tr '\n' ' ' < "$hashes" 2>/dev/null || true)"

csp="default-src 'self'; script-src ${scripts% }; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src $connects; frame-src $frames; manifest-src 'self'; worker-src 'self' blob:; frame-ancestors 'none'; object-src 'none'; base-uri 'self'"
cat > "$out/security-headers.conf.tmp" <<CONF
add_header Content-Security-Policy "$csp" always;
add_header X-Content-Type-Options nosniff always;
add_header Referrer-Policy strict-origin-when-cross-origin always;
CONF
mv "$out/security-headers.conf.tmp" "$out/security-headers.conf"

# Silent sign-in lands in a hidden frame of the console's own, on
# silent-callback.html, which hands the IdP's answer back: framed by the
# console, so its policy allows its own origin as an ancestor. Refused, the
# answer never arrives and the console waits out the sign-in timeout (10s)
# before it signs in by redirect.
cat > "$out/silent-callback-headers.conf.tmp" <<CONF
add_header Content-Security-Policy "$(printf '%s' "$csp" | sed "s/frame-ancestors 'none'/frame-ancestors 'self'/")" always;
add_header X-Content-Type-Options nosniff always;
add_header Referrer-Policy strict-origin-when-cross-origin always;
CONF
mv "$out/silent-callback-headers.conf.tmp" "$out/silent-callback-headers.conf"

echo "runtara-frontend: authMode=$auth_mode api=${RUNTARA_UI_API_BASE_URL:-<same origin>}"
