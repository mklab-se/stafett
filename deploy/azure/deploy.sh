#!/usr/bin/env bash
# Deploy the stafett remote MCP server to Azure.
#
#   deploy/azure/deploy.sh [--skip-build] [--skip-entra] [--skip-certificate]
#
# Idempotent. Phases:
#   1. Bicep: identity, registry, vault, storage (`memories` container), logs,
#      environment (no app yet)
#   2. Build the container image in ACR (cloud build, no local Docker needed),
#      or, with IMPORT_IMAGE set, copy an image already built elsewhere (the
#      release workflow's GHCR image) into ACR with `az acr import`
#   3. Container app, with an optional custom domain:
#        3a. bind the hostname with no certificate (bindingType Disabled)
#        3b. create the managed certificate if it doesn't exist yet, and
#            poll until it provisions
#        3c. redeploy with the certificate id (bindingType SniEnabled)
#      Steps 3a-3c run only for a custom domain that isn't SniEnabled yet;
#      once it is, the live certificate id is reused. --skip-certificate
#      asserts that and fails loudly if it isn't so. Once the domain is
#      SniEnabled it is the public URL (OAuth issuer); the Container Apps
#      FQDN stays an accepted host.
#   4. Optional: grant the app's identity "Cognitive Services User" on the
#      Foundry (Azure AI) resource in STAFETT_FOUNDRY_RESOURCE_ID.
#   5. Register the server's OAuth callback(s) on the stafett Entra app as
#      public-client redirect URIs. Skipped entirely with --skip-entra: even
#      reading the Entra app needs Microsoft Graph rights a CI deploy
#      identity should not hold.
#
# Deploy-time variables:
#   STAFETT_RG                  resource group (default: stafett); must exist
#   STAFETT_CLIENT_ID           required: the Entra app (client) id users sign
#                               in through
#   STAFETT_MCP_ALLOWED_EMAILS  required: comma-separated sign-in allowlist
#   STAFETT_MCP_MICROSOFT_TENANT optional: the one Entra tenant id whose
#                               accounts may sign in (for a single-tenant app)
#   IMAGE_TAG                   default: the short git commit
#   IMPORT_IMAGE                optional: import this image instead of
#                               building (IMPORT_USERNAME / IMPORT_PASSWORD
#                               for a private registry)
#   STAFETT_MCP_CUSTOM_DOMAIN   unset: keep the domain bound on the live app
#                               (if any); <domain>: bind it (e.g.
#                               stafett.mklab.se); -: unbind
#   STAFETT_MCP_AI_CONFIG       optional: the server's AI, an Ailloy config
#                               (YAML or one-line JSON) with no keys in it
#   STAFETT_MCP_ROUTER_NODE / STAFETT_MCP_CURATOR_NODE   optional node ids
#   STAFETT_MCP_AI_KEY_SECRET   optional: a Key Vault secret holding the AI
#                               provider key, exposed to the server as
#                               STAFETT_MCP_AI_KEY_ENV (default
#                               STAFETT_AI_API_KEY)
#   STAFETT_MCP_MIN_REPLICAS    default 1; 0 scales to zero
#   STAFETT_FOUNDRY_RESOURCE_ID optional: resource id of the Foundry / Azure
#                               AI account to grant the identity access to
#                               (needs role-assignment rights there)
#
# Requires: az CLI logged in to the subscription that owns the resource
# group, and jq.
set -euo pipefail

RESOURCE_GROUP="${STAFETT_RG:-stafett}"
CONTAINER_ENV="cae-stafett"
APP_NAME="stafett-mcp"
CERT_NAME="stafett-mcp-managed"
ENTRA_APP_ID="${STAFETT_CLIENT_ID:?set STAFETT_CLIENT_ID (the Entra app id users sign in through)}"
ALLOWED_EMAILS="${STAFETT_MCP_ALLOWED_EMAILS:?set STAFETT_MCP_ALLOWED_EMAILS (comma-separated)}"
IMAGE_TAG="${IMAGE_TAG:-$(git rev-parse --short HEAD)}"
IMPORT_IMAGE="${IMPORT_IMAGE:-}"
DOMAIN_INPUT="${STAFETT_MCP_CUSTOM_DOMAIN:-}"
MIN_REPLICAS="${STAFETT_MCP_MIN_REPLICAS:-1}"
AI_CONFIG="${STAFETT_MCP_AI_CONFIG:-}"
ROUTER_NODE="${STAFETT_MCP_ROUTER_NODE:-}"
CURATOR_NODE="${STAFETT_MCP_CURATOR_NODE:-}"
AI_KEY_SECRET="${STAFETT_MCP_AI_KEY_SECRET:-}"
AI_KEY_ENV="${STAFETT_MCP_AI_KEY_ENV:-STAFETT_AI_API_KEY}"
FOUNDRY_RESOURCE_ID="${STAFETT_FOUNDRY_RESOURCE_ID:-}"
SKIP_BUILD=false
SKIP_ENTRA=false
SKIP_CERTIFICATE=false
for arg in "$@"; do
  case "$arg" in
    --skip-build) SKIP_BUILD=true ;;
    --skip-entra) SKIP_ENTRA=true ;;
    --skip-certificate) SKIP_CERTIFICATE=true ;;
    *) echo "unknown argument: $arg" >&2; exit 2 ;;
  esac
