; Preserve the selected installation path. Only an explicitly approved, supported
; permission repair may change access rules; the normal check remains mandatory.
!ifndef TRAMOING_DIRECTORY_INCLUDED
!define TRAMOING_DIRECTORY_INCLUDED
!include "LogicLib.nsh"

Var PermissionRepairSummary

Function EnsureInstallDirectory
  Call CheckInstallDirectory
  ${If} $0 == 0
    Return
  ${EndIf}
  Call DescribeInstallDirectoryRepair
  ${If} $0 != 0
    SetAutoClose false
    SetErrorLevel 1
    Abort "无法安全修复此安装目录的权限。安装位置和原文件保持不变，请查看详情。"
  ${EndIf}
  Call ConfirmInstallDirectoryRepair
  ${If} $0 != 1
    SetAutoClose false
    SetErrorLevel 1
    Abort "未授权修复目录权限，更新已取消。原安装位置和文件保持不变。"
  ${EndIf}
  Call RepairInstallDirectory
  ${If} $0 != 0
    SetAutoClose false
    SetErrorLevel 1
    Abort "目录权限修复未完成，原程序尚未替换。请查看详情及权限备份。"
  ${EndIf}
  Call CheckInstallDirectory
  ${If} $0 != 0
    SetAutoClose false
    SetErrorLevel 1
    Abort "目录权限复查未通过，原程序尚未替换。请查看详情及权限备份。"
  ${EndIf}
FunctionEnd
!endif
