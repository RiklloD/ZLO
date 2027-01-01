<#
.SYNOPSIS
Prepares this folder for a build on Windows, as bootstrap.sh does on macOS and Linux: checks the pinned Blood
compiler, fetches the matching `ui` sources into vendor\blood (git-ignored) and applies patches\. Safe to run again.

  .\bootstrap.ps1            prepare vendor\
  .\bootstrap.ps1 -Install   also download the compiler where it is missing

The compiler lives in %USERPROFILE%\.local\blood-<version>, which this script owns; nothing is written outside it and
this folder. Building also takes git, LLVM 18 or newer (clang.exe, lld-link.exe) and the Visual Studio C++ build tools
with a Windows SDK. Works in Windows PowerShell 5.1 and in PowerShell 7.
#>
param([switch]$Install)
Set-StrictMode -Version 2
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
Set-Location -LiteralPath $PSScriptRoot

# SHA-256 of Blood's archive for Windows, as SHA256SUMS.txt of its release has it.
$BloodSha256 = 'd171ec135ccffc0ef69a218c25bcb349578775ad614adc26799cbc832d1388bb'

function Die([string]$why) { throw "bootstrap: $why" }
function Run([string]$program, [string[]]$with) {
    & $program @with
    if ($LASTEXITCODE -ne 0) { Die "$program $($with -join ' ') ended with $LASTEXITCODE" }
}
$utf8 = New-Object System.Text.UTF8Encoding $false
function Read-Text([string]$path) { [IO.File]::ReadAllText((Join-Path $PSScriptRoot $path), $utf8) }
function Write-Text([string]$path, [string]$text) { [IO.File]::WriteAllText((Join-Path $PSScriptRoot $path), $text, $utf8) }

# The versions are the ones of bootstrap.sh, so that there is one place to raise them.
$script = Read-Text 'bootstrap.sh'
function Pinned([string]$name) {
    if ($script -notmatch "(?m)^$name=(\S+)\s*$") { Die "bootstrap.sh does not say $name" }
    $Matches[1]
}
$version = Pinned 'BLOOD_VERSION'
$rev = Pinned 'BLOOD_REV'
$repo = Pinned 'BLOOD_REPO'
if ($script -notmatch '(?m)^VENDOR_PATHS=\(([^)]+)\)') { Die 'bootstrap.sh does not say VENDOR_PATHS' }
$paths = @($Matches[1] -split '\s+' | Where-Object { $_ })
$tools = Join-Path $env:USERPROFILE ".local\blood-$version"

if ($Install -and -not (Test-Path -LiteralPath (Join-Path $tools 'bin\blood.exe'))) {
    # Windows PowerShell 5.1 begins with protocols GitHub no longer speaks.
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    $work = Join-Path ([IO.Path]::GetTempPath()) ("zlo-blood-" + [Guid]::NewGuid().ToString('n'))
    New-Item -ItemType Directory -Path $work | Out-Null
    try {
        $zip = Join-Path $work 'blood.zip'
        Invoke-WebRequest -UseBasicParsing -Uri "$repo/releases/download/v$version/blood-$version-windows-x86_64.zip" -OutFile $zip
        $sum = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($sum -ne $BloodSha256) { Die "the downloaded compiler is not the one this script knows (SHA-256 $sum)" }
        $out = Join-Path $work 'out'
        Expand-Archive -LiteralPath $zip -DestinationPath $out
        # The compiler finds its standard library in share\, beside bin\: the archive is kept as it is.
        foreach ($part in 'bin\blood.exe', 'share\blood\std-store') {
            if (-not (Test-Path -LiteralPath (Join-Path $out $part))) { Die "the downloaded archive has no $part" }
        }
        # Whole or not there: a download cut short never looks installed.
        New-Item -ItemType Directory -Force -Path (Split-Path $tools) | Out-Null
        if (Test-Path -LiteralPath $tools) { Remove-Item -LiteralPath $tools -Recurse -Force }
        if (Test-Path -LiteralPath "$tools.new") { Remove-Item -LiteralPath "$tools.new" -Recurse -Force }
        Copy-Item -LiteralPath $out -Destination "$tools.new" -Recurse
        Rename-Item -LiteralPath "$tools.new" -NewName (Split-Path $tools -Leaf)
    } finally { Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue }
}

$blood = $env:BLOOD
if (-not $blood) {
    foreach ($at in (Join-Path $tools 'bin\blood.exe'), (Join-Path $env:USERPROFILE '.blood\bin\blood.exe')) {
        if (-not $blood -and (Test-Path -LiteralPath $at)) { $blood = $at }
    }
}
if (-not $blood) { $found = Get-Command blood.exe -ErrorAction SilentlyContinue; if ($found) { $blood = $found.Source } }
if (-not $blood) { Die "Blood $version is not installed; run .\bootstrap.ps1 -Install" }
$said = (& $blood --version) -join ' '
if (-not "$said ".Contains("blood $version ")) { Die "$blood is not version $version" }

