// stafett remote MCP server: Azure infrastructure.
//
// One resource group, one Container App, and the least infrastructure that
// still meets the bar: an RBAC-only Key Vault for the token-signing key and
// the user records, a storage account whose `memories` container holds every
// user's memories (one folder per user), a user-assigned managed identity as
// the only principal that can read either, ACR pulls via that same identity
// (no admin user), and logs in Log Analytics.
//
// Deployed in two phases by deploy.sh: first without `image` (so the registry
// exists to build into), then with it.

targetScope = 'resourceGroup'

@description('Azure region. Defaults to the resource group location.')
param location string = resourceGroup().location

@description('Short project name used as the naming stem.')
@minLength(3)
@maxLength(10)
param baseName string = 'stafett'

@description('Deployment environment label, e.g. spike, prod.')
param environment string = 'prod'

@description('Fully qualified container image to run. Empty skips the Container App (phase 1).')
param image string = ''

@description('Comma-separated list of Microsoft account e-mails allowed to sign in (at least one).')
param allowedEmails string

@description('Application (client) id of the Entra app registration users sign in through.')
param microsoftClientId string

@description('Entra tenant id whose accounts alone may sign in (optional; empty: any account, the allowlist decides).')
param microsoftTenant string = ''

@description('Object id of a person who should be able to manage secrets in the vault (optional).')
param vaultAdminObjectId string = ''

@description('Log verbosity for the server (RUST_LOG syntax).')
param logLevel string = 'info'

@description('Custom domain to bind to the Container App ingress, e.g. stafett.mklab.se. Empty skips custom domain binding.')
param customDomain string = ''

@description('Resource id of a managed certificate already provisioned for customDomain. Empty binds the hostname without TLS (Disabled) until the deploy script creates the certificate and redeploys.')
param customDomainCertificateId string = ''

@description('External origin the server treats as its OAuth issuer and callback base. Empty derives it from the Container Apps environment default domain.')
param publicUrlOverride string = ''

@description('Comma-separated additional hostnames the server accepts requests for, besides the public URL host.')
param altHosts string = ''

@description('Replicas kept running. 1 (the default) avoids the cold start on the first call of a conversation; 0 scales to zero when idle and costs less.')
@minValue(0)
@maxValue(1)
param minReplicas int = 1

@description('The server\'s AI: an Ailloy config (YAML or one-line JSON) naming the router (eval) and curator (chat) nodes. Keys never inline: `auth: { env: <aiKeyEnvName> }` with the key in Key Vault (aiKeySecretName). Empty: no AI (keyword routing, plain appending).')
param aiConfig string = ''

@description('Ailloy node id for the router. Empty: the engine default.')
param routerNode string = ''

@description('Ailloy node id for the curator. Empty: the engine default.')
param curatorNode string = ''

@description('Name of a Key Vault secret holding the AI provider key, given to the server as the environment variable aiKeyEnvName. Empty: none.')
param aiKeySecretName string = ''

@description('Environment variable the AI key is exposed as (what aiConfig\'s `auth: { env: ... }` names).')
param aiKeyEnvName string = 'STAFETT_AI_API_KEY'

var suffix = uniqueString(resourceGroup().id)
var tags = {
  project: baseName
  environment: environment
  'managed-by': 'bicep'
  repository: 'github.com/mklab-se/stafett'
}

var appName = '${baseName}-mcp'
var appPort = 8080

// Built-in role definition ids.
var roleKeyVaultSecretsOfficer = 'b86a8fe4-44ce-4948-aee5-eccb2c155cd7'
var roleAcrPull = '7f951dda-4ed3-4680-a7ca-43fe172d538d'
var roleStorageBlobDataContributor = 'ba92f5b4-2d11-453d-a403-e96b0029c9fe'

// ---------------------------------------------------------------------------
// Observability
// ---------------------------------------------------------------------------

resource logs 'Microsoft.OperationalInsights/workspaces@2023-09-01' = {
  name: 'log-${baseName}'
  location: location
  tags: tags
  properties: {
    sku: {
      name: 'PerGB2018'
    }
    retentionInDays: 30
    features: {
      enableLogAccessUsingOnlyResourcePermissions: true
    }
  }
}

// ---------------------------------------------------------------------------
// Identity
// ---------------------------------------------------------------------------

resource identity 'Microsoft.ManagedIdentity/userAssignedIdentities@2023-01-31' = {
  name: 'id-${baseName}-mcp'
  location: location
  tags: tags
}

// ---------------------------------------------------------------------------
// Container registry (pulls via managed identity, admin user disabled)
// ---------------------------------------------------------------------------

resource registry 'Microsoft.ContainerRegistry/registries@2023-07-01' = {
  name: 'cr${baseName}${suffix}'
  location: location
  tags: tags
  sku: {
    name: 'Basic'
  }
  properties: {
    adminUserEnabled: false
    publicNetworkAccess: 'Enabled'
  }
}

