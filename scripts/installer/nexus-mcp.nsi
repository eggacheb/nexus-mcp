; nexus-mcp 安装脚本（NSIS 3.11，与 Nexus 用的 Tauri bundler 同一份运行时）
; 正常由 `npm run package` 调用，并从命令行传 /DAPP_VERSION /DSTAGE_DIR /DOUT_FILE 进来。
; 传参路径不能带空格——NSIS 的 /D 不认引号。

Unicode true
ManifestDPIAware true
XPStyle on
!include "MUI2.nsh"

!ifndef APP_VERSION
  !define APP_VERSION "0.0.0"
!endif
!ifndef APP_FILE_VERSION
  !define APP_FILE_VERSION "0.0.0.0"
!endif
!ifndef STAGE_DIR
  !define STAGE_DIR "build\package"
!endif
!ifndef OUT_FILE
  !define OUT_FILE "release\nexus-mcp-setup.exe"
!endif

!define APP_NAME "nexus-mcp"
!define APP_EXE "nexus-mcp.exe"
!define APP_SERVER "nexus-server.exe"
!define APP_NODE "nexus-node.exe"
!define APP_EXECUTOR "nexus-executor.exe"
!define APP_PUBLISHER "nexus-mcp"
!define APP_ID "nexus-mcp"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}"

Name "Nexus MCP ${APP_VERSION}"
OutFile "${OUT_FILE}"
BrandingText "Nexus MCP ${APP_VERSION}"
; 按用户安装：不弹 UAC，装进 %LOCALAPPDATA%（与 Nexus 的 installMode=currentUser 一致）
InstallDir "$LOCALAPPDATA\Programs\${APP_NAME}"
InstallDirRegKey HKCU "Software\${APP_ID}" "InstallDir"
RequestExecutionLevel user
SetCompressor /SOLID lzma

VIProductVersion "${APP_FILE_VERSION}"
VIAddVersionKey "ProductName" "${APP_NAME}"
VIAddVersionKey "ProductVersion" "${APP_VERSION}"
VIAddVersionKey "FileVersion" "${APP_VERSION}"
VIAddVersionKey "FileDescription" "${APP_NAME} 安装程序"
VIAddVersionKey "CompanyName" "${APP_PUBLISHER}"
VIAddVersionKey "LegalCopyright" "AGPL-3.0"

!define MUI_ABORTWARNING
!define MUI_ICON "..\..\assets\nexus-mcp.ico"
!define MUI_UNICON "..\..\assets\nexus-mcp.ico"
!define MUI_BGCOLOR "FFFFFF"
!define MUI_HEADERIMAGE
!define MUI_HEADERIMAGE_RIGHT
!define MUI_HEADERIMAGE_BITMAP "wizard-header.bmp"
!define MUI_HEADERIMAGE_BITMAP_STRETCH "AspectFitHeight"
!define MUI_HEADERIMAGE_UNBITMAP "wizard-header.bmp"
!define MUI_HEADERIMAGE_UNBITMAP_STRETCH "AspectFitHeight"
!define MUI_WELCOMEFINISHPAGE_BITMAP "wizard-sidebar.bmp"
!define MUI_WELCOMEFINISHPAGE_BITMAP_STRETCH "FitControl"
!define MUI_UNWELCOMEFINISHPAGE_BITMAP "wizard-sidebar.bmp"
!define MUI_UNWELCOMEFINISHPAGE_BITMAP_STRETCH "FitControl"

