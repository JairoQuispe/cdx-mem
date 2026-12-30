#Requires -Version 5.1
$ErrorActionPreference = 'Stop'
$taskRuntimeBinding = '' # RUNTIME_BINDING
$taskArguments = [string[]]$args
$taskIsHook = $taskArguments -contains 'hook'
$taskOriginalProject = $ExecutionContext.SessionState.Path.CurrentFileSystemLocation.ProviderPath
function Get-RuntimeHash {
    param([string]$Path)
    $taskStream = [IO.File]::OpenRead($Path)
    $taskDigest = [Security.Cryptography.SHA256]::Create()
    try { return ([BitConverter]::ToString($taskDigest.ComputeHash($taskStream))).Replace('-','').ToLowerInvariant() }
    finally { $taskStream.Dispose(); $taskDigest.Dispose() }
}
try {
    $taskMetadata = [IO.File]::ReadAllText([IO.Path]::Combine($PSScriptRoot,'runtime.json')) | ConvertFrom-Json
    if ($taskMetadata.schema_version -ne 2 -or
        $taskMetadata.version -notmatch '^\d+\.\d+\.\d+(?:-[A-Za-z0-9.-]+)?$' -or
        $taskMetadata.sha256 -notmatch '^[a-fA-F0-9]{64}$' -or
        $taskMetadata.worker_protocol -ne 2 -or $taskMetadata.memory_schema -notin @(3,4,5,6) -or
        $taskMetadata.context_schema -notin @(1,2)) { throw 'Invalid runtime metadata.' }
    $taskHash = ([string]$taskMetadata.sha256).ToLowerInvariant()
    if ($taskMetadata.relay_abi -ne 1 -or $taskMetadata.relay_sha256 -notmatch '^[a-fA-F0-9]{64}$' -or
        $taskMetadata.relay_source_sha256 -notmatch '^[a-fA-F0-9]{64}$') { throw 'Invalid relay metadata.' }
    $taskRelayHash = ([string]$taskMetadata.relay_sha256).ToLowerInvariant()
    $taskRelayName = 'relay-' + $taskRelayHash.Substring(0,16) + '.dll'
    if ($taskMetadata.relay_file -cne $taskRelayName) { throw 'Invalid relay filename.' }
    if ($taskRuntimeBinding -ne ([string]$taskMetadata.version + ':' + $taskHash + ':' + $taskRelayHash)) { throw 'Runtime binding differs from reviewed script.' }
    $taskRuntimeId = [string]$taskMetadata.version + '-' + $taskHash.Substring(0, 16)
    $taskBundledDirectory = [IO.Path]::Combine($PSScriptRoot,'runtime',$taskRuntimeId)
    $taskBundledBinary = [IO.Path]::Combine($taskBundledDirectory,'cdx-mem.exe')
    $taskBundledRelay = [IO.Path]::Combine($taskBundledDirectory,$taskRelayName)
    $taskCodexHome = $env:CODEX_HOME
    if ([string]::IsNullOrWhiteSpace($taskCodexHome)) {
        if ([string]::IsNullOrWhiteSpace($env:USERPROFILE)) { throw 'Codex home unavailable.' }
        $taskCodexHome = [IO.Path]::Combine($env:USERPROFILE,'.codex')
    }
    $taskCodexHome = [IO.Path]::GetFullPath($taskCodexHome)
    $env:CODEX_HOME = $taskCodexHome
    $env:PLUGIN_DATA = [string]::Empty
    $taskRuntimeRoot = [IO.Path]::Combine($taskCodexHome,'memory','cdx-mem','runtimes')
    $taskRuntimeDirectory = [IO.Path]::Combine($taskRuntimeRoot,$taskRuntimeId)
    $taskRuntimeBinary = [IO.Path]::Combine($taskRuntimeDirectory,'cdx-mem.exe')
    $taskRuntimeRelay = [IO.Path]::Combine($taskRuntimeDirectory,$taskRelayName)
    [void][IO.Directory]::CreateDirectory($taskRuntimeRoot)
    if (-not [IO.Directory]::Exists($taskRuntimeDirectory)) {
        if (-not [IO.File]::Exists($taskBundledBinary) -or (Get-RuntimeHash $taskBundledBinary) -ne $taskHash) { throw 'Invalid bundled runtime.' }
        if (-not [IO.File]::Exists($taskBundledRelay) -or (Get-RuntimeHash $taskBundledRelay) -ne $taskRelayHash) { throw 'Invalid bundled relay.' }
        $taskStage = [IO.Path]::Combine($taskRuntimeRoot,('.stage-' + [guid]::NewGuid().ToString('N')))
        try {
            [void][IO.Directory]::CreateDirectory($taskStage)
            $taskStagedBinary = [IO.Path]::Combine($taskStage,'cdx-mem.exe')
            [IO.File]::Copy($taskBundledBinary,$taskStagedBinary,$false)
            if ((Get-RuntimeHash $taskStagedBinary) -ne $taskHash) {
                throw 'Invalid staged runtime.'
            }
            $taskStagedRelay = [IO.Path]::Combine($taskStage,$taskRelayName)
            [IO.File]::Copy($taskBundledRelay,$taskStagedRelay,$false)
            if ((Get-RuntimeHash $taskStagedRelay) -ne $taskRelayHash) { throw 'Invalid staged relay.' }
            try { [IO.Directory]::Move($taskStage, $taskRuntimeDirectory) }
            catch { if (-not [IO.Directory]::Exists($taskRuntimeDirectory)) { throw } }
        }
        finally {
            if ([IO.Directory]::Exists($taskStage)) {
                $taskStageFull = [IO.Path]::GetFullPath($taskStage)
                $taskRootFull = [IO.Path]::GetFullPath($taskRuntimeRoot).TrimEnd('\', '/') + [IO.Path]::DirectorySeparatorChar
                if (-not $taskStageFull.StartsWith($taskRootFull, [StringComparison]::OrdinalIgnoreCase)) {
                    throw 'Invalid staging path.'
                }
                [IO.Directory]::Delete($taskStageFull,$true)
            }
        }
    }
    if (-not [IO.File]::Exists($taskRuntimeBinary) -or
        (Get-RuntimeHash $taskRuntimeBinary) -ne $taskHash) {
        throw 'Existing runtime is immutable and has a different hash.'
    }
    if (-not [IO.File]::Exists($taskRuntimeRelay)) {
        if (-not [IO.File]::Exists($taskBundledRelay) -or (Get-RuntimeHash $taskBundledRelay) -ne $taskRelayHash) { throw 'Invalid bundled relay.' }
        $taskRelayStage = [IO.Path]::Combine($taskRuntimeDirectory,('.relay-' + [guid]::NewGuid().ToString('N') + '.tmp'))
        try {
            [IO.File]::Copy($taskBundledRelay,$taskRelayStage,$false)
            if ((Get-RuntimeHash $taskRelayStage) -ne $taskRelayHash) { throw 'Invalid staged relay.' }
            try { [IO.File]::Move($taskRelayStage,$taskRuntimeRelay) }
            catch { if (-not [IO.File]::Exists($taskRuntimeRelay)) { throw } }
        }
        finally { if ([IO.File]::Exists($taskRelayStage)) { [IO.File]::Delete($taskRelayStage) } }
    }
    if ((Get-RuntimeHash $taskRuntimeRelay) -ne $taskRelayHash) { throw 'Existing relay is immutable and differs.' }
    $taskHasProject = $false
    foreach ($taskArgument in $taskArguments) { if ($taskArgument -eq '--project' -or $taskArgument.StartsWith('--project=')) { $taskHasProject = $true; break } }
    if (-not $taskHasProject) {
        $taskArguments = @('--project', $taskOriginalProject) + $taskArguments
    }
    # Both values matter on Windows; leave no process cwd in the plugin cache.
    [void]$ExecutionContext.SessionState.Path.SetLocation($taskRuntimeDirectory)
    [Environment]::CurrentDirectory = $taskRuntimeDirectory
    $taskTypes = @(Add-Type -Path $taskRuntimeRelay -PassThru)
    $taskHasRelay = $false
    foreach ($taskType in $taskTypes) { if ($taskType.FullName -eq 'CdxMem.RawProcessRelay') { $taskHasRelay = $true; break } }
    if (-not $taskHasRelay) { throw 'The relay ABI is unavailable.' }
    $taskExit = [CdxMem.RawProcessRelay]::Run([string]$taskRuntimeBinary,[string[]]$taskArguments,[string]$taskRuntimeDirectory)
    exit $taskExit
}
catch {
    [Console]::Error.WriteLine('cdx-mem launcher could not verify or start its local runtime.')
    if ($taskIsHook) { [Console]::Out.WriteLine('{}'); exit 0 }
    exit 1
}
