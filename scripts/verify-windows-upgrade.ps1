# Compile a non-elevated NSIS fixture against the real upgrade callbacks.
# All payloads and registry entries belong to this test run only.
param(
    [string]$MakeNsis = '',
    [ValidateSet('x64', 'arm64')]
    [string]$Architecture = 'x64'
)

$ErrorActionPreference = 'Stop'
$Architecture = $Architecture.ToLowerInvariant()
if (-not $MakeNsis) {
    $command = Get-Command makensis -ErrorAction SilentlyContinue
    if ($command) { $MakeNsis = $command.Source }
    foreach ($candidate in @("${env:ProgramFiles(x86)}\NSIS\makensis.exe", "$env:ProgramFiles\NSIS\makensis.exe")) {
        if (-not $MakeNsis -and (Test-Path -LiteralPath $candidate)) { $MakeNsis = $candidate }
    }
}
if (-not $MakeNsis) { throw 'NSIS 3 is required to verify the upgrade flow.' }

# The same release/manual verification entry point also verifies real reversible
# file swaps. This fixture never registers helpers or changes installation keys.
& (Join-Path $PSScriptRoot 'verify-windows-transaction.ps1') -MakeNsis $MakeNsis

$repository = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$testId = [guid]::NewGuid().ToString('N')
$testRoot = Join-Path $repository "target\upgrade-test-$testId"
$bundleId = "TramoingUpgradeTest-$testId"
$registryPath = "HKCU:\Software\$bundleId"
$legacyRegistryPath = "$registryPath-legacy"
New-Item -ItemType Directory -Path $testRoot -Force | Out-Null
$fixture = Join-Path $testRoot 'fixture.exe'
$uiName = "TramoingUpgradeGui-$testId.exe"

function Assert-That([bool]$Condition, [string]$Message) {
    if (-not $Condition) { throw $Message }
}

function New-Case([string]$Name) {
    $caseRoot = Join-Path $testRoot $Name
    New-Item -ItemType Directory -Path $caseRoot | Out-Null
    Copy-Item -LiteralPath $fixture -Destination (Join-Path $caseRoot 'setup.exe')
    return $caseRoot
}

function Set-Installed([string]$Directory, [string]$Registry = $registryPath, [string]$App = 'tramoing.exe') {
    New-Item -ItemType Directory -Path $Directory -Force | Out-Null
    [IO.File]::WriteAllText((Join-Path $Directory $App), 'old payload')
    [IO.File]::WriteAllText((Join-Path $Directory 'settings.conf'), 'existing settings')
    [IO.File]::WriteAllText((Join-Path $Directory 'history.db'), 'existing history')
    New-Item -Path $Registry -Force | Out-Null
    New-ItemProperty -LiteralPath $Registry -Name InstallDir -Value $Directory -PropertyType String -Force | Out-Null
}

function Run-Case([string]$CaseRoot, [string]$Arguments = '', [int]$ExpectedExit = 0) {
    # WritePrivateProfileString uses ANSI unless the existing INI has a UTF-16 BOM.
    $result = Join-Path $CaseRoot 'result.ini'
    [IO.File]::WriteAllBytes($result, [Text.Encoding]::Unicode.GetPreamble())
    $options = @{
        FilePath = (Join-Path $CaseRoot 'setup.exe')
        WindowStyle = 'Hidden'
        PassThru = $true
    }
    if ($Arguments) { $options.ArgumentList = $Arguments }
    $process = Start-Process @options
    try {
        if (-not $process.WaitForExit(25000)) {
            $diagnostics = [IO.File]::ReadAllText($result)
            throw "Installer stalled on an unexpected page: $CaseRoot`n$diagnostics"
        }
        Assert-That ($process.ExitCode -eq $ExpectedExit) "Unexpected exit $($process.ExitCode): $CaseRoot"
    } finally {
        if (-not $process.HasExited) { Stop-Process -Id $process.Id -Force }
        $process.Dispose()
    }
    if (Test-Path -LiteralPath $result) { return [IO.File]::ReadAllText($result) }
    return ''
}

