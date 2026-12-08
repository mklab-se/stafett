# stafett-mcp on Azure

The hosted MCP server for Stafett (`crates/stafett-mcp`): one shared memory
for every AI harness a person uses, at `https://stafett.mklab.se/mcp`. It is a
thin HTTP frontend over `stafett-engine`, the same engine the CLI and the
local stdio server (`stafett mcp serve`) run. It is its own OAuth 2.1
authorization server: people sign in with Microsoft, only addresses on the
allowlist get a token, and each signed-in user gets an engine over their own
folder of memories in Blob storage.

## What gets deployed

`main.bicep`, into one resource group:

| Resource | Name | Purpose |
|---|---|---|
| User-assigned identity | `id-stafett-mcp` | The server's only credential: pulls the image, reads and writes the vault and the memories, calls the AI |
| Container registry | `crstafett<suffix>` | The image; admin user off, pulls through the identity (AcrPull) |
| Key Vault | `kv-stafett-<suffix>` | RBAC only, soft delete and purge protection: the token-signing key (`jwt-signing-key`) and one record per user (`user-<hash>`: pinned Microsoft identity, token generation, refresh chains). The identity has Key Vault Secrets Officer |
| Storage account | `ststafett<suffix>` | Private `memories` container, no shared keys, versioning and 30-day soft delete. One folder per user, named by a 32-hex hash of the sign-in address. The identity has Storage Blob Data Contributor |
| Log Analytics | `log-stafett` | Container logs |
| Container Apps environment | `cae-stafett` | Consumption |
| Container App | `stafett-mcp` | The server, exactly one replica |

## One-time setup

Everything here is done once, by hand, by someone who owns the subscription.

### 1. Resource group

```bash
az login
az group create -n stafett -l swedencentral
```

### 2. Entra app registration

Users sign in through this app. The server is a public client (PKCE, no
secret) and asks only for `openid email profile`; it never calls Graph.

```bash
az ad app create \
  --display-name "Stafett" \
  --sign-in-audience AzureADandPersonalMicrosoftAccount \
  --public-client-redirect-uris http://localhost:8080/callback \
  --query appId -o tsv
```

The printed `appId` is `STAFETT_CLIENT_ID`. For an allowlist that is only
work accounts of your own tenant, prefer `--sign-in-audience AzureADMyOrg` and
deploy with `STAFETT_MCP_MICROSOFT_TENANT=<tenant id>` (set the GitHub
variable of the same name for CI): sign-in then goes through the tenant's own
authority and an ID token from any other tenant is refused, so the very first
sign-in cannot be taken by a look-alike account in a foreign tenant. `deploy.sh` (without
`--skip-entra`) adds `https://<fqdn>/callback` and
`https://stafett.mklab.se/callback` to the app's public-client redirect URIs.

The audience must include personal accounts only if someone on the
allowlist signs in with one. The server accepts any tenant (`common`), checks
the ID token's signature, issuer (`https://login.microsoftonline.com/<tid>/v2.0`),
audience, nonce and expiry, and takes the account's principal name
(`preferred_username`, lower-cased) as the identity. The first sign-in pins
that address to the account's tenant and object id; a later sign-in with the
same address from another account is refused.

### 3. DNS for the custom domain

Before the first deploy with `STAFETT_MCP_CUSTOM_DOMAIN=stafett.mklab.se`:

| Record | Name | Value |
|---|---|---|
| CNAME | `stafett` | the Container App's FQDN (`stafett-mcp.<env>.swedencentral.azurecontainerapps.io`) |
| TXT | `asuid.stafett` | the environment's custom domain verification id |

The FQDN and verification id exist after a first deploy without the custom
domain:

```bash
az containerapp show -g stafett -n stafett-mcp --query properties.configuration.ingress.fqdn -o tsv
az containerapp env show -g stafett -n cae-stafett \
  --query properties.customDomainConfiguration.customDomainVerificationId -o tsv
```

### 4. First deploy, interactively

```bash
STAFETT_CLIENT_ID=<appId> \
STAFETT_MCP_ALLOWED_EMAILS=you@example.com \
deploy/azure/deploy.sh                       # ~10 min the first time (ACR build)

# after the DNS records exist:
STAFETT_CLIENT_ID=<appId> \
STAFETT_MCP_ALLOWED_EMAILS=you@example.com \
STAFETT_MCP_CUSTOM_DOMAIN=stafett.mklab.se \
deploy/azure/deploy.sh --skip-build
```

