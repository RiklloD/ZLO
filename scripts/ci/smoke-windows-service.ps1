# Installs the ZLO backend as what starts at sign-in, starts and stops it, and
# removes it again. Writes to this account's registry, so only for a CI runner.
param([Parameter(Mandatory)][string]$Binary)

$ErrorActionPreference = 'Stop'
if ($env:CI -ne 'true') { throw 'This changes what starts at sign-in; run it in CI only.' }
$exe = (Resolve-Path $Binary).Path
$env:ZLO_HOME = Join-Path ([IO.Path]::GetTempPath()) ("zlo-service-" + [Guid]::NewGuid().ToString('N'))
$env:IRONCLAW_DISABLE_OS_KEYCHAIN = '1'

function Zlo {
    Write-Host "> zlo $args"
    $text = & $exe @args 2>&1 | Out-String
    Write-Host $text
    if ($LASTEXITCODE -ne 0) { throw "zlo $args ended with $LASTEXITCODE" }
    $text
}
function Expect($text, $pattern) { if ($text -notmatch $pattern) { throw "expected $pattern" } }
function Healthy {
    try { (Invoke-WebRequest 'http://127.0.0.1:3000/api/health' -TimeoutSec 5).StatusCode -eq 200 }
    catch { $false }
}

try {
    Zlo config init | Out-Null
    # What `zlo onboard` or the desktop app makes: `serve` asks for a token.
    [IO.File]::WriteAllText((Join-Path $env:ZLO_HOME 'webui-token'), [Guid]::NewGuid().ToString('N') + [Guid]::NewGuid().ToString('N'))
    Zlo service install | Out-Null
    $run = Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    Expect $run.'ZLO backend' 'service run --detach'
    Zlo service start | Out-Null
    foreach ($i in 1..300) { if (Healthy) { break }; Start-Sleep -Milliseconds 200 }
    if (-not (Healthy)) { throw 'the service is not healthy' }
    Expect (Zlo service status) 'running'
    Zlo service stop | Out-Null
    if (Healthy) { throw 'the backend still answers after `service stop`' }

    # What Windows itself runs at sign-in.
    cmd /d /c $run.'ZLO backend'
    foreach ($i in 1..300) { if (Healthy) { break }; Start-Sleep -Milliseconds 200 }
    if (-not (Healthy)) { throw 'the sign-in command did not start the service' }
    Zlo service uninstall | Out-Null
    if (Healthy) { throw 'the backend still answers after `service uninstall`' }
    $run = Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    if ($run.PSObject.Properties.Name -contains 'ZLO backend') { throw 'the sign-in entry is still there' }
}
catch {
    Get-ChildItem -Path $env:ZLO_HOME -Recurse -Filter 'serve.std*.log' -ErrorAction SilentlyContinue |
        ForEach-Object { Write-Host "--- $_"; Get-Content $_ -Tail 60 | Write-Host }
    & $exe service uninstall
    throw
}
