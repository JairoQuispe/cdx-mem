#Requires -Version 7.3
# Prepare only; launch after approval of the app-closed window. Never stops processes.
# Inventory is the final phase7 path/sha256 array beside its package/ directory.
# ResumePassedCoreFrom accepts only the prior run directory, after three passed core gates and a lifecycle launcher failure before execution.
# Estimate after the app and memory clients close: 10-20 minutes.
# Outside Codex: Win+E, open target/memory-phase7/closed-app-validation/RESULTADO.txt.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidatePattern('^[a-fA-F0-9]{64}$')][string]$ExpectedBinarySha256,
    [Parameter(Mandatory)][string]$FinalInventoryPath,
    [switch]$ValidateOnly,
    [string]$ResumePassedCoreFrom
)
$ErrorActionPreference = 'Stop'
$taskWorkspace = Split-Path $PSScriptRoot -Parent
$ExpectedBinarySha256 = $ExpectedBinarySha256.ToLowerInvariant()
if (-not [IO.Path]::IsPathRooted($FinalInventoryPath)) { $FinalInventoryPath = Join-Path $taskWorkspace $FinalInventoryPath }
$taskPackage = Join-Path (Split-Path $FinalInventoryPath -Parent) 'package'
$taskSourcePackage = Join-Path $taskWorkspace 'plugins/cdx-mem'
$taskArtifacts = Join-Path $taskWorkspace 'target/memory-phase7/closed-app-validation'
[void][IO.Directory]::CreateDirectory($taskArtifacts)
$taskLock = [IO.File]::Open((Join-Path $taskArtifacts 'runner.lock'),[IO.FileMode]::OpenOrCreate,[IO.FileAccess]::ReadWrite,[IO.FileShare]::None)
$taskRunId = [DateTime]::UtcNow.ToString('yyyyMMddTHHmmssZ') + '-' + [guid]::NewGuid().ToString('N').Substring(0,8)
$taskRun = Join-Path $taskArtifacts $taskRunId
[void][IO.Directory]::CreateDirectory($taskRun)
$taskUtf8 = [Text.UTF8Encoding]::new($false)
$taskInventorySha = $null
$taskSteps = @()
$taskSelf = Get-Process -Id $PID
$taskReport = [ordered]@{status='waiting';step='initialization';run_id=$taskRunId;started_utc=[DateTime]::UtcNow.ToString('o');updated_utc=$null;expected_binary_sha256=$ExpectedBinarySha256;inventory_path=$FinalInventoryPath;inventory_sha256=$taskInventorySha;package=$taskPackage;run_directory=$taskRun;estimated_minutes_after_idle='10-20';validate_only=$ValidateOnly.IsPresent;runner=@{pid=$PID;birth_utc=$taskSelf.StartTime.ToUniversalTime().ToString('o');birth_filetime_utc=$taskSelf.StartTime.ToFileTimeUtc().ToString();image=$taskSelf.Path};memory_process_ids=@();codex_app_processes=@();process_check_performed=$false;validation_window_started=$false;environment_interrupted=$false;app_monitor_interval_ms=1000;steps=@();message='Preparado; espera cero procesos de la app Codex y cdx-mem. No cierra ni mata procesos.'}
$taskReport.app_monitor_limit = 'Sondeo cada 1000 ms; no es un historial exhaustivo de procesos que nazcan y terminen entre observaciones.'
$taskReport.inherited_core = $null

function Save-ValidationStatus([string]$State,[string]$Step,[string]$Message) {
    $taskReport.status = $State
    $taskReport.step = $Step
    $taskReport.message = $Message
    $taskReport.updated_utc = [DateTime]::UtcNow.ToString('o')
    $taskReport.steps = @($script:taskSteps)
    $taskJson = $taskReport | ConvertTo-Json -Depth 12
    foreach ($taskDirectory in @($taskArtifacts,$taskRun)) {
        $taskDestination = Join-Path $taskDirectory 'status.json'
        $taskTemporary = $taskDestination + '.' + $taskRunId + '.tmp'
        [IO.File]::WriteAllText($taskTemporary,$taskJson,$taskUtf8)
        [IO.File]::Move($taskTemporary,$taskDestination,$true)
        $taskMarker = switch ($State) {
            'ready' { 'PRECHECK: READY. Cero pasos ejecutados; no se ha iniciado la validacion.' }
            'passed' { 'FINALIZADO: PASSED. Puedes volver a abrir la app.' }
            'failed' { 'FINALIZADO: FAILED. No se ejecutaran mas pasos; puedes volver a abrir la app.' }
            'running' { if ($taskReport.environment_interrupted) { 'ENTORNO INTERRUMPIDO. Esperando fin del paso actual sin detener procesos; no se iniciara el siguiente.' } else { 'EN EJECUCION. Manten la app cerrada hasta el resultado final.' } }
            default { 'ESPERANDO CERO PROCESOS DE APP CODEX Y CDX-MEM. Mantener cerrada la app durante toda la validacion.' }
        }
        [IO.File]::WriteAllText((Join-Path $taskDirectory 'RESULTADO.txt'),("$taskMarker`n$Message`nRun: $taskRunId`nSHA256: $ExpectedBinarySha256`nLogs: $taskRun`n"),$taskUtf8)
    }
}