The custom domain takes three steps, since a managed certificate can only be
created for a hostname that is already bound: bind it without TLS
(`Disabled`), create the managed certificate `stafett-mcp-managed` and poll
until it provisions (up to 15 minutes), then rebind with the certificate
(`SniEnabled`). From then on `https://stafett.mklab.se` is the public URL
(OAuth issuer and resource `https://stafett.mklab.se/mcp`), and the Container
Apps FQDN stays an accepted host. Later runs see the live `SniEnabled`
binding and skip all three steps. Tokens issued under the FQDN before the
switch stop working; clients sign in again.

### 5. The AI

Without `STAFETT_MCP_AI_CONFIG` the server runs without AI: keyword routing
and plain appending. With it, the engine routes with Decision-1.1 (`eval`)
and curates with a chat model, as configured in Ailloy YAML. The config must
not contain keys.

The workspace is on Ailloy 4, whose auth options are `env`, `api_key`,
`keychain`, `azure_cli` and `gcloud_cli`: there is no managed identity yet.
Until Ailloy 5 (`auth: { managed_identity: true }`) is adopted, put the
provider key in the vault and name it:

```bash
az keyvault secret set --vault-name <kv-name> --name ai-api-key --value <key>
# deploy with:
STAFETT_MCP_AI_KEY_SECRET=ai-api-key \
STAFETT_MCP_AI_CONFIG="$(cat ai.yaml)"       # nodes use auth: { env: STAFETT_AI_API_KEY }
```

The key reaches the container as a Key Vault-referenced Container App secret
(`STAFETT_MCP_AI_KEY_ENV`, default `STAFETT_AI_API_KEY`). Once on managed
identity, grant the identity access to the Foundry resource, which lives in
another resource group, so Bicep does not do it:

```bash
az role assignment create \
  --assignee-object-id "$(az identity show -g stafett -n id-stafett-mcp --query principalId -o tsv)" \
  --assignee-principal-type ServicePrincipal \
  --role "Cognitive Services User" \
  --scope <foundry resource id>
```

or run `deploy.sh` with `STAFETT_FOUNDRY_RESOURCE_ID=<foundry resource id>`,
which does the same (it needs role-assignment rights on that resource; CI has
none, so leave it unset there).

### 6. GitHub OIDC for CI deploys

```bash
STAFETT_CLIENT_ID=<appId> \
STAFETT_MCP_ALLOWED_EMAILS=you@example.com \
STAFETT_MCP_CUSTOM_DOMAIN=stafett.mklab.se \
deploy/azure/setup-github-oidc.sh
```

Run it after the first deploy (so the condition can pin the server's own
identity). It creates the deploy identity `id-stafett-deploy` with a
federated credential for `repo:mklab-se/stafett:environment:production`, the
`production` GitHub environment (deployments from `main` and `v*` tags only),
a tag ruleset (only admins may create, move or delete `v*` tags), Contributor
on the resource group, and Role Based Access Control Administrator
conditioned to AcrPull, Key Vault Secrets Officer and Storage Blob Data
Contributor, to the server's identity only. It sets the repository variables
`AZURE_CLIENT_ID`, `AZURE_TENANT_ID`, `AZURE_SUBSCRIPTION_ID`,
`STAFETT_CLIENT_ID`, `STAFETT_MCP_CUSTOM_DOMAIN` and the secret
`STAFETT_MCP_ALLOWED_EMAILS`. It is idempotent.

Optional repository variables the deploy job passes on, set by hand with
`gh variable set`: `STAFETT_RG`, `STAFETT_MCP_AI_CONFIG`,
`STAFETT_MCP_ROUTER_NODE`, `STAFETT_MCP_CURATOR_NODE`,
`STAFETT_MCP_AI_KEY_SECRET`, `STAFETT_MCP_AI_KEY_ENV`,
`STAFETT_MCP_MIN_REPLICAS`. These are not read back from the live app: a CI
deploy without them removes the AI.

## CI/CD

