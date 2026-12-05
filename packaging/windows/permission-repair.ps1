# Scoped repair for an existing installation. The command-line entry point lives
# in transaction-tasks.ps1; ordinary callers cannot supply trusted principals.
$script:PermissionRepairTrustedSids = @('S-1-5-18', 'S-1-5-32-544', 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464')

function Initialize-PermissionRepairNative {
    if ('Tramoing.PermissionRepairHandle' -as [type]) { return }
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Security.AccessControl;
using Microsoft.Win32.SafeHandles;
namespace Tramoing {
    public sealed class PermissionRepairHandle : IDisposable {
        [StructLayout(LayoutKind.Sequential)] struct FileInformation {
            public uint Attributes;
            public System.Runtime.InteropServices.ComTypes.FILETIME Creation, Access, Write;
            public uint Volume, SizeHigh, SizeLow, Links, IndexHigh, IndexLow;
        }
        [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
        static extern SafeFileHandle CreateFileW(string name, uint access, uint share,
            IntPtr security, uint disposition, uint flags, IntPtr template);
        [DllImport("kernel32.dll", SetLastError=true)]
        static extern bool GetFileInformationByHandle(SafeFileHandle handle, out FileInformation info);
        [DllImport("advapi32.dll")]
        static extern uint GetSecurityInfo(SafeFileHandle handle, int type, uint flags,
            out IntPtr owner, out IntPtr group, out IntPtr dacl, out IntPtr sacl, out IntPtr descriptor);
        [DllImport("advapi32.dll")]
        static extern uint GetSecurityDescriptorLength(IntPtr descriptor);
        [DllImport("advapi32.dll", SetLastError=true)]
        static extern bool GetSecurityDescriptorDacl(IntPtr descriptor, out bool present,
            out IntPtr dacl, out bool defaulted);
        [DllImport("advapi32.dll")]
        static extern uint SetSecurityInfo(SafeFileHandle handle, int type, uint flags,
            IntPtr owner, IntPtr group, IntPtr dacl, IntPtr sacl);
        [DllImport("kernel32.dll")] static extern IntPtr LocalFree(IntPtr memory);
        readonly SafeFileHandle handle;
        public readonly string Path;
        public readonly bool Directory;
        public readonly bool Writable;
        public readonly string Identity;
        public PermissionRepairHandle(string path, bool writable) {
            Path = path;
            Writable = writable;
            // READ_CONTROL, FILE_READ_ATTRIBUTES and (only for apply) WRITE_DAC.
            // Never share DELETE; open the object itself, including reparse points.
            handle = CreateFileW(path, 0x20080u | (writable ? 0x40000u : 0), 3,
                IntPtr.Zero, 3, 0x02200000, IntPtr.Zero);
            if (handle.IsInvalid) { var error = Marshal.GetLastWin32Error(); handle.Dispose(); throw new Win32Exception(error, path); }
            try {
                FileInformation info;
                if (!GetFileInformationByHandle(handle, out info)) throw new Win32Exception(Marshal.GetLastWin32Error(), path);
                if ((info.Attributes & 0x400) != 0) throw new InvalidOperationException("Reparse point: " + path);
                Directory = (info.Attributes & 0x10) != 0;
                if (!Directory && info.Links != 1) throw new InvalidOperationException("Hard-linked file: " + path);
                Identity = info.Volume.ToString("X8") + ":" + info.IndexHigh.ToString("X8") + info.IndexLow.ToString("X8");
            } catch { handle.Dispose(); throw; }
        }
        public string ReadSecurity() {
            IntPtr owner, group, dacl, sacl, descriptor;
            uint error = GetSecurityInfo(handle, 1, 7, out owner, out group, out dacl, out sacl, out descriptor);
            if (error != 0) throw new Win32Exception((int)error, Path);
            try {
                byte[] bytes = new byte[GetSecurityDescriptorLength(descriptor)];
                Marshal.Copy(descriptor, bytes, 0, bytes.Length);
                return new RawSecurityDescriptor(bytes, 0).GetSddlForm(AccessControlSections.Owner | AccessControlSections.Group | AccessControlSections.Access);
            } finally { LocalFree(descriptor); }
        }
        public void VerifyObject() {
            FileInformation info;
            if (!GetFileInformationByHandle(handle, out info)) throw new Win32Exception(Marshal.GetLastWin32Error(), Path);
            if ((info.Attributes & 0x400) != 0 || (!Directory && info.Links != 1))
                throw new InvalidOperationException("Reparse point or hardlink appeared during repair: " + Path);
        }
        public void WriteDacl(string sddl) {
            VerifyObject();
            var security = new RawSecurityDescriptor(sddl);
            byte[] bytes = new byte[security.BinaryLength];
            security.GetBinaryForm(bytes, 0);
            var pinned = GCHandle.Alloc(bytes, GCHandleType.Pinned);
            try {
                bool present, defaulted; IntPtr dacl;
                if (!GetSecurityDescriptorDacl(pinned.AddrOfPinnedObject(), out present, out dacl, out defaulted) || !present || dacl == IntPtr.Zero)
                    throw new InvalidOperationException("A non-null DACL is required: " + Path);
                uint protection = (security.ControlFlags & ControlFlags.DiscretionaryAclProtected) != 0 ? 0x80000000u : 0x20000000u;
                uint error = SetSecurityInfo(handle, 1, 4u | protection, IntPtr.Zero, IntPtr.Zero, dacl, IntPtr.Zero);
                if (error != 0) throw new Win32Exception((int)error, Path);
            } finally { pinned.Free(); }
        }
        public void Dispose() { handle.Dispose(); }
    }
}
'@
}

function Expand-RepairAccessMask([int]$Mask) {
    # Generic permissions occur in inherit-only Windows ACL templates.
    [long]$bits = [long]$Mask -band 0xFFFFFFFFL
    [long]$result = $bits -band 0x0FFFFFFFL
    if ($bits -band 0x10000000L) { $result = $result -bor 0x1F01FF }
    if ($bits -band 0x40000000L) { $result = $result -bor 0x120116 }
    if ($bits -band 0x80000000L) { $result = $result -bor 0x120089 }
    if ($bits -band 0x20000000L) { $result = $result -bor 0x1200A0 }
    [int]$result
}

function Copy-RepairAce($Ace, [int]$Flags, [int]$Mask) {
    [Security.AccessControl.CommonAce]::new(
        [Security.AccessControl.AceFlags]$Flags, $Ace.AceQualifier, $Mask,
        $Ace.SecurityIdentifier, $false, $null)
}

function Assert-RepairAdministratorAccess($Raw, [bool]$Directory) {
    foreach ($sid in @('S-1-5-18', 'S-1-5-32-544')) {
        $current = 0
        $children = 0
        foreach ($ace in $Raw.DiscretionaryAcl) {
            if ($ace.AceType -ne [Security.AccessControl.AceType]::AccessAllowed -or $ace.SecurityIdentifier.Value -ne $sid) { continue }
            $rights = Expand-RepairAccessMask $ace.AccessMask
            if (-not ([int]$ace.AceFlags -band 8)) { $current = $current -bor $rights }
            if (([int]$ace.AceFlags -band 3) -eq 3 -and -not ([int]$ace.AceFlags -band 4)) {
                $children = $children -bor $rights
            }
        }
        if (($current -band 0x1F01FF) -ne 0x1F01FF -or
            ($Directory -and ($children -band 0x1F01FF) -ne 0x1F01FF)) {
            throw 'Automatic repair requires existing Administrators and SYSTEM full-control permissions, including inheritance on product directories.'
        }
    }
}

function ConvertTo-RepairedSecurity {
    param([string]$Sddl, [bool]$Directory, [bool]$Ancestor,
        [string[]]$TrustedSids = $script:PermissionRepairTrustedSids)
    $raw = [Security.AccessControl.RawSecurityDescriptor]::new($Sddl)
    if ($null -eq $raw.Owner -or $raw.Owner.Value -notin $TrustedSids) {
        throw 'Owner is not SYSTEM, Administrators or TrustedInstaller; automatic ownership changes are not supported.'
    }
    if ($null -eq $raw.DiscretionaryAcl) { throw 'A null DACL cannot be repaired automatically.' }
    $checked = if ($Directory) { [Security.AccessControl.DirectorySecurity]::new() } else { [Security.AccessControl.FileSecurity]::new() }
    $checked.SetSecurityDescriptorSddlForm($Sddl)
    if (-not $checked.AreAccessRulesCanonical) { throw 'A non-canonical DACL cannot be repaired automatically.' }
    $newAces = [Collections.Generic.List[Security.AccessControl.GenericAce]]::new()
    $changed = $false
    $mask = if ($Ancestor) { 0xD0040 } else { 0xD0156 }
    foreach ($ace in $raw.DiscretionaryAcl) {
        if ($ace -isnot [Security.AccessControl.CommonAce] -or $ace.IsCallback -or
            $ace.AceType -notin [Security.AccessControl.AceType]::AccessAllowed, [Security.AccessControl.AceType]::AccessDenied) {
            throw 'Conditional or object-specific ACL entries cannot be repaired automatically.'
        }
        # Converting inherited DENY entries into explicit entries can reorder
        # access decisions, including inheritance received by unrelated siblings.
        if ($ace.AceType -eq [Security.AccessControl.AceType]::AccessDenied) {
            throw 'Directories or files with DENY entries require manual permission review.'
        }
        $flags = [int]$ace.AceFlags -band (-bnot [int][Security.AccessControl.AceFlags]::Inherited)
        $trusted = $ace.SecurityIdentifier.Value -in $TrustedSids
        $appliesHere = -not ($flags -band [int][Security.AccessControl.AceFlags]::InheritOnly)
        $rights = Expand-RepairAccessMask $ace.AccessMask
        if ($trusted -or ($Ancestor -and -not $appliesHere) -or -not ($rights -band $mask)) {
            $newAces.Add((Copy-RepairAce $ace $flags $ace.AccessMask))
            continue
        }
        $changed = $true
        if ($Ancestor -and ($flags -band 3)) {
            # Preserve OI/CI and NP exactly. Only this object's effective rights
            # change; other applications receive the original inheritance template.
            $newAces.Add((Copy-RepairAce $ace ($flags -bor 8) $ace.AccessMask))
        }
        $safe = $rights -band (-bnot $mask)
        if ($safe -ne 0) {
            $safeFlags = if ($Ancestor) { 0 } else { $flags }
            $newAces.Add((Copy-RepairAce $ace $safeFlags $safe))
        }
    }
    if (-not $changed) {
        if (-not $Ancestor) { Assert-RepairAdministratorAccess $raw $Directory }
        return $Sddl
    }
    $acl = [Security.AccessControl.RawAcl]::new($raw.DiscretionaryAcl.Revision, $newAces.Count)
    foreach ($ace in $newAces) { $acl.InsertAce($acl.Count, $ace) }
    $raw.DiscretionaryAcl = $acl
    $raw.SetFlags($raw.ControlFlags -bor [Security.AccessControl.ControlFlags]::DiscretionaryAclProtected)
    Assert-RepairAdministratorAccess $raw $Directory
    $result = $raw.GetSddlForm([Security.AccessControl.AccessControlSections]::Owner -bor
        [Security.AccessControl.AccessControlSections]::Group -bor [Security.AccessControl.AccessControlSections]::Access)
    $checked.SetSecurityDescriptorSddlForm($result)
    if (-not $checked.AreAccessRulesCanonical) { throw 'The repaired DACL would not be canonical.' }
    $result
}

function New-PermissionRepairEntry {
    param([string]$Path, [bool]$Ancestor, [bool]$Writable,
        [string[]]$TrustedSids = $script:PermissionRepairTrustedSids)
    $handle = [Tramoing.PermissionRepairHandle]::new($Path, $Writable)
    try {
        $before = $handle.ReadSecurity()
        $after = ConvertTo-RepairedSecurity $before $handle.Directory $Ancestor $TrustedSids
        [pscustomobject]@{ Path=$Path; Ancestor=$Ancestor; Directory=$handle.Directory;
            Identity=$handle.Identity; Before=$before; After=$after; Handle=$handle }
    } catch { $handle.Dispose(); throw }
}

function Close-PermissionRepairPlan($Plan) {
    foreach ($entry in $Plan) { $entry.Handle.Dispose() }
}

function Enable-PermissionRepairWrites($Plan) {
    $changed = @($Plan | Where-Object { $_.Before -ne $_.After } | ForEach-Object Path)
    foreach ($entry in $Plan) {
        $affected = $false
        foreach ($path in $changed) {
            if ($entry.Path -eq $path -or $entry.Path.StartsWith($path.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) {
                $affected = $true; break
            }
        }
        if (-not $affected) { continue }
        # Keep the original read handle until the writable handle is verified.
        # Unchanged system ancestors never need WRITE_DAC, even during rollback.
        $writable = [Tramoing.PermissionRepairHandle]::new($entry.Path, $true)
        try {
            if ($writable.Identity -ne $entry.Identity -or $writable.ReadSecurity() -cne $entry.Before) {
                throw "Installation permissions changed during repair planning: $($entry.Path)"
            }
        } catch { $writable.Dispose(); throw }
        $entry.Handle.Dispose()
        $entry.Handle = $writable
    }
}

function Test-RepairSharedSystemPath([string]$Path) {
    $profileRoot = if ($env:USERPROFILE) { [IO.Directory]::GetParent($env:USERPROFILE).FullName } else { $null }
    foreach ($protected in @($env:WINDIR, $env:ProgramData, $env:USERPROFILE, $profileRoot,
        $env:PUBLIC, $env:APPDATA, $env:LOCALAPPDATA, $env:ProgramFiles,
        ${env:ProgramFiles(x86)}, $env:ProgramW6432)) {
        if ($protected -and $Path.TrimEnd('\') -eq $protected.TrimEnd('\')) { return $true }
    }
    $false
}

function New-PermissionRepairPlan([string]$InstallDirectory, [bool]$Writable = $false) {
    Initialize-PermissionRepairNative
    if ($InstallDirectory -notmatch '^[A-Za-z]:\\' -or $InstallDirectory.Substring(2).Contains(':') -or
        $InstallDirectory.Contains('%') -or $InstallDirectory.Contains('$(')) {
        throw 'A local absolute filesystem path is required.'
    }
    $full = [IO.Path]::GetFullPath($InstallDirectory).TrimEnd('\')
    $root = [IO.Path]::GetPathRoot($full)
    if ($full -ne $InstallDirectory.TrimEnd('\') -or $full -match '[ .](?:\\|$)' -or
        $full.Length -le $root.Length -or ([IO.DriveInfo]::new($root)).DriveType -ne 'Fixed') {
        throw 'A canonical installation directory on a fixed local volume is required.'
    }
    if (-not [IO.Directory]::Exists($full)) {
        throw 'Automatic repair requires an existing installation directory. Choose an existing protected directory or Program Files for a new installation.'
    }
    if (Test-RepairSharedSystemPath $full) {
        throw 'Automatic repair will not change a shared system or profile directory as the installation tree.'
    }
    $profileRoot = if ($env:USERPROFILE) { [IO.Directory]::GetParent($env:USERPROFILE).FullName } else { $null }
    foreach ($protectedTree in @($env:WINDIR, $profileRoot)) {
        if ($protectedTree -and $full.StartsWith($protectedTree.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) {
            throw 'Automatic permission repair is not supported inside Windows or user-profile directories.'
        }
    }
    # The product files establish the requested tree's scope. No general ACL editor.
    if (-not [IO.File]::Exists((Join-Path $full 'tramoing.exe')) -or
        -not [IO.File]::Exists((Join-Path $full 'tramoing-helper.exe'))) {
        throw 'Both installed Tramoing executables are required for automatic repair.'
    }
    $entries = [Collections.Generic.List[object]]::new()
    try {
        # Lock every ancestor before traversing it. Do not enumerate sibling trees.
        $ancestors = [Collections.Generic.List[string]]::new()
        $parent = [IO.Directory]::GetParent($full)
        while ($parent) { $ancestors.Add($parent.FullName); $parent = $parent.Parent }
        $ancestors.Reverse()
        foreach ($path in $ancestors) {
            $entry = New-PermissionRepairEntry $path $true $false
            $entries.Add($entry)
            if ($entry.Before -ne $entry.After -and
                ($path.TrimEnd('\') -eq $root.TrimEnd('\') -or (Test-RepairSharedSystemPath $path))) {
                throw "Automatic repair will not change shared system-directory permissions: $path"
            }
        }
        $queue = [Collections.Generic.Queue[string]]::new()
        $queue.Enqueue($full)
        while ($queue.Count) {
            $path = $queue.Dequeue()
            $entry = New-PermissionRepairEntry $path $false $false
            $entries.Add($entry)
            if ($entry.Directory) {
                foreach ($child in [IO.Directory]::EnumerateFileSystemEntries($path)) { $queue.Enqueue($child) }
            }
            if ($entries.Count -gt 4096) { throw 'Installation contains too many entries for automatic permission repair.' }
        }
        if ($Writable) { Enable-PermissionRepairWrites $entries }
        $entries.ToArray()
    } catch { Close-PermissionRepairPlan $entries; throw }
}

function Get-PermissionRepairSummary($Plan, [string]$InstallDirectory) {
    $changed = @($Plan | Where-Object { $_.Before -ne $_.After })
    if (-not $changed.Count) { throw 'No supported permission repair was identified; inspect the installation error.' }
    $ancestors = @($changed | Where-Object Ancestor | ForEach-Object Path)
    $inside = @($changed | Where-Object { -not $_.Ancestor })
    $summary = '上级目录（仅目录自身）：' + $(if ($ancestors.Count) { $ancestors -join '、' } else { '无' }) +
        "`r`n程序目录：$InstallDirectory`r`n需保护的程序文件及目录：$($inside.Count) 项`r`n保留安装位置及其他软件继承的权限。"
    if ($summary.Length -gt 600) { throw 'Repair scope is too long to display safely; manual permission review is required.' }
    $summary
}

function Assert-PermissionRepairTree($Plan, [string]$InstallDirectory) {
    $expected = @{}
    foreach ($entry in $Plan) {
        $entry.Handle.VerifyObject()
        if (-not $entry.Ancestor) { $expected.Add($entry.Path, $entry) }
    }
    $queue = [Collections.Generic.Queue[string]]::new()
    $queue.Enqueue($InstallDirectory.TrimEnd('\'))
    $seen = 0
    while ($queue.Count) {
        $path = $queue.Dequeue()
        if (-not $expected.ContainsKey($path)) { throw "Installation contents changed during permission repair: $path" }
        $entry = $expected[$path]
        $seen++
        if ($entry.Directory) {
            foreach ($child in [IO.Directory]::EnumerateFileSystemEntries($path)) { $queue.Enqueue($child) }
        }
    }
    if ($seen -ne $expected.Count) { throw 'Installation contents changed during permission repair.' }
}

function Save-PermissionRepairBackup($Plan, [string]$Path, [string]$Status) {
    $record = [ordered]@{ Version=1; Status=$Status; Entries=@($Plan | ForEach-Object {
        [ordered]@{ Path=$_.Path; Identity=$_.Identity; Before=$_.Before; After=$_.After }
    }) }
    # Never truncate the only recovery copy while updating its status.
    $temporary = $Path + '.' + [guid]::NewGuid().ToString('N') + '.tmp'
    $file = [IO.File]::Open($temporary, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
    try {
        $writer = [IO.StreamWriter]::new($file, [Text.UTF8Encoding]::new($true))
        $writer.Write((ConvertTo-Json -InputObject $record -Depth 5))
        $writer.Flush()
        $file.Flush($true)
    } finally { $file.Dispose() }
    if ([IO.File]::Exists($Path)) { [IO.File]::Replace($temporary, $Path, ($Path + '.previous')) }
    else { [IO.File]::Move($temporary, $Path) }
}

function Assert-PermissionRepairConsent([string]$Actual, [string]$Expected) {
    if (-not $Expected -or $Actual.Trim() -cne $Expected.Trim()) {
        throw '权限修复范围已改变或尚未确认，请重新运行安装程序后确认。'
    }
}

function Invoke-PermissionRepairPlan {
    param($Plan, [string]$BackupPath, [scriptblock]$AfterWrite, [scriptblock]$Validate)
    Save-PermissionRepairBackup $Plan $BackupPath 'prepared'
    $attempted = [Collections.Generic.List[string]]::new()
    try {
        foreach ($entry in $Plan) {
            if ($entry.Before -eq $entry.After) { continue }
            $attempted.Add($entry.Path)
            $entry.Handle.WriteDacl($entry.After)
            if ($AfterWrite) { & $AfterWrite $entry }
        }
        if ($Validate) { & $Validate }
        Save-PermissionRepairBackup $Plan $BackupPath 'applied'
    } catch {
        $failure = $_
        $rollbackErrors = [Collections.Generic.List[string]]::new()
        # A changed parent can propagate to children before their individual write.
        # Restore parents first, then every captured child, including unchanged ones.
        foreach ($entry in $Plan) {
            $affected = $false
            foreach ($path in $attempted) {
                if ($entry.Path -eq $path -or $entry.Path.StartsWith($path.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) {
                    $affected = $true; break
                }
            }
            if (-not $affected) { continue }
            try { $entry.Handle.WriteDacl($entry.Before) }
            catch { $rollbackErrors.Add($_.Exception.Message) }
        }
        try { Save-PermissionRepairBackup $Plan $BackupPath $(if ($rollbackErrors.Count) { 'rollback-incomplete' } else { 'rolled-back' }) } catch {}
        if ($rollbackErrors.Count) {
            throw "Permission repair failed: $($failure.Exception.Message). Restore is incomplete: $($rollbackErrors -join '; '). Backup: $BackupPath"
        }
        throw "Permission repair failed and previous permissions were restored: $($failure.Exception.Message). Backup: $BackupPath"
    }
}

function Invoke-InstallPermissionRepair([string]$InstallDirectory, [bool]$Preview, [string]$ExpectedSummary = '') {
    $plan = @(New-PermissionRepairPlan $InstallDirectory (-not $Preview))
    try {
        $summary = Get-PermissionRepairSummary $plan $InstallDirectory
        if ($Preview) { Write-Output $summary; return }
        Assert-PermissionRepairConsent $summary $ExpectedSummary
        $programs = if ($env:ProgramW6432) { $env:ProgramW6432 } else { $env:ProgramFiles }
        Assert-ProtectedPath $programs
        $backupDirectory = Join-Path $programs ('Tramoing-permission-backup-' + [guid]::NewGuid().ToString('N'))
        $null = [IO.Directory]::CreateDirectory($backupDirectory)
        Assert-ProtectedPath $backupDirectory
        $backupPath = Join-Path $backupDirectory 'permissions.json'
        Invoke-PermissionRepairPlan $plan $backupPath -Validate {
            Assert-PermissionRepairTree $plan $InstallDirectory
            Assert-ProtectedPath $InstallDirectory
            foreach ($name in @('tramoing.exe', 'tramoing-helper.exe')) {
                Assert-ProtectedPath (Join-Path $InstallDirectory $name)
            }
        }
        Write-Output "Installation permissions repaired. Backup: $backupPath"
    } finally { Close-PermissionRepairPlan $plan }
}
