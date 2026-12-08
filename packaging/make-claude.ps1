# Build the unsigned Claude Desktop extension for local testing on Windows.
# PATH: packaging/make-claude.ps1; CONSUMED BY: developers, from the repository root.
param([ValidateSet('debug','release')][string]$Profile='release')
$ErrorActionPreference='Stop'
if (!$env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR='target/work' }
$flags=@('build','--locked','--bin','kinetic-claude'); if ($Profile -eq 'release') { $flags+='--release' }
& cargo @flags; if ($LASTEXITCODE) { throw 'Connector build failed' }
$stage=Join-Path $env:CARGO_TARGET_DIR 'claude-bundle'
New-Item -Force -ItemType Directory "$stage/server" | Out-Null
Copy-Item "${env:CARGO_TARGET_DIR}/$Profile/kinetic-claude.exe" "$stage/server/" -Force
Copy-Item packaging/claude/manifest.json "$stage/" -Force
$zip=Join-Path $env:CARGO_TARGET_DIR 'Kinetic-PDF.zip'
Add-Type -AssemblyName System.IO.Compression.FileSystem
if (Test-Path $zip) { Remove-Item $zip }
$archive=[IO.Compression.ZipFile]::Open($zip,'Create')
try {
    foreach ($entry in @('manifest.json','server/kinetic-claude.exe')) {
        [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive,"$stage/$entry",$entry) | Out-Null
    }
} finally { $archive.Dispose() }
Move-Item -Force $zip (Join-Path $env:CARGO_TARGET_DIR 'Kinetic-PDF.mcpb')
