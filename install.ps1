# Install ZLO on Windows 10 (1809 or later) or Windows 11, 64-bit:
#
#   irm https://raw.githubusercontent.com/RiklloD/ZLO/main/install.ps1 | iex
#
# Downloads the latest prebuilt ZLO, checks its SHA-256, and installs it for
# this user only (no administrator needed):
#
#   %LOCALAPPDATA%\Programs\ZLO\ZLO.exe           the app, also in the Start menu
#   %LOCALAPPDATA%\Programs\ZLO\zlo-backend.exe   what the app runs
#   %LOCALAPPDATA%\Programs\ZLO\bin\zlo.exe       the `zlo` command; bin goes on your PATH
#   %USERPROFILE%\.zlo                            ZLO's data, made on the first start
#
# Later:
#
#   zlo update        install the latest ZLO
#   zlo doctor        check this installation
#   Settings > Apps > ZLO > Uninstall (your data in .zlo stays)
#
# Running this command again also updates.
#
#   $env:ZLO_INSTALL_DIR     install there instead
#   $env:ZLO_ARCHIVE         install this archive instead of downloading one
#   $env:ZLO_NO_MODIFY_PATH  1: leave PATH alone
#   $env:ZLO_NO_START        1: do not open ZLO afterwards
#
# Works in Windows PowerShell 5.1 and in PowerShell 7.

