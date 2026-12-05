; Tramoing 的 Windows 安装包脚本（NSIS 3）。
;
; 由 packaging/windows/build.ps1 调用，也可以在 Windows 上手动执行：
;   makensis /DAPP_VERSION=0.1.0 /DAPP_ARCH=x64 packaging\windows\tramoing.nsi
;
; 安装内容：
;   tramoing.exe          托盘主程序（普通权限）
;   tramoing-helper.exe   采集助手（ETW 需要管理员权限）
;
; 关键点：助手不是 Windows 服务，而是登录时以最高权限启动的计划任务
; （由 `tramoing-helper.exe --install` 注册，卸载时用 --uninstall 摘掉）。
;
; 当前名称统一使用 Tramoing；旧名称仅用于识别和清理旧版安装。

Unicode true

; 下面用到 ${If} / ${EndIf}，必须显式引 LogicLib（NSIS 不自带）
!include "LogicLib.nsh"
; Modern UI 2：经典页面集里没有「完成」页（Page 只有 directory / components /
; instfiles），装完窗口直接消失 —— 既看不到「装好了」，也没机会顺手把程序拉起来。
!include "MUI2.nsh"
!include "WordFunc.nsh"
!include "Sections.nsh"

!define APP_NAME "Tramoing"
!define APP_EXE "tramoing.exe"
!define HELPER_EXE "tramoing-helper.exe"
!define BUNDLE_ID "Tramoing"
!define DATA_DIR "Tramoing"
!define TASK_NAME "TramoingHelper"
!include "legacy.nsh"
!define PUBLISHER "guolongkang"

!ifndef APP_VERSION
  !define APP_VERSION "0.1.0"
!endif
!ifndef APP_ARCH
  !define APP_ARCH "x64"
!endif
!if "${APP_ARCH}" != "x64"
!if "${APP_ARCH}" != "arm64"
  !error "APP_ARCH must be x64 or arm64"
!endif
!endif

Name "${APP_NAME}"
BrandingText "${APP_NAME} ${APP_VERSION} (${APP_ARCH})"
OutFile "..\..\dist\${APP_NAME}-${APP_VERSION}-windows-${APP_ARCH}-setup.exe"
InstallDir "$PROGRAMFILES64\${APP_NAME}"
InstallDirRegKey HKLM "Software\${BUNDLE_ID}" "InstallDir"
; 装到 Program Files、注册计划任务都需要管理员权限，一次 UAC 换全程静默
RequestExecutionLevel admin
SetCompressor /SOLID lzma
ShowInstDetails show
ShowUninstDetails show

VIProductVersion "${APP_VERSION}.0"
VIAddVersionKey "ProductName" "${APP_NAME}"
VIAddVersionKey "FileDescription" "${APP_NAME} 安装程序 (${APP_ARCH})"
VIAddVersionKey "FileVersion" "${APP_VERSION}"
VIAddVersionKey "ProductVersion" "${APP_VERSION}"
VIAddVersionKey "LegalCopyright" "MIT"

; System plugin calls in the upgrade callbacks must follow SetCompressor.
!include "upgrade.nsh"
!include "stop-ui.nsh"
!include "transaction.nsh"

; ---------- 安装界面 ----------
; 图标同时管三处：安装包自身、卸载程序、以及对话框左上角那个小图标
!define MUI_ICON "..\..\assets\tramoing.ico"
!define MUI_UNICON "..\..\assets\tramoing.ico"
!define MUI_ABORTWARNING
; 完成页的「立即运行」：默认勾上，点「完成」时调用 LaunchApp
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_TEXT "立即运行 ${APP_NAME}"
!define MUI_FINISHPAGE_RUN_FUNCTION LaunchApp
!define MUI_FINISHPAGE_NOREBOOTSUPPORT

!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipSetupPageOnUpgrade
!insertmacro MUI_PAGE_DIRECTORY
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipSetupPageOnUpgrade
!insertmacro MUI_PAGE_COMPONENTS
!define MUI_PAGE_CUSTOMFUNCTION_SHOW ShowUpgradeProgress
!insertmacro MUI_PAGE_INSTFILES
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipSetupPageOnUpgrade
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_UNPAGE_FINISH

; 界面语言：产品只有中文文案，装英文包反而中英混排
!insertmacro MUI_LANGUAGE "SimpChinese"

