; Reversible payload replacement, shared with the non-elevated regression fixture.
; Callers stage all four files before stopping the running installation. Hooks may
; stop a newly registered helper and restore the previous helper after rollback.
!ifndef TRAMOING_TRANSACTION_INCLUDED
!define TRAMOING_TRANSACTION_INCLUDED
!include "LogicLib.nsh"

Var TxnDir
Var TxnActive
Var TxnError
Var TxnRollbackFailed
Var TxnFilesRollbackFailed
Var TxnHelperAttempted
Var TxnHelperStopped
Var TxnOldMain
Var TxnOldHelper
Var TxnOldLicense
Var TxnOldUninstaller
Var TxnNewMain
Var TxnNewHelper
Var TxnNewLicense
Var TxnNewUninstaller

Function BeginInstallTransaction
  ClearErrors
  CreateDirectory "$INSTDIR"
  GetTempFileName $TxnDir "$INSTDIR"
  ${If} ${Errors}
    StrCpy $TxnError "无法创建安装暂存目录，原程序尚未替换。"
    Call FailInstallTransaction
  ${EndIf}
  StrCpy $TxnActive 1
  Delete "$TxnDir"
  CreateDirectory "$TxnDir\new"
  CreateDirectory "$TxnDir\old"
  ${If} ${Errors}
    StrCpy $TxnError "无法准备安装暂存目录：$TxnDir"
    Call FailInstallTransaction
  ${EndIf}
  SetOutPath "$TxnDir\new"
FunctionEnd

!macro TXN_REQUIRE_STAGED NAME LABEL
  IfFileExists "$TxnDir\new\${NAME}" ${LABEL}_ready 0
    StrCpy $TxnError "新版安装文件不完整：${NAME}"
    Call FailInstallTransaction
  ${LABEL}_ready:
!macroend

!macro TXN_BACKUP NAME FLAG LABEL
  IfFileExists "$INSTDIR\${NAME}" 0 ${LABEL}_done
    ClearErrors
    Rename "$INSTDIR\${NAME}" "$TxnDir\old\${NAME}"
    ${If} ${Errors}
      Sleep 800
      ClearErrors
      Rename "$INSTDIR\${NAME}" "$TxnDir\old\${NAME}"
      ${If} ${Errors}
        StrCpy $TxnError "无法备份原文件，请退出占用程序后重试：$INSTDIR\${NAME}"
        Call FailInstallTransaction
      ${EndIf}
    ${EndIf}
    StrCpy ${FLAG} 1
  ${LABEL}_done:
!macroend

!macro TXN_REPLACE NAME FLAG
  ClearErrors
  Rename "$TxnDir\new\${NAME}" "$INSTDIR\${NAME}"
  ${If} ${Errors}
    StrCpy $TxnError "无法替换安装文件：$INSTDIR\${NAME}"
    Call FailInstallTransaction
  ${EndIf}
  StrCpy ${FLAG} 1
!macroend

Function ReplaceInstallPayload
  !insertmacro TXN_REQUIRE_STAGED "${APP_EXE}" stage_main
  !insertmacro TXN_REQUIRE_STAGED "${HELPER_EXE}" stage_helper
  !insertmacro TXN_REQUIRE_STAGED "LICENSE" stage_license
  !insertmacro TXN_REQUIRE_STAGED "uninstall.exe" stage_uninstaller
  ; No new payload is exposed until every old file has been backed up.
  !insertmacro TXN_BACKUP "${APP_EXE}" $TxnOldMain backup_main
  !insertmacro TXN_BACKUP "${HELPER_EXE}" $TxnOldHelper backup_helper
  !insertmacro TXN_BACKUP "LICENSE" $TxnOldLicense backup_license
  !insertmacro TXN_BACKUP "uninstall.exe" $TxnOldUninstaller backup_uninstaller
  !insertmacro TXN_REPLACE "${APP_EXE}" $TxnNewMain
  !insertmacro TXN_REPLACE "${HELPER_EXE}" $TxnNewHelper
  !insertmacro TXN_REPLACE "LICENSE" $TxnNewLicense
  !insertmacro TXN_REPLACE "uninstall.exe" $TxnNewUninstaller