done

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TEMPLATE="$REPO_ROOT/deploy/azure/main.bicep"

log() { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
die() { echo "error: $*" >&2; exit 1; }

# --- Live state -------------------------------------------------------------
# Read before anything changes. `list` distinguishes "no app yet" (empty)
# from an az failure (non-zero exit, which stops the script); treating a
# failed read as "no app" would unbind the domain.
LIVE_EXISTS="$(az containerapp list --resource-group "$RESOURCE_GROUP" \
  --query "[?name=='$APP_NAME'].name" -o tsv)"
LIVE_FQDN=""
LIVE_DOMAIN=""
LIVE_BINDING=""
LIVE_CERT_ID=""
if [[ -n "$LIVE_EXISTS" ]]; then
  LIVE="$(az containerapp show --resource-group "$RESOURCE_GROUP" --name "$APP_NAME" -o json)"
  LIVE_FQDN="$(jq -r '.properties.configuration.ingress.fqdn // ""' <<<"$LIVE")"
  if (( $(jq '.properties.configuration.ingress.customDomains // [] | length' <<<"$LIVE") > 1 )); then
    die "$APP_NAME has more than one custom domain bound; this script manages exactly one"
  fi
  LIVE_DOMAIN="$(jq -r '.properties.configuration.ingress.customDomains[0].name // ""' <<<"$LIVE")"
  LIVE_BINDING="$(jq -r '.properties.configuration.ingress.customDomains[0].bindingType // ""' <<<"$LIVE")"
  LIVE_CERT_ID="$(jq -r '.properties.configuration.ingress.customDomains[0].certificateId // ""' <<<"$LIVE")"
fi

case "$DOMAIN_INPUT" in
  -)
    CUSTOM_DOMAIN=""
    [[ -n "$LIVE_DOMAIN" ]] && log "Unbinding custom domain $LIVE_DOMAIN (STAFETT_MCP_CUSTOM_DOMAIN=-)"
    ;;
  "")
    CUSTOM_DOMAIN="$LIVE_DOMAIN"
    [[ -n "$LIVE_DOMAIN" ]] && log "Keeping bound custom domain $LIVE_DOMAIN (STAFETT_MCP_CUSTOM_DOMAIN unset; '-' unbinds it)"
    ;;
  *)
    CUSTOM_DOMAIN="$DOMAIN_INPUT"
    if [[ -n "$LIVE_DOMAIN" && "$LIVE_DOMAIN" != "$CUSTOM_DOMAIN" ]]; then
      die "$APP_NAME has $LIVE_DOMAIN bound, not $CUSTOM_DOMAIN; unbind it first with STAFETT_MCP_CUSTOM_DOMAIN=-"
    fi
    ;;
esac

DEPLOYER_OID="$(az ad signed-in-user show --query id -o tsv 2>/dev/null || true)"

# Parameters every deployment shares; the image and domain ones are added
# per call.
COMMON_PARAMS=(
  "allowedEmails=$ALLOWED_EMAILS"
  "microsoftClientId=$ENTRA_APP_ID"
  "microsoftTenant=${STAFETT_MCP_MICROSOFT_TENANT:-}"
  "vaultAdminObjectId=$DEPLOYER_OID"
  "minReplicas=$MIN_REPLICAS"
  "aiConfig=$AI_CONFIG"
  "routerNode=$ROUTER_NODE"
  "curatorNode=$CURATOR_NODE"
  "aiKeySecretName=$AI_KEY_SECRET"
  "aiKeyEnvName=$AI_KEY_ENV"
)

