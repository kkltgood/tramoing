# Exercise production payload replacement with isolated text fixtures only.
param([string]$MakeNsis = '')
$ErrorActionPreference = 'Stop'
if (-not $MakeNsis) {
    $command = Get-Command makensis -ErrorAction SilentlyContinue
    if ($command) { $MakeNsis = $command.Source }
    foreach ($candidate in @("${env:ProgramFiles(x86)}\NSIS\makensis.exe", "$env:ProgramFiles\NSIS\makensis.exe")) {
        if (-not $MakeNsis -and (Test-Path -LiteralPath $candidate)) { $MakeNsis = $candidate }
    }
}
if (-not $MakeNsis) { throw 'NSIS 3 is required to verify payload rollback.' }
& (Join-Path $PSScriptRoot 'verify-windows-transaction-tasks.ps1')
$repository = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$testRoot = Join-Path $repository ('target\transaction-test-' + [guid]::NewGuid().ToString('N'))
$payload = Join-Path $testRoot 'payload'
New-Item -ItemType Directory -Path $payload -Force | Out-Null
$files = [ordered]@{
    'tramoing.exe' = 'main'
    'tramoing-helper.exe' = 'helper'
    'LICENSE' = 'license'
    'uninstall.exe' = 'uninstaller'
}
foreach ($name in $files.Values) { [IO.File]::WriteAllText((Join-Path $payload "$name.txt"), "new $name") }
$fixture = Join-Path $testRoot 'fixture.exe'
& $MakeNsis '/V2' "/DTEST_OUTPUT=$fixture" "/DTEST_PAYLOAD=$payload" (Join-Path $repository 'packaging\windows\tests\transaction-harness.nsi')
if ($LASTEXITCODE -ne 0) { throw 'Failed to compile the transaction fixture.' }

function Assert-That([bool]$Condition, [string]$Message) {
    if (-not $Condition) { throw $Message }
}

foreach ($case in @('success', 'fresh-success', 'backup-locked', 'missing-staged', 'replace-locked', 'helper-failed', 'fresh-failed', 'legacy-failed', 'abort-after-backup', 'rollback-locked')) {
    $caseRoot = Join-Path $testRoot $case
    $installed = Join-Path $caseRoot 'app'
    New-Item -ItemType Directory -Path $installed -Force | Out-Null
    Copy-Item -LiteralPath $fixture -Destination (Join-Path $caseRoot 'setup.exe')
    $fresh = $case.StartsWith('fresh-')
    if (-not $fresh) {
        foreach ($entry in $files.GetEnumerator()) {
            $oldName = $entry.Key
            if ($case -eq 'legacy-failed') {
                if ($oldName -eq 'tramoing.exe') { $oldName = 'traffic-monitor.exe' }
                if ($oldName -eq 'tramoing-helper.exe') { $oldName = 'tm-helper.exe' }
            }
            [IO.File]::WriteAllText((Join-Path $installed $oldName), "old $($entry.Value)")
        }
    }
    foreach ($name in @('settings.conf', 'history.db', 'user-file.txt')) {
        [IO.File]::WriteAllText((Join-Path $installed $name), "preserve $name")
    }
    $resultPath = Join-Path $caseRoot 'result.ini'
    [IO.File]::WriteAllBytes($resultPath, [Text.Encoding]::Unicode.GetPreamble())
    $lock = $null
    $process = $null
    try {
        if ($case -eq 'backup-locked') {
            $lock = [IO.File]::Open((Join-Path $installed 'tramoing-helper.exe'), [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
        }
        $fixtureCase = if ($case -in @('fresh-failed', 'legacy-failed')) { 'helper-failed' } else { $case }
        $process = Start-Process -FilePath (Join-Path $caseRoot 'setup.exe') -ArgumentList "/CASE=$fixtureCase" -WindowStyle Hidden -PassThru
        if (-not $process.WaitForExit(15000)) { throw "Transaction fixture stalled: $case" }
        $success = $case -in @('success', 'fresh-success')
        $expectedExit = if ($success) { 0 } else { 1 }
        Assert-That ($process.ExitCode -eq $expectedExit) "Unexpected exit $($process.ExitCode): $case"
    } finally {
        if ($process) {
            if (-not $process.HasExited) { Stop-Process -Id $process.Id -Force }
            $process.Dispose()
        }
        if ($lock) { $lock.Dispose() }
    }
    $result = [IO.File]::ReadAllText($resultPath)
    $backupMatch = [regex]::Match($result, '(?m)^backup=(.+)\r?$')
    Assert-That $backupMatch.Success "Missing transaction path: $case"
    $backup = $backupMatch.Groups[1].Value.Trim()
    foreach ($name in @('settings.conf', 'history.db', 'user-file.txt')) {
        Assert-That ([IO.File]::ReadAllText((Join-Path $installed $name)) -eq "preserve $name") "Changed unrelated data: $case/$name"
    }
    if ($case -eq 'rollback-locked') {
        Assert-That ($result.Contains('rollback_failed=1')) 'A failed rollback was not reported.'
        Assert-That ([IO.File]::ReadAllText((Join-Path $backup 'old\tramoing.exe')) -eq 'old main') 'Failed rollback discarded the original main.'
        Assert-That ([IO.File]::ReadAllText((Join-Path $installed 'tramoing-helper.exe')) -eq 'old helper') 'Rollback did not restore unlocked files.'
    } else {
        foreach ($entry in $files.GetEnumerator()) {
            $path = Join-Path $installed $entry.Key
            if ($case -eq 'legacy-failed' -and $entry.Key -in @('tramoing.exe', 'tramoing-helper.exe')) {
                Assert-That (-not (Test-Path -LiteralPath $path)) "Legacy failure retained new payload: $($entry.Key)"
                $oldName = if ($entry.Key -eq 'tramoing.exe') { 'traffic-monitor.exe' } else { 'tm-helper.exe' }
                Assert-That ([IO.File]::ReadAllText((Join-Path $installed $oldName)) -eq "old $($entry.Value)") "Changed legacy payload: $oldName"
            } elseif ($fresh -and -not $success) {
                Assert-That (-not (Test-Path -LiteralPath $path)) "Fresh failure left a partial installation: $($entry.Key)"
            } else {
                $prefix = if ($success) { 'new' } else { 'old' }
                Assert-That ([IO.File]::ReadAllText($path) -eq "$prefix $($entry.Value)") "Incorrect recovered payload: $case/$($entry.Key)"
            }
        }
        # A locked staged file can keep only the staging directory until process
        # exit. It must never prevent the old installed files from being restored.
        if ($case -ne 'replace-locked') {
            Assert-That (-not (Test-Path -LiteralPath $backup)) "Completed transaction retained backups: $case"
        }
    }
    if ($case -in @('helper-failed', 'fresh-failed', 'legacy-failed', 'rollback-locked')) {
        Assert-That ($result.Contains('stopped_new_helper=1')) "Rollback did not stop a changed helper: $case"
    }
    if (-not $fresh -and -not $success -and $case -ne 'rollback-locked') {
        Assert-That ($result.Contains('restored_helper=1')) "Rollback did not restore the old helper: $case"
    }
    Write-Output "PASS payload transaction: $case"
}
Write-Output "Transaction test artifacts: $testRoot"
