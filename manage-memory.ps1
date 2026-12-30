#Requires -Version 7.3
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('Install','Update','Uninstall','Status','Purge')][string]$Action,
    [string]$CodexHome,
    [string]$CodexExe,
    [string]$DatabasePath,
    [string]$Project,
    [string]$MarketplaceRoot,
    [string]$ConfirmProjectId,
    [switch]$Json
)
$ErrorActionPreference = 'Stop'
$taskPhase = 'preflight'
$taskPrepared = $null
$taskInstalled = $null
$taskBefore = @()
$taskBackup = $null
$taskNativeChanged = $false
$taskRolledBack = $false
$taskRollbackFailed = $false
$taskCandidate = $null
$taskOutcome = $null
$taskManagementLock = $null
$taskActivated = $false
$taskActivationAttempted = $false
$taskMarketplaceChanged = $false
$taskPriorMarketplace = $null
$taskPriorSourceStable = $false
$taskLastProject = $null

function Invoke-ManagementProcess {
    param([string]$Executable,[string[]]$Arguments,[int]$TimeoutSeconds=60)
    $taskInfo = [Diagnostics.ProcessStartInfo]::new($Executable)
    $taskInfo.UseShellExecute = $false
    $taskInfo.CreateNoWindow = $true
    $taskInfo.RedirectStandardInput = $true
    $taskInfo.RedirectStandardOutput = $true
    $taskInfo.RedirectStandardError = $true
    $taskInfo.StandardOutputEncoding = [Text.UTF8Encoding]::new($false)
    $taskInfo.StandardErrorEncoding = [Text.UTF8Encoding]::new($false)
    $taskInfo.WorkingDirectory = $Project
    $taskInfo.Environment['CODEX_HOME'] = $CodexHome
    $taskInfo.Environment['PLUGIN_DATA'] = ''
    foreach ($taskArg in $Arguments) { $taskInfo.ArgumentList.Add($taskArg) }
    $taskProcess = [Diagnostics.Process]::Start($taskInfo)
    try {
        $taskOut = $taskProcess.StandardOutput.ReadToEndAsync()
        $taskErr = $taskProcess.StandardError.ReadToEndAsync()
        $taskProcess.StandardInput.Close()
        if (-not $taskProcess.WaitForExit($TimeoutSeconds*1000)) {
            $taskProcess.Kill($true); $taskProcess.WaitForExit()
            throw 'management_process_timeout'
        }
        $taskText = $taskOut.GetAwaiter().GetResult()
        $taskErrorText = $taskErr.GetAwaiter().GetResult()
        if ($taskProcess.ExitCode -ne 0) {
            if ($taskErrorText.Trim() -cin @(
                'cdx-mem: Close unverified legacy memory clients before migration or purge.',
                'cdx-mem: Close memory clients from the previous runtime before schema migration.'
            )) { throw 'previous_clients_active' }
            throw 'management_process_failed'
        }
        return $taskText
    }
    finally { $taskProcess.Dispose() }
}
function Invoke-Codex {
    param([string[]]$Arguments)
    return Invoke-ManagementProcess $CodexExe $Arguments
}
function Invoke-Lifecycle {
    param([string]$Runtime,[string[]]$Arguments)
    $taskText = Invoke-ManagementProcess $Runtime (@('--db',$DatabasePath,'--project',$Project,'lifecycle') + $Arguments)
    $taskValue = $taskText | ConvertFrom-Json
    if ($taskValue.PSObject.Properties.Name -contains 'lifecycle') {
        $script:taskLastProject = $taskValue.project
        return $taskValue.lifecycle
    }
    return $taskValue
}
function Assert-RuntimeBinary {
    param([string]$Path,[string]$Digest,[string]$Location)
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { throw "${Location}_runtime_missing" }
    if ((Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash -ne $Digest) { throw "${Location}_runtime_hash_mismatch" }
}
function Get-PackageRuntime {
    param([string]$Package,[string]$Location='package')
    $taskManifest = Get-Content -LiteralPath (Join-Path $Package '.codex-plugin/plugin.json') -Raw -Encoding UTF8 | ConvertFrom-Json
    $taskMeta = Get-Content -LiteralPath (Join-Path $Package 'bin/runtime.json') -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($taskManifest.name -ne 'cdx-mem' -or $taskManifest.version -ne $taskMeta.version -or
        $taskMeta.schema_version -notin @(1,2) -or $taskMeta.worker_protocol -ne 2 -or $taskMeta.memory_schema -notin @(3,4,5,6) -or
        $taskMeta.context_schema -notin @(1,2) -or $taskMeta.version -notmatch '^\d+\.\d+\.\d+(?:-[A-Za-z0-9.-]+)?$' -or
        $taskMeta.sha256 -notmatch '^[a-fA-F0-9]{64}$') { throw 'invalid_package_metadata' }
    $taskDigest = ([string]$taskMeta.sha256).ToLowerInvariant()
    $taskId = [string]$taskMeta.version + '-' + $taskDigest.Substring(0,16)
    $taskBinary = Join-Path $Package ('bin/runtime/' + $taskId + '/cdx-mem.exe')
    Assert-RuntimeBinary $taskBinary $taskDigest $Location
    $taskRelayHash = $null
    $taskRelayName = $null
    if ($taskMeta.schema_version -eq 2) {
        if ($taskMeta.relay_abi -ne 1 -or $taskMeta.relay_sha256 -notmatch '^[a-fA-F0-9]{64}$' -or
            $taskMeta.relay_source_sha256 -notmatch '^[a-fA-F0-9]{64}$') { throw 'invalid_relay_metadata' }
        $taskRelayHash = ([string]$taskMeta.relay_sha256).ToLowerInvariant()
        $taskRelayName = 'relay-' + $taskRelayHash.Substring(0,16) + '.dll'
        if ($taskMeta.relay_file -cne $taskRelayName) { throw 'invalid_relay_filename' }
        $taskRelayPath = Join-Path (Split-Path -Parent $taskBinary) $taskRelayName
        $taskSourcePath = Join-Path $Package 'scripts/relay.cs'
        if (-not (Test-Path -LiteralPath $taskRelayPath -PathType Leaf) -or
            -not (Test-Path -LiteralPath $taskSourcePath -PathType Leaf) -or
            (Get-FileHash -LiteralPath $taskRelayPath -Algorithm SHA256).Hash.ToLowerInvariant() -ne $taskRelayHash -or
            (Get-FileHash -LiteralPath $taskSourcePath -Algorithm SHA256).Hash.ToLowerInvariant() -ne $taskMeta.relay_source_sha256) { throw 'invalid_relay_hash' }
        $taskBinding = $taskMeta.version + ':' + $taskDigest + ':' + $taskRelayHash
        $taskLauncherPath = Join-Path $Package 'bin/cdx-mem.ps1'
        $taskLauncherBinding = '$taskRuntimeBinding = ''' + $taskBinding + ''' # RUNTIME_BINDING'
        if (-not (Test-Path -LiteralPath $taskLauncherPath -PathType Leaf) -or
            -not ([IO.File]::ReadAllLines($taskLauncherPath) -ccontains $taskLauncherBinding)) { throw 'invalid_powershell_launcher_binding' }
        $taskNodePath = Join-Path $Package 'bin/cdx-mem.cjs'
        $taskNodeBinding = 'const RUNTIME_BINDING = ''' + $taskBinding + '''; // RUNTIME_BINDING'
        if (-not (Test-Path -LiteralPath $taskNodePath -PathType Leaf) -or
            -not ([IO.File]::ReadAllLines($taskNodePath) -ccontains $taskNodeBinding)) { throw 'invalid_node_bootstrap_binding' }
        if ($Location -eq 'package' -and $Action -in @('Install','Update')) {
            $script:taskNodeExe = (Get-Command node.exe -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
            $taskNodeVersion = (Invoke-ManagementProcess $taskNodeExe @('--version')).Trim()
            if ($taskNodeVersion -notmatch '^v(\d+)\.\d+\.\d+' -or [int]$Matches[1] -lt 22) { throw 'node_22_required' }
        }
    }
    return [pscustomobject]@{ package=$Package; version=[string]$taskMeta.version; sha256=$taskDigest; id=$taskId;
        schemaVersion=$taskMeta.schema_version;relayHash=$taskRelayHash;relayFile=$taskRelayName;
        binary=$taskBinary; runtime=(Join-Path $CodexHome ('memory/cdx-mem/runtimes/' + $taskId + '/cdx-mem.exe')) }
}
function Publish-Runtime {
    param($PackageRuntime)
    if (Test-Path -LiteralPath (Split-Path -Parent $PackageRuntime.runtime)) {
        Assert-RuntimeBinary $PackageRuntime.runtime $PackageRuntime.sha256 'external'
    }
    if ($PackageRuntime.schemaVersion -eq 2) {
        $taskVersion = Invoke-ManagementProcess $taskNodeExe @((Join-Path $PackageRuntime.package 'bin/cdx-mem.cjs'),'--version')
    } else {
        $taskLauncher = Join-Path $PackageRuntime.package 'bin/cdx-mem.ps1'
        $taskVersion = Invoke-ManagementProcess 'powershell.exe' @('-NoProfile','-NonInteractive','-File',$taskLauncher,'--version')
    }
    if ($taskVersion.Trim() -notin @(('cdx-mem ' + $PackageRuntime.version),('codex-memory ' + $PackageRuntime.version))) { throw 'runtime_identity_mismatch' }
    Assert-PublishedRuntime $PackageRuntime
}
function Assert-PublishedRuntime {
    param($PackageRuntime)
    Assert-RuntimeBinary $PackageRuntime.runtime $PackageRuntime.sha256 'external'
    if ($PackageRuntime.schemaVersion -eq 2) {
        $taskPublishedRelay = Join-Path (Split-Path -Parent $PackageRuntime.runtime) $PackageRuntime.relayFile
        if (-not (Test-Path -LiteralPath $taskPublishedRelay -PathType Leaf) -or
            (Get-FileHash -LiteralPath $taskPublishedRelay -Algorithm SHA256).Hash.ToLowerInvariant() -ne $PackageRuntime.relayHash) { throw 'published_relay_mismatch' }
    }
}
function Get-CachePackages {
    $taskCache = Join-Path $CodexHome 'plugins/cache'
    if (-not (Test-Path -LiteralPath $taskCache -PathType Container)) { return @() }
    $taskFound = @()
    foreach ($taskManifestPath in Get-ChildItem -LiteralPath $taskCache -Filter plugin.json -File -Recurse) {
        if ($taskManifestPath.Directory.Name -ne '.codex-plugin') { continue }
        $taskRelative = [IO.Path]::GetRelativePath($taskCache,$taskManifestPath.FullName)
        if (($taskRelative -split '[\\/]')[0] -ne $taskMarketplaceName) { continue }
        $taskManifest = Get-Content -LiteralPath $taskManifestPath.FullName -Raw -Encoding UTF8 | ConvertFrom-Json
        if ($taskManifest.name -eq 'cdx-mem') {
            $taskFound += [pscustomobject]@{ path=$taskManifestPath.Directory.Parent.FullName; version=[string]$taskManifest.version }
        }
    }
    return $taskFound
}
function Assert-CachePath {
    param([string]$Path)
    $taskAllowed = [IO.Path]::GetFullPath((Join-Path $CodexHome 'plugins/cache')).TrimEnd('\','/') + [IO.Path]::DirectorySeparatorChar
    if (-not ([IO.Path]::GetFullPath($Path)).StartsWith($taskAllowed,[StringComparison]::OrdinalIgnoreCase)) { throw 'invalid_cache_path' }
    $taskMetadata = Get-Content -LiteralPath (Join-Path $Path '.codex-plugin/plugin.json') -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($taskMetadata.name -ne 'cdx-mem') { throw 'invalid_cache_identity' }
}
function Backup-CachePackages {
    param([object[]]$Packages)
    $taskDirectory = Join-Path $CodexHome ('memory/cdx-mem/management/transactions/' + [guid]::NewGuid().ToString('N'))
    [IO.Directory]::CreateDirectory($taskDirectory) | Out-Null
    $taskEntries = @()
    for ($taskIndex=0; $taskIndex -lt $Packages.Count; $taskIndex++) {
        Assert-CachePath $Packages[$taskIndex].path
        $taskDestination = Join-Path $taskDirectory ('package-' + $taskIndex)
        Copy-Item -LiteralPath $Packages[$taskIndex].path -Destination $taskDestination -Recurse
        $taskEntries += @{originalPath=$Packages[$taskIndex].path;backupPath=$taskDestination}
    }
    @{version=1;pluginId=$taskPluginId;packages=$taskEntries} | ConvertTo-Json -Depth 8 |
        Set-Content -LiteralPath (Join-Path $taskDirectory 'backup.json') -Encoding utf8NoBOM
    return [pscustomobject]@{path=$taskDirectory;packages=$taskEntries}
}
function Restore-CachePackages {
    param($Backup)
    foreach ($taskPackage in @(Get-CachePackages)) {
        Assert-CachePath $taskPackage.path
        Remove-Item -LiteralPath $taskPackage.path -Recurse -Force
    }
    foreach ($taskEntry in $Backup.packages) {
        $taskAllowed = [IO.Path]::GetFullPath((Join-Path $CodexHome 'plugins/cache')).TrimEnd('\','/') + [IO.Path]::DirectorySeparatorChar
        if (-not ([IO.Path]::GetFullPath($taskEntry.originalPath)).StartsWith($taskAllowed,[StringComparison]::OrdinalIgnoreCase)) { throw 'invalid_restore_path' }
        [IO.Directory]::CreateDirectory((Split-Path -Parent $taskEntry.originalPath)) | Out-Null
        Copy-Item -LiteralPath $taskEntry.backupPath -Destination $taskEntry.originalPath -Recurse
    }
}
function Write-InstallRecord {
    param($Record)
    $taskParent = Split-Path -Parent $taskRecordPath
    [IO.Directory]::CreateDirectory($taskParent) | Out-Null
    $taskTemporary = Join-Path $taskParent ('.record-' + [guid]::NewGuid().ToString('N') + '.json')
    $Record | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $taskTemporary -Encoding utf8NoBOM
    [IO.File]::Move($taskTemporary,$taskRecordPath,$true)
}
function Test-PackageCopy {
    param([string]$Source,[string]$Copy)
    if (-not (Test-Path -LiteralPath $Source -PathType Container) -or -not (Test-Path -LiteralPath $Copy -PathType Container)) { return $false }
    $taskSourceFiles = [Collections.Generic.Dictionary[string,string]]::new([StringComparer]::Ordinal)
    $taskCopyFiles = [Collections.Generic.Dictionary[string,string]]::new([StringComparer]::Ordinal)
    foreach ($taskPair in @(@{root=$Source;files=$taskSourceFiles},@{root=$Copy;files=$taskCopyFiles})) {
        foreach ($taskFile in Get-ChildItem -LiteralPath $taskPair.root -Recurse -File -Force) {
            $taskRelative = [IO.Path]::GetRelativePath($taskPair.root,$taskFile.FullName).Replace('\','/')
            $taskPair.files.Add($taskRelative,(Get-FileHash -LiteralPath $taskFile.FullName -Algorithm SHA256).Hash)
        }
    }
    if ($taskSourceFiles.Count -ne $taskCopyFiles.Count) { return $false }
    foreach ($taskFile in $taskSourceFiles.GetEnumerator()) {
        if (-not $taskCopyFiles.ContainsKey($taskFile.Key) -or $taskCopyFiles[$taskFile.Key] -cne $taskFile.Value) { return $false }
    }
    return $true
}
function Get-MarketplacePathKey {
    param([string]$Path)
    $taskPath = [IO.Path]::GetFullPath($Path).Replace('/','\').TrimEnd('\')
    if ($taskPath.StartsWith('\\?\UNC\',[StringComparison]::OrdinalIgnoreCase)) { return '\\' + $taskPath.Substring(8) }
    if ($taskPath.StartsWith('\\?\',[StringComparison]::Ordinal)) { return $taskPath.Substring(4) }
    return $taskPath
}
function Assert-ExclusiveMarketplaceSourceChange {
    $taskOthersListing = Invoke-Codex @('plugin','list','--marketplace',$taskMarketplaceName,'--json') | ConvertFrom-Json
    if (@($taskOthersListing.installed | Where-Object { $_.pluginId -ne $taskPluginId }).Count -gt 0) {
        $script:taskPhase = 'marketplace_source_has_other_installed_plugins'
        throw 'marketplace_source_has_other_installed_plugins'
    }
}
function Set-ManagedMarketplaceSource {
    param([string]$Root)
    $taskCurrentList = Invoke-Codex @('plugin','marketplace','list','--json') | ConvertFrom-Json
    $taskCurrent = @($taskCurrentList.marketplaces | Where-Object { $_.name -eq $taskMarketplaceName })
    if ($taskCurrent.Count -gt 1) { throw 'ambiguous_marketplace' }
    if ($taskCurrent.Count -eq 1 -and
        (Get-MarketplacePathKey $taskCurrent[0].root) -cne (Get-MarketplacePathKey $Root)) {
        Assert-ExclusiveMarketplaceSourceChange
        $null = Invoke-Codex @('plugin','marketplace','remove',$taskMarketplaceName,'--json')
    }
    $null = Invoke-Codex @('plugin','marketplace','add',$Root,'--json')
}
try {
    $taskOriginalDirectory = (Get-Location).ProviderPath
    if (-not $CodexHome) {
        $CodexHome = $env:CODEX_HOME
        if (-not $CodexHome) { $CodexHome = Join-Path $env:USERPROFILE '.codex' }
    }
    $CodexHome = [IO.Path]::GetFullPath($CodexHome,$taskOriginalDirectory)
    if (-not $Project) {
        if ($Action -eq 'Purge') { throw 'project_required' }
        $Project = $taskOriginalDirectory
    }
    $Project = (Resolve-Path -LiteralPath $Project).ProviderPath
    if (-not (Test-Path -LiteralPath $Project -PathType Container)) { throw 'project_required' }
    if (-not $DatabasePath) {
        $DatabasePath = $env:CDX_MEM_DB
        if (-not $DatabasePath) { $DatabasePath = $env:CODEX_MEMORY_DB }
        if (-not $DatabasePath) {
            $DatabasePath = Join-Path $CodexHome 'memory/cdx-mem/memory.sqlite3'
            $taskLegacyDb = Join-Path $CodexHome 'memory/codex-memory/memory.sqlite3'
            if (-not (Test-Path -LiteralPath $DatabasePath) -and (Test-Path -LiteralPath $taskLegacyDb -PathType Leaf)) { $DatabasePath = $taskLegacyDb }
        }
    }
    $DatabasePath = [IO.Path]::GetFullPath($DatabasePath,$taskOriginalDirectory)
    if (-not $CodexExe) { $CodexExe = (Get-Command codex.exe -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source }
    $CodexExe = (Resolve-Path -LiteralPath $CodexExe).ProviderPath
    if ([IO.Path]::GetExtension($CodexExe) -ne '.exe') { throw 'native_codex_exe_required' }
    $taskRecordPath = Join-Path $CodexHome 'memory/cdx-mem/management/install.json'
    $taskPriorRecord = $null
    if (Test-Path -LiteralPath $taskRecordPath -PathType Leaf) {
        $taskPriorRecord = Get-Content -LiteralPath $taskRecordPath -Raw -Encoding UTF8 | ConvertFrom-Json
    }
    if (-not $PSBoundParameters.ContainsKey('DatabasePath') -and -not $env:CDX_MEM_DB -and -not $env:CODEX_MEMORY_DB -and $taskPriorRecord.dbPath) {
        $DatabasePath = [IO.Path]::GetFullPath([string]$taskPriorRecord.dbPath)
    }
    if (-not $MarketplaceRoot) {
        if (Test-Path -LiteralPath (Join-Path $PSScriptRoot '.agents/plugins/marketplace.json')) { $MarketplaceRoot = $PSScriptRoot }
        elseif ($taskPriorRecord -and $taskPriorRecord.marketplaceRoot) { $MarketplaceRoot = $taskPriorRecord.marketplaceRoot }
    }
    $taskMarketplaceName = 'alias-local'
    $taskSourcePackage = $null
    if ($MarketplaceRoot -and -not (Test-Path -LiteralPath (Join-Path $MarketplaceRoot '.agents/plugins/marketplace.json') -PathType Leaf)) {
        if ($Action -in @('Install','Update')) { throw 'marketplace_root_required' }
        $MarketplaceRoot = $null
    }
    if ($MarketplaceRoot) {
        $MarketplaceRoot = (Resolve-Path -LiteralPath $MarketplaceRoot).ProviderPath
        $taskCatalog = Get-Content -LiteralPath (Join-Path $MarketplaceRoot '.agents/plugins/marketplace.json') -Raw -Encoding UTF8 | ConvertFrom-Json
        $taskMarketplaceName = [string]$taskCatalog.name
        if ($taskMarketplaceName -notmatch '^[A-Za-z0-9][A-Za-z0-9._-]*$') { throw 'invalid_marketplace_name' }
        $taskEntries = @($taskCatalog.plugins | Where-Object { $_.name -eq 'cdx-mem' })
        if ($taskEntries.Count -ne 1 -or $taskEntries[0].source.source -ne 'local') { throw 'local_memory_package_required' }
        $taskSourcePackage = [IO.Path]::GetFullPath((Join-Path $MarketplaceRoot $taskEntries[0].source.path))
        $taskAllowedSource = $MarketplaceRoot.TrimEnd('\','/') + [IO.Path]::DirectorySeparatorChar
        if (-not $taskSourcePackage.StartsWith($taskAllowedSource,[StringComparison]::OrdinalIgnoreCase)) { throw 'invalid_source_path' }
    } elseif ($taskPriorRecord) { $taskMarketplaceName = $taskPriorRecord.marketplaceName }
    $taskPluginId = 'cdx-mem@' + $taskMarketplaceName
    $taskBefore = @(Get-CachePackages)
    $taskRuntime = $null
    $taskNativeStatus = $Action -eq 'Status' -and $taskBefore.Count -eq 1 -and -not $taskPriorRecord
    if ($taskSourcePackage -and ($Action -in @('Install','Update') -or (-not $taskPriorRecord -and -not $taskNativeStatus))) { $taskCandidate = Get-PackageRuntime $taskSourcePackage }
    if ($Action -notin @('Install','Update') -and $taskPriorRecord -and ($taskPriorRecord.installed -or (Test-Path -LiteralPath $taskPriorRecord.runtimePath -PathType Leaf))) {
        Assert-RuntimeBinary $taskPriorRecord.runtimePath $taskPriorRecord.sha256 'external'
        if ($Action -eq 'Status' -and $taskPriorRecord.installed -and $taskBefore.Count -gt 0) {
            Assert-CachePath $taskPriorRecord.installedPath
            $taskCached = Get-PackageRuntime $taskPriorRecord.installedPath 'cached'
            if ($taskCached.sha256 -ne $taskPriorRecord.sha256) { throw 'cached_runtime_hash_mismatch' }
        }
        $taskRuntime = $taskPriorRecord.runtimePath
    } elseif ($taskNativeStatus) {
        $taskCached = Get-PackageRuntime $taskBefore[0].path 'cached'
        Assert-PublishedRuntime $taskCached
        $taskRuntime = $taskCached.runtime
    } elseif ($taskCandidate) { $taskRuntime = $taskCandidate.binary
    } elseif ($taskBefore.Count -eq 1) {
        $taskCandidate = Get-PackageRuntime $taskBefore[0].path 'cached'; $taskRuntime = $taskCandidate.binary
    }
    if (-not $taskRuntime) { throw 'reviewed_runtime_required' }
    $taskNativeBefore = $null
    if ($taskBefore.Count -gt 0) {
        $taskListing = Invoke-Codex @('plugin','list','--marketplace',$taskMarketplaceName,'--json') | ConvertFrom-Json
        $taskNativeMatches = @($taskListing.installed | Where-Object { $_.pluginId -eq $taskPluginId })
        if ($taskNativeMatches.Count -gt 1) { throw 'ambiguous_native_installation' }
        if ($taskNativeMatches.Count -eq 1) { $taskNativeBefore = $taskNativeMatches[0] }
    }
    if ($Action -eq 'Update' -and $taskNativeBefore -and -not $taskNativeBefore.enabled) {
        $taskPhase = 'disabled_plugin_requires_explicit_install'
        throw 'disabled_plugin_requires_explicit_install'
    }
    if ($Action -in @('Uninstall','Purge')) {
        $taskManagementDirectory = Join-Path $CodexHome 'memory/cdx-mem/management'
        [IO.Directory]::CreateDirectory($taskManagementDirectory) | Out-Null
        $taskManagementLock = [IO.File]::Open((Join-Path $taskManagementDirectory 'management.lock'),[IO.FileMode]::OpenOrCreate,[IO.FileAccess]::ReadWrite,[IO.FileShare]::None)
    }
    if ($Action -eq 'Status') {
        $taskPhase = 'lifecycle_status'
        $taskStatus = Invoke-Lifecycle $taskRuntime @('status')
        $taskSelected = @($taskBefore | Where-Object { $taskNativeBefore -and $_.version -eq $taskNativeBefore.version })
        $taskOutcome = @{ok=$true;action=$Action;pluginId=$taskPluginId;installed=($null -ne $taskNativeBefore);
            enabled=($taskNativeBefore -and $taskNativeBefore.enabled);installedPath=($taskSelected | Select-Object -First 1).path;
            runtimePath=$taskRuntime;dbPath=$DatabasePath;lifecycle=$taskStatus;dataPreserved=$true}
    }
    elseif ($Action -eq 'Purge') {
        if ([string]::IsNullOrWhiteSpace($ConfirmProjectId)) { throw 'project_confirmation_required' }
        $taskPhase = 'lifecycle_purge'
        $taskPurged = Invoke-Lifecycle $taskRuntime @('purge','--confirm-project-id',$ConfirmProjectId)
        $taskOutcome = @{ok=$true;action=$Action;pluginId=$taskPluginId;dbPath=$DatabasePath;lifecycle=$taskPurged;
            dataPreserved=$false;scopeOnly=$true;automaticBlocked=$true}
    }
    elseif ($Action -eq 'Uninstall') {
        $taskPhase = 'lifecycle_uninstall'
        $taskStopped = Invoke-Lifecycle $taskRuntime @('uninstall')
        if (-not $taskStopped.worker_stopped -or -not $taskStopped.data_preserved) { throw 'unverified_worker_stop' }
        if ($taskNativeBefore) {
            $taskPhase = 'native_remove'
            $null = Invoke-Codex @('plugin','remove',$taskPluginId,'--json')
        }
        if ($taskPriorRecord) {
            $taskPriorRecord | Add-Member -NotePropertyName installed -NotePropertyValue $false -Force
            Write-InstallRecord $taskPriorRecord
        }
        $taskOutcome = @{ok=$true;action=$Action;pluginId=$taskPluginId;dbPath=$DatabasePath;lifecycle=$taskStopped;
            dataPreserved=$true;runtimesPreserved=$true;newSessionRequired=$true}
    }
    else {
        if (-not $taskCandidate -or -not $MarketplaceRoot) { throw 'marketplace_root_required' }
        if ($Action -eq 'Update' -and -not $taskNativeBefore) { throw 'installed_plugin_required' }
        $taskPhase = 'marketplace_preflight'
        $taskMarkets = Invoke-Codex @('plugin','marketplace','list','--json') | ConvertFrom-Json
        $taskPriorMarkets = @($taskMarkets.marketplaces | Where-Object { $_.name -eq $taskMarketplaceName })
        if ($taskPriorMarkets.Count -gt 1) { throw 'ambiguous_marketplace' }
        if ($taskPriorMarkets.Count -eq 1) { $taskPriorMarketplace = $taskPriorMarkets[0] }
        if ($taskPriorMarketplace -and
            (Get-MarketplacePathKey $taskPriorMarketplace.root) -cne (Get-MarketplacePathKey $MarketplaceRoot)) {
            Assert-ExclusiveMarketplaceSourceChange
        }
        $taskManagementDirectory = Join-Path $CodexHome 'memory/cdx-mem/management'
        [IO.Directory]::CreateDirectory($taskManagementDirectory) | Out-Null
        $taskManagementLock = [IO.File]::Open((Join-Path $taskManagementDirectory 'management.lock'),[IO.FileMode]::OpenOrCreate,[IO.FileAccess]::ReadWrite,[IO.FileShare]::None)
        $taskPhase = 'stage_runtime'
        Publish-Runtime $taskCandidate
        $taskRuntime = $taskCandidate.runtime
        $taskBackup = Backup-CachePackages $taskBefore
        if ($taskPriorMarketplace -and $taskNativeBefore) {
            $taskOldCatalog = Get-Content -LiteralPath (Join-Path $taskPriorMarketplace.root '.agents/plugins/marketplace.json') -Raw -Encoding UTF8 | ConvertFrom-Json
            $taskOldEntry = @($taskOldCatalog.plugins | Where-Object { $_.name -eq 'cdx-mem' })
            $taskOldCache = @($taskBefore | Where-Object { $_.version -eq $taskNativeBefore.version })
            if ($taskOldEntry.Count -eq 1 -and $taskOldEntry[0].source.source -eq 'local' -and $taskOldCache.Count -eq 1) {
                $taskPriorSourcePackage = [IO.Path]::GetFullPath((Join-Path $taskPriorMarketplace.root $taskOldEntry[0].source.path))
                $taskPriorSourceStable = Test-PackageCopy $taskPriorSourcePackage $taskOldCache[0].path
            }
        }
        $taskPhase = 'lifecycle_prepare'
        $taskPrepared = Invoke-Lifecycle $taskRuntime @('prepare-update')
        if (-not $taskPrepared.worker_stopped -or [string]::IsNullOrWhiteSpace($taskPrepared.token)) { throw 'unverified_worker_stop' }
        $taskPrepared | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath (Join-Path $taskBackup.path 'maintenance.json') -Encoding utf8NoBOM
        $taskPhase = 'native_marketplace'
        $taskMarketplaceChanged = $true
        Set-ManagedMarketplaceSource $MarketplaceRoot
        $taskPhase = 'native_install'
        $taskNativeChanged = $true
        $taskInstalled = Invoke-Codex @('plugin','add',$taskPluginId,'--json') | ConvertFrom-Json
        if ($taskInstalled.pluginId -ne $taskPluginId -or -not $taskInstalled.installedPath -or $taskInstalled.version -ne $taskCandidate.version) { throw 'native_install_identity_mismatch' }
        Assert-CachePath $taskInstalled.installedPath
        $taskPhase = 'verify_installed'
        $taskVerified = Get-PackageRuntime $taskInstalled.installedPath 'cached'
        if ($taskVerified.sha256 -ne $taskCandidate.sha256 -or -not (Test-PackageCopy $taskSourcePackage $taskInstalled.installedPath)) { throw 'installed_package_mismatch' }
        Assert-PublishedRuntime $taskVerified
        $taskRecord = @{version=1;installed=$true;pluginId=$taskPluginId;marketplaceName=$taskMarketplaceName;
            marketplaceRoot=$MarketplaceRoot;installedPath=$taskInstalled.installedPath;runtimePath=$taskVerified.runtime;
            runtimeId=$taskVerified.id;packageVersion=$taskVerified.version;sha256=$taskVerified.sha256;dbPath=$DatabasePath}
        $taskRecord.runtimeMetadataVersion=$taskVerified.schemaVersion
        $taskRecord.relaySha256=$taskVerified.relayHash
        $taskRecord.relayFile=$taskVerified.relayFile
        Write-InstallRecord $taskRecord
        $taskPhase = 'lifecycle_activate'
        $taskActivationAttempted = $true
        $taskActivatedResult = Invoke-Lifecycle $taskRuntime @('activate','--token',[string]$taskPrepared.token)
        $taskActivated = $true
        $taskOutcome = @{ok=$true;action=$Action;pluginId=$taskPluginId;packageVersion=$taskVerified.version;
            installedPath=$taskInstalled.installedPath;runtimePath=$taskVerified.runtime;runtimeId=$taskVerified.id;
            dbPath=$DatabasePath;lifecycle=$taskActivatedResult;dataPreserved=$true;backupPath=$taskBackup.path;
            hookReviewRequired=$true;newSessionRequired=$true;rolledBack=$false}
    }
}
catch {
    $taskReason = $_.Exception.Message
    $taskCause = $_.Exception.GetBaseException()
    if ($taskPrepared -and -not $taskActivated -and -not $taskActivationAttempted) {
        try {
            if ($taskNativeChanged) {
                if (-not $taskNativeBefore) {
                    # This native call removes only this plugin's configuration.
                    if (@(Get-CachePackages).Count -gt 0) {
                        $null = Invoke-Codex @('plugin','remove',$taskPluginId,'--json')
                    }
                }
                Restore-CachePackages $taskBackup
            }
            if ($taskMarketplaceChanged) {
                if ($taskPriorMarketplace) {
                    Set-ManagedMarketplaceSource ([string]$taskPriorMarketplace.root)
                } else {
                    $taskRollbackMarkets = Invoke-Codex @('plugin','marketplace','list','--json') | ConvertFrom-Json
                    if (@($taskRollbackMarkets.marketplaces | Where-Object { $_.name -eq $taskMarketplaceName }).Count -gt 0) {
                        $null = Invoke-Codex @('plugin','marketplace','remove',$taskMarketplaceName,'--json')
                    }
                }
            }
            if ($taskPriorRecord) { Write-InstallRecord $taskPriorRecord }
            elseif (Test-Path -LiteralPath $taskRecordPath -PathType Leaf) { Remove-Item -LiteralPath $taskRecordPath }
            $taskCanResume = -not $taskNativeChanged -or -not $taskNativeBefore
            if ($taskNativeBefore -and $taskPriorSourceStable -and $taskNativeBefore.enabled) {
                $taskBackupCurrent = @($taskBackup.packages | Where-Object { $_.originalPath -eq $taskOldCache[0].path })
                $taskCanResume = $taskBackupCurrent.Count -eq 1 -and (Test-PackageCopy $taskPriorSourcePackage $taskBackupCurrent[0].backupPath)
            }
            if (-not $taskCanResume) { throw 'rollback_source_is_not_immutable' }
            $null = Invoke-Lifecycle $taskRuntime @('activate','--token',[string]$taskPrepared.token)
            $taskRolledBack = $true
        }
        catch { $taskRollbackFailed = $true }
    }
    elseif ($taskActivationAttempted -and -not $taskActivated) { $taskRollbackFailed = $true }
    $taskOutcome = @{ok=$false;action=$Action;error=$taskPhase;message='Management did not complete.';
        rolledBack=$taskRolledBack;rollbackFailed=$taskRollbackFailed;backupPath=($taskBackup.path);dataPreserved=$true;
        maintenanceToken=$(if ($taskPrepared -and -not $taskRolledBack) { $taskPrepared.token } else { $null })}
    if ($taskReason -ceq 'previous_clients_active') {
        $taskOutcome.reason = $taskReason
        $taskOutcome.message = 'Cierra los clientes anteriores de cdx-mem y consulta lifecycle.legacy_clients con Status.'
    } elseif ($taskCause -is [ComponentModel.Win32Exception] -and $taskCause.NativeErrorCode -in @(225,226)) {
        $taskOutcome.reason = 'antivirus_blocked'
        $taskOutcome.message = 'Windows bloqueó el inicio del proceso. Revisa el Historial de protección de Seguridad de Windows.'
    } elseif ($taskReason -cmatch '^(package|cached|external)_runtime_(missing|hash_mismatch)\z') {
        $taskOutcome.reason = $taskReason
        $taskOutcome.message = 'Comprueba la integridad de cdx-mem.exe y revisa el Historial de protección de Seguridad de Windows.'
    } elseif ($taskReason -cin @('installed_plugin_required','invalid_powershell_launcher_binding','invalid_node_bootstrap_binding','invalid_package_metadata',
            'invalid_relay_hash','published_relay_mismatch','installed_package_mismatch','runtime_identity_mismatch','node_22_required')) {
        $taskOutcome.reason = $taskReason
    }
}
finally { if ($taskManagementLock) { $taskManagementLock.Dispose() } }
if ($taskLastProject) { $taskOutcome.project = $taskLastProject }
if ($Json) { $taskOutcome | ConvertTo-Json -Depth 14 }
else { $taskOutcome | ConvertTo-Json -Depth 14 }
if (-not $taskOutcome.ok) { exit 1 }