function Assert-Upgraded([string]$Result, [string]$Directory) {
    Assert-That ($Result.Contains('installed=1')) 'Upgrade did not install the payload.'
    Assert-That ($Result.Contains('restarted=1')) 'Upgrade did not invoke the restart callback.'
    Assert-That (-not $Result.Contains('page=')) 'Upgrade displayed a setup wizard page.'
    Assert-That ($Result.Contains("directory=$Directory")) 'Upgrade changed the installation directory.'
    Assert-That ([IO.File]::ReadAllText((Join-Path $Directory 'tramoing.exe')) -eq 'new payload') 'Payload was not replaced.'
    Assert-That ([IO.File]::ReadAllText((Join-Path $Directory 'settings.conf')) -eq 'existing settings') 'Settings changed.'
    Assert-That ([IO.File]::ReadAllText((Join-Path $Directory 'history.db')) -eq 'existing history') 'History changed.'
}

try {
    & $MakeNsis '/V2' "/DAPP_ARCH=$Architecture" "/DTEST_BUNDLE_ID=$bundleId" "/DTEST_OUTPUT=$fixture" "/DTEST_UI_EXE=$uiName" (Join-Path $repository 'packaging\windows\tests\upgrade-harness.nsi')
    if ($LASTEXITCODE -ne 0) { throw 'Failed to compile the NSIS upgrade harness.' }

    $caseRoot = New-Case 'fresh'
    $result = Run-Case $caseRoot
    Assert-That ($result.Contains('page=directory') -and -not $result.Contains('restarted=1')) 'Fresh installation skipped the setup wizard.'
    Write-Output 'PASS fresh installation keeps the setup wizard'

    $caseRoot = New-Case 'old-client'
    $installedDir = Join-Path $caseRoot 'custom apps & tools\安装目录'
    Set-Installed $installedDir
    $result = Run-Case $caseRoot
    Assert-Upgraded $result $installedDir
    Write-Output 'PASS old client without flags upgrades in place and restarts'

    $caseRoot = New-Case 'explicit'
    $installedDir = Join-Path $caseRoot 'another directory\中文 & spaces'
    # Leave InstallDir pointing at the previous case; /D must override it.
    Set-Installed $installedDir $legacyRegistryPath
    $result = Run-Case $caseRoot "/UPDATE /D=$installedDir"
    Assert-Upgraded $result $installedDir
    Write-Output 'PASS explicit update preserves its actual path, including spaces and Unicode'

    $caseRoot = New-Case 'parent-exit'
    $installedDir = Join-Path $caseRoot 'app'
    Set-Installed $installedDir
    $parentExecutable = Join-Path $testRoot 'parent.exe'
    $parentReady = Join-Path $testRoot 'parent-ready'
    $parentTarget = if ($Architecture -eq 'arm64') { 'aarch64-pc-windows-msvc' } else { 'x86_64-pc-windows-msvc' }
    & rustc --edition=2021 --target $parentTarget -o $parentExecutable (Join-Path $repository 'packaging\windows\tests\upgrade-parent.rs')
    if ($LASTEXITCODE -ne 0) { throw 'Failed to compile the native test parent.' }
    $parent = Start-Process -FilePath $parentExecutable -ArgumentList "`"$parentReady`"" -WindowStyle Hidden -PassThru
    try {
        # Use the same native architecture as the application, without depending
        # on a PowerShell child host's console or shutdown behavior on ARM64.
        $readyWatch = [Diagnostics.Stopwatch]::StartNew()
        while (-not (Test-Path -LiteralPath $parentReady)) {
            if ($parent.HasExited) { throw 'Test parent exited before signaling readiness.' }
            if ($readyWatch.Elapsed.TotalSeconds -ge 60) { throw 'Test parent did not become ready.' }
            Start-Sleep -Milliseconds 50
        }
        Assert-That ([IO.File]::ReadAllText($parentReady) -eq $parent.Id.ToString()) 'Ready signal came from a different process.'
        $result = Run-Case $caseRoot "/UPDATE /APP_PID=$($parent.Id) /D=$installedDir"
        Assert-That $parent.HasExited 'Installer did not wait for the old application to exit.'
        Assert-Upgraded $result $installedDir
        $exitedParentPid = $parent.Id
        # Reuse the already exited PID to cover the other side of the handoff race.
        $result = Run-Case $caseRoot "/UPDATE /APP_PID=$($parent.Id) /D=$installedDir"
        Assert-Upgraded $result $installedDir
    } catch {
        Write-Output "Test parent exited: $($parent.HasExited); PID: $($parent.Id)"
        throw
    } finally {
        if (-not $parent.HasExited) { Stop-Process -Id $parent.Id -Force }
        $parent.Dispose()
    }
    Write-Output 'PASS installer waits for parent exit and accepts an already exited parent'

    # Exercise the exact installer macro and script with a disposable native UI.
    # Like Tramoing, it remains WS_VISIBLE but is parked far offscreen, so the
    # close path is tested while its panel is not visible to the user.
    $uiExecutable = Join-Path $testRoot $uiName
    & rustc --edition=2021 --target $parentTarget -o $uiExecutable (Join-Path $repository 'packaging\windows\tests\upgrade-ui.rs')
    if ($LASTEXITCODE -ne 0) { throw 'Failed to compile the native test UI.' }
    foreach ($mode in @('normal-close', 'ignore-close', 'not-running')) {
        $caseRoot = New-Case "ui-$mode"
        $installedDir = Join-Path $caseRoot 'app'
        Set-Installed $installedDir
        [IO.File]::WriteAllText((Join-Path $caseRoot 'stop-ui'), '')
        $uiReady = Join-Path $caseRoot 'ui-ready'
        $uiClosed = Join-Path $caseRoot 'ui-closed'
        $testUi = $null
        try {
            if ($mode -ne 'not-running') {
                $testUi = Start-Process -FilePath $uiExecutable -ArgumentList "`"$uiReady`" `"$uiClosed`" $mode" -PassThru
                $null = $testUi.Handle # Retain the handle to read ExitCode after the installer stops it.
                $readyWatch = [Diagnostics.Stopwatch]::StartNew()
                while (-not (Test-Path -LiteralPath $uiReady)) {
                    if ($testUi.HasExited) { throw 'Test UI exited before signaling readiness.' }
                    if ($readyWatch.Elapsed.TotalSeconds -ge 60) { throw 'Test UI did not become ready.' }
                    Start-Sleep -Milliseconds 50
                }
                Assert-That ([IO.File]::ReadAllText($uiReady) -eq $testUi.Id.ToString()) 'Ready signal came from a different UI.'
            }
            $result = Run-Case $caseRoot "/UPDATE /D=$installedDir"
            Assert-Upgraded $result $installedDir
            if ($testUi) { Assert-That $testUi.HasExited 'Installer changed files while the old UI still ran.' }
            if ($mode -eq 'normal-close') {
                Assert-That ((Test-Path -LiteralPath $uiClosed) -and [IO.File]::ReadAllText($uiClosed) -eq 'clean shutdown') 'Installer forced a responsive UI closed before cleanup.'
                Assert-That ($testUi.ExitCode -eq 0) 'Responsive UI did not exit normally.'
            } elseif ($mode -eq 'ignore-close') {
                Assert-That (-not (Test-Path -LiteralPath $uiClosed)) 'Ignoring close unexpectedly ran normal cleanup.'
                Assert-That ($testUi.ExitCode -ne 0) 'Unresponsive UI was not terminated after its grace period.'
            }
        } finally {
            if ($testUi) {
                if (-not $testUi.HasExited) { Stop-Process -Id $testUi.Id -Force }
                $testUi.Dispose()
            }
        }
        Write-Output "PASS installer UI shutdown: $mode"
    }

    $caseRoot = New-Case 'parent-timeout'
    $installedDir = Join-Path $caseRoot 'app'
    Set-Installed $installedDir
    # The test runner stays alive; a timeout must leave the old payload untouched.
    $result = Run-Case $caseRoot "/S /UPDATE /APP_PID=$PID /D=$installedDir" 1
    Assert-That ($result.Contains('failed=1') -and -not $result.Contains('restarted=1')) 'Parent timeout was treated as success.'
    Assert-That ([IO.File]::ReadAllText((Join-Path $installedDir 'tramoing.exe')) -eq 'old payload') 'Files changed before the parent exited.'
    Write-Output 'PASS parent timeout stops the update before changing files'

    $caseRoot = New-Case 'failed-before-parent-wait'
    $installedDir = Join-Path $caseRoot 'app'
    Set-Installed $installedDir
    [IO.File]::WriteAllText((Join-Path $caseRoot 'fail-before-wait'), '')
    $result = Run-Case $caseRoot "/S /UPDATE /APP_PID=$PID /D=$installedDir" 1
    Assert-That ($result.Contains('failed=1') -and $result.Contains('restart_allowed=0') -and -not $result.Contains('restarted=1')) 'Early preparation failure restarted an existing application.'
    Write-Output 'PASS early preparation failure does not race an existing application'

    $caseRoot = New-Case 'failed-install'
    $installedDir = Join-Path $caseRoot 'app'
    Set-Installed $installedDir
    [IO.File]::WriteAllText((Join-Path $caseRoot 'fail-install'), '')
    $result = Run-Case $caseRoot "/S /UPDATE /D=$installedDir" 1
    Assert-That ($result.Contains('failed=1') -and -not $result.Contains('restarted=1')) 'Failed install restarted the application.'
    Write-Output 'PASS failed installation does not run the success restart callback'

    foreach ($failureCase in @('parent-exited', 'ui-stopped')) {
        $caseRoot = New-Case "failed-after-$failureCase"
        $installedDir = Join-Path $caseRoot 'app'
        Set-Installed $installedDir
        [IO.File]::WriteAllText((Join-Path $caseRoot 'fail-install'), '')
        $arguments = "/S /UPDATE /APP_PID=$exitedParentPid /D=$installedDir"
        if ($failureCase -eq 'ui-stopped') {
            [IO.File]::WriteAllText((Join-Path $caseRoot 'stop-ui'), '')
            $arguments = "/S /UPDATE /D=$installedDir"
        }
        $result = Run-Case $caseRoot $arguments 1
        Assert-That ($result.Contains('failed=1') -and $result.Contains('restart_allowed=1') -and $result.Contains('restarted=1')) 'Failed update did not reopen the confirmed-stopped old application.'
        Assert-That ([IO.File]::ReadAllText((Join-Path $installedDir 'tramoing.exe')) -eq 'old payload') 'Failed update changed the original payload.'
        Write-Output "PASS failure reopens original program only after $failureCase"
    }

    $caseRoot = New-Case 'missing-update-target'
    $result = Run-Case $caseRoot "/S /UPDATE /D=$caseRoot\missing" 1
    Assert-That (-not $result.Contains('installed=1')) 'Missing update target fell back to a fresh installation.'
    Write-Output 'PASS missing update target is rejected'

    # Remove only the two unique, verified test keys; no system installation is touched.
    Remove-Item -LiteralPath $registryPath -Recurse -Force
    $caseRoot = New-Case 'legacy'
    $installedDir = Join-Path $caseRoot 'Traffic Monitor'
    Set-Installed $installedDir $legacyRegistryPath 'traffic-monitor.exe'
    $testRunPath = "$registryPath\Run"
    New-Item -Path $testRunPath -Force | Out-Null
    New-ItemProperty -LiteralPath $testRunPath -Name "$bundleId-legacy" -Value '"old app.exe"' -PropertyType String | Out-Null
    $result = Run-Case $caseRoot
    Assert-Upgraded $result $installedDir
    $runValues = Get-ItemProperty -LiteralPath $testRunPath
    Assert-That ($runValues.$bundleId -eq ('"' + (Join-Path $installedDir 'tramoing.exe') + '"')) 'Migrated login item has an incorrect executable path.'
    Assert-That ($null -eq $runValues.PSObject.Properties["$bundleId-legacy"]) 'Old login item was not removed.'
    Write-Output 'PASS legacy installation is detected and upgraded in its original directory'
    Write-Output 'PASS legacy login item migrates to the new name with a quoted path'

    Remove-ItemProperty -LiteralPath $testRunPath -Name $bundleId
    $result = Run-Case $caseRoot
    Assert-Upgraded $result $installedDir
    Assert-That ($null -eq (Get-ItemProperty -LiteralPath $testRunPath).PSObject.Properties[$bundleId]) 'Upgrade enabled a disabled login item.'
    Write-Output 'PASS upgrade preserves disabled login preference'

    New-ItemProperty -LiteralPath $legacyRegistryPath -Name InstallDir -Value (Join-Path $testRoot 'missing') -Force | Out-Null
    $caseRoot = New-Case 'stale-registry'
    $result = Run-Case $caseRoot
    Assert-That ($result.Contains('page=directory')) 'Stale installation registry skipped fresh setup.'
    Write-Output 'PASS stale registry does not trigger upgrade mode'
} finally {
    foreach ($testRegistryPath in @($registryPath, $legacyRegistryPath)) {
        if ($testRegistryPath -notmatch '^HKCU:\\Software\\TramoingUpgradeTest-[a-f0-9]{32}(-legacy)?$') {
            throw "Refusing to remove an unexpected registry key: $testRegistryPath"
        }
        if (Test-Path -LiteralPath $testRegistryPath) { Remove-Item -LiteralPath $testRegistryPath -Recurse -Force }
    }
    Write-Output "Upgrade test artifacts: $testRoot"
}
