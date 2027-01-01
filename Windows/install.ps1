# Installs Search for this user: the exe, a Start menu shortcut and an entry in
# Settings > Apps. Run after build.bat. -Uninstall takes them away again;
# bookmarks and history in %LOCALAPPDATA%\Search are left alone.
param([switch]$Uninstall)
$ErrorActionPreference = 'Stop'
$dir = Join-Path $env:LOCALAPPDATA 'Programs\Search'
$exe = Join-Path $dir 'Search.exe'
$link = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Search.lnk'
$key = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Search'

if ($Uninstall) {
    Remove-Item $link, $key -Force -ErrorAction SilentlyContinue
    Remove-Item $dir -Recurse -Force -ErrorAction SilentlyContinue
    return
}

$built = Join-Path $PSScriptRoot 'build\Search.exe'
if (-not (Test-Path $built)) { throw 'build\Search.exe is missing. Run build.bat first.' }
New-Item -ItemType Directory -Force $dir | Out-Null
Copy-Item $built $exe -Force
Copy-Item $PSCommandPath (Join-Path $dir 'install.ps1') -Force

$shortcut = (New-Object -ComObject WScript.Shell).CreateShortcut($link)
$shortcut.TargetPath = $exe
$shortcut.Save()

New-Item $key -Force | Out-Null
$remove = "powershell -NoProfile -ExecutionPolicy Bypass -File `"$dir\install.ps1`" -Uninstall"
Set-ItemProperty $key DisplayName 'Search'
Set-ItemProperty $key DisplayIcon $exe
Set-ItemProperty $key InstallLocation $dir
Set-ItemProperty $key UninstallString $remove
Write-Output "Installed to $dir"
