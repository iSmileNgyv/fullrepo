#!/usr/bin/env bash
# Registers the FullRepo OIDC clients in a Keycloak realm (idempotent: safe to re-run).
#
#   fullrepo-web  confidential, Authorization Code + PKCE S256, back-channel logout (web login / BFF)
#   fullrepo-cli  public, OAuth 2.0 Device Authorization Grant (`fr login`, VS Code)
#
# Both get an audience mapper that puts `fullrepo-api` into their access tokens; the server
# rejects bearer tokens without it. Keycloak only identifies users: FullRepo keeps all
# permissions in its own database, so no roles or claims are configured here.
#
# Defaults target the local realm of the shared identity stack (http://auth.lvh.me:8180, realm iso).
# Production is changed only by its owner: pass --keycloak-url https://auth.iso.com.az explicitly.
#
#   KC_ADMIN_USER=admin KC_ADMIN_PASSWORD=... ./register-clients.sh --web-url http://localhost:8081
#   ./register-clients.sh --web-url https://fullrepo.example.org --dry-run
#
# Options (all have environment fallbacks in brackets):
#   --keycloak-url URL     Keycloak base URL            [KEYCLOAK_URL, default http://auth.lvh.me:8180]
#   --realm NAME           realm                        [KEYCLOAK_REALM, default iso]
#   --web-url URL          public base URL of FullRepo  [FULLREPO_WEB_URL, default http://localhost:8081]
#   --redirect-uri URI     login callback               [default <web-url>/auth/callback]
#   --post-logout-uri URI  post-logout redirect         [default <web-url>/]
#   --backchannel-url URL  back-channel logout endpoint [default <web-url>/auth/backchannel-logout]
#   --audience NAME        API audience                 [default fullrepo-api]
#   --print-secret         print the fullrepo-web client secret (it is a credential: keep it out of logs)
#   --dry-run              print what would be sent; never contacts Keycloak
# The admin credentials are read from KC_ADMIN_USER / KC_ADMIN_PASSWORD (never from arguments).
set -euo pipefail

KEYCLOAK_URL="${KEYCLOAK_URL:-http://auth.lvh.me:8180}"
REALM="${KEYCLOAK_REALM:-iso}"
WEB_URL="${FULLREPO_WEB_URL:-http://localhost:8081}"
REDIRECT_URI=""
POST_LOGOUT_URI=""
BACKCHANNEL_URL=""
AUDIENCE="fullrepo-api"
DRY_RUN=0
PRINT_SECRET=0

die() { echo "error: $*" >&2; exit 1; }

while [[ $# -gt 0 ]]; do
  case "$1" in
    --keycloak-url) KEYCLOAK_URL="${2:?}"; shift 2 ;;
    --realm) REALM="${2:?}"; shift 2 ;;
    --web-url) WEB_URL="${2:?}"; shift 2 ;;
    --redirect-uri) REDIRECT_URI="${2:?}"; shift 2 ;;
    --post-logout-uri) POST_LOGOUT_URI="${2:?}"; shift 2 ;;
    --backchannel-url) BACKCHANNEL_URL="${2:?}"; shift 2 ;;
    --audience) AUDIENCE="${2:?}"; shift 2 ;;
    --print-secret) PRINT_SECRET=1; shift ;;
    --dry-run) DRY_RUN=1; shift ;;
    -h|--help) sed -n '2,/^set -euo/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) die "unknown option: $1" ;;
  esac
done

command -v jq >/dev/null || die "jq is required"
command -v curl >/dev/null || die "curl is required"

KEYCLOAK_URL="${KEYCLOAK_URL%/}"
WEB_URL="${WEB_URL%/}"
REDIRECT_URI="${REDIRECT_URI:-$WEB_URL/auth/callback}"
POST_LOGOUT_URI="${POST_LOGOUT_URI:-$WEB_URL/}"
BACKCHANNEL_URL="${BACKCHANNEL_URL:-$WEB_URL/auth/backchannel-logout}"
# Web origin = scheme://host[:port] of the web URL.
WEB_ORIGIN="$(printf '%s' "$WEB_URL" | sed -E 's#^([a-zA-Z][a-zA-Z0-9+.-]*://[^/]+).*#\1#')"

audience_mapper() {
  jq -n --arg aud "$AUDIENCE" '{
    name: "fullrepo-api-audience",
    protocol: "openid-connect",
    protocolMapper: "oidc-audience-mapper",
    config: {
      "included.custom.audience": $aud,
      "access.token.claim": "true",
      "id.token.claim": "false"
    }
  }'
}

