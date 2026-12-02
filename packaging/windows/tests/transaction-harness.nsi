; No elevation, tasks, registry entries, or real application processes.
Unicode true
RequestExecutionLevel user
SilentInstall silent
!include "LogicLib.nsh"
!include "FileFunc.nsh"
!define APP_EXE "tramoing.exe"
!define HELPER_EXE "tramoing-helper.exe"
!include "..\legacy.nsh"
!include "..\transaction.nsh"
Name "Tramoing payload transaction regression"
OutFile "${TEST_OUTPUT}"
Var TestCase
Var TestPreviousHelper
Var TestBlockHandle

Function .onInit
  StrCpy $INSTDIR "$EXEDIR\app"
  ${GetParameters} $0
  ${GetOptions} $0 "/CASE=" $TestCase
FunctionEnd

Function RecordTransactionResult
  WriteINIStr "$EXEDIR\result.ini" "test" "backup" "$TxnDir"
  WriteINIStr "$EXEDIR\result.ini" "test" "rollback_failed" "$TxnRollbackFailed"
FunctionEnd

Function .onInstFailed
  Call RollbackInstallTransaction
  Call RecordTransactionResult
  WriteINIStr "$EXEDIR\result.ini" "test" "failed" "1"
  SetErrorLevel 1
  Quit
FunctionEnd

Function .onGUIEnd
  Call RollbackInstallTransaction
FunctionEnd

Function StopChangedTransactionHelper
  ${If} $TxnHelperAttempted == 1
    WriteINIStr "$EXEDIR\result.ini" "test" "stopped_new_helper" "1"
  ${EndIf}
FunctionEnd

Function RestoreTransactionHelper
  ${If} $TxnHelperStopped == 1
  ${AndIf} $TestPreviousHelper != ""
    WriteINIStr "$EXEDIR\result.ini" "test" "restored_helper" "1"
  ${EndIf}
FunctionEnd

Section
  Call BeginInstallTransaction
  ClearErrors
  File /oname=tramoing.exe "${TEST_PAYLOAD}\main.txt"
  File /oname=tramoing-helper.exe "${TEST_PAYLOAD}\helper.txt"
  File /oname=LICENSE "${TEST_PAYLOAD}\license.txt"
  File /oname=uninstall.exe "${TEST_PAYLOAD}\uninstaller.txt"
  ${If} ${Errors}
    StrCpy $TxnError "Fixture staging failed"
    Call FailInstallTransaction
  ${EndIf}
  IfFileExists "$INSTDIR\${HELPER_EXE}" 0 +2
    StrCpy $TestPreviousHelper "${HELPER_EXE}"
  IfFileExists "$INSTDIR\${LEGACY_HELPER_EXE}" 0 +2
    StrCpy $TestPreviousHelper "${LEGACY_HELPER_EXE}"
  StrCpy $TxnHelperStopped 1
  ${If} $TestCase == "missing-staged"
    Delete "$TxnDir\new\${HELPER_EXE}"
  ${ElseIf} $TestCase == "replace-locked"
    ; Deny rename of the second staged file after main has already been moved.
    System::Call 'kernel32::CreateFileW(w "$TxnDir\new\${HELPER_EXE}", i 0x80000000, i 1, p 0, i 3, i 0, p 0) p.r0'
    StrCpy $TestBlockHandle $0
  ${ElseIf} $TestCase == "abort-after-backup"
    !insertmacro TXN_BACKUP "${APP_EXE}" $TxnOldMain test_backup
    SetErrorLevel 1
    Abort "Fixture cancellation after a partial backup"
  ${EndIf}
  Call ReplaceInstallPayload
  StrCpy $TxnHelperAttempted 1
  ${If} $TestCase == "helper-failed"
    StrCpy $TxnError "Fixture helper registration failure"
    Call FailInstallTransaction
  ${ElseIf} $TestCase == "rollback-locked"
    System::Call 'kernel32::CreateFileW(w "$INSTDIR\${APP_EXE}", i 0x80000000, i 1, p 0, i 3, i 0, p 0) p.r0'
    StrCpy $TestBlockHandle $0
    StrCpy $TxnError "Fixture rollback cannot replace a locked new main"
    Call FailInstallTransaction
  ${EndIf}
  Call CommitInstallTransaction
  Call RecordTransactionResult
  WriteINIStr "$EXEDIR\result.ini" "test" "installed" "1"
SectionEnd