resource registryPull 'Microsoft.Authorization/roleAssignments@2022-04-01' = {
  name: guid(registry.id, identity.id, roleAcrPull)
  scope: registry
  properties: {
    roleDefinitionId: subscriptionResourceId('Microsoft.Authorization/roleDefinitions', roleAcrPull)
    principalId: identity.properties.principalId
    principalType: 'ServicePrincipal'
  }
}

// ---------------------------------------------------------------------------
// Key Vault (RBAC authorization, soft delete on)
// ---------------------------------------------------------------------------

resource vault 'Microsoft.KeyVault/vaults@2023-07-01' = {
  name: 'kv-${baseName}-${substring(suffix, 0, 8)}'
  location: location
  tags: tags
  properties: {
    tenantId: subscription().tenantId
    sku: {
      family: 'A'
      name: 'standard'
    }
    enableRbacAuthorization: true
    enableSoftDelete: true
    softDeleteRetentionInDays: 30
    // Purge protection is on: a purged vault (and the signing key and user
    // records it held) cannot be recovered. This is irreversible once set:
    // there is no way to turn it back off for this vault.
    enablePurgeProtection: true
    publicNetworkAccess: 'Enabled'
    networkAcls: {
      bypass: 'AzureServices'
      defaultAction: 'Allow'
    }
  }
}

resource vaultSecretsOfficerApp 'Microsoft.Authorization/roleAssignments@2022-04-01' = {
  name: guid(vault.id, identity.id, roleKeyVaultSecretsOfficer)
  scope: vault
  properties: {
    roleDefinitionId: subscriptionResourceId('Microsoft.Authorization/roleDefinitions', roleKeyVaultSecretsOfficer)
    principalId: identity.properties.principalId
    principalType: 'ServicePrincipal'
  }
}

resource vaultSecretsOfficerHuman 'Microsoft.Authorization/roleAssignments@2022-04-01' = if (!empty(vaultAdminObjectId)) {
  name: guid(vault.id, vaultAdminObjectId, roleKeyVaultSecretsOfficer)
  scope: vault
  properties: {
    roleDefinitionId: subscriptionResourceId('Microsoft.Authorization/roleDefinitions', roleKeyVaultSecretsOfficer)
    principalId: vaultAdminObjectId
    principalType: 'User'
  }
}

// ---------------------------------------------------------------------------
// Memories: Markdown files, one folder per user, written only by the app's
// identity (no shared keys, no public access). Soft delete and versioning
// keep an overwritten or deleted memory recoverable.
// ---------------------------------------------------------------------------

resource storage 'Microsoft.Storage/storageAccounts@2023-05-01' = {
  name: 'st${baseName}${substring(suffix, 0, 8)}'
  location: location
  tags: tags
  sku: {
    name: 'Standard_LRS'
  }
  kind: 'StorageV2'
  properties: {
    allowBlobPublicAccess: false
    allowSharedKeyAccess: false
    minimumTlsVersion: 'TLS1_2'
    supportsHttpsTrafficOnly: true
  }
}

resource blobService 'Microsoft.Storage/storageAccounts/blobServices@2023-05-01' = {
  parent: storage
  name: 'default'
  properties: {
    isVersioningEnabled: true
    deleteRetentionPolicy: {
      enabled: true
      days: 30
    }
    containerDeleteRetentionPolicy: {
      enabled: true
      days: 30
    }
  }
}

resource memoriesContainer 'Microsoft.Storage/storageAccounts/blobServices/containers@2023-05-01' = {
  parent: blobService
  name: 'memories'
  properties: {
    publicAccess: 'None'
  }
}

resource memoriesWriter 'Microsoft.Authorization/roleAssignments@2022-04-01' = {
  name: guid(storage.id, identity.id, roleStorageBlobDataContributor)
  scope: storage
  properties: {
    roleDefinitionId: subscriptionResourceId('Microsoft.Authorization/roleDefinitions', roleStorageBlobDataContributor)
    principalId: identity.properties.principalId
    principalType: 'ServicePrincipal'
  }
}

// ---------------------------------------------------------------------------
// Container Apps environment (consumption)
// ---------------------------------------------------------------------------

resource containerEnv 'Microsoft.App/managedEnvironments@2024-03-01' = {
  name: 'cae-${baseName}'
  location: location
  tags: tags
  properties: {
    appLogsConfiguration: {
      destination: 'log-analytics'
      logAnalyticsConfiguration: {
        customerId: logs.properties.customerId
        sharedKey: logs.listKeys().primarySharedKey
      }
    }
    workloadProfiles: [
      {
        name: 'Consumption'
        workloadProfileType: 'Consumption'
      }
    ]
  }
}

