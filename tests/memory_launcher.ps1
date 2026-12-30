#Requires -Version 7.3
[CmdletBinding()]
param([string]$Artifacts,[ValidateSet('PowerShell','Node')][string]$Transport='PowerShell')
$ErrorActionPreference = 'Stop'
$taskWorkspace = Split-Path -Parent $PSScriptRoot
if (-not $Artifacts) { $Artifacts = Join-Path $taskWorkspace ('target/memory-phase6/launcher-' + [guid]::NewGuid().ToString('N')) }
$Artifacts = [IO.Path]::GetFullPath($Artifacts)
if (Test-Path -LiteralPath $Artifacts) { throw 'Use a new artifacts directory.' }
[IO.Directory]::CreateDirectory($Artifacts) | Out-Null
$taskSource = @'
using System;
using System.IO;
class Probe {
    public static int Main(string[] args) {
        var path = Environment.GetEnvironmentVariable("MEMORY_LAUNCHER_PROBE_ARGS");
        var lines = new string[args.Length+1];
        lines[0] = Environment.CurrentDirectory;
        Array.Copy(args,0,lines,1,args.Length);
        File.WriteAllLines(path,lines);
        var input = Console.OpenStandardInput();
        var output = Console.OpenStandardOutput();
        var buffer = new byte[4096];
        int count;
        while ((count=input.Read(buffer,0,buffer.Length))>0) { output.Write(buffer,0,count); output.Flush(); }
        var error = System.Text.Encoding.UTF8.GetBytes("aviso ñ 🚀\n");
        Console.OpenStandardError().Write(error,0,error.Length);
        return 37;
    }
}
'@
[IO.File]::WriteAllText((Join-Path $Artifacts 'probe.cs'), $taskSource)
[IO.File]::WriteAllText((Join-Path $Artifacts 'compile.ps1'), 'param($Source,$Destination); $ErrorActionPreference="Stop"; Add-Type -Path $Source -OutputAssembly $Destination -OutputType ConsoleApplication')
$taskProbe = Join-Path $Artifacts 'probe.exe'
& powershell.exe -NoProfile -NonInteractive -File (Join-Path $Artifacts 'compile.ps1') -Source (Join-Path $Artifacts 'probe.cs') -Destination $taskProbe
if ($LASTEXITCODE -ne 0) { throw 'Cannot compile the local .NET Framework probe.' }
$taskHash = (Get-FileHash -LiteralPath $taskProbe -Algorithm SHA256).Hash.ToLowerInvariant()
$taskId = '0.6.0-' + $taskHash.Substring(0,16)
$taskPackage = Join-Path $Artifacts 'cache package ñ'
$taskBin = Join-Path $taskPackage ('bin/runtime/' + $taskId)
[IO.Directory]::CreateDirectory($taskBin) | Out-Null
Copy-Item -LiteralPath $taskProbe -Destination (Join-Path $taskBin 'cdx-mem.exe')
$taskRelaySource = Join-Path $taskWorkspace 'scripts/memory/relay.cs'
$taskRelaySourceHash = (Get-FileHash -LiteralPath $taskRelaySource -Algorithm SHA256).Hash.ToLowerInvariant()
$taskFixtureRelay = Join-Path $Artifacts ('CdxMem.Relay.' + $taskRelaySourceHash.Substring(0,16) + '.dll')
& powershell.exe -NoProfile -NonInteractive -File (Join-Path $taskWorkspace 'scripts/memory/build-relay.ps1') -Source $taskRelaySource -Destination $taskFixtureRelay
if ($LASTEXITCODE -ne 0) { throw 'Cannot compile the local relay.' }
$taskRelayHash = (Get-FileHash -LiteralPath $taskFixtureRelay -Algorithm SHA256).Hash.ToLowerInvariant()
$taskRelayName = 'relay-' + $taskRelayHash.Substring(0,16) + '.dll'
Copy-Item -LiteralPath $taskFixtureRelay -Destination (Join-Path $taskBin $taskRelayName)
$taskLauncherText = Get-Content -LiteralPath (Join-Path $taskWorkspace 'plugins/cdx-mem/bin/cdx-mem.ps1') -Raw -Encoding UTF8
$taskBindingMatch = [regex]::Match($taskLauncherText,'(?m)^\$taskRuntimeBinding = .* # RUNTIME_BINDING\r?$')
if (-not $taskBindingMatch.Success) { throw 'Missing launcher binding marker.' }
$taskBindingLine = '$taskRuntimeBinding = ''0.6.0:' + $taskHash + ':' + $taskRelayHash + ''' # RUNTIME_BINDING'
$taskLauncherText.Replace($taskBindingMatch.Value,$taskBindingLine) | Set-Content -LiteralPath (Join-Path $taskPackage 'bin/cdx-mem.ps1') -Encoding utf8NoBOM
$taskNodeText = [IO.File]::ReadAllText((Join-Path $taskWorkspace 'plugins/cdx-mem/bin/cdx-mem.cjs'))
$taskNodeMatch = [regex]::Match($taskNodeText,'(?m)^const RUNTIME_BINDING = .* // RUNTIME_BINDING\r?$')
if (-not $taskNodeMatch.Success) { throw 'Missing Node binding marker.' }
$taskNodeLine = 'const RUNTIME_BINDING = ''0.6.0:' + $taskHash + ':' + $taskRelayHash + '''; // RUNTIME_BINDING'
[IO.File]::WriteAllText((Join-Path $taskPackage 'bin/cdx-mem.cjs'),$taskNodeText.Replace($taskNodeMatch.Value,$taskNodeLine))
@{schema_version=2;version='0.6.0';sha256=$taskHash;worker_protocol=2;memory_schema=3;context_schema=1;
    relay_abi=1;relay_file=$taskRelayName;relay_sha256=$taskRelayHash;relay_source_sha256=$taskRelaySourceHash} | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $taskPackage 'bin/runtime.json') -Encoding utf8NoBOM