log "Phase 1: base infrastructure in resource group '$RESOURCE_GROUP'"
PHASE1="$(az deployment group create \
  --resource-group "$RESOURCE_GROUP" \
  --name stafett-mcp-infra \
  --template-file "$TEMPLATE" \
  --parameters "${COMMON_PARAMS[@]}" \
  --query properties.outputs -o json)"
REGISTRY="$(jq -r .registryName.value <<<"$PHASE1")"
LOGIN_SERVER="$(jq -r .registryLoginServer.value <<<"$PHASE1")"
IDENTITY_PRINCIPAL="$(jq -r .identityPrincipalId.value <<<"$PHASE1")"
IMAGE="$LOGIN_SERVER/stafett-mcp:$IMAGE_TAG"

if [[ "$SKIP_BUILD" == true ]]; then
  log "Skipping image build; using $IMAGE"
elif [[ -n "$IMPORT_IMAGE" ]]; then
  log "Phase 2: importing $IMPORT_IMAGE as $IMAGE"
  import_auth=()
  if [[ -n "${IMPORT_USERNAME:-}" ]]; then
    import_auth=(--username "$IMPORT_USERNAME" --password "${IMPORT_PASSWORD:?set IMPORT_PASSWORD with IMPORT_USERNAME}")
  fi
  az acr import \
    --name "$REGISTRY" \
    --source "$IMPORT_IMAGE" \
    --image "stafett-mcp:$IMAGE_TAG" \
    --force \
    "${import_auth[@]}" >/dev/null
else
  log "Phase 2: building $IMAGE in ACR"
  az acr build \
    --registry "$REGISTRY" \
    --image "stafett-mcp:$IMAGE_TAG" \
    --file "$REPO_ROOT/deploy/azure/Dockerfile" \
    --platform linux/amd64 \
    "$REPO_ROOT" >/dev/null
fi

# deploy_app <certificate id> <public url override> <alt hosts>
deploy_app() {
  az deployment group create \
    --resource-group "$RESOURCE_GROUP" \
    --name stafett-mcp-app \
    --template-file "$TEMPLATE" \
    --parameters "${COMMON_PARAMS[@]}" image="$IMAGE" \
      customDomain="$CUSTOM_DOMAIN" customDomainCertificateId="$1" \
      publicUrlOverride="$2" altHosts="$3" \
    --query properties.outputs -o json
}

# Resolves CERT_ID: the resource id of a SniEnabled managed certificate for
# $CUSTOM_DOMAIN, creating and binding one if necessary. Leaves CERT_ID
# empty when $CUSTOM_DOMAIN is unset.
CERT_ID=""
bind_custom_domain_certificate() {
  [[ -z "$CUSTOM_DOMAIN" ]] && return

  if [[ "$LIVE_DOMAIN" == "$CUSTOM_DOMAIN" && "$LIVE_BINDING" == "SniEnabled" && -n "$LIVE_CERT_ID" ]]; then
    CERT_ID="$LIVE_CERT_ID"
    log "Custom domain $CUSTOM_DOMAIN is already bound with a managed certificate; skipping 3a-3c"
    return
  fi
  if [[ "$SKIP_CERTIFICATE" == true ]]; then
    die "--skip-certificate given but $CUSTOM_DOMAIN has no SniEnabled certificate binding on $APP_NAME"
  fi

  log "Phase 3a: binding $CUSTOM_DOMAIN with no certificate (Disabled)"
  # Until the certificate exists the Container Apps FQDN is the public URL.
  deploy_app "" "" "$CUSTOM_DOMAIN" >/dev/null

  local existing_cert
  existing_cert="$(az containerapp env certificate list \
    --resource-group "$RESOURCE_GROUP" --name "$CONTAINER_ENV" \
    --managed-certificates-only \
    --query "[?name=='$CERT_NAME']" -o json 2>/dev/null || echo '[]')"

  if [[ "$(jq 'length' <<<"$existing_cert")" == "0" ]]; then
    log "Phase 3b: creating managed certificate $CERT_NAME for $CUSTOM_DOMAIN"
    az containerapp env certificate create \
      --resource-group "$RESOURCE_GROUP" \
      --name "$CONTAINER_ENV" \
      --certificate-name "$CERT_NAME" \
      --hostname "$CUSTOM_DOMAIN" \
      --validation-method CNAME >/dev/null
  else
    log "Phase 3b: managed certificate $CERT_NAME already exists; waiting for it to provision"
  fi

  local waited=0 state=""
  while (( waited < 900 )); do
    state="$(az containerapp env certificate list \
      --resource-group "$RESOURCE_GROUP" --name "$CONTAINER_ENV" \
      --managed-certificates-only \
      --query "[?name=='$CERT_NAME'].properties.provisioningState | [0]" -o tsv 2>/dev/null || true)"
    [[ "$state" == "Succeeded" ]] && break
    sleep 20
    waited=$((waited + 20))
  done
  [[ "$state" == "Succeeded" ]] \
    || die "$CERT_NAME did not reach provisioningState Succeeded within 15 minutes (last state: $state)"

  CERT_ID="$(az containerapp env certificate list \
    --resource-group "$RESOURCE_GROUP" --name "$CONTAINER_ENV" \
    --managed-certificates-only \
    --query "[?name=='$CERT_NAME'].id | [0]" -o tsv)"
  log "Phase 3c: redeploying $CUSTOM_DOMAIN with certificate $CERT_ID (SniEnabled)"
}

