; Exercise the real directory decision flow without changing any ACL or product.
Unicode true
RequestExecutionLevel user
SilentInstall silent
!include "LogicLib.nsh"
!include "FileFunc.nsh"
!include "..\directory.nsh"
Name "Tramoing custom directory regression"
OutFile "${TEST_OUTPUT}"
Var TestCase
Var TestChecks
Var TestTrace

Function .onInit
  StrCpy $INSTDIR "$EXEDIR\custom apps & tools\安装目录"
  StrCpy $TestChecks 0
  StrCpy $TestTrace "start"
  ${GetParameters} $0
  ${GetOptions} $0 "/CASE=" $TestCase
  WriteINIStr "$EXEDIR\result.ini" "test" "original_directory" "$INSTDIR"
FunctionEnd

Function RecordDirectoryResult
  WriteINIStr "$EXEDIR\result.ini" "test" "trace" "$TestTrace"
  WriteINIStr "$EXEDIR\result.ini" "test" "directory" "$INSTDIR"
FunctionEnd

Function .onInstFailed
  StrCpy $TestTrace "$TestTrace|abort"
  Call RecordDirectoryResult
  WriteINIStr "$EXEDIR\result.ini" "test" "failed" "1"
  SetErrorLevel 1
  Quit
FunctionEnd

Function CheckInstallDirectory
  IntOp $TestChecks $TestChecks + 1
  ${If} $TestChecks == 1
    StrCpy $TestTrace "$TestTrace|check"
  ${Else}
    StrCpy $TestTrace "$TestTrace|recheck"
  ${EndIf}
  StrCpy $0 1
  ${If} $TestCase == "ready"
    StrCpy $0 0
  ${ElseIf} $TestChecks > 1
  ${AndIf} $TestCase != "recheck-failed"
    StrCpy $0 0
  ${EndIf}
FunctionEnd

Function DescribeInstallDirectoryRepair
  StrCpy $TestTrace "$TestTrace|describe"
  StrCpy $PermissionRepairSummary "Repair only the selected directory: $INSTDIR"
  StrCpy $0 0
  ${If} $TestCase == "unrepairable"
    StrCpy $0 1
  ${EndIf}
FunctionEnd

Function ConfirmInstallDirectoryRepair
  StrCpy $TestTrace "$TestTrace|confirm"
  WriteINIStr "$EXEDIR\result.ini" "test" "confirmation_summary" "$PermissionRepairSummary"
  StrCpy $0 1
  ${If} $TestCase == "declined"
    StrCpy $0 0
  ${EndIf}
FunctionEnd

Function RepairInstallDirectory
  StrCpy $TestTrace "$TestTrace|apply"
  StrCpy $0 0
  ${If} $TestCase == "repair-failed"
    StrCpy $0 1
  ${EndIf}
FunctionEnd

Section
  Call EnsureInstallDirectory
  StrCpy $TestTrace "$TestTrace|continue"
  Call RecordDirectoryResult
  WriteINIStr "$EXEDIR\result.ini" "test" "continued" "1"
SectionEnd