; Serialize main-program setup/removal with the optional dependency installer.
Var DependencyInstallMutex
Function AcquireDependencyInstallMutex
  System::Call 'kernel32::CreateMutexW(p 0, i 0, w "Global\TramoingDependencyInstall") p.r0'
  StrCpy $DependencyInstallMutex $0
  ${If} $0 == 0
    SetErrorLevel 1
    Abort "无法锁定安装任务，请稍后重试。"
  ${EndIf}
  System::Call 'kernel32::WaitForSingleObject(p r0, i 0) i.r1'
  ${If} $1 != 0
  ${AndIf} $1 != 128
    SetErrorLevel 1
    Abort "温度组件正在安装，请等待完成后再更新主程序。"
  ${EndIf}
FunctionEnd

Function .onGUIEnd
  Call RollbackInstallTransaction
  ${If} $DependencyInstallMutex != ""
    System::Call 'kernel32::ReleaseMutex(p $DependencyInstallMutex)'
    System::Call 'kernel32::CloseHandle(p $DependencyInstallMutex)'
  ${EndIf}
FunctionEnd

Function .onInstFailed
  Call RollbackInstallTransaction
  ; An update already asked the old UI to exit. A rejected directory repair or
  ; successful payload rollback must not leave the user without their old app.
  ${If} $UpgradeMode == 1
  ${AndIf} $RestartOldAppAllowed == 1
  ${AndIf} $TxnRollbackFailed != 1
    IfFileExists "$INSTDIR\${APP_EXE}" 0 +2
      Call LaunchApp
  ${EndIf}
  SetErrorLevel 1
FunctionEnd

Function un.onInit
  System::Call 'kernel32::CreateMutexW(p 0, i 0, w "Global\TramoingDependencyInstall") p.r0'
  StrCpy $DependencyInstallMutex $0
  ${If} $0 == 0
    SetErrorLevel 1
    Abort "无法锁定安装任务，请稍后重试。"
  ${EndIf}
  System::Call 'kernel32::WaitForSingleObject(p r0, i 0) i.r1'
  ${If} $1 != 0
  ${AndIf} $1 != 128
    SetErrorLevel 1
    Abort "温度组件正在安装，请等待完成后再卸载。"
  ${EndIf}
FunctionEnd

Function un.onGUIEnd
  ${If} $DependencyInstallMutex != ""
    System::Call 'kernel32::ReleaseMutex(p $DependencyInstallMutex)'
    System::Call 'kernel32::CloseHandle(p $DependencyInstallMutex)'
  ${EndIf}
FunctionEnd

; ---------- 安装 ----------

; 首次安装的完成页、升级成功后的自动重启共用。
;
; 安装程序是提权跑的，直接 `Exec` 会把托盘程序也拉成管理员 —— 它自己不需要
; 管理员（采集是计划任务里的助手干的，见 SEC_HELPER）。把路径交给已经在跑的
; explorer，由它以登录用户的普通权限启动，效果和自己点开始菜单一样。
Function LaunchApp
  Exec '"$WINDIR\explorer.exe" "$INSTDIR\${APP_EXE}"'
FunctionEnd

!macro MANAGE_TASKS OPERATION
  nsExec::ExecToLog '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$PLUGINSDIR\transaction-tasks.ps1" -Operation ${OPERATION} -InstallDir "$INSTDIR" -StatePath "$TxnDir\tasks.json"'
  Pop $0
!macroend

!include "directory.nsh"

Function CheckInstallDirectory
  !insertmacro MANAGE_TASKS CheckDirectory
FunctionEnd

Function DescribeInstallDirectoryRepair
  nsExec::ExecToLog '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$PLUGINSDIR\transaction-tasks.ps1" -Operation PlanDirectoryRepair -InstallDir "$INSTDIR" -StatePath "$PLUGINSDIR\permission-plan.txt"'
  Pop $0
  ${If} $0 != 0
    Return
  ${EndIf}
  StrCpy $PermissionRepairSummary ""
  ClearErrors
  FileOpen $1 "$PLUGINSDIR\permission-plan.txt" r
  IfErrors directory_plan_failed
  directory_plan_read:
    FileReadUTF16LE $1 $2
    IfErrors directory_plan_done
    StrCpy $PermissionRepairSummary "$PermissionRepairSummary$2"
    Goto directory_plan_read
  directory_plan_done:
  FileClose $1
  ${If} $PermissionRepairSummary == ""
    Goto directory_plan_failed
  ${EndIf}
  DetailPrint "$PermissionRepairSummary"
  StrCpy $0 0
  Return
  directory_plan_failed:
    StrCpy $0 1