function Test-CodexAppImage([string]$Image) {
    return $Image -match '(?i)[\\/]WindowsApps[\\/]OpenAI\.Codex_[^\\/]+[\\/]app[\\/]ChatGPT\.exe$'
}

function Test-ValidationWindowClear([int]$AppCount,[int]$MemoryCount) {
    return $AppCount -eq 0 -and $MemoryCount -eq 0
}

function Get-ValidationWaitMinutes([bool]$WindowStarted) {
    if ($WindowStarted) { return 30 }
    return 120
}

function Test-WindowFilter {
    $taskChecks = [ordered]@{
        codex_package = Test-CodexAppImage 'C:\Program Files\WindowsApps\OpenAI.Codex_26.1_x64__publisher\app\ChatGPT.exe'
        foreign_chatgpt = -not (Test-CodexAppImage 'C:\Program Files\WindowsApps\OpenAI.ChatGPT_26.1_x64__publisher\app\ChatGPT.exe')
        other_chatgpt = -not (Test-CodexAppImage 'C:\Other\ChatGPT.exe')
        empty_window = Test-ValidationWindowClear 0 0
        app_without_mcp_blocks = -not (Test-ValidationWindowClear 1 0)
        mcp_without_app_blocks = -not (Test-ValidationWindowClear 0 1)
        initial_close_wait = (Get-ValidationWaitMinutes $false) -eq 120
        active_window_wait_unchanged = (Get-ValidationWaitMinutes $true) -eq 30
    }
    if (@($taskChecks.Values | Where-Object { -not $_ }).Count -gt 0) { throw 'Fallo del self-check del filtro de ventana.' }
    return $taskChecks
}

function Get-CodexAppProcesses {
    foreach ($taskApp in @(Get-Process -Name 'ChatGPT' -ErrorAction SilentlyContinue)) {
        try {
            $taskImage = $taskApp.Path
            if (-not $taskImage) {
                if ($taskApp.HasExited) { continue }
                throw ('Imagen de ChatGPT no verificable, PID ' + $taskApp.Id)
            }
            if (Test-CodexAppImage $taskImage) {
                [ordered]@{pid=$taskApp.Id;birth_utc=$taskApp.StartTime.ToUniversalTime().ToString('o');birth_filetime_utc=$taskApp.StartTime.ToFileTimeUtc().ToString();image=$taskImage}
            }
        }
        catch {
            if ($taskApp.HasExited) { continue }
            throw
        }
    }
}

function Wait-ValidationWindow([string]$Step) {
    $taskWaitTimer = [Diagnostics.Stopwatch]::StartNew()
    $taskWaitMinutes = Get-ValidationWaitMinutes $taskReport.validation_window_started
    do {
        $taskProcesses = @(Get-Process -Name 'cdx-mem','codex-memory' -ErrorAction SilentlyContinue)
        $taskApps = @(Get-CodexAppProcesses)
        $taskReport.process_check_performed = $true
        $taskReport.memory_process_ids = @($taskProcesses | ForEach-Object Id)
        $taskReport.codex_app_processes = $taskApps
        if ($taskApps.Count -gt 0 -and $taskReport.validation_window_started) {
            $taskReport.environment_interrupted = $true
            $taskReport.window_interruption = @{phase='between_steps';step=$Step;observed_utc=[DateTime]::UtcNow.ToString('o');processes=$taskApps}
            throw 'La app Codex aparecio despues de iniciar la ventana; no se ejecutara otro paso.'
        }
        $taskClear = Test-ValidationWindowClear $taskApps.Count $taskProcesses.Count
        if (-not $taskClear) {
            if ($taskWaitTimer.Elapsed.TotalMinutes -ge $taskWaitMinutes) { throw ('Espera de ' + $taskWaitMinutes + ' minutos agotada en ' + $Step + '; no se ha cerrado ningun proceso.') }
            Save-ValidationStatus 'waiting' $Step ('Esperando sin intervenir: app Codex=' + $taskApps.Count + ', cdx-mem=' + $taskProcesses.Count + '.')
            Start-Sleep -Seconds 3
        }
    } while (-not $taskClear)
}