$taskHome = Join-Path $Artifacts 'home ñ'
$taskProject = Join-Path $Artifacts 'project real ñ'
[IO.Directory]::CreateDirectory($taskProject) | Out-Null
$taskRuntime = Join-Path $taskHome ('memory/cdx-mem/runtimes/' + $taskId)
$taskArgumentFile = Join-Path $Artifacts 'arguments.txt'
function Start-Probe {
    param([string[]]$Arguments)
    $info = [Diagnostics.ProcessStartInfo]::new($(if($Transport -eq 'Node'){'node.exe'}else{'powershell.exe'}))
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardInput = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $info.WorkingDirectory = $taskProject
    [string[]]$taskPrefix = if ($Transport -eq 'Node') { @((Join-Path $taskPackage 'bin/cdx-mem.cjs')) } else { @('-NoProfile','-NonInteractive','-File',(Join-Path $taskPackage 'bin/cdx-mem.ps1')) }
    foreach ($argument in $taskPrefix + $Arguments) { $info.ArgumentList.Add($argument) }
    $info.Environment['CODEX_HOME'] = $taskHome
    $info.Environment['MEMORY_LAUNCHER_PROBE_ARGS'] = $taskArgumentFile
    return [Diagnostics.Process]::Start($info)
}
$taskCases = @()
$taskChild = $null
try {
    $taskArgs = @('echo','value with spaces','quote"value','tail\','español 🚀','')
    $taskChild = Start-Probe $taskArgs
    $taskOut = [IO.MemoryStream]::new()
    $taskErr = [IO.MemoryStream]::new()
    $taskOutCopy = $taskChild.StandardOutput.BaseStream.CopyToAsync($taskOut)
    $taskErrCopy = $taskChild.StandardError.BaseStream.CopyToAsync($taskErr)
    $taskBytes = [Text.Encoding]::UTF8.GetBytes(('ñ🚀 JSON {"saludo":"sí"}' + "`r`n") * 30000)
    $taskChild.StandardInput.BaseStream.Write($taskBytes,0,$taskBytes.Length)
    $taskChild.StandardInput.Close()
    if (-not $taskChild.WaitForExit(15000)) { throw 'Launcher timed out.' }
    [Threading.Tasks.Task]::WaitAll($taskOutCopy,$taskErrCopy)
    if ($taskChild.ExitCode -ne 37) { throw ('Exit mismatch: ' + $taskChild.ExitCode + ' ' + [Text.Encoding]::UTF8.GetString($taskErr.ToArray())) }
    if ([Convert]::ToBase64String($taskBytes) -ne [Convert]::ToBase64String($taskOut.ToArray())) { throw 'stdin/stdout bytes changed.' }
    if ([Text.Encoding]::UTF8.GetString($taskErr.ToArray()) -ne "aviso ñ 🚀`n") { throw 'stderr bytes changed.' }
    $taskObserved = [IO.File]::ReadAllLines($taskArgumentFile)
    if ($taskObserved[0] -ne $taskRuntime -or $taskObserved[1] -ne '--project' -or $taskObserved[2] -ne $taskProject) { throw 'Cwd or project was not preserved.' }
    if ([string]::Join("`n",$taskObserved[3..($taskObserved.Length-1)]) -ne [string]::Join("`n",$taskArgs)) { throw 'Windows argument quoting changed.' }
    $taskCases += ($Transport.ToLowerInvariant() + '_raw_utf8_large_stdio_exit_argv_and_cwd')
    $taskChild.Dispose(); $taskChild = $null

    $taskBundledProbe = Join-Path $taskBin 'cdx-mem.exe'
    $taskHeldProbe = Join-Path $taskBin 'fixture-held.exe'
    [IO.File]::Move($taskBundledProbe,$taskHeldProbe)
    try {
        $taskChild = Start-Probe @('--version')
        $taskChild.StandardInput.Close()
        if (-not $taskChild.WaitForExit(10000) -or $taskChild.ExitCode -ne 1 -or [IO.File]::Exists($taskBundledProbe)) {
            throw 'Launcher must refuse a missing package executable even with a valid external copy.'
        }
        $taskChild.Dispose(); $taskChild = $null
        $taskCases += 'missing_package_executable_refused'
    }
    finally { [IO.File]::Move($taskHeldProbe,$taskBundledProbe) }

    $taskChild = Start-Probe @('serve')
    $taskChild.StandardInput.BaseStream.WriteByte(65)
    $taskChild.StandardInput.BaseStream.Flush()
    $taskRead = $taskChild.StandardOutput.BaseStream.ReadAsync([byte[]]::new(1),0,1)
    if (-not $taskRead.Wait(15000) -or $taskRead.Result -ne 1) { throw 'Persistent relay did not start.' }
    $taskRenamed = Join-Path $Artifacts 'cache moved'
    Move-Item -LiteralPath $taskPackage -Destination $taskRenamed
    $taskAllowed = [IO.Path]::GetFullPath($Artifacts).TrimEnd('\') + '\'
    if (-not ([IO.Path]::GetFullPath($taskRenamed)).StartsWith($taskAllowed,[StringComparison]::OrdinalIgnoreCase)) { throw 'Cleanup outside fixture.' }
    Remove-Item -LiteralPath $taskRenamed -Recurse -Force
    $taskChild.StandardInput.Close()
    if (-not $taskChild.WaitForExit(10000) -or $taskChild.ExitCode -ne 37) { throw 'Persistent child did not exit.' }
    $taskCases += 'cache_rename_and_delete_while_relay_and_runtime_alive'
    $taskResult = @{passed=$true;cases=$taskCases;transport=$Transport;bytes=$taskBytes.Length;runtimeHash=$taskHash;relayHash=$taskRelayHash}
    $taskResult | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $Artifacts 'result.json') -Encoding utf8NoBOM
    $taskResult | ConvertTo-Json -Depth 5
}
catch {
    if ($taskErr -and $taskErrCopy) {
        $null = $taskErrCopy.Wait(3000)
        [Console]::Error.WriteLine([Text.Encoding]::UTF8.GetString($taskErr.ToArray()))
    }
    throw
}
finally {
    if ($taskChild -and -not $taskChild.HasExited) { $taskChild.Kill($true); $taskChild.WaitForExit() }
    if ($taskChild) { $taskChild.Dispose() }
}
