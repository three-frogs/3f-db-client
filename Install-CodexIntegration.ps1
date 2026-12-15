[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [uri]$McpUrl
)

$ErrorActionPreference = 'Stop'

if ($McpUrl.Scheme -ne 'http' -or $McpUrl.Host -ne '127.0.0.1' -or
    $McpUrl.AbsolutePath -ne '/mcp' -or $McpUrl.UserInfo -or $McpUrl.Query -or $McpUrl.Fragment) {
    throw 'Use the http://127.0.0.1:<port>/mcp address shown in the 3f-db-client MCP panel.'
}

if (-not $env:THREEF_DB_MCP_TOKEN) {
    throw 'Set THREEF_DB_MCP_TOKEN to the token shown in the MCP panel before running this script.'
}

$cli = Get-Command codex.cmd -ErrorAction SilentlyContinue
if (-not $cli) { $cli = Get-Command codex -ErrorAction Stop }

$headers = @{
    Authorization = "Bearer $env:THREEF_DB_MCP_TOKEN"
    Accept = 'application/json, text/event-stream'
}
$request = @{
    jsonrpc = '2.0'
    id = 1
    method = 'initialize'
    params = @{
        protocolVersion = '2025-11-25'
        capabilities = @{}
        clientInfo = @{ name = '3f-db-client installer'; version = '1.0' }
    }
}
$response = Invoke-RestMethod -Uri $McpUrl -Method Post -ContentType 'application/json' `
    -Headers $headers -Body ($request | ConvertTo-Json -Depth 5 -Compress) -TimeoutSec 5
if ($response.result.serverInfo.name -ne '3f-db-client') {
    throw 'The supplied endpoint did not identify itself as 3f-db-client.'
}

$codexDirectory = $env:CODEX_HOME
if (-not $codexDirectory) {
    $codexDirectory = Join-Path ([Environment]::GetFolderPath('UserProfile')) '.codex'
}
$source = Join-Path $PSScriptRoot 'skills/3f-db-client/SKILL.md'
$skillDirectory = Join-Path $codexDirectory 'skills/3f-db-client'
$installedSkill = Join-Path $skillDirectory 'SKILL.md'
if (Test-Path -LiteralPath $installedSkill) {
    if ((Get-FileHash -LiteralPath $source).Hash -ne (Get-FileHash -LiteralPath $installedSkill).Hash) {
        throw "A different skill already exists at $installedSkill."
    }
} else {
    New-Item -ItemType Directory -Path $skillDirectory -Force | Out-Null
    Copy-Item -LiteralPath $source -Destination $installedSkill
}

& $cli.Source mcp add threef-db-client --url $McpUrl.AbsoluteUri --bearer-token-env-var THREEF_DB_MCP_TOKEN
if ($LASTEXITCODE -ne 0) { throw "The skill was installed, but Codex MCP registration failed (exit $LASTEXITCODE)." }

& $cli.Source mcp get threef-db-client
if ($LASTEXITCODE -ne 0) { throw "MCP registration could not be verified (exit $LASTEXITCODE)." }
