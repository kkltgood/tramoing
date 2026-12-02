# This test uses a private scheduler folder and random directories. Real product
# tasks are never addressed. Release runners can additionally exercise native COM.
$ErrorActionPreference = 'Stop'
$programs = if ($env:ProgramW6432) { $env:ProgramW6432 } else { $env:ProgramFiles }
$directory = Join-Path $programs ('Tramoing-task-test-' + [guid]::NewGuid().ToString('N'))
$state = Join-Path $directory 'tasks.json'
. (Join-Path $PSScriptRoot '..\packaging\windows\transaction-tasks.ps1') -Operation CheckDirectory -InstallDir $directory -StatePath $state

Assert-ProtectedPath $programs
function Expect-Rejection([scriptblock]$Body) {
    try { & $Body } catch { return }
    throw 'Unsafe transaction input was accepted.'
}
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$admin = [Security.Principal.WindowsPrincipal]::new($identity).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $admin) {
    Write-Output 'PASS default Program Files ACL. Elevated runner required for isolated task registration.'
    return
}

$service = New-Object -ComObject Schedule.Service
$service.Connect()
$root = $service.GetFolder('\')
$folderName = 'Tramoing-test-' + [guid]::NewGuid().ToString('N')
$folder = $null
$testFailed = $false
try {
    Assert-ProtectedPath $directory $true
    $folder = $root.CreateFolder($folderName)
    $name = 'TramoingHelper'
    $exe = Join-Path $directory 'tramoing-helper.exe'
    # No triggers and only a fixed test harness which sleeps until stopped.
    # Add-Type loads the assembly into this PowerShell process and locks the EXE.
    $source = Join-Path $directory 'Worker.cs'
    [IO.File]::WriteAllText($source, 'public class Worker { public static void Main() { System.Threading.Thread.Sleep(60000); } }')
    $framework = [Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory()
    & (Join-Path $framework 'csc.exe') /nologo /target:exe "/out:$exe" $source
    if ($LASTEXITCODE -ne 0) { throw "Cannot compile task fixture (csc exit $LASTEXITCODE)" }
    $definition = $service.NewTask(0)
    $definition.Principal.UserId = $identity.User.Value
    $definition.Principal.LogonType = 3
    $definition.Settings.DisallowStartIfOnBatteries = $false
    $definition.Settings.ExecutionTimeLimit = 'PT2M'
    $definition.RegistrationInfo.Description = 'Original test definition'
    $action = $definition.Actions.Create(0)
    $action.Path = $exe
    $sddl = 'O:BAG:BAD:P(A;;GA;;;SY)(A;;GA;;;BA)'
    $task = $folder.RegisterTaskDefinition($name, $definition, 6, $identity.User.Value, $null, 3, $sddl)

    function Wait-State($task, [int]$state) {
        $until = [DateTime]::UtcNow.AddSeconds(10)
        while ($task.State -ne $state) {
            if ([DateTime]::UtcNow -gt $until) { throw "Expected task state $state, got $($task.State)" }
            Start-Sleep -Milliseconds 100
        }
    }
    foreach ($testState in @('stopped','disabled','running','missing-file')) {
        $task = $folder.GetTask($name)
        $task.Enabled = $testState -ne 'disabled'
        if ($testState -eq 'running') { $null = $task.Run($null); Wait-State $task 4 }
        if ($testState -eq 'missing-file') { Move-Item -LiteralPath $exe -Destination "$exe.bak" }
        $oldSecurity = $task.GetSecurityDescriptor(7)
        $oldPrincipal = $task.Definition.Principal.UserId
        Invoke-TaskTransaction $folder Capture $directory $state
        $captured = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($state))
        if (@($captured).Count -ne 1 -or $captured[0].Name -ne $name) {
            throw "Missing original task in snapshot: $testState"
        }
        Invoke-TaskTransaction $folder StopOriginal $directory $state
        # Exercise the file-only rollback first: only originally running tasks resume.
        Invoke-TaskTransaction $folder Resume $directory $state
        $expected = if ($testState -eq 'running') { 4 } elseif ($testState -eq 'disabled') { 1 } else { 3 }
        Wait-State $task $expected
        Invoke-TaskTransaction $folder StopOriginal $directory $state

        $replacement = $service.NewTask(0)
        $replacement.XmlText = $definition.XmlText
        $replacement.RegistrationInfo.Description = 'Replacement test definition'
        $null = $folder.RegisterTaskDefinition($name, $replacement, 6, $identity.User.Value, $null, 3, $sddl)
        Invoke-TaskTransaction $folder StopReplacement $directory $state
        Invoke-TaskTransaction $folder Restore $directory $state
        $task = $folder.GetTask($name)
        Wait-State $task $expected
        if ($task.Definition.RegistrationInfo.Description -ne 'Original test definition' -or
            $task.GetSecurityDescriptor(7) -cne $oldSecurity -or
            $task.Definition.Principal.UserId -ne $oldPrincipal) {
            throw "Failed to restore task definition, principal or ACL: $testState"
        }
        Stop-TaskInstances $task
        if ($testState -eq 'missing-file') { Move-Item -LiteralPath "$exe.bak" -Destination $exe }
        Write-Output "PASS task rollback: $testState"
    }

    $action.Path = Join-Path $directory 'unexpected.exe'
    $null = $folder.RegisterTaskDefinition($name, $definition, 6, $identity.User.Value, $null, 3, $sddl)
    Expect-Rejection { Invoke-TaskTransaction $folder Capture $directory $state }
    $writable = Join-Path $directory 'writable.exe'
    [IO.File]::WriteAllText($writable, 'ACL test fixture')
    $acl = Get-Acl -LiteralPath $writable
    $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new([Security.Principal.SecurityIdentifier]::new('S-1-5-32-545'), 'Modify', 'Allow'))
    Set-Acl -LiteralPath $writable -AclObject $acl
    Expect-Rejection { Assert-ProtectedPath $writable }
    Write-Output 'PASS untrusted helper action and writable executable rejection'
} catch {
    $testFailed = $true
    throw
} finally {
    try {
        if ($folder) {
            foreach ($task in $folder.GetTasks(1)) { Stop-TaskInstances $task; $folder.DeleteTask($task.Name, 0) }
            $root.DeleteFolder($folderName, 0)
        }
        if (Test-Path -LiteralPath $directory) {
            # Scheduler can report a stopped task while the launched process
            # still has its image mapped. Only the unique fixture may be stopped.
            foreach ($worker in @(Get-Process -Name 'tramoing-helper' -ErrorAction SilentlyContinue)) {
                try {
                    if ($worker.Path -ne $exe -or $worker.HasExited) { continue }
                    $worker.Kill()
                    if (-not $worker.WaitForExit(10000)) { throw "Fixture process did not exit: $($worker.Id)" }
                } finally { $worker.Dispose() }
            }
            $deadline = [DateTime]::UtcNow.AddSeconds(10)
            while (Test-Path -LiteralPath $directory) {
                try { Remove-Item -LiteralPath $directory -Recurse -Force }
                catch {
                    if ([DateTime]::UtcNow -ge $deadline) { throw }
                    Start-Sleep -Milliseconds 200
                }
            }
        }
    } catch {
        if (-not $testFailed) { throw }
        Write-Warning "Cleanup also failed: $_"
    }
}