!define MUI_WELCOMEPAGE_TITLE_3LINES
!define MUI_WELCOMEPAGE_TITLE "欢迎安装 Nexus MCP ${APP_VERSION}"
!define MUI_WELCOMEPAGE_TEXT "给云端 AI 用的纯 Rust 多节点沙箱 MCP 服务与跨平台桌面工作台。$\r$\n$\r$\n· 仅安装至当前用户目录，无需管理员权限$\r$\n· 覆盖升级自动保留 config.json、OAuth 凭据与工作区数据$\r$\n· 支持托盘常驻守护与无感热切换$\r$\n$\r$\n点击「下一步」继续安装。"
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_TITLE_3LINES
!define MUI_FINISHPAGE_TITLE "Nexus MCP ${APP_VERSION} 安装完成"
!define MUI_FINISHPAGE_TEXT "Nexus MCP 已安装到当前用户目录，首次启动会自动生成配置与默认工作区。$\r$\n$\r$\n点击「完成」即可打开桌面工作台，关闭窗口将最小化至右下角系统托盘继续运行。"
!define MUI_FINISHPAGE_RUN "$INSTDIR\${APP_EXE}"
!define MUI_FINISHPAGE_RUN_TEXT "立即启动 Nexus MCP"
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "SimpChinese"
SetFont /LANG=${LANG_SIMPCHINESE} "Microsoft YaHei UI" 9

; 优先经托盘控制端口优雅退出（严格校验端口 1..65535 防 URI 注入，并兼容旧实例高权限自退），
; 随后仅按 $env:NEXUS_INSTDIR 路径前缀等待并终止当前安装目录内残留进程，避免误杀其他目录实例。
; 注意：NSIS 3.11 默认 NSIS_MAX_STRLEN=1024，每条命令展开后须严格控制在 900 字符以内，防止被静默截断。
!macro StopRunningApp includeTunnel
  System::Call 'Kernel32::SetEnvironmentVariable(t "NEXUS_INSTDIR", t "$INSTDIR")'
  System::Call 'Kernel32::SetEnvironmentVariable(t "NEXUS_APPS", t "${APP_EXE};${APP_SERVER};${APP_NODE};${APP_EXECUTOR}")'
  nsExec::ExecToStack `"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -WindowStyle Hidden -Command "$$f=Join-Path $$env:NEXUS_INSTDIR '.tray-control.json';if(Test-Path -LiteralPath $$f){try{$$c=Get-Content -LiteralPath $$f -Raw|ConvertFrom-Json;$$p=[int]$$c.pid;$$pt=[int]$$c.port;if($$pt -ge 1 -and $$pt -le 65535){$$b=@{includeTunnel=$$${includeTunnel}}|ConvertTo-Json -Compress;Invoke-RestMethod -Method Post -Uri ('http://127.0.0.1:'+$$pt+'/quit') -Headers @{'X-Tray-Token'=[string]$$c.token} -ContentType 'application/json' -Body $$b -TimeoutSec 3|Out-Null;for($$i=0;$$i -lt 40 -and $$p -gt 0 -and (Get-Process -Id $$p -EA 0);$$i++){Start-Sleep -m 200}}}catch{}}"`
  Pop $0
  Pop $1
  nsExec::ExecToStack `"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -WindowStyle Hidden -Command "if($$env:NEXUS_INSTDIR){$$d=[IO.Path]::GetFullPath($$env:NEXUS_INSTDIR).TrimEnd('\')+'\';$$n=($$env:NEXUS_APPS -split ';')|%{[IO.Path]::GetFileNameWithoutExtension($$_)}|?{$$_};$$q={@(Get-Process -Name $$n -EA 0|?{$$_.Path -and $$_.Path.StartsWith($$d,[System.StringComparison]::OrdinalIgnoreCase)})};for($$i=0;$$i -lt 15 -and (&$$q).Count -gt 0;$$i++){Start-Sleep -m 200};&$$q|Stop-Process -Force -EA 0;for($$i=0;$$i -lt 15 -and (&$$q).Count -gt 0;$$i++){Start-Sleep -m 100}}"`
  Pop $0
  Pop $1
  System::Call 'Kernel32::SetEnvironmentVariable(t "NEXUS_INSTDIR", p 0)'
  System::Call 'Kernel32::SetEnvironmentVariable(t "NEXUS_APPS", p 0)'
!macroend

