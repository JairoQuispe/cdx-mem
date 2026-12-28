#Requires -Version 7.3
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$workspacePath = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
$runtimePath = [IO.Path]::GetFullPath((Join-Path $workspacePath 'target\context-mode-runtime'))
if (-not $runtimePath.StartsWith($workspacePath + '\', [StringComparison]::OrdinalIgnoreCase)) {
    throw 'El runtime debe permanecer dentro del workspace.'
}
$nodeCommand = Get-Command node -CommandType Application -ErrorAction Stop | Select-Object -First 1
$npmCommand = Get-Command npm.cmd -CommandType Application -ErrorAction Stop | Select-Object -First 1
$nodeVersion = (& $nodeCommand.Source --version).Trim().TrimStart('v')
if ([version]$nodeVersion -lt [version]'24.15.0') { throw 'Context Mode 2.2.25 requiere Node 24.15.0 o posterior.' }

$metadataText = & $npmCommand.Source view context-mode@2.2.25 name version repository engines dist.integrity --json
if ($LASTEXITCODE -ne 0) { throw 'No se pudo verificar el paquete oficial en npm.' }
$metadata = ($metadataText -join "`n") | ConvertFrom-Json
$expectedIntegrity = 'sha512-a8lO+69zUDNNSV9nBNj2MJxJFdOmORTiBVyTzNKt6LHf8C6/Y3ILuSo7eKNHZ4eNTryTCGcSUVR2/jczmpXmjA=='
if ($metadata.name -ne 'context-mode' -or $metadata.version -ne '2.2.25' -or
    $metadata.repository.url -ne 'git+https://github.com/mksglu/context-mode.git' -or
    $metadata.'dist.integrity' -ne $expectedIntegrity) { throw 'El origen o integridad npm no coincide con la versión oficial fijada.' }

$packagePath = Join-Path $runtimePath 'node_modules\context-mode\package.json'
$serverPath = Join-Path $runtimePath 'node_modules\context-mode\server.mjs'
$installed = $false
if ((Test-Path -LiteralPath $packagePath) -and (Test-Path -LiteralPath $serverPath)) {
    $package = Get-Content -LiteralPath $packagePath -Raw | ConvertFrom-Json
    $installed = $package.name -eq 'context-mode' -and $package.version -eq '2.2.25'
}
if (-not $installed) {
    New-Item -ItemType Directory -Path $runtimePath -Force | Out-Null
    & $npmCommand.Source install --prefix $runtimePath --save-exact --no-audit --no-fund context-mode@2.2.25
    if ($LASTEXITCODE -ne 0) { throw 'Falló la instalación local de Context Mode.' }
}

function ConvertTo-TomlString([string]$Value) {
    return '"' + $Value.Replace('\','\\').Replace('"','\"') + '"'
}
$configDirectory = Join-Path $workspacePath '.codex'
$configPath = Join-Path $configDirectory 'config.toml'
$begin = '# BEGIN cdx-mem development Context Mode'
$end = '# END cdx-mem development Context Mode'
$current = if (Test-Path -LiteralPath $configPath) { Get-Content -LiteralPath $configPath -Raw } else { '' }
$pattern = '(?ms)^' + [regex]::Escape($begin) + '\r?\n.*?^' + [regex]::Escape($end) + '\r?\n?'
if (($current.Contains($begin) -or $current.Contains($end)) -and ([regex]::Matches($current,$pattern).Count -ne 1)) {
    throw 'El bloque de Context Mode está incompleto o duplicado; no se modificó la configuración.'
}
$withoutOwnBlock = [regex]::Replace($current,$pattern,'')
if ($withoutOwnBlock -match '(?m)^\s*\[mcp_servers\.(?:context_mode|"context_mode")(?:\.|\])') {
    throw 'Ya existe otro servidor context_mode fuera del bloque administrado; no se modificó.'
}
$nodeValue = ConvertTo-TomlString $nodeCommand.Source
$serverValue = ConvertTo-TomlString $serverPath
$dataValue = ConvertTo-TomlString (Join-Path $runtimePath 'data')
$homeValue = ConvertTo-TomlString (Join-Path $runtimePath 'isolated-codex-home')
$block = @"
$begin
[mcp_servers.context_mode]
command = $nodeValue
args = [$serverValue, "--agent", "codex"]
enabled = true
startup_timeout_sec = 30
tool_timeout_sec = 60

[mcp_servers.context_mode.env]
CONTEXT_MODE_DATA_DIR = $dataValue
CODEX_HOME = $homeValue
$end
"@
$candidate = if ([regex]::IsMatch($current,$pattern)) {
    [regex]::Replace($current,$pattern,[System.Text.RegularExpressions.MatchEvaluator]{ param($match) $block + "`n" })
} else { $current.TrimEnd() + $(if ($current.Trim()) { "`n`n" } else { '' }) + $block + "`n" }
$candidate = $candidate.TrimEnd() + "`n"

# Validate without displaying config values. Python is already used by this repo.
$pythonCommand = Get-Command py.exe -CommandType Application -ErrorAction Stop | Select-Object -First 1
$candidate | & $pythonCommand.Source -3 -c 'import sys,tomllib; text=sys.stdin.read(); ok=True; exec("try:\n tomllib.loads(text)\nexcept Exception:\n ok=False"); sys.exit(0 if ok else 1)'
if ($LASTEXITCODE -ne 0) { throw 'La configuración TOML no es válida; no se modificó.' }
New-Item -ItemType Directory -Path $configDirectory -Force | Out-Null
$tempPath = Join-Path $configDirectory ('config.context-mode.' + [guid]::NewGuid().ToString('N') + '.tmp')
$candidate | Set-Content -LiteralPath $tempPath -Encoding utf8NoBOM -NoNewline
Move-Item -LiteralPath $tempPath -Destination $configPath -Force

[pscustomobject]@{ package='context-mode'; version='2.2.25'; node=$nodeVersion; runtime=$runtimePath; config=$configPath; global_config_changed=$false; hooks_installed=$false; next_step='Abrir una conversación nueva de Codex en este proyecto.' } | ConvertTo-Json -Compress