FunctionEnd

Function ConfirmInstallDirectoryRepair
  StrCpy $0 0
  ; Silent deployment must never imply approval to change shared ancestors.
  IfSilent directory_repair_no
  MessageBox MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2 "保留当前安装位置：$\r$\n$INSTDIR$\r$\n$\r$\n旧目录权限允许普通用户替换管理员采集助手。是否修复权限后继续更新？$\r$\n$\r$\n$PermissionRepairSummary$\r$\n$\r$\n修复会保护这些目录及 Tramoing 程序文件，保留其他软件子目录的访问权限。原权限会先备份；设置和历史数据不受影响。" IDYES directory_repair_yes
  directory_repair_no:
    Return
  directory_repair_yes:
    StrCpy $0 1
FunctionEnd

Function RepairInstallDirectory
  ; Keep the exact displayed text out of NSIS's bounded command-line buffer.
  ; CREATE_NEW plus a held read/write handle sharing READ only binds the file
  ; to this confirmation and prevents replacement or edits while PowerShell runs.
  System::Call 'kernel32::CreateFileW(w "$PLUGINSDIR\permission-consent.txt", i 0xC0000000, i 1, p 0, i 1, i 0x100, p 0) p.r3'
  ${If} $3 P= -1
    StrCpy $0 1
    Return
  ${EndIf}
  ClearErrors
  FileWriteUTF16LE /BOM $3 "$PermissionRepairSummary"
  IfErrors directory_consent_failed
  nsExec::ExecToLog '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$PLUGINSDIR\transaction-tasks.ps1" -Operation RepairDirectory -InstallDir "$INSTDIR" -StatePath "$PLUGINSDIR\permission-plan.txt" -ExpectedRepairSummaryFile "$PLUGINSDIR\permission-consent.txt"'
  Pop $0
  Goto directory_consent_done
  directory_consent_failed:
    StrCpy $0 1
  directory_consent_done:
    FileClose $3
    Delete "$PLUGINSDIR\permission-consent.txt"
FunctionEnd

Function StopChangedTransactionHelper
  ${If} $TxnHelperAttempted == 1
    !insertmacro MANAGE_TASKS StopReplacement
    ${If} $0 != 0
      StrCpy $TxnRollbackFailed 1
    ${EndIf}
  ${EndIf}
FunctionEnd

Function RestoreTransactionHelper
  ${If} $TxnHelperStopped == 1
    ${If} $TxnHelperAttempted == 1
      !insertmacro MANAGE_TASKS Restore
    ${Else}
      !insertmacro MANAGE_TASKS Resume
    ${EndIf}
    ${If} $0 != 0
      StrCpy $TxnRollbackFailed 1
      DetailPrint "旧版计划任务尚未完全恢复，原定义已保留在备份目录。"
    ${EndIf}
  ${EndIf}
FunctionEnd

