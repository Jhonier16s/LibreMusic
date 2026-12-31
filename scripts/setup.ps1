$ErrorActionPreference = 'Stop'
Push-Location (Split-Path $PSScriptRoot)
try {
    foreach ($dir in 'downloads/complete', 'downloads/incomplete', 'downloads/.libremusic-quarantine', 'music', 'covers') {
        New-Item -ItemType Directory -Path "data/$dir" -Force | Out-Null
    }
    if (!(Test-Path .env)) {
        $bytes = New-Object byte[] 32
        $rng = [Security.Cryptography.RandomNumberGenerator]::Create()
        try { $rng.GetBytes($bytes) } finally { $rng.Dispose() }
        $secret = [Convert]::ToBase64String($bytes)
        $template = Get-Content .env.example -Raw -Encoding UTF8
        [IO.File]::WriteAllText((Join-Path $PWD '.env'), $template.Replace('SLSKD_PASSWORD=', "SLSKD_PASSWORD=$secret"))
    }
    docker compose --env-file .env -f docker/docker-compose.local.yml up -d --wait --wait-timeout 90
    if ($LASTEXITCODE) { throw 'No se pudo iniciar slskd.' }
} finally {
    Pop-Location
}
