# Construye SimpleRec en release y deja en dist\ el instalador y el zip portable.
# Compatible con PowerShell 5.1.
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$raiz = Split-Path -Parent $PSScriptRoot
Set-Location $raiz

function Comprobar-Codigo {
    param([int]$Codigo, [string]$Que)
    if ($Codigo -ne 0) {
        throw "$Que falló (código $Codigo)."
    }
}

# La versión sale de Cargo.toml.
$cargo = Get-Content -Raw -Encoding UTF8 'Cargo.toml'
$m = [regex]::Match($cargo, '(?ms)^\[workspace\.package\][^\[]*?^version\s*=\s*"([^"]+)"')
if (-not $m.Success) {
    $m = [regex]::Match($cargo, '(?ms)^\[package\][^\[]*?^version\s*=\s*"([^"]+)"')
}
if (-not $m.Success) {
    throw 'No se encontró la versión en Cargo.toml.'
}
$version = $m.Groups[1].Value

Write-Host "SimpleRec $version"
Write-Host 'Compilando release con cargo...'
& cargo build --release -p simplerec
Comprobar-Codigo $LASTEXITCODE 'cargo build --release -p simplerec'

$exe = Join-Path $raiz 'target\release\simplerec.exe'
if (-not (Test-Path -LiteralPath $exe)) {
    throw "No existe $exe después de compilar."
}

$dist = Join-Path $raiz 'dist'
if (Test-Path -LiteralPath $dist) {
    Remove-Item -LiteralPath $dist -Recurse -Force
}
New-Item -ItemType Directory -Path $dist | Out-Null

Copy-Item -LiteralPath $exe -Destination (Join-Path $dist 'simplerec.exe')

# LICENCIAS.txt: lo que SimpleRec incorpora de otros.
$licencia = @(
    'SimpleRec - Grabadora de pantalla y voz para tutoriales',
    '',
    'El motor de grabación parte de Tinycorder (https://github.com/25Dark25/Tinycorder), con licencia MIT:',
    '',
    (Get-Content -Raw -Encoding UTF8 'docs\LICENSE-Tinycorder.txt').Trim(),
    '',
    'La interfaz está hecha con Slint (https://slint.dev), con su licencia gratuita para aplicaciones de escritorio.',
    '',
    (Get-Content -Raw -Encoding UTF8 'docs\LICENCIAS-TERCEROS.txt').Trim()
) -join "`r`n"
$utf8SinBom = New-Object System.Text.UTF8Encoding($false)
[System.IO.File]::WriteAllText((Join-Path $dist 'LICENCIAS.txt'), $licencia + "`r`n", $utf8SinBom)

# Zip portable: los dos archivos en la raíz.
$zip = Join-Path $dist "SimpleRec-$version-portable.zip"
Compress-Archive -LiteralPath @((Join-Path $dist 'simplerec.exe'), (Join-Path $dist 'LICENCIAS.txt')) -DestinationPath $zip -Force

# Instalador con Inno Setup 6.
$iscc = 'C:\Program Files (x86)\Inno Setup 6\ISCC.exe'
if (-not (Test-Path -LiteralPath $iscc)) {
    $orden = Get-Command ISCC.exe -ErrorAction SilentlyContinue
    if ($null -eq $orden) {
        throw 'No se encontró Inno Setup 6 (ISCC.exe).'
    }
    $iscc = $orden.Source
}
Write-Host 'Generando instalador con Inno Setup...'
& $iscc "/DVersion=$version" "/DOrigen=$dist" "/DSalida=$dist" (Join-Path $raiz 'instalador\simplerec.iss')
Comprobar-Codigo $LASTEXITCODE 'ISCC'

$instalador = Join-Path $dist "SimpleRec-$version-instalador.exe"
if (-not (Test-Path -LiteralPath $instalador)) {
    throw "No se generó $instalador."
}

Write-Host ''
Write-Host 'Archivos generados:'
foreach ($ruta in @($instalador, $zip, (Join-Path $dist 'simplerec.exe'))) {
    $item = Get-Item -LiteralPath $ruta
    $sha = (Get-FileHash -LiteralPath $ruta -Algorithm SHA256).Hash
    if ($item.Length -ge 1MB) {
        $tam = '{0:N1} MB' -f ($item.Length / 1MB)
    } else {
        $tam = '{0:N1} KB' -f ($item.Length / 1KB)
    }
    Write-Host ("  {0}  {1} ({2} bytes)" -f $item.Name, $tam, $item.Length)
    Write-Host ("    SHA-256: {0}" -f $sha)
}