; 升级准备必须排在文件写入之前：NSIS 按脚本顺序执行选中的 section。
; 隐藏 section（名字以 - 开头）+ SectionIn RO，保证每次安装都会跑。
Section "-升级准备：暂存文件并关闭旧进程" SEC_PRE
  SectionIn RO
  Call AcquireDependencyInstallMutex
  Call WaitForUpdateParent
  InitPluginsDir
  File /oname=$PLUGINSDIR\transaction-tasks.ps1 "transaction-tasks.ps1"
  File /oname=$PLUGINSDIR\permission-repair.ps1 "permission-repair.ps1"
  Call EnsureInstallDirectory
  Call BeginInstallTransaction
  ; Decompression and disk-space errors happen before any old file is changed.
  ClearErrors
  SetOverwrite on
  File "..\..\dist\windows-${APP_ARCH}\${APP_EXE}"
  File "..\..\dist\windows-${APP_ARCH}\${HELPER_EXE}"
  File "..\..\LICENSE"
  WriteUninstaller "$TxnDir\new\uninstall.exe"
  ${If} ${Errors}
    StrCpy $TxnError "暂存新版安装文件失败，原程序尚未替换。"
    Call FailInstallTransaction
  ${EndIf}
  !insertmacro MANAGE_TASKS Capture
  ${If} $0 != 0
    StrCpy $TxnError "无法安全保存原采集任务，请查看安装详情并检查任务定义和安装目录。"
    Call FailInstallTransaction
  ${EndIf}
  DetailPrint "正在关闭旧的 Tramoing 进程..."
  !insertmacro STOP_UI "${APP_EXE}"
  !insertmacro STOP_UI "${LEGACY_APP_EXE}"
  StrCpy $RestartOldAppAllowed 1

  ; 计划任务在登录时以最高权限拉起助手，先让它退下来，避免拷贝期间
  ; 任务调度器又把旧 exe 拉起来重新占住文件。
  StrCpy $TxnHelperStopped 1
  !insertmacro MANAGE_TASKS StopOriginal
  ${If} $0 != 0
    StrCpy $TxnError "无法停止原采集任务。"
    Call FailInstallTransaction
  ${EndIf}

  nsExec::ExecToLog '"$SYSDIR\taskkill.exe" /IM "${HELPER_EXE}" /F'
  Pop $0
  ; 改名前的助手也可能还在跑，一样停掉
  nsExec::ExecToLog '"$SYSDIR\taskkill.exe" /IM "${LEGACY_HELPER_EXE}" /F'
  Pop $0

  ; taskkill 返回后进程对象可能还没完全释放句柄，等一下再删
  Sleep 700
  nsExec::ExecToLog '"$SYSDIR\taskkill.exe" /IM "${HELPER_EXE}" /F'
  Pop $0
  Sleep 300

  ; The helper's kill-on-close job normally stops this child. Also cover an
  ; interrupted older installation before replacing its runtime files.
  nsExec::ExecToLog '"$SYSDIR\taskkill.exe" /IM "tramoing-sensors.exe" /F'
  Pop $0
  ; Optional sensors are versioned independently and survive main-app upgrades.
SectionEnd

Section "托盘程序（必需）" SEC_MAIN
  SectionIn RO
  Call ReplaceInstallPayload
SectionEnd

Section "流量采集助手（按进程统计必需）" SEC_HELPER
  SectionIn RO
  DetailPrint "注册登录自启任务（最高权限）..."
  StrCpy $TxnHelperAttempted 1
  StrCpy $0 -1
  ExecWait '"$INSTDIR\${HELPER_EXE}" --install' $0
  ${If} $0 != 0
    StrCpy $TxnError "采集助手安装或启动失败（错误码 $0），已停止更新。日志：%LOCALAPPDATA%\${DATA_DIR}\helper.log"
    Call FailInstallTransaction
  ${EndIf}
  Call CommitInstallTransaction
SectionEnd

; Publish shortcuts and version metadata only after files and helper registration
; have succeeded. A failed upgrade keeps the previous registration intact.
Section "-完成安装" SEC_FINISH
  SectionIn RO
  SetOutPath "$INSTDIR"
  CreateDirectory "$SMPROGRAMS\${APP_NAME}"
  CreateShortCut "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}"
  CreateShortCut "$SMPROGRAMS\${APP_NAME}\卸载 ${APP_NAME}.lnk" "$INSTDIR\uninstall.exe"

  ; 清理旧名快捷方式；登录项只在原本启用时迁移，不改变用户的开关选择。
  Delete "$SMPROGRAMS\${LEGACY_START_MENU}\${LEGACY_START_MENU}.lnk"
  Delete "$SMPROGRAMS\${LEGACY_START_MENU}\卸载 ${LEGACY_START_MENU}.lnk"
  RMDir "$SMPROGRAMS\${LEGACY_START_MENU}"
  !insertmacro MIGRATE_LEGACY_RUN "Software\Microsoft\Windows\CurrentVersion\Run"

  ; 控制面板「程序和功能」里的条目
  WriteRegStr HKLM "Software\${BUNDLE_ID}" "InstallDir" "$INSTDIR"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${BUNDLE_ID}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${BUNDLE_ID}" "DisplayVersion" "${APP_VERSION}"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${BUNDLE_ID}" "Publisher" "${PUBLISHER}"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${BUNDLE_ID}" "DisplayIcon" "$INSTDIR\${APP_EXE}"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${BUNDLE_ID}" "UninstallString" "$\"$INSTDIR\uninstall.exe$\""
  WriteRegDWORD HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${BUNDLE_ID}" "NoModify" 1
  WriteRegDWORD HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${BUNDLE_ID}" "NoRepair" 1

  ; 覆盖安装时 exe 的图标变了，但 shell 的图标缓存不一定跟着刷 —— 旧版本装出来
  ; 是个空白方块，不通知的话开始菜单可能还挂着那张缓存图。SHCNE_ASSOCCHANGED
  ; 是安装程序里最常用的一招，代价只是让资源管理器重读一次图标。
  System::Call 'shell32::SHChangeNotify(i 0x8000000, i 0, i 0, i 0)'
  ; 只有新版助手安装成功后才清掉旧执行文件和卸载注册项。
  Delete "$INSTDIR\${LEGACY_APP_EXE}"
  Delete "$INSTDIR\${LEGACY_HELPER_EXE}"
  DeleteRegKey HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${LEGACY_BUNDLE_ID}"
  DeleteRegKey HKLM "Software\${LEGACY_BUNDLE_ID}"
