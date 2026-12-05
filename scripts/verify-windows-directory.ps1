# Exercise the production custom-directory decision flow with no ACL changes.
param([string]$MakeNsis = '')
$ErrorActionPreference = 'Stop'
if (-not $MakeNsis) {
    $command = Get-Command makensis -ErrorAction SilentlyContinue
    if ($command) { $MakeNsis = $command.Source }
    foreach ($candidate in @("${env:ProgramFiles(x86)}\NSIS\makensis.exe", "$env:ProgramFiles\NSIS\makensis.exe")) {
        if (-not $MakeNsis -and (Test-Path -LiteralPath $candidate)) { $MakeNsis = $candidate }
    }
}
if (-not $MakeNsis) { throw 'NSIS 3 is required to verify custom installation directories.' }

$repository = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$testRoot = Join-Path $repository ('target\directory-test-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $testRoot | Out-Null
$fixture = Join-Path $testRoot 'fixture.exe'
& $MakeNsis '/V2' "/DTEST_OUTPUT=$fixture" (Join-Path $repository 'packaging\windows\tests\directory-harness.nsi')
if ($LASTEXITCODE -ne 0) { throw 'Failed to compile the custom-directory fixture.' }

function Assert-That([bool]$Condition, [string]$Message) {
    if (-not $Condition) { throw $Message }
}

$cases = [ordered]@{
    'ready' = 'start|check|continue'
    'unrepairable' = 'start|check|describe|abort'
    'declined' = 'start|check|describe|confirm|abort'
    'repair-failed' = 'start|check|describe|confirm|apply|abort'
    'recheck-failed' = 'start|check|describe|confirm|apply|recheck|abort'
    'repaired' = 'start|check|describe|confirm|apply|recheck|continue'
}
foreach ($entry in $cases.GetEnumerator()) {
    $case = $entry.Key
    $caseRoot = Join-Path $testRoot $case
    New-Item -ItemType Directory -Path $caseRoot | Out-Null
    $setup = Join-Path $caseRoot 'setup.exe'
    Copy-Item -LiteralPath $fixture -Destination $setup
    $resultPath = Join-Path $caseRoot 'result.ini'
    # Preserve Unicode in NSIS WriteINIStr, including the chosen custom path.
    [IO.File]::WriteAllBytes($resultPath, [Text.Encoding]::Unicode.GetPreamble())
    $process = Start-Process -FilePath $setup -ArgumentList "/CASE=$case" -WindowStyle Hidden -PassThru
    try {
        if (-not $process.WaitForExit(15000)) { throw "Directory fixture stalled: $case" }
        $success = $case -in @('ready', 'repaired')
        $expectedExit = if ($success) { 0 } else { 1 }
        Assert-That ($process.ExitCode -eq $expectedExit) "Unexpected exit $($process.ExitCode): $case"
    } finally {
        if (-not $process.HasExited) { Stop-Process -Id $process.Id -Force }
        $process.Dispose()
    }
    $result = @{}
    foreach ($line in [IO.File]::ReadAllLines($resultPath)) {
        if ($line -match '^([^=]+)=(.*)$') { $result[$matches[1]] = $matches[2] }
    }
    Assert-That ($result.trace -ceq $entry.Value) "Incorrect directory decision order for ${case}: $($result.trace)"
    $original = Join-Path $caseRoot 'custom apps & tools\安装目录'
    Assert-That ($result.original_directory -ceq $original) "Fixture did not use the custom directory: $case"
    Assert-That ($result.directory -ceq $original) "Installation directory was changed: $case"
    if ($success) {
        Assert-That ($result.continued -eq '1' -and -not $result.ContainsKey('failed')) "Ready directory did not continue: $case"
    } else {
        Assert-That ($result.failed -eq '1' -and -not $result.ContainsKey('continued')) "Failure continued installation: $case"
    }
    if ($entry.Value.Contains('|confirm')) {
        Assert-That ($result.confirmation_summary -ceq "Repair only the selected directory: $original") "Confirmation lost the repair summary: $case"
    }
    Write-Output "PASS custom installation directory: $case"
}

# Exercise the production NSIS -> 32-bit Windows PowerShell boundary too. These
# functions are extracted verbatim so command truncation and Unicode regressions
# cannot hide behind the decision harness's in-process stubs. No ACLs are changed.
$transport = Join-Path $testRoot 'transport'
New-Item -ItemType Directory -Path $transport | Out-Null
$production = [IO.File]::ReadAllText((Join-Path $repository 'packaging\windows\tramoing.nsi'))
$describe = [regex]::Match($production, '(?ms)^Function DescribeInstallDirectoryRepair\r?\n.*?^FunctionEnd').Value
$repair = [regex]::Match($production, '(?ms)^Function RepairInstallDirectory\r?\n.*?^FunctionEnd').Value
$taskScript = [IO.File]::ReadAllText((Join-Path $repository 'packaging\windows\transaction-tasks.ps1'))
$consentReader = [regex]::Match($taskScript, '(?ms)^function Read-PermissionRepairConsentFile\([^\n]+\n.*?^}').Value
Assert-That ($describe -and $repair -and $consentReader) 'Could not locate the production permission transport functions.'
$transportScript = @'
param([string]$Operation, [string]$InstallDir, [string]$StatePath, [string]$ExpectedRepairSummaryFile)
$ErrorActionPreference = 'Stop'
@@READER@@
$summary = "上级目录（仅目录自身）：$([IO.Path]::GetDirectoryName($InstallDir))`r`n程序目录：$InstallDir`r`n需保护的程序文件及目录：293 项`r`n保留安装位置及其他软件继承的权限。"
if ($Operation -eq 'PlanDirectoryRepair') {
    if ($summary.Length -gt 600) { throw 'Fixture must fit the product summary bound.' }
    [IO.File]::WriteAllText($StatePath, $summary, [Text.Encoding]::Unicode)
    return
}
$expected = Read-PermissionRepairConsentFile $ExpectedRepairSummaryFile
if ($expected -cne $summary) { throw 'Displayed permission confirmation changed in transit.' }
# The confirmation must stay immutable until the consumer returns.
try {
    $writer = [IO.File]::Open($ExpectedRepairSummaryFile, [IO.FileMode]::Open, [IO.FileAccess]::Write, [IO.FileShare]::ReadWrite)
    $writer.Dispose()
    throw 'Another writer could change the confirmation.'
} catch [IO.IOException] {}
try {
    [IO.File]::Delete($ExpectedRepairSummaryFile)
    throw 'Another process could delete the confirmation.'
} catch [IO.IOException] {}
'@
$transportScript = $transportScript.Replace('@@READER@@', $consentReader)
[IO.File]::WriteAllText((Join-Path $transport 'transaction-tasks.ps1'), $transportScript, [Text.UTF8Encoding]::new($true))
$transportHarness = @'
Unicode true
RequestExecutionLevel user
SilentInstall silent
!include "LogicLib.nsh"
Name "Tramoing permission confirmation transport regression"
OutFile "fixture.exe"
Var PermissionRepairSummary
@@FUNCTIONS@@
Section
  InitPluginsDir
  File /oname=$PLUGINSDIR\transaction-tasks.ps1 "transaction-tasks.ps1"
  StrCpy $INSTDIR "${TEST_INSTALL_DIR}"
  Call DescribeInstallDirectoryRepair
  ${If} $0 != 0
    SetErrorLevel 11
    Quit
  ${EndIf}
  Call RepairInstallDirectory
  ${If} $0 != 0
    SetErrorLevel 12
    Quit
  ${EndIf}
SectionEnd
'@
$transportHarness = $transportHarness.Replace('@@FUNCTIONS@@', $describe + "`r`n" + $repair)
$transportSource = Join-Path $transport 'fixture.nsi'
[IO.File]::WriteAllText($transportSource, $transportHarness, [Text.UTF8Encoding]::new($true))
$transportCases = [ordered]@{
    unicode = 'C:\custom apps & tools\安装目录 ä Кириллица 🚀\Tramoing'
    # Repeating this valid path in the summary and command line used to exceed
    # NSIS_MAX_STRLEN even though the summary itself remained below 600 chars.
    long = 'C:\Software\' + ('p' * 205) + '\Tramoing'
}
foreach ($entry in $transportCases.GetEnumerator()) {
    & $MakeNsis '/V2' "/DTEST_INSTALL_DIR=$($entry.Value)" $transportSource
    if ($LASTEXITCODE -ne 0) { throw "Failed to compile confirmation transport fixture: $($entry.Key)" }
    $process = Start-Process -FilePath (Join-Path $transport 'fixture.exe') -WindowStyle Hidden -PassThru
    try {
        if (-not $process.WaitForExit(15000)) { throw "Confirmation transport fixture stalled: $($entry.Key)" }
        Assert-That ($process.ExitCode -eq 0) "Confirmation transport failed ($($process.ExitCode)): $($entry.Key)"
    } finally {
        if (-not $process.HasExited) { Stop-Process -Id $process.Id -Force }
        $process.Dispose()
    }
    Write-Output "PASS immutable permission confirmation transport: $($entry.Key)"
}
Write-Output "Directory test artifacts: $testRoot"