# What vendor\ was made from: the revision, the exact patches and these scripts.
$hash = [Security.Cryptography.SHA256]::Create()
$all = New-Object IO.MemoryStream
$from = @(Get-ChildItem -LiteralPath 'patches' -File | Where-Object { $_.Extension -in '.patch', '.inc' } | Sort-Object Name | ForEach-Object { $_.FullName })
foreach ($file in $from + (Join-Path $PSScriptRoot 'bootstrap.sh') + (Join-Path $PSScriptRoot 'bootstrap.ps1')) {
    $bytes = [IO.File]::ReadAllBytes($file)
    $all.Write($bytes, 0, $bytes.Length)
}
$stamp = "$rev windows " + ([BitConverter]::ToString($hash.ComputeHash($all.ToArray())) -replace '-', '').ToLowerInvariant()

$have = ''
if (Test-Path -LiteralPath 'vendor\.stamp') { $have = (Read-Text 'vendor\.stamp').Trim() }
if ($have -ne $stamp) {
    if (-not (Get-Command git -ErrorAction SilentlyContinue)) { Die 'git is missing: winget install Git.Git' }
    if (Test-Path -LiteralPath 'vendor') { Remove-Item -LiteralPath 'vendor' -Recurse -Force }
    New-Item -ItemType Directory -Path 'vendor' | Out-Null
    Run git @('init', '-q', 'vendor/blood')
    # Git for Windows would write CRLF by itself, and the patches would no longer apply.
    foreach ($set in @('core.autocrlf', 'false'), @('core.eol', 'lf'), @('core.longpaths', 'true'), @('core.safecrlf', 'false')) { Run git (@('-C', 'vendor/blood', 'config') + $set) }
    Run git @('-C', 'vendor/blood', 'remote', 'add', 'origin', $repo)
    Run git (@('-C', 'vendor/blood', 'sparse-checkout', 'set', '--no-cone') + $paths)
    Run git @('-C', 'vendor/blood', 'fetch', '-q', '--depth', '1', '--filter=blob:none', 'origin', $rev)
    Run git @('-C', 'vendor/blood', 'checkout', '-q', 'FETCH_HEAD')
    foreach ($p in $from | Where-Object { $_.EndsWith('.patch') }) { Run git @('-C', 'vendor/blood', 'apply', '--whitespace=nowarn', $p) }
    # What 0039-ui-windows.patch says of the compiled shaders.
    Copy-Item -LiteralPath 'patches\win-shaders_dxil.inc' -Destination 'vendor\blood\pkg\ui\win\shaders_dxil.inc'
    # Blood's own tests and other platforms' packages are not part of ZLO's build.
    Get-ChildItem -LiteralPath 'vendor\blood\pkg' -Recurse -File -Filter '*_tests.blood' | Remove-Item -Force
    Remove-Item -LiteralPath 'vendor\blood\.git' -Recurse -Force
    foreach ($gone in 'android', 'examples', 'web', 'terminal', 'inbox', 'desktop') {
        $at = "vendor\blood\pkg\ui\$gone"
        if (Test-Path -LiteralPath $at) { Remove-Item -LiteralPath $at -Recurse -Force }
    }
    # A member of this workspace names its files relative to it, not to Blood's, and has the packages beside it from Blood.
    foreach ($file in Get-ChildItem -LiteralPath 'vendor\blood\pkg' -Recurse -File -Filter 'package.blood') {
        $lines = [IO.File]::ReadAllText($file.FullName, $utf8).Split("`n")
        $kept = @($lines | Where-Object { $_ -notmatch '^ *test_deps:' -and $_ -notmatch '^ *test_caps:' -and -not $_.Contains('Batch { name: "tests"') })
        [IO.File]::WriteAllText($file.FullName, (($kept -join "`n").Replace('"pkg/', '"vendor/blood/pkg/') -replace 'Dep \{ name: "(color|gpu|motion)" \}', 'Dep { name: "$1", source: .Blood }'), $utf8)
    }
    Write-Text 'vendor\.stamp' "$stamp`n"
}

# The plain dependencies, at the versions and hashes in package.lock. Only a machine that has not built ZLO before
# downloads anything.
& $blood pkg fetch | Out-Null
if ($LASTEXITCODE -ne 0) { Die 'the packages in package.lock could not be fetched' }
Write-Host "ready: $said"
# For build-windows.ps1.
$env:BLOOD = $blood
