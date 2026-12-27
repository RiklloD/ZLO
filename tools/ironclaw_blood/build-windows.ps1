<#
.SYNOPSIS
Builds the ZLO window on Windows and lays its files out in a folder, as install-linux.sh --stage does on Linux.

  .\build-windows.ps1 -Stage C:\path\to\folder
  .\build-windows.ps1 -Stage C:\path\to\folder -Light    marks it as the window only, for a backend on another computer

  <Stage>\ZLO.exe        the window
  <Stage>\assets\        its fonts, icons, logos and pictures
  <Stage>\vcruntime140.dll   Microsoft's C runtime, which a fresh Windows does not have

Beside them the installer puts zlo-backend.exe, the backend, which the window starts and stops. Needs what
bootstrap.ps1 lists; that script is run first and downloads the Blood compiler when it is missing. Works in Windows
PowerShell 5.1 and in PowerShell 7.
#>
param([Parameter(Mandatory = $true)][string]$Stage, [switch]$Light)
Set-StrictMode -Version 2
$ErrorActionPreference = 'Stop'
$Stage = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Stage)
Set-Location -LiteralPath $PSScriptRoot

function Die([string]$why) { throw "build-windows: $why" }

if ($env:OS -ne 'Windows_NT') { Die 'this script is for Windows; on Linux use install-linux.sh, on macOS bundle.sh' }
if (-not [Environment]::Is64BitProcess) { Die 'run this in a 64-bit PowerShell' }
. (Join-Path $PSScriptRoot 'windows\stamp.ps1')
& (Join-Path $PSScriptRoot 'bootstrap.ps1') -Install

$about = [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'app\package.blood'))
if ($about -notmatch '(?m)^ *version: "([0-9]+(?:\.[0-9]+)*)"') { Die 'app\package.blood names no version' }
$version = $Matches[1]

# A computer without AVX2 runs it too; Blood would otherwise build for the newer ones only.
$cpu = $env:BLOOD_CPU
if (-not $cpu) { $env:BLOOD_CPU = 'x86-64' }
New-Item -ItemType Directory -Force -Path 'build' | Out-Null
$built = Join-Path $PSScriptRoot 'build\ZLO.exe'
try {
    & $env:BLOOD build zlo.main -o 'build/ZLO.exe'
    if ($LASTEXITCODE -ne 0) { Die "the window did not build (blood ended with $LASTEXITCODE)" }
    # What earlier versions left in the compiler's store: one build is 2 GB.
    & $env:BLOOD cache prune --max-gb 5 | Out-Null
} finally { $env:BLOOD_CPU = $cpu }
Set-ZloStamp -Path $built -Icon (Join-Path $PSScriptRoot 'windows\icon.ico') -Version $version

# Microsoft lets a program bring this one file along. The build tools have it to give away; else the copy they installed
# for themselves is the same.
function Find-Runtime {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (Test-Path -LiteralPath $vswhere) {
        foreach ($at in @(& $vswhere -products * -prerelease -sort -property installationPath)) {
            $found = @(Get-ChildItem -Path (Join-Path $at 'VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT\vcruntime140.dll') -ErrorAction SilentlyContinue | Sort-Object { $_.VersionInfo.FileVersionRaw } -Descending)
            if ($found.Count) { return $found[0].FullName }
        }
    }
    $own = Join-Path $env:SystemRoot 'System32\vcruntime140.dll'
    if (Test-Path -LiteralPath $own) { return $own }
    Die 'vcruntime140.dll is nowhere: install the Visual Studio C++ build tools'
}

# Laid out beside the folder first, so that a build that fails leaves the one that is there alone.
$new = "$Stage.new-$PID"
if (Test-Path -LiteralPath $new) { Remove-Item -LiteralPath $new -Recurse -Force }
try {
    New-Item -ItemType Directory -Force -Path (Join-Path $new 'assets') | Out-Null
    Copy-Item -LiteralPath $built -Destination (Join-Path $new 'ZLO.exe')
    foreach ($part in 'fonts', 'icons', 'logos', 'shaders', 'icon.svg', 'icon.png') { Copy-Item -LiteralPath "assets\$part" -Destination (Join-Path $new 'assets') -Recurse }
    Copy-Item -LiteralPath 'vendor\blood\LICENSE' -Destination (Join-Path $new 'LICENSE-blood')
    Copy-Item -LiteralPath 'vendor\blood\THIRD-PARTY-NOTICES.md' -Destination (Join-Path $new 'THIRD-PARTY-NOTICES-blood.md')
    Copy-Item -LiteralPath (Find-Runtime) -Destination (Join-Path $new 'vcruntime140.dll')
    if ($Light) { New-Item -ItemType File -Path (Join-Path $new 'zlo-light') | Out-Null }

    # One picture from the finished app: a program that lacks a library or an asset is found here, not when the person
    # opens it.
    $first = Join-Path $new 'first.png'
    $ran = Start-Process -FilePath (Join-Path $new 'ZLO.exe') -ArgumentList '--scene', 'mission-now', '--snap', "`"$first`"" -PassThru -NoNewWindow `
        -RedirectStandardOutput "$new-out.log" -RedirectStandardError "$new-err.log"
    $null = $ran.Handle   # without it Windows PowerShell forgets the exit code
    if (-not $ran.WaitForExit(180000)) { $ran.Kill(); Die 'the finished window drew nothing in three minutes' }
    if ($ran.ExitCode -ne 0 -or -not (Test-Path -LiteralPath $first) -or (Get-Item -LiteralPath $first).Length -eq 0) {
        Get-Content -LiteralPath "$new-out.log", "$new-err.log" | Write-Host
        Die "the finished window draws nothing (it ended with $($ran.ExitCode))"
    }
    if ($env:ZLO_KEEP_SNAP) { Copy-Item -LiteralPath $first -Destination $env:ZLO_KEEP_SNAP }
    Remove-Item -LiteralPath $first

    # Into the folder asked for, beside what else is there (a zlo-backend.exe, say).
    New-Item -ItemType Directory -Force -Path $Stage | Out-Null
    foreach ($item in Get-ChildItem -LiteralPath $new -Force) {
        $to = Join-Path $Stage $item.Name
        if (Test-Path -LiteralPath $to) { Remove-Item -LiteralPath $to -Recurse -Force }
        Move-Item -LiteralPath $item.FullName -Destination $to
    }
} finally {
    Remove-Item -LiteralPath $new, "$new-out.log", "$new-err.log" -Recurse -Force -ErrorAction SilentlyContinue
}
Write-Host "Built the window in $Stage ($version)"