SectionEnd

; ---------- 卸载 ----------

Section "Uninstall"
  ; 先让 UI 清理托盘并保存历史，再停任务、删除文件。
  !insertmacro STOP_UI "${APP_EXE}"
  !insertmacro STOP_UI "${LEGACY_APP_EXE}"
  ExecWait '"$SYSDIR\schtasks.exe" /End /TN "${TASK_NAME}"'
  ExecWait '"$SYSDIR\schtasks.exe" /End /TN "${LEGACY_TASK_NAME}"'
  ExecWait 'taskkill /IM ${HELPER_EXE} /F'
  ExecWait 'taskkill /IM tramoing-sensors.exe /F'
  StrCpy $0 -1
  ExecWait '"$INSTDIR\${HELPER_EXE}" --clear-network-blocks' $0
  ${If} $0 != 0
    MessageBox MB_ICONEXCLAMATION|MB_OK "无法清理断网规则或移除助手，已保留程序。请先恢复联网后重试卸载。$\r$\n日志：%LOCALAPPDATA%\${DATA_DIR}\helper.log"
    Abort "卸载未完成，原程序已保留。"
  ${EndIf}
  ExecWait '"$INSTDIR\${HELPER_EXE}" --uninstall'
  ExecWait 'taskkill /IM ${HELPER_EXE} /F'
  ; 改名前的旧助手如果还在运行，一起停掉。
  ExecWait 'taskkill /IM ${LEGACY_HELPER_EXE} /F'

  ; 托盘程序自己的开机自启（设置里打开时写在 HKCU）。
  ; 同时清理未完成迁移的旧登录项。
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${BUNDLE_ID}"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${LEGACY_BUNDLE_ID}"

  Delete "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\卸载 ${APP_NAME}.lnk"
  RMDir "$SMPROGRAMS\${APP_NAME}"

  Delete "$INSTDIR\${APP_EXE}"
  Delete "$INSTDIR\${HELPER_EXE}"
  ; Only Tramoing's private component is removed. PawnIO may be shared by other
  ; hardware monitors and retains its own Programs and Features uninstaller.
  RMDir /r "$INSTDIR\sensors"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\component-install.log"
  ; 覆盖安装过旧版的目录里可能还留着老名字的 exe
  Delete "$INSTDIR\${LEGACY_APP_EXE}"
  Delete "$INSTDIR\${LEGACY_HELPER_EXE}"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"

  DeleteRegKey HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${BUNDLE_ID}"
  DeleteRegKey HKLM "Software\${BUNDLE_ID}"
  ; 改名前的旧注册项也一起清理。
  DeleteRegKey HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${LEGACY_BUNDLE_ID}"
  DeleteRegKey HKLM "Software\${LEGACY_BUNDLE_ID}"

  ; 快捷方式和 exe 都删了，同样让 shell 立刻丢掉缓存
  System::Call 'shell32::SHChangeNotify(i 0x8000000, i 0, i 0, i 0)'

  ; 历史数据默认保留：卸载工具不该顺手把用户一个月的流量记录删了
  MessageBox MB_YESNO|MB_ICONQUESTION "是否同时删除历史数据、设置和旧版迁移备份？$\r$\n（%LOCALAPPDATA%\${DATA_DIR} 及旧版数据目录）" /SD IDNO IDNO KeepData
  RMDir /r "$LOCALAPPDATA\${DATA_DIR}"
  RMDir /r "$LOCALAPPDATA\${LEGACY_BUNDLE_ID}"
  KeepData:
SectionEnd
