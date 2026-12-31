# Run in a fresh PowerShell process, after building desktop.ps1 -Build.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient
$root = New-Item -Type Directory -Path (Join-Path ([IO.Path]::GetTempPath()) "libremusic-qa-$([guid]::NewGuid())")
$saved = @{}
foreach ($name in 'DOWNLOADS_DIR','MUSIC_DIR','COVERS_DIR','DATABASE_PATH','WEBVIEW2_USER_DATA_FOLDER','SLSKD_NO_CONNECT','SLSKD_PASSWORD','DEV_NO_AUTH','SERVER_ADDR','SLSKD_URL') {
    $saved[$name]=[Environment]::GetEnvironmentVariable($name)
}
$desktop = $server = $mock = $null
$env:DOWNLOADS_DIR = "$root\downloads"
$env:MUSIC_DIR = "$root\music"
$env:COVERS_DIR = "$root\covers"
$env:DATABASE_PATH = "$root\smoke.sqlite"
$env:WEBVIEW2_USER_DATA_FOLDER = "$root\profile"
$env:SLSKD_NO_CONNECT = 'false'
$env:SLSKD_PASSWORD = 'mock-only'
$env:DEV_NO_AUTH = 'true'
$env:SERVER_ADDR = '127.0.0.1:19381'
function Wait-Element([string]$name, [switch]$Button) {
    $condition = New-Object Windows.Automation.PropertyCondition([Windows.Automation.AutomationElement]::NameProperty,$name)
    $until = [DateTime]::UtcNow.AddSeconds(15)
    do {
        $window = $desktop.MainWindowHandle
        if ($window -ne [IntPtr]::Zero) {
            $ui = [Windows.Automation.AutomationElement]::FromHandle($window)
            foreach ($item in $ui.FindAll([Windows.Automation.TreeScope]::Descendants,$condition)) {
                if ($Button -and $item.Current.ControlType -ne [Windows.Automation.ControlType]::Button) { continue }
                if ($item.Current.IsEnabled) { return $item }
            }
        }
        $desktop.Refresh()
        Start-Sleep -Milliseconds 150
    } while ([DateTime]::UtcNow -lt $until)
    if ($ui) {
        $ui.FindAll([Windows.Automation.TreeScope]::Descendants,[Windows.Automation.Condition]::TrueCondition) |
            ForEach-Object { if ($_.Current.Name) { Write-Host $_.Current.Name } }
    }
    throw "Missing UI element: $name"
}
function Click([string]$name) {
    Write-Host "Click: $name"
    $element = Wait-Element $name -Button
    $pattern = $null
    if ($element.TryGetCurrentPattern([Windows.Automation.InvokePattern]::Pattern,[ref]$pattern)) {
        $pattern.Invoke()
    } else {
        $element.GetCurrentPattern([Windows.Automation.TogglePattern]::Pattern).Toggle()
    }
}
Push-Location (Split-Path $PSScriptRoot)
try {
    foreach ($dir in '.smoke-test','.libremusic-quarantine','complete','incomplete') {
        New-Item -Type Directory -Force -Path "$env:DOWNLOADS_DIR\$dir" | Out-Null
    }
    $mock = Start-Process python -ArgumentList 'scripts/mock_slskd.py' -NoNewWindow -PassThru
    $portFile = "$env:DOWNLOADS_DIR\.smoke-test\port"
    $until = [DateTime]::UtcNow.AddSeconds(10)
    while (!(Test-Path $portFile)) {
        if ($mock.HasExited -or [DateTime]::UtcNow -gt $until) { throw 'Mock failed' }
        Start-Sleep -Milliseconds 100
    }
    $env:SLSKD_URL = "http://127.0.0.1:$(Get-Content $portFile)"
    $server = Start-Process target/debug/server.exe -NoNewWindow -PassThru
    curl.exe -fsS --max-time 5 --retry 3 --retry-connrefused "http://$env:SERVER_ADDR/health" | Out-Null
    if ($LASTEXITCODE -or $server.HasExited) { throw 'Test server failed' }
    $desktop = Start-Process target/debug/libremusic.exe -PassThru
    Click 'Buscar en red'
    (Wait-Element 'Buscar').GetCurrentPattern([Windows.Automation.ValuePattern]::Pattern).SetValue('tono')
    Click 'Buscar FLAC'
    Click 'Descargar'
    Click 'Tengo permiso, descargar'
    Wait-Element 'Descargas' | Out-Null
    Wait-Element 'tono.flac' | Out-Null
    Wait-Element 'Fixture Track' | Out-Null
    Click 'Reproducir'
    Wait-Element 'Tu biblioteca' | Out-Null
    $tracks = Invoke-RestMethod "http://$env:SERVER_ADDR/api/tracks"
    if ($tracks.Count -ne 1 -or $tracks[0].title -ne 'Fixture Track') { throw 'Wrong catalogue' }
    Write-Host 'OK: Tauri -> local mock -> quarantine -> SSE -> library -> Play'
} finally {
    foreach ($p in @($desktop,$server,$mock)) {
        if ($p -and !$p.HasExited) { $p.Kill(); $p.WaitForExit() }
    }
    Pop-Location
    foreach ($name in $saved.Keys) { [Environment]::SetEnvironmentVariable($name,$saved[$name]) }
    for ($i=0; $i -lt 10 -and (Test-Path $root.FullName); $i++) {
        Remove-Item -LiteralPath $root.FullName -Force -Recurse -ErrorAction SilentlyContinue
        if (Test-Path $root.FullName) { Start-Sleep -Milliseconds 200 }
    }
}
