# shellcheck shell=bash
# Source this file; do not run it.
#
# Connection secrets are sealed by seal. With seal in runtara-server's own
# process (RUNTARA_SEAL_MODE unset or `in_process`), the server refuses to
# start without RUNTARA_SEAL_WRAPPING_KEY, the key that wraps tenants' seal
# keys. Local launchers and e2e scripts call `ensure_seal_wrapping_key` so
# they keep working with no setup.
#
#   ensure_seal_wrapping_key [KEY_FILE]
#
# Leaves an already-set RUNTARA_SEAL_WRAPPING_KEY alone. Otherwise:
#   - with KEY_FILE, reads the key from it, creating it (mode 0600) on first
#     use, so secrets sealed by earlier runs still open;
#   - without one, makes a throwaway key for this process (fine for e2e runs
#     whose databases are dropped afterwards).
# Exports the key. Never prints it.
#
# A seal that is a process of its own holds this key itself: a server that
# uses one (RUNTARA_SEAL_MODE `unix` or `mtls`) is refused the key.

generate_seal_wrapping_key() {
    if command -v openssl >/dev/null 2>&1; then
        openssl rand -base64 32
    else
        head -c 32 /dev/urandom | base64
    fi
}

ensure_seal_wrapping_key() {
    local key_file="${1:-}"
    if [ -n "${RUNTARA_SEAL_WRAPPING_KEY:-}" ]; then
        export RUNTARA_SEAL_WRAPPING_KEY
        return 0
    fi
    if [ -z "$key_file" ]; then
        RUNTARA_SEAL_WRAPPING_KEY="$(generate_seal_wrapping_key)"
        export RUNTARA_SEAL_WRAPPING_KEY
        return 0
    fi
    if [ ! -s "$key_file" ]; then
        mkdir -p "$(dirname "$key_file")"
        (umask 077 && generate_seal_wrapping_key >"$key_file")
        echo "Generated the key that wraps tenants' seal keys at ${key_file}." \
            "Keep it: secrets sealed under a lost key cannot be recovered." >&2
    fi
    RUNTARA_SEAL_WRAPPING_KEY="$(tr -d '[:space:]' <"$key_file")"
    export RUNTARA_SEAL_WRAPPING_KEY
}
