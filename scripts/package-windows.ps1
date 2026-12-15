$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $PSScriptRoot
$target = "x86_64-pc-windows-gnu"
$outDir = Join-Path $root "release\windows"
$zip = Join-Path $outDir "ups-monitor-windows-x64.zip"

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    $cargo = Join-Path $HOME ".cargo\bin\cargo.exe"
    if (Test-Path $cargo) {
        $env:PATH = "$(Split-Path $cargo -Parent);$env:PATH"
    }
}

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    throw "cargo was not found. Add Rust's bin folder to PATH."
}

if (-not (Get-Command dlltool -ErrorAction SilentlyContinue)) {
    Write-Warning "dlltool is not in PATH. Add MinGW-w64 bin to PATH if the build fails."
}

New-Item -ItemType Directory -Force -Path $outDir | Out-Null

Push-Location $root
try {
    Write-Host "Building Windows release ($target)..."
    cargo build --release --target $target
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build failed with exit code $LASTEXITCODE"
    }
} finally {
    Pop-Location
}

$exe = Join-Path $root "target\$target\release\ups-monitor.exe"
if (-not (Test-Path $exe)) {
    $exe = Join-Path $root "target\release\ups-monitor.exe"
}
if (-not (Test-Path $exe)) {
    throw "release exe was not found"
}

Copy-Item $exe (Join-Path $outDir "ups-monitor.exe") -Force
Copy-Item (Join-Path $root "README.md") $outDir -Force
Copy-Item (Join-Path $root "ups-monitor.conf.example") $outDir -Force
Copy-Item (Join-Path $root "LICENSE") $outDir -Force
New-Item -ItemType Directory -Force -Path (Join-Path $outDir "docs") | Out-Null
Copy-Item (Join-Path $root "docs\LINUX.md") (Join-Path $outDir "docs") -Force
Copy-Item (Join-Path $root "docs\controlled-test.log") (Join-Path $outDir "docs") -Force

if (Test-Path $zip) {
    Remove-Item $zip -Force
}

Compress-Archive -Path @(
    (Join-Path $outDir "ups-monitor.exe"),
    (Join-Path $outDir "README.md"),
    (Join-Path $outDir "ups-monitor.conf.example"),
    (Join-Path $outDir "LICENSE"),
    (Join-Path $outDir "docs")
) -DestinationPath $zip -CompressionLevel Optimal

Write-Host "Wrote $zip"
