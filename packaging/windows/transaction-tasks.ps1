# Manage only this product's system-registered tasks. The transaction directory
# and every executable used by a restored task must be protected from replacement.
param(
    [Parameter(Mandatory)][ValidateSet('CheckDirectory', 'PlanDirectoryRepair', 'RepairDirectory', 'Capture', 'StopOriginal', 'StopReplacement', 'Resume', 'Restore')]
    [string]$Operation,
    [Parameter(Mandatory)][string]$InstallDir,
    [Parameter(Mandatory)][string]$StatePath,
    [string]$ExpectedRepairSummaryFile = ''
)
$ErrorActionPreference = 'Stop'
# Run only inbox Windows PowerShell modules in this elevated process.
$env:PSModulePath = "$PSHOME\Modules"
$helpers = [ordered]@{ TramoingHelper = 'tramoing-helper.exe'; TrafficMonitorHelper = 'tm-helper.exe' }
$trustedOwners = @('S-1-5-18', 'S-1-5-32-544', 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464')
# DELETE, WRITE_DAC, WRITE_OWNER and FILE_DELETE_CHILD let someone replace a
# protected descendant. At the install location also reject all write/create rights.
$replaceRights = 0xD0040
$writeRights = 0xD0156

function Assert-ProtectedPath([string]$Path, [bool]$CreateDirectory = $false, [bool]$AllowMissingLeaf = $false) {
    if ($Path -notmatch '^[A-Za-z]:\\' -or $Path.Substring(2).Contains(':') -or
        $Path.Contains('%') -or $Path.Contains('$(')) {
        throw "A local absolute filesystem path is required: $Path"
    }
    $full = [IO.Path]::GetFullPath($Path).TrimEnd('\')
    $root = [IO.Path]::GetPathRoot($Path)
    if ($full -ne $Path.TrimEnd('\') -or $full -match '[ .](?:\\|$)') {
        throw "A canonical filesystem path is required: $Path"
    }
    if ($full.Length -le $root.Length -or ([IO.DriveInfo]::new($root)).DriveType -ne 'Fixed') {
        throw "A directory on a fixed local volume is required: $Path"
    }
    $current = $root
    $parts = $full.Substring($root.Length).Split('\')
    for ($index = -1; $index -lt $parts.Count; $index++) {
        # Inspect each parent before following its child or creating a new one.
        try { $item = Get-Item -LiteralPath $current -Force }
        catch [System.Management.Automation.ItemNotFoundException] {
            if ($AllowMissingLeaf -and $index -eq $parts.Count-1) { return }
            if (-not $CreateDirectory) { throw }
            $item = [IO.Directory]::CreateDirectory($current)
        }
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "Reparse point in helper path: $current"
        }
        $acl = Get-Acl -LiteralPath $current
        if (-not $acl.AreAccessRulesCanonical -or
            $acl.GetOwner([Security.Principal.SecurityIdentifier]).Value -notin $trustedOwners -or
            $acl.GetSecurityDescriptorSddlForm('Access') -notmatch 'D:(?!NO_ACCESS_CONTROL)') {
            throw "Untrusted owner or ACL: $current"
        }
        $rules = $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])
        $mask = $(if ($index -eq $parts.Count-1) { $writeRights } else { $replaceRights })
        $mayCreate = $false
        foreach ($rule in $rules) {
            if ($rule.AccessControlType -ne 'Allow' -or $rule.IdentityReference.Value -in $trustedOwners) { continue }
            $rights = [int]$rule.FileSystemRights
            $appliesHere = -not ($rule.PropagationFlags -band [Security.AccessControl.PropagationFlags]::InheritOnly)
            if ($appliesHere -and ($rights -band $mask)) { throw "Unsafe write permission: $current" }
            if ($appliesHere -and ($rights -band 4)) { $mayCreate = $true }
            # Staged files and directories inherit this ACL. CREATOR OWNER resolves
            # to the elevated creator on new children under the protected parent.
            if ($index -eq $parts.Count-1 -and ($item -is [IO.DirectoryInfo]) -and
                $rule.InheritanceFlags -ne 'None' -and $rule.IdentityReference.Value -ne 'S-1-3-0' -and
                ($rights -band $writeRights)) { throw "Unsafe inheritable write permission: $current" }
        }
        if ($index+1 -lt $parts.Count) {
            $current = [IO.Path]::Combine($current, $parts[$index+1])
            if ($mayCreate -and -not (Test-Path -LiteralPath $current)) {
                throw "Unprotected location for a new installation: $current"
            }
        }
    }
}

function Get-TaskRecord($folder, [string]$name) {
    # Return one COM object without asking PowerShell to enumerate it.
    try { return ,($folder.GetTask($name)) }
    catch {
        # Windows PowerShell wraps COM HRESULTs in MethodInvocationException.
        if ($_.Exception.GetBaseException().HResult -eq -2147024894) { return $null }
        throw
    }
}

function Get-ProtectedTaskSecurity($task) {
    $sddl = $task.GetSecurityDescriptor(7)
    $security = [Security.AccessControl.RawSecurityDescriptor]::new($sddl)
    if ($security.Owner.Value -notin $trustedOwners -or $null -eq $security.DiscretionaryAcl) {
        throw "Untrusted task owner or DACL: $($task.Name)"
    }
    foreach ($ace in $security.DiscretionaryAcl) {
        if ($ace.AceType -like 'AccessAllowed*' -and $ace.SecurityIdentifier.Value -notin $trustedOwners -and
            ($ace.AccessMask -band (0x50000000 -bor $writeRights))) {
            throw "Task can be modified by an unprivileged principal: $($task.Name)"
        }
    }
    $sddl
}

function Assert-HelperAction($task, [string]$expected) {
    $actions = $task.Definition.Actions
    $action = $actions.Item(1)
    if ($action.Path.Contains('$(') -or $action.Path.Contains('%') -or
        $actions.Count -ne 1 -or $action.Type -ne 0 -or
        ($action.Path -ne $expected -and $action.Path -ne ('"' + $expected + '"')) -or $action.Arguments -or
        ($action.WorkingDirectory -and $action.WorkingDirectory -ne $InstallDir)) {
        throw "Unexpected action in scheduled task: $($task.Name)"
    }
    Assert-ProtectedPath $expected -AllowMissingLeaf $true
}

function Stop-TaskInstances($task) {
    if ($task -and $task.State -in 2,4) {
        $task.Stop(0)
        $deadline = [DateTime]::UtcNow.AddSeconds(10)
        while ($task.State -in 2,4) {
            if ([DateTime]::UtcNow -ge $deadline) { throw "Timed out stopping $($task.Name)" }
            Start-Sleep -Milliseconds 100
        }
    }
}

function Invoke-TaskTransaction($folder, [string]$Operation, [string]$InstallDir, [string]$StatePath) {
    if ($Operation -eq 'Capture') {
        [object[]]$saved = @(foreach ($name in $helpers.Keys) {
            $task = Get-TaskRecord $folder $name
            if (-not $task) { continue }
            Assert-HelperAction $task ([IO.Path]::Combine($InstallDir, $helpers[$name]))
            $principal = $task.Definition.Principal
            # Passwords cannot be recovered from Task Scheduler. Refuse to replace
            # a task with stored credentials before stopping or modifying anything.
            if ($principal.LogonType -notin 2,3,4,5) { throw "Cannot restore credentials for $name" }
            [pscustomobject]@{
                Name = $name; Xml = $task.Xml; Security = Get-ProtectedTaskSecurity $task
                Account = $(if ($principal.LogonType -eq 4) { $principal.GroupId } else { $principal.UserId })
                Logon = $principal.LogonType; Running = $task.State -in 2,4; Enabled = $task.Enabled
            }
        })
        [IO.File]::WriteAllText($StatePath, (ConvertTo-Json -InputObject @($saved) -Depth 4))
        return
    }
    # Windows PowerShell 5.1 emits a JSON array as one pipeline object. Assign
    # it directly before enumerating, so a single saved task stays addressable.
    $records = @{}
    $savedTasks = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($StatePath))
    foreach ($record in $savedTasks) { $records.Add($record.Name, $record) }
    foreach ($name in $helpers.Keys) {
        $previous = $records[$name]
        $task = Get-TaskRecord $folder $name
        if ($Operation -eq 'StopOriginal') {
            if ($previous -and $previous.Running) { Stop-TaskInstances $task }
            continue
        }
        if ($Operation -eq 'StopReplacement') {
            # --install only starts the current-name task. Legacy may already be gone.
            if ($name -eq 'TramoingHelper') { Stop-TaskInstances $task }
            if (-not $previous -and $task -and $name -eq 'TramoingHelper') { $folder.DeleteTask($name, 0) }
            continue
        }
        if (-not $previous) { continue }
        $expected = [IO.Path]::Combine($InstallDir, $helpers[$name])
        Assert-ProtectedPath $expected -AllowMissingLeaf $true
        if ($Operation -eq 'Restore' -and
            (-not $task -or $task.Xml -cne $previous.Xml -or $task.GetSecurityDescriptor(7) -cne $previous.Security)) {
            # CREATE_OR_UPDATE | DONT_ADD_PRINCIPAL_ACE | IGNORE_REGISTRATION_TRIGGERS
            $task = $folder.RegisterTask($name, $previous.Xml, 54, $previous.Account, $null, $previous.Logon, $previous.Security)
        }
        if (-not $task) { throw "Original task is missing: $name" }
        $null = Get-ProtectedTaskSecurity $task
        Assert-HelperAction $task $expected
        if ($task.Enabled -ne $previous.Enabled) { $task.Enabled = $previous.Enabled }
        if ($previous.Running -and $task.State -notin 2,4) {
            Assert-ProtectedPath $expected
            # A disabled task can still have an instance running when captured.
            if (-not $previous.Enabled) { $task.Enabled = $true }
            try { $null = $task.Run($null) }
            finally { if (-not $previous.Enabled) { $task.Enabled = $false } }
        }
    }
}
function Read-PermissionRepairConsentFile([string]$Path) {
    if (-not $Path) { throw 'The displayed permission-repair confirmation is required.' }
    # NSIS retains a write handle that shares READ only. Our reader must share
    # WRITE with that existing handle; no additional writer or deleter can open it.
    $stream = [IO.File]::Open($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite)
    try {
        if ($stream.Length -gt 4096) { throw 'Permission-repair confirmation is too large.' }
        $reader = [IO.StreamReader]::new($stream, [Text.Encoding]::Unicode, $true)
        try { $reader.ReadToEnd() } finally { $reader.Dispose() }
    } finally { $stream.Dispose() }
}

# Tests inject an isolated Scheduler folder into the function above. Normal
# installer calls always address the real product tasks in the root folder.
if ($MyInvocation.InvocationName -eq '.') { return }
if ($Operation -in 'PlanDirectoryRepair', 'RepairDirectory') {
    . (Join-Path $PSScriptRoot 'permission-repair.ps1')
    if ($Operation -eq 'PlanDirectoryRepair') {
        $summary = Invoke-InstallPermissionRepair $InstallDir $true
        # nsExec output follows the console code page. Use a Unicode file for
        # the actual consent text, including paths outside the system code page.
        [IO.File]::WriteAllText($StatePath, $summary, [Text.Encoding]::Unicode)
        Write-Output $summary
    } else {
        $expected = Read-PermissionRepairConsentFile $ExpectedRepairSummaryFile
        Invoke-InstallPermissionRepair $InstallDir $false $expected
    }
    return
}
Assert-ProtectedPath $InstallDir ($Operation -eq 'CheckDirectory')
if ($Operation -eq 'CheckDirectory') { return }
$service = New-Object -ComObject Schedule.Service
$service.Connect()
Invoke-TaskTransaction ($service.GetFolder('\')) $Operation $InstallDir $StatePath
