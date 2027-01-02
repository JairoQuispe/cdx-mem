#Requires -Version 7.3
[CmdletBinding()]
param([switch]$Test, [string]$BinaryPath)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
function Invoke-CheckedNative {
    param([string]$ToolPath, [string[]]$ToolArguments)
    & $ToolPath @ToolArguments
    if ($LASTEXITCODE -ne 0) {
        throw "$ToolPath terminó con código $LASTEXITCODE."
    }
}
function Get-BuildRelay {
    param([string]$Source,[string]$CacheRoot)
    $taskSourceHash = (Get-FileHash -LiteralPath $Source -Algorithm SHA256).Hash.ToLowerInvariant()
    $taskCache = Join-Path $CacheRoot $taskSourceHash
    $taskAssemblyName = 'CdxMem.Relay.' + $taskSourceHash.Substring(0,16) + '.dll'
    $taskAssembly = Join-Path $taskCache $taskAssemblyName
    $taskRecord = Join-Path $taskCache 'relay.json'
    if (Test-Path -LiteralPath $taskCache) {
        $taskExisting = Get-Content -LiteralPath $taskRecord -Raw -Encoding UTF8 | ConvertFrom-Json
        if ($taskExisting.source_sha256 -ne $taskSourceHash -or $taskExisting.abi -ne 1 -or
            -not (Test-Path -LiteralPath $taskAssembly -PathType Leaf) -or
            (Get-FileHash -LiteralPath $taskAssembly -Algorithm SHA256).Hash.ToLowerInvariant() -ne $taskExisting.sha256) { throw 'La DLL de relay cacheada no coincide con sus huellas.' }
        return [pscustomobject]@{path=$taskAssembly;sha256=$taskExisting.sha256;source_sha256=$taskSourceHash}
    }
    New-Item -ItemType Directory -Path $CacheRoot -Force | Out-Null
    $taskCompile = Join-Path $CacheRoot ('.compile-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $taskCompile | Out-Null
    $taskCompiled = Join-Path $taskCompile $taskAssemblyName
    Invoke-CheckedNative 'powershell.exe' @('-NoProfile','-NonInteractive','-File',
        (Join-Path $PSScriptRoot 'scripts/memory/build-relay.ps1'),'-Source',$Source,'-Destination',$taskCompiled)
    $taskDllHash = (Get-FileHash -LiteralPath $taskCompiled -Algorithm SHA256).Hash.ToLowerInvariant()
    @{abi=1;sha256=$taskDllHash;source_sha256=$taskSourceHash;target='Windows PowerShell 5.1 .NET Framework'} |
        ConvertTo-Json | Set-Content -LiteralPath (Join-Path $taskCompile 'relay.json') -Encoding utf8NoBOM
    [IO.Directory]::Move($taskCompile,$taskCache)
    return [pscustomobject]@{path=$taskAssembly;sha256=$taskDllHash;source_sha256=$taskSourceHash}
}
$taskMemoryProfile = @{
    CARGO_PROFILE_RELEASE_OPT_LEVEL = 'z'
    CARGO_PROFILE_RELEASE_LTO = 'thin'
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS = '1'
}
$taskPreviousProfile = @{}
foreach ($taskName in $taskMemoryProfile.Keys) {
    $taskPreviousProfile[$taskName] = [Environment]::GetEnvironmentVariable($taskName, 'Process')
}
Push-Location -LiteralPath $PSScriptRoot
try {
    if (-not $IsWindows) { throw 'Este paquete se compila para Windows.' }
    foreach ($taskName in $taskMemoryProfile.Keys) {
        [Environment]::SetEnvironmentVariable($taskName, $taskMemoryProfile[$taskName], 'Process')
    }
    if ($BinaryPath) {
        $taskBinary = (Resolve-Path -LiteralPath $BinaryPath).ProviderPath
        $taskTarget = Join-Path $PSScriptRoot 'target'
    } else {
        Invoke-CheckedNative 'cargo' @('build', '--release', '--locked', '--bin', 'cdx-mem')
        $taskTarget = (Invoke-CheckedNative 'cargo' @('metadata', '--no-deps', '--format-version', '1', '--locked') | ConvertFrom-Json).target_directory
        $taskBinary = Join-Path $taskTarget 'release/cdx-mem.exe'
    }
    $taskPackage = Join-Path $PSScriptRoot 'plugins/cdx-mem'
    $taskManifest = Get-Content -LiteralPath (Join-Path $taskPackage '.codex-plugin/plugin.json') -Raw -Encoding UTF8 | ConvertFrom-Json
    $taskVersion = [string]$taskManifest.version
    $taskActualVersion = (Invoke-CheckedNative $taskBinary @('--version')).Trim()
    if ($taskVersion -ne '0.11.5' -or $taskActualVersion -ne ('cdx-mem ' + $taskVersion)) { throw 'La versión del ejecutable no coincide con el paquete 0.11.5.' }
    $taskHash = (Get-FileHash -LiteralPath $taskBinary -Algorithm SHA256).Hash.ToLowerInvariant()
    $taskRuntimeId = $taskVersion + '-' + $taskHash.Substring(0,16)
    $taskOutput = Join-Path $PSScriptRoot 'plugins/cdx-mem/bin'
    New-Item -ItemType Directory -Path $taskOutput -Force | Out-Null
    $taskRelaySource = Join-Path $PSScriptRoot 'scripts/memory/relay.cs'
    $taskRelay = Get-BuildRelay $taskRelaySource (Join-Path $taskTarget 'memory-relay')
    $taskRelayName = 'relay-' + $taskRelay.sha256.Substring(0,16) + '.dll'
    $taskRuntimeRoot = Join-Path $taskOutput 'runtime'
    $taskRuntimeDirectory = Join-Path $taskRuntimeRoot $taskRuntimeId
    $taskRuntimeBinary = Join-Path $taskRuntimeDirectory 'cdx-mem.exe'
    New-Item -ItemType Directory -Path $taskRuntimeRoot -Force | Out-Null
    if (Test-Path -LiteralPath $taskRuntimeDirectory) {
        if (-not (Test-Path -LiteralPath $taskRuntimeBinary -PathType Leaf) -or
            (Get-FileHash -LiteralPath $taskRuntimeBinary -Algorithm SHA256).Hash.ToLowerInvariant() -ne $taskHash) { throw 'El directorio versionado ya existe con contenido distinto.' }
    } else {
        $taskStage = Join-Path $taskRuntimeRoot ('.stage-' + [guid]::NewGuid().ToString('N'))
        New-Item -ItemType Directory -Path $taskStage | Out-Null
        Copy-Item -LiteralPath $taskBinary -Destination (Join-Path $taskStage 'cdx-mem.exe')
        if ((Get-FileHash -LiteralPath (Join-Path $taskStage 'cdx-mem.exe') -Algorithm SHA256).Hash.ToLowerInvariant() -ne $taskHash) { throw 'La copia del ejecutable no coincide con SHA256.' }
        [IO.Directory]::Move($taskStage,$taskRuntimeDirectory)
    }
    $taskBundledRelay = Join-Path $taskRuntimeDirectory $taskRelayName
    if (Test-Path -LiteralPath $taskBundledRelay) {
        if ((Get-FileHash -LiteralPath $taskBundledRelay -Algorithm SHA256).Hash.ToLowerInvariant() -ne $taskRelay.sha256) { throw 'La DLL versionada ya existe con contenido distinto.' }
    } else { Copy-Item -LiteralPath $taskRelay.path -Destination $taskBundledRelay }
    $taskLauncherPath = Join-Path $taskOutput 'cdx-mem.ps1'
    $taskLauncher = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'scripts/memory/cdx-mem.ps1') -Raw -Encoding UTF8
    $taskBinding = [regex]::Match($taskLauncher,'(?m)^\$taskRuntimeBinding = .* # RUNTIME_BINDING\r?$')
    if (-not $taskBinding.Success) { throw 'Falta la vinculación del launcher.' }
    $taskBindingLine = '$taskRuntimeBinding = ''' + $taskVersion + ':' + $taskHash + ':' + $taskRelay.sha256 + ''' # RUNTIME_BINDING'
    [IO.File]::WriteAllText($taskLauncherPath,$taskLauncher.Replace($taskBinding.Value,$taskBindingLine),[Text.UTF8Encoding]::new($false))
    $taskNodePath = Join-Path $taskOutput 'cdx-mem.cjs'
    $taskNode = [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'scripts/memory/cdx-mem.cjs'))
    $taskNodeBinding = [regex]::Match($taskNode,'(?m)^const RUNTIME_BINDING = .* // RUNTIME_BINDING\r?$')
    if (-not $taskNodeBinding.Success) { throw 'Falta la vinculación del bootstrap Node.' }
    $taskNodeBindingLine = 'const RUNTIME_BINDING = ''' + $taskVersion + ':' + $taskHash + ':' + $taskRelay.sha256 + '''; // RUNTIME_BINDING'
    [IO.File]::WriteAllText($taskNodePath,$taskNode.Replace($taskNodeBinding.Value,$taskNodeBindingLine),[Text.UTF8Encoding]::new($false))
    $taskMetadata = @{schema_version=2;version=$taskVersion;sha256=$taskHash;worker_protocol=2;memory_schema=6;context_schema=2;
        relay_abi=1;relay_file=$taskRelayName;relay_sha256=$taskRelay.sha256;relay_source_sha256=$taskRelay.source_sha256}
    $taskMetadataPath = Join-Path $taskOutput 'runtime.json'
    $taskMetadataTemporary = $taskMetadataPath + '.tmp-' + [guid]::NewGuid().ToString('N')
    $taskMetadata | ConvertTo-Json | Set-Content -LiteralPath $taskMetadataTemporary -Encoding utf8NoBOM
    [IO.File]::Move($taskMetadataTemporary,$taskMetadataPath,$true)
    New-Item -ItemType Directory -Path (Join-Path $taskPackage 'scripts') -Force | Out-Null
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'manage-memory.ps1') -Destination (Join-Path $taskPackage 'scripts/manage-memory.ps1') -Force
    Copy-Item -LiteralPath $taskRelaySource -Destination (Join-Path $taskPackage 'scripts/relay.cs') -Force
    $taskAllowed = [IO.Path]::GetFullPath($taskOutput).TrimEnd('\','/') + [IO.Path]::DirectorySeparatorChar
    foreach ($taskOldRuntime in Get-ChildItem -LiteralPath $taskRuntimeRoot -Directory) {
        if ($taskOldRuntime.Name -eq $taskRuntimeId) { continue }
        if (-not $taskOldRuntime.FullName.StartsWith($taskAllowed,[StringComparison]::OrdinalIgnoreCase)) { throw 'Ruta de limpieza fuera del paquete.' }
        Remove-Item -LiteralPath $taskOldRuntime.FullName -Recurse -Force
    }
    $taskLegacyBinary = Join-Path $taskOutput 'cdx-mem.exe'
    if (Test-Path -LiteralPath $taskLegacyBinary -PathType Leaf) { Remove-Item -LiteralPath $taskLegacyBinary }
    Write-Output ('cdx-mem ' + $taskVersion + ' SHA256 ' + $taskHash)
    if ($Test) {
        Invoke-CheckedNative 'py' @('-3', '-B', (Join-Path $PSScriptRoot 'tests/memory_runtime_integrity.py'))
        Invoke-CheckedNative 'py' @('-3', '-B', (Join-Path $PSScriptRoot 'tests/memory_remote_update.py'))
        Invoke-CheckedNative 'pwsh.exe' @('-NoProfile','-File',(Join-Path $PSScriptRoot 'tests/memory_launcher.ps1'))
        Invoke-CheckedNative 'pwsh.exe' @('-NoProfile','-File',(Join-Path $PSScriptRoot 'tests/memory_launcher.ps1'),'-Transport','Node')
        Invoke-CheckedNative 'cargo' @('fmt', '--check')
        Invoke-CheckedNative 'cargo' @('clippy', '--locked', '--release', '--all-targets', '--', '-D', 'warnings')
        Invoke-CheckedNative 'cargo' @('test', '--release', '--locked', '--all-targets', '--', '--test-threads=2')
        Invoke-CheckedNative 'cargo' @('build', '--release', '--locked', '--example', 'memory-token-counts')
        $taskRunRoot = Join-Path $taskTarget ("memory-phase7/build-test-" + [guid]::NewGuid().ToString('N'))
        foreach ($taskSuite in @('memory_protocol.py', 'memory_graph.py', 'memory_branches.py', 'memory_codebase.py', 'memory_codebase_impact.py', 'memory_codebase_context.py', 'memory_codebase_languages.py', 'memory_e2e.py', 'memory_package.py', 'memory_worker.py', 'memory_worker_ipc.py', 'memory_worker_host.py', 'memory_capture_e2e.py')) {
            $taskSuiteArguments = @('-3', '-B', (Join-Path $PSScriptRoot "tests/$taskSuite"))
            if ($taskSuite -in @('memory_worker_ipc.py', 'memory_worker_host.py', 'memory_capture_e2e.py')) {
                $taskSuiteArguments += @('--binary', $taskBinary, '--artifacts', (Join-Path $taskRunRoot ([IO.Path]::GetFileNameWithoutExtension($taskSuite))))
            }
            Invoke-CheckedNative 'py' $taskSuiteArguments
        }
        Invoke-CheckedNative 'py' @('-3', '-B', (Join-Path $PSScriptRoot 'tests/memory_worker.py'), '--measure-hooks')
        Invoke-CheckedNative 'py' @('-3', '-B', (Join-Path $PSScriptRoot 'tests/memory_capture_e2e.py'), '--abort-before-stop', '--artifacts', (Join-Path $taskRunRoot 'capture-abort'))
        Invoke-CheckedNative 'py' @('-3', '-B', (Join-Path $PSScriptRoot 'tests/memory_capture_e2e.py'), '--probe-compact', '--artifacts', (Join-Path $taskRunRoot 'capture-compact'))
        Invoke-CheckedNative 'py' @('-3', '-B', (Join-Path $PSScriptRoot 'tests/memory_codebase_admission.py'), '--binary', $taskBinary, '--artifacts', (Join-Path $taskRunRoot 'codebase-admission'))
        Invoke-CheckedNative 'py' @('-3', '-B', (Join-Path $PSScriptRoot 'tests/memory_codebase_incremental.py'), '--binary', $taskBinary, '--sizes', '64', '--artifacts', (Join-Path $taskRunRoot 'codebase-incremental'))
        Invoke-CheckedNative 'py' @('-3', '-B', (Join-Path $PSScriptRoot 'tests/memory_reliability_phase7.py'), '--artifacts', (Join-Path $taskRunRoot 'reliability'))
        Invoke-CheckedNative 'py' @('-3', '-B', (Join-Path $PSScriptRoot 'tests/memory_evaluation.py'), '--self-check')
        Invoke-CheckedNative 'py' @('-3', '-B', (Join-Path $PSScriptRoot 'tests/memory_progressive.py'), '--artifacts', (Join-Path $taskRunRoot 'progressive'))
        Invoke-CheckedNative 'py' @('-3', '-B', (Join-Path $PSScriptRoot 'tests/memory_schema_cost.py'), '--artifacts', (Join-Path $taskRunRoot 'schema-cost'))
        Invoke-CheckedNative 'py' @('-3', '-B', (Join-Path $PSScriptRoot 'tests/memory_observer_e2e.py'), '--artifacts', (Join-Path $taskRunRoot 'observer'))
        Invoke-CheckedNative 'py' @('-3', '-B', (Join-Path $PSScriptRoot 'tests/memory_retrieval_corpus.py'), '--artifacts', (Join-Path $taskRunRoot 'retrieval'))
        Invoke-CheckedNative 'py' @('-3', '-B', (Join-Path $PSScriptRoot 'tests/memory_context_e2e.py'), '--artifacts', (Join-Path $taskRunRoot 'context'))
        Invoke-CheckedNative 'py' @('-3', '-B', (Join-Path $PSScriptRoot 'tests/memory_lifecycle_e2e.py'), '--artifacts', (Join-Path $taskRunRoot 'lifecycle'))
    }
}
finally {
    foreach ($taskName in $taskMemoryProfile.Keys) {
        [Environment]::SetEnvironmentVariable($taskName, ($taskPreviousProfile[$taskName] ?? [NullString]::Value), 'Process')
    }
    Pop-Location
}