web_client() {
  jq -n --arg redirect "$REDIRECT_URI" --arg post "$POST_LOGOUT_URI" \
        --arg back "$BACKCHANNEL_URL" --arg origin "$WEB_ORIGIN" --arg root "$WEB_URL" '{
    clientId: "fullrepo-web",
    name: "FullRepo (web)",
    description: "FullRepo web login (backend-for-frontend)",
    protocol: "openid-connect",
    enabled: true,
    publicClient: false,
    clientAuthenticatorType: "client-secret",
    standardFlowEnabled: true,
    implicitFlowEnabled: false,
    directAccessGrantsEnabled: false,
    serviceAccountsEnabled: false,
    rootUrl: $root,
    baseUrl: "/",
    redirectUris: [$redirect],
    webOrigins: [$origin],
    attributes: {
      "pkce.code.challenge.method": "S256",
      "post.logout.redirect.uris": $post,
      "backchannel.logout.url": $back,
      "backchannel.logout.session.required": "true",
      "backchannel.logout.revoke.offline.tokens": "false"
    }
  }'
}

cli_client() {
  jq -n '{
    clientId: "fullrepo-cli",
    name: "FullRepo CLI",
    description: "fr login (OAuth 2.0 Device Authorization Grant)",
    protocol: "openid-connect",
    enabled: true,
    publicClient: true,
    standardFlowEnabled: false,
    implicitFlowEnabled: false,
    directAccessGrantsEnabled: false,
    serviceAccountsEnabled: false,
    attributes: {
      "oauth2.device.authorization.grant.enabled": "true"
    }
  }'
}

if [[ $DRY_RUN -eq 1 ]]; then
  echo "# dry run: nothing is sent to $KEYCLOAK_URL (realm $REALM)"
  echo "## client fullrepo-web"; web_client
  echo "## client fullrepo-cli"; cli_client
  echo "## audience mapper (both clients)"; audience_mapper
  exit 0
fi

: "${KC_ADMIN_USER:?set KC_ADMIN_USER}"
: "${KC_ADMIN_PASSWORD:?set KC_ADMIN_PASSWORD}"

# Admin token. Credentials go through stdin so they never appear in a process list.
TOKEN="$(printf 'client_id=admin-cli&grant_type=password&username=%s&password=%s' \
    "$(jq -rn --arg v "$KC_ADMIN_USER" '$v|@uri')" "$(jq -rn --arg v "$KC_ADMIN_PASSWORD" '$v|@uri')" |
  curl -fsS -X POST "$KEYCLOAK_URL/realms/master/protocol/openid-connect/token" \
    -H 'Content-Type: application/x-www-form-urlencoded' --data-binary @- | jq -r .access_token)"
[[ -n "$TOKEN" && "$TOKEN" != null ]] || die "could not obtain an admin token from $KEYCLOAK_URL"

ADMIN="$KEYCLOAK_URL/admin/realms/$REALM"
api() { # api METHOD PATH [json-body]; prints the response body
  local method="$1" path="$2"
  if [[ $# -ge 3 ]]; then
    printf '%s' "$3" | curl -fsS -X "$method" "$ADMIN$path" -H "Authorization: Bearer $TOKEN" \
      -H 'Content-Type: application/json' --data-binary @-
  else
    curl -fsS -X "$method" "$ADMIN$path" -H "Authorization: Bearer $TOKEN"
  fi
}

upsert_client() { # upsert_client <clientId> <json>; prints the internal id
  local client_id="$1" body="$2" id
  id="$(api GET "/clients?clientId=$client_id" | jq -r '.[0].id // empty')"
  if [[ -z "$id" ]]; then
    printf '%s' "$body" | curl -fsS -D - -o /dev/null -X POST "$ADMIN/clients" \
      -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' --data-binary @- >/dev/null
    id="$(api GET "/clients?clientId=$client_id" | jq -r '.[0].id')"
    echo "created client $client_id" >&2
  else
    api PUT "/clients/$id" "$body" >/dev/null
    echo "updated client $client_id" >&2
  fi
  printf '%s' "$id"
}

ensure_audience_mapper() { # ensure_audience_mapper <internal id>
  local id="$1" mapper existing
  mapper="$(audience_mapper)"
  existing="$(api GET "/clients/$id/protocol-mappers/models" |
    jq -r '[.[] | select(.name == "fullrepo-api-audience") | .id][0] // empty')"
  if [[ -z "$existing" ]]; then
    api POST "/clients/$id/protocol-mappers/models" "$mapper" >/dev/null
    echo "  added audience mapper ($AUDIENCE)" >&2
  else
    api PUT "/clients/$id/protocol-mappers/models/$existing" \
      "$(jq --arg id "$existing" '. + {id: $id}' <<<"$mapper")" >/dev/null
    echo "  audience mapper up to date ($AUDIENCE)" >&2
  fi
}

WEB_ID="$(upsert_client fullrepo-web "$(web_client)")"
ensure_audience_mapper "$WEB_ID"
CLI_ID="$(upsert_client fullrepo-cli "$(cli_client)")"
ensure_audience_mapper "$CLI_ID"

if [[ $PRINT_SECRET -eq 1 ]]; then
  echo "FULLREPO_AUTH_WEB_CLIENT_SECRET=$(api GET "/clients/$WEB_ID/client-secret" | jq -r .value)"
else
  echo "done. Read the web client secret in the admin console (Clients > fullrepo-web > Credentials) or re-run with --print-secret." >&2
fi
