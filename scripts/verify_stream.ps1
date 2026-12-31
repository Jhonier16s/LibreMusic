param(
    [Parameter(Mandatory)][long]$TrackId,
    [uri]$Server = 'http://127.0.0.1:3000'
)
$ErrorActionPreference = 'Stop'
if (!$Server.IsLoopback -or $Server.Scheme -ne 'http') {
    throw 'Solo se admite el servidor HTTP local.'
}
$url = [uri]::new($Server, "/api/stream/$TrackId").AbsoluteUri
function Test-Range([string]$Range, [int]$Status, [string]$Expected) {
    $headers = curl.exe --silent --show-error --max-time 10 --head -H "Range: bytes=$Range" $url
    if ($LASTEXITCODE -or $headers[0] -notmatch "^HTTP/\S+ $Status\b" -or
        $headers -notcontains "Content-Range: bytes $Expected") {
        throw "Respuesta inesperada para bytes=${Range}: $headers"
    }
    if ($Status -eq 206 -and ($headers -notcontains 'Accept-Ranges: bytes' -or
        $headers -notcontains 'Content-Length: 1024')) {
        throw "Cabeceras incompletas: $headers"
    }
}
$headers = curl.exe --silent --show-error --max-time 10 --head $url
$length = $headers | Where-Object { $_ -match '^Content-Length:' }
if ($LASTEXITCODE -or $headers[0] -notmatch '^HTTP/\S+ 200\b' -or !$length) {
    throw "No se pudo consultar la pista $TrackId."
}
$size = [long]($length.Split(':')[1].Trim())
if ($size -lt 2048) { throw 'Se necesita una pista de al menos 2048 bytes.' }
Test-Range '0-1023' 206 "0-1023/$size"
Test-Range '-1024' 206 "$($size-1024)-$($size-1)/$size"
Test-Range "$size-" 416 "*/$size"
Write-Host "OK: pista $TrackId, $size bytes, HEAD 200/206/416."