function Assert-FinalPackage {
    if ((Get-FileHash -LiteralPath $FinalInventoryPath -Algorithm SHA256).Hash.ToLowerInvariant() -ne $taskInventorySha) { throw 'El inventario cambio durante la ventana.' }
    $taskEntries = @(Get-Content -LiteralPath $FinalInventoryPath -Raw -Encoding UTF8 | ConvertFrom-Json)
    if ($taskEntries.Count -ne 11) { throw 'Se requiere el inventario final de 11 entradas path/sha256.' }
    $taskSeen = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($taskEntry in $taskEntries) {
        if (-not $taskEntry.path -or $taskEntry.sha256 -notmatch '^[a-fA-F0-9]{64}$' -or [IO.Path]::IsPathRooted($taskEntry.path) -or -not $taskSeen.Add($taskEntry.path.Replace('\','/'))) { throw 'Entrada de inventario invalida o duplicada.' }
        # The lifecycle fixture reads the workspace package directly.
        foreach ($taskRoot in @($taskPackage,$taskSourcePackage)) {
            $taskFull = [IO.Path]::GetFullPath((Join-Path $taskRoot $taskEntry.path))
            $taskBoundary = [IO.Path]::GetFullPath($taskRoot).TrimEnd('\','/') + [IO.Path]::DirectorySeparatorChar
            if (-not $taskFull.StartsWith($taskBoundary,[StringComparison]::OrdinalIgnoreCase)) { throw 'El inventario sale del paquete.' }
            if ((Get-FileHash -LiteralPath $taskFull -Algorithm SHA256).Hash.ToLowerInvariant() -ne $taskEntry.sha256.ToLowerInvariant()) { throw ('Hash diferente: ' + $taskFull) }
        }
    }
    foreach ($taskRoot in @($taskPackage,$taskSourcePackage)) {
        $taskActualFiles = @(Get-ChildItem -LiteralPath $taskRoot -File -Recurse -Force)
        if ($taskActualFiles.Count -ne 11) { throw ('El paquete no contiene exactamente 11 archivos: ' + $taskRoot) }
        foreach ($taskFile in $taskActualFiles) {
            $taskRelative = [IO.Path]::GetRelativePath($taskRoot,$taskFile.FullName).Replace('\','/')
            if (-not $taskSeen.Contains($taskRelative)) { throw ('Archivo fuera del inventario: ' + $taskFile.FullName) }
        }
    }
    $taskMeta = Get-Content -LiteralPath (Join-Path $taskPackage 'bin/runtime.json') -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($taskMeta.sha256 -ne $ExpectedBinarySha256 -or $taskMeta.schema_version -ne 2 -or $taskMeta.worker_protocol -ne 2 -or $taskMeta.memory_schema -ne 3 -or $taskMeta.context_schema -ne 1) { throw 'Contrato o SHA final diferente.' }
    $taskRelativeBinary = 'bin/runtime/' + $taskMeta.version + '-' + $ExpectedBinarySha256.Substring(0,16) + '/cdx-mem.exe'
    $script:taskBinary = Join-Path $taskPackage $taskRelativeBinary
    foreach ($taskImage in @($taskBinary,(Join-Path $taskWorkspace 'target/release/cdx-mem.exe'))) {
        if ((Get-FileHash -LiteralPath $taskImage -Algorithm SHA256).Hash.ToLowerInvariant() -ne $ExpectedBinarySha256) { throw ('Ejecutable final diferente: ' + $taskImage) }
    }
    if ((Get-FileHash -LiteralPath (Join-Path $taskWorkspace 'manage-memory.ps1') -Algorithm SHA256).Hash.ToLowerInvariant() -ne ($taskEntries | Where-Object path -EQ 'scripts/manage-memory.ps1').sha256) { throw 'El gestor raiz difiere del paquete congelado.' }
    if ($null -ne $taskReport.inherited_core) { [void](Get-ValidatedCoreResume) }
}

function Assert-CliPins {
    foreach ($taskPin in @($script:taskCli,$script:taskBackend)) {
        if ((Get-FileHash -LiteralPath $taskPin.native_cli_path -Algorithm SHA256).Hash.ToLowerInvariant() -ne $taskPin.native_cli_sha256) { throw 'El CLI/backend difiere de la identidad fijada.' }
    }
}

function Test-PythonLauncher([string]$Executable) {
    if (-not [IO.File]::Exists($Executable)) { throw 'La ruta unica de Python no existe.' }
    $taskInfo = [Diagnostics.ProcessStartInfo]::new()
    $taskInfo.FileName = $Executable
    $taskInfo.UseShellExecute = $false
    $taskInfo.CreateNoWindow = $true
    $taskInfo.RedirectStandardOutput = $true
    $taskInfo.RedirectStandardError = $true
    $taskInfo.StandardOutputEncoding = $taskUtf8
    $taskInfo.StandardErrorEncoding = $taskUtf8
    foreach ($taskArg in @('-3','-B','-I','-c','import sys; print(sys.version.split()[0]); print(sys.executable)')) { $taskInfo.ArgumentList.Add($taskArg) }
    $taskProbe = [Diagnostics.Process]::Start($taskInfo)
    try {
        $taskProbeOut = $taskProbe.StandardOutput.ReadToEndAsync()
        $taskProbeErr = $taskProbe.StandardError.ReadToEndAsync()
        $taskProbe.WaitForExit()
        $taskOutput = $taskProbeOut.GetAwaiter().GetResult()
        $taskError = $taskProbeErr.GetAwaiter().GetResult()
        if ($taskProbe.ExitCode -ne 0 -or $taskError.Trim() -or $taskOutput -notmatch '^3\.') { throw ('El launcher Python no supero el probe aislado: ' + $taskError) }
        return @{executable=$Executable;exit_code=$taskProbe.ExitCode;isolated=$true;output=$taskOutput.Trim();codex_started=$false}
    }
    finally { $taskProbe.Dispose() }
}

function Get-ValidatedCoreResume {
    $taskPriorPath = $ResumePassedCoreFrom
    if (-not [IO.Path]::IsPathRooted($taskPriorPath)) { $taskPriorPath = Join-Path $taskWorkspace $taskPriorPath }
    $taskPriorPath = (Resolve-Path -LiteralPath $taskPriorPath).Path.TrimEnd('\','/')
    if ([IO.Path]::GetDirectoryName($taskPriorPath) -ne [IO.Path]::GetFullPath($taskArtifacts).TrimEnd('\','/') -or [IO.Path]::GetFileName($taskPriorPath) -notmatch '^\d{8}T\d{6}Z-[a-f0-9]{8}$') { throw 'Resume solo admite una ejecucion previa dentro de closed-app-validation.' }
    if ($null -ne $taskReport.inherited_core) {
        foreach ($taskEvidence in $taskReport.inherited_core.evidence_files) {
            if ((Get-FileHash -LiteralPath $taskEvidence.path -Algorithm SHA256).Hash.ToLowerInvariant() -ne $taskEvidence.sha256) { throw 'La evidencia heredada cambio durante la reanudacion.' }
        }
    }
    $taskPriorStatusPath = Join-Path $taskPriorPath 'status.json'
    $taskPrior = Get-Content -LiteralPath $taskPriorStatusPath -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($taskPrior.status -ne 'failed' -or $taskPrior.step -ne 'lifecycle-cli-0174' -or $taskPrior.validate_only -or $taskPrior.environment_interrupted -ne $false -or $taskPrior.expected_binary_sha256 -ne $ExpectedBinarySha256 -or $taskPrior.inventory_sha256 -ne $taskInventorySha -or $taskPrior.run_id -ne [IO.Path]::GetFileName($taskPriorPath)) { throw 'La ejecucion previa no acredita core completo con la misma identidad y entorno valido.' }
    if ([IO.Path]::GetFullPath($taskPrior.run_directory).TrimEnd('\','/') -ne $taskPriorPath -or @($taskPrior.steps).Count -ne 4) { throw 'La ejecucion previa no tiene el alcance acotado de tres core y un launcher no iniciado.' }
    $taskFailedLaunch = $taskPrior.steps[3]
    if ($taskFailedLaunch.name -ne 'lifecycle-cli-0174' -or $taskFailedLaunch.status -ne 'failed' -or $null -ne $taskFailedLaunch.exit_code -or $taskFailedLaunch.error -notmatch 'Exception calling "Start"' -or (Test-Path -LiteralPath (Join-Path $taskPriorPath 'lifecycle-cli-0174'))) { throw 'No se puede acreditar que lifecycle no llego a arrancar.' }
    if ((Test-Path -LiteralPath (Join-Path $taskPriorPath 'lifecycle-cli-0174.stdout.log')) -or (Test-Path -LiteralPath (Join-Path $taskPriorPath 'lifecycle-cli-0174.stderr.log'))) { throw 'Existen logs de lifecycle; esta reanudacion no admite ejecucion parcial.' }
    $taskSourcePath = Join-Path $taskWorkspace 'target/memory-phase7/thin-lto-build/source-before.json'
    $taskSource = Get-Content -LiteralPath $taskSourcePath -Raw -Encoding UTF8 | ConvertFrom-Json -AsHashtable
    $taskActualSources = @((Join-Path $taskWorkspace 'Cargo.toml'),(Join-Path $taskWorkspace 'Cargo.lock')) + @(Get-ChildItem -LiteralPath (Join-Path $taskWorkspace 'src') -Filter '*.rs' -File -Recurse | ForEach-Object FullName)
    if ($taskSource.count -ne 36 -or $taskSource.files.Count -ne 36 -or $taskActualSources.Count -ne 36) { throw 'El inventario Rust/Cargo no contiene los mismos 36 archivos.' }
    foreach ($taskSourceFile in $taskActualSources) {
        $taskRelative = [IO.Path]::GetRelativePath($taskWorkspace,$taskSourceFile).Replace('\','/')
        if (-not $taskSource.files.ContainsKey($taskRelative) -or (Get-FileHash -LiteralPath $taskSourceFile -Algorithm SHA256).Hash.ToLowerInvariant() -ne $taskSource.files[$taskRelative]) { throw ('Fuente diferente al build congelado: ' + $taskRelative) }
    }
    $taskEvidencePaths = @($taskPriorStatusPath,$taskSourcePath)
    $taskInheritedSteps = @()
    $taskCoreArguments = @(@('fmt','--check'),@('clippy','--locked','--release','--all-targets','--','-D','warnings'),@('test','--release','--locked'))
    $taskCoreNames = @('fmt','clippy','cargo-test')
    for ($taskIndex=0; $taskIndex -lt 3; $taskIndex++) {
        $taskCore = $taskPrior.steps[$taskIndex]
        if ($taskCore.name -ne $taskCoreNames[$taskIndex] -or $taskCore.status -ne 'passed' -or $taskCore.exit_code -ne 0 -or $taskCore.environment_interrupted -ne $false -or $null -ne $taskCore.monitor_error -or @($taskCore.app_observations).Count -ne 0 -or @($taskCore.app_postchecks).Count -lt 2 -or @($taskCore.app_postchecks | Where-Object { @($_.processes).Count -gt 0 }).Count -gt 0 -or ($taskCore.arguments | ConvertTo-Json -Compress) -ne ($taskCoreArguments[$taskIndex] | ConvertTo-Json -Compress)) { throw ('Core previo incompleto o interrumpido: ' + $taskCoreNames[$taskIndex]) }
        foreach ($taskStream in @('stdout','stderr')) {
            $taskLog = Join-Path $taskPriorPath ($taskCore.name + '.' + $taskStream + '.log')
            if ([IO.Path]::GetFullPath($taskCore.$taskStream) -ne $taskLog -or -not (Test-Path -LiteralPath $taskLog -PathType Leaf)) { throw 'Falta el log real del core previo.' }
            $taskEvidencePaths += $taskLog
        }
        $taskInheritedSteps += @{name=$taskCore.name;status='passed_in_previous_run';started_utc=$taskCore.started_utc;finished_utc=$taskCore.finished_utc;exit_code=0;stdout=$taskCore.stdout;stderr=$taskCore.stderr}
    }
    $taskCargoLog = Get-Content -LiteralPath (Join-Path $taskPriorPath 'cargo-test.stdout.log') -Raw -Encoding UTF8
    $taskSummaries = [regex]::Matches($taskCargoLog,'(?m)^test result: ok\. (\d+) passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;')
    if ($taskSummaries.Count -ne 3 -or (($taskSummaries | ForEach-Object { $_.Groups[1].Value }) -join ',') -ne '28,160,6' -or $taskCargoLog -match '(?m)^test result: FAILED|^failures:|\.\.\. FAILED$') { throw 'El log no acredita los 194 tests completos (28+160+6).' }
    $taskEvidenceFiles = @($taskEvidencePaths | ForEach-Object { @{path=$_;sha256=(Get-FileHash -LiteralPath $_ -Algorithm SHA256).Hash.ToLowerInvariant()} })
    return @{source_run=$taskPriorPath;source_status='failed';expected_binary_sha256=$ExpectedBinarySha256;inventory_sha256=$taskInventorySha;source_snapshot=$taskSourcePath;source_count=36;cargo_tests_passed=194;steps=$taskInheritedSteps;evidence_files=$taskEvidenceFiles;scope='Solo tres core heredados; se ejecutaran nuevamente los dos lifecycle.'}
}

function Observe-StepApp($StepRecord,[string]$Phase) {
    # Lifecycle intentionally creates its own MCP clients; only the packaged app invalidates a running step.
    $taskNewObservation = -not $StepRecord.environment_interrupted
    try { $taskApps = @(Get-CodexAppProcesses) }
    catch {
        if ($null -eq $StepRecord.monitor_error) { $StepRecord.monitor_error = @{phase=$Phase;observed_utc=[DateTime]::UtcNow.ToString('o');error=$_.Exception.Message} }
        $StepRecord.environment_interrupted = $true
        $taskReport.environment_interrupted = $true
        if ($taskNewObservation) { Save-ValidationStatus 'running' $StepRecord.name 'No se pudo verificar la ventana; se conserva el paso actual hasta que termine.' }
        return
    }
    $taskReport.codex_app_processes = $taskApps
    if ($Phase -in @('post_exit','postcheck')) {
        $StepRecord.app_postchecks += @{phase=$Phase;observed_utc=[DateTime]::UtcNow.ToString('o');processes=$taskApps}
    }
    if ($taskApps.Count -eq 0) { return }
    $StepRecord.environment_interrupted = $true
    $taskReport.environment_interrupted = $true
    $taskObservedAt = [DateTime]::UtcNow.ToString('o')
    foreach ($taskApp in $taskApps) {
        $taskPrevious = @($StepRecord.app_observations | Where-Object { $_.pid -eq $taskApp.pid -and $_.birth_filetime_utc -eq $taskApp.birth_filetime_utc })
        if ($taskPrevious.Count -eq 0) {
            $StepRecord.app_observations += [ordered]@{pid=$taskApp.pid;birth_utc=$taskApp.birth_utc;birth_filetime_utc=$taskApp.birth_filetime_utc;image=$taskApp.image;first_observed_utc=$taskObservedAt;last_observed_utc=$taskObservedAt;first_phase=$Phase;last_phase=$Phase}
            $taskNewObservation = $true
        }
        else { $taskPrevious[0].last_observed_utc = $taskObservedAt; $taskPrevious[0].last_phase = $Phase }
    }
    if ($taskNewObservation) { Save-ValidationStatus 'running' $StepRecord.name 'App Codex detectada; se espera el fin del paso actual sin detenerlo y no se iniciara otro.' }
}

function Invoke-ValidationStep([string]$Name,[string]$Executable,[string[]]$Arguments,$LifecyclePin=$null) {
    Wait-ValidationWindow $Name
    Assert-FinalPackage
    Assert-CliPins
    $taskStep = [ordered]@{name=$Name;status='running';started_utc=[DateTime]::UtcNow.ToString('o');finished_utc=$null;executable=$Executable;arguments=$Arguments;exit_code=$null;environment_interrupted=$false;app_observations=@();app_postchecks=@();monitor_error=$null;stdout=(Join-Path $taskRun ($Name + '.stdout.log'));stderr=(Join-Path $taskRun ($Name + '.stderr.log'))}
    $script:taskSteps += $taskStep
    Save-ValidationStatus 'running' $Name ('Ejecutando ' + $Name + '. Mantener la app cerrada.')
    $taskProcess = $null
    try {
        Observe-StepApp $taskStep 'pre_start'
        $taskPreMemory = @(Get-Process -Name 'cdx-mem','codex-memory' -ErrorAction SilentlyContinue)
        $taskReport.memory_process_ids = @($taskPreMemory | ForEach-Object Id)
        if ($taskPreMemory.Count -gt 0) {
            $taskStep.environment_interrupted = $true
            $taskReport.environment_interrupted = $true
            $taskStep.memory_before_start = @($taskPreMemory | ForEach-Object { @{pid=$_.Id;birth_utc=$_.StartTime.ToUniversalTime().ToString('o');image=$_.Path} })
        }
        if ($taskStep.environment_interrupted) { throw 'La ventana cambio antes de iniciar el proceso; no se ha ejecutado este paso.' }
        $taskInfo = [Diagnostics.ProcessStartInfo]::new()
        $taskInfo.FileName = $Executable
        $taskInfo.WorkingDirectory = $taskWorkspace
        $taskInfo.UseShellExecute = $false
        $taskInfo.CreateNoWindow = $true
        $taskInfo.RedirectStandardOutput = $true
        $taskInfo.RedirectStandardError = $true
        $taskInfo.StandardOutputEncoding = $taskUtf8
        $taskInfo.StandardErrorEncoding = $taskUtf8
        foreach ($taskArgument in $Arguments) { $taskInfo.ArgumentList.Add($taskArgument) }
        foreach ($taskVariable in @($taskInfo.Environment.Keys)) {
            if ($taskVariable -like 'CDX_MEM_*' -or $taskVariable -like 'CODEX_MEMORY_*' -or $taskVariable -in @('CODEX_HOME','PLUGIN_ROOT','PLUGIN_DATA')) { [void]$taskInfo.Environment.Remove($taskVariable) }
        }
        $taskInfo.Environment['PYTHONIOENCODING'] = 'utf-8'
        $taskReport.validation_window_started = $true
        $taskProcess = [Diagnostics.Process]::Start($taskInfo)
        $taskOut = $taskProcess.StandardOutput.ReadToEndAsync()
        $taskErr = $taskProcess.StandardError.ReadToEndAsync()
        $taskHeartbeat = [Diagnostics.Stopwatch]::StartNew()
        while (-not $taskProcess.WaitForExit(1000)) {
            Observe-StepApp $taskStep 'during'
            if ($taskHeartbeat.Elapsed.TotalSeconds -ge 15) {
                Save-ValidationStatus 'running' $Name ('Sigue ejecutandose ' + $Name + '; no se inicia ningun otro paso.')
                $taskHeartbeat.Restart()
            }
        }
        [IO.File]::WriteAllText($taskStep.stdout,$taskOut.GetAwaiter().GetResult(),$taskUtf8)
        [IO.File]::WriteAllText($taskStep.stderr,$taskErr.GetAwaiter().GetResult(),$taskUtf8)
        $taskStep.exit_code = $taskProcess.ExitCode
        Observe-StepApp $taskStep 'post_exit'
        Assert-FinalPackage
        Assert-CliPins
        Observe-StepApp $taskStep 'postcheck'
        if ($taskStep.environment_interrupted) { throw ('Entorno interrumpido o no verificable en ' + $Name + '; se conservaron logs y exit_code=' + $taskStep.exit_code + '. No se iniciara otro paso.') }
        if ($taskStep.exit_code -ne 0) { throw ($Name + ' termino con codigo ' + $taskStep.exit_code) }
        if ($null -ne $LifecyclePin) {
            $taskResultPath = Join-Path (Join-Path $taskRun $Name) 'result.json'
            $taskResult = Get-Content -LiteralPath $taskResultPath -Raw -Encoding UTF8 | ConvertFrom-Json
            if (-not $taskResult.passed -or $taskResult.binary_sha256 -ne $ExpectedBinarySha256 -or $taskResult.native_cli -ne $LifecyclePin.native_cli -or $taskResult.native_cli_sha256 -ne $LifecyclePin.native_cli_sha256 -or -not $taskResult.cleanup_passed -or $taskResult.auth_copied -ne $false -or $taskResult.model_inferences -ne 0) { throw 'El informe lifecycle no acredita el contrato esperado.' }
            if (@($taskResult.groups.PSObject.Properties).Count -eq 0 -or @($taskResult.groups.PSObject.Properties | Where-Object Value -NE $true).Count -gt 0) { throw 'Quedan grupos lifecycle sin aprobar.' }
            $taskStep.result = $taskResultPath
        }
        $taskStep.status = 'passed'
    }
    catch {
        $taskStep.status = 'failed'
        $taskStep.error = $_.Exception.Message
        throw
    }
    finally {
        $taskStep.finished_utc = [DateTime]::UtcNow.ToString('o')
        if ($null -ne $taskProcess) { $taskProcess.Dispose() }
    }
    Save-ValidationStatus 'running' $Name ('Aprobado ' + $Name + '; preparando el paso siguiente.')
}

$taskExitCode = 1
try {
    Save-ValidationStatus 'waiting' 'preflight' 'Sin ejecutar pruebas. Comprobando inventario final antes de esperar.'
    $FinalInventoryPath = (Resolve-Path -LiteralPath $FinalInventoryPath).Path
    $taskPackage = Join-Path (Split-Path $FinalInventoryPath -Parent) 'package'
    $taskInventorySha = (Get-FileHash -LiteralPath $FinalInventoryPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $taskReport.inventory_path = $FinalInventoryPath
    $taskReport.inventory_sha256 = $taskInventorySha
    $taskReport.package = $taskPackage
    Assert-FinalPackage
    $script:taskCli = Get-Content -LiteralPath (Join-Path $taskWorkspace 'target/memory-phase6/lifecycle-cli-0174-final/result.json') -Raw -Encoding UTF8 | ConvertFrom-Json
    $script:taskBackend = Get-Content -LiteralPath (Join-Path $taskWorkspace 'target/memory-phase6/lifecycle-backend-0180-final/result.json') -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($taskCli.native_cli -ne 'codex-cli 0.174.0' -or $taskBackend.native_cli -ne 'codex-cli 0.180.0-alpha.5.1') { throw 'Las identidades de referencia no son CLI 0.174/backend 0.180.' }
    $taskCargoMatches = @(Get-Command cargo.exe -CommandType Application)
    $taskPythonMatches = @(Get-Command py.exe -CommandType Application)
    $taskCargo = ($taskCargoMatches | Select-Object -First 1).Source
    $taskPython = ($taskPythonMatches | Select-Object -First 1).Source
    if (-not [IO.File]::Exists($taskCargo) -or -not [IO.File]::Exists($taskPython)) { throw 'No se resolvieron rutas unicas validas de Cargo/Python.' }
    $taskReport.preflight_executables = @{cargo=@{path=$taskCargo;matches=$taskCargoMatches.Count};python=@{path=$taskPython;matches=$taskPythonMatches.Count}}
    $taskLifecycle = Join-Path $taskWorkspace 'tests/memory_lifecycle_e2e.py'
    Assert-CliPins
    $taskReport.window_filter_self_check = Test-WindowFilter
    if ($ResumePassedCoreFrom) { $taskReport.inherited_core = Get-ValidatedCoreResume }
    $taskReport.python_launcher_probe = Test-PythonLauncher $taskPython
    if ($ValidateOnly) {
        $taskReport.finished_utc = [DateTime]::UtcNow.ToString('o')
        Save-ValidationStatus 'ready' 'preflight' 'Hashes, CLI, fuentes y launcher Python verificados; cero pasos de validacion ejecutados. No se ha esperado ni iniciado la ventana.'
    }
    else {
        if (-not $ResumePassedCoreFrom) {
            Invoke-ValidationStep 'fmt' $taskCargo @('fmt','--check')
            Invoke-ValidationStep 'clippy' $taskCargo @('clippy','--locked','--release','--all-targets','--','-D','warnings')
            Invoke-ValidationStep 'cargo-test' $taskCargo @('test','--release','--locked')
        }
        Invoke-ValidationStep 'lifecycle-cli-0174' $taskPython @('-3','-B',$taskLifecycle,'--binary',$taskBinary,'--codex-exe',$taskCli.native_cli_path,'--artifacts',(Join-Path $taskRun 'lifecycle-cli-0174')) $taskCli
        Invoke-ValidationStep 'lifecycle-backend-0180' $taskPython @('-3','-B',$taskLifecycle,'--binary',$taskBinary,'--codex-exe',$taskBackend.native_cli_path,'--artifacts',(Join-Path $taskRun 'lifecycle-backend-0180')) $taskBackend
        Wait-ValidationWindow 'final-process-cleanup'
        Assert-FinalPackage
        Assert-CliPins
        $taskReport.finished_utc = [DateTime]::UtcNow.ToString('o')
        $taskCompletion = if ($ResumePassedCoreFrom) { 'Dos lifecycle aprobados en esta ejecucion; tres core heredados con referencias y hashes, 194 tests previos.' } else { 'Las cinco puertas terminaron correctamente.' }
        Save-ValidationStatus 'passed' 'complete' ($taskCompletion + ' Cero procesos de app Codex y cdx-mem observados al finalizar.')
    }
    $taskExitCode = 0
}
catch {
    $taskReport.finished_utc = [DateTime]::UtcNow.ToString('o')
    Save-ValidationStatus 'failed' $taskReport.step $_.Exception.Message
}
finally {
    $taskLock.Dispose()
}
exit $taskExitCode
