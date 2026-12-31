param([switch]$Build)
$ErrorActionPreference = 'Stop'
Push-Location (Split-Path $PSScriptRoot)
$server = $null
try {
    if (!(Test-Path .env)) { throw 'Falta .env. Ejecuta .\scripts\setup.ps1 primero.' }
    $addr = $env:SERVER_ADDR
    if (!$addr) { $addr = ((Get-Content .env | Where-Object { $_ -match '^SERVER_ADDR=' }) -split '=',2)[1] }
    if ($addr -notmatch '^127\.0\.0\.1:\d+$') { throw 'Se requiere SERVER_ADDR=127.0.0.1:puerto' }
    $cargo = (Get-Command cargo.exe -ErrorAction SilentlyContinue).Source
    if (!$cargo) { $cargo = Join-Path $HOME '.cargo/bin/cargo.exe' }
    $target = (& $cargo metadata --no-deps --format-version 1 | ConvertFrom-Json).target_directory
    $desktop = Join-Path $target 'debug/libremusic.exe'
    $backend = Join-Path $target 'debug/server.exe'
    if ($Build -or !(Test-Path $desktop) -or !(Test-Path $backend)) {
        npm.cmd --prefix apps/desktop ci --no-fund
        if ($LASTEXITCODE) { throw 'No se pudieron instalar las dependencias.' }
        npm.cmd --prefix apps/desktop audit --omit=dev
        if ($LASTEXITCODE) { throw 'Se detectaron vulnerabilidades en dependencias del frontend.' }
        npm.cmd --prefix apps/desktop run build
        if ($LASTEXITCODE) { throw 'Error compilando la interfaz.' }
        & $cargo build --locked -p server -p libremusic --features libremusic/custom-protocol
        if ($LASTEXITCODE) { throw 'Error compilando LibreMusic.' }
    }
    $server = Start-Process $backend -NoNewWindow -PassThru
    curl.exe -fsS --max-time 5 --retry 3 --retry-connrefused "http://$addr/health" | Out-Null
    if ($LASTEXITCODE -or $server.HasExited) { throw 'No se pudo iniciar el servidor local. Comprueba el puerto.' }
    Start-Process $desktop -Wait
} finally {
    if ($server -and !$server.HasExited) { $server.Kill(); $server.WaitForExit() }
    Pop-Location
}
