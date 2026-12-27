# Starts `zlo serve` in a folder of its own on Windows, asks it something, and
# stops it the way the desktop app and `zlo update` do.
param([Parameter(Mandatory)][string]$Binary, [int]$Port = 43117)

$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path $Binary).Path
# A space and letters outside ASCII, as in many Windows account names.
$root = Join-Path ([IO.Path]::GetTempPath()) ("zlo smoke é " + [Guid]::NewGuid().ToString('N'))
$dataHome = Join-Path $root '.zlo'
New-Item -ItemType Directory -Path $root | Out-Null
# An empty variable is not an absent one, and $null given to .NET is empty.
function Set-Env($name, $value) {
    if ($null -eq $value) { Remove-Item "Env:$name" -ErrorAction SilentlyContinue }
    else { Set-Item "Env:$name" $value }
}
$saved = @{}
$set = @{ USERPROFILE = $root; HOME = $null; ZLO_HOME = $null; IRONCLAW_DISABLE_OS_KEYCHAIN = '1' }
foreach ($name in $set.Keys) {
    $saved[$name] = [Environment]::GetEnvironmentVariable($name)
    Set-Env $name $set[$name]
}
$out = Join-Path $root 'out.log'
$err = Join-Path $root 'err.log'
$serve = $null
try {
    $serve = Start-Process -FilePath $exe -PassThru -NoNewWindow `
        -ArgumentList 'serve', '--port', $Port, '--create-token-if-missing' `
        -RedirectStandardOutput $out -RedirectStandardError $err
    $null = $serve.Handle # keeps the exit code readable
    $health = $null
    foreach ($i in 1..600) {
        if ($serve.HasExited) { throw "serve ended at once with $($serve.ExitCode)" }
        try { $health = Invoke-WebRequest "http://127.0.0.1:$Port/api/health" -TimeoutSec 5; break }
        catch { Start-Sleep -Milliseconds 200 }
    }
    if (-not $health) { throw 'serve never became healthy' }
    Write-Host "health: $($health.StatusCode) $($health.Content)"

    $tokenFile = Join-Path $dataHome 'webui-token'
    if (-not (Test-Path -LiteralPath $tokenFile)) { throw "no $tokenFile" }
    $token = (Get-Content -LiteralPath $tokenFile -Raw).Trim()
    $threads = $null
    foreach ($i in 1..300) {
        $threads = Invoke-WebRequest "http://127.0.0.1:$Port/api/webchat/v2/threads" -TimeoutSec 10 `
            -Headers @{ Authorization = "Bearer $token" } -SkipHttpErrorCheck
        # Booting answers 503 until everything is up.
        if ($threads.StatusCode -ne 503) { break }
        Start-Sleep -Milliseconds 200
    }
    if ($threads.StatusCode -ne 200) { throw "threads: $($threads.StatusCode) $($threads.Content)" }
    Write-Host "threads: $($threads.StatusCode)"

    $stop = [Threading.EventWaitHandle]::OpenExisting("Local\zlo-stop-$($serve.Id)")
    $null = $stop.Set()
    $stop.Dispose()
    if (-not $serve.WaitForExit(30000)) { throw 'serve did not stop within 30 seconds' }
    if ($serve.ExitCode -ne 0) { throw "serve ended with $($serve.ExitCode)" }
    Write-Host 'stopped when asked'
}
catch {
    foreach ($log in $out, $err) {
        if (Test-Path -LiteralPath $log) { Write-Host "--- $log"; Get-Content -LiteralPath $log -Tail 80 | Write-Host }
    }
    throw
}
finally {
    if ($serve -and -not $serve.HasExited) { $serve.Kill($true) }
    foreach ($name in $saved.Keys) { Set-Env $name $saved[$name] }
}
