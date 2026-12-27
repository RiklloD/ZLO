# Packs a build as the release does, installs it with install.ps1, uses it,
# installs over it while it runs, and uninstalls it. Changes this account's
# registry and Start menu, so only for a CI runner.
#
#   -Stage     the folder with zlo-backend.exe and window\ZLO.exe
#   -Hidden    does not open the app's window (a runner without a display)
param([Parameter(Mandatory)][string]$Stage, [switch]$Hidden)

$ErrorActionPreference = 'Stop'
if ($env:CI -ne 'true') { throw 'This installs and uninstalls ZLO; run it in CI only.' }
$installer = Join-Path $PSScriptRoot '..\..\install.ps1'
$root = Join-Path ([IO.Path]::GetTempPath()) ("zlo-install-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $root | Out-Null
$archive = Join-Path $root 'zlo.tar.gz'
& "$env:SystemRoot\System32\tar.exe" -C $Stage -czf $archive zlo-backend.exe window
if ($LASTEXITCODE -ne 0) { throw 'could not pack the build' }

$env:ZLO_ARCHIVE = $archive
$env:ZLO_NO_START = '1'
$env:ZLO_HOME = Join-Path $root 'home'
$env:IRONCLAW_DISABLE_OS_KEYCHAIN = '1'
$dir = Join-Path $env:LOCALAPPDATA 'Programs\ZLO'
$uninstall = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\ZLO'
$shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'ZLO.lnk'

function Must($what, $ok) { if (-not $ok) { throw "not so: $what" }; Write-Host "ok: $what" }
function UserPath { [Environment]::GetEnvironmentVariable('Path', 'User') -split ';' }
# In Windows PowerShell 5.1, which every Windows has.
function Install-It {
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File $installer
    if ($LASTEXITCODE -ne 0) { throw "install.ps1 ended with $LASTEXITCODE" }
}

Install-It
foreach ($file in 'ZLO.exe', 'zlo-backend.exe', 'bin\zlo.exe', 'uninstall.ps1') {
    Must "$file is installed" (Test-Path (Join-Path $dir $file))
}
Must 'the Start menu has ZLO' (Test-Path $shortcut)
Must 'Settings > Apps has ZLO' (Test-Path $uninstall)
Must 'zlo is on the PATH' ((UserPath) -contains "$dir\bin")
$version = & "$dir\bin\zlo.exe" --version
Must "zlo answers ($version)" ($version -like 'zlo *')
$update = & "$dir\bin\zlo.exe" update --check 2>&1 | Out-String
Write-Host $update

if (-not $Hidden) {
    $app = Start-Process -FilePath "$dir\ZLO.exe" -PassThru
    foreach ($i in 1..300) {
        if ($app.HasExited) { break }
        $backend = Get-Process -Name 'zlo-backend' -ErrorAction SilentlyContinue
        $app.Refresh()
        if ($backend -and $app.MainWindowHandle -ne 0) { break }
        Start-Sleep -Milliseconds 200
    }
    Get-Content (Join-Path $env:LOCALAPPDATA 'ZLO\Logs\zlo.log') -Tail 40 -ErrorAction SilentlyContinue | Write-Host
    Must 'ZLO runs' (-not $app.HasExited)
    Must 'it has a window' ($app.MainWindowHandle -ne 0)
    Must 'it started its backend' ([bool]$backend)
}

Install-It
Must 'installing again adds nothing to PATH' (@((UserPath) -eq "$dir\bin").Count -eq 1)
Must 'the ZLO that ran was closed' (-not (Get-Process -Name 'ZLO', 'zlo-backend' -ErrorAction SilentlyContinue))

$command = (Get-ItemProperty $uninstall).UninstallString
cmd /d /c $command
Must 'the folder is gone' (-not (Test-Path $dir))
Must 'the Start menu entry is gone' (-not (Test-Path $shortcut))
Must 'the entry under Apps is gone' (-not (Test-Path $uninstall))
Must 'PATH is as before' ((UserPath) -notcontains "$dir\bin")