Section "安装" SecInstall
  SetShellVarContext current

  ; 覆盖安装前先优雅停止托盘（保隧道不断），随后无论交互模式还是静默模式（/S）均校验文件锁，
  ; 若旧实例仍占用二进制则禁止半覆盖：静默模式置非零退出码并中止，交互模式提示用户重试或取消。
retry_stop_running:
  !insertmacro StopRunningApp "false"
  ClearErrors
  IfFileExists "$INSTDIR\${APP_EXE}" 0 check_server_lock
  FileOpen $0 "$INSTDIR\${APP_EXE}" a
  IfErrors handle_locked_binary
  FileClose $0
check_server_lock:
  ClearErrors
  IfFileExists "$INSTDIR\${APP_SERVER}" 0 extract_files
  FileOpen $0 "$INSTDIR\${APP_SERVER}" a
  IfErrors handle_locked_binary
  FileClose $0
  Goto extract_files
handle_locked_binary:
  ClearErrors
  IfSilent 0 prompt_manual_quit
  SetErrorLevel 1
  Abort
prompt_manual_quit:
  MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "检测到旧版 ${APP_NAME} 仍在运行且无法自动关闭（通常是因为旧实例以管理员权限启动且控制文件缺失）。$\r$\n$\r$\n请先右键右下角托盘图标点击「退出」，再点击「重试」继续安装。" IDRETRY retry_stop_running
  Abort
extract_files:

  SetOutPath "$INSTDIR"
  File /r "${STAGE_DIR}\*.*"

  ; 清理旧版 4 二进制遗留的冗余文件（已内置于 nexus-server.exe）
  Delete "$INSTDIR\${APP_NODE}"
  Delete "$INSTDIR\${APP_EXECUTOR}"
  Delete "$INSTDIR\${APP_NODE}.prev"
  Delete "$INSTDIR\${APP_EXECUTOR}.prev"

  CreateDirectory "$SMPROGRAMS\${APP_NAME}"
  CreateShortCut "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\${APP_EXE}" 0
  CreateShortCut "$SMPROGRAMS\${APP_NAME}\卸载 ${APP_NAME}.lnk" "$INSTDIR\uninstall.exe"
  CreateShortCut "$DESKTOP\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\${APP_EXE}" 0

  WriteRegStr HKCU "Software\${APP_ID}" "InstallDir" "$INSTDIR"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${APP_VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "${APP_PUBLISHER}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\${APP_EXE}"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "EstimatedSize" 15000
SectionEnd

Section "Uninstall"
  SetShellVarContext current

  ; 卸载前先优雅全停（连同受管隧道一并关闭），超时再兜底强杀
  !insertmacro StopRunningApp "true"

  Delete "$DESKTOP\${APP_NAME}.lnk"
  Delete "$SMSTARTUP\${APP_NAME}.lnk"
  RMDir /r "$SMPROGRAMS\${APP_NAME}"
  DeleteRegKey HKCU "${UNINST_KEY}"
  DeleteRegKey HKCU "Software\${APP_ID}"

  ; 只删程序文件与热切换/控制残留；config.json、oauth-store.json、sessions-store.json 与 workspace 属于用户数据，卸载不碰
  Delete "$INSTDIR\${APP_EXE}"
  Delete "$INSTDIR\${APP_SERVER}"
  Delete "$INSTDIR\${APP_NODE}"
  Delete "$INSTDIR\${APP_EXECUTOR}"
  Delete "$INSTDIR\${APP_EXE}.prev"
  Delete "$INSTDIR\${APP_SERVER}.prev"
  Delete "$INSTDIR\${APP_NODE}.prev"
  Delete "$INSTDIR\${APP_EXECUTOR}.prev"
  Delete "$INSTDIR\${APP_EXE}.old"
  Delete "$INSTDIR\.tray-control.json"
  Delete "$INSTDIR\.panel-token"
  Delete "$INSTDIR\使用说明.txt"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
SectionEnd
