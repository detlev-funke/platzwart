# Builds platzwart.exe (release) and packs it with README, changelog, licenses
# and third-party notices into dist\Platzwart-<version>-windows-x64.zip, plus
# its SHA-256 checksum. Runs locally (Windows PowerShell 5.1 or pwsh) and in
# the release workflow.
#
#   .\packaging\windows\package.ps1                  # build and pack
#   .\packaging\windows\package.ps1 -TargetDir D:\t  # other target directory
#   .\packaging\windows\package.ps1 -NoBuild         # pack only

param(
    [string]$TargetDir = "",
    [switch]$NoBuild
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
Set-Location $root
if (-not $TargetDir) { $TargetDir = Join-Path $root 'target' }

# The version is set once for all crates in [workspace.package].
$version = (Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
if (-not $version) { throw 'No version found in Cargo.toml' }

if (-not $NoBuild) {
    cargo build --release --locked -p platzwart --target-dir $TargetDir
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
}
$exe = Join-Path $TargetDir 'release\platzwart.exe'
if (-not (Test-Path $exe)) { throw "$exe is missing" }

# The crates built in and their licenses, fresh from Cargo.lock.
cargo run --quiet --locked --manifest-path (Join-Path $root 'tools\notices\Cargo.toml')
if ($LASTEXITCODE -ne 0) { throw "tools\notices failed ($LASTEXITCODE)" }

$name = "Platzwart-$version-windows-x64"
$dist = Join-Path $root 'dist'
$stage = Join-Path $dist $name
$zip = "$stage.zip"
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
if (Test-Path $zip) { Remove-Item -Force $zip }
New-Item -ItemType Directory -Force $stage | Out-Null

Copy-Item $exe $stage
foreach ($file in 'README.md', 'CHANGELOG.md', 'LICENSE-MIT', 'LICENSE-APACHE', 'THIRD-PARTY-NOTICES.txt') {
    Copy-Item (Join-Path $root $file) $stage
}
# Entry names are set explicitly, with "/": Compress-Archive and ZipFile write
# backslashes under Windows PowerShell 5.1, which other systems don't treat as
# folders.
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
$archive = [IO.Compression.ZipFile]::Open($zip, [IO.Compression.ZipArchiveMode]::Create)
try {
    foreach ($file in Get-ChildItem $stage -File) {
        [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $file.FullName, "$name/$($file.Name)", [IO.Compression.CompressionLevel]::Optimal) | Out-Null
    }
} finally {
    $archive.Dispose()
}
Remove-Item -Recurse -Force $stage

$hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
[System.IO.File]::WriteAllText("$zip.sha256", "$hash  $name.zip`n")
Write-Host "$zip"
Write-Host "SHA-256 $hash"