FunctionEnd

!macro TXN_RESTORE NAME OLD NEW LABEL
  ${If} ${NEW} == 1
    ClearErrors
    Delete "$INSTDIR\${NAME}"
    ${If} ${Errors}
      StrCpy $TxnRollbackFailed 1
      StrCpy $TxnFilesRollbackFailed 1
      Goto ${LABEL}_done
    ${EndIf}
  ${EndIf}
  ${If} ${OLD} == 1
    ClearErrors
    Rename "$TxnDir\old\${NAME}" "$INSTDIR\${NAME}"
    ${If} ${Errors}
      StrCpy $TxnRollbackFailed 1
      StrCpy $TxnFilesRollbackFailed 1
    ${EndIf}
  ${EndIf}
  ${LABEL}_done:
!macroend

Function RollbackInstallTransaction
  ${If} $TxnActive != 1
    Return
  ${EndIf}
  ; The failure callback and GUI teardown may both call this function.
  StrCpy $TxnActive 0
  SetOutPath "$INSTDIR"
  Call StopChangedTransactionHelper
  !insertmacro TXN_RESTORE "uninstall.exe" $TxnOldUninstaller $TxnNewUninstaller restore_uninstaller
  !insertmacro TXN_RESTORE "LICENSE" $TxnOldLicense $TxnNewLicense restore_license
  !insertmacro TXN_RESTORE "${HELPER_EXE}" $TxnOldHelper $TxnNewHelper restore_helper
  !insertmacro TXN_RESTORE "${APP_EXE}" $TxnOldMain $TxnNewMain restore_main
  ${If} $TxnFilesRollbackFailed != 1
    Call RestoreTransactionHelper
  ${EndIf}
  ${If} $TxnRollbackFailed == 1
    ; Never erase the last recoverable copies after a failed rollback.
    DetailPrint "恢复尚未完成，请保留备份目录：$TxnDir"
  ${Else}
    Call CleanupInstallTransaction
  ${EndIf}
FunctionEnd

Function CleanupInstallTransaction
  ${If} $TxnDir == ""
    Return
  ${EndIf}
  ; Only these known payloads belong to this transaction. Do not recursively
  ; remove the installation tree or any unexpected file in a staging directory.
  SetOutPath "$INSTDIR"
  Delete "$TxnDir\new\${APP_EXE}"
  Delete "$TxnDir\new\${HELPER_EXE}"
  Delete "$TxnDir\new\LICENSE"
  Delete "$TxnDir\new\uninstall.exe"
  Delete "$TxnDir\old\${APP_EXE}"
  Delete "$TxnDir\old\${HELPER_EXE}"
  Delete "$TxnDir\old\LICENSE"
  Delete "$TxnDir\old\uninstall.exe"
  Delete "$TxnDir\tasks.json"
  RMDir "$TxnDir\new"
  RMDir "$TxnDir\old"
  RMDir "$TxnDir"
FunctionEnd

Function CommitInstallTransaction
  StrCpy $TxnActive 0
  Call CleanupInstallTransaction
FunctionEnd

Function FailInstallTransaction
  Call RollbackInstallTransaction
  SetAutoClose false
  SetErrorLevel 1
  ${If} $TxnRollbackFailed == 1
    MessageBox MB_ICONSTOP|MB_OK "$TxnError$\r$\n$\r$\n恢复尚未完成，请保留以下备份目录并重新运行安装包：$\r$\n$TxnDir" /SD IDOK
  ${Else}
    MessageBox MB_ICONSTOP|MB_OK "$TxnError$\r$\n$\r$\n本次文件替换已撤销，原有安装文件已保留。" /SD IDOK
  ${EndIf}
  Abort "$TxnError"
FunctionEnd
!endif
