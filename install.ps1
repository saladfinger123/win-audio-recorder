$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$DesktopDir = [Environment]::GetFolderPath("Desktop")
$ShortcutPath = Join-Path $DesktopDir "录制电脑音频.lnk"
$IconLocation = if (Test-Path "C:\Windows\System32\SndVol.exe") {
    "C:\Windows\System32\SndVol.exe,0"
} else {
    "$env:SystemRoot\System32\shell32.dll,168"
}

$PreferredArch = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { "arm64" } else { "x64" }
$PreferredExePath = Join-Path $ScriptDir "win-audio-recorder-win-$PreferredArch.exe"
$PrebuiltExe = if (Test-Path $PreferredExePath) {
    Get-Item $PreferredExePath
} else {
    Get-ChildItem -Path $ScriptDir -Filter "win-audio-recorder-win-*.exe" -ErrorAction SilentlyContinue |
        Select-Object -First 1
}

$Shell = New-Object -ComObject WScript.Shell
$Shortcut = $Shell.CreateShortcut($ShortcutPath)
$Shortcut.WorkingDirectory = $ScriptDir
$Shortcut.Description = "录制电脑系统声音与麦克风（WASAPI Loopback 混录）"
$Shortcut.IconLocation = $IconLocation

if ($PrebuiltExe) {
    $Shortcut.TargetPath = $PrebuiltExe.FullName
    $Shortcut.Arguments = ""
    $Shortcut.Save()
    Write-Host "已创建桌面快捷方式（独立 EXE）：$ShortcutPath -> $($PrebuiltExe.FullName)"
    exit 0
}

$UvCmd = Get-Command uv -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source
if (-not $UvCmd -and (Test-Path "$env:USERPROFILE\.local\bin\uv.exe")) {
    $UvCmd = "$env:USERPROFILE\.local\bin\uv.exe"
}
if (-not $UvCmd) {
    Write-Host "未检测到 uv，正在安装 uv..."
    powershell -ExecutionPolicy ByPass -c "irm https://astral.sh/uv/install.ps1 | iex"
    $UvCmd = "$env:USERPROFILE\.local\bin\uv.exe"
    if (-not (Test-Path $UvCmd)) {
        throw "uv 安装未完成，请重启终端或前往 https://docs.astral.sh/uv/ 手动安装后重试。"
    }
}

$RecordScript = Join-Path $ScriptDir "record_audio.py"
if (-not (Test-Path $RecordScript)) {
    throw "未找到脚本文件：$RecordScript"
}

Write-Host "正在预热 Python 3.13 运行环境与依赖（免编译预编译包）..."
& $UvCmd run --python 3.13 $RecordScript --version
if ($LASTEXITCODE -ne 0) {
    throw "uv 初始化依赖失败，退出码：$LASTEXITCODE"
}

$Shortcut.TargetPath = $UvCmd
$Shortcut.Arguments = "run --python 3.13 `"$RecordScript`""
$Shortcut.Save()

Write-Host "已创建桌面快捷方式（uv 源码模式）：$ShortcutPath"