log "Phase 3: container app"
bind_custom_domain_certificate

if [[ -n "$CUSTOM_DOMAIN" ]]; then
  # The custom domain is the public URL; the FQDN stays an accepted host.
  FQDN="$LIVE_FQDN"
  if [[ -z "$FQDN" ]]; then
    FQDN="$(az containerapp show --resource-group "$RESOURCE_GROUP" --name "$APP_NAME" \
      --query properties.configuration.ingress.fqdn -o tsv)"
  fi
  PHASE3="$(deploy_app "$CERT_ID" "https://$CUSTOM_DOMAIN" "$FQDN")"
else
  PHASE3="$(deploy_app "" "" "")"
fi
PUBLIC_URL="$(jq -r .publicUrl.value <<<"$PHASE3")"
APP_FQDN="$(jq -r .appFqdn.value <<<"$PHASE3")"

if [[ -n "$FOUNDRY_RESOURCE_ID" ]]; then
  log "Phase 4: granting Cognitive Services User on the Foundry resource to the app identity"
  az role assignment create \
    --assignee-object-id "$IDENTITY_PRINCIPAL" \
    --assignee-principal-type ServicePrincipal \
    --role "Cognitive Services User" \
    --scope "$FOUNDRY_RESOURCE_ID" >/dev/null
else
  log "Phase 4 skipped (STAFETT_FOUNDRY_RESOURCE_ID unset)"
fi

if [[ "$SKIP_ENTRA" == true ]]; then
  log "Phase 5 skipped (--skip-entra)"
else
  log "Phase 5: Entra callback registration"
  CURRENT="$(az ad app show --id "$ENTRA_APP_ID" --query 'publicClient.redirectUris' -o json)"
  REQUIRED_CALLBACKS=("https://$APP_FQDN/callback")
  if [[ -n "$CUSTOM_DOMAIN" ]]; then
    REQUIRED_CALLBACKS+=("https://$CUSTOM_DOMAIN/callback")
  fi
  MISSING=()
  for cb in "${REQUIRED_CALLBACKS[@]}"; do
    if ! jq -e --arg u "$cb" 'index($u)' <<<"$CURRENT" >/dev/null; then
      MISSING+=("$cb")
    fi
  done
  if [[ ${#MISSING[@]} -eq 0 ]]; then
    log "Phase 5: all required redirect URIs already registered on Entra app $ENTRA_APP_ID"
  else
    log "Phase 5: adding ${MISSING[*]} as redirect URI(s) on Entra app $ENTRA_APP_ID"
    # shellcheck disable=SC2046
    az ad app update --id "$ENTRA_APP_ID" \
      --public-client-redirect-uris $(jq -r '.[]' <<<"$CURRENT") "${MISSING[@]}" >/dev/null
  fi
fi

cat <<SUMMARY

Deployed.
  MCP endpoint : $PUBLIC_URL/mcp
  Health       : $PUBLIC_URL/healthz
  Key Vault    : $(jq -r .keyVaultName.value <<<"$PHASE3")
  Memories     : $(jq -r .memoryUrl.value <<<"$PHASE3")
  Image        : $IMAGE
  Logs         : az containerapp logs show -g $RESOURCE_GROUP -n $APP_NAME --follow
SUMMARY
if [[ -n "$CUSTOM_DOMAIN" ]]; then
  echo "  Custom domain: $CUSTOM_DOMAIN ($([[ -n "$CERT_ID" ]] && echo "SniEnabled" || echo "no certificate"))"
fi
