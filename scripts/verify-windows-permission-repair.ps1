# Real filesystem ACL tests in a unique temporary tree. No installed application,
# scheduled task, registry key, shared ancestor or system permission is changed.
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\packaging\windows\permission-repair.ps1')
Initialize-PermissionRepairNative

function Assert([bool]$Condition, [string]$Message) { if (-not $Condition) { throw $Message } }
function Expect-Rejection([scriptblock]$Body, [string]$Message) {
    try { & $Body | Out-Null } catch { return }
    throw $Message
}
function Read-Security([string]$Path) {
    $handle = [Tramoing.PermissionRepairHandle]::new($Path, $false)
    try { $handle.ReadSecurity() } finally { $handle.Dispose() }
}

# Use an OS restricted token to verify ordinary Users' effective file access.
# Restriction is confined to one native call, always reverted before returning.
Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Security.Principal;
using Microsoft.Win32.SafeHandles;
namespace Tramoing {
    public static class PermissionRepairAccessTest {
        [StructLayout(LayoutKind.Sequential)] struct SidAndAttributes { public IntPtr Sid; public uint Attributes; }
        [DllImport("kernel32.dll")] static extern IntPtr GetCurrentProcess();
        [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr handle);
        [DllImport("advapi32.dll", SetLastError=true)] static extern bool OpenProcessToken(IntPtr process, uint access, out IntPtr token);
        [DllImport("advapi32.dll", SetLastError=true)] static extern bool CreateRestrictedToken(IntPtr existing, uint flags,
            uint disabledCount, IntPtr disabled, uint deletedCount, IntPtr deleted,
            uint restrictedCount, ref SidAndAttributes restricted, out IntPtr result);
        [DllImport("advapi32.dll", SetLastError=true)] static extern bool ImpersonateLoggedOnUser(IntPtr token);
        [DllImport("advapi32.dll", SetLastError=true)] static extern bool RevertToSelf();
        [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
        static extern SafeFileHandle CreateFileW(string path, uint access, uint share, IntPtr security, uint disposition, uint flags, IntPtr template);
        public static bool CanOpen(string path, uint access) {
            IntPtr original = IntPtr.Zero, restricted = IntPtr.Zero;
            var sid = new SecurityIdentifier("S-1-5-32-545");
            byte[] bytes = new byte[sid.BinaryLength]; sid.GetBinaryForm(bytes, 0);
            var pin = GCHandle.Alloc(bytes, GCHandleType.Pinned);
            bool impersonating = false;
            try {
                if (!OpenProcessToken(GetCurrentProcess(), 0x000A, out original)) throw new Win32Exception(Marshal.GetLastWin32Error());
                var attribute = new SidAndAttributes { Sid=pin.AddrOfPinnedObject(), Attributes=0 };
                if (!CreateRestrictedToken(original, 0, 0, IntPtr.Zero, 0, IntPtr.Zero, 1, ref attribute, out restricted))
                    throw new Win32Exception(Marshal.GetLastWin32Error());
                if (!ImpersonateLoggedOnUser(restricted)) throw new Win32Exception(Marshal.GetLastWin32Error());
                impersonating = true;
                using (var file = CreateFileW(path, access, 7, IntPtr.Zero, 3, 0x02200000, IntPtr.Zero)) {
                    if (!file.IsInvalid) return true;
                    int error = Marshal.GetLastWin32Error();
                    if (error == 5) return false;
                    throw new Win32Exception(error, path);
                }
            } finally {
                if (impersonating && !RevertToSelf()) Environment.FailFast("Cannot revert the test impersonation token.");
                if (restricted != IntPtr.Zero) CloseHandle(restricted);
                if (original != IntPtr.Zero) CloseHandle(original);
                pin.Free();
            }
        }
    }
}
'@

$testRoot = Join-Path ([IO.Path]::GetTempPath()) ('Tramoing-permission-test-' + [guid]::NewGuid().ToString('N'))
$null = [IO.Directory]::CreateDirectory($testRoot)
$currentSid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
# Only isolated low-level fixture calls trust this unprivileged test owner. The
# product command-line entry point always uses the fixed administrative SID list.
$fixtureTrusted = @($script:PermissionRepairTrustedSids) + $currentSid
$plan = @()
try {
    $rootAcl = [Security.AccessControl.DirectorySecurity]::new()
    $rootAcl.SetSecurityDescriptorSddlForm("O:${currentSid}G:${currentSid}D:P(A;OICI;FA;;;${currentSid})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;GRGX;;;BU)")
    Set-Acl -LiteralPath $testRoot -AclObject $rootAcl
    $shared = Join-Path $testRoot 'shared'
    $null = [IO.Directory]::CreateDirectory($shared)
    $fixtureAcl = [Security.AccessControl.DirectorySecurity]::new()
    $fixtureAcl.SetSecurityDescriptorSddlForm("O:${currentSid}G:${currentSid}D:P(A;OICI;FA;;;${currentSid})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1301bf;;;BU)")
    Set-Acl -LiteralPath $shared -AclObject $fixtureAcl
    $app = Join-Path $shared 'Tramoing'
    $sensors = Join-Path $app 'sensors'
    $sibling = Join-Path $shared 'another-application'
    $null = [IO.Directory]::CreateDirectory($sensors)
    $null = [IO.Directory]::CreateDirectory($sibling)
    $appFile = Join-Path $sensors 'worker.dll'
    $siblingFile = Join-Path $sibling 'other.dll'
    [IO.File]::WriteAllText($appFile, 'fixture')
    [IO.File]::WriteAllText($siblingFile, 'unrelated fixture')
    $paths = @($testRoot, $shared, $app, $sensors, $appFile)
    $original = @{}
    foreach ($path in $paths) { $original[$path] = Read-Security $path }
    $siblingBefore = Read-Security $sibling
    $siblingFileBefore = Read-Security $siblingFile
    Assert ([Tramoing.PermissionRepairAccessTest]::CanOpen($appFile, 2)) 'Fixture must initially permit ordinary writes.'
    Assert ([Tramoing.PermissionRepairAccessTest]::CanOpen($siblingFile, 2)) 'Sibling must initially permit ordinary writes.'

    # Include a generic inherit-only template and the no-propagation flag.
    foreach ($flags in @('OICI', 'OICINP', 'OICIIO', 'CI', 'OI')) {
        $sddl = "O:BAG:BAD:P(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;${flags};GWGXSD;;;BU)"
        $after = ConvertTo-RepairedSecurity $sddl $true $true
        $old = [Security.AccessControl.RawSecurityDescriptor]::new($sddl)
        $new = [Security.AccessControl.RawSecurityDescriptor]::new($after)
        $template = @($new.DiscretionaryAcl | Where-Object { $_.SecurityIdentifier.Value -eq 'S-1-5-32-545' -and ([int]$_.AceFlags -band 3) })
        Assert ($template.Count -eq 1) "Missing exact child template for $flags."
        Assert ($template[0].AccessMask -eq $old.DiscretionaryAcl[2].AccessMask) "Child permissions changed for $flags."
        Assert (([int]$template[0].AceFlags -band 7) -eq ([int]$old.DiscretionaryAcl[2].AceFlags -band 7)) "OI/CI/NP changed for $flags."
        Assert (([int]$template[0].AceFlags -band 8) -ne 0) "Child template also applies to ancestor for $flags."
        $leaf = [Security.AccessControl.RawSecurityDescriptor]::new((ConvertTo-RepairedSecurity $sddl $true $false))
        foreach ($ace in $leaf.DiscretionaryAcl) {
            if ($ace.SecurityIdentifier.Value -eq 'S-1-5-32-545') {
                Assert (((Expand-RepairAccessMask $ace.AccessMask) -band 0xD0156) -eq 0) 'Generic write permissions escaped leaf repair.'
            }
        }
    }
    Expect-Rejection { ConvertTo-RepairedSecurity 'O:BAG:BAD:P(D;OICI;WD;;;BU)(A;OICI;FA;;;BA)' $true $true } 'DENY ACL should require manual review.'
    Expect-Rejection { ConvertTo-RepairedSecurity "O:${currentSid}G:BAD:P(A;;FA;;;BA)" $true $false } 'Product must reject a non-administrative owner.'
    Expect-Rejection { ConvertTo-RepairedSecurity "O:BAG:BAD:P(A;OICI;GRGX;;;BU)(A;OICI;FA;;;${currentSid})" $true $false } 'Repair would remove the only writer and lock out the installer.'
    Assert-PermissionRepairConsent 'same scope' "same scope`r`n"
    Expect-Rejection { Assert-PermissionRepairConsent 'different ancestor' 'original ancestor' } 'Changed scope was accepted.'
    Expect-Rejection { Assert-PermissionRepairConsent 'scope' '' } 'Missing permission consent was accepted.'

    foreach ($path in $paths) { $plan += New-PermissionRepairEntry $path ($path -in $testRoot, $shared) $false $fixtureTrusted }
    Enable-PermissionRepairWrites $plan
    Assert (-not $plan[0].Handle.Writable) 'An unchanged ancestor requested WRITE_DAC.'
    $backup = Join-Path $testRoot 'permissions.json'
    Invoke-PermissionRepairPlan $plan $backup
    Assert ((Read-Security $sibling) -eq $siblingBefore) 'Sibling directory ACL changed.'
    Assert ((Read-Security $siblingFile) -eq $siblingFileBefore) 'Sibling file ACL changed.'
    Assert ([Tramoing.PermissionRepairAccessTest]::CanOpen($siblingFile, 2)) 'Sibling ordinary write access changed.'
    Assert ([Tramoing.PermissionRepairAccessTest]::CanOpen($appFile, 1)) 'Product ordinary read access was lost.'
    Assert (-not [Tramoing.PermissionRepairAccessTest]::CanOpen($appFile, 2)) 'Product still permits ordinary writes.'
    Assert (-not [Tramoing.PermissionRepairAccessTest]::CanOpen($shared, 0x10000)) 'Shared ancestor still permits ordinary DELETE/rename.'
    Assert ([Tramoing.PermissionRepairAccessTest]::CanOpen($shared, 4)) 'Shared ancestor no longer permits creating unrelated application directories.'
    $newFile = Join-Path $sensors 'new-worker.dll'
    [IO.File]::WriteAllText($newFile, 'new fixture')
    Assert (-not [Tramoing.PermissionRepairAccessTest]::CanOpen($newFile, 2)) 'Future product files inherit ordinary write permission.'
    Expect-Rejection { Assert-PermissionRepairTree $plan $app } 'A new file inserted after planning was ignored.'
    [IO.File]::Delete($newFile)
    Assert-PermissionRepairTree $plan $app
    foreach ($entry in $plan) {
        $now = $entry.Handle.ReadSecurity()
        Assert ((ConvertTo-RepairedSecurity $now $entry.Directory $entry.Ancestor $fixtureTrusted) -eq $now) 'Repair is not idempotent.'
    }
    Write-Output 'PASS scoped repair, sibling ACL/effective access, generic inheritance, future files and idempotence'

    # Restore the fixture, then force a failure after a real write and during
    # final validation. Both must restore every original product descriptor.
    foreach ($entry in $plan) { if ($entry.Handle.Writable) { $entry.Handle.WriteDacl($entry.Before) } }
    foreach ($failureAt in @('write', 'validation')) {
        $afterWrite = if ($failureAt -eq 'write') { { param($entry) if (-not $entry.Ancestor) { throw 'injected write failure' } } } else { $null }
        $validate = if ($failureAt -eq 'validation') { { throw 'injected validation failure' } } else { $null }
        Expect-Rejection { Invoke-PermissionRepairPlan $plan $backup -AfterWrite $afterWrite -Validate $validate } 'Injected failure was ignored.'
        foreach ($path in $paths) { Assert ((Read-Security $path) -eq $original[$path]) "Rollback did not restore $path." }
        Assert ((Read-Security $siblingFile) -eq $siblingFileBefore) 'Rollback changed sibling permissions.'
        Assert ((ConvertFrom-Json ([IO.File]::ReadAllText($backup))).Status -eq 'rolled-back') 'Rollback status was not recorded.'
    }
    Write-Output 'PASS failed write and final-validation rollback with retained ACL backup'
    Close-PermissionRepairPlan $plan
    $plan = @()

    $link = Join-Path $testRoot 'linked-worker.dll'
    $null = New-Item -ItemType HardLink -Path $link -Target $appFile
    Expect-Rejection { New-PermissionRepairEntry $appFile $false $false $fixtureTrusted } 'Hard-linked payload was accepted.'
    Remove-Item -LiteralPath $link
    $junction = Join-Path $testRoot 'junction'
    $null = New-Item -ItemType Junction -Path $junction -Target $sensors
    try { Expect-Rejection { New-PermissionRepairEntry $junction $false $false $fixtureTrusted } 'Reparse point was accepted.' }
    finally { [IO.Directory]::Delete($junction) }
    Write-Output 'PASS hardlink and reparse-point rejection'
} finally {
    Close-PermissionRepairPlan $plan
    # The only recursive cleanup target is this freshly-created, resolved fixture.
    $resolved = [IO.Path]::GetFullPath($testRoot)
    $tempRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\') + '\'
    if (-not $resolved.StartsWith($tempRoot, [StringComparison]::OrdinalIgnoreCase) -or
        [IO.Path]::GetFileName($resolved) -notlike 'Tramoing-permission-test-*') { throw 'Unsafe test cleanup path.' }
    Remove-Item -LiteralPath $resolved -Recurse -Force
}