`.github/workflows/release.yml` deploys on every `v*` tag and on manual
dispatch (`workflow_dispatch`, which runs only CI and the deploy). On a tag
the `image` job pushes `ghcr.io/mklab-se/stafett-mcp:<tag>` and the deploy
imports it into ACR instead of building again. The deploy runs
`deploy.sh --skip-entra --skip-certificate` (no Graph rights in CI; the
certificate must already be `SniEnabled`), then smoke-tests: `/healthz` is
`ok`, the discovery issuer is the deployed URL, the protected resource is
`<url>/mcp`, and an unauthenticated `POST /mcp` gets 401.

## Configuration

Every variable the running server reads is documented on `Config::from_env`
in `crates/stafett-mcp/src/config.rs`. The template sets
`STAFETT_MCP_PUBLIC_URL`, `STAFETT_MCP_ALLOWED_EMAILS`,
`STAFETT_MCP_MICROSOFT_CLIENT_ID`, `STAFETT_MCP_KEYVAULT_URL`,
`STAFETT_MCP_MEMORY_URL`, `AZURE_CLIENT_ID`, `STAFETT_MCP_ALT_HOSTS`,
`STAFETT_MCP_LOG_FORMAT=json`, `STAFETT_MCP_MARKITDOWN`, and the AI variables
when given.

## Logs

Every line is JSON on stdout, collected into `log-stafett` as
`ContainerAppConsoleLogs_CL` (`Log_s` is the line). Two structured events:
`http_request` (`method`, `route` as the matched route template, never the
path or query, `status`, `latency_ms`) and `tool_call` (`tool`, `user` as an
8-hex hash of the address, `duration_ms`, `outcome`). No address, memory
content or token is ever logged.

```kql
ContainerAppConsoleLogs_CL
| where ContainerAppName_s == "stafett-mcp" and TimeGenerated > ago(24h)
| extend line = parse_json(Log_s)
| where line.message == "tool_call"
| summarize calls = count(), p95_ms = percentile(todouble(line.duration_ms), 95)
    by tool = tostring(line.tool), outcome = tostring(line.outcome)
```

```kql
ContainerAppConsoleLogs_CL
| where ContainerAppName_s == "stafett-mcp" and TimeGenerated > ago(1h)
| extend line = parse_json(Log_s)
| where line.message == "http_request" and toint(line.status) >= 500
| project TimeGenerated, route = tostring(line.route), status = toint(line.status)
```

## Operate

```bash
az containerapp logs show -g stafett -n stafett-mcp --follow
az keyvault secret list --vault-name <kv-name> -o table
az storage blob list --auth-mode login --account-name <storage-name> -c memories -o table
az containerapp exec -g stafett -n stafett-mcp --command "stafett-mcp --convert-check /etc/os-release"
```

**Sign a user out everywhere.** There is no tool for it. Edit the user's
record (`user-<16 hex>` in the vault): raise `token_generation` by one and
save it as a new version. Every token issued before is refused within 5
minutes (the generation cache), and refresh grants answer
`session was signed out`.

**Rotating `jwt-signing-key`** invalidates every client registration and
token; clients register and sign in again.

**Refresh tokens rotate.** Presenting a retired refresh token (outside a
30-second grace for a client that sent the same one twice) revokes that
client's chain; the user's other clients go on.

**Purge protection** on the vault is irreversible: deleting the resource
group soft-deletes the vault, and Azure purges it 30 days later.

## markitdown

`remember` with a document converts it with Microsoft's `markitdown`
(`markitdown[pdf,docx,xlsx,pptx]==0.1.8` in the image). The child gets a
scrubbed environment, a throwaway `HOME`/`TMPDIR`, a 45-second timeout with
kill-on-drop, a 4 GB address-space limit, a 2 MB output cap and no stderr; at
most 2 conversions run at once. The server marks itself non-dumpable on
Linux so a compromised child cannot read its environment.

## Run locally

```bash
STAFETT_MCP_PUBLIC_URL=http://localhost:8080 \
STAFETT_MCP_ALLOWED_EMAILS=you@example.com \
STAFETT_MCP_MICROSOFT_CLIENT_ID=<appId> \
STAFETT_MCP_SECRETS_DIR=/tmp/stafett-mcp/secrets \
STAFETT_MCP_LOG_FORMAT=text \
cargo run -p stafett-mcp
```

Memories go to `/tmp/stafett-mcp/secrets/memories/<hash>/` unless
`STAFETT_MCP_MEMORY_DIR` says otherwise. The Entra app needs
`http://localhost:8080/callback` as a redirect URI (the `az ad app create`
above includes it).