// ---------------------------------------------------------------------------
// The MCP server
// ---------------------------------------------------------------------------

var aiSecrets = empty(aiKeySecretName) ? [] : [
  {
    name: 'ai-api-key'
    keyVaultUrl: '${vault.properties.vaultUri}secrets/${aiKeySecretName}'
    identity: identity.id
  }
]
var aiEnv = concat(
  empty(aiConfig) ? [] : [{ name: 'STAFETT_MCP_AI_CONFIG', value: aiConfig }],
  empty(routerNode) ? [] : [{ name: 'STAFETT_MCP_ROUTER_NODE', value: routerNode }],
  empty(curatorNode) ? [] : [{ name: 'STAFETT_MCP_CURATOR_NODE', value: curatorNode }],
  empty(aiKeySecretName) ? [] : [{ name: aiKeyEnvName, secretRef: 'ai-api-key' }]
)

var publicUrl = empty(publicUrlOverride) ? 'https://${appName}.${containerEnv.properties.defaultDomain}' : publicUrlOverride

resource app 'Microsoft.App/containerApps@2024-03-01' = if (!empty(image)) {
  name: appName
  location: location
  tags: tags
  identity: {
    type: 'UserAssigned'
    userAssignedIdentities: {
      '${identity.id}': {}
    }
  }
  properties: {
    managedEnvironmentId: containerEnv.id
    workloadProfileName: 'Consumption'
    configuration: {
      activeRevisionsMode: 'Single'
      ingress: {
        external: true
        targetPort: appPort
        transport: 'auto'
        allowInsecure: false
        customDomains: empty(customDomain) ? [] : [
          {
            name: customDomain
            bindingType: empty(customDomainCertificateId) ? 'Disabled' : 'SniEnabled'
            certificateId: empty(customDomainCertificateId) ? null : customDomainCertificateId
          }
        ]
      }
      registries: [
        {
          server: registry.properties.loginServer
          identity: identity.id
        }
      ]
      secrets: aiSecrets
    }
    template: {
      containers: [
        {
          name: 'stafett-mcp'
          image: image
          resources: {
            cpu: json('0.5')
            memory: '1Gi'
          }
          env: concat([
            { name: 'PORT', value: string(appPort) }
            { name: 'RUST_LOG', value: logLevel }
            { name: 'STAFETT_MCP_PUBLIC_URL', value: publicUrl }
            { name: 'STAFETT_MCP_ALLOWED_EMAILS', value: allowedEmails }
            { name: 'STAFETT_MCP_MICROSOFT_CLIENT_ID', value: microsoftClientId }
            { name: 'STAFETT_MCP_KEYVAULT_URL', value: vault.properties.vaultUri }
            { name: 'STAFETT_MCP_MEMORY_URL', value: '${storage.properties.primaryEndpoints.blob}memories' }
            { name: 'AZURE_CLIENT_ID', value: identity.properties.clientId }
            { name: 'STAFETT_MCP_ALT_HOSTS', value: altHosts }
            { name: 'STAFETT_MCP_LOG_FORMAT', value: 'json' }
            { name: 'STAFETT_MCP_MARKITDOWN', value: '/usr/local/bin/markitdown' }
          ], empty(microsoftTenant) ? [] : [
            { name: 'STAFETT_MCP_MICROSOFT_TENANT', value: microsoftTenant }
          ], aiEnv)
          probes: [
            {
              type: 'Liveness'
              httpGet: {
                path: '/healthz'
                port: appPort
              }
              initialDelaySeconds: 3
              periodSeconds: 30
            }
            {
              type: 'Startup'
              httpGet: {
                path: '/healthz'
                port: appPort
              }
              initialDelaySeconds: 1
              periodSeconds: 2
              failureThreshold: 15
            }
          ]
        }
      ]
      scale: {
        // A single replica is required:
        //  - the short-lived in-memory OAuth state (pending authorizations,
        //    used codes) must be coherent;
        //  - token generations are cached per process for up to 5 minutes;
        //  - each user's engine serialises its writes with an in-process
        //    lock (the store's ETags catch the rest, but one writer is the
        //    design).
        minReplicas: minReplicas
        maxReplicas: 1
      }
    }
  }
  dependsOn: [
    registryPull
    vaultSecretsOfficerApp
    memoriesWriter
    memoriesContainer
  ]
}

output registryName string = registry.name
output registryLoginServer string = registry.properties.loginServer
output keyVaultName string = vault.name
output keyVaultUri string = vault.properties.vaultUri
output storageAccountName string = storage.name
output memoryUrl string = '${storage.properties.primaryEndpoints.blob}memories'
output identityClientId string = identity.properties.clientId
output identityPrincipalId string = identity.properties.principalId
output publicUrl string = publicUrl
output appFqdn string = empty(image) ? '' : app!.properties.configuration.ingress.fqdn
