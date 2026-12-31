param(
    [Parameter(ParameterSetName='Library')][long]$TrackId = 0,
    [Parameter(Mandatory,ParameterSetName='File')][string]$File,
    [Parameter(Mandatory,ParameterSetName='Pick')][switch]$Pick
)
$ErrorActionPreference = 'Stop'
Push-Location (Split-Path $PSScriptRoot)
$server = $null
$scratch = $null
$oldMusic = $env:MUSIC_DIR
$oldCovers = $env:COVERS_DIR
$oldDatabase = $env:DATABASE_PATH
try {
    if ($Pick) {
        Add-Type -AssemblyName System.Windows.Forms
        $dialog = New-Object System.Windows.Forms.OpenFileDialog
        try {
            $dialog.Title = 'LibreMusic - Elige un FLAC de mas de dos minutos'
            $dialog.Filter = 'Audio FLAC (*.flac)|*.flac'
            if ($dialog.ShowDialog() -ne 'OK') { return }
            $File = $dialog.FileName
        } finally { $dialog.Dispose() }
    }
    if ($File) {
        $source = Get-Item -LiteralPath $File -ErrorAction Stop
        if ($source.PSIsContainer -or $source.Extension -ne '.flac') { throw 'Selecciona un archivo FLAC.' }
        $scratch = New-Item -ItemType Directory -Path (Join-Path ([IO.Path]::GetTempPath()) "libremusic-$([guid]::NewGuid())") -ErrorAction Stop
        $env:MUSIC_DIR = (New-Item -ItemType Directory -Path (Join-Path $scratch.FullName 'music')).FullName
        $env:COVERS_DIR = Join-Path $scratch.FullName 'covers'
        $env:DATABASE_PATH = Join-Path $scratch.FullName 'db.sqlite'
        Copy-Item -LiteralPath $source.FullName -Destination $env:MUSIC_DIR -ErrorAction Stop
    }
    $cargo = (Get-Command cargo.exe -ErrorAction SilentlyContinue).Source
    if (!$cargo) { $cargo = Join-Path $HOME '.cargo/bin/cargo.exe' }
    if (!(Test-Path .env)) { throw 'Ejecuta primero .\scripts\setup.ps1' }
    $addr = $env:SERVER_ADDR
    if (!$addr) { $addr = ((Get-Content .env | Where-Object { $_ -match '^SERVER_ADDR=' }) -split '=',2)[1] }
    if ($addr -notmatch '^127\.0\.0\.1:\d+$') { throw 'Se requiere SERVER_ADDR=127.0.0.1:puerto' }
    $url = "http://$addr"
    & $cargo build --locked -p server
    if ($LASTEXITCODE) { throw 'Error al compilar el servidor.' }
    & $cargo build --locked -p audio-engine --example cli_player
    if ($LASTEXITCODE) { throw 'Error al compilar el reproductor.' }
    $target = (& $cargo metadata --locked --no-deps --format-version 1 | ConvertFrom-Json).target_directory
    $server = Start-Process (Join-Path $target 'debug/server.exe') -PassThru -NoNewWindow
    curl.exe -fsS --max-time 5 --retry 3 --retry-connrefused "$url/health" | Out-Null
    if ($LASTEXITCODE -or $server.HasExited) { throw 'No se pudo iniciar LibreMusic. Comprueba el puerto.' }
    Invoke-RestMethod -Method Post -Headers @{ 'x-libremusic' = 'desktop' } "$url/api/library/scan" | Out-Null
    $tracks = Invoke-RestMethod "$url/api/tracks"
    if (!$tracks) { throw 'No se encontro audio valido. Prueba con .\scripts\first_play.ps1 -Pick y elige otro FLAC.' }
    $tracks | Format-Table id,artist,title,duration_secs | Out-Host
    if (!$TrackId) {
        $TrackId = ($tracks | Sort-Object duration_secs -Descending | Select-Object -First 1).id
    }
    & "$PSScriptRoot/verify_stream.ps1" -TrackId $TrackId -Server $url
    & (Join-Path $target 'debug/examples/cli_player.exe') "$url/api/stream/$TrackId"
    if ($LASTEXITCODE) { throw 'Fallo de reproduccion.' }
} finally {
    if ($server -and !$server.HasExited) { $server.Kill(); $server.WaitForExit() }
    $env:MUSIC_DIR = $oldMusic
    $env:COVERS_DIR = $oldCovers
    $env:DATABASE_PATH = $oldDatabase
    Pop-Location
    if ($scratch) { Remove-Item -LiteralPath $scratch.FullName -Recurse -Force }
}