# Everything runs from this function, so a cut-off download runs nothing.
function Install-Zlo {
    $ErrorActionPreference = 'Stop'
    # The progress bar makes a download in PowerShell 5.1 many times slower.
    $ProgressPreference = 'SilentlyContinue'
    [Net.ServicePointManager]::SecurityProtocol =
        [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    $repo = 'RiklloD/ZLO'
    $releases = "https://github.com/$repo/releases/download"
    $key = 'windows-x86_64-desktop'

    function Say($text) { Write-Host "zlo: $text" }

    if ([Environment]::OSVersion.Platform -ne 'Win32NT') {
        throw 'This installer is for Windows. On macOS and Linux see the README.'
    }
    if (-not [Environment]::Is64BitOperatingSystem) { throw 'ZLO needs a 64-bit Windows.' }
    if ([Environment]::OSVersion.Version.Build -lt 17763) {
        throw 'ZLO needs Windows 10 version 1809 or later.'
    }

    $dir = $env:ZLO_INSTALL_DIR
    if (-not $dir) { $dir = Join-Path $env:LOCALAPPDATA 'Programs\ZLO' }
    $dir = [IO.Path]::GetFullPath($dir).TrimEnd('\')
    if ((Test-Path -LiteralPath $dir) -and
        (Get-ChildItem -LiteralPath $dir -Force | Select-Object -First 1) -and
        -not (Test-Path -LiteralPath (Join-Path $dir 'zlo-backend.exe'))) {
        throw "$dir holds something that is not ZLO. Set ZLO_INSTALL_DIR to another folder."
    }

    $parent = Split-Path -Parent $dir
    New-Item -ItemType Directory -Force -Path $parent | Out-Null
    # Beside the install folder, so the files are renamed into place.
    $work = Join-Path $parent (".zlo-install-" + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $work | Out-Null
    try {
        $archive = $env:ZLO_ARCHIVE
        if (-not $archive) {
            Say 'looking for the latest ZLO'
            $manifest = Invoke-RestMethod -UseBasicParsing "$releases/zlo-latest/manifest.json"
            $artifact = $manifest.artifacts.$key
            if (-not $artifact) { throw "The latest ZLO release has no Windows build ($key)." }
            $uri = $null
            if (-not [Uri]::TryCreate($artifact.url, [UriKind]::Absolute, [ref]$uri) -or
                $uri.Scheme -ne 'https' -or
                $uri.Host -ne 'github.com' -or
                $uri.UserInfo -or
                $artifact.url.Contains('..') -or
                -not $uri.AbsolutePath.StartsWith("/$repo/releases/download/")) {
                throw "The release names a download outside $repo; nothing was installed."
            }
            if ($artifact.sha256 -notmatch '^[0-9a-fA-F]{64}$') {
                throw 'The release manifest has an invalid SHA-256 checksum; nothing was installed.'
            }
            $archive = Join-Path $work 'zlo.tar.gz'
            Say "downloading ZLO $($manifest.version) ($($manifest.commit.Substring(0, 9)))"
            Invoke-WebRequest -UseBasicParsing $artifact.url -OutFile $archive
            $sha = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash
            if ($sha -ne $artifact.sha256) {
                throw 'The download does not match its SHA-256 checksum; nothing was installed.'
            }
        }

        $staged = Join-Path $work 'staged'
        New-Item -ItemType Directory -Path $staged | Out-Null
        # Windows' own tar: Git's, often first on PATH, reads `C:` as a host.
        $tar = Join-Path $env:SystemRoot 'System32\tar.exe'
        & $tar -xzf $archive -C $staged
        if ($LASTEXITCODE -ne 0) { throw 'The download could not be unpacked.' }
        $backend = Join-Path $staged 'zlo-backend.exe'
        $window = Join-Path $staged 'window'
        foreach ($file in $backend, (Join-Path $window 'ZLO.exe')) {
            if (-not (Test-Path -LiteralPath $file)) { throw "The download has no $(Split-Path -Leaf $file)." }
        }
        & $backend --version | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'The downloaded ZLO does not start on this computer.' }

        $installed = Join-Path $dir 'zlo-backend.exe'
        # Its supervisor would start the backend again under our hands.
        $service = $false
        $listening = $null
        if ([Threading.EventWaitHandle]::TryOpenExisting('Local\zlo-service-stop', [ref]$listening)) {
            $listening.Dispose()
            if (Test-Path -LiteralPath $installed) {
                $service = $true
                & $installed service stop | Out-Null
            }
        }
        Stop-Zlo $dir

        $bin = Join-Path $dir 'bin'
        New-Item -ItemType Directory -Force -Path $bin | Out-Null
        # The assets folder belongs to the install whole: no leftovers of the
        # version before.
        $assets = Join-Path $dir 'assets'
        if (Test-Path -LiteralPath $assets) { Remove-Item -LiteralPath $assets -Recurse -Force }
        foreach ($item in Get-ChildItem -LiteralPath $window -Force) {
            Move-Item -LiteralPath $item.FullName -Destination (Join-Path $dir $item.Name) -Force
        }
        Move-Item -LiteralPath $backend -Destination $installed -Force
        # `zlo` in a folder of its own: in $dir it would be ZLO.exe, the app.
        $command = Join-Path $bin 'zlo.exe'
        if (Test-Path -LiteralPath $command) { Remove-Item -LiteralPath $command -Force }
        try { New-Item -ItemType HardLink -Path $command -Value $installed | Out-Null }
        catch { Copy-Item -LiteralPath $installed -Destination $command }
    }
    finally {
        Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
    }

    $app = Join-Path $dir 'ZLO.exe'
    $shell = New-Object -ComObject WScript.Shell
    $shortcut = $shell.CreateShortcut((Join-Path ([Environment]::GetFolderPath('Programs')) 'ZLO.lnk'))
    $shortcut.TargetPath = $app
    $shortcut.WorkingDirectory = $dir
    $shortcut.Description = 'ZLO'
    $shortcut.Save()

    Write-Uninstaller $dir $app $installed

    if ($service) { & $installed service start | Out-Null }

    # `zlo update` and the app follow the same release.
    & $command update enable --release | Out-Null
    if ($LASTEXITCODE -ne 0) {
        Write-Warning 'zlo: could not turn on self-update; run this installer again to update.'
    }

    Say "installed $dir"
    if ($env:ZLO_NO_MODIFY_PATH -eq '1') {
        Say "add $bin to your PATH to use ``zlo``"
    }
    elseif (Add-ToUserPath $bin) {
        Say '`zlo` works in new terminal windows'
    }
    # For the rest of this session too.
    if (($env:Path -split ';') -notcontains $bin) { $env:Path = "$env:Path;$bin" }

    if (-not (Test-GitShell)) {
        Write-Warning ('zlo: agents need Git for Windows, whose shell runs their commands. ' +
            'Install it with: winget install --id Git.Git -e')
    }
    if ($env:ZLO_NO_START -ne '1') {
        Start-Process -FilePath $app
        Say 'ZLO is open: its setup connects your agents.'
    }
}

# Ask a ZLO that runs from $dir to quit, and end what is still there after a
# while: Windows replaces no running program. Every ZLO elsewhere is left alone.
function Stop-Zlo($dir) {
    $running = {
        Get-Process -Name 'ZLO', 'zlo-backend' -ErrorAction SilentlyContinue |
            Where-Object { $_.Path -and $_.Path.StartsWith("$dir\", 'OrdinalIgnoreCase') }
    }
    $found = @(& $running)
    if (-not $found) { return }
    Write-Host 'zlo: closing the ZLO that runs now'
    foreach ($process in $found | Where-Object { $_.MainWindowHandle -ne 0 }) {
        $process.CloseMainWindow() | Out-Null
    }
    foreach ($process in $found) {
        # The backend listens under this name for a request to stop.
        $signal = $null
        if ([Threading.EventWaitHandle]::TryOpenExisting("Local\zlo-stop-$($process.Id)", [ref]$signal)) {
            $signal.Set() | Out-Null
            $signal.Dispose()
        }
    }
    for ($i = 0; $i -lt 50 -and @(& $running); $i++) { Start-Sleep -Milliseconds 200 }
    @(& $running) | Stop-Process -Force -ErrorAction SilentlyContinue
    for ($i = 0; $i -lt 50 -and @(& $running); $i++) { Start-Sleep -Milliseconds 200 }
}

# Put $bin on the user's PATH; whether it had to be added. Written as the
# registry holds it: read through [Environment], the percent signs in other entries
# would be expanded for good.
function Add-ToUserPath($bin) {
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
    try {
        $path = [string]$key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
        if (($path -split ';' | ForEach-Object { $_.TrimEnd('\') }) -contains $bin) { return $false }
        $parts = @($path.TrimEnd(';'), $bin) | Where-Object { $_ }
        $key.SetValue('Path', ($parts -join ';'), 'ExpandString')
    }
    finally { $key.Dispose() }
    # Setting any variable this way tells running programs that they changed.
    [Environment]::SetEnvironmentVariable('ZLO_PATH_CHANGED', $null, 'User')
    return $true
}

function Test-GitShell {
    $candidates = @(
        "$env:ProgramFiles\Git\bin\sh.exe",
        "$env:LOCALAPPDATA\Programs\Git\bin\sh.exe"
    )
    $git = Get-Command git.exe -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($git) {
        $candidates += Join-Path (Split-Path -Parent (Split-Path -Parent $git.Source)) 'bin\sh.exe'
    }
    [bool]($candidates | Where-Object { Test-Path -LiteralPath $_ })
}

# What Settings > Apps shows and runs.
function Write-Uninstaller($dir, $app, $backend) {
    $script = Join-Path $dir 'uninstall.ps1'
    $quoted = $dir.Replace("'", "''")
    $lines = @(
        '# Removes ZLO from this computer. Your data (%USERPROFILE%\.zlo) stays.',
        "`$dir = '$quoted'",
        "function Stop-Zlo {${function:Stop-Zlo}}",
        '& (Join-Path $dir "zlo-backend.exe") service uninstall 2>$null | Out-Null',
        'Stop-Zlo $dir',
        '$bin = Join-Path $dir "bin"',
        '$key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey("Environment", $true)',
        '$path = [string]$key.GetValue("Path", "", "DoNotExpandEnvironmentNames")',
        '$kept = @($path -split ";" | Where-Object { $_ -and $_.TrimEnd("\") -ne $bin }) -join ";"',
        'if ($kept -ne $path) {',
        '    $key.SetValue("Path", $kept, "ExpandString")',
        '    [Environment]::SetEnvironmentVariable("ZLO_PATH_CHANGED", $null, "User")',
        '}',
        'Remove-Item (Join-Path ([Environment]::GetFolderPath("Programs")) "ZLO.lnk") -ErrorAction SilentlyContinue',
        'Remove-Item "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\ZLO" -Recurse -ErrorAction SilentlyContinue',
        'Set-Location $env:TEMP',
        '# What the app itself adds to the registry.',
        'Remove-ItemProperty "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "ZLO" -ErrorAction SilentlyContinue',
        'Remove-Item "HKCU:\Software\Classes\AppUserModelId\ZLO" -Recurse -ErrorAction SilentlyContinue',
        '# Only what the installer put there: the folder stays while it holds more.',
        'foreach ($name in "ZLO.exe", "zlo-backend.exe", "vcruntime140.dll", "bin", "assets", "LICENSE-blood",',
        '        "THIRD-PARTY-NOTICES-blood.md", "uninstall.ps1") {',
        '    Remove-Item -LiteralPath (Join-Path $dir $name) -Recurse -Force -ErrorAction SilentlyContinue',
        '}',
        'Get-ChildItem -LiteralPath $dir -Filter "*.zlo-old-*" | Remove-Item -Force -ErrorAction SilentlyContinue',
        'if (-not (Get-ChildItem -LiteralPath $dir -Force)) { Remove-Item -LiteralPath $dir -Force }'
    )
    # With a mark in front: PowerShell 5.1 reads a plain UTF-8 file as ANSI.
    [IO.File]::WriteAllLines($script, $lines, (New-Object Text.UTF8Encoding $true))

    $version = ((& $backend --version) -split ' ')[-1]
    $entry = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\ZLO'
    New-Item -Path $entry -Force | Out-Null
    $powershell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    $values = @{
        DisplayName     = 'ZLO'
        DisplayIcon     = $app
        DisplayVersion  = $version
        Publisher       = 'ZLO'
        InstallLocation = $dir
        UninstallString = "`"$powershell`" -NoProfile -ExecutionPolicy Bypass -File `"$script`""
    }
    foreach ($name in $values.Keys) {
        New-ItemProperty -Path $entry -Name $name -Value $values[$name] -PropertyType String -Force | Out-Null
    }
    foreach ($name in 'NoModify', 'NoRepair') {
        New-ItemProperty -Path $entry -Name $name -Value 1 -PropertyType DWord -Force | Out-Null
    }
}

Install-Zlo
